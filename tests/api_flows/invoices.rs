use crate::common::{create, owner_session, serve, serve_with, serve_with_rates};
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::invoice;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::util::now_unix;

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

/// Seconds since 1970 from the server's RFC 3339 times (UTC, "Z").
fn chrono_secs(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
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
