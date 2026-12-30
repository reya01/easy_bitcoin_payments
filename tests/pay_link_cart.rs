//! End-to-end HTTP, SQLite, webhook, receipt, and encrypted backup/restore
//! integration tests for the lean multi-item Pay Page storefront cart (`/pay`,
//! `/pay/cart`, `invoice_line_items`).

use std::sync::Arc;

use tokio::net::TcpListener;

use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::invoice;
use easy_bitcoin_payments::pay_links::{self, CreatePayLink, KIND_SIMPLE, KIND_STORE};
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::routes::{router, AppState};
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::util::now_unix;
use easy_bitcoin_payments::wallet::{
    AspStatus, ReceiveAddresses, StubWallet, WalletAdapter, WalletError, WalletHealth,
    WalletPayment,
};
use easy_bitcoin_payments::webhook::WebhookEmitter;

async fn serve_with_rates(config: Config, rates: RateService) -> (String, AppState, String) {
    let config = Arc::new(config);
    let db = Db::open(":memory:").unwrap();
    let (shop, _api_key, _) = db
        .call(|conn| store::create(conn, "Roast & Press", None))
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
    (base, state, shop.id)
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

struct FixedPaymentWallet {
    address: String,
    amount_sats: i64,
    vtxo_id: String,
}

impl WalletAdapter for FixedPaymentWallet {
    fn receive_addresses(&self, _invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
        unreachable!()
    }
    fn balance_sats(&self) -> Result<i64, WalletError> {
        Ok(self.amount_sats)
    }
    fn poll_payments(&self, _since: i64) -> Result<Vec<WalletPayment>, WalletError> {
        let now = now_unix();
        Ok(vec![WalletPayment {
            address: self.address.clone(),
            rail: easy_bitcoin_payments::models::Rail::Ark,
            amount_sats: self.amount_sats,
            vtxo_id: Some(self.vtxo_id.clone()),
            txid: None,
            detected_at: now,
            confirmed_at: Some(now),
        }])
    }
    fn health(&self) -> WalletHealth {
        WalletHealth {
            reachable: true,
            balance_sats: Some(self.amount_sats),
            asp: AspStatus::Ok,
            detail: "test".into(),
        }
    }
}

#[tokio::test]
async fn pay_link_cart_end_to_end_checkout_settlement_receipt_orders_csv_and_webhook() {
    let (base, state, store_id) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0), ("EUR", 90_000.0)]),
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

    let sid_setup = store_id.clone();
    let (coffee_id, mug_id) = state
        .db
        .call(move |c| {
            let now = now_unix();
            pay_links::set_enabled(c, true)?;
            easy_bitcoin_payments::webhook_endpoints::create(
                c,
                &sid_setup,
                "Cart Hook",
                &hook_url,
                None,
                true,
                now - 10,
            )?;
            let coffee = pay_links::create(
                c,
                &sid_setup,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("19.99".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    stock_limit: Some(5),
                    allow_note: true,
                    require_contact: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            let mug = pay_links::create(
                c,
                &sid_setup,
                CreatePayLink {
                    slug: "mug".into(),
                    title: "Bitcoin Mug".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("15.01".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    stock_limit: Some(2),
                    allow_note: false,
                    require_contact: false,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid_setup,
                CreatePayLink {
                    slug: "tea".into(),
                    title: "Euro Tea".into(),
                    currency: "EUR".into(),
                    fixed_amount: Some("10.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid_setup,
                CreatePayLink {
                    slug: "tips".into(),
                    title: "Tip Jar".into(),
                    currency: "USD".into(),
                    fixed_amount: None,
                    allow_custom: true,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            Ok((coffee.id, mug.id))
        })
        .await
        .unwrap();

    // 1. Reserved slug "cart" is rejected by admin create API.
    let bad_slug = client
        .post(format!("{base}/api/v1/admin/pay-links"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({
            "slug": "cart",
            "title": "Reserved",
            "currency": "USD",
            "fixed_amount": "10.00",
            "kind": "store"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_slug.status(), 400);

    // 2. `/assets/pay-cart.js` serves cleanly with strict headers & ETag.
    let js_resp = client
        .get(format!("{base}/assets/pay-cart.js"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(js_resp.status(), 200);
    assert!(js_resp.headers().contains_key("etag"));
    assert!(js_resp.text().await.unwrap().contains("ebp_pay_cart_v1"));

    // 3. `/pay` shows progressive cart UI, `/pay/coffee` has Add-to-cart, `/pay/tips` does not.
    let dir_html = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dir_html.contains("data-cart-catalog=\"1\""), "{dir_html}");
    assert!(dir_html.contains("data-slug=\"coffee\""), "{dir_html}");
    assert!(dir_html.contains("data-slug=\"mug\""), "{dir_html}");
    assert!(!dir_html.contains("data-slug=\"tea\""), "{dir_html}");
    assert!(!dir_html.contains("data-slug=\"tips\""), "{dir_html}");
    assert!(dir_html.contains("id=\"cart-bar\""), "{dir_html}");
    assert!(dir_html.contains("/assets/pay-cart.js"), "{dir_html}");

    let coffee_html = client
        .get(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        coffee_html.contains("id=\"item-cart-box\""),
        "{coffee_html}"
    );
    assert!(
        coffee_html.contains("id=\"cart-header-pill\""),
        "{coffee_html}"
    );

    let tea_html = client
        .get(format!("{base}/pay/tea"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!tea_html.contains("id=\"item-cart-box\""), "{tea_html}");
    assert!(
        tea_html.contains("id=\"cart-header-pill\""),
        "non-cart item on a cart-enabled storefront should keep the Cart header pill: {tea_html}"
    );

    let tip_html = client
        .get(format!("{base}/pay/tips"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!tip_html.contains("id=\"item-cart-box\""), "{tip_html}");
    assert!(
        tip_html.contains("id=\"cart-header-pill\""),
        "tip jar on a cart-enabled storefront should keep the Cart header pill: {tip_html}"
    );

    // 4. Cross-site POST to `/pay/cart` is rejected with styled 403 HTML.
    let xsite = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "cross-site")
        .form(&[("items", "coffee:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(xsite.status(), 403);
    assert!(xsite.text().await.unwrap().contains("href=\"/pay/cart\""));

    // 5. GET `/pay/cart` empty + GET `/pay/cart?i=coffee:2,tea:1,ghost:1` leniently drops invalid/mixed items.
    let empty_cart = client
        .get(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(empty_cart.status(), 200);
    let empty_html = empty_cart.text().await.unwrap();
    assert!(empty_html.contains("data-had-query=\"0\""));
    assert!(empty_html.contains("Browse items"));

    let mixed_get = client
        .get(format!("{base}/pay/cart?i=coffee:2,tea:1,ghost:1"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(mixed_get.status(), 200);
    let mixed_html = mixed_get.text().await.unwrap();
    assert!(mixed_html.contains("data-had-query=\"1\""));
    assert!(mixed_html.contains("value=\"coffee:2\""));
    assert!(mixed_html.contains("cannot be combined with USD items"));
    assert!(mixed_html.contains("is no longer available"));

    // 6. POST `/pay/cart` rejects mixed currencies (400) and missing required buyer contact (400, preserves note).
    let mixed_post = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("items", "coffee:1,tea:1"),
            ("contact_email", "cart@example.com"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(mixed_post.status(), 400);

    let all_gone_post = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "ghost:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(all_gone_post.status(), 409);
    let gone_html = all_gone_post.text().await.unwrap();
    assert!(
        gone_html.contains("The items in your cart are no longer available."),
        "{gone_html}"
    );
    assert!(
        !gone_html.contains("Review your updated cart below."),
        "empty cart must not instruct buyer to review items below: {gone_html}"
    );

    let missing_contact = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "coffee:2,mug:1"), ("note", "Leave on porch")])
        .send()
        .await
        .unwrap();
    assert_eq!(missing_contact.status(), 400);
    let mc_html = missing_contact.text().await.unwrap();
    assert!(mc_html.contains("value=\"Leave on porch\""), "{mc_html}");
    assert!(mc_html.contains("id=\"cart-contact-hint\""), "{mc_html}");

    // 7. Valid 2-item cart checkout: 2 * 19.99 + 1 * 15.01 = USD 54.99 = 54,990 sats.
    let sub = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("items", "coffee:2,mug:1"),
            ("contact_email", "cart@example.com"),
            ("note", "Leave on porch"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(sub.status(), 303);
    let loc = sub.headers()["location"].to_str().unwrap().to_string();
    let inv_id = loc.strip_prefix("/i/").unwrap().to_string();

    let j: serde_json::Value = client
        .get(format!("{base}/i/{inv_id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j["amount_sats"], 54_990);
    assert_eq!(j["fiat_currency"], "USD");
    assert_eq!(j["fiat_amount"], "54.99");
    assert_eq!(j["retry_url"], "/pay/cart?i=coffee:2,mug:1");
    assert_eq!(j["auto_return"], false);
    assert_eq!(j["is_store_order"], true);
    assert_eq!(j["has_contact"], true);
    assert_eq!(j["item_label"], "Coffee Beans × 2, Bitcoin Mug");

    // 8. Settle via PollingWatcher -> atomic multi-item stock, webhook with pay_link.items, receipt, orders API & CSV.
    let inv_ark = state
        .db
        .call({
            let sid = store_id.clone();
            let iid = inv_id.clone();
            move |c| Ok(invoice::get(c, &sid, &iid)?.unwrap().ark_address)
        })
        .await
        .unwrap();

    let emitter = Arc::new(WebhookEmitter::new(5));
    let watcher = easy_bitcoin_payments::watcher::PollingWatcher::new(
        Arc::new(FixedPaymentWallet {
            address: inv_ark,
            amount_sats: 54_990,
            vtxo_id: "vtxo_cart_e2e_1".into(),
        }),
        state.db.clone(),
        Arc::clone(&emitter),
        std::time::Duration::from_secs(10),
        604_800,
    );
    watcher.tick().await.unwrap();

    // Verify stored webhook_deliveries payload has ZERO plaintext buyer contact.
    let raw_payload: String = state
        .db
        .call(|c| {
            c.query_row(
                "SELECT payload_json FROM webhook_deliveries ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .await
        .unwrap();
    assert!(!raw_payload.contains("cart@example.com"));

    let delivered = easy_bitcoin_payments::webhook_outbox::dispatch_due(&state.db, &emitter, true)
        .await
        .unwrap();
    assert_eq!(delivered, 1);

    {
        let hooks = captured_hooks.lock().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["event"], "pay_link.paid");
        assert_eq!(hooks[0]["pay_link"]["oversold"], false);
        assert_eq!(hooks[0]["pay_link"]["contact"]["email"], "cart@example.com");
        let items = hooks[0]["pay_link"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["slug"], "coffee");
        assert_eq!(items[0]["quantity"], 2);
        assert_eq!(items[0]["line_total"], "USD 39.98");
        assert_eq!(items[1]["slug"], "mug");
        assert_eq!(items[1]["quantity"], 1);
        assert_eq!(items[1]["line_total"], "USD 15.01");
    }

    // Verify atomic sold_count on both items.
    let (coffee_sold, mug_sold) = state
        .db
        .call(move |c| {
            let co = pay_links::get_by_id(c, &store_id, &coffee_id)?.unwrap();
            let mu = pay_links::get_by_id(c, &store_id, &mug_id)?.unwrap();
            Ok((co.sold_count, mu.sold_count))
        })
        .await
        .unwrap();
    assert_eq!(coffee_sold, 2);
    assert_eq!(mug_sold, 1);

    // Paid SSR `/i/{inv_id}` routes Back link to `/pay` (not `/pay/cart`).
    let paid_ssr = client
        .get(format!("{base}/i/{inv_id}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!paid_ssr.contains("href=\"/pay/cart\""), "{paid_ssr}");
    assert!(paid_ssr.contains("/pay\""), "{paid_ssr}");

    // Owner Orders API + Orders CSV both surface itemized multi-item cart order.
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
    let ord0 = &orders_resp["orders"][0];
    assert_eq!(ord0["items"].as_array().unwrap().len(), 2);
    assert_eq!(ord0["items"][0]["title"], "Coffee Beans");
    assert_eq!(ord0["items"][1]["title"], "Bitcoin Mug");
    assert_eq!(ord0["buyer_contact"]["email"], "cart@example.com");
    assert_eq!(ord0["note"], "Leave on porch");

    let csv = client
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
    assert!(csv.contains("Coffee Beans × 2; Bitcoin Mug × 1"), "{csv}");
    assert!(csv.contains("\"coffee,mug\""), "{csv}");
    assert!(
        csv.contains(",3,paid,54990,54990,USD,54.99,cart@example.com,"),
        "{csv}"
    );

    // Buyer receipt `/r/{token}` renders itemized lines with zero buyer PII.
    let paid_json: serde_json::Value = client
        .get(format!("{base}/i/{inv_id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rcpt_url = paid_json["receipt_url"].as_str().unwrap();
    let rcpt_html = client
        .get(format!("{base}{rcpt_url}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(rcpt_html.contains("class=\"rcpt-items\""), "{rcpt_html}");
    assert!(rcpt_html.contains("Coffee Beans × 2"), "{rcpt_html}");
    assert!(rcpt_html.contains("USD 39.98"), "{rcpt_html}");
    assert!(rcpt_html.contains("Bitcoin Mug × 1"), "{rcpt_html}");
    assert!(rcpt_html.contains("USD 15.01"), "{rcpt_html}");
    assert!(!rcpt_html.contains("cart@example.com"));
    assert!(!rcpt_html.contains("Leave on porch"));
}

#[tokio::test]
async fn pay_link_cart_stock_conflict_oversell_and_backup_restore() {
    let (base, state, store_id) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let sid = store_id.clone();
    let mug_id = state
        .db
        .call(move |c| {
            let now = now_unix();
            pay_links::set_enabled(c, true)?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("20.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            let mug = pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "mug".into(),
                    title: "Limited Mug".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    stock_limit: Some(1),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            Ok(mug.id)
        })
        .await
        .unwrap();

    // 1. Requesting 2 mugs when only 1 left returns 409 Conflict with auto-adjusted review cart (mug:1).
    let over_req = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "coffee:1,mug:2")])
        .send()
        .await
        .unwrap();
    assert_eq!(over_req.status(), 409);
    let over_html = over_req.text().await.unwrap();
    assert!(
        over_html.contains("value=\"coffee:1,mug:1\""),
        "{over_html}"
    );
    assert!(over_html.contains("only 1 left"), "{over_html}");

    // 2. Two simultaneous buyers check out the last mug; both pay -> second triggers oversold alert without losing funds.
    let mut inv_ids = Vec::new();
    for _ in 0..2 {
        let r = client
            .post(format!("{base}/pay/cart"))
            .header("host", "localhost")
            .header("sec-fetch-site", "same-origin")
            .form(&[("items", "coffee:1,mug:1")])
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
        inv_ids.push(id);
    }

    let sid_pay = store_id.clone();
    let inv_ids_pay = inv_ids.clone();
    let db_entry = state
        .db
        .call(move |c| {
            let now = now_unix();
            for (idx, iid) in inv_ids_pay.iter().enumerate() {
                let inv = invoice::get(c, &sid_pay, iid)?.unwrap();
                invoice::record_payment(
                    c,
                    &invoice::ObservedPayment {
                        invoice_id: inv.id,
                        rail: "ark".into(),
                        amount_sats: inv.amount_sats,
                        received_sats: Some(inv.amount_sats),
                        vtxo_id: Some(format!("vtxo_cart_race_{idx}")),
                        txid: None,
                        detected_at: now + idx as i64,
                        confirmed_at: Some(now + idx as i64),
                    },
                )?;
            }
            let mug = pay_links::get_by_id(c, &sid_pay, &mug_id)?.unwrap();
            assert_eq!(mug.sold_count, 2);
            assert!(mug.is_oversold());
            let notices =
                easy_bitcoin_payments::settings::get(c, "alert_notices")?.unwrap_or_default();
            assert!(
                notices.split(',').any(|n| n == "pay_link_oversold"),
                "expected pay_link_oversold in {notices:?}"
            );
            assert!(
                notices.split(',').any(|n| n == "pay_link_order_paid"),
                "expected pay_link_order_paid in {notices:?}"
            );
            easy_bitcoin_payments::backup::database_entry(c)
        })
        .await
        .unwrap();

    // 3. Encrypted backup/restore round-trip preserves `invoice_line_items` intact.
    let root = std::env::temp_dir().join(format!(
        "ebp-cart-backup-test-{}",
        easy_bitcoin_payments::util::random_hex(6)
    ));
    let restore_root = root.join("restored");
    let pw = "CartBackupRoundTripPw123!";
    let sealed = easy_bitcoin_payments::backup::seal_with(&[db_entry], pw, 1_000).unwrap();
    let entries = easy_bitcoin_payments::backup::open(&sealed, pw).unwrap();
    easy_bitcoin_payments::backup::restore_to(&entries, &restore_root).unwrap();

    let restored_db = Db::open(restore_root.join("ebp.sqlite3").to_str().unwrap()).unwrap();
    let first_inv = inv_ids[0].clone();
    let restored_items = restored_db
        .call(move |c| pay_links::get_invoice_line_items(c, &first_inv))
        .await
        .unwrap();
    drop(restored_db);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(restored_items.len(), 2);
    assert_eq!(restored_items[0].slug, "coffee");
    assert_eq!(restored_items[0].quantity, 1);
    assert_eq!(restored_items[1].slug, "mug");
    assert_eq!(restored_items[1].quantity, 1);
}

#[tokio::test]
async fn pay_link_cart_guardrails_max_sats_stock_wording_and_cap_isolation() {
    let (base, state, store_id) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let sid = store_id.clone();
    state
        .db
        .call(move |c| {
            let now = now_unix();
            pay_links::set_enabled(c, true)?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("20.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    max_sats: Some(25_000),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "mug".into(),
                    title: "Bitcoin Mug".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "single".into(),
                    title: "Single Edition".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("15.00".into()),
                    allow_custom: false,
                    allow_quantity: false,
                    stock_limit: Some(1),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "unlisted-vip".into(),
                    title: "VIP Link".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("15.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    show_in_directory: false,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // 1. Per-link max_sats (25,000 sats) rejects 2 x $20.00 = 40,000 sats in cart checkout.
    let capped_post = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "coffee:2")])
        .send()
        .await
        .unwrap();
    assert_eq!(capped_post.status(), 400);
    let capped_html = capped_post.text().await.unwrap();
    assert!(
        capped_html.contains("Maximum payment for Coffee Beans is 25,000 sats."),
        "{capped_html}"
    );

    // 2. allow_quantity=false even with stock_limit=1 (remaining=1) requesting qty=4 says
    //    "limited to 1 per order", NOT "only 1 left".
    let single_post = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "single:4")])
        .send()
        .await
        .unwrap();
    assert_eq!(single_post.status(), 400);
    let single_html = single_post.text().await.unwrap();
    assert!(
        single_html.contains("limited to 1 per order"),
        "{single_html}"
    );
    assert!(!single_html.contains("only 1 left"), "{single_html}");

    // 2b. Unlisted (show_in_directory=false) pay pages cannot be added to /pay/cart.
    let unlisted_get = client
        .get(format!("{base}/pay/cart?i=unlisted-vip:1"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        unlisted_get.contains("must be paid on its own page"),
        "{unlisted_get}"
    );
    let unlisted_post = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "unlisted-vip:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(unlisted_post.status(), 400);
    let unlisted_post_html = unlisted_post.text().await.unwrap();
    assert!(
        unlisted_post_html.contains("must be paid on its own page"),
        "{unlisted_post_html}"
    );

    // 3. Filling MAX_OPEN_CART_INVOICES multi-item carts blocks further multi-item carts (429)
    //    and enables PoW on GET /pay/cart, WITHOUT starving direct `/pay/coffee`.
    let sid_flood = store_id.clone();
    state
        .db
        .call(move |c| {
            let now = now_unix();
            let meta = serde_json::json!({
                "pay_link_cart": true,
                "pay_link_title": "Coffee Beans, Bitcoin Mug",
                "pay_link_qty": 1,
                "pay_link_track_order": true,
            })
            .to_string();
            for i in 0..pay_links::MAX_OPEN_CART_INVOICES {
                let id = format!("inv_cart_flood_{i}");
                invoice::insert(
                    c,
                    &invoice::NewInvoice {
                        id: id.clone(),
                        store_id: sid_flood.clone(),
                        order_id: None,
                        amount_sats: 30_000,
                        fiat_currency: Some("USD".into()),
                        fiat_amount: Some("30.00".into()),
                        rate: Some("100000.00".into()),
                        rate_source: Some("test".into()),
                        rate_locked_at: Some(now),
                        ark_address: format!("tark1cartflood{i:02}"),
                        expires_at: now + 900,
                        confs_required: 1,
                        metadata_json: meta.clone(),
                    },
                )?;
                pay_links::finish_new_invoice(c, &sid_flood, &id, None)?;
            }
            Ok(())
        })
        .await
        .unwrap();

    let cart_get_pow = client
        .get(format!("{base}/pay/cart?i=coffee:1,mug:1"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        cart_get_pow.contains("name=\"pow_challenge\""),
        "{cart_get_pow}"
    );

    let cart_429 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "coffee:1,mug:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(cart_429.status(), 429);

    let direct_ok = client
        .post(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(direct_ok.status(), 303);
}

struct PriceMutatingWallet {
    db: Db,
    link_id: String,
    new_price: String,
}

impl WalletAdapter for PriceMutatingWallet {
    fn receive_addresses(&self, _invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
        let link_id = self.link_id.clone();
        let new_price = self.new_price.clone();
        tokio::runtime::Handle::current()
            .block_on(self.db.call(move |c| {
                c.execute(
                    "UPDATE pay_links SET fixed_amount = ?1 WHERE id = ?2",
                    rusqlite::params![new_price, link_id],
                )?;
                Ok(())
            }))
            .map_err(|e| WalletError::Unavailable(e.to_string()))?;
        Ok(ReceiveAddresses {
            ark_address: "tark1pricemutated1".into(),
        })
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
            asp: AspStatus::Ok,
            detail: "test".into(),
        }
    }
}

#[tokio::test]
async fn public_pay_link_rejects_concurrent_price_edit_with_conflict() {
    let config = Arc::new(Config::default());
    let db = Db::open(":memory:").unwrap();
    let (shop, _, _) = db
        .call(|conn| store::create(conn, "Roast & Press", None))
        .await
        .unwrap();
    let sid = shop.id.clone();
    let link_id = db
        .call(move |conn| {
            easy_bitcoin_payments::settings::set(conn, "setup_wallet_created", "true")?;
            easy_bitcoin_payments::settings::set(conn, "setup_backup_confirmed", "true")?;
            easy_bitcoin_payments::settings::set(conn, "setup_token_verified", "true")?;
            easy_bitcoin_payments::settings::set(conn, "setup_complete", "true")?;
            pay_links::set_enabled(conn, true)?;
            let link = pay_links::create(
                conn,
                &sid,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("20.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now_unix(),
            )?;
            Ok(link.id)
        })
        .await
        .unwrap();

    let state = AppState {
        db: db.clone(),
        config,
        rates: Arc::new(RateService::seeded_for_tests(&[("USD", 100_000.0)])),
        wallet: Arc::new(PriceMutatingWallet {
            db: db.clone(),
            link_id,
            new_price: "30.00".into(),
        }),
        webhooks: Arc::new(WebhookEmitter::new(5)),
        pow: easy_bitcoin_payments::pow::PowTracker::new(),
        logo_cache: easy_bitcoin_payments::routes::brand::LogoCache::new(),
        pay_link_image_cache: easy_bitcoin_payments::routes::pay_links::PayLinkImageCache::new(),
    };
    let app = router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let resp = client
        .post(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 409);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("The price updated while you were checking out"),
        "{body}"
    );
    assert!(body.contains("USD 30.00"), "{body}");

    let open = db
        .call(|c| pay_links::count_open_invoices(c, now_unix()))
        .await
        .unwrap();
    assert_eq!(open, 0);
}

struct ShippingMutatingWallet {
    db: Db,
    link_id: String,
    new_shipping: Option<String>,
}

impl WalletAdapter for ShippingMutatingWallet {
    fn receive_addresses(&self, _invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
        let link_id = self.link_id.clone();
        let new_shipping = self.new_shipping.clone();
        tokio::runtime::Handle::current()
            .block_on(self.db.call(move |c| {
                c.execute(
                    "UPDATE pay_links SET shipping_amount = ?1 WHERE id = ?2",
                    rusqlite::params![new_shipping, link_id],
                )?;
                Ok(())
            }))
            .map_err(|e| WalletError::Unavailable(e.to_string()))?;
        Ok(ReceiveAddresses {
            ark_address: "tark1shipmutated1".into(),
        })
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
            asp: AspStatus::Ok,
            detail: "test".into(),
        }
    }
}

#[tokio::test]
async fn pay_link_flat_shipping_single_cart_toctou_receipt_webhook_and_csv() {
    let captured_hooks: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks_sink = captured_hooks.clone();
    let hook_app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move |body: axum::body::Bytes| {
            let sink = hooks_sink.clone();
            async move {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                    sink.lock().unwrap().push(v);
                }
                axum::http::StatusCode::OK
            }
        }),
    );
    let hook_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_url = format!("http://{}/hook", hook_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(hook_listener, hook_app).await;
    });

    let (base, state, store_id) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (cookie, _csrf) = owner_session(&base, &state).await;

    let sid = store_id.clone();
    let hook_url_db = hook_url.clone();
    state
        .db
        .call(move |c| {
            let now = now_unix();
            pay_links::set_enabled(c, true)?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("19.99".into()),
                    shipping_amount: Some("5.00".into()),
                    shipping_note: Some(
                        "We only ship to the continental 48 US states — email for elsewhere."
                            .into(),
                    ),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    allow_note: true,
                    require_contact: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "mug".into(),
                    title: "Heavy Mug".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("15.01".into()),
                    shipping_amount: Some("8.00".into()),
                    shipping_note: Some("Ships worldwide via tracked post.".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    require_contact: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "ebook".into(),
                    title: "Digital Guide".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10.00".into()),
                    shipping_amount: None,
                    allow_custom: false,
                    allow_quantity: false,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            easy_bitcoin_payments::webhook_endpoints::create(
                c,
                &sid,
                "Ship Hook",
                &hook_url_db,
                None,
                true,
                now - 10,
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // 1. /pay storefront shows flat shipping badges and data-shipping attributes, and
    //    /pay/coffee displays the merchant's shipping requirements note.
    let dir_html = client
        .get(format!("{base}/pay"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dir_html.contains("+ USD 5.00 flat shipping"), "{dir_html}");
    assert!(dir_html.contains("data-shipping=\"5.00\""), "{dir_html}");
    assert!(dir_html.contains("+ USD 8.00 flat shipping"), "{dir_html}");

    let coffee_get = client
        .get(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        coffee_get.contains(
            "<div class=\"ship-reqs\">We only ship to the continental 48 US states — email for elsewhere.</div>"
        ),
        "{coffee_get}"
    );

    // 2. Single-item POST /pay/coffee with qty=2 adds $5.00 shipping ONCE -> $44.98 = 44,980 sats.
    let single_post = client
        .post(format!("{base}/pay/coffee"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "2"), ("contact_email", "single@example.com")])
        .send()
        .await
        .unwrap();
    assert_eq!(single_post.status(), 303);
    let single_inv_id = single_post.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();
    let single_json: serde_json::Value = client
        .get(format!("{base}/i/{single_inv_id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(single_json["fiat_amount"], "44.98");
    assert_eq!(single_json["amount_sats"], 44_980);
    assert!(
        single_json["item_label"]
            .as_str()
            .unwrap_or("")
            .contains("includes USD 5.00 shipping"),
        "{single_json}"
    );

    // 3. Multi-item GET & POST /pay/cart applies max shipping ($8.00) ONCE across coffee ($5) + mug ($8) + ebook (none)
    //    and lists distinct item shipping notes clearly inside #cart-ship-reqs.
    let cart_get = client
        .get(format!("{base}/pay/cart?i=coffee:2,mug:1,ebook:1"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(cart_get.contains("id=\"cart-breakdown\""), "{cart_get}");
    assert!(cart_get.contains("USD 64.99"), "{cart_get}");
    assert!(cart_get.contains("USD 8.00"), "{cart_get}");
    assert!(
        cart_get.contains(
            "<p>Coffee Beans: We only ship to the continental 48 US states — email for elsewhere.</p><p>Heavy Mug: Ships worldwide via tracked post.</p>"
        ),
        "{cart_get}"
    );
    assert!(
        cart_get.contains("Pay USD 72.99 with Bitcoin"),
        "{cart_get}"
    );

    let cart_post = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("items", "coffee:2,mug:1,ebook:1"),
            ("contact_email", "shipcart@example.com"),
            ("note", "Ring bell"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(cart_post.status(), 303);
    let cart_inv_id = cart_post.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();

    let cart_json: serde_json::Value = client
        .get(format!("{base}/i/{cart_inv_id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cart_json["fiat_amount"], "72.99");
    assert_eq!(cart_json["amount_sats"], 72_990);
    assert!(
        cart_json["item_label"]
            .as_str()
            .unwrap_or("")
            .contains("includes USD 8.00 shipping"),
        "{cart_json}"
    );

    // 4. Settle the cart invoice via PollingWatcher and verify webhook, receipt, Orders API, and Orders CSV 17th column.
    let inv_ark = state
        .db
        .call({
            let sid_pay = store_id.clone();
            let inv_pay = cart_inv_id.clone();
            move |c| Ok(invoice::get(c, &sid_pay, &inv_pay)?.unwrap().ark_address)
        })
        .await
        .unwrap();

    let emitter = Arc::new(WebhookEmitter::new(5));
    let watcher = easy_bitcoin_payments::watcher::PollingWatcher::new(
        Arc::new(FixedPaymentWallet {
            address: inv_ark,
            amount_sats: 72_990,
            vtxo_id: "vtxo_ship_cart_1".into(),
        }),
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
        assert_eq!(hooks[0]["pay_link"]["shipping"]["amount"], "8.00");
        assert_eq!(hooks[0]["pay_link"]["shipping"]["currency"], "USD");
    }

    let paid_json: serde_json::Value = client
        .get(format!("{base}/i/{cart_inv_id}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rcpt_url = paid_json["receipt_url"].as_str().unwrap();
    let rcpt_html = client
        .get(format!("{base}{rcpt_url}"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        rcpt_html.contains("<span>Flat shipping</span><strong>USD 8.00</strong>"),
        "{rcpt_html}"
    );
    assert!(!rcpt_html.contains("shipcart@example.com"));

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
    assert_eq!(orders_resp["orders"][0]["shipping_display"], "USD 8.00");

    let csv = client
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
    assert!(csv.contains(",shipping_amount\r\n"), "{csv}");
    assert!(csv.contains(",USD 8.00\r\n"), "{csv}");

    // 5. Mid-checkout shipping_amount mutation aborts with 409 Conflict (TOCTOU guard) on both single and cart.
    let db2 = Db::open(":memory:").unwrap();
    let (shop2, _, _) = db2
        .call(|conn| store::create(conn, "Ship Race Shop", None))
        .await
        .unwrap();
    let sid2 = shop2.id.clone();
    let race_link_id = db2
        .call(move |conn| {
            easy_bitcoin_payments::settings::set(conn, "setup_wallet_created", "true")?;
            easy_bitcoin_payments::settings::set(conn, "setup_backup_confirmed", "true")?;
            easy_bitcoin_payments::settings::set(conn, "setup_token_verified", "true")?;
            easy_bitcoin_payments::settings::set(conn, "setup_complete", "true")?;
            pay_links::set_enabled(conn, true)?;
            let link = pay_links::create(
                conn,
                &sid2,
                CreatePayLink {
                    slug: "poster".into(),
                    title: "Signed Poster".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("25.00".into()),
                    shipping_amount: Some("5.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now_unix(),
            )?;
            Ok(link.id)
        })
        .await
        .unwrap();
    let state2 = AppState {
        db: db2.clone(),
        config: Arc::new(Config::default()),
        rates: Arc::new(RateService::seeded_for_tests(&[("USD", 100_000.0)])),
        wallet: Arc::new(ShippingMutatingWallet {
            db: db2.clone(),
            link_id: race_link_id,
            new_shipping: Some("9.00".into()),
        }),
        webhooks: Arc::new(WebhookEmitter::new(5)),
        pow: easy_bitcoin_payments::pow::PowTracker::new(),
        logo_cache: easy_bitcoin_payments::routes::brand::LogoCache::new(),
        pay_link_image_cache: easy_bitcoin_payments::routes::pay_links::PayLinkImageCache::new(),
    };
    let app2 = router(state2);
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base2 = format!("http://{}", l2.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(l2, app2).await;
    });

    let race_single = client
        .post(format!("{base2}/pay/poster"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(race_single.status(), 409);

    // Reset shipping to 5.00 and test cart TOCTOU 409 too.
    db2.call(|c| {
        c.execute(
            "UPDATE pay_links SET shipping_amount = '5.00' WHERE slug = 'poster'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let race_cart = client
        .post(format!("{base2}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "poster:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(race_cart.status(), 409);
    let open2 = db2
        .call(|c| pay_links::count_open_invoices(c, now_unix()))
        .await
        .unwrap();
    assert_eq!(open2, 0);
}

#[tokio::test]
async fn pay_link_cart_quantity_clamping_distinguishes_stock_max_qty_and_cart_budget() {
    let (base, state, store_id) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let sid = store_id.clone();
    state
        .db
        .call(move |c| {
            let now = now_unix();
            pay_links::set_enabled(c, true)?;
            for (slug, title, max_q, stock) in [
                ("cap-five", "Cap Five", 5u32, None),
                ("stock-four", "Stock Four", 2u32, Some(4i64)),
                ("stock-three", "Stock Three", 5u32, Some(3i64)),
                ("stock-one", "Stock One", 5u32, Some(1i64)),
            ] {
                pay_links::create(
                    c,
                    &sid,
                    CreatePayLink {
                        slug: slug.into(),
                        title: title.into(),
                        currency: "USD".into(),
                        fixed_amount: Some("1.00".into()),
                        allow_custom: false,
                        allow_quantity: true,
                        max_quantity: Some(max_q),
                        stock_limit: stock,
                        kind: KIND_STORE.into(),
                        ..Default::default()
                    },
                    now,
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    // 1. Unlimited stock item clamped by max_quantity (5) returns 400 with max_qty wording (NOT stock wording).
    let r1 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "cap-five:8")])
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 400);
    let h1 = r1.text().await.unwrap();
    assert!(
        h1.contains("Cap Five allows a quantity between 1 and 5."),
        "{h1}"
    );
    assert!(!h1.contains("left in stock"), "{h1}");

    // 2. Stock limit (4) > max_quantity (2), requesting 5 -> clamped by max_quantity (2), NOT stock (4).
    let r2 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "stock-four:5")])
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 400);
    let h2 = r2.text().await.unwrap();
    assert!(
        h2.contains("Stock Four allows a quantity between 1 and 2."),
        "{h2}"
    );
    assert!(!h2.contains("left in stock"), "{h2}");

    // 3. Stock limit (3) < max_quantity (5), requesting 4 -> clamped by stock (409 Conflict).
    let r3 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "stock-three:4")])
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 409);
    let h3 = r3.text().await.unwrap();
    assert!(h3.contains("Only 3 left in stock for Stock Three."), "{h3}");
    assert!(
        h3.contains("Quantity for Stock Three was adjusted to 3 (only 3 left)."),
        "{h3}"
    );

    // 4. Stock limit (1) < max_quantity (5), requesting 2 -> singular "only 1 left" notice (409 Conflict).
    let r4 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "stock-one:2")])
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), 409);
    let h4 = r4.text().await.unwrap();
    assert!(
        h4.contains("Quantity for Stock One was adjusted to 1 (only 1 left)."),
        "{h4}"
    );
}

#[tokio::test]
async fn pay_link_cart_single_item_metadata_and_shared_return_url() {
    let (base, state, store_id) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let sid = store_id.clone();
    let unlisted_id = state
        .db
        .call(move |c| {
            let now = now_unix();
            pay_links::set_enabled(c, true)?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "ret-a".into(),
                    title: "Ret A".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    return_url: Some("https://shop.example.com/thanks".into()),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "ret-b".into(),
                    title: "Ret B".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("12.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    return_url: Some("https://shop.example.com/thanks".into()),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            let unlisted = pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "secret-drop".into(),
                    title: "Secret Drop".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10.00".into()),
                    allow_custom: false,
                    show_in_directory: false,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            Ok(unlisted.id)
        })
        .await
        .unwrap();

    // 1. Idle GET /pay/{slug} and GET /pay/cart (0 attempts so far) show test banner and NO PoW,
    //    and unlisted active links hide storefront links while paused links offer `/pay`.
    let get_ret_a = client
        .get(format!("{base}/pay/ret-a"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(get_ret_a.status(), 200);
    let get_ret_a_html = get_ret_a.text().await.unwrap();
    assert!(get_ret_a_html.contains("← All items"), "{get_ret_a_html}");
    assert!(
        get_ret_a_html.contains("TEST MODE: play money"),
        "{get_ret_a_html}"
    );
    assert!(
        !get_ret_a_html.contains("pow_challenge"),
        "idle GET /pay/ret-a must not emit PoW challenge"
    );

    let get_cart_idle = client
        .get(format!("{base}/pay/cart?i=ret-a:1"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(get_cart_idle.status(), 200);
    let get_cart_idle_html = get_cart_idle.text().await.unwrap();
    assert!(
        get_cart_idle_html.contains("TEST MODE: play money"),
        "{get_cart_idle_html}"
    );
    assert!(
        !get_cart_idle_html.contains("pow_challenge"),
        "idle GET /pay/cart must not emit PoW challenge"
    );

    let get_unlisted_active = client
        .get(format!("{base}/pay/secret-drop"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!get_unlisted_active.contains("← All items"));
    assert!(!get_unlisted_active.contains("Browse available items"));

    let sid_pause = store_id.clone();
    state
        .db
        .call(move |c| pay_links::set_active(c, &sid_pause, &unlisted_id, false, now_unix()))
        .await
        .unwrap();
    let get_unlisted_paused = client
        .get(format!("{base}/pay/secret-drop"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(get_unlisted_paused.status(), 404);
    let paused_html = get_unlisted_paused.text().await.unwrap();
    assert!(
        paused_html.contains("Browse available items"),
        "{paused_html}"
    );

    // 2. Direct POST /pay/ret-a with invalid qty returns 400 with NO Retry-After (POST #1, rejected before PoW).
    let direct_bad = client
        .post(format!("{base}/pay/ret-a"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "99")])
        .send()
        .await
        .unwrap();
    assert_eq!(direct_bad.status(), 400);
    assert!(
        direct_bad.headers().get("retry-after").is_none(),
        "400 must not send Retry-After"
    );

    // 3. Single-item store cart (qty=1, POST #2, attempt #1) sets pay_link_track_order=true, plain title
    //    note (no × 1), and ignores unsolicited contact when require_contact=false.
    let single1 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("items", "ret-a:1"),
            ("contact_email", "ignored@example.com"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(single1.status(), 303);
    let inv1 = single1.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();
    let j1: serde_json::Value = client
        .get(format!("{base}/i/{inv1}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j1["is_store_order"], true);
    assert_eq!(j1["has_contact"], false);
    assert_eq!(j1["auto_return"], true);
    assert_eq!(j1["return_url"], "https://shop.example.com/thanks");
    let note1: Option<String> = state
        .db
        .call({
            let id = inv1.clone();
            move |c| {
                Ok(
                    c.query_row("SELECT note FROM invoices WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?,
                )
            }
        })
        .await
        .unwrap();
    assert_eq!(note1.as_deref(), Some("Ret A"));

    // 4. Single-item store cart (qty=2, POST #3, attempt #2) stamps default note "Ret A × 2".
    let single2 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "ret-a:2")])
        .send()
        .await
        .unwrap();
    assert_eq!(single2.status(), 303);
    let inv2 = single2.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();
    let note2: Option<String> = state
        .db
        .call({
            let id = inv2.clone();
            move |c| {
                Ok(
                    c.query_row("SELECT note FROM invoices WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?,
                )
            }
        })
        .await
        .unwrap();
    assert_eq!(note2.as_deref(), Some("Ret A × 2"));

    // 5. 2-item cart sharing exact custom return_url (POST #4, attempt #3) keeps it (auto_return=true).
    let shared_ret = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "ret-a:1,ret-b:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(shared_ret.status(), 303);
    let inv_shared = shared_ret.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();
    let j_shared: serde_json::Value = client
        .get(format!("{base}/i/{inv_shared}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j_shared["auto_return"], true);
    assert_eq!(j_shared["return_url"], "https://shop.example.com/thanks");
}

#[tokio::test]
async fn pay_link_cart_diff_return_direct_submit_and_per_link_cap() {
    let (base, state, store_id) = serve_with_rates(
        Config::default(),
        RateService::seeded_for_tests(&[("USD", 100_000.0)]),
    )
    .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let sid = store_id.clone();
    let cap_link_id = state
        .db
        .call(move |c| {
            let now = now_unix();
            pay_links::set_enabled(c, true)?;
            let store_a = pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "ret-a".into(),
                    title: "Ret A".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    return_url: Some("https://shop.example.com/thanks".into()),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "ret-b".into(),
                    title: "Ret B".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("12.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    return_url: Some("https://shop.example.com/thanks".into()),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            pay_links::create(
                c,
                &sid,
                CreatePayLink {
                    slug: "ret-c".into(),
                    title: "Ret C".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("14.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    return_url: Some("https://shop.example.com/other".into()),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            Ok(store_a.id)
        })
        .await
        .unwrap();

    // 1. 2-item cart with DIFFERENT return_urls (POST #1, attempt #1) falls back cleanly to /pay (auto_return=false).
    let diff_ret = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "ret-a:1,ret-c:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(diff_ret.status(), 303);
    let inv_diff = diff_ret.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();
    let j_diff: serde_json::Value = client
        .get(format!("{base}/i/{inv_diff}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j_diff["auto_return"], false);
    assert!(
        j_diff["return_url"]
            .as_str()
            .unwrap_or("")
            .ends_with("/pay"),
        "{j_diff}"
    );

    // 2. Direct POST /pay/ret-a with qty=1 (POST #2, attempt #2) ignores unsolicited contact
    //    and stamps plain title note (no "× 1").
    let direct_ok = client
        .post(format!("{base}/pay/ret-a"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1"), ("contact_email", "ignored@example.com")])
        .send()
        .await
        .unwrap();
    assert_eq!(direct_ok.status(), 303);
    let direct_inv = direct_ok.headers()["location"]
        .to_str()
        .unwrap()
        .strip_prefix("/i/")
        .unwrap()
        .to_string();
    let j_direct: serde_json::Value = client
        .get(format!("{base}/i/{direct_inv}/json?qr=0"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j_direct["has_contact"], false);
    let direct_note: Option<String> = state
        .db
        .call({
            let id = direct_inv.clone();
            move |c| {
                Ok(
                    c.query_row("SELECT note FROM invoices WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?,
                )
            }
        })
        .await
        .unwrap();
    assert_eq!(direct_note.as_deref(), Some("Ret A"));

    // 3. Exact per-link MAX_OPEN_INVOICES_PER_LINK cap returns 429 + Retry-After on both
    //    single-item cart (POST #3) and direct /pay/ret-a (POST #4), while a 2-item cart
    //    (POST #5, attempt #3 — still within CREATE_PER_IP_PER_MINUTE = 5) succeeds!
    let sid_cap = store_id.clone();
    let lid_cap = cap_link_id.clone();
    state
        .db
        .call(move |c| {
            let now = now_unix();
            let existing = pay_links::count_open_invoices_for_link(c, &lid_cap, now)?;
            let needed = (pay_links::MAX_OPEN_INVOICES_PER_LINK - existing).max(0);
            let meta = serde_json::json!({
                "pay_link_id": lid_cap,
                "pay_link_slug": "ret-a",
                "pay_link_title": "Ret A",
                "pay_link_qty": 1,
            })
            .to_string();
            for i in 0..needed {
                let id = format!("inv_linkcap_{i}");
                invoice::insert(
                    c,
                    &invoice::NewInvoice {
                        id: id.clone(),
                        store_id: sid_cap.clone(),
                        order_id: None,
                        amount_sats: 10_000,
                        fiat_currency: Some("USD".into()),
                        fiat_amount: Some("10.00".into()),
                        rate: Some("100000.00".into()),
                        rate_source: Some("test".into()),
                        rate_locked_at: Some(now),
                        ark_address: format!("tark1linkcap{i:03}"),
                        expires_at: now + 900,
                        confs_required: 1,
                        metadata_json: meta.clone(),
                    },
                )?;
                pay_links::finish_new_invoice(c, &sid_cap, &id, None)?;
            }
            assert_eq!(
                pay_links::count_open_invoices_for_link(c, &lid_cap, now)?,
                pay_links::MAX_OPEN_INVOICES_PER_LINK
            );
            Ok(())
        })
        .await
        .unwrap();

    let single_429 = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "ret-a:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(single_429.status(), 429);
    assert_eq!(
        single_429
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("60")
    );
    let single_429_body = single_429.text().await.unwrap();
    assert!(
        single_429_body.contains("This payment page has too many open payments right now."),
        "{single_429_body}"
    );

    let direct_429 = client
        .post(format!("{base}/pay/ret-a"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("quantity", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(direct_429.status(), 429);
    assert_eq!(
        direct_429
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("60")
    );
    let direct_429_body = direct_429.text().await.unwrap();
    assert!(
        direct_429_body.contains("This payment page has too many open payments right now."),
        "{direct_429_body}"
    );

    let multi_still_ok = client
        .post(format!("{base}/pay/cart"))
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .form(&[("items", "ret-a:1,ret-b:1")])
        .send()
        .await
        .unwrap();
    assert_eq!(
        multi_still_ok.status(),
        303,
        "2-item cart must use cart pool, not ret-a per-link cap"
    );
}
