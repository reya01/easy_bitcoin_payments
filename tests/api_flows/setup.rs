use crate::common::{owner_session, serve_with};
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::routes::router;
use easy_bitcoin_payments::routes::AppState;
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::wallet::StubWallet;
use easy_bitcoin_payments::webhook::WebhookEmitter;
use std::sync::Arc;
use tokio::net::TcpListener;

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
async fn wizard_backup_restore_supports_env_key_mode_and_rejects_mismatched_keys() {
    use easy_bitcoin_payments::backup::{seal_with, Entry};

    let dir = std::env::temp_dir().join(format!(
        "ebp-api-env-restore-{}",
        easy_bitcoin_payments::util::random_hex(6)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let config = Config {
        database_path: dir.join("ebp.sqlite3").to_string_lossy().to_string(),
        key_encryption_key_configured: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    state
        .db
        .call(|c| {
            easy_bitcoin_payments::settings::set(c, "setup_complete", "false")?;
            easy_bitcoin_payments::settings::set(c, "setup_wallet_restored", "true")
        })
        .await
        .unwrap();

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

    // 1. A keyless backup whose DB has an undecryptable secret is rejected with a
    //    specific key-mismatch error (proving the old blanket env-key refusal is gone).
    let bad_db_path = dir.join("bad-src.sqlite3");
    let bad_db = easy_bitcoin_payments::db::Db::open(&bad_db_path.to_string_lossy()).unwrap();
    bad_db
        .call(|c| {
            let (s, _, _) = easy_bitcoin_payments::store::create(c, "OtherKey Shop", None)?;
            c.execute(
                "UPDATE stores SET webhook_secret = 'enc:v1:deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef' WHERE id = ?1",
                [&s.id],
            )?;
            c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            Ok(())
        })
        .await
        .unwrap();
    drop(bad_db);
    let bad_db_bytes = std::fs::read(&bad_db_path).unwrap();
    let keyless_wrong_secret = seal_with(
        &[Entry {
            name: "ebp.sqlite3".into(),
            data: bad_db_bytes.clone(),
        }],
        pw,
        1_000,
    )
    .unwrap();
    let r = post(body_for(pw, &keyless_wrong_secret)).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let text = r.text().await.unwrap();
    assert!(
        text.contains("could not unlock the secrets"),
        "expected wrong-env-key secret decryption error, got: {text}"
    );
    assert!(!dir.join("restore-pending").exists());

    // 2. A backup containing a different `ebp.key` is rejected with a key-mismatch error.
    let active = easy_bitcoin_payments::secrets::get().key_hex();
    let other_key = if active == "b".repeat(64) {
        "c".repeat(64)
    } else {
        "b".repeat(64)
    };
    let mismatched_key_backup = seal_with(
        &[
            Entry {
                name: "ebp.sqlite3".into(),
                data: bad_db_bytes,
            },
            Entry {
                name: "ebp.key".into(),
                data: other_key.into_bytes(),
            },
        ],
        pw,
        1_000,
    )
    .unwrap();
    let r = post(body_for(pw, &mismatched_key_backup)).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let text = r.text().await.unwrap();
    assert!(
        text.contains("does not match the encryption key"),
        "expected mismatched ebp.key error, got: {text}"
    );
    assert!(!dir.join("restore-pending").exists());

    std::fs::remove_dir_all(&dir).ok();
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
async fn adopting_a_timed_out_fresh_create_during_restore_does_not_mark_wallet_restored() {
    const WORDS: &str =
        "abandon ability able about above absent absorb abstract absurd abuse access accident";
    let restore = serde_json::json!({
        "network": "signet", "mnemonic": WORDS, "paper_copies_exist": true
    });

    // Prior timed-out attempt was a fresh `create`: adopting that wallet on a
    // subsequent restore request must NOT mark the server as wallet-restored.
    let (base, state) = serve_fresh_setup(wallet_already_there_barkd().await, true).await;
    state
        .db
        .call(|c| {
            easy_bitcoin_payments::settings::set(c, "setup_wallet_create_tried_kind", "create")
        })
        .await
        .unwrap();
    let resp = reqwest::Client::new()
        .post(format!("{base}/setup/wallet"))
        .header("host", "localhost")
        .json(&restore)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["already_exists"], true);
    assert_eq!(body["restored"], false);
    assert_eq!(body["mnemonic_source"], "not-exposed");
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
    assert!(created);
    assert!(!restored);
    assert!(!confirmed);

    // Prior timed-out attempt was a `restore`: retrying restore keeps
    // setup_wallet_restored = true while still requiring backup confirmation.
    let (base, state) = serve_fresh_setup(wallet_already_there_barkd().await, true).await;
    state
        .db
        .call(|c| {
            easy_bitcoin_payments::settings::set(c, "setup_wallet_create_tried_kind", "restore")
        })
        .await
        .unwrap();
    let resp = reqwest::Client::new()
        .post(format!("{base}/setup/wallet"))
        .header("host", "localhost")
        .json(&restore)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["already_exists"], true);
    assert_eq!(body["restored"], true);
    assert_eq!(body["mnemonic_source"], "restored");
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
    assert!(!confirmed);
}
