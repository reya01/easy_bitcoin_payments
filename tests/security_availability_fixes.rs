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

#[tokio::test]
async fn dos_hardening_admin_api_split_static_assets_pay_page_caps_waiters_and_passkeys() {
    use easy_bitcoin_payments::{passkey, pay_links, ratelimit};

    // Start a server with trust_proxy_headers = true so we can simulate distinct client IPs.
    let config = Arc::new(Config {
        public_base_url: "http://localhost:8080".into(),
        public_rate_limit_per_min: 1000,
        trust_proxy_headers: true,
        ..Config::default()
    });
    let db = Db::open(":memory:").unwrap();
    let (shop, api_key, _) = db
        .call(|conn| store::create(conn, "DoS Test Shop", None))
        .await
        .unwrap();
    db.call(|conn| {
        easy_bitcoin_payments::settings::set(conn, "setup_wallet_created", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_backup_confirmed", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_token_verified", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_complete", "true")?;
        pay_links::set_enabled(conn, true)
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

    let (cookie, _csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. Forged Bearer flood from 1 IP hits 429 at ADMIN_API_ANON_PER_IP_PER_MINUTE (120)
    //    and NEVER locks out the signed-in owner or real WooCommerce shop on another IP.
    let mut attacker_429 = false;
    for _ in 0..(ratelimit::ADMIN_API_ANON_PER_IP_PER_MINUTE + 5) {
        let r = client
            .get(format!("{base}/api/v1/invoices"))
            .header("host", "localhost")
            .header("x-forwarded-for", "198.51.100.10")
            .bearer_auth("ebp_forged_key_value")
            .send()
            .await
            .unwrap();
        if r.status() == 429 {
            attacker_429 = true;
            break;
        }
    }
    assert!(
        attacker_429,
        "forged Bearer flood from 1 IP must hit 429 at the anon cap"
    );
    let owner_ok = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.99")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_ok.status(), 200);
    let shop_ok = client
        .get(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.98")
        .bearer_auth(&api_key)
        .send()
        .await
        .unwrap();
    assert_eq!(shop_ok.status(), 200);

    // 2. Static assets (/assets/pay.css) are rate-limited per IP without affecting other IPs.
    //    Send concurrent bursts so SmoothLimiter's refill cannot outpace sequential loopback calls.
    let asset_429 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut asset_tasks = Vec::new();
    let per_task = (ratelimit::PUBLIC_ASSETS_PER_IP_PER_MINUTE as usize / 4) + 40;
    for _ in 0..4 {
        let c = client.clone();
        let url = format!("{base}/assets/pay.css");
        let hit = asset_429.clone();
        asset_tasks.push(tokio::spawn(async move {
            for _ in 0..per_task {
                if hit.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let r = c
                    .get(&url)
                    .header("host", "localhost")
                    .header("x-forwarded-for", "198.51.100.20")
                    .send()
                    .await
                    .unwrap();
                if r.status() == 429 {
                    hit.store(true, std::sync::atomic::Ordering::Relaxed);
                    break;
                }
            }
        }));
    }
    for t in asset_tasks {
        t.await.unwrap();
    }
    assert!(
        asset_429.load(std::sync::atomic::Ordering::Relaxed),
        "static assets must rate-limit a single flooding IP"
    );
    let other_asset = client
        .get(format!("{base}/assets/pay.css"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.21")
        .send()
        .await
        .unwrap();
    assert_eq!(other_asset.status(), 200);

    // 3. Pay Page junk probes across 10 IPs (40 requests > CREATE_GLOBAL_PER_MINUTE=30)
    //    do NOT exhaust global Pay Page creation quota; and 1 IP hits 429 at 3 open unpaid
    //    invoices, then immediately succeeds once one invoice is paid.
    let sid = shop.id.clone();
    state
        .db
        .call(move |c| {
            pay_links::create(
                c,
                &sid,
                pay_links::CreatePayLink {
                    slug: "tea".into(),
                    title: "Tea".into(),
                    description: "".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("5000".into()),
                    presets: vec![],
                    allow_custom: false,
                    min_sats: None,
                    max_sats: None,
                    allow_note: false,
                    return_url: None,
                    allow_quantity: false,
                    max_quantity: None,
                    stock_limit: None,
                    closes_at: None,
                    show_in_directory: true,
                    hide_when_sold_out: false,
                    sort_order: 0,
                    require_contact: false,
                    kind: "simple".into(),
                    shipping_amount: None,
                    shipping_note: None,
                    ..Default::default()
                },
                now_unix(),
            )?;
            Ok(())
        })
        .await
        .unwrap();

    for ip_idx in 0..10 {
        for _ in 0..4 {
            let r = client
                .post(format!("{base}/pay/does-not-exist-{ip_idx}"))
                .header("host", "localhost")
                .header("sec-fetch-site", "same-origin")
                .header("x-forwarded-for", format!("198.51.100.{}", 100 + ip_idx))
                .form(&[("amount", "5000")])
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 404);
        }
    }
    let mut created_ids = Vec::new();
    for _ in 0..pay_links::MAX_OPEN_INVOICES_PER_IP {
        let r = client
            .post(format!("{base}/pay/tea"))
            .header("host", "localhost")
            .header("sec-fetch-site", "same-origin")
            .header("x-forwarded-for", "198.51.100.200")
            .form(&[("amount", "5000")])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 303);
        let id = r.headers()["location"]
            .to_str()
            .unwrap()
            .strip_prefix("/i/")
            .unwrap()
            .to_string();
        created_ids.push(id);
    }
    // 4th unpaid open invoice from the same IP is rejected with 429 (even before PoW).
    let fourth = client
        .post(format!("{base}/pay/tea"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.200")
        .form(&[("amount", "5000")])
        .send()
        .await
        .unwrap();
    assert_eq!(fourth.status(), 429);
    let fourth_body = fourth.text().await.unwrap();
    assert!(
        fourth_body.contains("id=\"pay-open-limit-err\""),
        "per-IP open-limit 429 must mark #pay-open-limit-err: {fourth_body}"
    );
    assert!(
        fourth_body.contains("wait about"),
        "per-IP open-limit 429 must include dynamic wait estimate: {fourth_body}"
    );
    assert!(
        fourth_body.contains("/assets/pay-cart.js"),
        "per-IP open-limit 429 must load pay-cart.js for the Return to open payment link"
    );
    // Marking one invoice paid frees the IP's slot immediately (next POST from
    // that IP passes the per-IP open cap and reaches the PoW check -> 400, not 429).
    let paid_id = created_ids[0].clone();
    state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = amount_sats WHERE id = ?1",
                rusqlite::params![paid_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let after_paid = client
        .post(format!("{base}/pay/tea"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.200")
        .form(&[("amount", "5000")])
        .send()
        .await
        .unwrap();
    assert_eq!(
        after_paid.status(),
        400,
        "paying one invoice must free the per-IP open slot immediately"
    );
    // Another IP also succeeds cleanly despite the 40 junk probes above.
    let other_buyer = client
        .post(format!("{base}/pay/tea"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.201")
        .form(&[("amount", "5000")])
        .send()
        .await
        .unwrap();
    assert_eq!(other_buyer.status(), 303);

    // 4. Long-poll per-invoice cap returns `poll_after_ms: 4000` beyond 6 waiters
    //    without starving a second buyer long-polling a different invoice.
    let inv1 = created_ids[1].clone();
    let inv2 = created_ids[2].clone();
    let mut waiters = Vec::new();
    for i in 0..6 {
        let c = client.clone();
        let url = format!("{base}/i/{inv1}/status?wait=5&seen=pending&got=0");
        waiters.push(tokio::spawn(async move {
            c.get(url)
                .header("host", "localhost")
                .header("x-forwarded-for", format!("198.51.100.{}", 210 + i))
                .send()
                .await
        }));
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let seventh: Value = client
        .get(format!("{base}/i/{inv1}/status?wait=5&seen=pending&got=0"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.220")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        seventh["poll_after_ms"].as_u64(),
        Some(4000),
        "7th waiter on same invoice must return immediately with poll_after_ms backoff hint"
    );
    // Second invoice from another IP has no backoff hint when woken.
    let inv2_wake = inv2.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        easy_bitcoin_payments::wake::invoice_changed_for(&inv2_wake);
    });
    let t0 = std::time::Instant::now();
    let other_poll: Value = client
        .get(format!("{base}/i/{inv2}/status?wait=5&seen=pending&got=0"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.221")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        t0.elapsed() >= std::time::Duration::from_millis(90),
        "second buyer on different invoice must park in long-poll"
    );
    assert!(other_poll.get("poll_after_ms").is_none());
    easy_bitcoin_payments::wake::invoice_changed_for(&inv1);
    for h in waiters {
        let _ = h.await;
    }

    // 5. Passkey challenges are partitioned by Purpose and per-IP so unauthenticated
    //    PasswordlessSignIn floods cannot evict an owner's Register/StepUp challenge
    //    or another IP's PasswordlessSignIn challenge.
    let store = passkey::Challenges::new();
    let now = now_unix();
    let stepup = store.issue(passkey::Purpose::StepUp, "sess_owner", now);
    let victim_login = store.issue_for_client(
        passkey::Purpose::PasswordlessSignIn,
        "login",
        Some("1.1.1.1"),
        now,
    );
    for i in 0..40 {
        let _ = store.issue_for_client(
            passkey::Purpose::PasswordlessSignIn,
            "login",
            Some("2.2.2.2"),
            now + i / 20,
        );
    }
    assert!(
        store
            .take(
                &passkey::b64url_encode(&stepup),
                passkey::Purpose::StepUp,
                "sess_owner",
                now + 2,
            )
            .is_some(),
        "PasswordlessSignIn flood must never evict owner StepUp challenges"
    );
    assert!(
        store
            .take(
                &passkey::b64url_encode(&victim_login),
                passkey::Purpose::PasswordlessSignIn,
                "login",
                now + 2,
            )
            .is_some(),
        "one IP flooding PasswordlessSignIn must only evict its own entries"
    );
}

#[tokio::test]
async fn pre_release_security_hardening_shared_nat_concurrent_burst_and_q_ver() {
    use easy_bitcoin_payments::{pay_links, ratelimit};

    let config = Arc::new(Config {
        public_base_url: "http://localhost:8080".into(),
        public_rate_limit_per_min: 1000,
        trust_proxy_headers: true,
        ..Config::default()
    });
    let db = Db::open(":memory:").unwrap();
    let (shop, api_key, _) = db
        .call(|conn| store::create(conn, "Hardening Shop", None))
        .await
        .unwrap();
    db.call(|conn| {
        easy_bitcoin_payments::settings::set(conn, "setup_wallet_created", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_backup_confirmed", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_token_verified", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_complete", "true")?;
        pay_links::set_enabled(conn, true)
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

    let (cookie, _csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. Shared-NAT isolation: exhausting `anon_per_ip` on IP A (unauthenticated probes
    //    or forged Bearer on unauth entry path `/admin/session`) must NEVER lock out a
    //    signed-in owner or valid shop on that SAME IP A.
    let nat_ip = "198.51.100.77";
    let mut anon_hit_429 = false;
    for _ in 0..(ratelimit::ADMIN_API_ANON_PER_IP_PER_MINUTE + 5) {
        let r = client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .header("x-forwarded-for", nat_ip)
            .bearer_auth("ebp_forged_entry_probe")
            .send()
            .await
            .unwrap();
        if r.status() == 429 {
            anon_hit_429 = true;
            break;
        }
    }
    assert!(
        anon_hit_429,
        "forged Bearer on /admin/session must still stay in anon_per_ip and hit 429"
    );
    let same_nat_owner = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("x-forwarded-for", nat_ip)
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        same_nat_owner.status(),
        200,
        "unauthenticated anon_per_ip flood on shared NAT must NOT lock out signed-in owner on same IP"
    );
    let same_nat_shop = client
        .get(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .header("x-forwarded-for", nat_ip)
        .bearer_auth(&api_key)
        .send()
        .await
        .unwrap();
    assert_eq!(
        same_nat_shop.status(),
        200,
        "unauthenticated anon_per_ip flood on shared NAT must NOT lock out valid shop on same IP"
    );

    // 2. Forged Bearer 404 flood across many IPs is refunded from `cred_global` so a
    //    distributed probe never exhausts the authenticated global bucket.
    for ip_idx in 1..=20u8 {
        let r = client
            .get(format!("{base}/api/v1/does-not-exist-{ip_idx}"))
            .header("host", "localhost")
            .header("x-forwarded-for", format!("198.51.100.{ip_idx}"))
            .bearer_auth("ebp_forged_404_probe")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
    }

    // 3. Concurrent burst of 5 simultaneous POST /pay/{slug} from one IP creates at most
    //    MAX_OPEN_INVOICES_PER_IP (3) open invoices and returns 429 for the remaining 2.
    let sid = shop.id.clone();
    let link = state
        .db
        .call(move |c| {
            pay_links::create(
                c,
                &sid,
                pay_links::CreatePayLink {
                    slug: "shirt".into(),
                    title: "Bitcoin Tee".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("5000".into()),
                    kind: "store".into(),
                    custom_questions: vec![pay_links::CustomQuestion {
                        id: String::new(),
                        label: "Size".into(),
                        kind: "select".into(),
                        options: vec!["S".into(), "M".into(), "L".into()],
                        required: true,
                    }],
                    ..Default::default()
                },
                now_unix(),
            )
        })
        .await
        .unwrap();
    let q_id = link.custom_questions[0].id.clone();
    let q_field = format!("q_{q_id}");
    let q_ver_ok = pay_links::questions_fingerprint(&link.custom_questions);

    // Stale q_ver mismatch must return 409 Conflict (never silently mislabel).
    let stale_q = client
        .post(format!("{base}/pay/shirt"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.40")
        .form(&[("q_ver", "deadbeef00000000"), (q_field.as_str(), "M")])
        .send()
        .await
        .unwrap();
    assert_eq!(stale_q.status(), 409);

    // Fire 5 simultaneous valid submissions from one IP (all within 5/min per-IP limit).
    let mut burst = Vec::new();
    for _ in 0..5 {
        let c = client.clone();
        let url = format!("{base}/pay/shirt");
        let qf = q_field.clone();
        let qv = q_ver_ok.clone();
        burst.push(tokio::spawn(async move {
            c.post(url)
                .header("host", "localhost")
                .header("sec-fetch-site", "same-origin")
                .header("x-forwarded-for", "198.51.100.55")
                .form(&[("q_ver", qv.as_str()), (qf.as_str(), "M")])
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }));
    }
    let mut ok_303 = 0usize;
    let mut blocked_429 = 0usize;
    for h in burst {
        match h.await.unwrap() {
            303 => ok_303 += 1,
            429 => blocked_429 += 1,
            other => panic!("unexpected burst status: {other}"),
        }
    }
    assert_eq!(
        ok_303,
        pay_links::MAX_OPEN_INVOICES_PER_IP,
        "concurrent burst from one IP must create at most MAX_OPEN_INVOICES_PER_IP invoices"
    );
    assert_eq!(blocked_429, 5 - pay_links::MAX_OPEN_INVOICES_PER_IP);

    // 4. Missing-slug waitlist submission returns clean 404 (never 500).
    let missing_wl = client
        .post(format!("{base}/pay/ghost-drop/waitlist"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.60")
        .form(&[("contact_email", "buyer@example.com")])
        .send()
        .await
        .unwrap();
    assert_eq!(missing_wl.status(), 404);

    // 5. Forged credentials with malformed typed query parameters on admin read endpoints
    //    must fail auth (401/404) BEFORE Query<T> parsing (never 400), so they charge
    //    `forged_per_ip` and refund `cred_global`.
    let bad_settlements_q = client
        .get(format!("{base}/api/v1/admin/settlements?limit=notanint"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.70")
        .bearer_auth("ebp_forged_query_probe")
        .send()
        .await
        .unwrap();
    assert!(
        matches!(bad_settlements_q.status().as_u16(), 401 | 404),
        "forged settlements query must fail auth before Query<T>, got {}",
        bad_settlements_q.status()
    );
    let bad_exports_q = client
        .get(format!(
            "{base}/api/v1/admin/exports/monthly.csv?tz=notanint"
        ))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.71")
        .bearer_auth("ebp_forged_query_probe")
        .send()
        .await
        .unwrap();
    assert!(
        matches!(bad_exports_q.status().as_u16(), 401 | 404),
        "forged exports query must fail auth before Query<T>, got {}",
        bad_exports_q.status()
    );

    // 6. Forged credentials hitting session-only braked routes (e.g. POST /admin/backup)
    //    must return 401 BEFORE limit_failed_tries (never 429 on request #6), so
    //    `forged_per_ip` counts every attempt and `cred_global` is refunded.
    for attempt in 1..=10 {
        let r = client
            .post(format!("{base}/admin/backup"))
            .header("host", "localhost")
            .header("x-forwarded-for", "198.51.100.72")
            .header("cookie", "ebp_session=forged_session_token")
            .body("not-even-valid-json")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            401,
            "unauthenticated POST /admin/backup attempt {attempt} must return 401 before limit_failed_tries and JSON parsing"
        );
    }

    // 7. M7: Cross-site subresource/fetch requests to `/admin`, `/admin/x`,
    //    `/admin/session`, `/admin/login`, and `/api/v1/x` must be rejected
    //    with 403 BEFORE consuming the victim IP's anon_per_ip bucket, while
    //    legitimate top-level `GET /admin` document navigations stay allowed.
    let victim_ip = "198.51.100.73";
    let flood_paths = [
        "/admin",
        "/admin/",
        "/admin/x",
        "/admin/session",
        "/api/v1/x",
    ];
    for idx in 0..(ratelimit::ADMIN_API_ANON_PER_IP_PER_MINUTE + 25) {
        let p = flood_paths[idx as usize % flood_paths.len()];
        let r = client
            .get(format!("{base}{p}"))
            .header("host", "localhost")
            .header("x-forwarded-for", victim_ip)
            .header("sec-fetch-site", "cross-site")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "cross-site {p} must return 403");
    }
    let legit_admin_nav = client
        .get(format!("{base}/admin"))
        .header("host", "localhost")
        .header("x-forwarded-for", victim_ip)
        .header("sec-fetch-site", "cross-site")
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-dest", "document")
        .send()
        .await
        .unwrap();
    assert_eq!(
        legit_admin_nav.status(),
        200,
        "top-level cross-site GET /admin document navigation must remain allowed"
    );
    let legit_session = client
        .get(format!("{base}/admin/session"))
        .header("host", "localhost")
        .header("x-forwarded-for", victim_ip)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(
        legit_session.status(),
        200,
        "cross-site flood across /admin* and /api/* must NOT exhaust victim IP's /admin/session bucket"
    );
    let cross_login = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .header("x-forwarded-for", victim_ip)
        .header("sec-fetch-site", "cross-site")
        .json(&serde_json::json!({"password": "wrong"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        cross_login.status(),
        403,
        "cross-site POST /admin/login must return 403 before rate-limit accounting"
    );

    // 8. M6 + L7: Distributed wrong password logins across many distinct IPs
    //    fill the global failure budget (so further wrong guesses get 429), yet
    //    the legitimate owner can STILL sign in with the right password (200);
    //    and unauthenticated `/admin/login/passkey/begin` is never refunded.
    for ip_idx in 1..=(ratelimit::PASSWORD_TRIES_ALL_CLIENTS_PER_MINUTE + 2) {
        let r = client
            .post(format!("{base}/admin/login"))
            .header("host", "localhost")
            .header("x-forwarded-for", format!("198.51.101.{ip_idx}"))
            .json(&serde_json::json!({"password": "wrong password guess"}))
            .send()
            .await
            .unwrap();
        if ip_idx > ratelimit::PASSWORD_TRIES_ALL_CLIENTS_PER_MINUTE {
            assert_eq!(
                r.status(),
                429,
                "wrong login past global failure cap must return 429"
            );
        }
    }
    let owner_login_under_attack = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.101.200")
        .json(&serde_json::json!({"password": "a good long password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        owner_login_under_attack.status(),
        200,
        "owner with valid password must NOT be locked out by distributed failed logins (M6)"
    );

    // Unauthenticated passkey/begin challenges must be capped globally without refund (L7).
    let mut begin_hit_429 = false;
    for ip_idx in 1..=(ratelimit::PASSWORD_TRIES_ALL_CLIENTS_PER_MINUTE + 3) {
        let r = client
            .post(format!("{base}/admin/login/passkey/begin"))
            .header("host", "localhost")
            .header("x-forwarded-for", format!("198.51.102.{ip_idx}"))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        if r.status() == 429 {
            begin_hit_429 = true;
            break;
        }
    }
    assert!(
        begin_hit_429,
        "unauthenticated POST /admin/login/passkey/begin must hit global 429 cap (L7)"
    );
}
