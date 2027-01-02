//! End-to-end Rust integration tests for the opt-in Branta Guardrail v2 worker.
//!
//! Spins up a local mock Branta HTTP server on the SDK's Localhost environment
//! (`http://localhost:3000`) and drives `easy_bitcoin_payments::branta`
//! through the official `branta` SDK to prove:
//!   1. Disabled = zero outbound HTTP calls.
//!   2. The monthly cap counts billable destinations, not outbox rows
//!      (a row with Ark + BOLT11 costs two registrations).
//!   3. Enabled + valid key = registers both destinations with the SDK with
//!      zero PII and optional HMAC headers.
//!   4. Monthly safety cap halts further outbound HTTP calls.
//!   5. An ambiguous HTTP 500 is marked failed and is NOT retried (no duplicate billing).
//!   6. HTTP 401/403 records `key_error` and halts retries immediately.
//!   7. `branta::status` never exposes the raw API key.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::Router;
use branta::BrantaEnvironment;
use serde_json::Value;

use easy_bitcoin_payments::branta as br;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::util::now_unix;

#[derive(Clone)]
struct CapturedRequest {
    auth: String,
    sdk: String,
    body: String,
    sig: Option<String>,
}

type PostHook = Arc<dyn Fn(usize) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Clone, Default)]
struct MockState {
    mode: Arc<Mutex<MockMode>>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    on_post: Arc<Mutex<Option<PostHook>>>,
}

#[derive(Clone, Copy, Default)]
enum MockMode {
    #[default]
    Ok,
    Unauthorized,
    ServerError,
    RateLimited,
    BadRequest,
}

async fn mock_health(State(st): State<MockState>, headers: HeaderMap) -> StatusCode {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match *st.mode.lock().unwrap() {
        MockMode::Ok if auth == "Bearer branta_test_key_9876" => StatusCode::OK,
        MockMode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        MockMode::ServerError => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::UNAUTHORIZED,
    }
}

async fn mock_post_payment(
    State(st): State<MockState>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, String) {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let sdk = headers
        .get("x-branta-sdk")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let sig = headers
        .get("x-hmac-signature")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let count = {
        let mut reqs = st.requests.lock().unwrap();
        reqs.push(CapturedRequest {
            auth,
            sdk,
            body: body.clone(),
            sig,
        });
        reqs.len()
    };
    let hook = st.on_post.lock().unwrap().clone();
    if let Some(cb) = hook {
        cb(count).await;
    }

    match *st.mode.lock().unwrap() {
        MockMode::Ok => (StatusCode::CREATED, body),
        MockMode::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized".into()),
        MockMode::ServerError => (StatusCode::INTERNAL_SERVER_ERROR, "server error".into()),
        MockMode::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "rate limited".into()),
        MockMode::BadRequest => (StatusCode::BAD_REQUEST, "bad request".into()),
    }
}

/// The Branta SDK's Localhost environment is fixed at `http://localhost:3000`.
async fn start_mock_branta() -> MockState {
    let state = MockState::default();
    let app = Router::new()
        .route("/v2/api-keys/health-check", get(mock_health))
        .route("/v2/payments", post(mock_post_payment))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .expect("bind local mock Branta server on 127.0.0.1:3000");
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    state
}

#[tokio::test]
async fn branta_worker_uses_sdk_counts_destinations_enforces_cap_and_halts_on_401() {
    let mock = start_mock_branta().await;
    let db = Db::open(":memory:").unwrap();
    let env = BrantaEnvironment::Localhost;

    // 1. Health check validates good vs bad keys, and treats 429/5xx as Unreachable.
    assert_eq!(
        br::check_api_key(env, "branta_test_key_9876").await,
        br::KeyCheck::Valid
    );
    assert_eq!(
        br::check_api_key(env, "wrong_key").await,
        br::KeyCheck::Invalid
    );
    *mock.mode.lock().unwrap() = MockMode::RateLimited;
    assert!(
        matches!(
            br::check_api_key(env, "branta_test_key_9876").await,
            br::KeyCheck::Unreachable(_)
        ),
        "HTTP 429 during key check must report Unreachable, not Invalid"
    );
    *mock.mode.lock().unwrap() = MockMode::ServerError;
    assert!(
        matches!(
            br::check_api_key(env, "branta_test_key_9876").await,
            br::KeyCheck::Unreachable(_)
        ),
        "HTTP 500 during key check must report Unreachable, not Invalid"
    );
    *mock.mode.lock().unwrap() = MockMode::Ok;

    // 2. Disabled by default: worker makes zero outbound HTTP calls.
    let sent = br::process_once(&db, env, None).await.unwrap();
    assert_eq!(sent, 0);
    assert!(mock.requests.lock().unwrap().is_empty());

    let exp = now_unix() + 900;

    // 3. Cap counts billable destinations: cap=1 cannot register a 2-destination row.
    db.call(|c| br::save_settings(c, true, Some("branta_test_key_9876"), false, 1))
        .await
        .unwrap();
    db.call(move |c| {
        assert!(br::enqueue_for_invoice(
            c,
            "inv_cap",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq0000"),
            Some("lnbc100n1ptestinvoice0000000000000000"),
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();
    let sent = br::process_once(&db, env, None).await.unwrap();
    assert_eq!(
        sent, 0,
        "cap=1 must skip a row that would make 2 billable calls"
    );
    assert!(mock.requests.lock().unwrap().is_empty());
    let skipped: String = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_cap'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(skipped, "skipped_cap");

    // 4. Cap=2: inv_1 (Ark + BOLT11) registers as 2 billable destinations;
    // inv_2 (one destination) is skipped, and usage reports 2.
    db.call(|c| br::save_settings(c, true, None, false, 2))
        .await
        .unwrap();
    let ark1 = "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq1111";
    let ln1 = "lnbc100n1ptestinvoice1111111111111111";
    let ark2 = "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2222";
    db.call(move |c| {
        assert!(br::enqueue_for_invoice(
            c,
            "inv_1",
            "shop",
            25_000,
            Some(ark1),
            Some(ln1),
            900,
            exp
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_2",
            "shop",
            25_000,
            Some(ark2),
            None,
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();

    let sent = br::process_once(&db, env, Some("hmac_test_secret"))
        .await
        .unwrap();
    assert_eq!(sent, 1);

    {
        let reqs = mock.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        assert_eq!(req.auth, "Bearer branta_test_key_9876");
        assert!(req.sdk.starts_with("rust/"));
        assert!(req.sig.as_deref().is_some_and(|s| s.len() == 64));
        // Plaintext Ark address and BOLT11 must never appear in the wire body.
        assert!(!req.body.contains(ark1));
        assert!(!req.body.contains(ln1));
        let v: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(v["ttl"], 900);
        let dests = v["destinations"].as_array().unwrap();
        assert_eq!(dests.len(), 2);
        assert_eq!(dests[0]["type"], "ark_address");
        assert_eq!(dests[0]["zk"], true);
        assert!(dests[0]["zk_id"].is_string());
        assert_eq!(dests[1]["type"], "bolt11");
        assert_eq!(dests[1]["zk"], true);
        // Zero PII fields.
        assert!(v.get("description").is_none());
        assert!(v.get("metadata").is_none());
    }

    let st = db.call(|c| br::status(c)).await.unwrap();
    assert_eq!(
        st.used_this_month, 2,
        "Ark + BOLT11 count as two billable calls"
    );
    assert_eq!(st.monthly_cap, 2);
    assert_eq!(st.key_masked.as_deref(), Some("••••••••9876"));
    let st_json = serde_json::to_string(&st).unwrap();
    assert!(!st_json.contains("branta_test_key_9876"));
    let second: String = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_2'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(second, "skipped_cap");

    // 4b. Open underpaid invoice allows lazy Ark registration, skips pending BOLT11
    // (Lightning is hidden on underpaid top-ups), and paid invoice is skipped_closed.
    db.call(|c| br::save_settings(c, true, None, false, 10))
        .await
        .unwrap();
    mock.requests.lock().unwrap().clear();
    let now = now_unix();
    db.call(move |c| {
        let (shop, _, _) = easy_bitcoin_payments::store::create(c, "Underpaid Shop", None)?;
        c.execute(
            "INSERT INTO invoices (
                id, store_id, status, amount_sats, paid_sats, ark_address,
                onchain_address, created_at, expires_at, source, metadata_json
            ) VALUES ('inv_underpaid', ?1, 'underpaid', 20000, 10000,
                      'ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq7777', '', ?2, ?3, 'shop', '{}')",
            rusqlite::params![shop.id, now, exp],
        )?;
        c.execute(
            "INSERT INTO invoices (
                id, store_id, status, amount_sats, paid_sats, ark_address,
                onchain_address, created_at, expires_at, source, metadata_json
            ) VALUES ('inv_paid', ?1, 'paid', 20000, 20000,
                      'ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq8888', '', ?2, ?3, 'shop', '{}')",
            rusqlite::params![shop.id, now, exp],
        )?;
        assert!(br::enqueue_for_invoice(
            c,
            "inv_underpaid",
            "shop",
            20_000,
            None,
            Some("lnbc100n1ptestunderpaidbolt110000000"),
            900,
            exp
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_underpaid",
            "shop",
            20_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq7777"),
            None,
            900,
            exp
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_paid",
            "shop",
            20_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq8888"),
            None,
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();
    let sent = br::process_once(&db, env, None).await.unwrap();
    assert_eq!(
        sent, 1,
        "underpaid invoice Ark top-up must register while pending BOLT11 is skipped"
    );
    let (up_ark_st, up_ln_st, paid_st): (String, String, String) = db
        .call(|c| {
            let ua: String = c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_underpaid' AND ark_address IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            let ul: String = c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_underpaid' AND bolt11 IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            let p: String = c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_paid'",
                [],
                |r| r.get(0),
            )?;
            Ok((ua, ul, p))
        })
        .await
        .unwrap();
    assert_eq!(up_ark_st, "registered");
    assert_eq!(up_ln_st, "skipped_closed");
    assert_eq!(paid_st, "skipped_closed");

    // 5. An ambiguous server error is not retried: one POST, row failed,
    // running the worker again sends nothing.
    db.call(|c| br::save_settings(c, true, None, false, 10))
        .await
        .unwrap();
    *mock.mode.lock().unwrap() = MockMode::ServerError;
    mock.requests.lock().unwrap().clear();
    db.call(move |c| {
        assert!(br::enqueue_for_invoice(
            c,
            "inv_500",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq5555"),
            None,
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();
    let sent = br::process_once(&db, env, None).await.unwrap();
    assert_eq!(sent, 0);
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    let st_500 = db.call(|c| br::status(c)).await.unwrap();
    assert_eq!(st_500.failed_count, 1);
    let err_500: Option<String> = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT last_error FROM branta_outbox WHERE invoice_id = 'inv_500'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        err_500
            .as_deref()
            .unwrap_or("")
            .contains("Branta returned HTTP 500; not retried to avoid a duplicate registration"),
        "expected 5xx non-retry error phrasing, got {err_500:?}"
    );
    let sent = br::process_once(&db, env, None).await.unwrap();
    assert_eq!(sent, 0);
    assert_eq!(
        mock.requests.lock().unwrap().len(),
        1,
        "HTTP 500 must not be retried automatically"
    );

    // 6. Switch mock to 401, enqueue inv_3 + inv_4: first 401 halts batch.
    *mock.mode.lock().unwrap() = MockMode::Unauthorized;
    mock.requests.lock().unwrap().clear();

    db.call(move |c| {
        assert!(br::enqueue_for_invoice(
            c,
            "inv_3",
            "invoice",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq3333"),
            None,
            900,
            exp
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_4",
            "invoice",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq4444"),
            None,
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();

    let sent = br::process_once(&db, env, None).await.unwrap();
    assert_eq!(sent, 0);
    // Stopped after the first 401 — inv_4 was NOT attempted.
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    let st = db.call(|c| br::status(c)).await.unwrap();
    assert!(st.key_error.as_deref().is_some_and(|e| e.contains("401")));

    // 7. A local DB failure after a successful POST must not cause a second
    // POST/charge: the row was claimed as `sending` before the request and is
    // never auto-retried, even if recording the success fails.
    db.call(|c| br::save_settings(c, true, None, false, 10))
        .await
        .unwrap(); // clears key_error
    *mock.mode.lock().unwrap() = MockMode::Ok;
    mock.requests.lock().unwrap().clear();
    // Discard inv_4, which the 401 halt left pending and never sent.
    db.call(|c| {
        c.execute_batch(
            "UPDATE branta_outbox SET status = 'skipped_test' WHERE status = 'pending';
             CREATE TRIGGER fail_registered
             BEFORE UPDATE OF status ON branta_outbox
             WHEN NEW.status = 'registered'
             BEGIN SELECT RAISE(ABORT, 'simulated DB failure'); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    db.call(move |c| {
        assert!(br::enqueue_for_invoice(
            c,
            "inv_db_failure",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq6666"),
            None,
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();
    let used_before = db
        .call(|c| br::used_this_month(c, now_unix()))
        .await
        .unwrap();
    let err = br::process_once(&db, env, None).await;
    assert!(err.is_err(), "the failed local update must be reported");
    assert_eq!(
        mock.requests.lock().unwrap().len(),
        1,
        "successful POST must happen exactly once"
    );
    let claim_status: String = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_db_failure'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        claim_status, "sending",
        "ambiguous post-send row stays claimed, never back to pending"
    );
    let used_after = db
        .call(|c| br::used_this_month(c, now_unix()))
        .await
        .unwrap();
    assert_eq!(
        used_after,
        used_before + 1,
        "an ambiguous sending row still counts toward the monthly safety cap"
    );
    // Another worker tick must not pick it up again.
    assert_eq!(br::process_once(&db, env, None).await.unwrap(), 0);
    assert_eq!(
        mock.requests.lock().unwrap().len(),
        1,
        "the claimed row must never be re-posted automatically"
    );

    // 8. Turning off Pay Page Branta skips already-queued `pay_page` rows as
    //    `skipped_disabled` (still sending `shop` rows), and underpaid invoices
    //    whose 15-minute top-up window already closed skip Ark-only rows as
    //    `skipped_closed` while open top-up windows still register.
    let db2 = Db::open(":memory:").unwrap();
    *mock.mode.lock().unwrap() = MockMode::Ok;
    mock.requests.lock().unwrap().clear();
    let now2 = now_unix();
    let exp2 = now2 + 900;
    db2.call(move |c| {
        br::save_settings(c, true, Some("branta_test_key_9876"), true, 20)?;
        let (shop, _, _) = easy_bitcoin_payments::store::create(c, "Branta Shop", None)?;
        // Enqueue a pay_page row and a shop row while pay_pages = true, then
        // turn pay_pages off before the worker ticks.
        assert!(br::enqueue_for_invoice(
            c,
            "inv_pp_queued",
            "pay_page",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq7777"),
            None,
            900,
            exp2
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_shop_queued",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq8888"),
            None,
            900,
            exp2
        )?);
        br::save_settings(c, true, None, false, 20)?;

        // Two underpaid invoices: one whose first payment was > TOPUP_WINDOW_SECS
        // ago (closed) and one whose first payment was 60s ago (still open).
        for (inv_id, ark, detected_at) in [
            (
                "inv_up_closed",
                "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq9991",
                now2 - easy_bitcoin_payments::invoice::TOPUP_WINDOW_SECS - 60,
            ),
            (
                "inv_up_open",
                "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq9992",
                now2 - 60,
            ),
        ] {
            easy_bitcoin_payments::invoice::insert(
                c,
                &easy_bitcoin_payments::invoice::NewInvoice {
                    id: inv_id.into(),
                    store_id: shop.id.clone(),
                    order_id: None,
                    amount_sats: 25_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: ark.into(),
                    expires_at: exp2,
                    confs_required: 1,
                    metadata_json: "{}".into(),
                },
            )?;
            c.execute(
                "UPDATE invoices SET status = 'underpaid', paid_sats = 10000 WHERE id = ?1",
                rusqlite::params![inv_id],
            )?;
            c.execute(
                "INSERT INTO payments (id, invoice_id, rail, amount_sats, detected_at, confirmed_at)
                 VALUES (?1, ?2, 'ark', 10000, ?3, ?3)",
                rusqlite::params![format!("pay_{inv_id}"), inv_id, detected_at],
            )?;
            assert!(br::enqueue_for_invoice(
                c,
                inv_id,
                "shop",
                25_000,
                Some(ark),
                None,
                900,
                exp2
            )?);
        }
        Ok(())
    })
    .await
    .unwrap();

    let sent2 = br::process_once(&db2, env, None).await.unwrap();
    assert_eq!(sent2, 2, "only inv_shop_queued and inv_up_open must send");
    assert_eq!(mock.requests.lock().unwrap().len(), 2);

    let statuses: Vec<(String, String)> = db2
        .call(|c| {
            let mut stmt =
                c.prepare("SELECT invoice_id, status FROM branta_outbox ORDER BY invoice_id ASC")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert_eq!(
        statuses,
        vec![
            ("inv_pp_queued".to_string(), "skipped_disabled".to_string()),
            ("inv_shop_queued".to_string(), "registered".to_string()),
            ("inv_up_closed".to_string(), "skipped_closed".to_string()),
            ("inv_up_open".to_string(), "registered".to_string()),
        ]
    );

    // 9. With pay_pages = true, a pay_page row registers cleanly; mid-batch Gate 2
    //    re-checks stop rows whose pay_pages opt-in was turned off, status changed,
    //    expired, or whose invoice became underpaid (BOLT11 immediately, Ark once
    //    the 15-minute top-up window closes).
    let db3 = Db::open(":memory:").unwrap();
    *mock.mode.lock().unwrap() = MockMode::Ok;
    mock.requests.lock().unwrap().clear();
    let now3 = now_unix();
    let exp3 = now3 + 900;
    db3.call(move |c| {
        br::save_settings(c, true, Some("branta_test_key_9876"), true, 50)?;
        let (shop, _, _) = easy_bitcoin_payments::store::create(c, "MidBatch Shop", None)?;
        for (inv_id, ark) in [
            ("inv_mb_1_pp_ok", "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2201"),
            ("inv_mb_2_pp_off", "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2202"),
            ("inv_mb_3_status", "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2203"),
            ("inv_mb_4_expired", "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2204"),
            ("inv_mb_5_up_ln", "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2205"),
            ("inv_mb_6_up_ark", "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2206"),
        ] {
            easy_bitcoin_payments::invoice::insert(
                c,
                &easy_bitcoin_payments::invoice::NewInvoice {
                    id: inv_id.into(),
                    store_id: shop.id.clone(),
                    order_id: None,
                    amount_sats: 25_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: ark.into(),
                    expires_at: exp3,
                    confs_required: 1,
                    metadata_json: "{}".into(),
                },
            )?;
        }
        assert!(br::enqueue_for_invoice(
            c,
            "inv_mb_1_pp_ok",
            "pay_page",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2201"),
            None,
            900,
            exp3
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_mb_2_pp_off",
            "pay_page",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2202"),
            None,
            900,
            exp3
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_mb_3_status",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2203"),
            None,
            900,
            exp3
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_mb_4_expired",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2204"),
            None,
            900,
            exp3
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_mb_5_up_ln",
            "shop",
            25_000,
            None,
            Some("lnbc100n1ptestmidbatch000000000000000"),
            900,
            exp3
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_mb_6_up_ark",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2206"),
            None,
            900,
            exp3
        )?);
        Ok(())
    })
    .await
    .unwrap();

    // Mutate DB state right after row 1 (`inv_mb_1_pp_ok`) is posted so rows 2..6
    // all exercise Gate 2 inside the same `process_once` batch!
    let db3_hook = db3.clone();
    *mock.on_post.lock().unwrap() = Some(Arc::new(move |n| {
        let db_inner = db3_hook.clone();
        Box::pin(async move {
            if n == 1 {
                let now_h = now_unix();
                db_inner
                    .call(move |c| {
                        // Row 2: turn off pay_pages mid-batch -> skipped_disabled.
                        br::save_settings(c, true, None, false, 50)?;
                        // Row 3: outbox status no longer pending (still unexpired) -> skipped.
                        c.execute(
                            "UPDATE branta_outbox SET status = 'manual_skip' WHERE invoice_id = 'inv_mb_3_status'",
                            [],
                        )?;
                        // Row 4: outbox expires mid-batch (still pending) -> skipped.
                        c.execute(
                            "UPDATE branta_outbox SET expires_at = ?1 WHERE invoice_id = 'inv_mb_4_expired'",
                            rusqlite::params![now_h - 10],
                        )?;
                        // Row 5: BOLT11 invoice becomes underpaid with OPEN top-up window -> skipped_closed.
                        c.execute(
                            "UPDATE invoices SET status = 'underpaid', paid_sats = 10000 WHERE id = 'inv_mb_5_up_ln'",
                            [],
                        )?;
                        c.execute(
                            "INSERT INTO payments (id, invoice_id, rail, amount_sats, detected_at, confirmed_at)
                             VALUES ('pay_mb_5', 'inv_mb_5_up_ln', 'ark', 10000, ?1, ?1)",
                            rusqlite::params![now_h - 60],
                        )?;
                        // Row 6: Ark-only invoice becomes underpaid with CLOSED top-up window -> skipped_closed.
                        c.execute(
                            "UPDATE invoices SET status = 'underpaid', paid_sats = 10000 WHERE id = 'inv_mb_6_up_ark'",
                            [],
                        )?;
                        c.execute(
                            "INSERT INTO payments (id, invoice_id, rail, amount_sats, detected_at, confirmed_at)
                             VALUES ('pay_mb_6', 'inv_mb_6_up_ark', 'ark', 10000, ?1, ?1)",
                            rusqlite::params![
                                now_h - easy_bitcoin_payments::invoice::TOPUP_WINDOW_SECS - 60
                            ],
                        )?;
                        Ok(())
                    })
                    .await
                    .unwrap();
            }
        })
    }));

    let sent3 = br::process_once(&db3, env, None).await.unwrap();
    *mock.on_post.lock().unwrap() = None;
    assert_eq!(sent3, 1, "only row 1 (inv_mb_1_pp_ok) must send");
    assert_eq!(mock.requests.lock().unwrap().len(), 1);

    let mb_statuses: Vec<(String, String)> = db3
        .call(|c| {
            let mut stmt =
                c.prepare("SELECT invoice_id, status FROM branta_outbox ORDER BY invoice_id ASC")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert_eq!(
        mb_statuses,
        vec![
            ("inv_mb_1_pp_ok".to_string(), "registered".to_string()),
            (
                "inv_mb_2_pp_off".to_string(),
                "skipped_disabled".to_string()
            ),
            ("inv_mb_3_status".to_string(), "manual_skip".to_string()),
            ("inv_mb_4_expired".to_string(), "pending".to_string()),
            ("inv_mb_5_up_ln".to_string(), "skipped_closed".to_string()),
            ("inv_mb_6_up_ark".to_string(), "skipped_closed".to_string()),
        ]
    );

    // 10. HTTP 429 retries with backoff up to MAX_ATTEMPTS (6), HTTP 400 fails
    //     without the 5xx duplicate-warning phrasing, and Gate 1/Gate 2 halt
    //     cleanly when `enabled` turns false (even with a key saved) or
    //     `branta_key_error` is set mid-batch.
    let db4 = Db::open(":memory:").unwrap();
    let now4 = now_unix();
    let exp4 = now4 + 900;
    db4.call(move |c| {
        br::save_settings(c, true, Some("branta_test_key_9876"), false, 50)?;
        assert!(br::enqueue_for_invoice(
            c,
            "inv_429",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq4290"),
            None,
            900,
            exp4
        )?);
        // Disable Branta while keeping the API key saved (and no key_error) to
        // prove Gate 1 checks `!is_enabled` independently of `key_error`.
        br::save_settings(c, false, None, false, 50)?;
        Ok(())
    })
    .await
    .unwrap();
    *mock.mode.lock().unwrap() = MockMode::RateLimited;
    mock.requests.lock().unwrap().clear();
    assert_eq!(br::process_once(&db4, env, None).await.unwrap(), 0);
    assert_eq!(
        mock.requests.lock().unwrap().len(),
        0,
        "Gate 1 must not send when disabled even if API key is still saved"
    );

    // Re-enable and hit HTTP 429 on attempt 0 -> stays pending with attempts=1 and +15s backoff.
    db4.call(|c| br::save_settings(c, true, None, false, 50))
        .await
        .unwrap();
    let before_429 = now_unix();
    assert_eq!(br::process_once(&db4, env, None).await.unwrap(), 0);
    let after_429 = now_unix();
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    let (st_429, att_429, next_429, err_429): (String, i64, i64, Option<String>) = db4
        .call(|c| {
            Ok(c.query_row(
                "SELECT status, attempts, next_attempt_at, last_error
                 FROM branta_outbox WHERE invoice_id = 'inv_429'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(st_429, "pending");
    assert_eq!(att_429, 1);
    assert!(
        next_429 >= before_429 + 15 && next_429 <= after_429 + 15,
        "expected +15s backoff, got next_attempt_at={next_429} (now in {before_429}..={after_429})"
    );
    assert_eq!(err_429.as_deref(), Some("Branta returned HTTP 429"));

    // Fast-forward to attempts = 5 (one below MAX_ATTEMPTS = 6) -> next 429 marks `failed`.
    db4.call(move |c| {
        c.execute(
            "UPDATE branta_outbox SET attempts = 5, next_attempt_at = ?1 WHERE invoice_id = 'inv_429'",
            rusqlite::params![now_unix() - 1],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(br::process_once(&db4, env, None).await.unwrap(), 0);
    let (st_exhaust, att_exhaust): (String, i64) = db4
        .call(|c| {
            Ok(c.query_row(
                "SELECT status, attempts FROM branta_outbox WHERE invoice_id = 'inv_429'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(st_exhaust, "failed");
    assert_eq!(att_exhaust, 6);

    // HTTP 400 fails immediately without the 5xx duplicate-registration message.
    *mock.mode.lock().unwrap() = MockMode::BadRequest;
    db4.call(move |c| {
        assert!(br::enqueue_for_invoice(
            c,
            "inv_400",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq4000"),
            None,
            900,
            exp4
        )?);
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(br::process_once(&db4, env, None).await.unwrap(), 0);
    let (st_400, err_400): (String, Option<String>) = db4
        .call(|c| {
            Ok(c.query_row(
                "SELECT status, last_error FROM branta_outbox WHERE invoice_id = 'inv_400'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(st_400, "failed");
    let err_400_str = err_400.unwrap_or_default();
    assert!(
        !err_400_str.is_empty(),
        "4xx failure should record last_error"
    );
    assert!(
        !err_400_str.contains("not retried to avoid a duplicate registration"),
        "4xx should not use the 5xx duplicate-registration error template: {err_400_str}"
    );

    // Gate 2 mid-batch halt: turning `enabled` off after row 1 stops row 2.
    *mock.mode.lock().unwrap() = MockMode::Ok;
    mock.requests.lock().unwrap().clear();
    db4.call(move |c| {
        assert!(br::enqueue_for_invoice(
            c,
            "inv_g2_dis_1",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq5101"),
            None,
            900,
            exp4
        )?);
        assert!(br::enqueue_for_invoice(
            c,
            "inv_g2_dis_2",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq5102"),
            None,
            900,
            exp4
        )?);
        Ok(())
    })
    .await
    .unwrap();
    let db4_hook = db4.clone();
    *mock.on_post.lock().unwrap() = Some(Arc::new(move |n| {
        let db_inner = db4_hook.clone();
        Box::pin(async move {
            if n == 1 {
                db_inner
                    .call(|c| br::save_settings(c, false, None, false, 50))
                    .await
                    .unwrap();
            }
        })
    }));
    let sent_dis = br::process_once(&db4, env, None).await.unwrap();
    *mock.on_post.lock().unwrap() = None;
    assert_eq!(
        sent_dis, 1,
        "Gate 2 must stop batch once enabled turns false"
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    let dis2_status: String = db4
        .call(|c| {
            Ok(c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_g2_dis_2'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(dis2_status, "pending");

    // Gate 2 mid-batch halt: setting `branta_key_error` while enabled stays true stops row 2.
    mock.requests.lock().unwrap().clear();
    db4.call(move |c| {
        br::save_settings(c, true, None, false, 50)?;
        assert!(br::enqueue_for_invoice(
            c,
            "inv_g2_err_2",
            "shop",
            25_000,
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq5202"),
            None,
            900,
            exp4
        )?);
        Ok(())
    })
    .await
    .unwrap();
    let db4_hook2 = db4.clone();
    *mock.on_post.lock().unwrap() = Some(Arc::new(move |n| {
        let db_inner = db4_hook2.clone();
        Box::pin(async move {
            if n == 1 {
                db_inner
                    .call(|c| {
                        easy_bitcoin_payments::settings::set(
                            c,
                            "branta_key_error",
                            "halted mid-batch",
                        )
                    })
                    .await
                    .unwrap();
            }
        })
    }));
    let sent_err = br::process_once(&db4, env, None).await.unwrap();
    *mock.on_post.lock().unwrap() = None;
    assert_eq!(
        sent_err, 1,
        "Gate 2 must stop batch once branta_key_error is set mid-batch"
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    let err2_status: String = db4
        .call(|c| {
            Ok(c.query_row(
                "SELECT status FROM branta_outbox WHERE invoice_id = 'inv_g2_err_2'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(err2_status, "pending");
}
