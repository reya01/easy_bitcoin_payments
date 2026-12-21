//! End-to-end Rust integration tests for the opt-in Branta Guardrail v2 worker.
//!
//! Spins up a real local mock Branta HTTP server on 127.0.0.1:0 and drives
//! `easy_bitcoin_payments::branta` directly to prove:
//!   1. Disabled = zero outbound HTTP calls.
//!   2. Enabled + valid key = registers derived-key encrypted Ark + BOLT11
//!      destinations with zero PII and optional HMAC headers.
//!   3. Monthly safety cap halts further outbound HTTP calls.
//!   4. HTTP 401/403 records `key_error` and halts retries immediately.
//!   5. `branta::status` never exposes the raw API key.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::Router;
use serde_json::Value;

use easy_bitcoin_payments::branta;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::util::now_unix;

#[derive(Clone)]
struct CapturedRequest {
    auth: String,
    sdk: String,
    body: String,
    sig: Option<String>,
}

#[derive(Clone, Default)]
struct MockState {
    mode: Arc<Mutex<MockMode>>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
}

#[derive(Clone, Copy, Default)]
enum MockMode {
    #[default]
    Ok,
    Unauthorized,
}

async fn mock_health(State(st): State<MockState>, headers: HeaderMap) -> StatusCode {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match *st.mode.lock().unwrap() {
        MockMode::Ok if auth == "Bearer branta_test_key_9876" => StatusCode::OK,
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
    st.requests.lock().unwrap().push(CapturedRequest {
        auth,
        sdk,
        body: body.clone(),
        sig,
    });

    match *st.mode.lock().unwrap() {
        MockMode::Ok => (StatusCode::OK, body),
        MockMode::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized".into()),
    }
}

async fn start_mock_branta() -> (String, MockState) {
    let state = MockState::default();
    let app = Router::new()
        .route("/v2/api-keys/health-check", get(mock_health))
        .route("/v2/payments", post(mock_post_payment))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), state)
}

#[tokio::test]
async fn branta_worker_respects_disabled_encrypts_rails_enforces_cap_and_halts_on_401() {
    let (base_url, mock) = start_mock_branta().await;
    let db = Db::open(":memory:").unwrap();
    let client = reqwest::Client::new();

    // 1. Health check validates good vs bad keys.
    assert_eq!(
        branta::check_api_key(&base_url, "branta_test_key_9876").await,
        branta::KeyCheck::Valid
    );
    assert_eq!(
        branta::check_api_key(&base_url, "wrong_key").await,
        branta::KeyCheck::Invalid
    );

    // 2. Disabled by default: worker makes zero outbound HTTP calls.
    let sent = branta::process_once(&db, &client, &base_url, None)
        .await
        .unwrap();
    assert_eq!(sent, 0);
    assert!(mock.requests.lock().unwrap().is_empty());

    // 3. Enable with cap = 1 and enqueue two shop invoices.
    db.call(|c| branta::save_settings(c, true, Some("branta_test_key_9876"), false, 1))
        .await
        .unwrap();

    let ark1 = "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq1111";
    let ln1 = "lnbc100n1ptestinvoice1111111111111111";
    let ark2 = "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq2222";
    let exp = now_unix() + 900;

    db.call(move |c| {
        assert!(branta::enqueue_for_invoice(
            c,
            "inv_1",
            "shop",
            Some(ark1),
            Some(ln1),
            900,
            exp
        )?);
        assert!(branta::enqueue_for_invoice(
            c,
            "inv_2",
            "shop",
            Some(ark2),
            None,
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();

    // Run worker once with optional HMAC secret: inv_1 registers, inv_2 hits cap = 1.
    let sent = branta::process_once(&db, &client, &base_url, Some("hmac_test_secret"))
        .await
        .unwrap();
    assert_eq!(sent, 1);

    {
        let reqs = mock.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        assert_eq!(req.auth, "Bearer branta_test_key_9876");
        assert!(req.sdk.starts_with("ebp/"));
        assert!(req.sig.as_deref().is_some_and(|s| s.len() == 64));
        // Plaintext Ark address and BOLT11 must never appear in the wire body.
        assert!(!req.body.contains(ark1));
        assert!(!req.body.contains(ln1));
        let v: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(v["ttl"], 900);
        let dests = v["destinations"].as_array().unwrap();
        assert_eq!(dests.len(), 2);
        assert_eq!(dests[0]["type"], "ark_address");
        assert_eq!(dests[0]["primary"], true);
        assert_eq!(dests[0]["zk"], true);
        assert_eq!(dests[1]["type"], "bolt11");
        assert_eq!(dests[1]["primary"], false);
        assert_eq!(dests[1]["zk"], true);
        // Zero PII fields.
        assert!(v.get("description").is_none());
        assert!(v.get("metadata").is_none());
    }

    let st = db.call(|c| branta::status(c)).await.unwrap();
    assert_eq!(st.used_this_month, 1);
    assert_eq!(st.monthly_cap, 1);
    assert_eq!(st.key_masked.as_deref(), Some("••••••••9876"));
    let st_json = serde_json::to_string(&st).unwrap();
    assert!(!st_json.contains("branta_test_key_9876"));

    // 4. Raise cap, switch mock to 401, enqueue inv_3 + inv_4: first 401 halts batch.
    db.call(|c| branta::save_settings(c, true, None, false, 10))
        .await
        .unwrap();
    *mock.mode.lock().unwrap() = MockMode::Unauthorized;
    mock.requests.lock().unwrap().clear();

    db.call(move |c| {
        assert!(branta::enqueue_for_invoice(
            c,
            "inv_3",
            "invoice",
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq3333"),
            None,
            900,
            exp
        )?);
        assert!(branta::enqueue_for_invoice(
            c,
            "inv_4",
            "invoice",
            Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq4444"),
            None,
            900,
            exp
        )?);
        Ok(())
    })
    .await
    .unwrap();

    let sent = branta::process_once(&db, &client, &base_url, None)
        .await
        .unwrap();
    assert_eq!(sent, 0);
    // Stopped after the first 401 — inv_4 was NOT attempted.
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    let st = db.call(|c| branta::status(c)).await.unwrap();
    assert!(st.key_error.as_deref().is_some_and(|e| e.contains("401")));
}
