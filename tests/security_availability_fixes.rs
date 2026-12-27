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
        logo_cache: easy_bitcoin_payments::routes::brand::LogoCache::new(),
        pay_link_image_cache: easy_bitcoin_payments::routes::pay_links::PayLinkImageCache::new(),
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

    // Disabling via /admin/branta/save without password or 2FA code must be refused.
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
        "Branta must stay enabled when step-up auth is missing"
    );

    // Valid TOTP code WITHOUT admin_password must also be refused.
    let good_code = totp::code_for_step(&key, now / 30);
    let res = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": true,
            "pay_pages": true,
            "monthly_cap": 1,
            "code": good_code,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);

    // Supplying valid admin_password + TOTP code succeeds and turns Branta off.
    let res = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": false,
            "pay_pages": false,
            "monthly_cap": 500,
            "admin_password": "a good long password",
            "code": good_code,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        !state.db.call(|c| br::is_enabled(c)).await.unwrap(),
        "Branta turns off once password + second step pass"
    );

    // Clearing the saved key while Branta is already off still requires password + 2FA.
    let res = client
        .post(format!("{base}/admin/branta/disable"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({"clear_key": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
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

#[tokio::test]
async fn pre_release_security_headers_unmatched_guard_and_webhook_delete_resend() {
    use easy_bitcoin_payments::{
        invoice, store, util::now_unix, webhook_endpoints, webhook_outbox,
    };

    let (base, state, api_key) = serve(1000).await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::new();

    // 1. `/dashboard` returns `Cache-Control: no-store`.
    let dash = client
        .get(format!("{base}/dashboard"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(dash.status(), 200);
    assert_eq!(
        dash.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 2. `/i/{id}` returns `Cache-Control: private, no-store`.
    let created = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&api_key)
        .json(&json!({"order_id": "hdr-1", "sats": 5000}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let inv_id = created.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let page = client
        .get(format!("{base}/i/{inv_id}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(
        page.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );

    // 3. `invoice::record_unmatched` rejects negative amounts.
    let neg_recorded = state
        .db
        .call(|c| {
            invoice::record_unmatched(
                c,
                &invoice::UnmatchedInput {
                    address: "tark1neg",
                    rail: "ark",
                    amount_sats: -5,
                    vtxo_id: Some("vtxo_neg_1"),
                    txid: None,
                    detected_at: now_unix(),
                    reason_override: None,
                },
            )
        })
        .await
        .unwrap();
    assert!(
        !neg_recorded,
        "negative-sat event must never be recorded as unmatched"
    );

    // 4. Custom webhook pause/delete + resend + ghost-alarm checks.
    let (ep_id, deliv_failed_id, deliv_pending_id) = state
        .db
        .call(|c| {
            let s = store::first(c)?.unwrap();
            let now = now_unix();
            let events = vec!["pay_link.paid".to_string()];
            let (ep, _sec) = webhook_endpoints::create(
                c,
                &s.id,
                "Hooks",
                "https://hooks.example.com/ebp",
                Some(&events),
                false,
                now,
            )?;
            webhook_outbox::enqueue_for_endpoint(
                c,
                &s.id,
                "inv_x",
                Some(&ep.id),
                "pay_link.paid",
                "k_fail_1",
                &json!({"event": "pay_link.paid"}),
            )?;
            let failed_id: String = c.query_row(
                "SELECT id FROM webhook_deliveries WHERE idempotency_key = ?1",
                rusqlite::params!["k_fail_1"],
                |r| r.get(0),
            )?;
            c.execute(
                "UPDATE webhook_deliveries SET status = 'failed', last_error = 'HTTP 500' WHERE id = ?1",
                rusqlite::params![failed_id],
            )?;
            webhook_outbox::enqueue_for_endpoint(
                c,
                &s.id,
                "inv_y",
                Some(&ep.id),
                "pay_link.paid",
                "k_pend_1",
                &json!({"event": "pay_link.paid"}),
            )?;
            let pending_id: String = c.query_row(
                "SELECT id FROM webhook_deliveries WHERE idempotency_key = ?1",
                rusqlite::params!["k_pend_1"],
                |r| r.get(0),
            )?;
            webhook_endpoints::set_active(c, &s.id, &ep.id, false, now)?;
            Ok((ep.id, failed_id, pending_id))
        })
        .await
        .unwrap();

    // Resending a delivery for a paused endpoint must be refused with 400.
    let paused_resend = client
        .post(format!(
            "{base}/api/v1/webhook-deliveries/{deliv_failed_id}/resend"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(paused_resend.status(), 400);

    // Deleting the endpoint cleans pending deliveries and clears custom_webhooks_failed.
    let del_res = client
        .delete(format!("{base}/api/v1/admin/webhook-endpoints/{ep_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), 200);

    let pending_left: i64 = state
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM webhook_deliveries WHERE id = ?1",
                rusqlite::params![deliv_pending_id],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        pending_left, 0,
        "deleting endpoint must remove its pending deliveries"
    );

    let status = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        status["counters"]["custom_webhooks_failed"].as_i64(),
        Some(0),
        "deleted custom endpoint must not leave a ghost Home failure counter"
    );

    // Resending a delivery for a deleted endpoint must be refused with 400.
    let deleted_resend = client
        .post(format!(
            "{base}/api/v1/webhook-deliveries/{deliv_failed_id}/resend"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted_resend.status(), 400);
}
