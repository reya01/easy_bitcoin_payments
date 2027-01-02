use crate::common::{owner_session, serve, serve_with_rates};
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::invoice;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::util::now_unix;
use easy_bitcoin_payments::webhook::WebhookEmitter;
use std::sync::Arc;
use tokio::net::TcpListener;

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
                legacy_vtxo_ids: Vec::new(),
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
                legacy_vtxo_ids: Vec::new(),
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

#[tokio::test]
async fn pre_rc_waitlist_pause_cart_pill_receipt_and_unknown_checkout_regressions() {
    let (base, state, store_id, _key) = serve().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, csrf) = owner_session(&base, &state).await;

    // Enable Pay Pages and create two buyable SATS items + one scheduled drop with waitlist.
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

    for (slug, title) in [("mug", "Coffee Mug"), ("hat", "Bitcoin Hat")] {
        let r = client
            .post(format!("{base}/api/v1/admin/pay-links"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("x-ebp-csrf", &csrf)
            .json(&serde_json::json!({
                "slug": slug,
                "title": title,
                "currency": "SATS",
                "fixed_amount": "5000",
                "kind": "store",
                "show_in_directory": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201);
    }

    let drop_res = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "drop-zine",
            "title": "Drop Zine",
            "currency": "SATS",
            "fixed_amount": "8000",
            "kind": "store",
            "show_in_directory": true,
            "opens_at": now_unix() + 7200,
            "allow_waitlist": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(drop_res.status(), 201);

    // 1. Invalid waitlist submission preserves the storefront cart pill & catalog nav.
    let bad_wl = client
        .post(format!("{base}/pay/drop-zine/waitlist"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("contact_email", "")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_wl.status(), 400);
    let bad_wl_html = bad_wl.text().await.unwrap();
    assert!(
        bad_wl_html.contains("id=\"cart-header-pill\""),
        "{bad_wl_html}"
    );
    assert!(bad_wl_html.contains("/assets/pay-cart.js"), "{bad_wl_html}");

    // 2. Waitlist submission while store is paused renders paused alert exactly once
    //    and hides the waitlist form.
    let pause_r = client
        .post(format!("{base}/admin/pause"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "paused": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_r.status(), 200);

    let paused_wl = client
        .post(format!("{base}/pay/drop-zine/waitlist"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("contact_email", "fan@example.com")])
        .send()
        .await
        .unwrap();
    assert_eq!(paused_wl.status(), 503);
    let paused_wl_html = paused_wl.text().await.unwrap();
    assert_eq!(
        paused_wl_html
            .matches("Payments are paused right now.")
            .count(),
        1,
        "paused waitlist response must not duplicate paused alert: {paused_wl_html}"
    );
    assert!(
        !paused_wl_html.contains("class=\"waitlist-form\""),
        "paused waitlist response must hide waitlist form: {paused_wl_html}"
    );

    let resume_r = client
        .post(format!("{base}/admin/pause"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "paused": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_r.status(), 200);

    // 3. Lenient cart spec rejects non-digit prefixes like "+2".
    let cart_plus = client
        .get(format!("{base}/pay/cart?items=mug:%2B2"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(cart_plus.status(), 200);
    let cart_plus_html = cart_plus.text().await.unwrap();
    assert!(
        !cart_plus_html.contains("Coffee Mug"),
        "cart spec '+2' must be ignored: {cart_plus_html}"
    );

    // 4. Unknown /i/{id} serves versioned checkout assets.
    let unknown_inv = client
        .get(format!("{base}/i/inv_does_not_exist_pre_rc"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_inv.status(), 200);
    let unknown_inv_html = unknown_inv.text().await.unwrap();
    assert!(
        unknown_inv_html.contains("/assets/checkout.js?v="),
        "{unknown_inv_html}"
    );

    // 5. Receipt shows "← Back to store" while Pay Pages are enabled & visible,
    //    and hides it once Pay Pages are disabled.
    let sid = store_id.clone();
    let token = state
        .db
        .call(move |c| {
            let now = now_unix();
            c.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json)
                 VALUES ('inv_rcpt_store_link', ?1, 'paid', 5000, 5000, 'tark1rcptlink', '', ?2, ?3, ?3, 'pay_link', ?4)",
                rusqlite::params![
                    sid,
                    now + 900,
                    now,
                    r#"{"pay_link_slug":"mug","pay_link_title":"Coffee Mug","pay_link_track_order":true}"#
                ],
            )?;
            let paid = invoice::get(c, &sid, "inv_rcpt_store_link")?.unwrap();
            Ok(easy_bitcoin_payments::receipts::get_or_create_for_paid(c, &paid)?.unwrap())
        })
        .await
        .unwrap();

    let rcpt_on = client
        .get(format!("{base}/r/{token}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(rcpt_on.contains("← Back to store"), "{rcpt_on}");

    let dis = client
        .post(format!("{base}/api/v1/admin/pay-links/enabled"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), 200);

    let rcpt_off = client
        .get(format!("{base}/r/{token}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!rcpt_off.contains("← Back to store"), "{rcpt_off}");
}
