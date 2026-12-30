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

async fn serve_with_ln(lightning_receive_enabled: bool) -> (String, AppState, String, String) {
    let fee_url = fee_server().await;
    let config = Arc::new(Config {
        public_base_url: "http://localhost:8080".into(),
        barkd_url: fee_url,
        barkd_token: Some("test-token".into()),
        lightning_receive_enabled,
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

async fn serve() -> (String, AppState, String, String) {
    serve_with_ln(true).await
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

    // 0. Default minimum (ON at 10,000 sats): a 5,000-sat shop invoice skips
    // Branta both at creation AND when viewing the Ark QR.
    let small_res = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&api_key)
        .json(&json!({"order_id": "branta-small", "sats": 5000}))
        .send()
        .await
        .unwrap();
    assert_eq!(small_res.status(), 201);
    let small_shop: Value = small_res.json().await.unwrap();
    let small_id = small_shop["id"].as_str().unwrap();
    assert!(
        branta_rows(&state, small_id).await.is_empty(),
        "invoice below default 10,000-sat minimum must not enqueue"
    );
    let qr_small = client
        .get(format!("{base}/i/{small_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(qr_small.status(), 200);
    assert!(
        branta_rows(&state, small_id).await.is_empty(),
        "lazy Ark QR must also respect the minimum sats threshold"
    );

    // 1. Shop/API invoice >= 10,000 sats: ONLY BOLT11 is queued up front;
    // viewing ln.svg adds nothing; viewing ark.svg lazily queues Ark once.
    let res = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&api_key)
        .json(&json!({"order_id": "branta-shop", "sats": 15000}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let shop: Value = res.json().await.unwrap();
    let shop_id = shop["id"].as_str().unwrap();
    let rows = branta_rows(&state, shop_id).await;
    assert_eq!(rows.len(), 1, "shop invoice must enqueue one LN-only row");
    assert_eq!(rows[0].0, "shop");
    assert_eq!(
        rows[0].1, None,
        "Ark must not be registered before buyer picks Ark"
    );
    assert_eq!(rows[0].2.as_deref(), shop["lightning_invoice"].as_str());
    assert_eq!(rows[0].3, "pending");

    let ln_qr = client
        .get(format!("{base}/i/{shop_id}/qr/ln.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(ln_qr.status(), 200);
    assert_eq!(
        branta_rows(&state, shop_id).await.len(),
        1,
        "viewing ln.svg must not enqueue Ark"
    );

    let ark_qr = client
        .get(format!("{base}/i/{shop_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(ark_qr.status(), 200);
    let rows = branta_rows(&state, shop_id).await;
    assert_eq!(rows.len(), 2, "viewing ark.svg must lazily enqueue Ark");
    assert_eq!(rows[1].0, "shop");
    assert_eq!(rows[1].1.as_deref(), shop["ark_address"].as_str());
    assert_eq!(rows[1].2, None);

    // Repeating ark.svg must dedupe to the existing row.
    let ark_qr_again = client
        .get(format!("{base}/i/{shop_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(ark_qr_again.status(), 200);
    assert_eq!(branta_rows(&state, shop_id).await.len(), 2);

    // 2. Invoices tab invoice >= 10,000 sats: manual invoices expose both rails
    // immediately (text/PNG/PDF, no /i/{id} checkout page), so BOTH Ark and
    // BOLT11 register up front, and ark.svg dedupes against the combined row.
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
        .json(&json!({"sats": 12000}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let manual: Value = res.json().await.unwrap();
    let manual_id = manual["id"].as_str().unwrap().to_string();
    let rows = branta_rows(&state, &manual_id).await;
    assert_eq!(
        rows.len(),
        1,
        "manual invoice must enqueue one combined Ark+LN row up front"
    );
    assert_eq!(rows[0].0, "invoice");
    assert_eq!(rows[0].1.as_deref(), manual["ark_address"].as_str());
    assert_eq!(rows[0].2.as_deref(), manual["lightning_invoice"].as_str());

    let manual_ark_qr = client
        .get(format!("{base}/i/{manual_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(manual_ark_qr.status(), 200);
    assert_eq!(
        branta_rows(&state, &manual_id).await.len(),
        1,
        "ark.svg must dedupe against manual invoice's combined row (no double-bill)"
    );

    // 3. Fresh Lightning invoice for a manual invoice: only the new BOLT11 is
    // queued (no Ark address). Delete the initial row first to simulate a
    // brand-new BOLT11 distinct from the original one.
    let manual_for_update = manual_id.clone();
    state
        .db
        .call(move |c| {
            c.execute(
                "DELETE FROM branta_outbox WHERE invoice_id = ?1 AND bolt11 IS NOT NULL",
                rusqlite::params![&manual_for_update],
            )?;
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
    assert_eq!(rows.len(), 1, "fresh Lightning adds an LN-only outbox row");
    assert_eq!(rows[0].0, "invoice");
    assert_eq!(rows[0].1, None, "no Ark address on the fresh-Lightning row");
    assert_eq!(rows[0].2.as_deref(), Some(FUTURE_BOLT11));

    // 4. Pay Pages: off by default (no row even on ark.svg), then on (LN first, Ark lazily).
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
            "fixed_amount": "10000",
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
            .form(&[("amount", "10000")])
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
    let pp_ark_off = client
        .get(format!("{base}/i/{page_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(pp_ark_off.status(), 200);
    assert!(
        branta_rows(&state, &page_id).await.is_empty(),
        "Pay Page lazy Ark QR must also stay off while Pay Pages opt-in is off"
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
    assert_eq!(rows.len(), 1, "opted-in Pay Page must enqueue LN-only row");
    assert_eq!(rows[0].0, "pay_page");
    assert_eq!(rows[0].1, None);
    assert!(rows[0].2.is_some());

    let pp_ark_on = client
        .get(format!("{base}/i/{page_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(pp_ark_on.status(), 200);
    let rows = branta_rows(&state, &page_id).await;
    assert_eq!(
        rows.len(),
        2,
        "opted-in Pay Page ark.svg must lazily enqueue Ark"
    );
    assert_eq!(rows[1].0, "pay_page");
    assert!(rows[1].1.is_some());
    assert_eq!(rows[1].2, None);

    // 4b. Multi-item cart checkout follows the same Pay Page opt-in + lazy Ark flow.
    let created2 = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "slug": "branta-page-two",
            "title": "Branta Page Two",
            "currency": "SATS",
            "fixed_amount": "5000",
            "allow_custom": false,
            "allow_note": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created2.status(), 201);
    let cart_res = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("origin", "null")
        .form(&[("items", "branta-page:1,branta-page-two:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(cart_res.status(), 303);
    let cart_loc = cart_res.headers()["location"].to_str().unwrap().to_string();
    let cart_id = cart_loc.trim_start_matches("/i/").to_string();
    let cart_rows = branta_rows(&state, &cart_id).await;
    assert_eq!(cart_rows.len(), 1, "cart must enqueue LN-only row up front");
    assert_eq!(cart_rows[0].0, "pay_page");
    assert_eq!(cart_rows[0].1, None);
    assert!(cart_rows[0].2.is_some());
    let cart_ark = client
        .get(format!("{base}/i/{cart_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(cart_ark.status(), 200);
    let cart_rows = branta_rows(&state, &cart_id).await;
    assert_eq!(cart_rows.len(), 2, "cart ark.svg must lazily enqueue Ark");
    assert_eq!(cart_rows[1].0, "pay_page");
    assert!(cart_rows[1].1.is_some());
    assert_eq!(cart_rows[1].2, None);

    // 5. Admin API validates monthly_cap and min_sats and lets owner toggle minimum sats filter off.
    let bad_cap = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": true,
            "pay_pages": true,
            "monthly_cap": 0,
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_cap.status(), 400);

    let bad_min = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": true,
            "pay_pages": true,
            "monthly_cap": 500,
            "min_sats_enabled": true,
            "min_sats": 0,
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_min.status(), 400);

    let toggle_off = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": true,
            "pay_pages": true,
            "monthly_cap": 500,
            "min_sats_enabled": false,
            "min_sats": 25000,
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(toggle_off.status(), 200);
    let saved: Value = toggle_off.json().await.unwrap();
    assert_eq!(saved["min_sats_enabled"], false);
    assert_eq!(saved["min_sats"], 25000);

    // Whitespace-only api_key keeps saved key (no outbound Branta check), and
    // updating `min_sats` or `min_sats_enabled` independently must persist.
    let only_min = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": true,
            "api_key": "   ",
            "pay_pages": true,
            "min_sats": 30000,
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(only_min.status(), 200);
    let saved_min: Value = only_min.json().await.unwrap();
    assert_eq!(saved_min["min_sats_enabled"], false);
    assert_eq!(saved_min["min_sats"], 30000);

    let only_flag_on = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": true,
            "pay_pages": true,
            "min_sats_enabled": true,
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(only_flag_on.status(), 200);
    let saved_flag_on: Value = only_flag_on.json().await.unwrap();
    assert_eq!(saved_flag_on["min_sats_enabled"], true);
    assert_eq!(saved_flag_on["min_sats"], 30000);

    let only_flag_off = client
        .post(format!("{base}/admin/branta/save"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "enabled": true,
            "pay_pages": true,
            "min_sats_enabled": false,
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(only_flag_off.status(), 200);
    let saved_flag_off: Value = only_flag_off.json().await.unwrap();
    assert_eq!(saved_flag_off["min_sats_enabled"], false);
    assert_eq!(saved_flag_off["min_sats"], 30000);

    let tiny_res = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&api_key)
        .json(&json!({"order_id": "branta-tiny-now-on", "sats": 2500}))
        .send()
        .await
        .unwrap();
    assert_eq!(tiny_res.status(), 201);
    let tiny: Value = tiny_res.json().await.unwrap();
    let tiny_id = tiny["id"].as_str().unwrap();
    assert_eq!(
        branta_rows(&state, tiny_id).await.len(),
        1,
        "small invoice must enqueue once minimum sats filter is toggled off"
    );
}

#[tokio::test]
async fn branta_enqueues_ark_up_front_when_lightning_is_off_and_dedupes_qr() {
    let (base, state, _store_id, api_key) = serve_with_ln(false).await;
    let client = reqwest::Client::new();
    state
        .db
        .call(|c| br::save_settings(c, true, Some("branta_test_key"), false, 500))
        .await
        .unwrap();

    let res = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(&api_key)
        .json(&json!({"order_id": "branta-ark-only", "sats": 15000}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let inv: Value = res.json().await.unwrap();
    let inv_id = inv["id"].as_str().unwrap();

    let rows = branta_rows(&state, inv_id).await;
    assert_eq!(
        rows.len(),
        1,
        "Ark-only invoice must enqueue Ark immediately"
    );
    assert_eq!(rows[0].0, "shop");
    assert_eq!(rows[0].1.as_deref(), inv["ark_address"].as_str());
    assert_eq!(rows[0].2, None);

    // Viewing ark.svg later must dedupe to the same outbox row (never double-bill).
    let ark_qr = client
        .get(format!("{base}/i/{inv_id}/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(ark_qr.status(), 200);
    assert_eq!(branta_rows(&state, inv_id).await.len(), 1);
}

#[tokio::test]
async fn branta_lazy_ark_qr_underpaid_topup_window_and_ttl() {
    let (base, state, store_id, _api_key) = serve().await;
    let client = reqwest::Client::new();
    let now = easy_bitcoin_payments::util::now_unix();
    let exp = now + 900;

    state
        .db
        .call(move |c| {
            br::save_settings(c, true, Some("branta_test_key"), false, 500)?;
            for (inv_id, ark, paid_sats, detected_at) in [
                // 1. Underpaid with OPEN 15-minute top-up window and remaining sats > 0 -> payable.
                (
                    "inv_qr_up_open",
                    "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq1101",
                    5_000_i64,
                    now - 60,
                ),
                // 2. Underpaid with CLOSED top-up window -> NOT payable (410 Gone, zero Branta rows).
                (
                    "inv_qr_up_closed",
                    "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq1102",
                    5_000_i64,
                    now - easy_bitcoin_payments::invoice::TOPUP_WINDOW_SECS - 60,
                ),
                // 3. Underpaid status row whose paid_sats == amount_sats -> NOT payable (410 Gone).
                (
                    "inv_qr_up_exact",
                    "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq1103",
                    15_000_i64,
                    now - 60,
                ),
                // 4. Underpaid status row whose paid_sats > amount_sats -> NOT payable (410 Gone).
                (
                    "inv_qr_up_over",
                    "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq1104",
                    16_000_i64,
                    now - 60,
                ),
            ] {
                invoice::insert(
                    c,
                    &invoice::NewInvoice {
                        id: inv_id.into(),
                        store_id: store_id.clone(),
                        order_id: None,
                        amount_sats: 15_000,
                        fiat_currency: None,
                        fiat_amount: None,
                        rate: None,
                        rate_source: None,
                        rate_locked_at: None,
                        ark_address: ark.into(),
                        expires_at: exp,
                        confs_required: 1,
                        metadata_json: "{}".into(),
                    },
                )?;
                c.execute(
                    "UPDATE invoices SET status = 'underpaid', paid_sats = ?2 WHERE id = ?1",
                    rusqlite::params![inv_id, paid_sats],
                )?;
                c.execute(
                    "INSERT INTO payments (id, invoice_id, rail, amount_sats, detected_at, confirmed_at)
                     VALUES (?1, ?2, 'ark', ?3, ?4, ?4)",
                    rusqlite::params![format!("pay_{inv_id}"), inv_id, paid_sats, detected_at],
                )?;
                invoice::set_lightning_invoice(c, inv_id, FUTURE_BOLT11, None)?;
            }
            Ok(())
        })
        .await
        .unwrap();

    // Open underpaid top-up: LN QR is refused (404) to avoid overpay, Ark QR succeeds (200)
    // and enqueues Ark with a realistic remaining TTL (not ark_exp + now or 60s from division).
    let ln_open = client
        .get(format!("{base}/i/inv_qr_up_open/qr/ln.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(ln_open.status(), 404);
    assert!(branta_rows(&state, "inv_qr_up_open").await.is_empty());

    let ark_open = client
        .get(format!("{base}/i/inv_qr_up_open/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(ark_open.status(), 200);
    let rows = branta_rows(&state, "inv_qr_up_open").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].1.as_deref(),
        Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq1101")
    );
    assert_eq!(rows[0].2, None);
    let ttl_secs: i64 = state
        .db
        .call(|c| {
            Ok(c.query_row(
                "SELECT ttl_secs FROM branta_outbox WHERE invoice_id = 'inv_qr_up_open'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        (700..=900).contains(&ttl_secs),
        "expected remaining top-up TTL ~840s (ark_exp - now), got {ttl_secs}"
    );

    // Closed top-up window, paid == amount, and paid > amount must all return 404 and enqueue zero rows.
    for closed_id in ["inv_qr_up_closed", "inv_qr_up_exact", "inv_qr_up_over"] {
        let resp = client
            .get(format!("{base}/i/{closed_id}/qr/ark.svg"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 404, "{closed_id} must not serve Ark QR");
        assert!(
            branta_rows(&state, closed_id).await.is_empty(),
            "{closed_id} must not enqueue Branta Ark row"
        );
    }
}

#[tokio::test]
async fn head_ark_qr_skips_lazy_branta_and_admin_mutations_record_audit() {
    let (base, state, store_id, _api_key) = serve().await;
    let client = reqwest::Client::new();
    let now = easy_bitcoin_payments::util::now_unix();

    state
        .db
        .call(move |c| {
            br::save_settings(c, true, Some("branta_test_key"), false, 500)?;
            invoice::insert(
                c,
                &invoice::NewInvoice {
                    id: "inv_qr_head".into(),
                    store_id,
                    order_id: None,
                    amount_sats: 25_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq7701".into(),
                    expires_at: now + 900,
                    confs_required: 1,
                    metadata_json: "{}".into(),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // HEAD /i/{id}/qr/ark.svg (e.g. link-preview probes) must NOT trigger lazy Branta
    // registration, while a normal GET with Sec-Fetch-Dest: image DOES.
    let head_resp = client
        .head(format!("{base}/i/inv_qr_head/qr/ark.svg"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(head_resp.status(), 200);
    assert!(
        branta_rows(&state, "inv_qr_head").await.is_empty(),
        "HEAD /qr/ark.svg must not enqueue paid lazy Branta registration"
    );

    let doc_dest_resp = client
        .get(format!("{base}/i/inv_qr_head/qr/ark.svg"))
        .header("host", "localhost")
        .header("sec-fetch-dest", "document")
        .send()
        .await
        .unwrap();
    assert_eq!(doc_dest_resp.status(), 200);
    assert!(
        branta_rows(&state, "inv_qr_head").await.is_empty(),
        "non-image Sec-Fetch-Dest must not enqueue paid lazy Branta registration"
    );

    let img_resp = client
        .get(format!("{base}/i/inv_qr_head/qr/ark.svg"))
        .header("host", "localhost")
        .header("sec-fetch-dest", "image")
        .send()
        .await
        .unwrap();
    assert_eq!(img_resp.status(), 200);
    assert_eq!(
        branta_rows(&state, "inv_qr_head").await.len(),
        1,
        "GET /qr/ark.svg with Sec-Fetch-Dest: image must enqueue lazy Ark Branta row"
    );

    // Disabling Branta via admin API records a branta.disabled audit log entry.
    let (cookie, csrf) = owner_session(&base, &state).await;
    let dis = client
        .post(format!("{base}/admin/branta/disable"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&json!({
            "clear_key": false,
            "admin_password": "a good long password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), 200);
    let audited: i64 = state
        .db
        .call(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'branta.disabled'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(audited, 1, "branta.disabled must be recorded in audit_log");
}
