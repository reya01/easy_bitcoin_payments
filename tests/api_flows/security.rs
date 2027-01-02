use crate::common::{create, owner_session, serve, serve_with};
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::util::now_unix;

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
        ("checkout", include_str!("../../assets/checkout.html")),
        ("dashboard", include_str!("../../assets/dashboard.html")),
        ("setup", include_str!("../../assets/setup.html")),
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
