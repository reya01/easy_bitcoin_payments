//! Regression tests for security and availability fixes:
//! - `/admin/branta/save` requires the second step when turning Branta off.
//! - Long-poll `/i/{id}/status?wait=...` waiters release global admission slots
//!   so saturating checkout waiters cannot 503 admin or health routes.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::net::TcpListener;

use easy_bitcoin_payments::branta as br;
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::routes::{router, AppState};
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::totp;
use easy_bitcoin_payments::util::now_unix;
use easy_bitcoin_payments::wallet::StubWallet;
use easy_bitcoin_payments::webhook::WebhookEmitter;

async fn serve(public_rate_limit_per_min: u32) -> (String, AppState, String) {
    let config = Arc::new(Config {
        public_base_url: "http://localhost:8080".into(),
        public_rate_limit_per_min,
        ..Config::default()
    });
    let db = Db::open(":memory:").unwrap();
    let (_shop, api_key, _) = db
        .call(|conn| store::create(conn, "Test Shop", None))
        .await
        .unwrap();
    db.call(|conn| {
        easy_bitcoin_payments::settings::set(conn, "setup_wallet_created", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_backup_confirmed", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_token_verified", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_complete", "true")
    })
    .await
    .unwrap();
    let state = AppState {
        db,
        config,
        rates: Arc::new(RateService::new()),
        wallet: Arc::new(StubWallet),
        webhooks: Arc::new(WebhookEmitter::new(5)),
        pow: easy_bitcoin_payments::pow::PowTracker::new(),
    };
    let app = router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base, state, api_key)
}

async fn owner_session(base: &str, state: &AppState) -> (String, String) {
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let login = reqwest::Client::new()
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&json!({"password": "a good long password"}))
        .send()
        .await
        .unwrap();
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = login.json::<Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    (cookie, csrf)
}

#[tokio::test]
async fn branta_save_requires_second_step_when_turning_branta_off() {
    let (base, state, _api_key) = serve(120).await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::new();

    // Turn on Branta with a saved key, then enable 2FA.
    state
        .db
        .call(|c| br::save_settings(c, true, Some("branta_test_key"), false, 500))
        .await
        .unwrap();
    let secret = state.db.call(|c| totp::begin_setup(c)).await.unwrap();
    let key = totp::base32_decode(&secret).unwrap();
    let now = now_unix();
    let step = now / 30;
    let setup_code = totp::code_for_step(&key, step - 1);
    state
        .db
        .call(move |c| totp::confirm(c, &setup_code, (step - 1) * 30 + 1).map(|_| ()))
        .await
        .unwrap();

    // Disabling via /admin/branta/save without a 2FA code must be refused.
    let res = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({"enabled": false, "pay_pages": false, "monthly_cap": 500}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert!(
        state.db.call(|c| br::is_enabled(c)).await.unwrap(),
        "Branta must stay enabled when second step is missing"
    );

    // Supplying a valid TOTP code succeeds and turns Branta off.
    let good_code = totp::code_for_step(&key, now / 30);
    let res = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": false,
            "pay_pages": false,
            "monthly_cap": 500,
            "code": good_code,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        !state.db.call(|c| br::is_enabled(c)).await.unwrap(),
        "Branta turns off once second step passes"
    );
}

#[tokio::test]
async fn saturated_long_poll_waiters_do_not_exhaust_global_admission_slots() {
    let (base, state, api_key) = serve(1000).await;
    let (cookie, _csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::new();

    // Create one open invoice so checkout status can long-poll on it.
    let created = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&api_key)
        .json(&json!({"order_id": "lp-1", "sats": 5000}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let inv_id = created.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Park 130 concurrent long-poll waiters (exceeding both MAX_WAITERS=128
    // and MAX_CONCURRENT_REQUESTS=128).
    let mut handles = Vec::new();
    for _ in 0..130 {
        let c = client.clone();
        let url = format!("{base}/i/{inv_id}/status?wait=5&seen=pending&got=0");
        handles.push(tokio::spawn(async move {
            c.get(url).header("host", "localhost").send().await
        }));
    }

    // Give the waiters a moment to reach the wait loop.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;

    // Admin session & health routes must NOT get 503 while waiters are parked.
    let admin = client
        .get(format!("{base}/admin/session"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        admin.status(),
        200,
        "admin route must stay available when long-poll waiters are saturated"
    );
    let health = client
        .get(format!("{base}/api/v1/health"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);

    // Wake the waiters cleanly so the test finishes immediately.
    easy_bitcoin_payments::wake::invoice_changed_for(&inv_id);
    for h in handles {
        let _ = h.await;
    }
}
