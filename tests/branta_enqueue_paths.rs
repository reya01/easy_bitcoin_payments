//! Route-level regression tests for the Branta "after every invoice creation"
//! requirement: every production invoice path must enqueue the expected
//! destinations, and Pay Pages must respect their opt-in switch.

use std::sync::Arc;

use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use easy_bitcoin_payments::branta as br;
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::invoice;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::routes::{router, AppState};
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::wallet::{
    AspStatus, LightningInvoice, ReceiveAddresses, WalletAdapter, WalletError, WalletHealth,
    WalletPayment,
};
use easy_bitcoin_payments::webhook::WebhookEmitter;

// Valid signet BOLT11s made for tests (bech32, zero signature), one already
// expired and one valid far into the future.
const OLD_BOLT11: &str = "lntbs10u1pj48ugqxqrrssqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqdyl7az";
const FUTURE_BOLT11: &str = "lntbs10u1pmnt9qqxqrrssqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqgqae50";

struct LnWallet;

impl WalletAdapter for LnWallet {
    fn receive_addresses(&self, invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
        let suffix: String = invoice_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        let mut ark_address = format!("ark1qstub{suffix}");
        while ark_address.len() < 42 {
            ark_address.push('0');
        }
        Ok(ReceiveAddresses { ark_address })
    }

    fn balance_sats(&self) -> Result<i64, WalletError> {
        Ok(0)
    }

    fn poll_payments(&self, _since: i64) -> Result<Vec<WalletPayment>, WalletError> {
        Ok(Vec::new())
    }

    fn health(&self) -> WalletHealth {
        WalletHealth {
            reachable: true,
            balance_sats: Some(0),
            asp: AspStatus::Unknown,
            detail: "test wallet".into(),
        }
    }

    fn lightning_invoice(
        &self,
        _amount_sats: i64,
        _description: &str,
        _expiry_secs: i64,
    ) -> Result<LightningInvoice, WalletError> {
        Ok(LightningInvoice {
            bolt11: FUTURE_BOLT11.to_string(),
            identifier: Some("rec_test".into()),
        })
    }
}

async fn fee_server() -> String {
    let app = Router::new().route(
        "/fees/lightning/receive",
        get(|| async { Json(json!({"fee_sat": 1})) }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    base
}

async fn serve() -> (String, AppState, String, String) {
    let fee_url = fee_server().await;
    let config = Arc::new(Config {
        public_base_url: "http://localhost:8080".into(),
        barkd_url: fee_url,
        barkd_token: Some("test-token".into()),
        ..Config::default()
    });
    let db = Db::open(":memory:").unwrap();
    let (shop, api_key, _) = db
        .call(|conn| store::create(conn, "Branta Shop", None))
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
        wallet: Arc::new(LnWallet),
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

async fn branta_rows(
    state: &AppState,
    invoice_id: &str,
) -> Vec<(String, Option<String>, Option<String>, String)> {
    let id = invoice_id.to_string();
    state
        .db
        .call(move |c| {
            let mut stmt = c.prepare(
                "SELECT source, ark_address, bolt11, status
                 FROM branta_outbox WHERE invoice_id = ?1 ORDER BY id",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn branta_enqueues_every_invoice_creation_path() {
    let (base, state, _store_id, api_key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;
    state
        .db
        .call(|c| br::save_settings(c, true, Some("branta_test_key"), false, 500))
        .await
        .unwrap();

    // 1. Shop/API invoice (POST /api/v1/invoices): Ark + BOLT11 are queued.
    let res = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&api_key)
        .json(&json!({"order_id": "branta-shop", "sats": 5000}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let shop: Value = res.json().await.unwrap();
    let shop_id = shop["id"].as_str().unwrap();
    let rows = branta_rows(&state, shop_id).await;
    assert_eq!(rows.len(), 1, "shop invoice must enqueue one outbox row");
    assert_eq!(rows[0].0, "shop");
    assert_eq!(rows[0].1.as_deref(), shop["ark_address"].as_str());
    assert_eq!(rows[0].2.as_deref(), shop["lightning_invoice"].as_str());
    assert_eq!(rows[0].3, "pending");

    // 2. Invoices tab invoice (POST /api/v1/admin/invoices): Ark + BOLT11.
    let enable = client
        .post(format!("{base}/api/v1/admin/invoices/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(enable.status(), 200);
    let res = client
        .post(format!("{base}/api/v1/admin/invoices"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({"sats": 2500}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let manual: Value = res.json().await.unwrap();
    let manual_id = manual["id"].as_str().unwrap().to_string();
    let rows = branta_rows(&state, &manual_id).await;
    assert_eq!(rows.len(), 1, "manual invoice must enqueue one outbox row");
    assert_eq!(rows[0].0, "invoice");
    assert_eq!(rows[0].1.as_deref(), manual["ark_address"].as_str());
    assert_eq!(rows[0].2.as_deref(), manual["lightning_invoice"].as_str());

    // 3. Fresh Lightning invoice for a manual invoice: only the new BOLT11 is
    // queued (the Ark address was already registered at creation).
    let manual_for_update = manual_id.clone();
    state
        .db
        .call(move |c| {
            invoice::set_lightning_invoice(c, &manual_for_update, OLD_BOLT11, None)?;
            Ok(())
        })
        .await
        .unwrap();
    let res = client
        .post(format!(
            "{base}/api/v1/admin/invoices/{manual_id}/lightning"
        ))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let fresh: Value = res.json().await.unwrap();
    assert_eq!(fresh["lightning_invoice"], FUTURE_BOLT11);
    let rows = branta_rows(&state, &manual_id).await;
    assert_eq!(rows.len(), 2, "fresh Lightning adds a second outbox row");
    assert_eq!(rows[1].0, "invoice");
    assert_eq!(rows[1].1, None, "no Ark address on the fresh-Lightning row");
    assert_eq!(rows[1].2.as_deref(), Some(FUTURE_BOLT11));

    // 4. Pay Pages: off by default (no row), then on (queues Ark + BOLT11).
    let enable = client
        .post(format!("{base}/api/v1/admin/pay-links/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(enable.status(), 200);
    let created = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "slug": "branta-page",
            "title": "Branta Page",
            "currency": "SATS",
            "fixed_amount": "5000",
            "allow_custom": false,
            "allow_note": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);

    let submit = || {
        client
            .post(format!("{base}/pay/branta-page"))
            .header("host", "localhost")
            .header("sec-fetch-site", "same-origin")
            .header("origin", "null")
            .form(&[("amount", "5000")])
            .send()
    };
    let res = submit().await.unwrap();
    assert_eq!(res.status(), 303);
    let loc = res.headers()["location"].to_str().unwrap().to_string();
    let page_id = loc.trim_start_matches("/i/").to_string();
    assert!(
        branta_rows(&state, &page_id).await.is_empty(),
        "Pay Page invoices must not enqueue while the Pay Pages opt-in is off"
    );

    state
        .db
        .call(|c| br::save_settings(c, true, None, true, 500))
        .await
        .unwrap();
    let res = submit().await.unwrap();
    assert_eq!(res.status(), 303);
    let loc = res.headers()["location"].to_str().unwrap().to_string();
    let page_id = loc.trim_start_matches("/i/").to_string();
    let rows = branta_rows(&state, &page_id).await;
    assert_eq!(rows.len(), 1, "opted-in Pay Page must enqueue one row");
    assert_eq!(rows[0].0, "pay_page");
    assert!(rows[0].1.is_some());
    assert!(rows[0].2.is_some());
}
