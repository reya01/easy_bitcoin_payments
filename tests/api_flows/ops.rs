use crate::common::{create, owner_session, serve, serve_with, BACKUP_LOCK};
use easy_bitcoin_payments::config::Config;
use tokio::net::TcpListener;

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
async fn backup_omits_ebp_key_when_env_encryption_key_is_configured() {
    let _one_backup_at_a_time = BACKUP_LOCK.lock().await;
    let config = Config {
        password_hash_iterations: 1_000,
        key_encryption_key_configured: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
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

    let r = client
        .post(format!("{base}/admin/backup"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({"admin_password": "a good long password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.headers()["x-ebp-key-included"], "false");
    let bytes = r.bytes().await.unwrap();
    let entries = easy_bitcoin_payments::backup::open(&bytes, "a good long password").unwrap();
    assert!(
        entries.iter().any(|e| e.name == "ebp.sqlite3"),
        "backup must still contain the database snapshot"
    );
    assert!(
        !entries.iter().any(|e| e.name == "ebp.key"),
        "backup must omit ebp.key when EBP_KEY_ENCRYPTION_KEY is supplied via the environment"
    );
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
    let page = include_str!("../../assets/dashboard.html");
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

    // The check page answers only the current token with its distinct secret
    // proof (not echoing the URL token), and returns 404 for everything else.
    let (token, proof) = state
        .db
        .call(|c| {
            let st = easy_bitcoin_payments::own_domain::load(c)?;
            Ok((st.token.unwrap(), st.token_proof.unwrap()))
        })
        .await
        .unwrap();
    assert_ne!(token, proof, "proof body must differ from URL token");
    let page = client
        .get(format!("{base}/.well-known/ebp-check/{token}"))
        .header("host", "pay.does-not-exist.invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(page.text().await.unwrap(), proof);
    // Relaying the valid token with a mismatched or raw-IP Host header must return 404.
    for bad_host in ["127.0.0.1", "203-0-113-7.sslip.io", "evil.example.com"] {
        let relayed = client
            .get(format!("{base}/.well-known/ebp-check/{token}"))
            .header("host", bad_host)
            .send()
            .await
            .unwrap();
        assert_eq!(
            relayed.status(),
            404,
            "mismatched Host {bad_host:?} must not harvest check proof"
        );
    }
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
