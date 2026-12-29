//! API-level regression tests for the beta-hardening endpoints, served on the
//! real composed router over loopback:
//!   * `POST /api/v1/invoices` idempotency per `order_id`
//!   * `GET /api/v1/unmatched-payments` + `POST .../resolve` (store-scoped)
//!
//! Pattern copied from tests/routes_wiring.rs. If you add API behaviour,
//! extend this file rather than growing routes_wiring.rs.

use std::sync::Arc;

use tokio::net::TcpListener;

use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::invoice;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::routes::{router, AppState};
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::util::now_unix;
use easy_bitcoin_payments::wallet::StubWallet;
use easy_bitcoin_payments::webhook::WebhookEmitter;

/// Sign in as the shop owner (admin page) and return (cookie, csrf). Owner-only
/// actions (webhook settings, key rotation, marking payments handled) need this;
/// the shop's API key is deliberately not enough.
async fn owner_session(base: &str, state: &AppState) -> (String, String) {
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let login = reqwest::Client::new()
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "a good long password"}))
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
    let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    (cookie, csrf)
}

/// Serve the router with setup marked complete; returns (base url, state,
/// store id, api key).
async fn serve() -> (String, AppState, String, String) {
    serve_with(Config::default()).await
}

async fn serve_with(config: Config) -> (String, AppState, String, String) {
    serve_with_rates(config, RateService::new()).await
}

/// Like `serve_with`, with a Bitcoin price already in place (as a refresh would leave it).
async fn serve_with_rates(
    config: Config,
    rates: RateService,
) -> (String, AppState, String, String) {
    let config = Arc::new(config);
    let db = Db::open(":memory:").unwrap();
    let (shop, api_key, _) = db
        .call(|conn| store::create(conn, "Flow Shop", None))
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
        rates: Arc::new(rates),
        wallet: Arc::new(StubWallet::new()),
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
    (base, state, shop.id, api_key)
}

async fn create(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    order: &str,
    sats: i64,
) -> (u16, serde_json::Value) {
    let resp = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(key)
        .json(&serde_json::json!({ "order_id": order, "sats": sats }))
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap())
}

#[tokio::test]
async fn invoice_creation_is_idempotent_per_order_and_amount() {
    let (base, _state, _store, key) = serve().await;
    let client = reqwest::Client::new();

    let (s1, first) = create(&client, &base, &key, "wc-77", 5_000).await;
    assert_eq!(s1, 201);

    // Same order, same amount: the existing open invoice, with 200.
    let (s2, again) = create(&client, &base, &key, "wc-77", 5_000).await;
    assert_eq!(s2, 200);
    assert_eq!(first["id"], again["id"]);

    // Same order, different amount (cart changed): a new invoice.
    let (s3, changed) = create(&client, &base, &key, "wc-77", 6_000).await;
    assert_eq!(s3, 201);
    assert_ne!(first["id"], changed["id"]);

    // Different order: always new.
    let (s4, other) = create(&client, &base, &key, "wc-78", 5_000).await;
    assert_eq!(s4, 201);
    assert_ne!(first["id"], other["id"]);
}

#[tokio::test]
async fn a_retry_after_a_part_payment_gets_the_underpaid_invoice_back() {
    let (base, state, _store, key) = serve().await;
    let client = reqwest::Client::new();

    let (s1, first) = create(&client, &base, &key, "wc-part", 5_000).await;
    assert_eq!(s1, 201);
    let id = first["id"].as_str().unwrap().to_string();
    let part = id.clone();
    state
        .db
        .call(move |conn| {
            conn.execute(
                "UPDATE invoices SET status = 'underpaid', paid_sats = 2000 WHERE id = ?1",
                [&part],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // The shop asks again for the same order: the same invoice, still taking
    // the rest, not a second full-price one.
    let (s2, again) = create(&client, &base, &key, "wc-part", 5_000).await;
    assert_eq!(s2, 200);
    assert_eq!(again["id"].as_str(), Some(id.as_str()));
    assert_eq!(again["status"], "underpaid");
    let count: i64 = state
        .db
        .call(|c| Ok(c.query_row("SELECT COUNT(*) FROM invoices", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(count, 1);

    // A changed amount is still a new invoice, as before.
    let (s3, changed) = create(&client, &base, &key, "wc-part", 6_000).await;
    assert_eq!(s3, 201);
    assert_ne!(changed["id"].as_str(), Some(id.as_str()));
}

#[tokio::test]
async fn the_same_order_asked_for_at_the_same_moment_makes_one_invoice() {
    let (base, state, _store, key) = serve().await;
    let client = reqwest::Client::new();

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (client, base, key) = (client.clone(), base.clone(), key.clone());
        tasks.push(tokio::spawn(async move {
            create(&client, &base, &key, "wc-double-click", 5_000).await
        }));
    }
    let mut ids = std::collections::HashSet::new();
    let mut created = 0;
    for task in tasks {
        let (status, body) = task.await.unwrap();
        assert!(status == 200 || status == 201, "status {status}: {body}");
        if status == 201 {
            created += 1;
        }
        ids.insert(body["id"].as_str().unwrap().to_string());
    }
    assert_eq!(created, 1, "exactly one request creates the invoice");
    assert_eq!(ids.len(), 1, "everyone is handed the same invoice");
    let count: i64 = state
        .db
        .call(|c| Ok(c.query_row("SELECT COUNT(*) FROM invoices", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn unmatched_payments_can_be_listed_and_resolved_by_their_store_only() {
    let (base, state, store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // An expired invoice that then received a late payment.
    state
        .db
        .call(move |conn| {
            invoice::insert(
                conn,
                &invoice::NewInvoice {
                    id: "inv_late".to_string(),
                    store_id,
                    order_id: Some("wc-late".to_string()),
                    amount_sats: 1000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qlate".to_string(),
                    expires_at: now_unix() - 10,
                    confs_required: 1,
                    metadata_json: "{}".to_string(),
                },
            )?;
            invoice::expire_if_due(conn, "inv_late")?;
            invoice::record_unmatched(
                conn,
                &invoice::UnmatchedInput {
                    address: "ark1qlate",
                    rail: "ark",
                    amount_sats: 1000,
                    vtxo_id: Some("v_late"),
                    txid: None,
                    detected_at: 1,
                    reason_override: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Unauthenticated: rejected.
    let anon = client
        .get(format!("{base}/api/v1/unmatched-payments"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);
    // The shop's key cannot read it either: only the owner (admin page) can.
    let by_shop_key = client
        .get(format!("{base}/api/v1/unmatched-payments"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(by_shop_key.status(), 401);

    let rows: Vec<serde_json::Value> = client
        .get(format!("{base}/api/v1/unmatched-payments"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["order_id"], "wc-late");
    assert_eq!(rows[0]["reason"], "invoice_expired");
    assert!(rows[0]["resolved_at"].is_null());

    let id = rows[0]["id"].as_str().unwrap().to_string();
    // The shop's key cannot hide a payment; only the owner (admin page) can.
    let by_key = client
        .post(format!("{base}/api/v1/unmatched-payments/{id}/resolve"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(by_key.status(), 401);
    let resolved = client
        .post(format!("{base}/api/v1/unmatched-payments/{id}/resolve"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(resolved.status(), 200);

    let rows: Vec<serde_json::Value> = client
        .get(format!("{base}/api/v1/unmatched-payments"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!rows[0]["resolved_at"].is_null(), "row is marked resolved");

    // A second store's key cannot read or resolve the first store's rows.
    let (_, other_key, _) = state
        .db
        .call(|conn| store::create(conn, "Other Shop", None))
        .await
        .unwrap();
    let theirs = client
        .get(format!("{base}/api/v1/unmatched-payments"))
        .header("host", "localhost")
        .bearer_auth(&other_key)
        .send()
        .await
        .unwrap();
    assert_eq!(theirs.status(), 401);
    let cross = client
        .post(format!("{base}/api/v1/unmatched-payments/{id}/resolve"))
        .header("host", "localhost")
        .bearer_auth(&other_key)
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 401);
}

#[tokio::test]
async fn setup_token_guards_wizard_writes_but_not_reads() {
    let (base, _state, _store, _key) = serve_with(Config {
        setup_token: Some("s3cret".to_string()),
        ..Config::default()
    })
    .await;
    let client = reqwest::Client::new();

    // Reads stay open so the wizard page can load and show progress.
    let status = client
        .get(format!("{base}/setup/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), 200);

    // Writes without the token: 401 setup_token_required.
    let denied = client
        .post(format!("{base}/setup/wallet/mnemonic"))
        .header("host", "localhost")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
    let body: serde_json::Value = denied.json().await.unwrap();
    assert_eq!(body["error"], "setup_token_required");

    // Wrong token: same.
    let wrong = client
        .post(format!("{base}/setup/wallet/mnemonic"))
        .header("host", "localhost")
        .header("x-ebp-setup-token", "nope")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);

    // Right token: the guard lets it through (the handler then answers on
    // its own terms; here setup is already complete, so not 401).
    let ok = client
        .post(format!("{base}/setup/wallet/mnemonic"))
        .header("host", "localhost")
        .header("x-ebp-setup-token", "s3cret")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_ne!(ok.status(), 401);
}

#[tokio::test]
async fn the_doctor_report_shows_the_facts_and_leaves_out_addresses_and_secrets() {
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n-s3cret-token".to_string()),
        public_base_url: "https://pay.myshop.example".to_string(),
        ..Config::default()
    })
    .await;
    let ark = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    state
        .db
        .call(move |c| {
            c.execute(
                "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
                 VALUES ('t1', 'sweep_ark', 39622, ?1, 'failed', ?2, 1795000000)",
                rusqlite::params![ark, format!("barkd refused sending to {ark} from pay.myshop.example")],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let r = client
        .get(format!("{base}/api/v1/admin/doctor"))
        .header("host", "localhost")
        .bearer_auth("adm1n-s3cret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
    let text = r.text().await.unwrap();
    for want in [
        "DOCTOR REPORT",
        "Version: ",
        "Public address uses https: yes",
        "39622 sats failed",
        "barkd refused sending to <address> from <server address>",
        "Payment check every:",
        "Pay Pages turned on: no",
        "Coin renewals: automatic (handled by barkd)",
        "Payments recorded: 0",
        "Connections and privacy",
        "Price sources configured: mempool, blockchain, kraken, coinbase, bullbitcoin",
        "Price sources that answered last time: none yet",
        "Update check: on (one cached request to the public releases page)",
        "Phone alerts: not set up",
        "Branta wallet checkmark: off",
        "No other outside services are contacted by EBP",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    for never in [
        ark,
        "pay.myshop.example",
        "adm1n-s3cret-token",
        "Renew coins this early",
    ] {
        assert!(!text.contains(never), "{never:?} leaked:\n{text}");
    }
    let r = client
        .get(format!("{base}/api/v1/admin/doctor"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "only for the signed-in owner");
}

#[tokio::test]
async fn help_answer_book_is_owner_only_searchable_and_maps_warnings_to_topics() {
    let client = reqwest::Client::new();
    let (base, state, _store, store_key) = serve_with(Config {
        admin_token: Some("adm1n-help-token".to_string()),
        ..Config::default()
    })
    .await;

    // No admin credential, wrong token and a shop API key are all refused.
    let anon = client
        .get(format!("{base}/api/v1/admin/help"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);
    let as_store = client
        .get(format!("{base}/api/v1/admin/help"))
        .header("host", "localhost")
        .bearer_auth(&store_key)
        .send()
        .await
        .unwrap();
    assert_eq!(as_store.status(), 401);

    // Browsing all answers: versioned, every topic has a cause and explicit
    // step places, and every warning class maps to one of them.
    let all: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/help"))
        .header("host", "localhost")
        .bearer_auth("adm1n-help-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all["version"], env!("CARGO_PKG_VERSION"));
    let total = all["total"].as_u64().unwrap();
    assert_eq!(all["count"].as_u64().unwrap(), total);
    assert_eq!(all["topics"].as_array().unwrap().len() as u64, total);
    assert_eq!(all["index"].as_array().unwrap().len() as u64, total);
    assert!(total >= 25, "expected a real answer book, got {total}");
    for t in all["topics"].as_array().unwrap() {
        assert!(t["id"].is_string() && t["title"].is_string());
        assert!(t["cause"].as_str().is_some_and(|c| !c.is_empty()));
        let steps = t["steps"].as_array().expect("steps");
        assert!(!steps.is_empty());
        for step in steps {
            let place = step["place"].as_str().unwrap();
            assert!(
                ["On your ", "On the ", "At your ", "In your "]
                    .iter()
                    .any(|p| place.starts_with(p)),
                "step place must say where: {place}"
            );
        }
        if let Some(action) = t["existing_action"].as_str() {
            assert!(action.contains("On your ") || action.contains("On the "));
        }
    }
    let warnings = all["warnings"].as_array().unwrap();
    for id in [
        "backup",
        "payout",
        "transfer_unknown",
        "wallet_down",
        "payout_requested",
        "own_address_problem",
    ] {
        let w = warnings
            .iter()
            .find(|w| w["id"] == id)
            .unwrap_or_else(|| panic!("missing warning mapping for {id}"));
        let topic = w["topic"].as_str().unwrap();
        assert!(
            all["topics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == topic),
            "{id} maps to missing topic {topic}"
        );
    }

    // Search runs in Rust and ranks the matching answer first.
    let found: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/help"))
        .query(&[("q", "How do I cancel a pending payout change?")])
        .header("host", "localhost")
        .bearer_auth("adm1n-help-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(found["count"].as_u64().unwrap() >= 1);
    assert_eq!(found["topics"][0]["id"], "payout-address");
    assert!(found["topics"][0]["existing_action"]
        .as_str()
        .unwrap()
        .contains("Cancel the pending change"));

    // A topic or emitted warning id opens its article directly.
    let by_topic: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/help"))
        .query(&[("topic", "backup")])
        .header("host", "localhost")
        .bearer_auth("adm1n-help-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_topic["topics"][0]["id"], "backup");
    assert!(by_topic["topics"][0].get("ai_prompts").is_none());
    let wb: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/help"))
        .query(&[("topic", "website-button")])
        .header("host", "localhost")
        .bearer_auth("adm1n-help-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wb["topics"][0]["id"], "website-button");
    assert!(
        wb["topics"][0]["ai_prompts"]
            .as_array()
            .is_some_and(|a| a.len() >= 2),
        "website-button should include additive ai_prompts: {wb}"
    );
    let by_warning: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/help"))
        .query(&[("warning", "own_address_problem")])
        .header("host", "localhost")
        .bearer_auth("adm1n-help-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_warning["topics"][0]["id"], "own-domain");
    assert!(
        by_warning["topics"][0]["ai_prompts"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "own-domain should include an additive ai_prompt: {by_warning}"
    );

    // A query with no known words is a plain empty result, not an error or guess.
    let none: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/help"))
        .query(&[("q", "zzzzqqqq nothinglikethis")])
        .header("host", "localhost")
        .bearer_auth("adm1n-help-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(none["count"], 0);
    assert_eq!(none["topics"].as_array().unwrap().len(), 0);

    // A signed-in admin session may read it too (same rule as the status card).
    let (cookie, _csrf) = owner_session(&base, &state).await;
    let via_session: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/help"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(via_session["total"], all["total"]);

    // Home's status check rows carry the additive help_topic field for the
    // "What does this mean?" link, and it agrees with the warning map.
    let status: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n-help-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let checks = status["checks"].as_array().expect("checks");
    assert!(!checks.is_empty());
    for c in checks {
        let id = c["id"].as_str().unwrap();
        let expected = warnings
            .iter()
            .find(|w| w["id"] == id && w["kind"] == "home_check")
            .unwrap_or_else(|| panic!("unmapped Home check id {id}"))["topic"]
            .as_str()
            .unwrap();
        assert_eq!(c["help_topic"], expected, "check {id}");
    }
}

#[tokio::test]
async fn accounting_exports_value_payments_by_their_kept_price_and_leave_the_old_files_alone() {
    let client = reqwest::Client::new();
    let (base, state, store_id, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    let at = 1_795_000_000_i64; // 18 November 2026
    state
        .db
        .call(move |c| {
            for (id, sats, paid, fiat) in [
                ("inv_a", 25_000_i64, 25_000_i64, Some(("USD", "16.75", "67000.00"))),
                ("inv_b", 25_000, 10_000, Some(("USD", "16.75", "67000.00"))),
                ("inv_c", 30_000, 30_000, Some(("EUR", "18.60", "62000.00"))),
                ("inv_d", 5_000, 5_000, None),
                ("inv_e", 5_000, 0, Some(("USD", "3.35", "67000.00"))),
            ] {
                invoice::insert(
                    c,
                    &invoice::NewInvoice {
                        id: id.to_string(),
                        store_id: store_id.clone(),
                        order_id: Some(format!("wc-{id}")),
                        amount_sats: sats,
                        fiat_currency: fiat.map(|f| f.0.to_string()),
                        fiat_amount: fiat.map(|f| f.1.to_string()),
                        rate: fiat.map(|f| f.2.to_string()),
                        rate_source: None,
                        rate_locked_at: None,
                        ark_address: format!("ark1q{id}"),
                        expires_at: at + 1200,
                        confs_required: 1,
                        metadata_json: "{}".to_string(),
                    },
                )?;
                c.execute(
                    "UPDATE invoices SET paid_sats = ?1, paid_at = ?2, created_at = ?2 WHERE id = ?3",
                    rusqlite::params![paid, at, id],
                )?;
            }
            c.execute(
                "INSERT INTO settlements (id, kind, amount_sats, destination, status, created_at)
                 VALUES ('t1', 'sweep_ark', 40000, 'ark1testdestination', 'broadcast', ?1)",
                [at + 60],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let get = |path: &str, token: &str| {
        client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .bearer_auth(token)
            .send()
    };

    assert_eq!(
        get("/api/v1/admin/exports/summary", "wrong")
            .await
            .unwrap()
            .status(),
        401
    );
    let summary: serde_json::Value = get("/api/v1/admin/exports/summary", "adm1n")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(summary["payments"], 4);
    assert_eq!(summary["without_price"], 1);
    assert_eq!(summary["currencies"][0]["code"], "USD");
    // In dollars the euro payment and the one made in sats would be estimates.
    assert_eq!(summary["currencies"][0]["estimated"], 2);
    assert_eq!(summary["currencies"][0]["not_valued"], 0);

    let qb = get(
        "/api/v1/admin/exports/quickbooks.csv?dates=us&tz=0",
        "adm1n",
    )
    .await
    .unwrap();
    assert_eq!(qb.status(), 200);
    // Every payment is in the file: two at the price they were made at, and two
    // (the euro one and the one made in sats) as labelled estimates.
    assert_eq!(qb.headers()["x-ebp-included"], "4");
    assert_eq!(qb.headers()["x-ebp-estimated"], "2");
    assert_eq!(qb.headers()["x-ebp-without-price"], "0");
    assert!(qb.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains("ebp-quickbooks-usd.csv"));
    let text = qb.text().await.unwrap();
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows[0], "Date,Description,Amount");
    assert!(
        rows.iter()
            .any(|r| r.starts_with("11/18/2026,") && r.ends_with(",16.75")),
        "{text}"
    );
    assert!(
        rows.iter().any(|r| r.ends_with(",6.70")),
        "part paid at the kept price: {text}"
    );
    // 30,000 sats at the 67,000 on record, and 5,000 sats made in sats.
    assert!(
        rows.iter()
            .any(|r| r.ends_with(",20.10") && r.contains("estimated value: please check")),
        "{text}"
    );
    assert!(
        rows.iter()
            .any(|r| r.ends_with(",3.35") && r.contains("estimated value: please check")),
        "{text}"
    );
    assert_eq!(
        text.matches("estimated value: please check").count(),
        2,
        "only the guesses are labelled: {text}"
    );
    assert!(
        text.contains("67000.00 USD per bitcoin"),
        "an estimate says which price it used: {text}"
    );

    let xero = get("/api/v1/admin/exports/xero.csv?currency=eur", "adm1n")
        .await
        .unwrap();
    assert_eq!(xero.headers()["x-ebp-included"], "4");
    assert_eq!(xero.headers()["x-ebp-estimated"], "3");
    let text = xero.text().await.unwrap();
    assert!(text.starts_with("Date,Amount,Payee,Description,Reference"));
    assert!(text.contains("2026-11-18,18.60,"), "{text}");
    assert!(
        text.contains("2026-11-18,15.50,"),
        "25,000 sats at 62,000: {text}"
    );

    // No pound price is on record anywhere: every payment is still in the file,
    // with the amount left blank and a note to look the price up.
    let gbp = get("/api/v1/admin/exports/quickbooks.csv?currency=GBP", "adm1n")
        .await
        .unwrap();
    assert_eq!(gbp.headers()["x-ebp-included"], "4");
    assert_eq!(gbp.headers()["x-ebp-estimated"], "0");
    assert_eq!(gbp.headers()["x-ebp-without-price"], "4");
    let text = gbp.text().await.unwrap();
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows.len(), 5, "{text}");
    assert!(
        rows[1..]
            .iter()
            .all(|r| r.contains("value not found: please look up the price") && r.ends_with(',')),
        "{text}"
    );

    // The older "estimates to check" file is gone: each estimate says which price
    // it used in the file itself.
    assert_eq!(
        get("/api/v1/admin/exports/estimates.csv", "adm1n")
            .await
            .unwrap()
            .status(),
        404
    );

    let monthly = get("/api/v1/admin/exports/monthly.csv?currency=USD", "adm1n")
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        monthly.contains("2026-11,4,70000,23.45,USD,1,1,5000,1,40000,2,23.45,46.90,0,0"),
        "{monthly}"
    );

    // Limits and mistakes.
    let none = get(
        "/api/v1/admin/exports/quickbooks.csv?from=2026-12-01",
        "adm1n",
    )
    .await
    .unwrap()
    .text()
    .await
    .unwrap();
    assert_eq!(none.trim(), "Date,Description,Amount");
    for bad in [
        "quickbooks.csv?currency=dollars",
        "quickbooks.csv?from=yesterday",
    ] {
        let r = get(&format!("/api/v1/admin/exports/{bad}"), "adm1n")
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{bad}");
    }
    assert_eq!(
        get("/api/v1/admin/exports/other.csv", "adm1n")
            .await
            .unwrap()
            .status(),
        404
    );

    // The older payments file keeps its exact columns.
    let old = get("/api/v1/admin/settlements.csv", "adm1n")
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(old.starts_with("\u{feff}date,type,group,amount_sats,status,destination,txid,fiat_currency,fiat_amount,rate,rate_source,note"));
}

#[tokio::test]
async fn a_held_back_transfer_shows_as_sent_once_a_later_transfer_went_out() {
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    state
        .db
        .call(|c| {
            for (id, kind, sats, status, at) in [
                ("w1", "sweep_ark", 168_i64, "waiting", 1_000_i64),
                ("s1", "sweep_ark", 16_339, "broadcast", 2_000),
                ("w2", "sweep_onchain", 900, "waiting", 3_000),
                ("f1", "sweep_ark", 500, "failed", 4_000),
            ] {
                c.execute(
                    "INSERT INTO settlements (id, kind, amount_sats, destination, status, created_at)
                     VALUES (?1,?2,?3,'ark1testdestination',?4,?5)",
                    rusqlite::params![id, kind, sats, status, at],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let list: Vec<serde_json::Value> = client
        .get(format!("{base}/api/v1/admin/settlements?group=transfers"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let later = |sats: i64| {
        list.iter()
            .find(|x| x["amount_sats"] == sats)
            .map(|x| {
                (
                    x["status"].as_str().unwrap().to_string(),
                    x["sent_later"].as_bool().unwrap(),
                )
            })
            .unwrap()
    };
    assert_eq!(
        later(168),
        ("waiting".into(), true),
        "a later transfer went out"
    );
    assert_eq!(
        later(900),
        ("waiting".into(), false),
        "nothing has gone out since (a failure does not count)"
    );
    assert_eq!(later(16_339), ("broadcast".into(), false));
    assert_eq!(later(500), ("failed".into(), false));

    // Home's status answer (which the doctor report is made from) says it too.
    let status: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let held = |sats: i64| {
        status["recent_settlements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["amount_sats"] == sats)
            .map(|x| x["sent_later"].as_bool().unwrap())
            .unwrap()
    };
    assert!(held(168), "{status}");
    assert!(!held(900) && !held(16_339), "{status}");

    // The transfers file says the same, in a new last column; `status` is as it was.
    let csv = client
        .get(format!("{base}/api/v1/admin/settlements.csv"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let row = |sats: &str| {
        csv.lines()
            .find(|l| l.contains(&format!(",{sats},")))
            .unwrap_or_else(|| panic!("no row for {sats}: {csv}"))
            .to_string()
    };
    assert!(csv.lines().next().unwrap().ends_with(",note,sent_later"));
    assert!(
        row("168").contains(",waiting,") && row("168").ends_with(",Sent later"),
        "{csv}"
    );
    assert!(row("900").ends_with(','), "still waiting: {csv}");
    assert!(row("16339").ends_with(','), "{csv}");
    assert!(row("500").ends_with(','), "{csv}");
}

#[tokio::test]
async fn the_transfers_file_lists_transfers_and_upkeep_oldest_first_and_needs_the_admin() {
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    state
        .db
        .call(|c| {
            for (id, kind, sats, dest, status, detail, at) in [
                ("t2", "sweep_ark", 150_000_i64, "ark1testdestination", "broadcast", None, 2_000_i64),
                ("t1", "renew", 4_000, "ark1testdestination", "broadcast", None, 1_000),
                ("t3", "sweep_onchain", 60_000, "bc1qtestdestination", "failed", Some("=HYPERLINK(\"x\")"), 3_000),
            ] {
                c.execute(
                    "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    rusqlite::params![id, kind, sats, dest, status, detail, at],
                )?;
            }
            c.execute(
                "UPDATE settlements SET fiat_currency='USD', fiat_amount='90.00', rate='60000.00', rate_source='median(a)' WHERE id='t2'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let no = client
        .get(format!("{base}/api/v1/admin/settlements.csv"))
        .header("host", "localhost")
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(no.status(), 401);

    let res = client
        .get(format!("{base}/api/v1/admin/settlements.csv"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/csv"));
    assert_eq!(res.headers()["cache-control"], "no-store");
    let csv = res.text().await.unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert!(lines[0].ends_with("date,type,group,amount_sats,status,destination,txid,fiat_currency,fiat_amount,rate,rate_source,note,sent_later"));
    assert_eq!(lines.len(), 4, "a header and three rows: {csv}");
    assert!(lines[1].contains("Routine wallet upkeep,routine upkeep,4000,broadcast"));
    assert!(
        lines[2].contains("Transfer to your wallet (Ark),transfer to your wallet,150000,broadcast")
    );
    // The line that was written with a price carries it; older lines are blank.
    assert!(
        lines[2].contains(",ark1testdestination,,USD,90.00,60000.00,median(a),"),
        "{csv}"
    );
    assert!(lines[1].contains(",ark1testdestination,,,,,,"), "{csv}");
    assert!(lines[3].contains("Transfer to your wallet (on-chain)"));
    assert!(
        !csv.contains(",=HYPERLINK") && !csv.contains("\"=HYPERLINK"),
        "a formula in a note is defused: {csv}"
    );
}

#[tokio::test]
async fn admin_status_needs_the_admin_token_and_is_hidden_without_one() {
    let client = reqwest::Client::new();

    // No admin token configured: the endpoint does not exist.
    let (base, _s, _store, _key) = serve().await;
    let hidden = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("anything")
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), 404);

    // Configured: wrong token 401, right token 200 with counters even though
    // barkd is not configured (wallet section just reports an error).
    let (base, _s, _store, store_key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    let wrong = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("nope")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    // A store API key is not an admin credential.
    let as_store = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth(&store_key)
        .send()
        .await
        .unwrap();
    assert_eq!(as_store.status(), 401);

    let ok: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["counters"]["unmatched_payments_open"], 0);
    assert_eq!(ok["counters"]["webhooks_failed"], 0);
    assert!(ok["wallet"]["error"].is_string());
    // The plain-language checklist: no wallet configured and a plain-http
    // address are both reported as problems, worst first.
    let checks = ok["checks"].as_array().expect("checks array");
    assert_eq!(checks[0]["level"], "bad");
    let level_of = |id: &str| {
        checks
            .iter()
            .find(|c| c["id"] == id)
            .map(|c| c["level"].clone())
    };
    assert_eq!(level_of("wallet"), Some(serde_json::json!("bad")));
    // The test harness serves on localhost: flagged as a warning, not an alarm.
    assert_eq!(level_of("https"), Some(serde_json::json!("warn")));
}

#[tokio::test]
async fn there_is_no_on_chain_way_to_pay_and_no_combined_code() {
    let client = reqwest::Client::new();
    let (base, _s, _store, key) = serve().await;
    let (_, inv) = create(&client, &base, &key, "wc-oc", 2_000).await;
    // The API and the checkout page's data carry an Ark address (and a Lightning
    // invoice when there is one), and nothing about regular Bitcoin.
    assert!(inv["ark_address"].is_string());
    assert!(inv.get("onchain_address").is_none());
    let id = inv["id"].as_str().unwrap();
    let co: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(co["ark_address"].is_string());
    for gone in ["onchain_enabled", "onchain_address", "bip321"] {
        assert!(co.get(gone).is_none(), "{gone} must not be offered");
    }
    let st: serde_json::Value = client
        .get(format!("{base}/i/{id}/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for gone in ["onchain_confirmations", "onchain_confirmations_required"] {
        assert!(st.get(gone).is_none(), "{gone} must not be offered");
    }
}

#[tokio::test]
async fn a_waiting_checkout_page_hears_about_a_payment_at_once() {
    use std::time::{Duration, Instant};
    let (base, state, _store, key) = serve().await;
    let client = reqwest::Client::new();
    let (_, inv) = create(&client, &base, &key, "wc-wait", 3_000).await;
    let id = inv["id"].as_str().unwrap().to_string();
    let url = format!("{base}/i/{id}/status");
    let ask = |q: &str| {
        let (client, url) = (client.clone(), format!("{url}?{q}"));
        async move {
            let t = Instant::now();
            let v: serde_json::Value = client
                .get(url)
                .header("host", "localhost")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            (v, t.elapsed())
        }
    };

    // The page shows something else already: answered at once.
    let (v, took) = ask("wait=20&seen=underpaid&got=0").await;
    assert_eq!(v["status"], "pending");
    assert!(took < Duration::from_secs(2), "{took:?}");
    // No wait asked for: answered at once, as older pages expect.
    let (v, took) = ask("").await;
    assert_eq!(v["status"], "pending");
    assert!(took < Duration::from_secs(2), "{took:?}");

    // Pending invoice with no change: held until the short wait runs out.
    let (v, took) = ask("wait=1&seen=pending&got=0").await;
    assert_eq!(v["status"], "pending");
    assert!(took >= Duration::from_millis(900), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");

    // Nothing changed: held, then answered the moment the invoice is paid.
    let waiting = tokio::spawn(ask("wait=20&seen=pending&got=0"));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!waiting.is_finished(), "held while nothing changed");
    let paid = id.clone();
    state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 3000 WHERE id = ?1",
                [&paid],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    easy_bitcoin_payments::wake::invoice_changed();
    let (v, took) = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("answered once paid")
        .unwrap();
    assert_eq!(v["status"], "paid");
    assert_eq!(v["received_sats"], 3000);
    assert!(took < Duration::from_secs(5), "{took:?}");

    // Terminal invoice can never change again: answered immediately (never holds a waiter slot).
    let (v, took) = ask("wait=20&seen=paid&got=3000").await;
    assert_eq!(v["status"], "paid");
    assert!(took < Duration::from_secs(2), "{took:?}");
}

#[tokio::test]
async fn an_open_invoice_on_the_invoices_tab_hears_about_a_payment_at_once() {
    use std::time::{Duration, Instant};
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve().await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let on = client
        .post(format!("{base}/api/v1/admin/invoices/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(on.status(), 200);
    let made: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/invoices"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({"sats": 3_000}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = made["id"].as_str().unwrap().to_string();
    let url = format!("{base}/api/v1/admin/invoices/{id}");
    let ask = |q: &str| {
        let (client, url, cookie) = (client.clone(), format!("{url}?{q}"), cookie.clone());
        async move {
            let t = Instant::now();
            let res = client
                .get(url)
                .header("host", "localhost")
                .header("cookie", cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), 200);
            let v: serde_json::Value = res.json().await.unwrap();
            (v, t.elapsed())
        }
    };

    // The page shows something else already: answered at once.
    let (v, took) = ask("wait=15&seen=underpaid&got=0").await;
    assert_eq!(v["status"], "pending");
    assert!(took < Duration::from_secs(2), "{took:?}");
    // No wait asked for: answered at once, as before.
    let (v, took) = ask("").await;
    assert_eq!(v["status"], "pending");
    assert!(took < Duration::from_secs(2), "{took:?}");

    // Nothing changed: held, then answered the moment the invoice is paid.
    let waiting = tokio::spawn(ask("wait=15&seen=pending&got=0"));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!waiting.is_finished(), "held while nothing changed");
    let paid = id.clone();
    state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 3000 WHERE id = ?1",
                [&paid],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    easy_bitcoin_payments::wake::invoice_changed();
    let (v, took) = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("answered once paid")
        .unwrap();
    assert_eq!(v["status"], "paid");
    assert_eq!(v["paid_sats"], 3000);
    assert!(took < Duration::from_secs(5), "{took:?}");

    // Nothing changes: answered when the wait runs out (never longer than 15 seconds, however
    // long the page asks for).
    let (v, took) = ask("wait=1&seen=paid&got=3000").await;
    assert_eq!(v["status"], "paid");
    assert!(took >= Duration::from_millis(900), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    // No sign-in is refused, as before.
    let no_cookie = client
        .get(format!("{url}?wait=1&seen=paid&got=3000"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(no_cookie.status(), 401);
}

#[tokio::test]
async fn every_response_carries_browser_hardening_headers() {
    let (base, _s, _store, _key) = serve().await;
    let client = reqwest::Client::new();
    // A page that shows secrets, an API route, and a 404 all get them.
    for path in [
        "/setup",
        "/setup/status",
        "/api/v1/health",
        "/no/such/route",
    ] {
        let resp = client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        let h = resp.headers();
        assert_eq!(h["x-frame-options"], "DENY", "{path}");
        assert_eq!(h["x-content-type-options"], "nosniff", "{path}");
        assert_eq!(h["referrer-policy"], "no-referrer", "{path}");
        assert!(
            h["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'"),
            "{path}"
        );
    }
}

// The cross-origin headers: on every kind of answer (a page, a script, an image, an API
// answer, a 404). The pages are tested in real browsers by tests/e2e/cross_origin_headers.py.
#[tokio::test]
async fn every_response_says_same_origin_for_opener_and_resource_policy() {
    let (base, _s, _store, _key) = serve().await;
    let client = reqwest::Client::new();
    for path in [
        "/setup",
        "/admin",
        "/i/whatever",
        "/assets/checkout.js",
        "/assets/dashboard.css",
        "/assets/mascot/dj.png",
        "/setup/status",
        "/api/v1/health",
        "/no/such/route",
    ] {
        let resp = client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        let h = resp.headers();
        assert_eq!(h["cross-origin-opener-policy"], "same-origin", "{path}");
        assert_eq!(h["cross-origin-resource-policy"], "same-origin", "{path}");
        // And the older ones are still there next to them.
        assert_eq!(h["x-frame-options"], "DENY", "{path}");
        assert!(h.contains_key("content-security-policy"), "{path}");
    }
}

#[tokio::test]
async fn webhook_config_and_key_rotation() {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let put = |body: serde_json::Value, key: String| {
        let client = client.clone();
        let base = base.clone();
        let (cookie, csrf) = (cookie.clone(), csrf.clone());
        async move {
            // `key` is the shop's API key; webhook settings ignore it and need
            // the owner's session.
            let _ = key;
            client
                .put(format!("{base}/api/v1/stores/webhook"))
                .header("host", "localhost")
                .header("cookie", cookie)
                .header("x-ebp-csrf", csrf)
                .json(&body)
                .send()
                .await
                .unwrap()
        }
    };

    // A shop's API key cannot change where notifications go, or replace itself.
    let by_key = client
        .put(format!("{base}/api/v1/stores/webhook"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .json(&serde_json::json!({ "url": "https://evil.example.com/x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(by_key.status(), 401);
    let by_key = client
        .post(format!("{base}/api/v1/stores/rotate-key"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(by_key.status(), 401);

    // Missing admin password is refused even with a valid owner session.
    let no_pw = put(
        serde_json::json!({ "url": "https://shop.example.com/hook" }),
        key.clone(),
    )
    .await;
    assert_eq!(no_pw.status(), 400);

    // Unsafe targets are refused.
    let bad = put(
        serde_json::json!({
            "url": "http://169.254.169.254/x",
            "admin_password": "a good long password"
        }),
        key.clone(),
    )
    .await;
    assert_eq!(bad.status(), 400);

    // First valid URL issues a secret, shown once.
    let ok = put(
        serde_json::json!({
            "url": "https://shop.example.com/hook",
            "admin_password": "a good long password"
        }),
        key.clone(),
    )
    .await;
    assert_eq!(ok.status(), 200);
    let v: serde_json::Value = ok.json().await.unwrap();
    let first = v["webhook_secret"].as_str().unwrap().to_string();
    assert!(first.starts_with("whsec_"));

    // Changing the URL alone keeps the secret (no new secret returned).
    let same = put(
        serde_json::json!({
            "url": "https://shop.example.com/other",
            "admin_password": "a good long password"
        }),
        key.clone(),
    )
    .await;
    let v: serde_json::Value = same.json().await.unwrap();
    assert!(v["webhook_secret"].is_null());

    // Explicit rotation issues a different one.
    let rot = put(
        serde_json::json!({
            "url": "https://shop.example.com/other",
            "rotate_secret": true,
            "admin_password": "a good long password"
        }),
        key.clone(),
    )
    .await;
    let v: serde_json::Value = rot.json().await.unwrap();
    assert_ne!(v["webhook_secret"].as_str().unwrap(), first);

    // Key rotation (by the owner): requires admin password; new key works, old key is dead.
    let no_pw_rot = client
        .post(format!("{base}/api/v1/stores/rotate-key"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_pw_rot.status(), 400);
    let r = client
        .post(format!("{base}/api/v1/stores/rotate-key"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "admin_password": "a good long password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let new_key = r.json::<serde_json::Value>().await.unwrap()["api_key"]
        .as_str()
        .unwrap()
        .to_string();
    let list = |k: String| {
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .get(format!("{base}/api/v1/invoices?limit=1"))
                .header("host", "localhost")
                .bearer_auth(k)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(list(key).await, 401);
    assert_eq!(list(new_key).await, 200);
}

#[tokio::test]
async fn invoice_inputs_are_bounded_and_unmatched_list_paginates() {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, _csrf) = owner_session(&base, &state).await;
    let long = "x".repeat(129);
    let (status, _) = create(&client, &base, &key, &long, 1000).await;
    assert_eq!(status, 400, "order_id over 128 bytes is rejected");

    let big = serde_json::json!({ "pad": "y".repeat(5000) });
    let resp = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .json(&serde_json::json!({ "order_id": "ok", "sats": 1000, "metadata": big }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "metadata over 4096 bytes is rejected");

    let page = client
        .get(format!("{base}/api/v1/unmatched-payments?limit=1&offset=0"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
}

#[tokio::test]
async fn one_payment_request_cannot_exceed_the_servers_size_limit() {
    let (base, _state, _store_id, key) = serve_with(Config {
        max_invoice_sats: 50_000,
        ..Config::default()
    })
    .await;
    let client = reqwest::Client::new();
    let (status, ok) = create(&client, &base, &key, "at-limit", 50_000).await;
    assert_eq!(status, 201, "exactly the limit is fine: {ok}");
    let (status, body) = create(&client, &base, &key, "over-limit", 50_001).await;
    assert_eq!(status, 400, "{body}");
    let msg = body.to_string();
    assert!(
        msg.contains("larger than this server accepts") && msg.contains("EBP_MAX_INVOICE_SATS"),
        "plain words plus the knob: {msg}"
    );
}

#[tokio::test]
async fn one_shop_key_cannot_flood_the_server_with_payment_requests() {
    let (base, _state, _store_id, key) = serve_with(Config {
        invoice_rate_limit_per_min: 3,
        ..Config::default()
    })
    .await;
    let client = reqwest::Client::new();
    for i in 0..3 {
        let (status, body) = create(&client, &base, &key, &format!("burst-{i}"), 1000).await;
        assert_eq!(status, 201, "request {i}: {body}");
    }
    let resp = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .json(&serde_json::json!({ "order_id": "burst-3", "sats": 1000 }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "rate_limited", "{body}");

    // Another shop is not slowed down by this one.
    let (other_base, _s, _id, other_key) = serve_with(Config {
        invoice_rate_limit_per_min: 3,
        ..Config::default()
    })
    .await;
    let (status, _) = create(&client, &other_base, &other_key, "fine", 1000).await;
    assert_eq!(status, 201);

    // 0 turns the limit off.
    let (base0, _s0, _id0, key0) = serve_with(Config {
        invoice_rate_limit_per_min: 0,
        ..Config::default()
    })
    .await;
    for i in 0..8 {
        let (status, _) = create(&client, &base0, &key0, &format!("free-{i}"), 1000).await;
        assert_eq!(status, 201);
    }
}

#[tokio::test]
async fn qr_script_is_served_same_origin_and_checkout_uses_it() {
    let (base, _state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    let js = client
        .get(format!("{base}/assets/qr.js"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(js.status(), 200);
    assert!(js.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("application/javascript"));
    assert!(js.text().await.unwrap().contains("ebpQrSvg"));
}

/// True if `html` has an inline event handler such as ` onclick="`.
fn has_inline_handler(html: &str) -> bool {
    html.match_indices(" on").any(|(i, _)| {
        let rest = &html[i + 3..];
        let name_len = rest.bytes().take_while(|b| b.is_ascii_lowercase()).count();
        name_len > 0 && rest[name_len..].starts_with("=\"")
    })
}

#[tokio::test]
async fn pages_carry_no_inline_code_and_the_csp_allows_none() {
    let (base, _state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();

    // The policy no longer allows inline scripts or styles.
    let resp = client
        .get(format!("{base}/api/v1/health"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    let csp = resp.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(!csp.contains("unsafe-inline"), "{csp}");
    assert!(csp.contains("script-src 'self';"), "{csp}");
    assert!(csp.contains("style-src 'self';"), "{csp}");

    // So the pages must not depend on inline code: no <style> blocks, no
    // style="" attributes, no inline event handlers, and every <script> loads
    // a file from this server.
    let pages = [
        ("checkout", include_str!("../assets/checkout.html")),
        ("dashboard", include_str!("../assets/dashboard.html")),
        ("setup", include_str!("../assets/setup.html")),
    ];
    for (page, html) in pages {
        assert!(!html.contains("<style"), "{page}: inline <style>");
        assert!(!html.contains("style=\""), "{page}: style attribute");
        assert!(!has_inline_handler(html), "{page}: inline event handler");
        for tag in html.split("<script").skip(1) {
            let open = tag.split('>').next().unwrap_or("");
            assert!(
                open.contains("src=\"/assets/"),
                "{page}: inline <script>{open}"
            );
        }
        // Its own script and stylesheet are linked and served.
        for (ext, content_type) in [("js", "application/javascript"), ("css", "text/css")] {
            let path = format!("/assets/{page}.{ext}");
            assert!(html.contains(&path), "{page} does not link {path}");
            let r = client
                .get(format!("{base}{path}"))
                .header("host", "localhost")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200, "{path}");
            assert!(
                r.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with(content_type),
                "{path}"
            );
            assert!(
                !r.text().await.unwrap().trim().is_empty(),
                "{path} is empty"
            );
        }
    }
}

#[tokio::test]
async fn mascot_art_is_built_in_read_only_and_cannot_be_uploaded() {
    let (base, _state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let names = [
        "sir-body",
        "sir-arm",
        "ufo-top",
        "ufo-beam",
        "fancy-body",
        "fancy-hat",
        "acro",
        "surfer",
        "lifter",
        "dj",
        "cozy",
        "drums",
        "planet",
    ];
    let mut originals = Vec::new();
    for name in names {
        let r = client
            .get(format!("{base}/assets/mascot/{name}.png"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{name}");
        assert_eq!(
            r.headers()["content-type"].to_str().unwrap(),
            "image/png",
            "{name}"
        );
        let body = r.bytes().await.unwrap();
        assert!(
            body.starts_with(&[0x89, b'P', b'N', b'G']),
            "{name} is a PNG"
        );
        originals.push(body);
    }
    let webp_names = [
        "ebp-surfer",
        "ebp-cool",
        "register-cat",
        "da-boy-bitcoin",
        "judge",
        "dad",
        "satoshi",
    ];
    for name in webp_names {
        let r = client
            .get(format!("{base}/assets/mascot/{name}.webp"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{name}");
        assert_eq!(
            r.headers()["content-type"].to_str().unwrap(),
            "image/webp",
            "{name}"
        );
        let body = r.bytes().await.unwrap();
        assert!(
            body.len() >= 12 && &body[0..4] == b"RIFF" && &body[8..12] == b"WEBP",
            "{name} is a WebP"
        );
    }
    // Only the fixed names exist; anything else (odd spellings, path tricks) is a plain 404.
    for bad in [
        "nope.png",
        "sir-body",
        "SIR-BODY.PNG",
        "..%2Fqr.js",
        "%2e%2e%2f%2e%2e%2fCargo.toml",
        "sir-body.png%00",
    ] {
        let r = client
            .get(format!("{base}/assets/mascot/{bad}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{bad}");
    }
    // Nothing can add or replace an image, even with the store's own API key.
    for method in [
        reqwest::Method::POST,
        reqwest::Method::PUT,
        reqwest::Method::PATCH,
        reqwest::Method::DELETE,
    ] {
        for target in ["sir-body.png", "brand-new.png"] {
            let r = client
                .request(method.clone(), format!("{base}/assets/mascot/{target}"))
                .header("host", "localhost")
                .bearer_auth(&key)
                .body(vec![0x89, b'P', b'N', b'G'])
                .send()
                .await
                .unwrap();
            assert!(
                r.status() == 405 || r.status() == 404,
                "{method} {target} gave {}",
                r.status()
            );
        }
    }
    // The pictures are unchanged afterwards, and no new name appeared.
    for (name, before) in names.iter().zip(originals) {
        let r = client
            .get(format!("{base}/assets/mascot/{name}.png"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(r.bytes().await.unwrap(), before, "{name} changed");
    }
    let r = client
        .get(format!("{base}/assets/mascot/brand-new.png"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn delivery_log_resend_and_audit_trail_are_store_scoped() {
    let (base, state, store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    // A failed delivery for this store and one for another store.
    state
        .db
        .call({
            let store_id = store_id.clone();
            move |conn| {
                for (id, sid) in [("whd_mine", store_id.as_str()), ("whd_other", "store_other")] {
                    conn.execute(
                        "INSERT INTO webhook_deliveries (id, store_id, invoice_id, event, idempotency_key, payload_json, status, attempts, next_attempt_at, last_error, created_at)
                         VALUES (?1, ?2, 'inv_x', 'invoice.paid', ?1, '{}', 'failed', 6, 0, 'boom', 1)",
                        rusqlite::params![id, sid],
                    )?;
                }
                Ok(())
            }
        })
        .await
        .unwrap();

    let list: serde_json::Value = client
        .get(format!("{base}/api/v1/webhook-deliveries?status=failed"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1, "only this store's rows");
    for path in [
        "webhook-deliveries",
        "audit-log",
        "unmatched-payments",
        "payout",
    ] {
        let by_key = client
            .get(format!("{base}/api/v1/{path}"))
            .header("host", "localhost")
            .bearer_auth(&key)
            .send()
            .await
            .unwrap();
        assert_eq!(by_key.status(), 401, "the shop key cannot read {path}");
    }
    assert_eq!(list[0]["id"], "whd_mine");

    let other = client
        .post(format!("{base}/api/v1/webhook-deliveries/whd_other/resend"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 404, "another store's delivery is invisible");

    let ok = client
        .post(format!("{base}/api/v1/webhook-deliveries/whd_mine/resend"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let pending: serde_json::Value = client
        .get(format!("{base}/api/v1/webhook-deliveries?status=pending"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pending[0]["attempts"], 0);

    let audit: serde_json::Value = client
        .get(format!("{base}/api/v1/audit-log"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // (Newest first, but the owner's sign-in can share the same second.)
    assert!(audit
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["action"] == "webhook.resend"));
}

#[tokio::test]
async fn generated_setup_code_is_typo_tolerant_and_wrong_codes_are_refused() {
    let config = Config {
        setup_token: Some("K7QM-2XPD-9TWE".to_string()),
        setup_token_generated: true,
        ..Config::default()
    };
    let (base, _state, _store_id, _key) = serve_with(config).await;
    let client = reqwest::Client::new();
    let verify = |code: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .post(format!("{base}/setup/verify-code"))
                .header("host", "localhost")
                .header("x-ebp-setup-token", code)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(verify("K7QM-2XPD-9TWE").await, 200);
    assert_eq!(
        verify(" k7qm 2xpd 9twe ").await,
        200,
        "case/space/dash tolerant"
    );
    assert_eq!(verify("K7QM-2XPD-9TWF").await, 401);
    assert_eq!(verify("").await, 401);
}

#[tokio::test]
async fn setup_writes_are_refused_over_plain_http_on_a_public_address() {
    let config = Config {
        public_base_url: "http://pay.example.com".to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    // The harness finishes setup; reopen it so the wizard status applies.
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "setup_complete", "false"))
        .await
        .unwrap();
    let client = reqwest::Client::new();

    let status: serde_json::Value = client
        .get(format!("{base}/setup/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["https_required"], true);

    let resp = client
        .post(format!("{base}/setup/verify-code"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "https_required");
}

#[tokio::test]
async fn admin_login_session_csrf_and_logout() {
    let config = Config {
        password_hash_iterations: 1_000,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let get = |path: &str, cookie: Option<String>| {
        let mut r = client
            .get(format!("{base}{path}"))
            .header("host", "localhost");
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        r.send()
    };

    // Not signed in: nothing works, and the page reports it.
    assert_eq!(
        get("/api/v1/audit-log", None)
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    let s: serde_json::Value = get("/admin/session", None)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["password_set"], true);
    assert_eq!(s["authenticated"], false);

    // Wrong password.
    let bad = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "wrong wrong wrong"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status().as_u16(), 401);

    // Right password: cookie is HttpOnly + SameSite=Strict.
    let ok = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "a good long password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    let set_cookie = ok.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let body: serde_json::Value = ok.json().await.unwrap();
    let csrf = body["csrf"].as_str().unwrap().to_string();

    // Reads work with the cookie alone.
    assert_eq!(
        get("/api/v1/audit-log", Some(cookie.clone()))
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // Writes need the CSRF header (and step-up password for key rotation).
    let no_csrf = client
        .post(format!("{base}/api/v1/stores/rotate-key"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .json(&serde_json::json!({ "admin_password": "a good long password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status().as_u16(), 401);
    let with_csrf = client
        .post(format!("{base}/api/v1/stores/rotate-key"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "admin_password": "a good long password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(with_csrf.status().as_u16(), 200);
    let new_key: serde_json::Value = with_csrf.json().await.unwrap();
    assert!(new_key["api_key"].as_str().unwrap().len() > 20);

    // Logout kills the session.
    let out = client
        .post(format!("{base}/admin/logout"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(out.status().as_u16(), 200);
    assert_eq!(
        get("/api/v1/audit-log", Some(cookie))
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
}

#[tokio::test]
async fn wizard_store_step_sets_the_admin_password() {
    let config = Config {
        password_hash_iterations: 1_000,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    state
        .db
        .call(|c| {
            easy_bitcoin_payments::settings::set(c, "setup_complete", "false")?;
            easy_bitcoin_payments::config::save_mode(c, "test")
        })
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let post = |body: serde_json::Value| {
        client
            .post(format!("{base}/setup/store"))
            .header("host", "localhost")
            .json(&body)
            .send()
    };

    // Too short: refused, nothing set.
    let r = post(serde_json::json!({"name": "Shop", "admin_password": "short", "payout_address": "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let set = state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::password_is_set(c))
        .await
        .unwrap();
    assert!(!set);

    // No payout address: refused, nothing set.
    let r = post(serde_json::json!({"name": "Shop", "admin_password": "a good long password"}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let set = state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::password_is_set(c))
        .await
        .unwrap();
    assert!(!set);

    // Good password and address: stored hashed, and it logs in.
    let r = post(serde_json::json!({"name": "Shop", "admin_password": "a good long password", "payout_address": "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let login = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "a good long password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status().as_u16(), 200);
}

#[tokio::test]
async fn backup_cannot_be_confirmed_without_verifying_the_words() {
    let (base, state, _store_id, _key) = serve_with(Config::default()).await;
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "setup_complete", "false"))
        .await
        .unwrap();
    let resp = reqwest::Client::new()
        .post(format!("{base}/setup/wallet/confirm-backup"))
        .header("host", "localhost")
        .json(&serde_json::json!({"confirmed": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409);
}

#[tokio::test]
async fn webhook_test_needs_a_url_and_queues_a_test_event() {
    let (base, state, _store_id, _key) = serve_with(Config::default()).await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let test = || {
        client
            .post(format!("{base}/api/v1/stores/webhook/test"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .send()
    };
    // No webhook yet: refused with a plain message.
    assert_eq!(test().await.unwrap().status().as_u16(), 400);

    let set = client
        .put(format!("{base}/api/v1/stores/webhook"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "url": "https://shop.example.com/hook",
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(set.status().as_u16(), 200);
    assert_eq!(test().await.unwrap().status().as_u16(), 200);

    let list: serde_json::Value = client
        .get(format!("{base}/api/v1/webhook-deliveries"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["event"] == "webhook.test"));
}

#[tokio::test]
async fn version_endpoint_needs_auth_and_respects_the_off_switch() {
    let client = reqwest::Client::new();
    let (base, state, shop_id, key) = serve_with(Config {
        update_check: false,
        ..Config::default()
    })
    .await;

    let anon = client
        .get(format!("{base}/api/v1/admin/version"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);

    // Shop API keys cannot read admin version/host metadata (OwnerAuth only).
    let by_key = client
        .get(format!("{base}/api/v1/admin/version"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(by_key.status(), 401);

    // One open order counts toward "best time to update".
    let (st, _) = create(&client, &base, &key, "ver-1", 1000).await;
    assert_eq!(st, 201);
    let _ = &shop_id;
    let (cookie, _csrf) = owner_session(&base, &state).await;

    let v: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/version"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["current"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["check_enabled"], false);
    assert!(v["latest"].is_null(), "no lookup when the check is off");
    assert_eq!(v["update_available"], false);
    assert_eq!(v["open_orders"], 1);
    assert!(v["host"].is_string());
}

/// The server prepares one backup at a time (process-wide), so tests that
/// download one must not overlap.
static BACKUP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn a_downloaded_backup_can_be_checked_from_the_admin_page() {
    let _one_backup_at_a_time = BACKUP_LOCK.lock().await;
    // The check route sits behind the password brake (a few tries a minute per
    // client), so each check below comes from its own address.
    let config = Config {
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, key) = serve_with(config).await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    // owner_session signs in with this password.
    let pw = "a good long password";
    let dl = client
        .post(format!("{base}/admin/backup"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "admin_password": pw }))
        .send()
        .await
        .unwrap();
    assert_eq!(dl.status().as_u16(), 200);
    let file = dl.bytes().await.unwrap().to_vec();
    assert!(
        file.len() > 64 * 1024,
        "the sample backup is bigger than the 64 KB default upload limit ({} bytes), so this test proves the larger limit applies",
        file.len()
    );
    let body = |password: &str, bytes: &[u8]| {
        let mut v = (password.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(password.as_bytes());
        v.extend_from_slice(bytes);
        v
    };
    let next_client = std::cell::Cell::new(0u32);
    let check = |csrf: Option<&str>, cookie: Option<&str>, payload: Vec<u8>| {
        next_client.set(next_client.get() + 1);
        let mut r = client
            .post(format!("{base}/admin/backup/check"))
            .header("host", "localhost")
            .header("x-forwarded-for", format!("10.8.0.{}", next_client.get()))
            .header("content-type", "application/octet-stream")
            .body(payload);
        if let Some(c) = csrf {
            r = r.header("x-ebp-csrf", c);
        }
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        r.send()
    };

    // Good file, right password: names and sizes only.
    let ok = check(Some(&csrf), Some(&cookie), body(pw, &file))
        .await
        .unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    let j: serde_json::Value = ok.json().await.unwrap();
    assert_eq!(j["ok"], true);
    assert_eq!(j["has_database"], true);
    assert_eq!(j["has_key"], true);
    assert_eq!(j["wallet_included"], false);
    assert!(
        !j.to_string().contains("BEGIN"),
        "no file contents in the answer"
    );

    // Wrong backup password, and a file that is not a backup: plain 400s.
    let wrong = check(Some(&csrf), Some(&cookie), body("not the password", &file))
        .await
        .unwrap();
    assert_eq!(wrong.status().as_u16(), 400);
    assert!(wrong
        .text()
        .await
        .unwrap()
        .contains("wrong backup password"));
    let junk = check(Some(&csrf), Some(&cookie), body(pw, &vec![7u8; 100 * 1024]))
        .await
        .unwrap();
    assert_eq!(junk.status().as_u16(), 400);
    // An upload that is not in the expected shape.
    let odd = check(Some(&csrf), Some(&cookie), vec![1, 2]).await.unwrap();
    assert_eq!(odd.status().as_u16(), 400);

    // Needs the signed-in session and the CSRF header.
    let anon = check(None, None, body(pw, &file)).await.unwrap();
    assert_eq!(anon.status().as_u16(), 401);
    let no_csrf = check(None, Some(&cookie), body(pw, &file)).await.unwrap();
    assert_eq!(no_csrf.status().as_u16(), 401);
    // The shop's API key is not a session.
    let by_key = client
        .post(format!("{base}/admin/backup/check"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .body(body(pw, &file))
        .send()
        .await
        .unwrap();
    assert_eq!(by_key.status().as_u16(), 401);
}

#[tokio::test]
async fn encrypted_backup_download_needs_session_admin_password_and_decrypts() {
    let _one_backup_at_a_time = BACKUP_LOCK.lock().await;
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let config = Config {
        password_hash_iterations: 1_000,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let backup = |csrf: Option<&str>, cookie: Option<&str>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}/admin/backup"))
            .header("host", "localhost")
            .json(&body);
        if let Some(c) = csrf {
            r = r.header("x-ebp-csrf", c);
        }
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        r.send()
    };
    let good = serde_json::json!({"admin_password": "a good long password"});

    // Not signed in.
    assert_eq!(
        backup(None, None, good.clone())
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );

    let ok = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "a good long password"}))
        .send()
        .await
        .unwrap();
    let cookie = ok.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = ok.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();

    // No CSRF header: refused.
    assert_eq!(
        backup(None, Some(&cookie), good.clone())
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    // A wrong admin password is a 400, not a download.
    let r = backup(
        Some(&csrf),
        Some(&cookie),
        serde_json::json!({"admin_password": "wrong wrong wrong"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    let r = backup(Some(&csrf), Some(&cookie), good).await.unwrap();
    let status = r.status().as_u16();
    if status != 200 {
        panic!("backup failed: {status} {}", r.text().await.unwrap());
    }
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert!(r.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains("attachment"));
    assert_eq!(r.headers()["x-ebp-wallet-included"], "false");
    let bytes = r.bytes().await.unwrap();

    // The file is encrypted: no readable store name, no SQLite header.
    assert!(!bytes.windows(9).any(|w| w == b"Flow Shop"));
    assert!(!bytes.windows(15).any(|w| w == b"SQLite format 3"));
    assert!(easy_bitcoin_payments::backup::open(&bytes, "some other password").is_err());
    let entries = easy_bitcoin_payments::backup::open(&bytes, "a good long password").unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "ebp.sqlite3");
    // The key rides inside the (encrypted) bundle so one file restores everything.
    assert_eq!(entries[1].name, "ebp.key");
    assert_eq!(
        String::from_utf8(entries[1].data.clone()).unwrap(),
        easy_bitcoin_payments::secrets::get().key_hex()
    );
    assert!(entries[0].data.starts_with(b"SQLite format 3"));
    // The decrypted database has the shop, and no live logins.
    assert!(entries[0].data.windows(9).any(|w| w == b"Flow Shop"));

    // The download is recorded in the security activity.
    let audit: serde_json::Value = client
        .get(format!("{base}/api/v1/audit-log?limit=10"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audit
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["action"] == "admin.backup_downloaded"));
}

#[tokio::test]
async fn payout_address_changes_wait_and_need_the_password() {
    let config = Config {
        password_hash_iterations: 1_000,
        // Each request below pretends to come from its own address so the
        // password-guessing brake (a few tries a minute per client) does not interfere.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let login = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .header("x-forwarded-for", "10.2.1.1")
        .json(&serde_json::json!({"password": "a good long password"}))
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
    let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let n = std::sync::atomic::AtomicU32::new(1);
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!(
                    "10.2.0.{}",
                    n.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                ),
            )
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    let get = || async {
        client
            .get(format!("{base}/api/v1/payout"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let a = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let b = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";

    assert!(get().await["address"].is_null());

    // Wrong password, and a typo, are refused.
    let r = post(
        "/admin/payout",
        serde_json::json!({"address": a, "admin_password": "nope nope nope"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = post(
        "/admin/payout",
        serde_json::json!({"address": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsy", "admin_password": "a good long password"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // A first address set here (not in the setup wizard) waits too.
    let r: serde_json::Value = post(
        "/admin/payout",
        serde_json::json!({"address": a, "admin_password": "a good long password"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(r["applied_now"], false);
    assert!(get().await["address"].is_null());
    // The wizard sets the first one at once.
    state
        .db
        .call(move |c| easy_bitcoin_payments::payout::set_initial(c, a, "test"))
        .await
        .unwrap();
    assert_eq!(get().await["address"], a);

    // Changing it: waits, old address stays in use, can be cancelled.
    let r: serde_json::Value = post(
        "/admin/payout",
        serde_json::json!({"address": b, "admin_password": "a good long password"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(r["applied_now"], false);
    let g = get().await;
    assert_eq!(g["address"], a);
    assert_eq!(g["pending_address"], b);

    let r = post("/admin/payout/cancel", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(get().await["pending_address"].is_null());

    // Not signed in: refused.
    let r = client
        .post(format!("{base}/admin/payout"))
        .header("host", "localhost")
        .header("x-forwarded-for", "10.2.1.2")
        .json(&serde_json::json!({"address": a, "admin_password": "a good long password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    let text = |r: reqwest::Response| async move {
        r.json::<serde_json::Value>().await.unwrap().to_string()
    };
    let pw = "a good long password";
    let tb = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";

    // Nothing stays on the server (the whole balance is sent once the minimum
    // is reached), and there is no setting to keep an amount back. The emergency
    // withdrawal is opt-in.
    let g = get().await;
    assert_eq!(g["kind"], "ark");
    assert!(g.get("keep_sats").is_none(), "there is no amount to keep");
    assert_eq!(g["exit_opted_in"], false);
    let r = post(
        "/admin/payout/cap",
        serde_json::json!({"cap_sats": 50_000, "admin_password": pw}),
    )
    .await
    .unwrap();
    assert!(
        matches!(r.status().as_u16(), 404 | 405),
        "the amount-to-keep route is gone"
    );
    // Turning it on needs two-step sign-in, the password and a code: refused here.
    let r = post(
        "/admin/exit/optin",
        serde_json::json!({"on": true, "admin_password": pw, "code": "123456"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(text(r).await.contains("two-step"));
    assert_eq!(get().await["exit_opted_in"], false);

    // The smallest amount that is sent on: each kind of address has a hard floor
    // (Ark 1,500, on-chain 50,000) and above it the owner decides.
    let g = get().await;
    assert_eq!(g["sweep_min_sats"], 1_500);
    assert_eq!(g["sweep_min_floor_sats"], 1_500);
    assert_eq!(g["sweep_min_is_custom"], false);
    assert_eq!(g["ark_min_floor_sats"], 1_500);
    assert_eq!(g["onchain_min_floor_sats"], 50_000);
    for (kind, bad) in [
        ("ark", 1_499i64),
        ("ark", 1_000),
        ("ark", 0),
        ("ark", -1),
        ("ark", 10_000_001),
        ("onchain", 49_999),
        ("onchain", 1_500),
        ("onchain", 0),
        ("onchain", -1),
        ("onchain", 10_000_001),
    ] {
        let r = post(
            "/admin/payout/min",
            serde_json::json!({"kind": kind, "min_sats": bad, "admin_password": pw}),
        )
        .await
        .unwrap();
        assert_eq!(r.status().as_u16(), 400, "{kind} {bad}");
    }
    // Wrong password and an unknown kind are refused too.
    for body in [
        serde_json::json!({"kind": "ark", "min_sats": 3_000, "admin_password": "nope nope nope"}),
        serde_json::json!({"kind": "lightning", "min_sats": 3_000, "admin_password": pw}),
    ] {
        let r = post("/admin/payout/min", body).await.unwrap();
        assert_eq!(r.status().as_u16(), 400);
    }
    // Under the floor, the answer explains why in plain words.
    let r = post(
        "/admin/payout/min",
        serde_json::json!({"kind": "ark", "min_sats": 1_000, "admin_password": pw}),
    )
    .await
    .unwrap();
    let why = text(r).await;
    assert!(
        why.contains("1,000 sats is lower than the smallest amount we allow"),
        "{why}"
    );
    assert!(why.contains("1,500"), "{why}");
    assert!(why.contains("get stuck"), "{why}");
    let r = post(
        "/admin/payout/min",
        serde_json::json!({"kind": "onchain", "min_sats": 20_000, "admin_password": pw}),
    )
    .await
    .unwrap();
    let why = text(r).await;
    assert!(
        why.contains("20,000 sats is lower than the smallest amount we allow"),
        "{why}"
    );
    assert!(why.contains("50,000"), "{why}");
    assert!(why.contains("network fee"), "{why}");
    assert!(why.contains("Ark payout address"), "{why}");
    assert_eq!(get().await["sweep_min_is_custom"], false);
    // A good value applies at once (no waiting period, unlike the address).
    let r: serde_json::Value = post(
        "/admin/payout/min",
        serde_json::json!({"kind": "ark", "min_sats": 3_000, "admin_password": pw}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(r["sweep_min_sats"], 3_000);
    let g = get().await;
    assert_eq!(g["sweep_min_is_custom"], true);
    assert_eq!(g["sweep_min_sats"], 3_000);
    // The on-chain number is its own: saving it leaves the Ark address's view alone.
    let r = post(
        "/admin/payout/min",
        serde_json::json!({"kind": "onchain", "min_sats": 250_000, "admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(get().await["sweep_min_sats"], 3_000);
    // Exactly the floor is allowed.
    let r = post(
        "/admin/payout/min",
        serde_json::json!({"kind": "ark", "min_sats": 1_500, "admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(get().await["sweep_min_sats"], 1_500);
    // Back to the defaults.
    for kind in ["ark", "onchain"] {
        let r = post(
            "/admin/payout/min",
            serde_json::json!({"kind": kind, "min_sats": null, "admin_password": pw}),
        )
        .await
        .unwrap();
        assert_eq!(r.status().as_u16(), 200);
    }
    assert_eq!(get().await["sweep_min_is_custom"], false);
    // Not signed in: refused.
    for path in ["/admin/payout/min", "/admin/exit/optin"] {
        let r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("x-forwarded-for", "10.2.1.3")
            .json(&serde_json::json!({"kind": "ark", "min_sats": 5000, "on": false, "admin_password": pw}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 401, "{path}");
    }

    // The emergency withdrawal turned on (set directly here: the route needs
    // two-step sign-in, which other tests cover).
    state
        .db
        .call(|c| easy_bitcoin_payments::emergency_exit::set_opted_in(c, true))
        .await
        .unwrap();
    assert_eq!(get().await["exit_opted_in"], true);
    // While it is on, the part of the fee money above 5,000 can still be sent back
    // (worked out in `emergency_exit::leftover_plan`); like every money action it
    // needs two-step sign-in, which is off here.
    let leftover = serde_json::json!({
        "admin_password": pw, "code": "123456", "destination": tb
    });
    let r = post("/admin/exit/leftover", leftover.clone())
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(text(r).await.contains("two-step"));
    // Turning it off needs the password; then all of the fee
    // money can go back (again, as far as the two-step check here).
    let r = post(
        "/admin/exit/optin",
        serde_json::json!({"on": false, "admin_password": "nope nope nope"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert_eq!(get().await["exit_opted_in"], true);
    let r: serde_json::Value = post(
        "/admin/exit/optin",
        serde_json::json!({"on": false, "admin_password": pw}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(r["opted_in"], false);
    let g = get().await;
    assert_eq!(g["exit_opted_in"], false);
    let r = post("/admin/exit/leftover", leftover).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(text(r).await.contains("two-step"));
}

/// The code an authenticator app would show for a stored secret at a 30-second step.
fn app_code(secret_b32: &str, step: i64) -> String {
    let key = easy_bitcoin_payments::totp::base32_decode(secret_b32).unwrap();
    easy_bitcoin_payments::totp::code_for_step(&key, step)
}

/// A software passkey: signs registrations and sign-ins the way a browser's passkey would.
struct SoftKey {
    pair: ring::signature::EcdsaKeyPair,
    cred_id: Vec<u8>,
    point: Vec<u8>,
}

impl SoftKey {
    fn new() -> Self {
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let point = pair.public_key().as_ref().to_vec();
        let cred_id = point[1..33].to_vec();
        SoftKey {
            pair,
            cred_id,
            point,
        }
    }

    fn id(&self) -> String {
        easy_bitcoin_payments::passkey::b64url_encode(&self.cred_id)
    }

    /// What a browser sends back to `/admin/passkeys/finish` (without the challenge and name).
    fn registration(&self, challenge_b64: &str, rp_id: &str, origin: &str) -> serde_json::Value {
        use easy_bitcoin_payments::passkey::b64url_encode as b64;
        fn head(major: u8, n: usize) -> Vec<u8> {
            if n < 24 {
                vec![(major << 5) | (n as u8)]
            } else {
                vec![(major << 5) | 24, n as u8]
            }
        }
        fn text(s: &str) -> Vec<u8> {
            let mut v = head(3, s.len());
            v.extend_from_slice(s.as_bytes());
            v
        }
        let point = &self.point;
        let mut cose = vec![0xA5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        cose.extend_from_slice(&point[1..33]);
        cose.extend_from_slice(&[0x22, 0x58, 0x20]);
        cose.extend_from_slice(&point[33..65]);
        let mut auth = ring::digest::digest(&ring::digest::SHA256, rp_id.as_bytes())
            .as_ref()
            .to_vec();
        auth.push(0x01 | 0x40 | 0x08 | 0x10); // present, new passkey, synced
        auth.extend_from_slice(&[0, 0, 0, 0]);
        auth.extend_from_slice(&[0u8; 16]);
        auth.extend_from_slice(&(self.cred_id.len() as u16).to_be_bytes());
        auth.extend_from_slice(&self.cred_id);
        auth.extend_from_slice(&cose);
        let mut att = vec![0xA3];
        att.extend(text("fmt"));
        att.extend(text("none"));
        att.extend(text("attStmt"));
        att.push(0xA0);
        att.extend(text("authData"));
        att.extend(head(2, auth.len()));
        att.extend_from_slice(&auth);
        let client = format!(
            r#"{{"type":"webauthn.create","challenge":"{challenge_b64}","origin":"{origin}","crossOrigin":false}}"#
        );
        serde_json::json!({
            "id": b64(&self.cred_id),
            "client_data_json": b64(client.as_bytes()),
            "attestation_object": b64(&att),
        })
    }

    /// What a browser sends back after `navigator.credentials.get` (a synced passkey:
    /// counter 0), with the challenge included.
    fn assertion(&self, challenge_b64: &str, rp_id: &str, origin: &str) -> serde_json::Value {
        self.assertion_uv(challenge_b64, rp_id, origin, false)
    }

    fn assertion_uv(
        &self,
        challenge_b64: &str,
        rp_id: &str,
        origin: &str,
        uv: bool,
    ) -> serde_json::Value {
        use easy_bitcoin_payments::passkey::b64url_encode as b64;
        let rng = ring::rand::SystemRandom::new();
        let mut auth = ring::digest::digest(&ring::digest::SHA256, rp_id.as_bytes())
            .as_ref()
            .to_vec();
        let mut flags = 0x01 | 0x08 | 0x10; // present, synced
        if uv {
            flags |= 0x04; // user verified
        }
        auth.push(flags);
        auth.extend_from_slice(&[0, 0, 0, 0]);
        let client = format!(
            r#"{{"type":"webauthn.get","challenge":"{challenge_b64}","origin":"{origin}","crossOrigin":false}}"#
        );
        let mut signed = auth.clone();
        signed.extend_from_slice(
            ring::digest::digest(&ring::digest::SHA256, client.as_bytes()).as_ref(),
        );
        let sig = self.pair.sign(&rng, &signed).unwrap();
        serde_json::json!({
            "challenge": challenge_b64,
            "id": b64(&self.cred_id),
            "client_data_json": b64(client.as_bytes()),
            "authenticator_data": b64(&auth),
            "signature": b64(sig.as_ref()),
        })
    }
}

fn soft_registration(challenge_b64: &str, rp_id: &str, origin: &str) -> serde_json::Value {
    SoftKey::new().registration(challenge_b64, rp_id, origin)
}

#[tokio::test]
async fn passkeys_need_the_app_code_first_are_added_and_removed_and_hold_the_app_code_on() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        public_base_url: "https://pay.example.com".to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.4.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(login.status().as_u16(), 200);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));
    let json = |r: reqwest::Response| async move { r.json::<serde_json::Value>().await.unwrap() };

    // Not signed in: refused.
    let r = send("/admin/passkeys/status", None, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // The app code is off: passkeys cannot be added yet, and the page says why.
    let st = json(
        send("/admin/passkeys/status", sess, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["two_step_on"], false);
    assert_eq!(st["unavailable"], serde_json::Value::Null);
    let r = send(
        "/admin/passkeys/begin",
        sess,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(json(r).await.to_string().contains("app code first"));

    // Turn the app code on.
    let started = json(
        send(
            "/admin/2fa/start",
            sess,
            serde_json::json!({"admin_password": pw}),
        )
        .await
        .unwrap(),
    )
    .await;
    let secret = started["secret"].as_str().unwrap().to_string();
    let done = json(
        send(
            "/admin/2fa/confirm",
            sess,
            serde_json::json!({"code": app_code(&secret, step0)}),
        )
        .await
        .unwrap(),
    )
    .await;
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();

    // Adding one asks for the password and a code.
    let r = send(
        "/admin/passkeys/begin",
        sess,
        serde_json::json!({"admin_password": "nope nope nope nope", "code": codes[0]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/passkeys/begin",
        sess,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "no code, no passkey");

    // An answer made for another web address is refused and nothing is saved.
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[0]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let opts = &begun["options"];
    assert_eq!(opts["rp"]["id"], "pay.example.com");
    assert_eq!(opts["attestation"], "none");
    let challenge = opts["challenge"].as_str().unwrap().to_string();
    let mut wrong = soft_registration(&challenge, "pay.example.com", "https://evil.example.net");
    wrong["challenge"] = serde_json::json!(challenge);
    let r = send("/admin/passkeys/finish", sess, wrong).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let st = json(
        send("/admin/passkeys/status", sess, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["passkeys"].as_array().unwrap().len(), 0);

    // A good one is saved; the same request cannot be used twice.
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[1]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let challenge = begun["options"]["challenge"].as_str().unwrap().to_string();
    let mut good = soft_registration(&challenge, "pay.example.com", "https://pay.example.com");
    good["challenge"] = serde_json::json!(challenge);
    good["name"] = serde_json::json!("  Bitwarden  on my laptop ");
    let r = send("/admin/passkeys/finish", sess, good.clone())
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let saved = json(r).await;
    assert_eq!(saved["passkeys"].as_array().unwrap().len(), 1);
    assert_eq!(saved["passkeys"][0]["name"], "Bitwarden on my laptop");
    assert_eq!(saved["passkeys"][0]["synced"], true);
    let r = send("/admin/passkeys/finish", sess, good).await.unwrap();
    assert_eq!(r.status().as_u16(), 400, "a challenge works once");
    let first_id = saved["passkeys"][0]["id"].as_i64().unwrap();
    let st = json(
        send("/admin/2fa/status", sess, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["passkeys"], 1);

    // While passkeys exist the app code cannot be turned off, and the refusal
    // does not use up a code.
    let r = send(
        "/admin/2fa/disable",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[2]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(json(r)
        .await
        .to_string()
        .contains("Turn off your passkeys first"));

    // Removing one passkey needs the password and a code; an unknown one is refused.
    let r = send(
        "/admin/passkeys/remove",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[2], "id": first_id + 100}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/passkeys/remove",
        sess,
        serde_json::json!({"admin_password": pw, "id": first_id}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "no code, no removal");

    // Turn all passkeys off, then the app code can be turned off.
    let r = send(
        "/admin/passkeys/disable",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[3]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(json(r).await["passkeys"].as_array().unwrap().len(), 0);
    let r = send(
        "/admin/2fa/disable",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[4]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
}

#[tokio::test]
async fn two_step_sign_in_turns_on_gates_sign_in_and_actions_and_turns_off() {
    use std::sync::atomic::{AtomicU32, Ordering};
    // Fixed once, so a 30-second boundary passing mid-test cannot change the codes used.
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        // Each request below pretends to come from its own address so the
        // password-guessing brake (a few tries a minute per client) does not interfere.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.1.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let cookie_of = |r: &reqwest::Response| {
        r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    };

    // Sign in with the password only (two-step is off).
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(login.status().as_u16(), 200);
    let cookie = cookie_of(&login);
    let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));

    // Turning it on needs the password; a wrong one is refused.
    let r = send(
        "/admin/2fa/start",
        sess,
        serde_json::json!({"admin_password": "nope nope nope nope"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let started: serde_json::Value = send(
        "/admin/2fa/start",
        sess,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let secret = started["secret"].as_str().unwrap().to_string();
    assert!(started["uri"]
        .as_str()
        .unwrap()
        .starts_with("otpauth://totp/"));

    // Not on yet: sign-in still works without a code. A wrong code does not turn it on.
    let r = send(
        "/admin/2fa/confirm",
        sess,
        serde_json::json!({"code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let done: serde_json::Value = send(
        "/admin/2fa/confirm",
        sess,
        serde_json::json!({"code": app_code(&secret, step0)}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(done["enabled"], true);
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    assert_eq!(codes.len(), 10);

    // The session now reports it.
    let s: serde_json::Value = client
        .get(format!("{base}/admin/session"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["twofa"], true);

    // Signing in: the password alone no longer gets a session.
    let r = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers().get("set-cookie").is_none());
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["code_required"],
        true
    );
    // A wrong code, and a wrong password with a right code, are refused.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": "nope nope nope nope", "code": app_code(&secret, step0 + 1)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    // The code used to turn it on cannot be used again to sign in.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": app_code(&secret, step0)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // The next code works.
    let login = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": app_code(&secret, step0 + 1)}),
    )
    .await
    .unwrap();
    assert_eq!(login.status().as_u16(), 200);
    let cookie2 = cookie_of(&login);
    let csrf2 = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let sess2 = Some((cookie2.as_str(), csrf2.as_str()));

    // A recovery code works once.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[0]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers().get("set-cookie").is_some());
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[0]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // Protected actions ask for the code too (the sign-in code can be reused right after).
    let a = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    let r = send(
        "/admin/payout",
        sess2,
        serde_json::json!({"address": a, "admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/payout",
        sess2,
        serde_json::json!({"address": a, "admin_password": pw, "code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send("/admin/payout", sess2, serde_json::json!({"address": a, "admin_password": pw, "code": app_code(&secret, step0 + 1)}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send(
        "/admin/backup",
        sess2,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    // Refused without a code (400). Another backup test running at the same
    // moment can make it a 409 "one at a time" instead; either way no file.
    assert!(
        [400, 409].contains(&r.status().as_u16()),
        "backup without a code must be refused, got {}",
        r.status()
    );

    // Turning it off needs the password and a code, then sign-in is password-only again.
    let r = send(
        "/admin/2fa/disable",
        sess2,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // The code that approved the payout change above is spent: it cannot approve
    // a second action, and that is not counted as a wrong code.
    let r = send(
        "/admin/2fa/disable",
        sess2,
        serde_json::json!({"admin_password": pw, "code": app_code(&secret, step0 + 1)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "a code approves one action");
    // A backup code is a fresh one.
    let r = send(
        "/admin/2fa/disable",
        sess2,
        serde_json::json!({"admin_password": pw, "code": codes[1]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert!(r.headers().get("set-cookie").is_some());
}

#[tokio::test]
async fn five_wrong_codes_lock_two_step_for_ten_minutes_even_for_the_right_code() {
    use easy_bitcoin_payments::totp::{self, Second};
    let (_base, state, _id, _key) = serve().await;
    state
        .db
        .call(|c| {
            let secret = totp::begin_setup(c)?;
            let key = totp::base32_decode(&secret).unwrap();
            let now = now_unix();
            totp::confirm(c, &totp::code_for_step(&key, now / 30), now)?;
            // Wrong tries up to the limit (a different step than the one just used).
            for i in 0..totp::MAX_FAILS {
                let r = totp::verify(c, "000000", now, false)?;
                assert_eq!(
                    r,
                    if i < totp::MAX_FAILS - 1 {
                        Second::Wrong
                    } else {
                        Second::Locked
                    },
                    "try {i}"
                );
            }
            // Locked: even the right code is refused...
            let good = totp::code_for_step(&key, now / 30 + 1);
            assert_eq!(totp::verify(c, &good, now, false)?, Second::Locked);
            // ...until ten minutes pass.
            let later = now + 601;
            let good_later = totp::code_for_step(&key, later / 30);
            assert_eq!(totp::verify(c, &good_later, later, false)?, Second::Ok);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn pause_switch_refuses_new_payments_only_and_the_shop_key_cannot_undo_it() {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let new_invoice = || {
        client
            .post(format!("{base}/api/v1/invoices"))
            .header("host", "localhost")
            .bearer_auth(&key)
            .json(&serde_json::json!({"sats": 1000, "order_id": format!("o-{}", easy_bitcoin_payments::util::random_hex(4))}))
            .send()
    };
    let pause = |paused: bool, session: bool| {
        let mut r = client
            .post(format!("{base}/admin/pause"))
            .header("host", "localhost")
            .json(&serde_json::json!({ "paused": paused }));
        if session {
            r = r.header("cookie", &cookie).header("x-ebp-csrf", &csrf);
        } else {
            r = r.bearer_auth(&key);
        }
        r.send()
    };

    let made: serde_json::Value = new_invoice().await.unwrap().json().await.unwrap();
    let existing = made["id"].as_str().unwrap().to_string();

    // The shop's key cannot pause or resume; the owner can.
    assert_eq!(pause(true, false).await.unwrap().status().as_u16(), 401);
    assert_eq!(pause(true, true).await.unwrap().status().as_u16(), 200);

    // New requests are refused with a plain message; existing ones still load.
    let refused = new_invoice().await.unwrap();
    assert_eq!(refused.status().as_u16(), 409);
    let body: serde_json::Value = refused.json().await.unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("paused"));
    let still = client
        .get(format!("{base}/api/v1/invoices/{existing}"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(still.status().as_u16(), 200);

    // The session reports it, and resuming works.
    let s: serde_json::Value = client
        .get(format!("{base}/admin/session"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["paused"], true);
    assert_eq!(pause(false, true).await.unwrap().status().as_u16(), 200);
    assert_eq!(new_invoice().await.unwrap().status().as_u16(), 201);
}

#[tokio::test]
async fn shop_key_can_be_locked_to_the_shops_address() {
    let config = Config {
        // Pretend requests come from the address in X-Forwarded-For.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, key) = serve_with(config).await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let from = |ip: &'static str| {
        client
            .get(format!("{base}/api/v1/invoices?limit=1"))
            .header("host", "localhost")
            .header("x-forwarded-for", ip)
            .bearer_auth(&key)
            .send()
    };
    let admin = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };

    // No limit yet: anywhere works.
    assert_eq!(from("198.51.100.9").await.unwrap().status().as_u16(), 200);

    // A bad entry is refused in plain words; a good one is saved.
    let bad = admin(
        "/admin/keylock/save",
        serde_json::json!({"addresses": "my-shop.com"}),
    )
    .await
    .unwrap();
    assert_eq!(bad.status().as_u16(), 400);
    let saved: serde_json::Value = admin(
        "/admin/keylock/save",
        serde_json::json!({"addresses": "203.0.113.7"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(saved["addresses"][0], "203.0.113.7");

    // Now only the shop's address works; the refused one is reported to the owner.
    assert_eq!(from("203.0.113.7").await.unwrap().status().as_u16(), 200);
    assert_eq!(from("198.51.100.9").await.unwrap().status().as_u16(), 401);
    // A stranger with a made-up key must not leave a hint for the owner.
    let stranger = client
        .get(format!("{base}/api/v1/invoices?limit=1"))
        .header("host", "localhost")
        .header("x-forwarded-for", "192.0.2.55")
        .bearer_auth("ebp_not_a_real_key")
        .send()
        .await
        .unwrap();
    assert_eq!(stranger.status().as_u16(), 401);
    let status: serde_json::Value = admin("/admin/keylock/status", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["last_blocked_address"], "198.51.100.9");

    // The owner (admin page) is never locked out, and can remove the limit.
    let removed = admin("/admin/keylock/save", serde_json::json!({"addresses": ""}))
        .await
        .unwrap();
    assert_eq!(removed.status().as_u16(), 200);
    assert_eq!(from("198.51.100.9").await.unwrap().status().as_u16(), 200);
}

#[tokio::test]
async fn payment_summary_setting_defaults_to_daily_and_can_be_changed() {
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    let v: serde_json::Value = post("/admin/alerts/status", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        v["state"], "undecided",
        "alerts stay off until the owner turns them on"
    );
    assert_eq!(v["activity"], "daily");
    let v: serde_json::Value = post(
        "/admin/alerts/activity",
        serde_json::json!({"mode": "each"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(v["activity"], "each");
    let bad = post(
        "/admin/alerts/activity",
        serde_json::json!({"mode": "hourly"}),
    )
    .await
    .unwrap();
    assert_eq!(bad.status().as_u16(), 400);

    // The Monday summary: on by default, can be turned off and on again.
    assert_eq!(v["weekly"], "on");
    let v: serde_json::Value = post("/admin/alerts/weekly", serde_json::json!({"on": false}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["weekly"], "off");
    let v: serde_json::Value = post("/admin/alerts/weekly", serde_json::json!({"on": true}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["weekly"], "on");
}

#[tokio::test]
async fn a_new_alert_topic_replaces_the_name_only_while_alerts_are_on() {
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    let pw = || serde_json::json!({"admin_password": "a good long password"});
    // The "alerts moved" notice goes to the alerts server; a nonsense address means it is skipped,
    // so this test never reaches the internet.
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "alerts_server", "not-a-server"))
        .await
        .unwrap();
    // Alerts never turned on: nothing to change.
    let r = post("/admin/alerts/new-topic", pw()).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // No session, no new topic.
    let anon = client
        .post(format!("{base}/admin/alerts/new-topic"))
        .header("host", "localhost")
        .json(&pw())
        .send()
        .await
        .unwrap();
    assert!(anon.status().as_u16() == 401 || anon.status().as_u16() == 403);

    let on: serde_json::Value = post("/admin/alerts/enable", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let t1 = on["topic"].as_str().unwrap().to_string();
    // With a wrong admin password nothing changes. (Wrong tries count against the password brake,
    // five a minute, so this test keeps them few.)
    let wrong = post(
        "/admin/alerts/new-topic",
        serde_json::json!({"admin_password": "not the password"}),
    )
    .await
    .unwrap();
    assert_eq!(wrong.status().as_u16(), 400);
    let still: serde_json::Value = post("/admin/alerts/status", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        still["topic"].as_str().unwrap(),
        t1,
        "a wrong password changes nothing"
    );
    let ok = post("/admin/alerts/new-topic", pw()).await.unwrap();
    assert_eq!(ok.status().as_u16(), 200, "{:?}", ok.text().await);
    let v: serde_json::Value = post("/admin/alerts/status", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let t2 = v["topic"].as_str().unwrap().to_string();
    assert_ne!(t1, t2, "the name changes");
    assert!(t2.starts_with("ebp-") && t2.len() >= 30);
    assert_eq!(v["state"], "on", "alerts stay on");
    // The status view agrees, and the name is stable afterwards.
    let s: serde_json::Value = post("/admin/alerts/status", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["topic"].as_str().unwrap(), t2);
    // Off and on again keeps the NEW name.
    post("/admin/alerts/disable", serde_json::json!({}))
        .await
        .unwrap();
    let again: serde_json::Value = post("/admin/alerts/enable", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["topic"].as_str().unwrap(), t2);
    // Off: nothing to change.
    post("/admin/alerts/disable", serde_json::json!({}))
        .await
        .unwrap();
    let r = post("/admin/alerts/new-topic", pw()).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
}

#[tokio::test]
async fn right_tries_are_free_at_the_password_brake_and_wrong_ones_are_capped() {
    // The brake lets a client make five wrong tries a minute (see ratelimit.rs). A try that
    // succeeds is given back on the screens that prove the password, so the owner doing many
    // things in a row is never held up, while wrong tries stay counted.
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    // Signing in is one counted try (a sign-in is never given back).
    let (cookie, csrf) = owner_session(&base, &state).await;
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    // The "alerts moved" notice is skipped (nonsense server), so no network call is made.
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "alerts_server", "not-a-server"))
        .await
        .unwrap();
    post("/admin/alerts/enable", serde_json::json!({}))
        .await
        .unwrap();
    let right = || serde_json::json!({"admin_password": "a good long password"});
    let wrong = || serde_json::json!({"admin_password": "not the password at all"});

    // Twelve right tries in a row: all succeed, none held up.
    for i in 0..12 {
        let r = post("/admin/alerts/new-topic", right()).await.unwrap();
        assert_eq!(
            r.status().as_u16(),
            200,
            "right try {i} must not be held up"
        );
    }
    // Wrong tries still count: signed-in sessions have their own per-IP bucket
    // (isolated from unauthenticated login attempts), so all five wrong tries in
    // the minute are answered normally (400) and the sixth is refused (429)...
    for i in 0..5 {
        let r = post("/admin/alerts/new-topic", wrong()).await.unwrap();
        assert_eq!(r.status().as_u16(), 400, "wrong try {i}");
    }
    let r = post("/admin/alerts/new-topic", wrong()).await.unwrap();
    assert_eq!(r.status().as_u16(), 429, "the wrong tries are capped");
    // ...and once capped, even the right password waits: a guesser who stops at the limit and
    // then gets lucky learns nothing.
    let r = post("/admin/alerts/new-topic", right()).await.unwrap();
    assert_eq!(r.status().as_u16(), 429, "held until the window rolls");
}

#[tokio::test]
async fn the_second_step_guards_resume_the_address_lock_and_alerts_but_never_pause_and_only_when_on(
) {
    use easy_bitcoin_payments::totp;
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    let code_of = |r: reqwest::Response| r.status().as_u16();

    // Two-step sign-in is OFF: none of these ever asks for a code.
    for (path, body) in [
        ("/admin/pause", serde_json::json!({"paused": true})),
        ("/admin/pause", serde_json::json!({"paused": false})),
        ("/admin/keylock/save", serde_json::json!({"addresses": ""})),
        ("/admin/alerts/enable", serde_json::json!({})),
        ("/admin/alerts/disable", serde_json::json!({})),
    ] {
        assert_eq!(code_of(post(path, body).await.unwrap()), 200, "{path}");
    }

    // Turn it on directly (as the setup flow would).
    let step0 = now_unix() / 30;
    let secret = state.db.call(|c| totp::begin_setup(c)).await.unwrap();
    let key = totp::base32_decode(&secret).unwrap();
    let first = totp::code_for_step(&key, step0);
    let codes = state
        .db
        .call(move |c| totp::confirm(c, &first, step0 * 30 + 1))
        .await
        .unwrap();

    // Pausing is the emergency button: no code, ever.
    assert_eq!(
        code_of(
            post("/admin/pause", serde_json::json!({"paused": true}))
                .await
                .unwrap()
        ),
        200
    );
    // Resuming asks for one.
    assert_eq!(
        code_of(
            post("/admin/pause", serde_json::json!({"paused": false}))
                .await
                .unwrap()
        ),
        400
    );
    let resume = |code: String| {
        post(
            "/admin/pause",
            serde_json::json!({"paused": false, "code": code}),
        )
    };
    assert_eq!(
        code_of(resume(totp::code_for_step(&key, step0)).await.unwrap()),
        200
    );
    // The same code does not approve a second action, and the message says what to do.
    assert_eq!(
        code_of(
            post("/admin/pause", serde_json::json!({"paused": true}))
                .await
                .unwrap()
        ),
        200
    );
    let again = resume(totp::code_for_step(&key, step0)).await.unwrap();
    assert_eq!(again.status().as_u16(), 400);
    let body: serde_json::Value = again.json().await.unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already used"),
        "{body}"
    );
    // A backup code is a fresh one.
    assert_eq!(code_of(resume(codes[0].clone()).await.unwrap()), 200);

    // The shop-address lock.
    let lock = |code: Option<String>| {
        let mut b = serde_json::json!({"addresses": "203.0.113.7"});
        if let Some(c) = code {
            b["code"] = serde_json::Value::from(c);
        }
        post("/admin/keylock/save", b)
    };
    assert_eq!(code_of(lock(None).await.unwrap()), 400);
    assert_eq!(code_of(lock(Some("000000".into())).await.unwrap()), 400);
    assert_eq!(code_of(lock(Some(codes[1].clone())).await.unwrap()), 200);

    // Alerts: turning them on with the default server needs nothing; an own
    // server and turning working alerts off ask for a code.
    assert_eq!(
        code_of(
            post("/admin/alerts/enable", serde_json::json!({}))
                .await
                .unwrap()
        ),
        200
    );
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/enable",
                serde_json::json!({"server": "https://ntfy.example.com"})
            )
            .await
            .unwrap()
        ),
        400
    );
    // A new topic name would silence alerts on the owner's phone if an attacker chose it, so it
    // asks for a code too. (The alerts server is set to nonsense so the "alerts moved" notice is
    // skipped and the test makes no network call.)
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "alerts_server", "not-a-server"))
        .await
        .unwrap();
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/new-topic",
                serde_json::json!({"admin_password": "a good long password"})
            )
            .await
            .unwrap()
        ),
        400,
        "a new topic name asks for a code"
    );
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/new-topic",
                serde_json::json!({"admin_password": "a good long password", "code": codes[3]})
            )
            .await
            .unwrap()
        ),
        200
    );
    assert_eq!(
        code_of(
            post("/admin/alerts/disable", serde_json::json!({}))
                .await
                .unwrap()
        ),
        400,
        "turning working alerts off asks for a code"
    );
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/disable",
                serde_json::json!({"code": codes[2]})
            )
            .await
            .unwrap()
        ),
        200
    );
    // Already off: nothing to guard.
    assert_eq!(
        code_of(
            post("/admin/alerts/disable", serde_json::json!({}))
                .await
                .unwrap()
        ),
        200
    );
}

#[tokio::test]
async fn password_change_checks_the_current_password_and_the_code_and_signs_everyone_out() {
    use easy_bitcoin_payments::totp;
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        // Each call below says which address it comes from, so the
        // password-guessing brake (a few tries a minute per client) is easy to steer.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    let new_pw = "another good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let send = |path: &str, ip: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("x-forwarded-for", ip.to_string())
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r
                .header("cookie", cookie.to_string())
                .header("x-ebp-csrf", csrf.to_string());
        }
        r.send()
    };

    let login = send(
        "/admin/login",
        "10.2.0.1",
        None,
        serde_json::json!({"password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(login.status().as_u16(), 200);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));

    // A mistyped current password is a plain error (400), not "signed out" (401).
    let r = send(
        "/admin/password",
        "10.2.0.2",
        sess,
        serde_json::json!({"current": "not the password at all", "new": new_pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // A too-short new password is refused.
    let r = send(
        "/admin/password",
        "10.2.0.2",
        sess,
        serde_json::json!({"current": pw, "new": "short"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // With two-step on, the right password alone is not enough.
    let secret = state.db.call(|c| totp::begin_setup(c)).await.unwrap();
    let key = totp::base32_decode(&secret).unwrap();
    let code = totp::code_for_step(&key, step0);
    state
        .db
        .call(move |c| totp::confirm(c, &code, step0 * 30 + 1).map(|_| ()))
        .await
        .unwrap();
    let r = send(
        "/admin/password",
        "10.2.0.3",
        sess,
        serde_json::json!({"current": pw, "new": new_pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "no code");
    let r = send(
        "/admin/password",
        "10.2.0.3",
        sess,
        serde_json::json!({"current": pw, "new": new_pw, "code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "wrong code");
    // Nothing changed: the old password still signs in (and asks for the code).
    let r = send(
        "/admin/login",
        "10.2.0.4",
        None,
        serde_json::json!({"password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["code_required"],
        true
    );

    // Right password and right code: changed, and every session is signed out.
    let r = send(
        "/admin/password",
        "10.2.0.5",
        sess,
        serde_json::json!({"current": pw, "new": new_pw, "code": totp::code_for_step(&key, step0)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send(
        "/admin/keylock/status",
        "10.2.0.6",
        sess,
        serde_json::json!({}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401, "old session is gone");
    let r = send(
        "/admin/login",
        "10.2.0.7",
        None,
        serde_json::json!({"password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401, "old password no longer works");
    let r = send(
        "/admin/login",
        "10.2.0.8",
        None,
        serde_json::json!({"password": new_pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200, "new password works");

    // The route shares the password-guessing brake (a few tries a minute per client).
    let mut last = 0;
    for _ in 0..12 {
        last = send(
            "/admin/password",
            "10.2.0.99",
            None,
            serde_json::json!({"current": "x", "new": new_pw}),
        )
        .await
        .unwrap()
        .status()
        .as_u16();
    }
    assert_eq!(last, 429);
}

/// Garbage in must never produce a server error (5xx), a hang or a crash, on any
/// endpoint, with or without a signed-in admin. A 4xx (or 429) is the right answer.
#[tokio::test]
async fn malformed_requests_never_cause_server_errors() {
    let config = Config {
        password_hash_iterations: 1_000,
        // A fresh pretend address per request, so the sign-in brake does not
        // turn the answers into 429s and hide what the handlers do.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, key) = serve_with(config).await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap();

    let big = format!("{{\"order_id\":\"{}\",\"sats\":1}}", "a".repeat(2_000_000));
    let wrong_types = r#"{"admin_password":123,"password":[],"current":{},"new":5,"code":[],"address":{},"addresses":5,"paused":"yes","order_id":null,"sats":"x","fiat":5,"metadata":"x","url":7,"mode":9,"answers":"x","name":[],"token":{},"confirmed":"x","rotate_secret":"x","resolution":3,"note":[]}"#;
    let bodies: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("broken json", b"{".to_vec()),
        ("null", b"null".to_vec()),
        ("array", b"[]".to_vec()),
        ("string", b"\"str\"".to_vec()),
        ("unknown field", br#"{"a":1}"#.to_vec()),
        ("wrong types", wrong_types.as_bytes().to_vec()),
        ("not utf-8", vec![0xff, 0xfe, 0x00, 0x80]),
        (
            "nul bytes",
            b"{\"order_id\":\"a\\u0000b\",\"sats\":1}".to_vec(),
        ),
        ("2 MB value", big.into_bytes()),
        (
            "deep nesting",
            format!("{}1{}", "[".repeat(5000), "]".repeat(5000)).into_bytes(),
        ),
    ];
    let posts = [
        "/admin/payout/cancel",
        "/admin/sweep",
        "/admin/alerts/status",
        "/admin/alerts/enable",
        "/admin/alerts/disable",
        "/admin/alerts/activity",
        "/admin/alerts/new-topic",
        "/admin/reconcile/status",
        "/admin/reconcile/done",
        "/admin/2fa/status",
        "/admin/2fa/skip",
        "/admin/pause",
        "/admin/keylock/status",
        "/admin/keylock/save",
        "/setup/wallet",
        "/setup/restore-backup",
        "/setup/wallet/confirm-backup",
        "/setup/wallet/mnemonic",
        "/setup/wallet/verify-backup",
        "/setup/verify-code",
        "/setup/token",
        "/setup/store",
        "/api/v1/invoices",
        "/api/v1/invoices/inv_x/cancel",
        "/api/v1/stores/webhook/test",
        "/api/v1/unmatched-payments/unm_x/resolve",
        "/api/v1/webhook-deliveries/whd_x/resend",
    ];

    // These share the sign-in brake: an overall cap of 20 a minute for requests
    // that are not signed in (no pretend address gets around it; past it they
    // answer 429, never 5xx). Signed-in requests are not counted.
    let braked = [
        "/admin/login",
        "/admin/payout",
        "/admin/password",
        "/admin/backup",
        "/admin/2fa/start",
        "/admin/2fa/confirm",
        "/admin/2fa/disable",
    ];
    let mut n: u32 = 0;
    let mut problems: Vec<String> = Vec::new();
    for path in braked {
        for (what, body) in &bodies {
            // (sign-in is the only one of these that makes sense without a session)
            for signed_in in [false, true] {
                if !signed_in && path != "/admin/login" {
                    continue;
                }
                n += 1;
                let mut r = client
                    .post(format!("{base}{path}"))
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header(
                        "x-forwarded-for",
                        format!("10.100.{}.{}", (n >> 8) & 255, n & 255),
                    )
                    .body(body.clone());
                if signed_in {
                    r = r.header("cookie", &cookie).header("x-ebp-csrf", &csrf);
                }
                match r.send().await {
                    Ok(resp) if resp.status().as_u16() >= 500 => problems.push(format!(
                        "POST {path} ({what}, signed_in={signed_in}) -> {}",
                        resp.status()
                    )),
                    Ok(_) => {}
                    Err(e) => problems.push(format!("POST {path} ({what}) -> no answer: {e}")),
                }
            }
        }
    }
    for signed_in in [false, true] {
        for path in posts {
            for (what, body) in &bodies {
                for ctype in [Some("application/json"), None] {
                    n += 1;
                    let mut r = client
                        .post(format!("{base}{path}"))
                        .header("host", "localhost")
                        .header(
                            "x-forwarded-for",
                            format!("10.{}.{}.{}", (n >> 16) & 255, (n >> 8) & 255, n & 255),
                        )
                        .body(body.clone());
                    if let Some(c) = ctype {
                        r = r.header("content-type", c);
                    }
                    r = if signed_in {
                        r.header("cookie", &cookie).header("x-ebp-csrf", &csrf)
                    } else {
                        r.bearer_auth(&key)
                    };
                    match r.send().await {
                        Ok(resp) if resp.status().as_u16() >= 500 => problems.push(format!(
                            "POST {path} ({what}, signed_in={signed_in}, {ctype:?}) -> {}",
                            resp.status()
                        )),
                        Ok(_) => {}
                        Err(e) => problems.push(format!("POST {path} ({what}) -> no answer: {e}")),
                    }
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "{} server errors, first ones:\n{}",
        problems.len(),
        problems
            .iter()
            .take(15)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );

    // Odd paths and query strings on the read side.
    let long = "x".repeat(5000);
    let gets = [
        "/api/v1/invoices?limit=abc".to_string(),
        "/api/v1/invoices?limit=-1&offset=-5".to_string(),
        "/api/v1/invoices?offset=99999999999999999999".to_string(),
        "/api/v1/invoices?status=%00%ff".to_string(),
        "/api/v1/invoices/%00".to_string(),
        format!("/api/v1/invoices/{long}"),
        "/api/v1/unmatched-payments?limit=0&offset=zzz".to_string(),
        "/api/v1/webhook-deliveries?status=%27%3B--&limit=1000000".to_string(),
        "/api/v1/audit-log?limit=-3".to_string(),
        "/i/%00".to_string(),
        format!("/i/{long}"),
        format!("/i/{long}/json"),
        format!("/i/{long}/status"),
        format!("/i/{long}/rails"),
        "/i/..%2f..%2fetc%2fpasswd".to_string(),
        "/assets/../Cargo.toml".to_string(),
        "/setup/status".to_string(),
        "/admin/session".to_string(),
    ];
    for signed_in in [false, true] {
        for path in &gets {
            n += 1;
            let mut r = client
                .get(format!("{base}{path}"))
                .header("host", "localhost")
                .header(
                    "x-forwarded-for",
                    format!("10.200.{}.{}", (n >> 8) & 255, n & 255),
                );
            r = if signed_in {
                r.header("cookie", &cookie)
            } else {
                r.bearer_auth(&key)
            };
            match r.send().await {
                Ok(resp) if resp.status().as_u16() >= 500 => problems.push(format!(
                    "GET {path} (signed_in={signed_in}) -> {}",
                    resp.status()
                )),
                Ok(_) => {}
                Err(e) => problems.push(format!("GET {path} -> no answer: {e}")),
            }
        }
    }
    assert!(
        problems.is_empty(),
        "{} server errors, first ones:\n{}",
        problems.len(),
        problems
            .iter()
            .take(15)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );

    // Still healthy, and the shop key still works for a normal invoice.
    let health = client
        .get(format!("{base}/api/v1/health"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(health.status().as_u16(), 200);
    let (code, _) = create(&client, &base, &key, "after-garbage", 1500).await;
    assert!(
        code == 200 || code == 201,
        "normal invoice after garbage: {code}"
    );
}

#[tokio::test]
async fn the_dollar_price_reaches_the_checkout_page_and_the_admin_status_only_when_known() {
    let client = reqwest::Client::new();

    // Known price: both carry it.
    let (base, _s, _store, key) = serve_with_rates(
        Config {
            admin_token: Some("adm1n".to_string()),
            ..Config::default()
        },
        RateService::seeded_for_tests(&[("USD", 40_000.0)]),
    )
    .await;
    let (_, inv) = create(&client, &base, &key, "wc-usd", 1_000).await;
    let id = inv["id"].as_str().unwrap();
    let co: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(co["usd_per_btc"], 40_000.0);
    let st: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["usd_per_btc"], 40_000.0);
    assert!(st["price_age_secs"].as_i64().unwrap() < 60);
    assert!(
        st["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"] != "price"),
        "a fresh price needs no warning"
    );

    // No price yet (the server just started, or no source has ever answered):
    // null, a plain warning on Home, and sats-priced payments are unaffected.
    let (base, _s, _store, key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    let (status, inv) = create(&client, &base, &key, "wc-nousd", 1_000).await;
    assert_eq!(status, 201);
    let id = inv["id"].as_str().unwrap();
    let co: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(co["usd_per_btc"].is_null());
    assert_eq!(co["amount_sats"], 1_000);
    let st: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(st["usd_per_btc"].is_null());
    assert!(st["price_age_secs"].is_null());
    assert!(st["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "price" && c["level"] == "warn"));
}

#[tokio::test]
async fn an_order_priced_in_a_currency_uses_the_stored_price_and_is_refused_without_one() {
    let client = reqwest::Client::new();
    let post = |base: String, key: String| {
        let client = client.clone();
        async move {
            let resp = client
                .post(format!("{base}/api/v1/invoices"))
                .header("host", "localhost")
                .bearer_auth(key)
                .json(&serde_json::json!({
                    "order_id": "eur-1",
                    "fiat": { "amount": "10.00", "currency": "eur" }
                }))
                .send()
                .await
                .unwrap();
            let status = resp.status().as_u16();
            (status, resp.json::<serde_json::Value>().await.unwrap())
        }
    };

    // With a price: 10 EUR at 100,000 EUR/BTC is exactly 10,000 sats.
    let (base, _s, _store, key) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("EUR", 100_000.0)]),
    )
    .await;
    let (status, inv) = post(base, key).await;
    assert_eq!(status, 201, "{inv}");
    assert_eq!(inv["amount_sats"], 10_000);

    // Without one: a clear, temporary refusal (not a crash, not a guess).
    let (base, _s, _store, key) = serve().await;
    let (status, body) = post(base, key).await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not available right now"));
}

/// The wizard's "bring back my backup file" step: it only works on an
/// unfinished server whose wallet was restored from the 12 words, and a bad
/// file or password changes nothing. (The success path restarts the server,
/// so it is covered by the unit tests of `backup::stage_restore` and
/// `backup::apply_pending_restore` instead.)
#[tokio::test]
async fn wizard_backup_restore_needs_the_words_first_and_refuses_bad_files() {
    use easy_bitcoin_payments::backup::{seal_with, Entry};

    let dir = std::env::temp_dir().join(format!(
        "ebp-api-restore-{}",
        easy_bitcoin_payments::util::random_hex(6)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let config = Config {
        database_path: dir.join("ebp.sqlite3").to_string_lossy().to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let client = reqwest::Client::new();
    let pw = "a good long password";
    let body_for = |password: &str, file: &[u8]| {
        let mut b = (password.len() as u32).to_be_bytes().to_vec();
        b.extend_from_slice(password.as_bytes());
        b.extend_from_slice(file);
        b
    };
    let post = |body: Vec<u8>| {
        client
            .post(format!("{base}/setup/restore-backup"))
            .header("host", "localhost")
            .header("content-type", "application/octet-stream")
            .body(body)
            .send()
    };
    let junk_backup = seal_with(
        &[
            Entry {
                name: "ebp.sqlite3".into(),
                data: b"this is not a database".to_vec(),
            },
            Entry {
                name: "ebp.key".into(),
                data: "a".repeat(64).into_bytes(),
            },
        ],
        pw,
        1_000,
    )
    .unwrap();

    // 1. A finished server never takes a restore.
    let r = post(body_for(pw, &junk_backup)).await.unwrap();
    assert_eq!(r.status().as_u16(), 409);

    // 2. Unfinished, but the wallet was not restored from the words: refused.
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "setup_complete", "false"))
        .await
        .unwrap();
    let r = post(body_for(pw, &junk_backup)).await.unwrap();
    assert_eq!(r.status().as_u16(), 409);
    let text = r.text().await.unwrap();
    assert!(text.contains("12 recovery words"), "{text}");

    // 3. Wallet restored from the words: a wrong password and a file that is
    //    not a backup are refused, and nothing is staged.
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "setup_wallet_restored", "true"))
        .await
        .unwrap();
    let r = post(body_for("not the password at all", &junk_backup))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // Bigger than the 64 KB limit other requests have: the upload must still be
    // read (real backups are megabytes) and refused only for what it is.
    let r = post(body_for(pw, &vec![b'x'; 200 * 1024])).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let text = r.text().await.unwrap();
    assert!(
        text.contains("not an Easy Bitcoin Payments backup"),
        "{text}"
    );
    let r = post(body_for(pw, &junk_backup)).await.unwrap();
    assert_eq!(r.status().as_u16(), 400, "a backup with no usable database");
    assert!(!dir.join("restore-pending").exists());

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn emergency_withdrawal_needs_a_session_the_tick_box_an_onchain_address_and_two_step() {
    let config = Config {
        password_hash_iterations: 1_000,
        // Its own address per request, so the password brake stays out of the way.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::new();
    let n = std::sync::atomic::AtomicU32::new(1);
    let send = |path: &str, signed_in: bool, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!(
                    "10.7.0.{}",
                    n.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                ),
            )
            .json(&body);
        if signed_in {
            r = r
                .header("cookie", cookie.clone())
                .header("x-ebp-csrf", csrf.clone());
        }
        r.send()
    };
    let tb = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    let good = serde_json::json!({
        "admin_password": "a good long password", "code": "123456",
        "destination": tb, "understood": true
    });
    let message = |r: reqwest::Response| async move {
        let v: serde_json::Value = r.json().await.unwrap();
        v.to_string()
    };

    // Not signed in: refused, for every action.
    for path in [
        "/admin/exit/start",
        "/admin/exit/cancel",
        "/admin/exit/claim",
        "/admin/exit/leftover",
        "/admin/exit/status",
        "/admin/exit/deposit-address",
    ] {
        let r = send(path, false, good.clone()).await.unwrap();
        assert_eq!(r.status().as_u16(), 401, "{path}");
    }
    // The tick-box is required.
    let mut body = good.clone();
    body["understood"] = serde_json::json!(false);
    let r = send("/admin/exit/start", true, body).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(message(r).await.contains("Tick the box"));
    // Never to an Ark address, never to the wrong network.
    let mut body = good.clone();
    body["destination"] = serde_json::json!(
        "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"
    );
    let r = send("/admin/exit/start", true, body).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(message(r).await.contains("not an Ark address"));
    let mut body = good.clone();
    body["destination"] = serde_json::json!("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4");
    let r = send("/admin/exit/start", true, body).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // Two-step sign-in is off: refused before anything touches the wallet,
    // for starting, stopping, claiming and the leftover.
    for path in [
        "/admin/exit/start",
        "/admin/exit/cancel",
        "/admin/exit/claim",
        "/admin/exit/leftover",
    ] {
        let r = send(path, true, good.clone()).await.unwrap();
        assert_eq!(r.status().as_u16(), 400, "{path}");
        assert!(message(r).await.contains("two-step"), "{path}");
    }
    // Nothing was started.
    let started = state
        .db
        .call(|c| {
            easy_bitcoin_payments::settings::get(
                c,
                easy_bitcoin_payments::emergency_exit::EXIT_STARTED_AT_KEY,
            )
        })
        .await
        .unwrap();
    assert!(started.is_none());
}

#[test]
fn the_settings_page_folds_the_emergency_withdrawal_away_behind_a_warning() {
    let page = include_str!("../assets/dashboard.html");
    let i = page
        .find("<details class=\"fold\" id=\"ex-box\">")
        .expect("folded away");
    let rest = &page[i..];
    assert!(
        rest.contains("Emergency: withdraw without the Ark server"),
        "titled in its folded row"
    );
    assert!(rest.contains("For emergencies only."));
    assert!(rest.contains("Send my money now"));
    assert!(
        rest.contains("id=\"ex-start\" type=\"button\" disabled"),
        "starts disabled"
    );
    // Only on the Settings tab, never on Home.
    let settings_at = page.find("<section id=\"v-set\"").unwrap();
    assert!(i > settings_at, "inside Settings");
    let home = &page[page.find("<section id=\"v-home\"").unwrap()
        ..page.find("<section id=\"v-orders\"").unwrap()];
    assert!(!home.contains("ex-"), "not on Home");
}

/// Text that looks like SQL, a script or a spreadsheet formula must be kept
/// as plain text: stored and read back exactly, never run, never matching
/// other rows, and the tables must survive it.
#[tokio::test]
async fn hostile_text_is_kept_as_plain_text_and_never_runs_as_code() {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();

    let hostile = [
        "wc-1'; DROP TABLE invoices; --",
        "' OR '1'='1",
        "1); DELETE FROM stores; --",
        "x' || (SELECT api_key_hash FROM stores LIMIT 1) || '",
        "\" OR \"\"=\"",
        "100%",
        "a_b\\c",
        "<script>alert(1)</script>",
        "=HYPERLINK(\"http://example.invalid\",\"x\")",
        "wc-1",
    ];
    let mut made: Vec<(String, String, i64)> = Vec::new(); // (order, invoice id, sats)
    for (n, order) in hostile.iter().enumerate() {
        let sats = 1_000 + n as i64;
        let (status, body) = create(&client, &base, &key, order, sats).await;
        assert!(
            status == 201 || status == 400,
            "{order:?} must be accepted or refused, never a server error (got {status})"
        );
        if status == 201 {
            made.push((
                order.to_string(),
                body["id"].as_str().unwrap().to_string(),
                sats,
            ));
        }
    }
    assert!(made.len() >= 8, "ordinary-looking hostile text is accepted");

    // Every one reads back exactly as sent.
    for (order, id, _) in &made {
        let got = client
            .get(format!("{base}/api/v1/invoices/{id}"))
            .header("host", "localhost")
            .bearer_auth(&key)
            .send()
            .await
            .unwrap();
        assert_eq!(got.status(), 200);
        let json: serde_json::Value = got.json().await.unwrap();
        assert_eq!(json["order_id"].as_str(), Some(order.as_str()));
    }

    // The tables are all still there and nothing extra appeared or vanished.
    let (invoices, stores) = state
        .db
        .call(|c| {
            let i: i64 = c.query_row("SELECT COUNT(*) FROM invoices", [], |r| r.get(0))?;
            let s: i64 = c.query_row("SELECT COUNT(*) FROM stores", [], |r| r.get(0))?;
            Ok((i, s))
        })
        .await
        .unwrap();
    assert_eq!(invoices as usize, made.len());
    assert_eq!(stores, 1);

    // The same hostile order and amount is the same payment (idempotent) ...
    let (order, id, sats) = made
        .iter()
        .find(|(o, _, _)| o == "' OR '1'='1")
        .expect("the quote-and-OR text is accepted as an ordinary order id");
    let (again, body) = create(&client, &base, &key, order, *sats).await;
    assert_eq!(again, 200);
    assert_eq!(body["id"].as_str(), Some(id.as_str()));
    // ... but a quote or % in one order id never matches another order.
    let (plain_status, plain) = create(&client, &base, &key, "wc-2", *sats).await;
    assert_eq!(plain_status, 201, "a different order is a new payment");
    assert_ne!(plain["id"].as_str(), Some(id.as_str()));

    // Hostile text in a URL path or a key finds nothing and breaks nothing.
    for path in [
        "/api/v1/invoices/%27%20OR%20%271%27%3D%271",
        "/i/%27%20OR%20%271%27%3D%271/json",
        "/i/%27%3B%20DROP%20TABLE%20invoices%3B--/status",
    ] {
        let r = client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .bearer_auth(&key)
            .send()
            .await
            .unwrap();
        assert!(
            r.status().as_u16() == 404 || r.status().as_u16() == 400,
            "{path} gave {}",
            r.status()
        );
    }
    let bad_key = client
        .get(format!("{base}/api/v1/invoices/{}", made[0].1))
        .header("host", "localhost")
        .bearer_auth("' OR '1'='1")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_key.status(), 401);

    // The customer's checkout data is JSON with a JSON content type and
    // nosniff, so script text in an order id is data, not markup; the
    // checkout page itself never echoes it.
    let script_invoice = made
        .iter()
        .find(|(o, _, _)| o.contains("<script>"))
        .expect("the script text is accepted as an ordinary order id");
    let json = client
        .get(format!("{base}/i/{}/json", script_invoice.1))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert!(json.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("application/json"));
    assert_eq!(json.headers()["x-content-type-options"], "nosniff");
    let page = client
        .get(format!("{base}/i/{}", script_invoice.1))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!page.contains("<script>alert(1)</script>"));

    // A spreadsheet formula in an order id is defused in the CSV export.
    let csv = client
        .get(format!("{base}/api/v1/invoices.csv"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        csv.contains("amount_sats,paid_sats,received_sats,fiat_currency"),
        "the export says what the wallet received"
    );
    assert!(
        csv.contains("rate,rate_source,invoice_number,customer_name\r\n"),
        "the invoice number and customer name are the last columns"
    );
    assert!(
        csv.contains("'=HYPERLINK"),
        "formula is prefixed with a quote"
    );
    assert!(!csv.contains(",=HYPERLINK") && !csv.contains("\"=HYPERLINK"));
}

#[tokio::test]
async fn update_from_the_home_tab_needs_two_decisions_password_and_the_shown_digest() {
    // The helper's folders, in a throwaway place (only this test sets this).
    let dir = std::env::temp_dir().join(format!("ebp-updates-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("inbox")).unwrap();
    std::fs::create_dir_all(dir.join("status")).unwrap();
    std::env::set_var("EBP_UPDATES_DIR", &dir);
    let req_file = dir.join("inbox").join("request.json");
    let read_req = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(&req_file).unwrap()).unwrap()
    };

    let (base, state, _shop, _key) = serve_with(Config {
        update_check: false,
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        ..Config::default()
    })
    .await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::new();
    // Each call comes from its own pretend address, so the password brake (a few tries
    // a minute per client) stays out of the way; the brake has its own step at the end.
    let calls = std::cell::Cell::new(0u32);
    let post_from = |from: String, path: &str, body: serde_json::Value, signed_in: bool| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("x-forwarded-for", from)
            .json(&body);
        if signed_in {
            r = r.header("cookie", &cookie).header("x-ebp-csrf", &csrf);
        }
        r.send()
    };
    let post = |path: &str, body: serde_json::Value, signed_in: bool| {
        calls.set(calls.get() + 1);
        post_from(format!("10.9.0.{}", calls.get()), path, body, signed_in)
    };
    let newer = "99.0.0-rc1";
    let digest = format!("sha256:{}", "a".repeat(64));

    // Not signed in: refused.
    let r = post(
        "/admin/update/check",
        serde_json::json!({"version": newer}),
        false,
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // Helper not installed yet: a clear refusal, and no request is written.
    let r = post(
        "/admin/update/check",
        serde_json::json!({"version": newer}),
        true,
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 409);
    assert!(r.text().await.unwrap().contains("not installed"));
    assert!(!req_file.exists());

    std::fs::write(
        dir.join("status").join("helper.json"),
        r#"{"helper_version":1,"at":1}"#,
    )
    .unwrap();

    // Never older, never the same, never something that is not a version.
    for (v, words) in [
        ("0.0.1", "older"),
        (env!("CARGO_PKG_VERSION"), "already runs"),
        ("1.0.0; reboot", "version number"),
    ] {
        let r = post(
            "/admin/update/check",
            serde_json::json!({"version": v}),
            true,
        )
        .await
        .unwrap();
        assert_eq!(r.status().as_u16(), 400, "{v}");
        assert!(r.text().await.unwrap().contains(words), "{v}");
        assert!(!req_file.exists(), "no request for {v}");
    }

    // First decision: a check request with only the version and an id.
    let r = post(
        "/admin/update/check",
        serde_json::json!({"version": newer}),
        true,
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let req = read_req();
    assert_eq!(req["action"], "check");
    assert_eq!(req["version"], newer);
    assert!(req.get("digest").is_none());
    std::fs::remove_file(&req_file).unwrap();

    // The version endpoint shows the helper and its answer.
    let status = format!(
        r#"{{"state":"ready","code":"ok","request_id":"{}","running":"{}","version":"{newer}","digest":"{digest}","commit":"{}","run_url":"","at":{}}}"#,
        req["id"].as_str().unwrap(),
        env!("CARGO_PKG_VERSION"),
        "b".repeat(40),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    );
    std::fs::write(dir.join("status").join("status.json"), status).unwrap();
    let v: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/version"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["helper_version"], 1);
    assert_eq!(v["helper_status"]["state"], "ready");
    assert_eq!(v["helper_status"]["digest"], digest);

    // Second decision: a different digest than the one shown is refused.
    let apply = |d: &str, pw: &str| serde_json::json!({"version": newer, "digest": d, "password": pw, "backup_ack": true, "seed_ack": true});
    let other = format!("sha256:{}", "c".repeat(64));
    let r = post(
        "/admin/update/apply",
        apply(&other, "a good long password"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 409);
    assert!(!req_file.exists());
    // Both promises are required, whatever the page sent: nothing is written without them.
    for (backup, seed, word) in [
        (false, true, "backup"),
        (true, false, "recovery words"),
        (false, false, "backup"),
    ] {
        let r = post(
            "/admin/update/apply",
            serde_json::json!({"version": newer, "digest": digest, "password": "a good long password", "backup_ack": backup, "seed_ack": seed}),
            true,
        )
        .await
        .unwrap();
        assert_eq!(r.status().as_u16(), 400);
        assert!(r.text().await.unwrap().contains(word));
        assert!(!req_file.exists());
    }
    // An old page that sends neither is refused the same way.
    let r = post(
        "/admin/update/apply",
        serde_json::json!({"version": newer, "digest": digest, "password": "a good long password"}),
        true,
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(!req_file.exists());
    // A wrong password is refused.
    let r = post(
        "/admin/update/apply",
        apply(&digest, "not my password"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(r.text().await.unwrap().contains("admin password"));
    assert!(!req_file.exists());
    // The right password and the shown digest: an apply request for exactly that digest.
    let r = post(
        "/admin/update/apply",
        apply(&digest, "a good long password"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let req = read_req();
    assert_eq!(req["action"], "apply");
    assert_eq!(req["version"], newer);
    assert_eq!(req["digest"], digest);

    // The update screens share the password brake: from one address, the tries past
    // the per-minute limit are refused (429) before any password is checked.
    std::fs::remove_file(&req_file).unwrap();
    let mut last = 0;
    for _ in 0..(easy_bitcoin_payments::ratelimit::PASSWORD_TRIES_PER_MINUTE + 1) {
        last = post_from(
            "10.9.9.9".to_string(),
            "/admin/update/apply",
            apply(&digest, "another guess"),
            true,
        )
        .await
        .unwrap()
        .status()
        .as_u16();
    }
    assert_eq!(last, 429);
    assert!(!req_file.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn passkeys_sign_in_approve_actions_and_backup_codes_still_work() {
    use std::sync::atomic::{AtomicU32, Ordering};
    const RP: &str = "pay.example.com";
    const ORIGIN: &str = "https://pay.example.com";
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        public_base_url: ORIGIN.to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.5.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let json = |r: reqwest::Response| async move { r.json::<serde_json::Value>().await.unwrap() };
    let cookie_of = |r: &reqwest::Response| {
        r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    };

    // Sign in (no second step yet), turn the app code on, add a passkey.
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    let cookie = cookie_of(&login);
    let csrf = json(login).await["csrf"].as_str().unwrap().to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));
    let started = json(
        send(
            "/admin/2fa/start",
            sess,
            serde_json::json!({"admin_password": pw}),
        )
        .await
        .unwrap(),
    )
    .await;
    let secret = started["secret"].as_str().unwrap().to_string();
    let done = json(
        send(
            "/admin/2fa/confirm",
            sess,
            serde_json::json!({"code": app_code(&secret, step0)}),
        )
        .await
        .unwrap(),
    )
    .await;
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    let key = SoftKey::new();
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[0]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let challenge = begun["options"]["challenge"].as_str().unwrap().to_string();
    let mut reg = key.registration(&challenge, RP, ORIGIN);
    reg["challenge"] = serde_json::json!(challenge);
    reg["name"] = serde_json::json!("Soft key");
    let r = send("/admin/passkeys/finish", sess, reg).await.unwrap();
    assert_eq!(r.status().as_u16(), 200);

    // The session page says passkeys exist.
    let st = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["passkeys"], true);

    // Wrong password: no passkey options are handed out.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": "nope nope nope nope"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // Right password, no code: the answer offers the passkey.
    let begin_login = || async {
        let r = send("/admin/login", None, serde_json::json!({"password": pw}))
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200);
        json(r).await
    };
    let first = begin_login().await;
    assert_eq!(first["code_required"], true);
    assert_eq!(first["passkey"]["rpId"], RP);
    assert_eq!(first["passkey"]["allowCredentials"][0]["id"], key.id());
    let ch = first["passkey"]["challenge"].as_str().unwrap().to_string();

    // A passkey this server does not know is refused (400, not "signed out"), and a
    // challenge that was answered once is gone.
    let stranger = SoftKey::new();
    let r = send(
        "/admin/login/passkey",
        None,
        stranger.assertion(&ch, RP, ORIGIN),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send("/admin/login/passkey", None, key.assertion(&ch, RP, ORIGIN))
        .await
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        400,
        "a used-up challenge stays used up"
    );

    // An answer made for another web address is refused.
    let second = begin_login().await;
    let ch = second["passkey"]["challenge"].as_str().unwrap().to_string();
    let r = send(
        "/admin/login/passkey",
        None,
        key.assertion(&ch, RP, "https://evil.example.net"),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // Without ever typing the password there is nothing to answer.
    let r = send(
        "/admin/login/passkey",
        None,
        key.assertion("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", RP, ORIGIN),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // The right passkey signs in.
    let third = begin_login().await;
    let ch = third["passkey"]["challenge"].as_str().unwrap().to_string();
    let r = send("/admin/login/passkey", None, key.assertion(&ch, RP, ORIGIN))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let cookie2 = cookie_of(&r);
    let csrf2 = json(r).await["csrf"].as_str().unwrap().to_string();
    let sess2 = Some((cookie2.as_str(), csrf2.as_str()));

    // A backup code still signs in too.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[1]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);

    // Approving a protected action with a passkey. The approval is for the session that
    // asked: another session cannot finish it.
    let sb = json(
        send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sb["options"]["rpId"], RP);
    let ch = sb["options"]["challenge"].as_str().unwrap().to_string();
    let r = send(
        "/admin/passkeys/stepup/finish",
        sess,
        key.assertion(&ch, RP, ORIGIN),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "another session cannot use it");
    let sb = json(
        send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    let ch = sb["options"]["challenge"].as_str().unwrap().to_string();
    let fin = json(
        send(
            "/admin/passkeys/stepup/finish",
            sess2,
            key.assertion(&ch, RP, ORIGIN),
        )
        .await
        .unwrap(),
    )
    .await;
    let ticket = format!("pk:{}", fin["ticket"].as_str().unwrap());

    // Not signed in: nothing to approve.
    let r = send("/admin/passkeys/stepup/begin", None, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // The ticket does not skip the password.
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": "nope nope nope nope", "code": ticket}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // With the password it stands in for the code, once.
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": pw, "code": ticket}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200, "the passkey approval is accepted");
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": pw, "code": ticket}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(json(r).await.to_string().contains("already used"));
    // A made-up ticket is no better.
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": pw, "code": "pk:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // With no passkeys there is nothing to approve with; the backup codes still work
    // for the turn-off buttons.
    let r = send(
        "/admin/passkeys/disable",
        sess2,
        serde_json::json!({"admin_password": pw, "code": codes[2]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(json(r).await["passkey"], serde_json::Value::Null);
}

/// A tiny barkd stand-in for the wallet step: the create is refused (a wallet
/// is already there), the balance probe answers, and ark-info says signet.
async fn wallet_already_there_barkd() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = if req.starts_with("POST /api/v1/wallet/create") {
                    ("409 Conflict", "{}")
                } else if req.starts_with("GET /api/v1/wallet/ark-info") {
                    ("200 OK", r#"{"network": "signet"}"#)
                } else if req.starts_with("GET /api/v1/wallet/balance") {
                    ("200 OK", r#"{"spendable_sat": 0}"#)
                } else {
                    ("404 Not Found", "{}")
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    base
}

/// A server whose setup has not been done yet, pointed at `barkd_url`.
async fn serve_fresh_setup(barkd_url: String, tried_before: bool) -> (String, AppState) {
    let config = Arc::new(Config {
        barkd_url,
        barkd_token: Some("t".into()),
        public_base_url: "http://localhost:8080".into(),
        ..Config::default()
    });
    let db = Db::open(":memory:").unwrap();
    if tried_before {
        db.call(|c| easy_bitcoin_payments::settings::set(c, "setup_wallet_create_tried", "true"))
            .await
            .unwrap();
    }
    let state = AppState {
        db,
        config,
        rates: Arc::new(RateService::new()),
        wallet: Arc::new(StubWallet::new()),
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
    (base, state)
}

#[tokio::test]
async fn setup_never_adopts_a_wallet_it_did_not_make() {
    let barkd = wallet_already_there_barkd().await;
    let (base, state) = serve_fresh_setup(barkd, false).await;
    let client = reqwest::Client::new();
    // Asking twice must not adopt it the second time either.
    for _ in 0..2 {
        let resp = client
            .post(format!("{base}/setup/wallet"))
            .header("host", "localhost")
            .json(&serde_json::json!({ "network": "signet" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 409);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(
            body.to_string().contains("did not make"),
            "plain refusal expected: {body}"
        );
    }
    let created = state
        .db
        .call(|c| easy_bitcoin_payments::settings::get_bool(c, "setup_wallet_created"))
        .await
        .unwrap();
    assert!(!created, "a wallet made by someone else is never the till");
    let status: serde_json::Value = client
        .get(format!("{base}/setup/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["wallet_created"], false, "{status}");
}

#[tokio::test]
async fn setup_resumes_with_a_wallet_its_own_earlier_attempt_made() {
    // The first create went through at barkd but the answer was lost.
    let barkd = wallet_already_there_barkd().await;
    let (base, state) = serve_fresh_setup(barkd, true).await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/setup/wallet"))
        .header("host", "localhost")
        .json(&serde_json::json!({ "network": "signet" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let created = state
        .db
        .call(|c| easy_bitcoin_payments::settings::get_bool(c, "setup_wallet_created"))
        .await
        .unwrap();
    assert!(created);
}

#[tokio::test]
async fn fresh_setup_defaults_to_mainnet_and_requires_confirmation() {
    let barkd = wallet_already_there_barkd().await;
    let (base, _state) = serve_fresh_setup(barkd.clone(), false).await;
    let client = reqwest::Client::new();

    // 1. Fresh install with no EBP_MODE override opens /setup in live (mainnet) mode.
    let status: serde_json::Value = client
        .get(format!("{base}/setup/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["mode"], "live", "{status}");

    // 2. Omitting network and mainnet_understood is refused with the tick-box message.
    let resp = client
        .post(format!("{base}/setup/wallet"))
        .header("host", "localhost")
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body = resp.text().await.unwrap();
    assert!(body.contains("Tick the box"), "{body}");

    // 3. Explicit EBP_MODE=test still starts /setup on signet (test mode).
    let config = Arc::new(Config {
        barkd_url: barkd,
        barkd_token: Some("t".into()),
        public_base_url: "http://localhost:8080".into(),
        mode: "test".into(),
        mode_explicit: true,
        ..Config::default()
    });
    let state = AppState {
        db: Db::open(":memory:").unwrap(),
        config,
        rates: Arc::new(RateService::new()),
        wallet: Arc::new(StubWallet::new()),
        webhooks: Arc::new(WebhookEmitter::new(5)),
        pow: easy_bitcoin_payments::pow::PowTracker::new(),
        logo_cache: easy_bitcoin_payments::routes::brand::LogoCache::new(),
        pay_link_image_cache: easy_bitcoin_payments::routes::pay_links::PayLinkImageCache::new(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let test_base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router(state)).await;
    });
    let test_status: serde_json::Value = client
        .get(format!("{test_base}/setup/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_status["mode"], "test", "{test_status}");
}

#[tokio::test]
async fn running_the_shop_step_again_never_changes_payout_or_password() {
    const FIRST: &str = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    const OTHER: &str = "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7";
    let (base, state) = serve_fresh_setup("http://127.0.0.1:9/api/v1".into(), false).await;
    state
        .db
        .call(|c| {
            easy_bitcoin_payments::config::save_mode(c, "test")?;
            store::create(c, "Shop", None)?;
            easy_bitcoin_payments::payout::set_initial(c, FIRST, "test")?;
            easy_bitcoin_payments::admin_auth::set_password(c, "the first long password 1", 1_000)
        })
        .await
        .unwrap();
    let read = || async {
        state
            .db
            .call(|c| {
                Ok((
                    easy_bitcoin_payments::payout::effective(c, None, "test")?,
                    easy_bitcoin_payments::admin_auth::stored_hash(c)?,
                ))
            })
            .await
            .unwrap()
    };
    let before = read().await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/setup/store"))
        .header("host", "localhost")
        .json(&serde_json::json!({
            "name": "Shop",
            "payout_address": OTHER,
            "admin_password": "a long new password 4821"
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let after = read().await;
    assert_eq!(after.0.as_deref(), Some(FIRST), "payout address unchanged");
    assert_eq!(after.1, before.1, "admin password unchanged");
}

/// A barkd stand-in that only answers ark-info, with this server key.
async fn ark_info_barkd(server_pubkey: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = if req.starts_with("GET /api/v1/wallet/ark-info") {
                    format!(r#"{{"network": "signet", "server_pubkey": "{server_pubkey}"}}"#)
                } else {
                    "{}".to_string()
                };
                let status = if body == "{}" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    base
}

#[tokio::test]
async fn an_ark_address_for_another_ark_server_is_refused_when_saved() {
    // Second's server key: the address below was made for a different server.
    let barkd =
        ark_info_barkd("0375b2e4f6abe5b00736359de211c35d9e72b615e5fd424d8ad1e68a8b300b97b5").await;
    let config = Config {
        password_hash_iterations: 1_000,
        barkd_url: barkd,
        barkd_token: Some("t".into()),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/admin/payout"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "address": "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh",
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body = resp.text().await.unwrap();
    assert!(body.contains("different Ark server"), "{body}");
}

#[tokio::test]
async fn a_restore_whose_answer_was_lost_carries_on_and_shows_the_words_again() {
    const WORDS: &str =
        "abandon ability able about above absent absorb abstract absurd abuse access accident";
    let restore = serde_json::json!({
        "network": "signet", "mnemonic": WORDS, "paper_copies_exist": true
    });
    // Never tried here before: a wallet that is already there is not restored over.
    let (base, state) = serve_fresh_setup(wallet_already_there_barkd().await, false).await;
    for attempt in 1..=2 {
        let resp = reqwest::Client::new()
            .post(format!("{base}/setup/wallet"))
            .header("host", "localhost")
            .json(&restore)
            .send()
            .await
            .unwrap();
        // Trying again must not turn a wallet that was never ours into ours.
        assert_eq!(resp.status().as_u16(), 409, "attempt {attempt}");
    }
    let tried = state
        .db
        .call(|c| easy_bitcoin_payments::settings::get_bool(c, "setup_wallet_create_tried"))
        .await
        .unwrap();
    assert!(
        !tried,
        "a clear refusal must not leave the attempt remembered"
    );

    // This wizard's own earlier restore went through, but its answer was lost.
    let (base, state) = serve_fresh_setup(wallet_already_there_barkd().await, true).await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/setup/wallet"))
        .header("host", "localhost")
        .json(&restore)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let (created, restored, confirmed) = state
        .db
        .call(|c| {
            use easy_bitcoin_payments::settings::get_bool;
            Ok((
                get_bool(c, "setup_wallet_created")?,
                get_bool(c, "setup_wallet_restored")?,
                get_bool(c, "setup_backup_confirmed")?,
            ))
        })
        .await
        .unwrap();
    assert!(created && restored);
    assert!(
        !confirmed,
        "the words are shown again to check against the paper copy"
    );
}

#[tokio::test]
async fn owner_and_api_answers_are_never_cached() {
    let (base, state, _store, key) = serve().await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::new();
    let r = client
        .get(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["cache-control"], "no-store");
    let r = client
        .get(format!("{base}/admin/session"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["cache-control"], "no-store");
}

/// A barkd stand-in that answers only the next-round question.
async fn next_round_barkd(start_time: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = if req.starts_with("GET /api/v1/wallet/next-round") {
                    ("200 OK", format!(r#"{{"start_time": "{start_time}"}}"#))
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    base
}

#[tokio::test]
async fn home_gets_the_next_round_time_only_while_a_renewal_is_waiting_for_one() {
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        barkd_url: next_round_barkd("2026-11-21T22:00:00Z").await,
        barkd_token: Some("t".into()),
        ..Config::default()
    })
    .await;
    let status = || async {
        client
            .get(format!("{base}/api/v1/admin/status"))
            .header("host", "localhost")
            .bearer_auth("adm1n")
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };

    // Nothing waiting: no time is asked for or shown.
    let st = status().await;
    assert_eq!(st["counters"]["renewals_waiting"], 0);
    assert!(st["wallet"]["next_round_at"].is_null());

    // A renewal asked for and not finished: the next round time comes with the status.
    state
        .db
        .call(|c| {
            c.execute(
                "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
                 VALUES ('r1','renew',4000,'','requested','asked to renew 1 coins in the Ark server''s next round',1000)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let st = status().await;
    assert_eq!(st["counters"]["renewals_waiting"], 1);
    assert_eq!(st["wallet"]["next_round_at"], "2026-11-21T22:00:00Z");
}

/// A barkd stand-in with two coins, one of them held by a round nobody here asked for.
async fn round_holding_barkd() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = if req.starts_with("GET /api/v1/wallet/next-round") {
                    (
                        "200 OK",
                        r#"{"start_time": "2026-11-29T03:50:16Z"}"#.to_string(),
                    )
                } else if req.starts_with("GET /api/v1/wallet/vtxos") {
                    (
                        "200 OK",
                        r#"[{"id": "held:0", "amount_sat": 3000, "expiry_height": 900000, "state": {"type": "spendable"}},
                            {"id": "free:0", "amount_sat": 1871, "expiry_height": 900000, "state": {"type": "spendable"}}]"#
                            .to_string(),
                    )
                } else if req.starts_with("GET /api/v1/wallet/rounds") {
                    (
                        "200 OK",
                        r#"[{"id": 15, "state": "pending", "participation": {"inputs": ["held:0"], "outputs": []}}]"#
                            .to_string(),
                    )
                } else if req.starts_with("GET /api/v1/wallet/balance") {
                    (
                        "200 OK",
                        r#"{"spendable_sat": 4871, "pending_in_round_sat": 0}"#.to_string(),
                    )
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    base
}

#[tokio::test]
async fn home_shows_coins_a_round_holds_even_when_the_wallet_started_it() {
    let client = reqwest::Client::new();
    let (base, _state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        barkd_url: round_holding_barkd().await,
        barkd_token: Some("t".into()),
        ..Config::default()
    })
    .await;
    let st = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    // No renewal was recorded here, and the wallet's own figure says 0 in a
    // round, yet the round list holds one coin: Home is told how much, and when.
    assert_eq!(st["counters"]["renewals_waiting"], 0);
    assert_eq!(st["wallet"]["in_round_sats"], 3000);
    assert_eq!(st["wallet"]["in_round_coins"], 1);
    assert_eq!(st["wallet"]["next_round_at"], "2026-11-29T03:50:16Z");
}

#[tokio::test]
async fn the_invoices_tab_is_owner_only_off_by_default_and_numbers_invoices() {
    let client = reqwest::Client::new();
    let (base, state, _store, key) = serve().await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let get = |path: &str| {
        client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
    };
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
    };

    // A shop key is never enough, and neither is no sign-in.
    for res in [
        client
            .get(format!("{base}/api/v1/admin/invoices"))
            .header("host", "localhost")
            .bearer_auth(&key)
            .send()
            .await
            .unwrap(),
        client
            .get(format!("{base}/api/v1/admin/invoices"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(res.status(), 401);
    }

    // Off until the owner turns it on.
    let s: serde_json::Value = get("/api/v1/admin/invoices/settings")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["enabled"], false);
    assert_eq!(s["next_number"], "1");
    assert_eq!(s["store_name"], "Flow Shop");
    assert_eq!(
        s["currencies"],
        serde_json::json!([]),
        "no price looked up yet: sats only"
    );
    let off = post("/api/v1/admin/invoices", serde_json::json!({"sats": 25000}))
        .send()
        .await
        .unwrap();
    assert_eq!(off.status(), 409);
    // A change without the CSRF token is refused.
    let no_csrf = client
        .post(format!("{base}/api/v1/admin/invoices/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), 401);
    let on = post(
        "/api/v1/admin/invoices/enabled",
        serde_json::json!({"enabled": true}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(on.status(), 200);

    // The first invoice is number 1.
    let res = post(
        "/api/v1/admin/invoices",
        serde_json::json!({"sats": 25000, "note": "Bathroom tap repair", "customer_name": "Sam Rivera"}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(res.status(), 201);
    let first: serde_json::Value = res.json().await.unwrap();
    assert_eq!(first["invoice_number"], "1");
    assert_eq!(first["customer_name"], "Sam Rivera");
    assert_eq!(first["note"], "Bathroom tap repair");
    assert_eq!(first["status"], "pending");
    assert_eq!(first["amount_sats"], 25000);
    assert!(first["ark_address"].as_str().is_some_and(|a| !a.is_empty()));
    let created = chrono_secs(first["created_at"].as_str().unwrap());
    let expires = chrono_secs(first["expires_at"].as_str().unwrap());
    // `created_at` and `expires_at` come from two separate clock reads, so
    // they can land either side of a second boundary: allow one second.
    let paid_for = expires - created;
    assert!(
        (24 * 3600 - 1..=24 * 3600).contains(&paid_for),
        "an invoice can be paid for 24 hours (got {paid_for} seconds)"
    );

    // A used number (any case) is refused; a typed label is fine; counting goes on.
    let dup = post(
        "/api/v1/admin/invoices",
        serde_json::json!({"sats": 1000, "invoice_number": "1"}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(dup.status(), 409);
    let typed: serde_json::Value = post(
        "/api/v1/admin/invoices",
        serde_json::json!({"sats": 1000, "invoice_number": "INV-7", "customer_name": "Alex"}),
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(typed["invoice_number"], "INV-7");
    let next: serde_json::Value = post("/api/v1/admin/invoices", serde_json::json!({"sats": 2000}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(next["invoice_number"], "2");

    // List and search.
    let all: Vec<serde_json::Value> = get("/api/v1/admin/invoices")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0]["invoice_number"], "2", "newest first");
    let found: Vec<serde_json::Value> = get("/api/v1/admin/invoices?q=rivera")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["id"], first["id"]);

    // One invoice as it is now (the page asks while it is on screen); the
    // settings say the largest so far, for the "is this right?" check.
    let one: serde_json::Value = get(&format!(
        "/api/v1/admin/invoices/{}",
        first["id"].as_str().unwrap()
    ))
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(one["id"], first["id"]);
    assert_eq!(one["status"], "pending");
    assert_eq!(one["payments"], serde_json::json!([]));
    let s2: serde_json::Value = get("/api/v1/admin/invoices/settings")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s2["largest_sats"], 25000);
    assert_eq!(s2["prices"], serde_json::json!({}));
    let missing = get("/api/v1/admin/invoices/no-such-invoice")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);

    // Cancel one of them; a shop order cannot be reached through this route.
    let cancelled: serde_json::Value = post(
        &format!(
            "/api/v1/admin/invoices/{}/cancel",
            next["id"].as_str().unwrap()
        ),
        serde_json::json!({}),
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    let (_, shop_inv) = create(&client, &base, &key, "wc-1", 5000).await;
    let shop_cancel = post(
        &format!(
            "/api/v1/admin/invoices/{}/cancel",
            shop_inv["id"].as_str().unwrap()
        ),
        serde_json::json!({}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(shop_cancel.status(), 404);
    let shop_get = get(&format!(
        "/api/v1/admin/invoices/{}",
        shop_inv["id"].as_str().unwrap()
    ))
    .send()
    .await
    .unwrap();
    assert_eq!(
        shop_get.status(),
        404,
        "a shop order is not on the Invoices tab"
    );

    // The invoices file starts with the number and name; the payments file has them last.
    let csv = get("/api/v1/admin/invoices.csv")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert!(lines[0].ends_with(
        "invoice_number,customer_name,created_at,paid_at,status,amount_sats,paid_sats,fiat_currency,fiat_amount,note,late_sats,late_at"
    ));
    assert_eq!(lines.len(), 4, "{csv}");
    assert!(lines[1].starts_with("1,Sam Rivera,"), "{csv}");
    assert!(lines[1].ends_with(",Bathroom tap repair,0,"), "{csv}");
    let payments = get("/api/v1/invoices.csv")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(payments.contains(",1,Sam Rivera\r\n"), "{payments}");

    // Turned off again: no new invoices, the list still reads.
    post(
        "/api/v1/admin/invoices/enabled",
        serde_json::json!({"enabled": false}),
    )
    .send()
    .await
    .unwrap();
    let off_again = post("/api/v1/admin/invoices", serde_json::json!({"sats": 1000}))
        .send()
        .await
        .unwrap();
    assert_eq!(off_again.status(), 409);
    assert_eq!(
        get("/api/v1/admin/invoices").send().await.unwrap().status(),
        200
    );
}

/// An invoice made in sats keeps the day's USD price next to it, so the bookkeeping
/// files can show a labelled estimate later; with no price on hand it keeps nothing
/// and the invoice is made all the same. One priced in a currency needs no estimate.
#[tokio::test]
async fn a_sats_invoice_keeps_the_days_usd_price_for_the_bookkeeping_files() {
    async fn made_with(rates: RateService, body: serde_json::Value) -> Option<serde_json::Value> {
        let client = reqwest::Client::new();
        let (base, state, _store, _key) = serve_with_rates(Config::default(), rates).await;
        let (cookie, csrf) = owner_session(&base, &state).await;
        let post = |path: &str, body: serde_json::Value| {
            client
                .post(format!("{base}{path}"))
                .header("host", "localhost")
                .header("cookie", &cookie)
                .header("x-ebp-csrf", &csrf)
                .json(&body)
        };
        let on = post(
            "/api/v1/admin/invoices/enabled",
            serde_json::json!({"enabled": true}),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(on.status(), 200);
        let res = post("/api/v1/admin/invoices", body).send().await.unwrap();
        assert_eq!(res.status(), 201);
        let made: serde_json::Value = res.json().await.unwrap();
        let id = made["id"].as_str().unwrap().to_string();
        let meta: String = state
            .db
            .call(move |c| {
                Ok(c.query_row(
                    "SELECT metadata_json FROM invoices WHERE id = ?1",
                    rusqlite::params![id],
                    |r| r.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&meta)
            .unwrap()
            .get("est_price")
            .cloned()
    }

    // In sats, with a price on hand: the USD price is kept.
    let kept = made_with(
        RateService::seeded_for_tests(&[("USD", 40_000.0)]),
        serde_json::json!({"sats": 25_000}),
    )
    .await
    .expect("the price should be kept");
    assert_eq!(kept["currency"], "USD");
    assert_eq!(kept["rate"], "40000.00");
    assert!(kept["at"].as_i64().is_some_and(|t| t > 0), "{kept}");

    // In sats, with no price: nothing is kept, and the invoice still works.
    assert!(
        made_with(RateService::new(), serde_json::json!({"sats": 25_000}))
            .await
            .is_none()
    );

    // Priced in euros: the invoice itself holds the price, so nothing extra is kept.
    assert!(made_with(
        RateService::seeded_for_tests(&[("USD", 40_000.0), ("EUR", 36_000.0)]),
        serde_json::json!({"fiat": {"amount": "10.00", "currency": "EUR"}}),
    )
    .await
    .is_none());
}

/// Seconds since 1970 from the server's RFC 3339 times (UTC, "Z").
fn chrono_secs(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}

#[tokio::test]
async fn use_your_own_address_is_off_until_turned_on_and_checks_before_changing_anything() {
    let (base, state, _store_id, key) = serve().await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::new();
    let get = |path: &str| {
        client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
    };
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
    };

    // A shop key is never enough.
    let res = client
        .get(format!("{base}/api/v1/admin/address"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    let a: serde_json::Value = get("/api/v1/admin/address")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(a["enabled"], false);
    assert_eq!(a["step"], "idle");
    assert_eq!(a["record"]["type"], "A");
    assert_eq!(a["record"]["proxy"], "DNS only");

    // Off: checking is refused.
    let off = post(
        "/api/v1/admin/address/check",
        serde_json::json!({"name": "pay.myshop.com"}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(off.status(), 400);

    let on = post(
        "/api/v1/admin/address/enabled",
        serde_json::json!({"enabled": true}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(on.status(), 200);

    // Only plain domain names; an IP or a free sslip.io name is refused.
    for bad in [
        "203.0.113.7",
        "nodot",
        "203-0-113-7.sslip.io",
        "pay.myshop.com;rm -rf /",
    ] {
        let res = post(
            "/api/v1/admin/address/check",
            serde_json::json!({"name": bad}),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(res.status(), 400, "{bad} accepted");
    }
    // A name that does not exist: explained, and nothing moves on.
    let res: serde_json::Value = post(
        "/api/v1/admin/address/check",
        serde_json::json!({"name": "pay.does-not-exist.invalid"}),
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(res["finding"]["result"], "not_there_yet", "{res}");
    let a: serde_json::Value = get("/api/v1/admin/address")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(a["step"], "idle");
    assert_eq!(a["name"], "pay.does-not-exist.invalid");

    // The next steps need a passed check first.
    for path in [
        "/api/v1/admin/address/serve",
        "/api/v1/admin/address/make-main",
        "/api/v1/admin/address/go-back",
    ] {
        let res = post(path, serde_json::json!({})).send().await.unwrap();
        assert_eq!(res.status(), 400, "{path} allowed without a check");
    }

    // The check page answers only the current token, and nothing else.
    let token = state
        .db
        .call(|c| Ok(easy_bitcoin_payments::own_domain::load(c)?.token.unwrap()))
        .await
        .unwrap();
    let page = client
        .get(format!("{base}/.well-known/ebp-check/{token}"))
        .header("host", "pay.does-not-exist.invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(page.text().await.unwrap(), token);
    for wrong in [
        "0123456789abcdef0123456789abcdef",
        "nope",
        "../../etc/passwd",
    ] {
        let res = client
            .get(format!("{base}/.well-known/ebp-check/{wrong}"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404, "{wrong}");
    }

    // The shop's calls are noted by host name (for "has the shop moved?").
    let _ = client
        .get(format!("{base}/api/v1/invoices/inv_nope"))
        .header("host", "pay.myshop.com")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    let a: serde_json::Value = get("/api/v1/admin/address")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(a["shop_host"], "pay.myshop.com");

    // Checking a second domain while already Serving or ServeRequested is refused
    // (must cancel first so aliases never leak).
    for busy in [
        easy_bitcoin_payments::own_domain::Step::Serving,
        easy_bitcoin_payments::own_domain::Step::ServeRequested,
    ] {
        state
            .db
            .call(move |c| {
                easy_bitcoin_payments::own_domain::save(
                    c,
                    &easy_bitcoin_payments::own_domain::MoveState {
                        step: busy,
                        name: Some("pay.first.example".into()),
                        ..Default::default()
                    },
                )
            })
            .await
            .unwrap();
        let res = post(
            "/api/v1/admin/address/check",
            serde_json::json!({"name": "pay.second.example"}),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(res.status(), 400, "check must be refused during {busy:?}");
    }

    // make-main and go-back refuse cleanly when the host address helper is missing.
    state
        .db
        .call(|c| {
            easy_bitcoin_payments::own_domain::save(
                c,
                &easy_bitcoin_payments::own_domain::MoveState {
                    step: easy_bitcoin_payments::own_domain::Step::Main,
                    name: Some("pay.myshop.com".into()),
                    backup: Some("203-0-113-7.sslip.io".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let gb = post("/api/v1/admin/address/go-back", serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(gb.status(), 400, "go-back needs host helper installed");

    // After a move reaches Retired, starting a new move via /check is allowed
    // and an apex domain reports DNS record name "@".
    state
        .db
        .call(|c| {
            easy_bitcoin_payments::own_domain::save(
                c,
                &easy_bitcoin_payments::own_domain::MoveState {
                    step: easy_bitcoin_payments::own_domain::Step::Retired,
                    name: Some("old.myshop.com".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let retired_check = post(
        "/api/v1/admin/address/check",
        serde_json::json!({"name": "newshop.invalid"}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(
        retired_check.status(),
        200,
        "starting a fresh move from Retired must be allowed"
    );
    let apex: serde_json::Value = get("/api/v1/admin/address")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(apex["step"], "idle");
    assert_eq!(apex["name"], "newshop.invalid");
    assert_eq!(apex["record"]["name"], "@");
}

/// Invoice drill 7.3: while new payments are paused, the Invoices tab makes no invoice
/// and says why; an invoice made before still loads; after resuming it works again.
#[tokio::test]
async fn the_invoices_tab_makes_no_invoice_while_payments_are_paused() {
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    let on = post(
        "/api/v1/admin/invoices/enabled",
        serde_json::json!({"enabled": true}),
    )
    .await
    .unwrap();
    assert_eq!(on.status(), 200);
    let made = post("/api/v1/admin/invoices", serde_json::json!({"sats": 3_000}))
        .await
        .unwrap();
    assert_eq!(made.status(), 201);
    let made: serde_json::Value = made.json().await.unwrap();
    let id = made["id"].as_str().unwrap().to_string();

    let paused = post("/admin/pause", serde_json::json!({"paused": true}))
        .await
        .unwrap();
    assert_eq!(paused.status(), 200);
    let refused = post("/api/v1/admin/invoices", serde_json::json!({"sats": 3_000}))
        .await
        .unwrap();
    assert_eq!(refused.status(), 409);
    let body: serde_json::Value = refused.json().await.unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("New payments are paused"));
    let still = client
        .get(format!("{base}/api/v1/admin/invoices/{id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(still.status(), 200, "an invoice made before still loads");

    let resumed = post("/admin/pause", serde_json::json!({"paused": false}))
        .await
        .unwrap();
    assert_eq!(resumed.status(), 200);
    let again = post("/api/v1/admin/invoices", serde_json::json!({"sats": 3_000}))
        .await
        .unwrap();
    assert_eq!(again.status(), 201, "works again after resuming");
}

/// Home shows how much this server has received: every payment counted to an order or
/// invoice, added up by the server. Money that could not be counted is not in it.
#[tokio::test]
async fn home_gets_the_total_received_from_counted_payments_only() {
    let client = reqwest::Client::new();
    let (base, state, store_id, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    let status = || async {
        client
            .get(format!("{base}/api/v1/admin/status"))
            .header("host", "localhost")
            .bearer_auth("adm1n")
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let st = status().await;
    assert_eq!(st["counters"]["received_sats_total"], 0);
    assert_eq!(st["counters"]["payments_counted"], 0);
    assert_eq!(
        st["counters"]["milestone_sats"], 0,
        "no milestone before the first payment"
    );

    state
        .db
        .call(move |conn| {
            invoice::insert(
                conn,
                &invoice::NewInvoice {
                    id: "inv_total".to_string(),
                    store_id,
                    order_id: Some("wc-total".to_string()),
                    amount_sats: 30_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qtotal".to_string(),
                    expires_at: now_unix() + 600,
                    confs_required: 1,
                    metadata_json: "{}".to_string(),
                },
            )?;
            for (id, sats) in [("p1", 10_000_i64), ("p2", 20_000)] {
                conn.execute(
                    "INSERT INTO payments (id, invoice_id, rail, amount_sats, vtxo_id, detected_at)
                     VALUES (?1, 'inv_total', 'ark', ?2, ?1, 1)",
                    rusqlite::params![id, sats],
                )?;
            }
            conn.execute(
                "INSERT INTO unmatched_payments (id, address, rail, amount_sats, reason, detected_at, created_at)
                 VALUES ('u1', 'ark1qnowhere', 'ark', 5000, 'unknown_address', 1, 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let st = status().await;
    assert_eq!(
        st["counters"]["received_sats_total"], 30_000,
        "the uncounted 5,000 is not in it"
    );
    assert_eq!(st["counters"]["payments_counted"], 2);
    assert_eq!(
        st["counters"]["milestone_sats"], 1,
        "the first payment is the first milestone"
    );
}

/// The shop's own look on the checkout page: a logo picture (checked by its first bytes, at most
/// 500 KB, served from this server) and an accent colour, both in the checkout data.
#[tokio::test]
async fn the_checkout_shows_the_shops_logo_and_colour_and_takes_only_real_pictures() {
    use easy_bitcoin_payments::brand::MAX_LOGO_BYTES;
    let (base, state, store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let upload = |bytes: Vec<u8>| {
        client
            .post(format!("{base}/admin/brand/logo"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .header("content-type", "application/octet-stream")
            .body(bytes)
            .send()
    };
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    let png: Vec<u8> = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D', b'A',
        b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4,
        0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    // Nothing set: no logo to serve.
    let none = client
        .get(format!("{base}/brand/logo"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(none.status(), 404);

    // Not signed in: refused.
    let anon = client
        .post(format!("{base}/admin/brand/logo"))
        .header("host", "localhost")
        .body(png.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);

    // Only real pictures, and not too big.
    let svg =
        upload(b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>".to_vec())
            .await
            .unwrap();
    assert_eq!(svg.status(), 400);
    let mut big = png.clone();
    big.resize(MAX_LOGO_BYTES + 1, 0);
    assert_eq!(upload(big).await.unwrap().status(), 400, "just over 500 KB");
    let mut huge = png.clone();
    huge.resize(MAX_LOGO_BYTES + 50_000, 0);
    assert_eq!(
        upload(huge).await.unwrap().status(),
        413,
        "refused before it is read"
    );
    let mut medium = png.clone();
    medium.resize(300 * 1024, 0);
    assert_eq!(
        upload(medium).await.unwrap().status(),
        200,
        "300 KB logo is accepted under the 500 KB limit"
    );

    let ok = upload(png.clone()).await.unwrap();
    assert_eq!(ok.status(), 200);
    let v: serde_json::Value = ok.json().await.unwrap();
    let logo = v["logo"].as_str().unwrap().to_string();
    assert!(logo.starts_with("/brand/logo?v="));
    let served = client
        .get(format!("{base}{logo}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(served.status(), 200);
    assert_eq!(served.headers()["content-type"], "image/png");
    assert_eq!(
        served.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(served.bytes().await.unwrap().to_vec(), png);

    // Unversioned `/brand/logo` keeps the conservative fallback Cache-Control.
    let unversioned = client
        .get(format!("{base}/brand/logo"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(unversioned.status(), 200);
    assert_eq!(
        unversioned.headers()["cache-control"],
        "public, max-age=86400"
    );

    // A colour code only.
    assert_eq!(
        post("/admin/brand/accent", serde_json::json!({"accent": "blue"}))
            .await
            .unwrap()
            .status(),
        400
    );
    let v: serde_json::Value = post(
        "/admin/brand/accent",
        serde_json::json!({"accent": "#1A3F8F"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(v["accent"], "#1a3f8f");

    // The checkout page is told both.
    state
        .db
        .call(move |conn| {
            invoice::insert(
                conn,
                &invoice::NewInvoice {
                    id: "inv_brand".to_string(),
                    store_id,
                    order_id: Some("wc-brand".to_string()),
                    amount_sats: 1500,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qbrand".to_string(),
                    expires_at: now_unix() + 600,
                    confs_required: 1,
                    metadata_json: "{}".to_string(),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let d: serde_json::Value = client
        .get(format!("{base}/i/inv_brand/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(d["brand"]["accent"], "#1a3f8f");
    assert_eq!(d["brand"]["logo"], logo);

    // Removing goes back to the standard look and invalidates the logo cache.
    let v: serde_json::Value = post("/admin/brand/logo/remove", serde_json::json!({}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["logo"].is_null());
    let removed = client
        .get(format!("{base}/brand/logo"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 404);
    let v: serde_json::Value = post("/admin/brand/accent", serde_json::json!({"accent": null}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["accent"].is_null());
}

/// Home shows money next to sats in the owner's own currency: dollars until anything is
/// known, then the shop's usual currency, then whatever the owner chooses (only currencies
/// the server prices). Display only: nothing about orders changes.
#[tokio::test]
async fn home_shows_money_in_the_owners_own_currency() {
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;
    let post = |body: serde_json::Value| {
        client
            .post(format!("{base}/admin/display-currency"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&body)
            .send()
    };
    let status = || async {
        client
            .get(format!("{base}/api/v1/admin/status"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };

    let st = status().await;
    assert_eq!(st["display_currency"]["code"], "USD");
    assert_eq!(st["display_currency"]["source"], "default");
    assert_eq!(
        st["display_currency"]["choices"].as_array().unwrap().len(),
        7
    );
    assert!(
        st.get("usd_per_btc").is_some(),
        "the dollar price stays in the answer"
    );

    // Not signed in: refused.
    let anon = client
        .post(format!("{base}/admin/display-currency"))
        .header("host", "localhost")
        .json(&serde_json::json!({"currency": "EUR"}))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);

    // Only a currency the server prices.
    assert_eq!(
        post(serde_json::json!({"currency": "BTC"}))
            .await
            .unwrap()
            .status(),
        400
    );

    let ok = post(serde_json::json!({"currency": "eur"})).await.unwrap();
    assert_eq!(ok.status(), 200);
    let v: serde_json::Value = ok.json().await.unwrap();
    assert_eq!(v["code"], "EUR");
    assert_eq!(v["source"], "chosen");
    let st = status().await;
    assert_eq!(st["display_currency"]["code"], "EUR");

    let back: serde_json::Value = post(serde_json::json!({"currency": null}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(back["code"], "USD", "back to the automatic choice");
    assert_eq!(back["source"], "default");
}

#[tokio::test]
async fn payment_links_end_to_end_security_and_flows() {
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Admin routes require OwnerAuth.
    let unauth = client
        .get(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // 2. Disabled by default: public /pay endpoints return 404.
    assert_eq!(
        client
            .get(format!("{base}/pay"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        client
            .post(format!("{base}/pay/coffee"))
            .header("host", "localhost")
            .form(&[("amount", "5000")])
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // 3. Owner enables Payment Links and creates a fixed-price 5,000-sat link.
    let en = client
        .post(format!("{base}/api/v1/admin/pay-links/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(en.status(), 200);

    let created = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "coffee",
            "title": "Buy a coffee",
            "description": "Fresh roast",
            "currency": "SATS",
            "fixed_amount": "5000",
            "allow_custom": false,
            "allow_note": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let link_json: serde_json::Value = created.json().await.unwrap();
    let link_id = link_json["id"].as_str().unwrap().to_string();

    // 3b. Admin list additively exposes the store's accent colour (null until set).
    let list_res: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_res["enabled"], true);
    assert!(list_res["accent"].is_null());
    let set_accent = client
        .post(format!("{base}/admin/brand/accent"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "accent": "#1a7f5a" }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_accent.status(), 200);
    let list_res2: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_res2["accent"], "#1a7f5a");

    // 4. Directory and link pages render CSP-safe HTML without JS or inline styles.
    let dir_html = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dir_html.contains("Buy a coffee"));
    assert!(dir_html.contains("/assets/pay.css"));
    assert!(!dir_html.contains("<script>"));
    assert!(!dir_html.contains("<style>"));

    // 5. Cross-site POSTs are refused with 403 BEFORE rate limiters run
    //    (sending 6 cross-site POSTs must not exhaust the 5/min per-IP cap).
    for _ in 0..6 {
        let xsite_sfs = client
            .post(format!("{base}/pay/coffee"))
            .header("host", "localhost")
            .header("sec-fetch-site", "cross-site")
            .form(&[("amount", "1")])
            .send()
            .await
            .unwrap();
        assert_eq!(xsite_sfs.status(), 403);
    }

    let xsite_origin = client
        .post(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .header("origin", "https://evil.example")
        .form(&[("amount", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(xsite_origin.status(), 403);

    let xsite_null = client
        .post(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .header("origin", "null")
        .form(&[("amount", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(xsite_null.status(), 403);

    let get_link = client
        .get(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(get_link.status(), 200);
    assert_eq!(
        get_link
            .headers()
            .get("referrer-policy")
            .and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );

    // 6. Same-origin POST (including Origin: null sent by browsers under
    //    no-referrer) with tampered amount=1 still creates a fixed 5,000-sat
    //    invoice and redirects 303 to /i/{invoice_id}.
    let sub = client
        .post(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("origin", "null")
        .form(&[("amount", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(sub.status(), 303);
    let loc = sub
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(loc.starts_with("/i/inv_"), "unexpected redirect: {loc}");

    let inv_json: serde_json::Value = client
        .get(format!("{base}{loc}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inv_json["amount_sats"], 5000);
    let expected_default_return = format!(
        "{}/pay/coffee",
        state.config.public_base_url.trim_end_matches('/')
    );
    assert_eq!(
        inv_json["return_url"].as_str(),
        Some(expected_default_return.as_str())
    );

    // 7. Pause new payments -> 503 Service Unavailable.
    state
        .db
        .call(|c| easy_bitcoin_payments::shopkey::set_paused(c, true))
        .await
        .unwrap();
    let paused = client
        .post(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .form(&[("amount", "5000")])
        .send()
        .await
        .unwrap();
    assert_eq!(paused.status(), 503);
    state
        .db
        .call(|c| easy_bitcoin_payments::shopkey::set_paused(c, false))
        .await
        .unwrap();

    // 8. Per-IP minute rate limit (5/min) triggers 429 once exceeded.
    let mut got_429 = false;
    for _ in 0..6 {
        let r = client
            .post(format!("{base}/pay/coffee"))
            .header("host", "localhost")
            .form(&[("amount", "5000")])
            .send()
            .await
            .unwrap();
        if r.status() == 429 {
            got_429 = true;
            break;
        }
    }
    assert!(got_429, "expected 429 from per-IP rate limiter");

    // 9. Pausing a single link hides it (404), and deleting removes it (204).
    let tog = client
        .post(format!("{base}/api/v1/admin/pay-links/{link_id}/toggle"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "active": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(tog.status(), 200);
    assert_eq!(
        client
            .get(format!("{base}/pay/coffee"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    let del = client
        .delete(format!("{base}/api/v1/admin/pay-links/{link_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 204);
}

#[tokio::test]
async fn payment_links_custom_return_url_and_validation() {
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    let en = client
        .post(format!("{base}/api/v1/admin/pay-links/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(en.status(), 200);

    // Unsafe return_url is refused with 400.
    let bad_ret = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "bad-ret",
            "title": "Bad Return",
            "currency": "SATS",
            "fixed_amount": "2000",
            "allow_custom": false,
            "return_url": "javascript:alert(1)"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ret.status(), 400);

    // Valid owner-configured return_url is stored and propagated to checkout JSON.
    let custom_ret = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "donate",
            "title": "Donate",
            "currency": "SATS",
            "fixed_amount": "2000",
            "allow_custom": false,
            "return_url": "https://example.org/thanks"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(custom_ret.status(), 201);

    let sub_ret = client
        .post(format!("{base}/pay/donate"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("amount", "2000")])
        .send()
        .await
        .unwrap();
    assert_eq!(sub_ret.status(), 303);
    let loc_ret = sub_ret
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let inv_ret: serde_json::Value = client
        .get(format!("{base}{loc_ret}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inv_ret["return_url"], "https://example.org/thanks");
}

#[tokio::test]
async fn checkout_server_renders_html_and_rust_qr_svg() {
    let (base, _state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (status, created) = create(&client, &base, &key, "ssr-1", 4_200).await;
    assert_eq!(status, 201);
    let id = created["id"].as_str().unwrap();

    // GET /i/{id} server-renders amount, store name, and Rust QR <img> on first paint.
    let page = client
        .get(format!("{base}/i/{id}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    let html = page.text().await.unwrap();
    assert!(html.contains("4,200 sats"), "expected SSR amount in HTML");
    assert!(
        html.contains(&format!("/i/{id}/qr/")),
        "expected server-rendered QR image URL in HTML"
    );

    // Pure-Rust SVG QR endpoint serves valid image/svg+xml with private, no-store and 404s unknown rails.
    let qr = client
        .get(format!("{base}/i/{id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(qr.status(), 200);
    assert_eq!(qr.headers()["content-type"], "image/svg+xml; charset=utf-8");
    assert_eq!(qr.headers()["cache-control"], "private, no-store");
    let svg = qr.text().await.unwrap();
    assert!(svg.starts_with("<svg "));
    assert!(svg.ends_with("</svg>"));

    let bad = client
        .get(format!("{base}/i/{id}/qr/evil.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 404);

    // JSON payload also includes pure-Rust ark_qr_svg by default, and omits it with ?qr=0.
    let j: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(j["ark_qr_svg"].as_str().unwrap().starts_with("<svg "));

    let j_no_qr: serde_json::Value = client
        .get(format!("{base}/i/{id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(j_no_qr["ark_qr_svg"].is_null());
    assert_eq!(j_no_qr["ark_address"], j["ark_address"]);

    // Versioned static asset (?v=<etag>) serves immutable 1-year Cache-Control.
    let js_plain = client
        .get(format!("{base}/assets/checkout.js"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(js_plain.status(), 200);
    assert_eq!(js_plain.headers()["cache-control"], "no-cache");
    let js_etag = js_plain.headers()["etag"]
        .to_str()
        .unwrap()
        .trim_matches('"')
        .to_string();
    let js_imm = client
        .get(format!("{base}/assets/checkout.js?v={js_etag}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(js_imm.status(), 200);
    assert_eq!(
        js_imm.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );

    // Terminal invoices must NOT server-render a scannable QR code, must hide
    // #pay-card, must 404 on /qr/, and must redact payable fields from /json.
    let cancel = client
        .post(format!("{base}/api/v1/invoices/{id}/cancel"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(cancel.status(), 200);
    let closed_html = client
        .get(format!("{base}/i/{id}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !closed_html.contains(&format!("/i/{id}/qr/")),
        "cancelled invoice must not server-render a QR image"
    );
    assert!(
        closed_html.contains("<section class=\"card hidden\" id=\"pay-card\">"),
        "cancelled invoice must hide pay-card on first paint"
    );
    assert!(closed_html.contains("This payment was cancelled."));

    let closed_qr = client
        .get(format!("{base}/i/{id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(
        closed_qr.status(),
        404,
        "cancelled invoice must not serve a QR SVG"
    );

    let closed_json: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(closed_json["status"], "cancelled");
    assert_eq!(closed_json["ark_address"], "");
    assert!(closed_json["ark_qr_svg"].is_null());
    assert!(closed_json["lightning"].is_null());

    // Long-poll /status on a terminal invoice must answer immediately (not wait 25s).
    let t0 = std::time::Instant::now();
    let st: serde_json::Value = client
        .get(format!("{base}/i/{id}/status?wait=25&seen=cancelled&got=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["status"], "cancelled");
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(3),
        "terminal status long-poll must not hold a waiter slot"
    );
}

#[tokio::test]
async fn legacy_failed_renewals_do_not_trigger_permanent_home_alarm() {
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;

    // Simulate a server upgrading from pre-0.3.7 with 4 consecutive failed
    // kind='renew' rows in settlements. Since 0.3.7+ delegates renewals to
    // barkd 0.9.1 and never writes new 'renew' rows, these legacy rows must
    // never produce a permanent un-clearable 'renewals' health check alarm.
    state
        .db
        .call(|c| {
            for i in 1..=4 {
                c.execute(
                    "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
                     VALUES (?1, 'renew', 5000, '', 'failed', 'legacy pre-0.3.7 failure', ?2)",
                    rusqlite::params![format!("legacy_r{i}"), 1_700_000_000 + i],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    let st: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let checks = st["checks"].as_array().expect("checks array");
    assert!(
        !checks.iter().any(|c| c["id"] == "renewals"),
        "legacy failed renew rows must not trigger a permanent renewals alarm: {checks:?}"
    );
}

#[tokio::test]
async fn pay_pages_sad_paths_render_branded_html_and_forgiving_amounts() {
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Disabled /pay and /pay/{slug} return branded HTML 404 (never raw JSON).
    for path in ["/pay", "/pay/coffee"] {
        let r = client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{path} should return 404 when disabled");
        let ct = r.headers()["content-type"].to_str().unwrap().to_string();
        let body = r.text().await.unwrap();
        assert!(
            ct.starts_with("text/html"),
            "{path} must return text/html, got {ct}"
        );
        assert!(body.contains("/assets/pay.css"), "{path} must use pay.css");
        assert!(body.contains("Payment pages are not enabled"));
    }

    // 2. Enable Pay Pages and create two links: one stays active, one gets paused.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let active_link: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "tips",
            "title": "Tip Jar",
            "currency": "SATS",
            "presets": ["5,000"],
            "allow_custom": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active_link["slug"], "tips");

    let paused_link: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "coffee",
            "title": "Buy me a coffee",
            "currency": "SATS",
            "fixed_amount": "3000",
            "allow_custom": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let paused_id = paused_link["id"].as_str().unwrap().to_string();

    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{paused_id}/toggle"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "active": false }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 3. Unknown slug returns branded HTML 404 linking back to active /pay pages.
    let missing = client
        .get(format!("{base}/pay/does-not-exist"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    assert!(missing.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let missing_body = missing.text().await.unwrap();
    assert!(missing_body.contains("Payment page not found"));
    assert!(missing_body.contains("href=\"/pay\""));

    // 4. Paused slug returns branded HTML 404 saying it is paused + link to /pay.
    let paused_page = client
        .get(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(paused_page.status(), 404);
    assert!(paused_page.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let paused_body = paused_page.text().await.unwrap();
    assert!(paused_body.contains("Buy me a coffee is paused"));
    assert!(paused_body.contains("href=\"/pay\""));

    // 5. Forgiving amount parsing: "5,000" sats succeeds; ambiguous "10,50" returns friendly HTML 400.
    let ok_sub = client
        .post(format!("{base}/pay/tips"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("amount", "5,000")])
        .send()
        .await
        .unwrap();
    assert_eq!(ok_sub.status(), 303);
    assert!(ok_sub.headers()["location"]
        .to_str()
        .unwrap()
        .starts_with("/i/inv_"));

    let bad_sub = client
        .post(format!("{base}/pay/tips"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("amount", "10,50")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sub.status(), 400);
    assert!(bad_sub.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let bad_body = bad_sub.text().await.unwrap();
    assert!(bad_body.contains("whole number of sats"));
}

#[tokio::test]
async fn owner_can_rename_store_in_brand_settings() {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // Unauthenticated call is rejected.
    let unauth = client
        .post(format!("{base}/admin/brand/name"))
        .header("host", "localhost")
        .json(&serde_json::json!({ "name": "Hacked" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // Blank and overlong names are rejected with 400.
    for bad in ["   ", &"x".repeat(81)] {
        let r = client
            .post(format!("{base}/admin/brand/name"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "name": bad }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "name {bad:?} should be rejected");
    }

    // Valid rename updates brand status, Home status, and new checkouts immediately.
    let ok = client
        .post(format!("{base}/admin/brand/name"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "name": "  Joe's\nRoastery  " }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let body: serde_json::Value = ok.json().await.unwrap();
    assert_eq!(body["store_name"], "Joe's Roastery");

    let st: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["brand"]["store_name"], "Joe's Roastery");

    // Public checkout reflects the renamed shop right away.
    let (status, inv) = create(&client, &base, &key, "rename-1", 1_500).await;
    assert_eq!(status, 201);
    let id = inv["id"].as_str().unwrap();
    let ck: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ck["store_name"], "Joe's Roastery");
}

#[tokio::test]
async fn passkey_first_sign_in_and_approvals_require_uv_keep_fallback_and_keep_backup_password() {
    use std::sync::atomic::{AtomicU32, Ordering};
    const RP: &str = "pay.example.com";
    const ORIGIN: &str = "https://pay.example.com";
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        public_base_url: ORIGIN.to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.9.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let json = |r: reqwest::Response| async move { r.json::<serde_json::Value>().await.unwrap() };
    let cookie_of = |r: &reqwest::Response| {
        r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    };

    // 1. Sign in, turn on 2FA, add a passkey.
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    let cookie = cookie_of(&login);
    let csrf = json(login).await["csrf"].as_str().unwrap().to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));
    let started = json(
        send(
            "/admin/2fa/start",
            sess,
            serde_json::json!({"admin_password": pw}),
        )
        .await
        .unwrap(),
    )
    .await;
    let secret = started["secret"].as_str().unwrap().to_string();
    let done = json(
        send(
            "/admin/2fa/confirm",
            sess,
            serde_json::json!({"code": app_code(&secret, step0)}),
        )
        .await
        .unwrap(),
    )
    .await;
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    let key = SoftKey::new();
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[0]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let challenge = begun["options"]["challenge"].as_str().unwrap().to_string();
    let mut reg = key.registration(&challenge, RP, ORIGIN);
    reg["challenge"] = serde_json::json!(challenge);
    reg["name"] = serde_json::json!("Phone");
    assert_eq!(
        send("/admin/passkeys/finish", sess, reg)
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // 2. While passkey-first is off (default), passwordless sign-in is refused.
    let st_off = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_off["passkey_first"], false);
    assert_eq!(st_off["passkey_first_login"], false);
    assert_eq!(
        send("/admin/login/passkey/begin", None, serde_json::json!({}))
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );

    // 3. Turn passkey-first on.
    let mode_on = send(
        "/admin/passkeys/mode",
        sess,
        serde_json::json!({"passkey_first": true, "admin_password": pw, "code": codes[1]}),
    )
    .await
    .unwrap();
    assert_eq!(mode_on.status().as_u16(), 200);
    assert_eq!(json(mode_on).await["passkey_first"], true);

    // Unauthenticated /admin/session now advertises passkey_first_login: true.
    let st_unauth = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_unauth["authenticated"], false);
    assert_eq!(st_unauth["passkey_first"], false);
    assert_eq!(st_unauth["passkey_first_login"], true);

    // 4. Passwordless sign-in: requires UV=1, rejects UV=0, and rejects replay.
    let b1 = json(
        send("/admin/login/passkey/begin", None, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(b1["options"]["userVerification"], "required");
    let ch1 = b1["options"]["challenge"].as_str().unwrap().to_string();
    // UV=0 must be rejected.
    let r_no_uv = send(
        "/admin/login/passkey/finish",
        None,
        key.assertion_uv(&ch1, RP, ORIGIN, false),
    )
    .await
    .unwrap();
    assert_eq!(r_no_uv.status().as_u16(), 400);

    // Fresh challenge + UV=1 signs in without a password.
    let b2 = json(
        send("/admin/login/passkey/begin", None, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    let ch2 = b2["options"]["challenge"].as_str().unwrap().to_string();
    let ans2 = key.assertion_uv(&ch2, RP, ORIGIN, true);
    let r_ok = send("/admin/login/passkey/finish", None, ans2.clone())
        .await
        .unwrap();
    assert_eq!(r_ok.status().as_u16(), 200);
    let cookie2 = cookie_of(&r_ok);
    let csrf2 = json(r_ok).await["csrf"].as_str().unwrap().to_string();
    let sess2 = Some((cookie2.as_str(), csrf2.as_str()));
    // Replay of the same challenge is rejected.
    assert_eq!(
        send("/admin/login/passkey/finish", None, ans2)
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );

    // 5. Passwordless step-up (`pkf:`): requires UV=1, approves /admin/payout without password.
    let sb1 = json(
        send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sb1["passkey_first"], true);
    assert_eq!(sb1["options"]["userVerification"], "required");
    let sch1 = sb1["options"]["challenge"].as_str().unwrap().to_string();
    // UV=0 rejected.
    assert_eq!(
        send(
            "/admin/passkeys/stepup/finish",
            sess2,
            key.assertion_uv(&sch1, RP, ORIGIN, false),
        )
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    // Fresh step-up with UV=1 -> `pkf:` ticket.
    let get_pkf_ticket = || async {
        let sb = json(
            send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
                .await
                .unwrap(),
        )
        .await;
        let sch = sb["options"]["challenge"].as_str().unwrap().to_string();
        let sf = json(
            send(
                "/admin/passkeys/stepup/finish",
                sess2,
                key.assertion_uv(&sch, RP, ORIGIN, true),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(sf["prefix"], "pkf:");
        format!("pkf:{}", sf["ticket"].as_str().unwrap())
    };

    let t_payout = get_pkf_ticket().await;
    let r_po = send(
        "/admin/payout",
        sess2,
        serde_json::json!({
            "address": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
            "admin_password": "",
            "code": t_payout,
        }),
    )
    .await
    .unwrap();
    assert_eq!(r_po.status().as_u16(), 200);
    // Replaying the spent `pkf:` ticket is rejected.
    assert_eq!(
        send(
            "/admin/payout",
            sess2,
            serde_json::json!({
                "address": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
                "admin_password": "",
                "code": t_payout,
            }),
        )
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    // 6. Backup download STILL requires the admin password (encryption key), even with `pkf:`.
    {
        let _one_backup_at_a_time = BACKUP_LOCK.lock().await;
        let t_bk1 = get_pkf_ticket().await;
        assert_eq!(
            send(
                "/admin/backup",
                sess2,
                serde_json::json!({"admin_password": "", "code": t_bk1}),
            )
            .await
            .unwrap()
            .status()
            .as_u16(),
            400
        );
        // With the real password + `pkf:` ticket, backup download succeeds.
        let t_bk2 = get_pkf_ticket().await;
        assert_eq!(
            send(
                "/admin/backup",
                sess2,
                serde_json::json!({"admin_password": pw, "code": t_bk2}),
            )
            .await
            .unwrap()
            .status()
            .as_u16(),
            200
        );
    }

    // 7. Option A fallback: password + recovery code still signs in while passkey-first is on.
    let r_fb = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[2]}),
    )
    .await
    .unwrap();
    assert_eq!(r_fb.status().as_u16(), 200);

    // 8. Disabling all passkeys (using a `pkf:` ticket!) automatically turns passkey-first off.
    let t_off = get_pkf_ticket().await;
    let r_dis = send(
        "/admin/passkeys/disable",
        sess2,
        serde_json::json!({"admin_password": "", "code": t_off}),
    )
    .await
    .unwrap();
    assert_eq!(r_dis.status().as_u16(), 200);
    assert_eq!(json(r_dis).await["passkey_first"], false);
    let st_after = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_after["passkey_first_login"], false);
}

#[tokio::test]
async fn buyer_receipt_link_is_minted_once_paid_serves_safe_html_and_respects_revocation() {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();

    // 1. Create a pending invoice: receipt_url must be null while unpaid.
    let (status, inv) = create(&client, &base, &key, "rcpt-order-1", 5_000).await;
    assert_eq!(status, 201);
    let id = inv["id"].as_str().unwrap().to_string();
    let ark = inv["ark_address"].as_str().unwrap().to_string();

    let j_pending: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(j_pending["receipt_url"].is_null());

    let s_pending: serde_json::Value = client
        .get(format!("{base}/i/{id}/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(s_pending["receipt_url"].is_null());

    // 2. Mark paid (with customer_name set to prove zero PII leaks on the receipt).
    let id_for_db = id.clone();
    state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 5000, paid_at = ?1, customer_name = 'Private Buyer' WHERE id = ?2",
                rusqlite::params![now_unix(), id_for_db],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let s_paid: serde_json::Value = client
        .get(format!("{base}/i/{id}/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let receipt_url = s_paid["receipt_url"]
        .as_str()
        .expect("paid status exposes receipt_url")
        .to_string();
    assert!(receipt_url.starts_with("/r/rcpt_"));
    assert_eq!(receipt_url.len(), "/r/rcpt_".len() + 64);

    // /json and SSR /i/{id} return the exact same receipt link.
    let j_paid: serde_json::Value = client
        .get(format!("{base}/i/{id}/json"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j_paid["receipt_url"].as_str(), Some(receipt_url.as_str()));

    let ssr_html = client
        .get(format!("{base}/i/{id}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(ssr_html.contains(&format!("href=\"{receipt_url}\"")));

    // 3. GET /r/{token} returns 200 printable HTML with strict no-store/noindex headers and zero PII/addresses.
    let resp = client
        .get(format!("{base}{receipt_url}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        resp.headers()
            .get("x-robots-tag")
            .and_then(|v| v.to_str().ok()),
        Some("noindex, nofollow")
    );
    let html = resp.text().await.unwrap();
    assert!(html.contains("Payment receipt"));
    assert!(html.contains("5,000 sats"));
    assert!(
        !html.contains(&id),
        "buyer receipt must not print raw invoice_id capability"
    );
    assert!(html.contains("RCPT-"));
    assert!(html.contains("/assets/invoice-print.css"));
    assert!(!html.contains("Private Buyer"));
    assert!(!html.contains(&ark));
    assert!(!html.to_ascii_lowercase().contains("<script"));

    // 4. Forged and malformed tokens return a friendly HTML 404 (never raw JSON).
    for bad in [
        "/r/not-a-token",
        &format!("/r/rcpt_{}", "00".repeat(32)),
        "/r/rcpt_UPPER",
    ] {
        let r = client
            .get(format!("{base}{bad}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{bad} must 404");
        assert!(r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html"));
        let body = r.text().await.unwrap();
        assert!(body.contains("Receipt not available"), "{bad}: {body}");
        assert!(
            body.contains("isn&#39;t") || body.contains("isn't"),
            "{bad}: {body}"
        );
        assert!(!body.contains("Private Buyer"));
    }

    // 5. Revoking the receipt immediately returns 404 and removes receipt_url from /status.
    let id_for_rev = id.clone();
    state
        .db
        .call(move |c| {
            easy_bitcoin_payments::receipts::revoke_for_invoice(c, &id_for_rev, now_unix())
        })
        .await
        .unwrap();
    let after_rev = client
        .get(format!("{base}{receipt_url}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(after_rev.status(), 404);
    assert!(after_rev.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let after_rev_body = after_rev.text().await.unwrap();
    assert!(after_rev_body.contains("Receipt not available"));
    let s_rev: serde_json::Value = client
        .get(format!("{base}/i/{id}/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(s_rev["receipt_url"].is_null());
}

#[tokio::test]
async fn custom_webhook_endpoints_deliver_signed_pay_link_paid_without_touching_shop_webhook() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    let (base, state, store_id, shop_key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Shop API key cannot manage custom webhook endpoints (OwnerAuth only).
    let shop_refused = client
        .get(format!("{base}/api/v1/admin/webhook-endpoints"))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {shop_key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(shop_refused.status(), 401);

    // 2. Start two loopback receivers: one for WooCommerce (`stores.webhook_url`)
    //    and one for our custom automation endpoint.
    type CapturedReq = (Vec<(String, String)>, Vec<u8>);
    type CapturedLog = Arc<Mutex<Vec<CapturedReq>>>;
    let spawn_receiver = || -> (String, CapturedLog) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(false).unwrap();
        let received: CapturedLog = Arc::new(Mutex::new(Vec::new()));
        let rec_bg = Arc::clone(&received);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut body = buf[header_end + 4..].to_vec();
                let mut headers = Vec::new();
                let mut cl = 0usize;
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        let kl = k.trim().to_ascii_lowercase();
                        let vt = v.trim().to_string();
                        if kl == "content-length" {
                            cl = vt.parse().unwrap_or(0);
                        }
                        headers.push((kl, vt));
                    }
                }
                while body.len() < cl {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body.extend_from_slice(&chunk[..n]),
                    }
                }
                body.truncate(cl);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                );
                rec_bg.lock().unwrap().push((headers, body));
            }
        });
        (format!("http://127.0.0.1:{port}/hook"), received)
    };
    let (shop_hook_url, shop_received) = spawn_receiver();
    let (custom_hook_url, custom_received) = spawn_receiver();

    // Configure legacy shop webhook in DB directly (test loopback URL).
    let sid_for_shop = store_id.clone();
    let shop_url_db = shop_hook_url.clone();
    state
        .db
        .call(move |c| {
            easy_bitcoin_payments::store::set_webhook(c, &sid_for_shop, Some(&shop_url_db), false)?;
            Ok(())
        })
        .await
        .unwrap();

    // Create custom webhook endpoint in DB (loopback allowed in test) and verify admin GET lists it without secrets.
    let sid_for_ep = store_id.clone();
    let custom_url_db = custom_hook_url.clone();
    let (ep, ep_secret) = state
        .db
        .call(move |c| {
            easy_bitcoin_payments::webhook_endpoints::create(
                c,
                &sid_for_ep,
                "Zapier",
                &custom_url_db,
                None,
                true,
                now_unix(),
            )
        })
        .await
        .unwrap();

    let listed: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/webhook-endpoints"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed_str = listed.to_string();
    assert!(listed_str.contains("Zapier"));
    assert!(
        !listed_str.contains(&ep_secret),
        "secret must never be returned by list"
    );

    // 3. Connections & Doctor report include active custom endpoints without URL or secret.
    let status_json: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_json["connections"]["custom_webhooks"], 1);
    let doctor_text = client
        .get(format!("{base}/api/v1/admin/doctor"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(doctor_text.contains("Custom payment notifications: on (1 active endpoint you saved)"));
    assert!(!doctor_text.contains(&ep_secret));

    // 4. Create a Pay Page and submit a visitor payment, then mark it paid through the watcher.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let link_resp = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "coffee-hook",
            "title": "Buy me a coffee",
            "currency": "SATS",
            "fixed_amount": "5000",
            "allow_custom": false,
            "allow_note": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(link_resp.status(), 201);
    let sub = client
        .post(format!("{base}/pay/coffee-hook"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("note", "Great work!")])
        .send()
        .await
        .unwrap();
    assert_eq!(sub.status(), 303);
    let loc = sub.headers()["location"].to_str().unwrap().to_string();
    let inv_id = loc.strip_prefix("/i/").unwrap().to_string();

    // Credit payment via watcher so `emit_invoice_event` runs the real code path.
    let inv_lookup = inv_id.clone();
    let sid_lookup = store_id.clone();
    let ark_addr = state
        .db
        .call(move |c| {
            Ok(
                easy_bitcoin_payments::invoice::get(c, &sid_lookup, &inv_lookup)?
                    .unwrap()
                    .ark_address,
            )
        })
        .await
        .unwrap();

    struct OnePaymentWallet(String);
    impl easy_bitcoin_payments::wallet::WalletAdapter for OnePaymentWallet {
        fn receive_addresses(
            &self,
            _invoice_id: &str,
        ) -> Result<
            easy_bitcoin_payments::wallet::ReceiveAddresses,
            easy_bitcoin_payments::wallet::WalletError,
        > {
            unreachable!()
        }
        fn balance_sats(&self) -> Result<i64, easy_bitcoin_payments::wallet::WalletError> {
            Ok(5_000)
        }
        fn poll_payments(
            &self,
            _since: i64,
        ) -> Result<
            Vec<easy_bitcoin_payments::wallet::WalletPayment>,
            easy_bitcoin_payments::wallet::WalletError,
        > {
            Ok(vec![easy_bitcoin_payments::wallet::WalletPayment {
                address: self.0.clone(),
                rail: easy_bitcoin_payments::models::Rail::Ark,
                amount_sats: 5_000,
                vtxo_id: Some("vtxo_pl_hook_1".into()),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: Some(now_unix()),
            }])
        }
        fn health(&self) -> easy_bitcoin_payments::wallet::WalletHealth {
            easy_bitcoin_payments::wallet::WalletHealth {
                reachable: true,
                balance_sats: Some(5_000),
                asp: easy_bitcoin_payments::wallet::AspStatus::Ok,
                detail: "test".into(),
            }
        }
    }

    let emitter = Arc::new(easy_bitcoin_payments::webhook::WebhookEmitter::new(5));
    let watcher = easy_bitcoin_payments::watcher::PollingWatcher::new(
        Arc::new(OnePaymentWallet(ark_addr)),
        state.db.clone(),
        Arc::clone(&emitter),
        std::time::Duration::from_secs(10),
        604_800,
    );
    watcher.tick().await.unwrap();

    // Dispatch outbox directly with allow_private = true (loopback test listener).
    let delivered = easy_bitcoin_payments::webhook_outbox::dispatch_due(&state.db, &emitter, true)
        .await
        .unwrap();
    assert_eq!(delivered, 1);

    // WooCommerce shop webhook MUST NOT have received anything for a Pay Page payment.
    assert!(
        shop_received.lock().unwrap().is_empty(),
        "Pay Page payment must never be sent to WooCommerce stores.webhook_url"
    );

    // Custom endpoint received signed `pay_link.paid` with valid HMAC & metadata.
    {
        let recs = custom_received.lock().unwrap();
        assert_eq!(recs.len(), 1);
        let (ref hdrs, ref body) = recs[0];
        let get_h = |k: &str| {
            hdrs.iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        assert_eq!(get_h("x-ebp-event"), "pay_link.paid");
        assert!(get_h("x-ebp-idempotency-key").ends_with(&format!(":{}", ep.id)));
        assert!(easy_bitcoin_payments::webhook::verify_signature(
            &ep_secret,
            get_h("x-ebp-signature"),
            body,
            now_unix(),
            300,
        ));
        let payload: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(payload["event"], "pay_link.paid");
        assert_eq!(payload["invoice_id"], inv_id);
        assert_eq!(payload["paid_sats"], 5000);
        assert_eq!(payload["pay_link"]["slug"], "coffee-hook");
        assert_eq!(payload["pay_link"]["title"], "Buy me a coffee");
        assert_eq!(payload["pay_link"]["quantity"], 1);
        assert_eq!(payload["note"], "Great work!");
    }

    // 5. Delivery log includes additive endpoint_id and endpoint_label.
    let deliveries: Vec<serde_json::Value> = client
        .get(format!("{base}/api/v1/webhook-deliveries"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0]["event"], "pay_link.paid");
    assert_eq!(deliveries[0]["status"], "delivered");
    assert_eq!(deliveries[0]["endpoint_id"], ep.id);
    assert_eq!(deliveries[0]["endpoint_label"], "Zapier");

    // 6. Test, rotate, toggle, and delete routes work cleanly.
    let t_resp = client
        .post(format!(
            "{base}/api/v1/admin/webhook-endpoints/{}/test",
            ep.id
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(t_resp.status(), 200);

    // Creating or rotating a custom webhook without the admin password is refused (M6).
    let no_pw_create = client
        .post(format!("{base}/api/v1/admin/webhook-endpoints"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "label": "No PW",
            "url": "https://hooks.example.com/no-pw"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_pw_create.status(), 400);

    let no_pw_rotate = client
        .post(format!(
            "{base}/api/v1/admin/webhook-endpoints/{}/rotate",
            ep.id
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_pw_rotate.status(), 400);

    let r_resp: serde_json::Value = client
        .post(format!(
            "{base}/api/v1/admin/webhook-endpoints/{}/rotate",
            ep.id
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "admin_password": "a good long password" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_secret = r_resp["webhook_secret"].as_str().unwrap();
    assert!(new_secret.starts_with("whsec_") && new_secret != ep_secret);

    assert_eq!(
        client
            .post(format!(
                "{base}/api/v1/admin/webhook-endpoints/{}/toggle",
                ep.id
            ))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "active": false }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .delete(format!("{base}/api/v1/admin/webhook-endpoints/{}", ep.id))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn embed_js_route_serves_cross_origin_script_without_relaxing_other_routes() {
    let (base, state, store_id, _shop_key) = serve().await;
    let client = reqwest::Client::new();

    // 1. `/assets/embed.js` serves JS with `Cross-Origin-Resource-Policy: cross-origin` and ETag/304.
    let res = client
        .get(format!("{base}/assets/embed.js"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("application/javascript"));
    assert_eq!(
        res.headers()
            .get("cross-origin-resource-policy")
            .and_then(|v| v.to_str().ok()),
        Some("cross-origin")
    );
    let etag = res.headers()["etag"].to_str().unwrap().to_string();
    let body = res.text().await.unwrap();
    assert!(body.contains("EbpEmbed"));
    assert!(body.contains("data-ebp-pay"));

    let cached = client
        .get(format!("{base}/assets/embed.js"))
        .header("host", "localhost")
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(cached.status(), 304);
    assert_eq!(
        cached
            .headers()
            .get("cross-origin-resource-policy")
            .and_then(|v| v.to_str().ok()),
        Some("cross-origin")
    );

    // 2. Other assets stay `same-origin` (never widened).
    let checkout_js = client
        .get(format!("{base}/assets/checkout.js"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(checkout_js.status(), 200);
    assert_eq!(
        checkout_js
            .headers()
            .get("cross-origin-resource-policy")
            .and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );

    // 3. Pay Pages keep `X-Frame-Options: DENY` and `frame-ancestors 'none'`.
    state
        .db
        .call(move |conn| {
            easy_bitcoin_payments::pay_links::set_enabled(conn, true)?;
            easy_bitcoin_payments::pay_links::create(
                conn,
                &store_id,
                easy_bitcoin_payments::pay_links::CreatePayLink {
                    slug: "coffee".into(),
                    title: "Coffee".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("1000".into()),
                    allow_custom: false,
                    ..Default::default()
                },
                now_unix(),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let pay_page = client
        .get(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(pay_page.status(), 200);
    assert_eq!(
        pay_page
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert!(pay_page
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .contains("frame-ancestors 'none'"));
}

#[tokio::test]
async fn shop_api_key_cannot_read_export_or_cancel_manual_or_pay_link_invoices() {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // Enable manual invoices and create one with a customer name.
    let enable = client
        .post(format!("{base}/api/v1/admin/invoices/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(enable.status(), 200);

    let manual: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/invoices"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "sats": 4000,
            "customer_name": "Secret Client Name",
            "note": "Private consulting"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let manual_id = manual["id"].as_str().unwrap().to_string();

    // Non-object metadata is rejected cleanly.
    let bad_meta = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .json(&serde_json::json!({
            "sats": 2000,
            "metadata": ["not", "an", "object"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bad_meta.status(),
        400,
        "non-object metadata must be refused"
    );

    // Reserved keys attempted in shop metadata are stripped.
    let shop_inv: serde_json::Value = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .json(&serde_json::json!({
            "order_id": "wc-999",
            "sats": 2000,
            "metadata": {
                "est_price": {"currency": "USD", "rate": "999999999.99", "at": 1700000000},
                "pay_link_slug": "forged",
                "pay_link_qty": 99,
                "custom_ok": "kept"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let shop_id = shop_inv["id"].as_str().unwrap().to_string();

    let sid_check = shop_id.clone();
    let stored_meta: String = state
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT metadata_json FROM invoices WHERE id = ?1",
                rusqlite::params![sid_check],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    let meta_val: serde_json::Value = serde_json::from_str(&stored_meta).unwrap();
    assert!(
        meta_val.get("est_price").is_none(),
        "shop est_price must be stripped"
    );
    assert!(
        meta_val.get("pay_link_slug").is_none(),
        "shop pay_link_slug must be stripped"
    );
    assert!(
        meta_val.get("pay_link_qty").is_none(),
        "shop pay_link_qty must be stripped"
    );
    assert_eq!(
        meta_val.get("custom_ok").and_then(|v| v.as_str()),
        Some("kept")
    );

    // Shop API key CANNOT read, list, CSV-export, or cancel the owner-only manual invoice.
    let shop_get_manual = client
        .get(format!("{base}/api/v1/invoices/{manual_id}"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(shop_get_manual.status(), 404);

    let shop_cancel_manual = client
        .post(format!("{base}/api/v1/invoices/{manual_id}/cancel"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(shop_cancel_manual.status(), 404);

    let shop_list: Vec<serde_json::Value> = client
        .get(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(shop_list.iter().any(|i| i["id"] == shop_id));
    assert!(!shop_list.iter().any(|i| i["id"] == manual_id));

    let shop_csv = client
        .get(format!("{base}/api/v1/invoices.csv"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(shop_csv.contains(&shop_id));
    assert!(!shop_csv.contains(&manual_id));
    assert!(!shop_csv.contains("Secret Client Name"));

    // Owner session STILL sees both shop and manual invoices + customer name in CSV.
    let owner_csv = client
        .get(format!("{base}/api/v1/invoices.csv"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(owner_csv.contains(&shop_id));
    assert!(owner_csv.contains(&manual_id));
    assert!(owner_csv.contains("Secret Client Name"));
}

#[tokio::test]
async fn public_checkout_read_after_expiry_does_not_mutate_db_before_watcher_credits_on_time_partial(
) {
    let (base, state, _store_id, key) = serve().await;
    let client = reqwest::Client::new();

    let created: serde_json::Value = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .json(&serde_json::json!({
            "order_id": "wc-partial-race",
            "sats": 10_000
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv_id = created["id"].as_str().unwrap().to_string();

    // Move expires_at 10 seconds into the past (still inside 120s grace).
    let expired_ts = now_unix() - 10;
    let id_db = inv_id.clone();
    state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE invoices SET expires_at = ?1 WHERE id = ?2",
                rusqlite::params![expired_ts, id_db],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Public checkout status and shop GET both report `expired` immediately...
    let status_res: serde_json::Value = client
        .get(format!("{base}/i/{inv_id}/status"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_res["status"], "expired");

    let shop_res: serde_json::Value = client
        .get(format!("{base}/api/v1/invoices/{inv_id}"))
        .header("host", "localhost")
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(shop_res["status"], "expired");

    // ...yet SQLite still has `pending` so the watcher can credit an on-time partial payment!
    let id_check = inv_id.clone();
    let db_status: String = state
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT status FROM invoices WHERE id = ?1",
                rusqlite::params![id_check],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(db_status, "pending");

    let id_credit = inv_id.clone();
    let credited = state
        .db
        .call(move |c| {
            easy_bitcoin_payments::invoice::record_payment(
                c,
                &easy_bitcoin_payments::invoice::ObservedPayment {
                    invoice_id: id_credit,
                    rail: "ark".into(),
                    amount_sats: 4_000,
                    received_sats: Some(4_000),
                    vtxo_id: Some("v_ontime_partial".into()),
                    txid: None,
                    detected_at: expired_ts - 5,
                    confirmed_at: Some(expired_ts - 5),
                },
            )
        })
        .await
        .unwrap();
    assert!(
        credited.is_some(),
        "on-time partial payment must credit cleanly"
    );
    assert_eq!(credited.unwrap().0.status.as_str(), "underpaid");
}

#[tokio::test]
async fn rich_pay_pages_end_to_end_quantity_stock_close_date_patch_webhook_and_receipt() {
    let (base, state, store_id, _key) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // Local loopback webhook sink to capture signed pay_link.paid deliveries.
    let captured_hooks: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured_hooks);
    let hook_app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move |axum::Json(v): axum::Json<serde_json::Value>| {
            let cap = Arc::clone(&cap_clone);
            async move {
                cap.lock().unwrap().push(v);
                axum::http::StatusCode::OK
            }
        }),
    );
    let hook_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_url = format!("http://{}/hook", hook_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(hook_listener, hook_app).await;
    });

    let sid_ep = store_id.clone();
    state
        .db
        .call(move |c| {
            easy_bitcoin_payments::webhook_endpoints::create(
                c,
                &sid_ep,
                "Store Hook",
                &hook_url,
                None,
                true,
                now_unix(),
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // 1. Enable Pay Pages and create 3 links: espresso (qty + stock + hide_when_sold_out),
    //    featured (lower sort_order), and unlisted (show_in_directory=false).
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let espresso: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "espresso",
            "title": "Espresso Bag",
            "currency": "USD",
            "fixed_amount": "19.99",
            "allow_custom": false,
            "allow_quantity": true,
            "max_quantity": 5,
            "stock_limit": 4,
            "show_in_directory": true,
            "hide_when_sold_out": true,
            "sort_order": 20
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let espresso_id = espresso["id"].as_str().unwrap().to_string();
    assert_eq!(espresso["allow_quantity"], true);
    assert_eq!(espresso["max_quantity"], 5);
    assert_eq!(espresso["stock_limit"], 4);
    assert_eq!(espresso["sold_count"], 0);
    assert_eq!(espresso["hide_when_sold_out"], true);
    assert_eq!(espresso["sort_order"], 20);

    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({
                "slug": "sticker",
                "title": "Sticker Pack",
                "currency": "SATS",
                "fixed_amount": "2000",
                "allow_custom": false,
                "sort_order": -5
            }))
            .send()
            .await
            .unwrap()
            .status(),
        201
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({
                "slug": "vip-only",
                "title": "VIP Only",
                "currency": "SATS",
                "fixed_amount": "5000",
                "allow_custom": false,
                "show_in_directory": false,
                "sort_order": -100
            }))
            .send()
            .await
            .unwrap()
            .status(),
        201
    );

    // 2. Public /pay orders sticker before espresso and omits show_in_directory=false.
    let dir_html = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let pos_sticker = dir_html.find("/pay/sticker").expect("sticker in /pay");
    let pos_espresso = dir_html.find("/pay/espresso").expect("espresso in /pay");
    assert!(
        pos_sticker < pos_espresso,
        "sort_order -5 must precede sort_order 20"
    );
    assert!(
        !dir_html.contains("vip-only"),
        "unlisted link must not appear on /pay"
    );

    // 3. GET /pay/espresso caps quantity select to stock_limit=4 (< max_quantity=5).
    let page_html = client
        .get(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page_html.contains("<select id=\"quantity\" name=\"quantity\">"));
    assert!(page_html.contains("<option value=\"4\">4</option>"));
    assert!(!page_html.contains("<option value=\"5\">5</option>"));
    assert!(page_html.contains("4 left"));

    // 4. Submitting quantity=5 (> 4 remaining) returns 409 Conflict cleanly.
    let too_many = client
        .post(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "5")])
        .send()
        .await
        .unwrap();
    assert_eq!(too_many.status(), 409);
    let too_many_body = too_many.text().await.unwrap();
    assert!(too_many_body.contains("Only 4 left in stock"));

    // 5. Submitting quantity=3 creates an invoice for exact 59.97 USD (59,970 sats).
    let sub3 = client
        .post(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "3")])
        .send()
        .await
        .unwrap();
    assert_eq!(sub3.status(), 303);
    let inv3_id = sub3.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();

    let sid_q3 = store_id.clone();
    let inv3_lookup = inv3_id.clone();
    let (inv3_ark, inv3_fiat, inv3_sats, inv3_note, inv3_meta): (
        String,
        Option<String>,
        i64,
        Option<String>,
        String,
    ) = state
        .db
        .call(move |c| {
            let inv = invoice::get(c, &sid_q3, &inv3_lookup)?.unwrap();
            let note: Option<String> = c.query_row(
                "SELECT note FROM invoices WHERE id = ?1",
                rusqlite::params![inv3_lookup],
                |r| r.get(0),
            )?;
            Ok((
                inv.ark_address,
                inv.fiat_amount,
                inv.amount_sats,
                note,
                inv.metadata_json,
            ))
        })
        .await
        .unwrap();
    assert_eq!(inv3_fiat.as_deref(), Some("59.97"));
    assert_eq!(inv3_sats, 59_970);
    assert_eq!(inv3_note.as_deref(), Some("Espresso Bag × 3"));
    assert_eq!(
        easy_bitcoin_payments::pay_links::parse_metadata_quantity(&inv3_meta),
        3
    );

    // 6. Settle inv3 via PollingWatcher so sold_count, pay_link.paid webhook, and receipt all run.
    struct FixedWallet(String, i64, String);
    impl easy_bitcoin_payments::wallet::WalletAdapter for FixedWallet {
        fn receive_addresses(
            &self,
            _invoice_id: &str,
        ) -> Result<
            easy_bitcoin_payments::wallet::ReceiveAddresses,
            easy_bitcoin_payments::wallet::WalletError,
        > {
            unreachable!()
        }
        fn balance_sats(&self) -> Result<i64, easy_bitcoin_payments::wallet::WalletError> {
            Ok(self.1)
        }
        fn poll_payments(
            &self,
            _since: i64,
        ) -> Result<
            Vec<easy_bitcoin_payments::wallet::WalletPayment>,
            easy_bitcoin_payments::wallet::WalletError,
        > {
            Ok(vec![easy_bitcoin_payments::wallet::WalletPayment {
                address: self.0.clone(),
                rail: easy_bitcoin_payments::models::Rail::Ark,
                amount_sats: self.1,
                vtxo_id: Some(self.2.clone()),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: Some(now_unix()),
            }])
        }
        fn health(&self) -> easy_bitcoin_payments::wallet::WalletHealth {
            easy_bitcoin_payments::wallet::WalletHealth {
                reachable: true,
                balance_sats: Some(self.1),
                asp: easy_bitcoin_payments::wallet::AspStatus::Ok,
                detail: "test".into(),
            }
        }
    }

    let emitter = Arc::new(WebhookEmitter::new(5));
    let watcher = easy_bitcoin_payments::watcher::PollingWatcher::new(
        Arc::new(FixedWallet(inv3_ark, 59_970, "vtxo_rich_q3".into())),
        state.db.clone(),
        Arc::clone(&emitter),
        std::time::Duration::from_secs(10),
        604_800,
    );
    watcher.tick().await.unwrap();
    let delivered = easy_bitcoin_payments::webhook_outbox::dispatch_due(&state.db, &emitter, true)
        .await
        .unwrap();
    assert_eq!(delivered, 1);
    {
        let hooks = captured_hooks.lock().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["event"], "pay_link.paid");
        assert_eq!(hooks[0]["pay_link"]["slug"], "espresso");
        assert_eq!(hooks[0]["pay_link"]["quantity"], 3);
    }

    // Verify buyer receipt `/r/{token}` shows "Espresso Bag × 3".
    let sid_rcpt = store_id.clone();
    let inv3_rcpt = inv3_id.clone();
    let receipt_token = state
        .db
        .call(move |c| {
            let inv = invoice::get(c, &sid_rcpt, &inv3_rcpt)?.unwrap();
            easy_bitcoin_payments::receipts::get_or_create_for_paid(c, &inv)
        })
        .await
        .unwrap()
        .expect("paid invoice gets receipt token");
    let rcpt_html = client
        .get(format!("{base}/r/{receipt_token}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        rcpt_html.contains("Espresso Bag × 3"),
        "buyer receipt must include quantity suffix"
    );

    // 7. Page now shows "Only 1 left"; buy final unit and settle to reach exact stock_limit=4.
    let one_left_html = client
        .get(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(one_left_html.contains("Only 1 left"));
    assert!(!one_left_html.contains("<option value=\"2\">2</option>"));

    let sub1 = client
        .post(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(sub1.status(), 303);
    let inv1_id = sub1.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();
    let sid_q1 = store_id.clone();
    let inv1_lookup = inv1_id.clone();
    state
        .db
        .call(move |c| {
            let inv = invoice::get(c, &sid_q1, &inv1_lookup)?.unwrap();
            invoice::record_payment(
                c,
                &invoice::ObservedPayment {
                    invoice_id: inv.id,
                    rail: "ark".into(),
                    amount_sats: inv.amount_sats,
                    received_sats: Some(inv.amount_sats),
                    vtxo_id: Some("vtxo_rich_q1".into()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: Some(now_unix()),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Sold out: hidden from /pay (hide_when_sold_out=true), /pay/espresso shows Sold out, POST -> 409.
    let dir_sold = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!dir_sold.contains("/pay/espresso"));

    let sold_page = client
        .get(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sold_page.contains("Sold out."));
    assert!(!sold_page.contains("<form"));

    let sold_post = client
        .post(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(sold_post.status(), 409);

    // 8. PATCH requires CSRF, restocks cleanly preserving sold_count=4, and handles closes_at + null clearing.
    let no_csrf = client
        .patch(format!("{base}/api/v1/admin/pay-links/{espresso_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .json(&serde_json::json!({ "stock_limit": 10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), 401);

    let restocked: serde_json::Value = client
        .patch(format!("{base}/api/v1/admin/pay-links/{espresso_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "title": "Espresso Bag (Restocked)",
            "stock_limit": 10,
            "sort_order": -10
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restocked["title"], "Espresso Bag (Restocked)");
    assert_eq!(restocked["stock_limit"], 10);
    assert_eq!(restocked["sold_count"], 4);
    assert_eq!(restocked["sort_order"], -10);

    let dir_restocked = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        dir_restocked.find("/pay/espresso").unwrap() < dir_restocked.find("/pay/sticker").unwrap(),
        "restocked espresso with sort_order -10 must appear before sticker (-5)"
    );

    // Set past closes_at -> GET shows closed without <form>, POST returns 409.
    assert_eq!(
        client
            .patch(format!("{base}/api/v1/admin/pay-links/{espresso_id}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "closes_at": now_unix() - 60 }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let closed_get = client
        .get(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(closed_get.contains("closed and no longer accepting payments"));
    assert!(!closed_get.contains("<form"));
    let closed_post = client
        .post(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(closed_post.status(), 409);

    // Explicit null clears both closes_at and stock_limit.
    let cleared: serde_json::Value = client
        .patch(format!("{base}/api/v1/admin/pay-links/{espresso_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "closes_at": null, "stock_limit": null }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(cleared["closes_at"].is_null());
    assert!(cleared["stock_limit"].is_null());
    assert_eq!(cleared["sold_count"], 4);

    let reopened = client
        .get(format!("{base}/pay/espresso"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(reopened.contains("<form"));
    assert!(reopened.contains("<option value=\"5\">5</option>"));
}

#[tokio::test]
async fn pay_link_concurrent_300_payments_stock_cap_oversell_alert_and_idempotency() {
    let db = Db::open(":memory:").unwrap();
    let now = now_unix();

    // Create store, Pay Page with stock_limit = 5, and 10 open pay_link invoices
    // totaling 12 units (8 × qty 1 + 2 × qty 2), simulating simultaneous last-unit buyers.
    let (store_id, link_id, invoices): (String, String, Vec<(String, i64, u32)>) = db
        .call(move |conn| {
            let (s, _, _) = store::create(conn, "Concurrent Shop", None)?;
            let link = easy_bitcoin_payments::pay_links::create(
                conn,
                &s.id,
                easy_bitcoin_payments::pay_links::CreatePayLink {
                    slug: "drop".into(),
                    title: "Limited Drop".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("5000".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    stock_limit: Some(5),
                    ..Default::default()
                },
                now,
            )?;
            let mut invs = Vec::new();
            for i in 0..10u32 {
                let qty = if i < 2 { 2 } else { 1 };
                let amount = 5_000 * i64::from(qty);
                let inv_id = format!("inv_conc_{i}");
                let meta = serde_json::json!({
                    "pay_link_id": link.id,
                    "pay_link_slug": link.slug,
                    "pay_link_title": link.title,
                    "pay_link_qty": qty,
                })
                .to_string();
                invoice::insert(
                    conn,
                    &invoice::NewInvoice {
                        id: inv_id.clone(),
                        store_id: s.id.clone(),
                        order_id: None,
                        amount_sats: amount,
                        fiat_currency: None,
                        fiat_amount: None,
                        rate: None,
                        rate_source: None,
                        rate_locked_at: None,
                        ark_address: format!("ark1conc{i:04}"),
                        expires_at: now + 900,
                        confs_required: 1,
                        metadata_json: meta,
                    },
                )?;
                easy_bitcoin_payments::pay_links::finish_new_invoice(
                    conn,
                    &s.id,
                    &inv_id,
                    Some("Limited Drop"),
                )?;
                invs.push((inv_id, amount, qty));
            }
            Ok((s.id, link.id, invs))
        })
        .await
        .unwrap();

    // Launch 300 concurrent tasks:
    // - 200 racers hammering the 10 invoices with duplicate vtxo_ids (20 racers per invoice)
    // - 100 racers delivering extra overpayments on the same invoices (Paid -> Overpaid)
    let mut handles = Vec::with_capacity(300);
    for task_idx in 0..300usize {
        let db_task = db.clone();
        let (inv_id, amount, _) = invoices[task_idx % 10].clone();
        let is_extra = task_idx >= 200;
        let vtxo = if is_extra {
            format!("vtxo_extra_{inv_id}_{task_idx}")
        } else {
            format!("vtxo_primary_{inv_id}")
        };
        let pay_sats = if is_extra { 1_000 } else { amount };
        handles.push(tokio::spawn(async move {
            let _ = db_task
                .call(move |conn| {
                    invoice::record_payment(
                        conn,
                        &invoice::ObservedPayment {
                            invoice_id: inv_id,
                            rail: "ark".into(),
                            amount_sats: pay_sats,
                            received_sats: Some(pay_sats),
                            vtxo_id: Some(vtxo),
                            txid: None,
                            detected_at: now,
                            confirmed_at: Some(now),
                        },
                    )
                })
                .await;
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    // Verify invariants:
    // 1. All 10 invoices settled (zero lost funds).
    // 2. sold_count == EXACTLY 12 (8*1 + 2*2), never double-counted by duplicate/overpay racers.
    // 3. is_oversold() == true (12 > 5), pay_link.oversold audit recorded, pay_link_oversold notice queued.
    let sid_check = store_id.clone();
    let lid_check = link_id.clone();
    let (link_after, settled_count, oversold_audits, pending_notices): (
        easy_bitcoin_payments::pay_links::PayLink,
        i64,
        i64,
        String,
    ) = db
        .call(move |conn| {
            let link = easy_bitcoin_payments::pay_links::get_by_id(conn, &sid_check, &lid_check)?
                .unwrap();
            let settled: i64 = conn.query_row(
                "SELECT COUNT(*) FROM invoices WHERE store_id = ?1 AND status IN ('paid', 'overpaid')",
                rusqlite::params![sid_check],
                |r| r.get(0),
            )?;
            let audits: i64 = conn.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE store_id = ?1 AND action = 'pay_link.oversold'",
                rusqlite::params![sid_check],
                |r| r.get(0),
            )?;
            let notices = easy_bitcoin_payments::settings::get(conn, "alert_notices")?
                .unwrap_or_default();
            Ok((link, settled, audits, notices))
        })
        .await
        .unwrap();

    assert_eq!(
        settled_count, 10,
        "every paid invoice must settle without loss"
    );
    assert_eq!(
        link_after.sold_count, 12,
        "sold_count must equal exact sum of settled quantities (no lost updates or double-counting)"
    );
    assert!(link_after.is_oversold());
    assert_eq!(link_after.remaining_stock(), Some(0));
    assert!(
        oversold_audits >= 1,
        "oversold sales must record pay_link.oversold audit rows"
    );
    assert!(
        pending_notices.split(',').any(|n| n == "pay_link_oversold"),
        "pay_link_oversold phone notice must be queued: {pending_notices:?}"
    );

    // Restocking above sold_count clears is_oversold() while keeping sold_count=12 intact.
    let restocked = db
        .call(move |conn| {
            easy_bitcoin_payments::pay_links::update(
                conn,
                &store_id,
                &link_id,
                easy_bitcoin_payments::pay_links::UpdatePayLink {
                    stock_limit: Some(Some(15)),
                    ..Default::default()
                },
                now + 10,
            )
        })
        .await
        .unwrap()
        .unwrap();
    assert!(!restocked.is_oversold());
    assert_eq!(restocked.sold_count, 12);
    assert_eq!(restocked.remaining_stock(), Some(3));
}

#[tokio::test]
async fn rich_pay_pages_item_photos_caching_grid_and_qty_script() {
    const PNG_1X1: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D', b'A',
        b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4,
        0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    let (base, state, _store_id, shop_api_key) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Static /assets/pay-qty.js serves with nosniff + JS content-type.
    let js_res = client
        .get(format!("{base}/assets/pay-qty.js"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(js_res.status(), 200);
    assert_eq!(js_res.headers()["x-content-type-options"], "nosniff");
    let js_body = js_res.text().await.unwrap();
    assert!(js_body.contains("pay-submit-btn"));

    // 2. Enable Pay Pages and create a fixed-price quantity item.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let created: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "mug",
            "title": "Bitcoin Mug",
            "description": "Ceramic 12oz",
            "currency": "USD",
            "fixed_amount": "15",
            "allow_custom": false,
            "allow_quantity": true,
            "max_quantity": 4,
            "stock_limit": 5,
            "show_in_directory": true,
            "sort_order": -1
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let link_id = created["id"].as_str().unwrap().to_string();
    assert!(created["image_version"].is_null());

    // 3. Unauthenticated, shop-API-key, and missing-CSRF uploads rejected with 401; SVG & oversized rejected.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
            .header("host", "localhost")
            .body(PNG_1X1.to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
            .header("host", "localhost")
            .bearer_auth(&shop_api_key)
            .body(PNG_1X1.to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .body(PNG_1X1.to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .body(b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let mut too_big = PNG_1X1.to_vec();
    too_big.resize(easy_bitcoin_payments::pay_links::MAX_IMAGE_BYTES + 2048, 0);
    let big_status = client
        .post(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .body(too_big)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert!(
        big_status == 400 || big_status == 413,
        "oversized upload must be rejected with 400 or 413, got {big_status}"
    );

    // 4. Upload PNG with trailing polyglot garbage -> sanitized bytes + version returned.
    let mut polyglot = PNG_1X1.to_vec();
    polyglot.extend_from_slice(b"TRAILING_GARBAGE<script>alert(1)</script>");
    let up_res = client
        .post(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .header("content-type", "application/octet-stream")
        .body(polyglot)
        .send()
        .await
        .unwrap();
    assert_eq!(up_res.status(), 200);
    let up_json: serde_json::Value = up_res.json().await.unwrap();
    let ver = up_json["image_version"].as_str().unwrap().to_string();
    assert_eq!(ver.len(), 12);

    // 5. Public GET /pay/mug/image?v=... serves immutable sanitized PNG with security headers.
    let img_res = client
        .get(format!("{base}/pay/mug/image?v={ver}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(img_res.status(), 200);
    assert_eq!(img_res.headers()["content-type"], "image/png");
    assert_eq!(
        img_res.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(img_res.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        img_res.headers()["cross-origin-resource-policy"],
        "same-origin"
    );
    let etag = img_res.headers()["etag"].to_str().unwrap().to_string();
    let img_bytes = img_res.bytes().await.unwrap();
    assert_eq!(img_bytes.as_ref(), PNG_1X1);

    // 6. Conditional If-None-Match returns 304 Not Modified; unversioned uses 1h cache.
    let not_mod = client
        .get(format!("{base}/pay/mug/image?v={ver}"))
        .header("host", "localhost")
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(not_mod.status(), 304);
    let unversioned = client
        .get(format!("{base}/pay/mug/image"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(unversioned.status(), 200);
    assert_eq!(
        unversioned.headers()["cache-control"],
        "public, max-age=3600"
    );

    // 7. Storefront /pay shows catalog grid + card image + stock pill; /pay/mug shows hero + pay-qty.js.
    let dir_html = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dir_html.contains("class=\"catalog-grid\""));
    assert!(dir_html.contains(&format!("/pay/mug/image?v={ver}")));
    assert!(dir_html.contains("5 left"));

    let item_html = client
        .get(format!("{base}/pay/mug"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(item_html.contains(&format!(
        "class=\"item-hero\" src=\"/pay/mug/image?v={ver}\""
    )));
    assert!(item_html.contains("data-unit=\"15\" data-currency=\"USD\""));
    assert!(item_html.contains("/assets/pay-qty.js"));

    // 8. Pausing link invalidates RAM cache -> 404 immediately; resuming restores 200.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{link_id}/toggle"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "active": false }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{base}/pay/mug/image?v={ver}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{link_id}/toggle"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "active": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{base}/pay/mug/image?v={ver}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 9. Turning Pay Pages off invalidates cache -> 404 immediately; turning back on restores 200.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": false }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{base}/pay/mug/image?v={ver}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{base}/pay/mug/image?v={ver}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 10. Deleting photo clears image_version and invalidates cache -> 404 immediately.
    let del_res = client
        .delete(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), 200);
    let del_json: serde_json::Value = del_res.json().await.unwrap();
    assert!(del_json["image_version"].is_null());
    assert_eq!(
        client
            .get(format!("{base}/pay/mug/image?v={ver}"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn rich_pay_pages_encrypted_backup_and_restore_round_trip() {
    const PNG_1X1: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D', b'A',
        b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4,
        0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    let root = std::env::temp_dir().join(format!(
        "ebp-rich-backup-{}-{}",
        std::process::id(),
        now_unix()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let src_path = root.join("src.sqlite3");
    let db = Db::open(src_path.to_str().unwrap()).unwrap();

    let (store_id, link_id, expected_ver, db_entry) = db
        .call(|conn| {
            let (s, _, _) = store::create(conn, "Backup Store", None)?;
            let link = easy_bitcoin_payments::pay_links::create(
                conn,
                &s.id,
                easy_bitcoin_payments::pay_links::CreatePayLink {
                    slug: "zine-pack".into(),
                    title: "Zine Pack".into(),
                    description: "Signed edition".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("24.50".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(6),
                    stock_limit: Some(12),
                    closes_at: Some(2_000_000_000),
                    show_in_directory: true,
                    hide_when_sold_out: true,
                    sort_order: -3,
                    ..Default::default()
                },
                1_700_000_000,
            )?;
            let meta = format!(r#"{{"pay_link_id":"{}","pay_link_qty":2}}"#, link.id);
            assert!(!easy_bitcoin_payments::pay_links::record_paid_sale(
                conn,
                &s.id,
                &meta,
                1_700_000_010
            )?);
            let with_img = easy_bitcoin_payments::pay_links::set_image(
                conn,
                &s.id,
                &link.id,
                PNG_1X1,
                1_700_000_020,
            )?
            .unwrap();
            let ver = with_img.image_version.clone().expect("version present");
            let entry = easy_bitcoin_payments::backup::database_entry(conn)?;
            Ok((s.id, link.id, ver, entry))
        })
        .await
        .unwrap();

    // Seal encrypted backup bundle, reopen, and restore into a brand new folder.
    let pw = "RichPayPagesBackupPw123!";
    let sealed = easy_bitcoin_payments::backup::seal_with(&[db_entry], pw, 1_000).unwrap();
    let entries = easy_bitcoin_payments::backup::open(&sealed, pw).unwrap();
    let restore_root = root.join("restored");
    easy_bitcoin_payments::backup::restore_to(&entries, &restore_root).unwrap();

    let restored_db = Db::open(restore_root.join("ebp.sqlite3").to_str().unwrap()).unwrap();
    let (restored_link, restored_img) = restored_db
        .call(move |conn| {
            let link = easy_bitcoin_payments::pay_links::get_by_id(conn, &store_id, &link_id)?
                .expect("pay link restored");
            let img = easy_bitcoin_payments::pay_links::get_image_by_slug(conn, "zine-pack")?
                .expect("item photo BLOB restored");
            Ok((link, img))
        })
        .await
        .unwrap();

    drop(restored_db);
    drop(db);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(restored_link.title, "Zine Pack");
    assert!(restored_link.allow_quantity);
    assert_eq!(restored_link.max_quantity, 6);
    assert_eq!(restored_link.stock_limit, Some(12));
    assert_eq!(restored_link.sold_count, 2);
    assert_eq!(restored_link.closes_at, Some(2_000_000_000));
    assert!(restored_link.show_in_directory);
    assert!(restored_link.hide_when_sold_out);
    assert_eq!(restored_link.sort_order, -3);
    assert_eq!(
        restored_link.image_version.as_deref(),
        Some(expected_ver.as_str())
    );
    assert_eq!(restored_img.mime, "image/png");
    assert_eq!(restored_img.bytes, PNG_1X1);
    assert_eq!(restored_img.version, expected_ver);
}

#[tokio::test]
async fn rich_pay_pages_hardening_admin_image_oversold_and_validation() {
    fn large_valid_png(total_len: usize) -> Vec<u8> {
        const PNG_1X1: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D',
            b'A', b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A,
            0x2D, 0xB4, 0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
        ];
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc: u32 = 0xFFFF_FFFF;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }
        let idat_len = total_len - 57;
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&PNG_1X1[..33]);
        out.extend_from_slice(&(idat_len as u32).to_be_bytes());
        let idat_start = out.len();
        out.extend_from_slice(b"IDAT");
        out.resize(out.len() + idat_len, 0u8);
        let crc = crc32(&out[idat_start..]);
        out.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&PNG_1X1[PNG_1X1.len() - 12..]);
        assert_eq!(out.len(), total_len);
        out
    }

    let (base, state, store_id, shop_api_key) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Missing /brand/logo and disabled /pay/{slug}/image both return 404 with Cache-Control: no-store.
    let logo_404 = client
        .get(format!("{base}/brand/logo"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(logo_404.status(), 404);
    assert_eq!(logo_404.headers()["cache-control"], "no-store");

    let pub_disabled_404 = client
        .get(format!("{base}/pay/nonexistent/image"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(pub_disabled_404.status(), 404);
    assert_eq!(pub_disabled_404.headers()["cache-control"], "no-store");

    // 2. Enable Pay Pages and reject allow_quantity=true without fixed_amount.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({
                "slug": "bad-var-qty",
                "title": "Bad Var Qty",
                "currency": "USD",
                "allow_custom": true,
                "allow_quantity": true
            }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // 3. Create fixed-price capped link and upload a ~100 KB (>64 KB) valid PNG photo.
    let created: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "limited-print",
            "title": "Limited Print",
            "currency": "USD",
            "fixed_amount": "20",
            "allow_custom": false,
            "allow_quantity": true,
            "max_quantity": 4,
            "stock_limit": 2
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let link_id = created["id"].as_str().unwrap().to_string();

    // Unauth & shop API key rejected on GET /api/v1/admin/pay-links/{id}/image.
    assert_eq!(
        client
            .get(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
            .header("host", "localhost")
            .bearer_auth(&shop_api_key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    // Owner GET before upload returns 404 with Cache-Control: no-store.
    let admin_404 = client
        .get(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_404.status(), 404);
    assert_eq!(admin_404.headers()["cache-control"], "no-store");

    let png_100kb = large_valid_png(100 * 1024);
    let up_res = client
        .post(format!("{base}/api/v1/admin/pay-links/{link_id}/image"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .body(png_100kb.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(up_res.status(), 200);
    let up_json: serde_json::Value = up_res.json().await.unwrap();
    let ver = up_json["image_version"].as_str().unwrap().to_string();

    // 4. Pause the Pay Page: public image returns 404 (no-store), admin image STILL returns 200 + private immutable + 304.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/{link_id}/toggle"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "active": false }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let pub_paused = client
        .get(format!("{base}/pay/limited-print/image?v={ver}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(pub_paused.status(), 404);
    assert_eq!(pub_paused.headers()["cache-control"], "no-store");

    let adm_ok = client
        .get(format!(
            "{base}/api/v1/admin/pay-links/{link_id}/image?v={ver}"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(adm_ok.status(), 200);
    assert_eq!(adm_ok.headers()["content-type"], "image/png");
    assert_eq!(
        adm_ok.headers()["cache-control"],
        "private, max-age=31536000, immutable"
    );
    assert_eq!(adm_ok.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        adm_ok.headers()["cross-origin-resource-policy"],
        "same-origin"
    );
    let etag = adm_ok.headers()["etag"].to_str().unwrap().to_string();
    assert_eq!(adm_ok.bytes().await.unwrap().as_ref(), png_100kb.as_slice());

    let adm_304 = client
        .get(format!(
            "{base}/api/v1/admin/pay-links/{link_id}/image?v={ver}"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(adm_304.status(), 304);

    // 5. Simulate oversell (sold_count=3 > stock_limit=2) and verify status counter + PATCH stock guard + unmatched pay_link fields.
    let sid_for_db = store_id.clone();
    let lid_for_db = link_id.clone();
    state
        .db
        .call(move |conn| {
            let meta = format!(r#"{{"pay_link_id":"{lid_for_db}","pay_link_title":"Limited Print","pay_link_qty":3}}"#);
            assert!(easy_bitcoin_payments::pay_links::record_paid_sale(
                conn,
                &sid_for_db,
                &meta,
                now_unix()
            )?);
            // Also record an unmatched payment on a closed pay_link invoice.
            let inv = easy_bitcoin_payments::invoice::NewInvoice {
                id: "inv_pl_late".into(),
                store_id: sid_for_db.clone(),
                order_id: None,
                amount_sats: 20_000,
                fiat_currency: Some("USD".into()),
                fiat_amount: Some("20.00".into()),
                rate: Some("100000.00".into()),
                rate_source: Some("test".into()),
                rate_locked_at: Some(now_unix()),
                ark_address: "ark1qpl_late_addr".into(),
                expires_at: now_unix() - 3600,
                confs_required: 1,
                metadata_json: format!(
                    r#"{{"pay_link_id":"{lid_for_db}","pay_link_title":"Limited Print","pay_link_qty":2}}"#
                ),
            };
            easy_bitcoin_payments::invoice::insert(conn, &inv)?;
            easy_bitcoin_payments::pay_links::finish_new_invoice(
                conn,
                &sid_for_db,
                "inv_pl_late",
                Some("Limited Print × 2"),
            )?;
            conn.execute(
                "UPDATE invoices SET status = 'expired' WHERE id = 'inv_pl_late'",
                [],
            )?;
            easy_bitcoin_payments::invoice::record_unmatched(
                conn,
                &easy_bitcoin_payments::invoice::UnmatchedInput {
                    address: "ark1qpl_late_addr",
                    rail: "ark",
                    amount_sats: 20_000,
                    vtxo_id: Some("v_pl_late_1"),
                    txid: None,
                    detected_at: now_unix(),
                    reason_override: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let status_before: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_before["counters"]["oversold_pay_links"], 1);

    // Lowering stock_limit to a new value < sold_count (1 < 3) is refused with 400.
    assert_eq!(
        client
            .patch(format!("{base}/api/v1/admin/pay-links/{link_id}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "stock_limit": 1 }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Editing title while keeping unchanged stock_limit=2 succeeds, then restocking to 5 clears oversold_pay_links.
    assert_eq!(
        client
            .patch(format!("{base}/api/v1/admin/pay-links/{link_id}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "title": "Limited Print v2", "stock_limit": 2 }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .patch(format!("{base}/api/v1/admin/pay-links/{link_id}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "stock_limit": 5 }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let status_after: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_after["counters"]["oversold_pay_links"], 0);

    // Unmatched payments endpoint exposes pay_link_title and pay_link_qty for source='pay_link'.
    let unmatched: serde_json::Value = client
        .get(format!("{base}/api/v1/unmatched-payments?limit=500"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let arr = unmatched.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["source"], "pay_link");
    assert_eq!(arr[0]["pay_link_title"], "Limited Print");
    assert_eq!(arr[0]["pay_link_qty"], 2);
}

#[tokio::test]
async fn pay_page_buyer_contact_end_to_end_privacy_and_clear() {
    let (base, state, store_id, shop_api_key) = serve_with_rates(
        Config {
            trust_proxy_headers: true,
            ..Config::default()
        },
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Enable Pay Pages and create a page with require_contact = true.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let created: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "zine-drop",
            "title": "Zine Drop",
            "currency": "USD",
            "fixed_amount": "15",
            "allow_custom": false,
            "require_contact": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["require_contact"], true);
    let link_id = created["id"].as_str().unwrap().to_string();

    // GET /pay/zine-drop renders the contact fieldset with White Noise npub1 and X @handle instructions.
    let page_html = client
        .get(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page_html.contains("class=\"contact-box\""));
    assert!(page_html.contains("name=\"contact_email\""));
    assert!(page_html.contains("name=\"contact_handle\""));
    assert!(page_html.contains("White Noise chat"));

    // 2. Three valid submissions from separate visitors:
    //    (a) email only, (b) valid uppercase NIP-19 npub1 normalized to lowercase, (c) email + X @handle.
    let valid_npub_lower = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
    let valid_npub_upper = valid_npub_lower.to_ascii_uppercase();

    let sub_email = client
        .post(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.1")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("contact_email", "alice@example.com"),
            ("contact_handle", ""),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(sub_email.status(), 303);
    let inv_email_id = sub_email.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();

    let sub_npub = client
        .post(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.2")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("contact_email", ""),
            ("contact_handle", valid_npub_upper.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(sub_npub.status(), 303);
    let inv_npub_id = sub_npub.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();

    let sub_both = client
        .post(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.3")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("contact_email", "bob@example.org"),
            ("contact_handle", "@satoshi_btc"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(sub_both.status(), 303);
    let inv_both_id = sub_both.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();

    // 3. Invalid submissions return 400 and repopulate entered fields cleanly.
    let err_empty = client
        .post(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.4")
        .header("sec-fetch-site", "same-origin")
        .form(&[("contact_email", ""), ("contact_handle", "")])
        .send()
        .await
        .unwrap();
    assert_eq!(err_empty.status(), 400);
    assert!(err_empty.text().await.unwrap().contains("White Noise chat"));

    let err_email = client
        .post(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.5")
        .header("sec-fetch-site", "same-origin")
        .form(&[("contact_email", "not-an-email"), ("contact_handle", "")])
        .send()
        .await
        .unwrap();
    assert_eq!(err_email.status(), 400);
    let err_email_body = err_email.text().await.unwrap();
    assert!(err_email_body.contains("valid email address"));
    assert!(err_email_body.contains("value=\"not-an-email\""));

    let err_bare_x = client
        .post(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.6")
        .header("sec-fetch-site", "same-origin")
        .form(&[("contact_email", ""), ("contact_handle", "satoshi")])
        .send()
        .await
        .unwrap();
    assert_eq!(err_bare_x.status(), 400);
    assert!(err_bare_x.text().await.unwrap().contains("starting with @"));

    let err_bad_npub = client
        .post(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.7")
        .header("sec-fetch-site", "same-origin")
        .form(&[(
            "contact_handle",
            "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6wq",
        )])
        .send()
        .await
        .unwrap();
    assert_eq!(err_bad_npub.status(), 400);
    assert!(err_bad_npub
        .text()
        .await
        .unwrap()
        .contains("valid Nostr npub1"));

    // 4. Owner sees decrypted buyer_contact on GET /api/v1/invoices and GET /api/v1/invoices/{id}.
    let one_npub: serde_json::Value = client
        .get(format!("{base}/api/v1/invoices/{inv_npub_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(one_npub["buyer_contact"]["email"], serde_json::Value::Null);
    assert_eq!(one_npub["buyer_contact"]["handle"], valid_npub_lower);

    let list_owner: serde_json::Value = client
        .get(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let both_row = list_owner
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == inv_both_id)
        .expect("pay_link invoice present in owner list");
    assert_eq!(both_row["buyer_contact"]["email"], "bob@example.org");
    assert_eq!(both_row["buyer_contact"]["handle"], "@satoshi_btc");

    // 5. Privacy boundaries:
    //    (a) Shop API key never sees pay_link invoices or buyer_contact.
    let shop_get = client
        .get(format!("{base}/api/v1/invoices/{inv_both_id}"))
        .header("host", "localhost")
        .bearer_auth(&shop_api_key)
        .send()
        .await
        .unwrap();
    assert_eq!(shop_get.status(), 404);

    //    (b) /api/v1/invoices.csv preserves exact header and never includes buyer contact values.
    let csv_body = client
        .get(format!("{base}/api/v1/invoices.csv"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(csv_body.starts_with(
        "\u{feff}created_at,paid_at,invoice_id,order_id,status,amount_sats,paid_sats,received_sats,fiat_currency,fiat_amount,rate,rate_source,invoice_number,customer_name\r\n"
    ));
    assert!(!csv_body.contains("alice@example.com"));
    assert!(!csv_body.contains("bob@example.org"));
    assert!(!csv_body.contains("@satoshi_btc"));
    assert!(!csv_body.contains(valid_npub_lower));

    //    (c) Buyer receipt /r/{token} never leaks buyer contact.
    let sid_paid = store_id.clone();
    let inv_both_paid = inv_both_id.clone();
    let receipt_token = state
        .db
        .call(move |c| {
            let inv = invoice::get(c, &sid_paid, &inv_both_paid)?.unwrap();
            let _ = invoice::record_payment(
                c,
                &invoice::ObservedPayment {
                    invoice_id: inv.id,
                    rail: "ark".into(),
                    amount_sats: inv.amount_sats,
                    received_sats: Some(inv.amount_sats),
                    vtxo_id: Some("vtxo_contact_paid".into()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: Some(now_unix()),
                },
            )?;
            let paid = invoice::get(c, &sid_paid, &inv_both_paid)?.unwrap();
            easy_bitcoin_payments::receipts::get_or_create_for_paid(c, &paid)
        })
        .await
        .unwrap()
        .expect("paid invoice receives receipt token");
    let rcpt_html = client
        .get(format!("{base}/r/{receipt_token}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!rcpt_html.contains("bob@example.org"));
    assert!(!rcpt_html.contains("@satoshi_btc"));

    // 6. DELETE /api/v1/admin/invoices/{id}/contact rejects unauth & shop key, clears for owner, and audits.
    assert_eq!(
        client
            .delete(format!(
                "{base}/api/v1/admin/invoices/{inv_both_id}/contact"
            ))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .delete(format!(
                "{base}/api/v1/admin/invoices/{inv_both_id}/contact"
            ))
            .header("host", "localhost")
            .bearer_auth(&shop_api_key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let cleared: serde_json::Value = client
        .delete(format!(
            "{base}/api/v1/admin/invoices/{inv_both_id}/contact"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cleared["cleared"], true);

    let after_clear: serde_json::Value = client
        .get(format!("{base}/api/v1/invoices/{inv_both_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(after_clear.get("buyer_contact").is_none());

    let audit_count: i64 = state
        .db
        .call(move |c| {
            c.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'invoice.contact_cleared'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .await
        .unwrap();
    assert_eq!(audit_count, 1);

    // 7. Late payment on a pay_link invoice with buyer contact surfaces buyer_contact in Alerts API.
    let sid_unm = store_id.clone();
    let inv_email_for_unm = inv_email_id.clone();
    state
        .db
        .call(move |c| {
            let inv = invoice::get(c, &sid_unm, &inv_email_for_unm)?.unwrap();
            c.execute(
                "UPDATE invoices SET status = 'expired' WHERE id = ?1",
                rusqlite::params![inv.id],
            )?;
            invoice::record_unmatched(
                c,
                &invoice::UnmatchedInput {
                    address: &inv.ark_address,
                    rail: "ark",
                    amount_sats: inv.amount_sats,
                    vtxo_id: Some("v_contact_late_1"),
                    txid: None,
                    detected_at: now_unix(),
                    reason_override: None,
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let unmatched: serde_json::Value = client
        .get(format!("{base}/api/v1/unmatched-payments?limit=500"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let unm_arr = unmatched.as_array().unwrap();
    assert_eq!(unm_arr.len(), 1);
    assert_eq!(unm_arr[0]["source"], "pay_link");
    assert_eq!(unm_arr[0]["buyer_contact"]["email"], "alice@example.com");

    // 8. PATCH require_contact = false hides the contact fieldset on GET /pay/zine-drop.
    assert_eq!(
        client
            .patch(format!("{base}/api/v1/admin/pay-links/{link_id}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "require_contact": false }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let page_off = client
        .get(format!("{base}/pay/zine-drop"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!page_off.contains("class=\"contact-box\""));
}

#[tokio::test]
async fn pay_page_store_item_orders_alert_and_fulfillment_flow() {
    let (base, state, store_id, shop_api_key) = serve_with_rates(
        Config {
            trust_proxy_headers: true,
            ..Config::default()
        },
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Enable Pay Pages.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Invalid kind rejected with 400.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({
                "kind": "invalid",
                "slug": "bad-kind",
                "title": "Bad Kind",
                "currency": "USD",
                "allow_custom": true
            }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Create a simple Pay Page (tips) and a Store item Pay Page.
    let simple: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "kind": "simple",
            "slug": "tip-jar",
            "title": "Tip Jar",
            "currency": "USD",
            "presets": ["5"],
            "allow_custom": true,
            "require_contact": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(simple["kind"], "simple");
    let simple_id = simple["id"].as_str().unwrap().to_string();

    let store_item: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "kind": "store",
            "slug": "coffee-beans",
            "title": "Roast Bag",
            "currency": "USD",
            "fixed_amount": "12",
            "allow_custom": false,
            "allow_note": true,
            "allow_quantity": true,
            "max_quantity": 5,
            "require_contact": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(store_item["kind"], "store");

    // 2. Paying the simple Pay Page creates 0 fulfillment rows and 0 pay_link_order_paid notices.
    let tip_resp = client
        .post(format!("{base}/pay/tip-jar"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.11")
        .header("sec-fetch-site", "same-origin")
        .form(&[("amount", "5")])
        .send()
        .await
        .unwrap();
    assert_eq!(tip_resp.status(), 303);
    let tip_loc = tip_resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    let tip_inv_id = tip_loc.rsplit('/').next().unwrap().to_string();
    let sid_tip = store_id.clone();
    state
        .db
        .call(move |c| {
            let inv = invoice::get(c, &sid_tip, &tip_inv_id)?.unwrap();
            let _ = invoice::record_payment(
                c,
                &invoice::ObservedPayment {
                    invoice_id: inv.id,
                    rail: "ark".into(),
                    amount_sats: inv.amount_sats,
                    received_sats: Some(inv.amount_sats),
                    vtxo_id: Some("vtxo_tip_simple_1".into()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: Some(now_unix()),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let status_after_tip: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_after_tip["counters"]["pay_link_orders_open"], 0);

    let tip_notices: String = state
        .db
        .call(|c| Ok(easy_bitcoin_payments::settings::get(c, "alert_notices")?.unwrap_or_default()))
        .await
        .unwrap();
    assert!(
        !tip_notices.split(',').any(|n| n == "pay_link_order_paid"),
        "simple pay page must not queue pay_link_order_paid: {tip_notices}"
    );

    // 3. Paying the Store item Pay Page creates an open fulfillment row, increments status counter,
    //    queues pay_link_order_paid phone alert (with zero buyer PII), and exposes the order to owner.
    let order_resp = client
        .post(format!("{base}/pay/coffee-beans"))
        .header("host", "localhost")
        .header("x-forwarded-for", "198.51.100.12")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("quantity", "2"),
            ("contact_email", "buyer@example.com"),
            ("note", "Leave at porch"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(order_resp.status(), 303);
    let order_loc = order_resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    let order_inv_id = order_loc.rsplit('/').next().unwrap().to_string();
    let sid_ord = store_id.clone();
    let oid_pay = order_inv_id.clone();
    state
        .db
        .call(move |c| {
            let inv = invoice::get(c, &sid_ord, &oid_pay)?.unwrap();
            let _ = invoice::record_payment(
                c,
                &invoice::ObservedPayment {
                    invoice_id: inv.id,
                    rail: "ark".into(),
                    amount_sats: inv.amount_sats,
                    received_sats: Some(inv.amount_sats),
                    vtxo_id: Some("vtxo_store_order_1".into()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: Some(now_unix()),
                },
            )?;
            let paid = invoice::get(c, &sid_ord, &oid_pay)?.unwrap();
            let _ = easy_bitcoin_payments::receipts::get_or_create_for_paid(c, &paid)?;
            Ok(())
        })
        .await
        .unwrap();

    let status_after_order: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_after_order["counters"]["pay_link_orders_open"], 1);

    let order_notices: String = state
        .db
        .call(|c| Ok(easy_bitcoin_payments::settings::get(c, "alert_notices")?.unwrap_or_default()))
        .await
        .unwrap();
    assert!(
        order_notices.split(',').any(|n| n == "pay_link_order_paid"),
        "store item payment must queue pay_link_order_paid: {order_notices}"
    );
    assert!(!order_notices.contains("buyer@example.com"));

    // Auth boundaries: unauthenticated & shop API key are rejected on /orders and /handle.
    assert_eq!(
        client
            .get(format!("{base}/api/v1/admin/pay-links/orders"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/api/v1/admin/pay-links/orders"))
            .header("host", "localhost")
            .bearer_auth(&shop_api_key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .post(format!(
                "{base}/api/v1/admin/pay-links/orders/{order_inv_id}/handle"
            ))
            .header("host", "localhost")
            .bearer_auth(&shop_api_key)
            .json(&serde_json::json!({ "handled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .post(format!(
                "{base}/api/v1/admin/pay-links/orders/{order_inv_id}/handle"
            ))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .json(&serde_json::json!({ "handled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    assert_eq!(
        client
            .get(format!("{base}/api/v1/admin/pay-links/orders.csv"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/api/v1/admin/pay-links/orders.csv"))
            .header("host", "localhost")
            .bearer_auth(&shop_api_key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    // Owner fetches orders checklist.
    let orders_resp: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/pay-links/orders"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(orders_resp["open_count"], 1);
    let orders = orders_resp["orders"].as_array().unwrap();
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0]["invoice_id"], order_inv_id);
    assert_eq!(orders[0]["pay_link_title"], "Roast Bag");
    assert_eq!(orders[0]["quantity"], 2);
    assert_eq!(orders[0]["buyer_contact"]["email"], "buyer@example.com");
    assert_eq!(orders[0]["note"], "Leave at porch");
    let receipt_ref = orders[0]["receipt_ref"].as_str().unwrap().to_string();
    assert!(receipt_ref.starts_with("RCPT-"));
    assert!(orders[0]["handled_at"].is_null());

    // Invalid scope is rejected; valid ?scope=open returns UTF-8 CSV with no-store and decrypted contact.
    assert_eq!(
        client
            .get(format!(
                "{base}/api/v1/admin/pay-links/orders.csv?scope=bogus"
            ))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let csv_open_resp = client
        .get(format!(
            "{base}/api/v1/admin/pay-links/orders.csv?scope=open"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(csv_open_resp.status(), 200);
    assert_eq!(
        csv_open_resp
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/csv; charset=utf-8"
    );
    assert_eq!(
        csv_open_resp
            .headers()
            .get("cache-control")
            .unwrap()
            .to_str()
            .unwrap(),
        "no-store"
    );
    assert_eq!(
        csv_open_resp
            .headers()
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap(),
        "attachment; filename=\"ebp-store-orders-open.csv\""
    );
    let csv_open_body = csv_open_resp.text().await.unwrap();
    assert!(csv_open_body.starts_with('\u{feff}'));
    assert!(csv_open_body.contains(&receipt_ref));
    assert!(csv_open_body.contains("Roast Bag"));
    assert!(csv_open_body.contains("buyer@example.com"));
    assert!(csv_open_body.contains("Leave at porch"));

    // 4. Mark processed, reopen, then mark processed with clear_contact = true.
    let handled_resp: serde_json::Value = client
        .post(format!(
            "{base}/api/v1/admin/pay-links/orders/{order_inv_id}/handle"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "handled": true, "clear_contact": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(handled_resp["handled"], true);
    assert_eq!(handled_resp["contact_cleared"], false);
    assert_eq!(handled_resp["open_count"], 0);

    let reopened_resp: serde_json::Value = client
        .post(format!(
            "{base}/api/v1/admin/pay-links/orders/{order_inv_id}/handle"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "handled": false, "clear_contact": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reopened_resp["handled"], false);
    assert_eq!(reopened_resp["open_count"], 1);

    let cleared_resp: serde_json::Value = client
        .post(format!(
            "{base}/api/v1/admin/pay-links/orders/{order_inv_id}/handle"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "handled": true, "clear_contact": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cleared_resp["handled"], true);
    assert_eq!(cleared_resp["contact_cleared"], true);
    assert_eq!(cleared_resp["open_count"], 0);

    let after_clear: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/pay-links/orders"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_clear["open_count"], 0);
    assert!(after_clear["orders"][0]["handled_at"].is_string());
    assert!(after_clear["orders"][0].get("buyer_contact").is_none());

    // After marking processed & clearing contact: ?scope=open has no data rows; ?scope=all has processed row with blank contact.
    let csv_open_empty = client
        .get(format!(
            "{base}/api/v1/admin/pay-links/orders.csv?scope=open"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!csv_open_empty.contains(&order_inv_id));

    let csv_all_resp = client
        .get(format!(
            "{base}/api/v1/admin/pay-links/orders.csv?scope=all"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(csv_all_resp.status(), 200);
    assert_eq!(
        csv_all_resp
            .headers()
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap(),
        "attachment; filename=\"ebp-store-orders.csv\""
    );
    let csv_all_body = csv_all_resp.text().await.unwrap();
    assert!(csv_all_body.contains(",processed,"));
    assert!(csv_all_body.contains(&order_inv_id));
    assert!(!csv_all_body.contains("buyer@example.com"));

    // Audit entries recorded for handle, reopen, contact clear, and CSV exports.
    let (n_handled, n_reopened, n_cleared, n_csv): (i64, i64, i64, i64) = state
        .db
        .call(|c| {
            let h: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'pay_link.order_handled'",
                [],
                |r| r.get(0),
            )?;
            let r: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'pay_link.order_reopened'",
                [],
                |r| r.get(0),
            )?;
            let cl: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'invoice.contact_cleared'",
                [],
                |r| r.get(0),
            )?;
            let csv: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'pay_link.orders_csv_exported'",
                [],
                |r| r.get(0),
            )?;
            Ok((h, r, cl, csv))
        })
        .await
        .unwrap();
    assert_eq!(n_handled, 2);
    assert_eq!(n_reopened, 1);
    assert_eq!(n_cleared, 1);
    assert_eq!(n_csv, 3);

    // 5. PATCH can promote a simple Pay Page to kind = "store".
    let promoted: serde_json::Value = client
        .patch(format!("{base}/api/v1/admin/pay-links/{simple_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "kind": "store" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(promoted["kind"], "store");
}

#[tokio::test]
async fn pay_link_hardening_webhook_contact_hydration_deleted_link_tracking_and_validation() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    let (base, state, store_id, _shop_key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // 1. Start a loopback custom webhook sink.
    type CapturedReq = (Vec<(String, String)>, Vec<u8>);
    type CapturedLog = Arc<Mutex<Vec<CapturedReq>>>;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(false).unwrap();
    let received: CapturedLog = Arc::new(Mutex::new(Vec::new()));
    let rec_bg = Arc::clone(&received);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let mut body = buf[header_end + 4..].to_vec();
            let mut headers = Vec::new();
            let mut cl = 0usize;
            for line in head.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    let kl = k.trim().to_ascii_lowercase();
                    let vt = v.trim().to_string();
                    if kl == "content-length" {
                        cl = vt.parse().unwrap_or(0);
                    }
                    headers.push((kl, vt));
                }
            }
            while body.len() < cl {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                }
            }
            body.truncate(cl);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
            );
            rec_bg.lock().unwrap().push((headers, body));
        }
    });
    let hook_url = format!("http://127.0.0.1:{port}/hook");
    let sid_ep = store_id.clone();
    let url_db = hook_url.clone();
    let (_ep, ep_secret) = state
        .db
        .call(move |c| {
            easy_bitcoin_payments::webhook_endpoints::create(
                c,
                &sid_ep,
                "PrivacyTestHook",
                &url_db,
                None,
                true,
                now_unix(),
            )
        })
        .await
        .unwrap();

    // Enable Pay Pages and create a Store item requiring buyer contact.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/pay-links/enabled"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({ "enabled": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let store_link_resp = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "kind": "store",
            "slug": "privacy-zine",
            "title": "Privacy Zine",
            "currency": "SATS",
            "fixed_amount": "5000",
            "allow_custom": false,
            "require_contact": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(store_link_resp.status(), 201);

    // 2. Sticky-contact validation error must return 400 with Cache-Control: no-store.
    let bad_sub = client
        .post(format!("{base}/pay/privacy-zine"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("contact_email", "not-an-email")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sub.status(), 400);
    assert_eq!(
        bad_sub
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 3. Valid Store item submit + settle via PollingWatcher so webhook_deliveries is queued.
    let ok_sub = client
        .post(format!("{base}/pay/privacy-zine"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("contact_email", "priv@example.com"),
            ("contact_handle", "@privbuyer"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(ok_sub.status(), 303);
    let inv_id = ok_sub.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();

    let inv_lookup = inv_id.clone();
    let sid_lookup = store_id.clone();
    let ark_addr = state
        .db
        .call(move |c| {
            Ok(invoice::get(c, &sid_lookup, &inv_lookup)?
                .unwrap()
                .ark_address)
        })
        .await
        .unwrap();

    struct OnePaymentWallet(String);
    impl easy_bitcoin_payments::wallet::WalletAdapter for OnePaymentWallet {
        fn receive_addresses(
            &self,
            _invoice_id: &str,
        ) -> Result<
            easy_bitcoin_payments::wallet::ReceiveAddresses,
            easy_bitcoin_payments::wallet::WalletError,
        > {
            unreachable!()
        }
        fn balance_sats(&self) -> Result<i64, easy_bitcoin_payments::wallet::WalletError> {
            Ok(5_000)
        }
        fn poll_payments(
            &self,
            _since: i64,
        ) -> Result<
            Vec<easy_bitcoin_payments::wallet::WalletPayment>,
            easy_bitcoin_payments::wallet::WalletError,
        > {
            Ok(vec![easy_bitcoin_payments::wallet::WalletPayment {
                address: self.0.clone(),
                rail: easy_bitcoin_payments::models::Rail::Ark,
                amount_sats: 5_000,
                vtxo_id: Some("vtxo_priv_hook_1".into()),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: Some(now_unix()),
            }])
        }
        fn health(&self) -> easy_bitcoin_payments::wallet::WalletHealth {
            easy_bitcoin_payments::wallet::WalletHealth {
                reachable: true,
                balance_sats: Some(5_000),
                asp: easy_bitcoin_payments::wallet::AspStatus::Ok,
                detail: "test".into(),
            }
        }
    }

    let emitter = Arc::new(easy_bitcoin_payments::webhook::WebhookEmitter::new(5));
    let watcher = easy_bitcoin_payments::watcher::PollingWatcher::new(
        Arc::new(OnePaymentWallet(ark_addr)),
        state.db.clone(),
        Arc::clone(&emitter),
        std::time::Duration::from_secs(10),
        604_800,
    );
    watcher.tick().await.unwrap();

    // Verify zero plaintext buyer contact stored in webhook_deliveries.payload_json at rest.
    let (deliv_id, stored_payload): (String, String) = state
        .db
        .call(|c| {
            let mut stmt = c.prepare("SELECT id, payload_json FROM webhook_deliveries")?;
            let row = stmt.query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(row)
        })
        .await
        .unwrap();
    assert!(
        !stored_payload.contains("priv@example.com") && !stored_payload.contains("@privbuyer"),
        "webhook_deliveries must never persist plaintext buyer contact: {stored_payload}"
    );
    let stored_json: serde_json::Value = serde_json::from_str(&stored_payload).unwrap();
    assert!(stored_json["pay_link"]["contact"].is_null());

    // First delivery dynamically hydrates encrypted contact and signs the hydrated body.
    assert_eq!(
        easy_bitcoin_payments::webhook_outbox::dispatch_due(&state.db, &emitter, true)
            .await
            .unwrap(),
        1
    );
    {
        let recs = received.lock().unwrap();
        assert_eq!(recs.len(), 1);
        let (ref hdrs, ref body) = recs[0];
        let sig = hdrs
            .iter()
            .find(|(k, _)| k == "x-ebp-signature")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert!(easy_bitcoin_payments::webhook::verify_signature(
            &ep_secret,
            sig,
            body,
            now_unix(),
            300,
        ));
        let payload: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(payload["pay_link"]["contact"]["email"], "priv@example.com");
        assert_eq!(payload["pay_link"]["contact"]["handle"], "@privbuyer");
    }

    // 4. Reject clear_contact=true with handled=false (400 Bad Request).
    let bad_handle = client
        .post(format!(
            "{base}/api/v1/admin/pay-links/orders/{inv_id}/handle"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "handled": false, "clear_contact": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_handle.status(), 400);

    // 5. Clear contact, then resend the webhook delivery -> resent payload MUST omit buyer contact.
    assert_eq!(
        client
            .delete(format!("{base}/api/v1/admin/invoices/{inv_id}/contact"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(format!(
                "{base}/api/v1/webhook-deliveries/{deliv_id}/resend"
            ))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        easy_bitcoin_payments::webhook_outbox::dispatch_due(&state.db, &emitter, true)
            .await
            .unwrap(),
        1
    );
    {
        let recs = received.lock().unwrap();
        assert_eq!(recs.len(), 2);
        let (ref hdrs, ref body) = recs[1];
        let sig = hdrs
            .iter()
            .find(|(k, _)| k == "x-ebp-signature")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        assert!(easy_bitcoin_payments::webhook::verify_signature(
            &ep_secret,
            sig,
            body,
            now_unix(),
            300,
        ));
        let payload: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert!(
            payload["pay_link"]["contact"].is_null(),
            "cleared buyer contact must stay null on webhook resend: {payload}"
        );
    }

    // 6. Store item deleted mid-checkout (even without contact/stock/qty) still tracks fulfillment & alert via pay_link_track_order snapshot.
    let del_link: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "kind": "store",
            "slug": "ephemeral-drop",
            "title": "Ephemeral Drop",
            "currency": "SATS",
            "fixed_amount": "5000",
            "allow_custom": false,
            "require_contact": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_link_id = del_link["id"].as_str().unwrap().to_string();

    let sub2 = client
        .post(format!("{base}/pay/ephemeral-drop"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("note", "paid after delete")])
        .send()
        .await
        .unwrap();
    assert_eq!(sub2.status(), 303);
    let inv2_id = sub2.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();

    // Delete the Store item Pay Page BEFORE the buyer's invoice settles.
    assert_eq!(
        client
            .delete(format!("{base}/api/v1/admin/pay-links/{del_link_id}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .send()
            .await
            .unwrap()
            .status(),
        204
    );

    let sid2 = store_id.clone();
    let inv2_pay = inv2_id.clone();
    state
        .db
        .call(move |c| {
            easy_bitcoin_payments::settings::set(c, "alert_notices", "")?;
            let inv = invoice::get(c, &sid2, &inv2_pay)?.unwrap();
            let _ = invoice::record_payment(
                c,
                &invoice::ObservedPayment {
                    invoice_id: inv.id,
                    rail: "ark".into(),
                    amount_sats: inv.amount_sats,
                    received_sats: Some(inv.amount_sats),
                    vtxo_id: Some("vtxo_deleted_store_1".into()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: Some(now_unix()),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let orders_after: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/pay-links/orders"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(orders_after["open_count"], 2);
    assert!(
        orders_after["orders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["invoice_id"] == inv2_id && o["pay_link_title"] == "Ephemeral Drop"),
        "in-flight Store item deleted mid-checkout must still record fulfillment: {orders_after}"
    );
    let notices2: String = state
        .db
        .call(|c| Ok(easy_bitcoin_payments::settings::get(c, "alert_notices")?.unwrap_or_default()))
        .await
        .unwrap();
    assert!(
        notices2.split(',').any(|n| n == "pay_link_order_paid"),
        "deleted Store item settlement must still queue pay_link_order_paid: {notices2}"
    );
}

#[tokio::test]
async fn customer_pay_page_and_checkout_ux_polish() {
    let (base, state, _store_id, _shop_key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // Enable Pay Pages and create two items: one default-return Store item, one custom-return item.
    let en = client
        .post(format!("{base}/api/v1/admin/pay-links/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(en.status(), 200);

    let r1 = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "zine",
            "title": "Signed Zine",
            "currency": "SATS",
            "fixed_amount": "5000",
            "allow_custom": false,
            "allow_quantity": true,
            "max_quantity": 5,
            "stock_limit": 5,
            "allow_note": true,
            "require_contact": true,
            "kind": "store"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 201);

    let r2 = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "poster",
            "title": "Poster",
            "currency": "SATS",
            "fixed_amount": "4000",
            "allow_custom": false,
            "return_url": "https://example.org/thanks"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 201);

    // 1. Validation error preserves note, quantity, and contact fields.
    let bad = client
        .post(format!("{base}/pay/zine"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("quantity", "2"),
            ("note", "Keep this note"),
            ("contact_email", "not-an-email"),
            ("contact_handle", ""),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let bad_html = bad.text().await.unwrap();
    assert!(bad_html.contains("value=\"Keep this note\""), "{bad_html}");
    assert!(
        bad_html.contains("<option value=\"2\" selected>2</option>"),
        "{bad_html}"
    );
    assert!(bad_html.contains("value=\"not-an-email\""), "{bad_html}");
    assert!(
        bad_html.contains("href=\"/pay\">← All items</a>"),
        "{bad_html}"
    );

    // 2. Cross-site POST returns styled HTML notice (not raw plain text).
    let xsite = client
        .post(format!("{base}/pay/zine"))
        .header("host", "localhost")
        .header("sec-fetch-site", "cross-site")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(xsite.status(), 403);
    let xsite_ct = xsite
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(xsite_ct.starts_with("text/html"), "ct={xsite_ct}");
    let xsite_html = xsite.text().await.unwrap();
    assert!(xsite_html.contains("Open payment page"), "{xsite_html}");
    assert!(xsite_html.contains("href=\"/pay/zine\""), "{xsite_html}");

    // 3. Default-return Store item checkout JSON + SSR metadata.
    let sub1 = client
        .post(format!("{base}/pay/zine"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("quantity", "2"),
            ("note", "Blue cover"),
            ("contact_email", "buyer@example.com"),
            ("contact_handle", "https://x.com/satoshi_fan"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(sub1.status(), 303);
    let loc1 = sub1
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let j1: serde_json::Value = client
        .get(format!("{base}{loc1}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j1["auto_return"], false);
    assert_eq!(j1["retry_url"], "/pay/zine");
    assert_eq!(j1["item_label"], "Signed Zine × 2");
    assert_eq!(j1["is_store_order"], true);
    assert_eq!(j1["has_contact"], true);
    let ssr1 = client
        .get(format!("{base}{loc1}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(ssr1.contains("Signed Zine × 2"), "{ssr1}");
    assert!(ssr1.contains("auto-deleted after 90 days"), "{ssr1}");
    assert!(ssr1.contains("href=\"/pay/zine\""), "{ssr1}");

    // 4. Custom return_url item sets auto_return: true while keeping retry_url: /pay/poster.
    let sub2 = client
        .post(format!("{base}/pay/poster"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("note", "")])
        .send()
        .await
        .unwrap();
    assert_eq!(sub2.status(), 303);
    let loc2 = sub2
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let j2: serde_json::Value = client
        .get(format!("{base}{loc2}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j2["auto_return"], true);
    assert_eq!(j2["return_url"], "https://example.org/thanks");
    assert_eq!(j2["retry_url"], "/pay/poster");
    assert_eq!(j2["item_label"], "Poster");
    assert_eq!(j2["has_contact"], false);

    // 5. Paused storefront /pay shows clear paused notice banner.
    state
        .db
        .call(|c| easy_bitcoin_payments::shopkey::set_paused(c, true))
        .await
        .unwrap();
    let paused_dir = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(paused_dir.status(), 200);
    let paused_dir_html = paused_dir.text().await.unwrap();
    assert!(
        paused_dir_html.contains("Payments are paused right now."),
        "{paused_dir_html}"
    );
    state
        .db
        .call(|c| easy_bitcoin_payments::shopkey::set_paused(c, false))
        .await
        .unwrap();
}

#[tokio::test]
async fn rich_pay_pages_audit_regressions() {
    let (base, state, store_id, _key) = serve().await;
    let (cookie, csrf) = owner_session(&base, &state).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let enable = client
        .post(format!("{base}/api/v1/admin/pay-links/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(enable.status(), 200);

    // 1. Presets-only Store item with require_contact: radio selection stays sticky across 400.
    let created: serde_json::Value = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "kind": "store",
            "slug": "supporter-pack",
            "title": "Supporter Pack",
            "currency": "SATS",
            "presets": ["5000", "10000"],
            "allow_custom": false,
            "require_contact": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let link_id = created["id"].as_str().unwrap().to_string();

    // Explicit PATCH kind="simple" while require_contact=true must be refused (no split-brain).
    let split = client
        .patch(format!("{base}/api/v1/admin/pay-links/{link_id}"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "kind": "simple" }))
        .send()
        .await
        .unwrap();
    assert_eq!(split.status(), 400);

    // GET /pay/supporter-pack renders selectable radio pills (not instant submit buttons).
    let get_page = client
        .get(format!("{base}/pay/supporter-pack"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        get_page.contains("<input type=\"radio\" name=\"preset\" value=\"10000\">"),
        "{get_page}"
    );
    assert!(!get_page.contains("class=\"sr-only\""), "{get_page}");

    // Bad contact preserves checked radio preset="10000".
    let bad_sub = client
        .post(format!("{base}/pay/supporter-pack"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("preset", "10000"), ("contact_email", "bad-email")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sub.status(), 400);
    let bad_body = bad_sub.text().await.unwrap();
    assert!(
        bad_body.contains("<input type=\"radio\" name=\"preset\" value=\"10000\" checked>"),
        "{bad_body}"
    );

    // Valid submit succeeds and records pay_link_had_contact=true.
    let ok_sub = client
        .post(format!("{base}/pay/supporter-pack"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("preset", "10000"), ("contact_email", "buyer@example.com")])
        .send()
        .await
        .unwrap();
    assert_eq!(ok_sub.status(), 303);
    let loc = ok_sub
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let inv_id = loc.strip_prefix("/i/").unwrap().to_string();

    // 2. Clearing buyer contact must keep checkout has_contact=true (footer never rewrites history).
    let clr = client
        .delete(format!("{base}/api/v1/admin/invoices/{inv_id}/contact"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(clr.status(), 200);

    let inv_json: serde_json::Value = client
        .get(format!("{base}/i/{inv_id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inv_json["has_contact"], true);
    assert_eq!(inv_json["is_store_order"], true);
    assert_eq!(inv_json["payable"], true);

    let ssr_after_clr = client
        .get(format!("{base}/i/{inv_id}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        ssr_after_clr.contains("auto-deleted after 90 days"),
        "{ssr_after_clr}"
    );

    // 3. Mark invoice paid and verify Store receipt confirms fulfillment without PII.
    let inv_id_for_pay = inv_id.clone();
    state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 10000, paid_at = ?1 WHERE id = ?2",
                rusqlite::params![easy_bitcoin_payments::util::now_unix(), inv_id_for_pay],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let paid_json: serde_json::Value = client
        .get(format!("{base}/i/{inv_id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(paid_json["payable"], false);
    let rcpt_path = paid_json["receipt_url"].as_str().unwrap().to_string();
    let rcpt_html = client
        .get(format!("{base}{rcpt_path}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(rcpt_html.contains("Order received."), "{rcpt_html}");
    assert!(
        rcpt_html.contains("seller has been notified to fulfill your order"),
        "{rcpt_html}"
    );
    assert!(!rcpt_html.contains("buyer@example.com"), "{rcpt_html}");

    // 4. Part-paid expired checkout SSR shows warning + reference and omits "to try again".
    let part_inv_id = "inv_part_exp_audit".to_string();
    let part_inv_for_db = part_inv_id.clone();
    let store_id_for_db = store_id.clone();
    state
        .db
        .call(move |c| {
            let now = easy_bitcoin_payments::util::now_unix();
            c.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address, expires_at, created_at, source, metadata_json)
                 VALUES (?1, ?2, 'expired', 10000, 4000, 'tark1partexp', '', ?3, ?4, 'pay_link', ?5)",
                rusqlite::params![
                    part_inv_for_db,
                    store_id_for_db,
                    now - 600,
                    now - 1500,
                    r#"{"pay_link_slug":"supporter-pack","pay_link_title":"Supporter Pack","pay_link_track_order":true}"#
                ],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let part_ssr = client
        .get(format!("{base}/i/{part_inv_id}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        part_ssr.contains("Part of your payment (4,000 sats of 10,000 sats) arrived"),
        "{part_ssr}"
    );
    assert!(part_ssr.contains(&part_inv_id), "{part_ssr}");
    assert!(!part_ssr.contains("to try again"), "{part_ssr}");
}
