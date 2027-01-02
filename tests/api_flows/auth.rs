use crate::common::{owner_session, serve, serve_with, BACKUP_LOCK};
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::util::now_unix;

#[tokio::test]
async fn admin_status_needs_the_admin_token_and_is_hidden_without_one() {
    let client = reqwest::Client::new();

    // No admin token configured: the endpoint does not exist.
    let (base, _s, _store, _key) = serve().await;
    let hidden = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("anything")
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), 404);

    // Configured: wrong token 401, right token 200 with counters even though
    // barkd is not configured (wallet section just reports an error).
    let (base, _s, _store, store_key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    let wrong = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("nope")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    // A store API key is not an admin credential.
    let as_store = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth(&store_key)
        .send()
        .await
        .unwrap();
    assert_eq!(as_store.status(), 401);

    let ok: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["counters"]["unmatched_payments_open"], 0);
    assert_eq!(ok["counters"]["webhooks_failed"], 0);
    assert!(ok["wallet"]["error"].is_string());
    // The plain-language checklist: no wallet configured and a plain-http
    // address are both reported as problems, worst first.
    let checks = ok["checks"].as_array().expect("checks array");
    assert_eq!(checks[0]["level"], "bad");
    let level_of = |id: &str| {
        checks
            .iter()
            .find(|c| c["id"] == id)
            .map(|c| c["level"].clone())
    };
    assert_eq!(level_of("wallet"), Some(serde_json::json!("bad")));
    // The test harness serves on localhost: flagged as a warning, not an alarm.
    assert_eq!(level_of("https"), Some(serde_json::json!("warn")));
}

#[tokio::test]
async fn admin_login_session_csrf_and_logout() {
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
    let get = |path: &str, cookie: Option<String>| {
        let mut r = client
            .get(format!("{base}{path}"))
            .header("host", "localhost");
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        r.send()
    };

    // Not signed in: nothing works, and the page reports it.
    assert_eq!(
        get("/api/v1/audit-log", None)
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    let s: serde_json::Value = get("/admin/session", None)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["password_set"], true);
    assert_eq!(s["authenticated"], false);

    // Wrong password.
    let bad = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "wrong wrong wrong"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status().as_u16(), 401);

    // Right password: cookie is HttpOnly + SameSite=Strict.
    let ok = client
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "a good long password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    let set_cookie = ok.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let body: serde_json::Value = ok.json().await.unwrap();
    let csrf = body["csrf"].as_str().unwrap().to_string();

    // Reads work with the cookie alone.
    assert_eq!(
        get("/api/v1/audit-log", Some(cookie.clone()))
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // Writes need the CSRF header (and step-up password for key rotation).
    let no_csrf = client
        .post(format!("{base}/api/v1/stores/rotate-key"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .json(&serde_json::json!({ "admin_password": "a good long password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status().as_u16(), 401);
    let with_csrf = client
        .post(format!("{base}/api/v1/stores/rotate-key"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .json(&serde_json::json!({ "admin_password": "a good long password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(with_csrf.status().as_u16(), 200);
    let new_key: serde_json::Value = with_csrf.json().await.unwrap();
    assert!(new_key["api_key"].as_str().unwrap().len() > 20);

    // Logout kills the session.
    let out = client
        .post(format!("{base}/admin/logout"))
        .header("host", "localhost")
        .header("cookie", &cookie)
        .header("x-ebp-csrf", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(out.status().as_u16(), 200);
    assert_eq!(
        get("/api/v1/audit-log", Some(cookie))
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
}

/// The code an authenticator app would show for a stored secret at a 30-second step.
fn app_code(secret_b32: &str, step: i64) -> String {
    let key = easy_bitcoin_payments::totp::base32_decode(secret_b32).unwrap();
    easy_bitcoin_payments::totp::code_for_step(&key, step)
}

/// A software passkey: signs registrations and sign-ins the way a browser's passkey would.
struct SoftKey {
    pair: ring::signature::EcdsaKeyPair,
    cred_id: Vec<u8>,
    point: Vec<u8>,
}

impl SoftKey {
    fn new() -> Self {
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let point = pair.public_key().as_ref().to_vec();
        let cred_id = point[1..33].to_vec();
        SoftKey {
            pair,
            cred_id,
            point,
        }
    }

    fn id(&self) -> String {
        easy_bitcoin_payments::passkey::b64url_encode(&self.cred_id)
    }

    /// What a browser sends back to `/admin/passkeys/finish` (without the challenge and name).
    fn registration(&self, challenge_b64: &str, rp_id: &str, origin: &str) -> serde_json::Value {
        use easy_bitcoin_payments::passkey::b64url_encode as b64;
        fn head(major: u8, n: usize) -> Vec<u8> {
            if n < 24 {
                vec![(major << 5) | (n as u8)]
            } else {
                vec![(major << 5) | 24, n as u8]
            }
        }
        fn text(s: &str) -> Vec<u8> {
            let mut v = head(3, s.len());
            v.extend_from_slice(s.as_bytes());
            v
        }
        let point = &self.point;
        let mut cose = vec![0xA5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        cose.extend_from_slice(&point[1..33]);
        cose.extend_from_slice(&[0x22, 0x58, 0x20]);
        cose.extend_from_slice(&point[33..65]);
        let mut auth = ring::digest::digest(&ring::digest::SHA256, rp_id.as_bytes())
            .as_ref()
            .to_vec();
        auth.push(0x01 | 0x40 | 0x08 | 0x10); // present, new passkey, synced
        auth.extend_from_slice(&[0, 0, 0, 0]);
        auth.extend_from_slice(&[0u8; 16]);
        auth.extend_from_slice(&(self.cred_id.len() as u16).to_be_bytes());
        auth.extend_from_slice(&self.cred_id);
        auth.extend_from_slice(&cose);
        let mut att = vec![0xA3];
        att.extend(text("fmt"));
        att.extend(text("none"));
        att.extend(text("attStmt"));
        att.push(0xA0);
        att.extend(text("authData"));
        att.extend(head(2, auth.len()));
        att.extend_from_slice(&auth);
        let client = format!(
            r#"{{"type":"webauthn.create","challenge":"{challenge_b64}","origin":"{origin}","crossOrigin":false}}"#
        );
        serde_json::json!({
            "id": b64(&self.cred_id),
            "client_data_json": b64(client.as_bytes()),
            "attestation_object": b64(&att),
        })
    }

    /// What a browser sends back after `navigator.credentials.get` (a synced passkey:
    /// counter 0), with the challenge included.
    fn assertion(&self, challenge_b64: &str, rp_id: &str, origin: &str) -> serde_json::Value {
        self.assertion_uv(challenge_b64, rp_id, origin, false)
    }

    fn assertion_uv(
        &self,
        challenge_b64: &str,
        rp_id: &str,
        origin: &str,
        uv: bool,
    ) -> serde_json::Value {
        use easy_bitcoin_payments::passkey::b64url_encode as b64;
        let rng = ring::rand::SystemRandom::new();
        let mut auth = ring::digest::digest(&ring::digest::SHA256, rp_id.as_bytes())
            .as_ref()
            .to_vec();
        let mut flags = 0x01 | 0x08 | 0x10; // present, synced
        if uv {
            flags |= 0x04; // user verified
        }
        auth.push(flags);
        auth.extend_from_slice(&[0, 0, 0, 0]);
        let client = format!(
            r#"{{"type":"webauthn.get","challenge":"{challenge_b64}","origin":"{origin}","crossOrigin":false}}"#
        );
        let mut signed = auth.clone();
        signed.extend_from_slice(
            ring::digest::digest(&ring::digest::SHA256, client.as_bytes()).as_ref(),
        );
        let sig = self.pair.sign(&rng, &signed).unwrap();
        serde_json::json!({
            "challenge": challenge_b64,
            "id": b64(&self.cred_id),
            "client_data_json": b64(client.as_bytes()),
            "authenticator_data": b64(&auth),
            "signature": b64(sig.as_ref()),
        })
    }
}

fn soft_registration(challenge_b64: &str, rp_id: &str, origin: &str) -> serde_json::Value {
    SoftKey::new().registration(challenge_b64, rp_id, origin)
}

#[tokio::test]
async fn passkeys_need_the_app_code_first_are_added_and_removed_and_hold_the_app_code_on() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        public_base_url: "https://pay.example.com".to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.4.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(login.status().as_u16(), 200);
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
    let sess = Some((cookie.as_str(), csrf.as_str()));
    let json = |r: reqwest::Response| async move { r.json::<serde_json::Value>().await.unwrap() };

    // Not signed in: refused.
    let r = send("/admin/passkeys/status", None, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // The app code is off: passkeys cannot be added yet, and the page says why.
    let st = json(
        send("/admin/passkeys/status", sess, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["two_step_on"], false);
    assert_eq!(st["unavailable"], serde_json::Value::Null);
    let r = send(
        "/admin/passkeys/begin",
        sess,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(json(r).await.to_string().contains("app code first"));

    // Turn the app code on.
    let started = json(
        send(
            "/admin/2fa/start",
            sess,
            serde_json::json!({"admin_password": pw}),
        )
        .await
        .unwrap(),
    )
    .await;
    let secret = started["secret"].as_str().unwrap().to_string();
    let done = json(
        send(
            "/admin/2fa/confirm",
            sess,
            serde_json::json!({"code": app_code(&secret, step0)}),
        )
        .await
        .unwrap(),
    )
    .await;
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();

    // Adding one asks for the password and a code.
    let r = send(
        "/admin/passkeys/begin",
        sess,
        serde_json::json!({"admin_password": "nope nope nope nope", "code": codes[0]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/passkeys/begin",
        sess,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "no code, no passkey");

    // An answer made for another web address is refused and nothing is saved.
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[0]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let opts = &begun["options"];
    assert_eq!(opts["rp"]["id"], "pay.example.com");
    assert_eq!(opts["attestation"], "none");
    let challenge = opts["challenge"].as_str().unwrap().to_string();
    let mut wrong = soft_registration(&challenge, "pay.example.com", "https://evil.example.net");
    wrong["challenge"] = serde_json::json!(challenge);
    let r = send("/admin/passkeys/finish", sess, wrong).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let st = json(
        send("/admin/passkeys/status", sess, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["passkeys"].as_array().unwrap().len(), 0);

    // A good one is saved; the same request cannot be used twice.
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[1]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let challenge = begun["options"]["challenge"].as_str().unwrap().to_string();
    let mut good = soft_registration(&challenge, "pay.example.com", "https://pay.example.com");
    good["challenge"] = serde_json::json!(challenge);
    good["name"] = serde_json::json!("  Bitwarden  on my laptop ");
    let r = send("/admin/passkeys/finish", sess, good.clone())
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let saved = json(r).await;
    assert_eq!(saved["passkeys"].as_array().unwrap().len(), 1);
    assert_eq!(saved["passkeys"][0]["name"], "Bitwarden on my laptop");
    assert_eq!(saved["passkeys"][0]["synced"], true);
    let r = send("/admin/passkeys/finish", sess, good).await.unwrap();
    assert_eq!(r.status().as_u16(), 400, "a challenge works once");
    let first_id = saved["passkeys"][0]["id"].as_i64().unwrap();
    let st = json(
        send("/admin/2fa/status", sess, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["passkeys"], 1);

    // While passkeys exist the app code cannot be turned off, and the refusal
    // does not use up a code.
    let r = send(
        "/admin/2fa/disable",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[2]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(json(r)
        .await
        .to_string()
        .contains("Turn off your passkeys first"));

    // Removing one passkey needs the password and a code; an unknown one is refused.
    let r = send(
        "/admin/passkeys/remove",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[2], "id": first_id + 100}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/passkeys/remove",
        sess,
        serde_json::json!({"admin_password": pw, "id": first_id}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "no code, no removal");

    // Turn all passkeys off, then the app code can be turned off.
    let r = send(
        "/admin/passkeys/disable",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[3]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(json(r).await["passkeys"].as_array().unwrap().len(), 0);
    let r = send(
        "/admin/2fa/disable",
        sess,
        serde_json::json!({"admin_password": pw, "code": codes[4]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
}

#[tokio::test]
async fn two_step_sign_in_turns_on_gates_sign_in_and_actions_and_turns_off() {
    use std::sync::atomic::{AtomicU32, Ordering};
    // Fixed once, so a 30-second boundary passing mid-test cannot change the codes used.
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        // Each request below pretends to come from its own address so the
        // password-guessing brake (a few tries a minute per client) does not interfere.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.1.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let cookie_of = |r: &reqwest::Response| {
        r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    };

    // Sign in with the password only (two-step is off).
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(login.status().as_u16(), 200);
    let cookie = cookie_of(&login);
    let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));

    // Turning it on needs the password; a wrong one is refused.
    let r = send(
        "/admin/2fa/start",
        sess,
        serde_json::json!({"admin_password": "nope nope nope nope"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let started: serde_json::Value = send(
        "/admin/2fa/start",
        sess,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let secret = started["secret"].as_str().unwrap().to_string();
    assert!(started["uri"]
        .as_str()
        .unwrap()
        .starts_with("otpauth://totp/"));

    // Not on yet: sign-in still works without a code. A wrong code does not turn it on.
    let r = send(
        "/admin/2fa/confirm",
        sess,
        serde_json::json!({"code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let done: serde_json::Value = send(
        "/admin/2fa/confirm",
        sess,
        serde_json::json!({"code": app_code(&secret, step0)}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(done["enabled"], true);
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    assert_eq!(codes.len(), 10);

    // The session now reports it.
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
    assert_eq!(s["twofa"], true);

    // Signing in: the password alone no longer gets a session.
    let r = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers().get("set-cookie").is_none());
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["code_required"],
        true
    );
    // A wrong code, and a wrong password with a right code, are refused.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": "nope nope nope nope", "code": app_code(&secret, step0 + 1)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    // The code used to turn it on cannot be used again to sign in.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": app_code(&secret, step0)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // The next code works.
    let login = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": app_code(&secret, step0 + 1)}),
    )
    .await
    .unwrap();
    assert_eq!(login.status().as_u16(), 200);
    let cookie2 = cookie_of(&login);
    let csrf2 = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let sess2 = Some((cookie2.as_str(), csrf2.as_str()));

    // A recovery code works once.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[0]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers().get("set-cookie").is_some());
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[0]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // Protected actions ask for the code too (the sign-in code can be reused right after).
    let a = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    let r = send(
        "/admin/payout",
        sess2,
        serde_json::json!({"address": a, "admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send(
        "/admin/payout",
        sess2,
        serde_json::json!({"address": a, "admin_password": pw, "code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send("/admin/payout", sess2, serde_json::json!({"address": a, "admin_password": pw, "code": app_code(&secret, step0 + 1)}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send(
        "/admin/backup",
        sess2,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    // Refused without a code (400). Another backup test running at the same
    // moment can make it a 409 "one at a time" instead; either way no file.
    assert!(
        [400, 409].contains(&r.status().as_u16()),
        "backup without a code must be refused, got {}",
        r.status()
    );

    // Turning it off needs the password and a code, then sign-in is password-only again.
    let r = send(
        "/admin/2fa/disable",
        sess2,
        serde_json::json!({"admin_password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // The code that approved the payout change above is spent: it cannot approve
    // a second action, and that is not counted as a wrong code.
    let r = send(
        "/admin/2fa/disable",
        sess2,
        serde_json::json!({"admin_password": pw, "code": app_code(&secret, step0 + 1)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "a code approves one action");
    // A backup code is a fresh one.
    let r = send(
        "/admin/2fa/disable",
        sess2,
        serde_json::json!({"admin_password": pw, "code": codes[1]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert!(r.headers().get("set-cookie").is_some());
}

#[tokio::test]
async fn five_wrong_codes_lock_two_step_for_ten_minutes_even_for_the_right_code() {
    use easy_bitcoin_payments::totp::{self, Second};
    let (_base, state, _id, _key) = serve().await;
    state
        .db
        .call(|c| {
            let secret = totp::begin_setup(c)?;
            let key = totp::base32_decode(&secret).unwrap();
            let now = now_unix();
            totp::confirm(c, &totp::code_for_step(&key, now / 30), now)?;
            // Wrong tries up to the limit (a different step than the one just used).
            for i in 0..totp::MAX_FAILS {
                let r = totp::verify(c, "000000", now, false)?;
                assert_eq!(
                    r,
                    if i < totp::MAX_FAILS - 1 {
                        Second::Wrong
                    } else {
                        Second::Locked
                    },
                    "try {i}"
                );
            }
            // Locked: even the right code is refused...
            let good = totp::code_for_step(&key, now / 30 + 1);
            assert_eq!(totp::verify(c, &good, now, false)?, Second::Locked);
            // ...until ten minutes pass.
            let later = now + 601;
            let good_later = totp::code_for_step(&key, later / 30);
            assert_eq!(totp::verify(c, &good_later, later, false)?, Second::Ok);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn right_tries_are_free_at_the_password_brake_and_wrong_ones_are_capped() {
    // The brake lets a client make five wrong tries a minute (see ratelimit.rs). A try that
    // succeeds is given back on the screens that prove the password, so the owner doing many
    // things in a row is never held up, while wrong tries stay counted.
    let (base, state, _store_id, _key) = serve().await;
    let client = reqwest::Client::new();
    // Signing in is one counted try (a sign-in is never given back).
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
    // The "alerts moved" notice is skipped (nonsense server), so no network call is made.
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "alerts_server", "not-a-server"))
        .await
        .unwrap();
    post("/admin/alerts/enable", serde_json::json!({}))
        .await
        .unwrap();
    let right = || serde_json::json!({"admin_password": "a good long password"});
    let wrong = || serde_json::json!({"admin_password": "not the password at all"});

    // Twelve right tries in a row: all succeed, none held up.
    for i in 0..12 {
        let r = post("/admin/alerts/new-topic", right()).await.unwrap();
        assert_eq!(
            r.status().as_u16(),
            200,
            "right try {i} must not be held up"
        );
    }
    // Wrong tries still count: signed-in sessions have their own per-IP bucket
    // (isolated from unauthenticated login attempts), so all five wrong tries in
    // the minute are answered normally (400) and the sixth is refused (429)...
    for i in 0..5 {
        let r = post("/admin/alerts/new-topic", wrong()).await.unwrap();
        assert_eq!(r.status().as_u16(), 400, "wrong try {i}");
    }
    let r = post("/admin/alerts/new-topic", wrong()).await.unwrap();
    assert_eq!(r.status().as_u16(), 429, "the wrong tries are capped");
    // ...and once capped, even the right password waits: a guesser who stops at the limit and
    // then gets lucky learns nothing.
    let r = post("/admin/alerts/new-topic", right()).await.unwrap();
    assert_eq!(r.status().as_u16(), 429, "held until the window rolls");
}

#[tokio::test]
async fn the_second_step_guards_resume_the_address_lock_and_alerts_but_never_pause_and_only_when_on(
) {
    use easy_bitcoin_payments::totp;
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
    let code_of = |r: reqwest::Response| r.status().as_u16();

    // Two-step sign-in is OFF: none of these ever asks for a code.
    for (path, body) in [
        ("/admin/pause", serde_json::json!({"paused": true})),
        ("/admin/pause", serde_json::json!({"paused": false})),
        ("/admin/keylock/save", serde_json::json!({"addresses": ""})),
        ("/admin/alerts/enable", serde_json::json!({})),
        ("/admin/alerts/disable", serde_json::json!({})),
    ] {
        assert_eq!(code_of(post(path, body).await.unwrap()), 200, "{path}");
    }

    // Turn it on directly (as the setup flow would).
    let step0 = now_unix() / 30;
    let secret = state.db.call(|c| totp::begin_setup(c)).await.unwrap();
    let key = totp::base32_decode(&secret).unwrap();
    let first = totp::code_for_step(&key, step0);
    let codes = state
        .db
        .call(move |c| totp::confirm(c, &first, step0 * 30 + 1))
        .await
        .unwrap();

    // Pausing is the emergency button: no code, ever.
    assert_eq!(
        code_of(
            post("/admin/pause", serde_json::json!({"paused": true}))
                .await
                .unwrap()
        ),
        200
    );
    // Resuming asks for one.
    assert_eq!(
        code_of(
            post("/admin/pause", serde_json::json!({"paused": false}))
                .await
                .unwrap()
        ),
        400
    );
    let resume = |code: String| {
        post(
            "/admin/pause",
            serde_json::json!({"paused": false, "code": code}),
        )
    };
    assert_eq!(
        code_of(resume(totp::code_for_step(&key, step0)).await.unwrap()),
        200
    );
    // The same code does not approve a second action, and the message says what to do.
    assert_eq!(
        code_of(
            post("/admin/pause", serde_json::json!({"paused": true}))
                .await
                .unwrap()
        ),
        200
    );
    let again = resume(totp::code_for_step(&key, step0)).await.unwrap();
    assert_eq!(again.status().as_u16(), 400);
    let body: serde_json::Value = again.json().await.unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already used"),
        "{body}"
    );
    // A backup code is a fresh one.
    assert_eq!(code_of(resume(codes[0].clone()).await.unwrap()), 200);

    // The shop-address lock.
    let lock = |code: Option<String>| {
        let mut b = serde_json::json!({"addresses": "203.0.113.7"});
        if let Some(c) = code {
            b["code"] = serde_json::Value::from(c);
        }
        post("/admin/keylock/save", b)
    };
    assert_eq!(code_of(lock(None).await.unwrap()), 400);
    assert_eq!(code_of(lock(Some("000000".into())).await.unwrap()), 400);
    assert_eq!(code_of(lock(Some(codes[1].clone())).await.unwrap()), 200);

    // Alerts: turning them on with the default server needs nothing; an own
    // server and turning working alerts off ask for a code.
    assert_eq!(
        code_of(
            post("/admin/alerts/enable", serde_json::json!({}))
                .await
                .unwrap()
        ),
        200
    );
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/enable",
                serde_json::json!({"server": "https://ntfy.example.com"})
            )
            .await
            .unwrap()
        ),
        400
    );
    // A new topic name would silence alerts on the owner's phone if an attacker chose it, so it
    // asks for a code too. (The alerts server is set to nonsense so the "alerts moved" notice is
    // skipped and the test makes no network call.)
    state
        .db
        .call(|c| easy_bitcoin_payments::settings::set(c, "alerts_server", "not-a-server"))
        .await
        .unwrap();
    // M8: POST /admin/alerts/enable {} must keep the stored custom server unchanged,
    // and resetting it with {"server": ""} requires a second-step code.
    assert_eq!(
        code_of(
            post("/admin/alerts/enable", serde_json::json!({}))
                .await
                .unwrap()
        ),
        200
    );
    let kept_server = state
        .db
        .call(|c| easy_bitcoin_payments::settings::get(c, "alerts_server"))
        .await
        .unwrap();
    assert_eq!(
        kept_server.as_deref(),
        Some("not-a-server"),
        "enable {{}} must not silently reset a custom alerts server to default"
    );
    assert_eq!(
        code_of(
            post("/admin/alerts/enable", serde_json::json!({"server": ""}))
                .await
                .unwrap()
        ),
        400,
        "resetting a custom alerts server back to default requires a second step"
    );
    // M8: turning off activity or weekly summaries while alerts are on requires a code;
    // switching to a non-off activity mode needs no code.
    assert_eq!(
        code_of(
            post("/admin/alerts/activity", serde_json::json!({"mode": "off"}))
                .await
                .unwrap()
        ),
        400,
        "silencing payment activity alerts requires a code"
    );
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/activity",
                serde_json::json!({"mode": "each"})
            )
            .await
            .unwrap()
        ),
        200
    );
    assert_eq!(
        code_of(
            post("/admin/alerts/weekly", serde_json::json!({"on": false}))
                .await
                .unwrap()
        ),
        400,
        "silencing Monday weekly summary alerts requires a code"
    );
    // L6: turning off activity or weekly summaries STILL requires a second-step
    // code even while phone alerts are currently turned off (prevents pre-silencing).
    state
        .db
        .call(|c| easy_bitcoin_payments::alerts::disable(c))
        .await
        .unwrap();
    assert_eq!(
        code_of(
            post("/admin/alerts/activity", serde_json::json!({"mode": "off"}))
                .await
                .unwrap()
        ),
        400,
        "silencing activity alerts while alerts are off must still require a code (L6)"
    );
    assert_eq!(
        code_of(
            post("/admin/alerts/weekly", serde_json::json!({"on": false}))
                .await
                .unwrap()
        ),
        400,
        "silencing weekly summary while alerts are off must still require a code (L6)"
    );
    // Re-enable alerts for the remaining topic-rotation assertions below.
    state
        .db
        .call(|c| easy_bitcoin_payments::alerts::enable(c, None))
        .await
        .unwrap();
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/new-topic",
                serde_json::json!({"admin_password": "a good long password"})
            )
            .await
            .unwrap()
        ),
        400,
        "a new topic name asks for a code"
    );
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/new-topic",
                serde_json::json!({"admin_password": "a good long password", "code": codes[3]})
            )
            .await
            .unwrap()
        ),
        200
    );
    assert_eq!(
        code_of(
            post("/admin/alerts/disable", serde_json::json!({}))
                .await
                .unwrap()
        ),
        400,
        "turning working alerts off asks for a code"
    );
    assert_eq!(
        code_of(
            post(
                "/admin/alerts/disable",
                serde_json::json!({"code": codes[2]})
            )
            .await
            .unwrap()
        ),
        200
    );
    // Already off: nothing to guard.
    assert_eq!(
        code_of(
            post("/admin/alerts/disable", serde_json::json!({}))
                .await
                .unwrap()
        ),
        200
    );
}

#[tokio::test]
async fn password_change_checks_the_current_password_and_the_code_and_signs_everyone_out() {
    use easy_bitcoin_payments::totp;
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        // Each call below says which address it comes from, so the
        // password-guessing brake (a few tries a minute per client) is easy to steer.
        trust_proxy_headers: true,
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    let new_pw = "another good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let send = |path: &str, ip: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header("x-forwarded-for", ip.to_string())
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r
                .header("cookie", cookie.to_string())
                .header("x-ebp-csrf", csrf.to_string());
        }
        r.send()
    };

    let login = send(
        "/admin/login",
        "10.2.0.1",
        None,
        serde_json::json!({"password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(login.status().as_u16(), 200);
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
    let sess = Some((cookie.as_str(), csrf.as_str()));

    // A mistyped current password is a plain error (400), not "signed out" (401).
    let r = send(
        "/admin/password",
        "10.2.0.2",
        sess,
        serde_json::json!({"current": "not the password at all", "new": new_pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // A too-short new password is refused.
    let r = send(
        "/admin/password",
        "10.2.0.2",
        sess,
        serde_json::json!({"current": pw, "new": "short"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // With two-step on, the right password alone is not enough.
    let secret = state.db.call(|c| totp::begin_setup(c)).await.unwrap();
    let key = totp::base32_decode(&secret).unwrap();
    let code = totp::code_for_step(&key, step0);
    let codes = state
        .db
        .call(move |c| totp::confirm(c, &code, step0 * 30 + 1))
        .await
        .unwrap();
    let r = send(
        "/admin/password",
        "10.2.0.3",
        sess,
        serde_json::json!({"current": pw, "new": new_pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "no code");
    let r = send(
        "/admin/password",
        "10.2.0.3",
        sess,
        serde_json::json!({"current": pw, "new": new_pw, "code": "000000"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "wrong code");

    // Nothing changed: the old password still signs in (and asks for the code).
    let r = send(
        "/admin/login",
        "10.2.0.4",
        None,
        serde_json::json!({"password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["code_required"],
        true
    );

    // Right password and right code: changed, and every session is signed out.
    let r = send(
        "/admin/password",
        "10.2.0.5",
        sess,
        serde_json::json!({"current": pw, "new": new_pw, "code": totp::code_for_step(&key, step0)}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send(
        "/admin/keylock/status",
        "10.2.0.6",
        sess,
        serde_json::json!({}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401, "old session is gone");
    let r = send(
        "/admin/login",
        "10.2.0.7",
        None,
        serde_json::json!({"password": pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401, "old password no longer works");
    let r = send(
        "/admin/login",
        "10.2.0.8",
        None,
        serde_json::json!({"password": new_pw, "code": codes[0]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200, "new password works");
    let cookie2 = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf2 = r.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let sess2 = Some((cookie2.as_str(), csrf2.as_str()));

    // Unauthenticated probes to session-only braked routes fail with 401 before the brake.
    let r = send(
        "/admin/password",
        "10.2.0.98",
        None,
        serde_json::json!({"current": "x", "new": new_pw}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // The route shares the password-guessing brake (a few tries a minute per client).
    let mut last = 0;
    for _ in 0..12 {
        last = send(
            "/admin/password",
            "10.2.0.99",
            sess2,
            serde_json::json!({"current": "x", "new": new_pw}),
        )
        .await
        .unwrap()
        .status()
        .as_u16();
    }
    assert_eq!(last, 429);
}

#[tokio::test]
async fn passkeys_sign_in_approve_actions_and_backup_codes_still_work() {
    use std::sync::atomic::{AtomicU32, Ordering};
    const RP: &str = "pay.example.com";
    const ORIGIN: &str = "https://pay.example.com";
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        public_base_url: ORIGIN.to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.5.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let json = |r: reqwest::Response| async move { r.json::<serde_json::Value>().await.unwrap() };
    let cookie_of = |r: &reqwest::Response| {
        r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    };

    // Sign in (no second step yet), turn the app code on, add a passkey.
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    let cookie = cookie_of(&login);
    let csrf = json(login).await["csrf"].as_str().unwrap().to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));
    let started = json(
        send(
            "/admin/2fa/start",
            sess,
            serde_json::json!({"admin_password": pw}),
        )
        .await
        .unwrap(),
    )
    .await;
    let secret = started["secret"].as_str().unwrap().to_string();
    let done = json(
        send(
            "/admin/2fa/confirm",
            sess,
            serde_json::json!({"code": app_code(&secret, step0)}),
        )
        .await
        .unwrap(),
    )
    .await;
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    let key = SoftKey::new();
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[0]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let challenge = begun["options"]["challenge"].as_str().unwrap().to_string();
    let mut reg = key.registration(&challenge, RP, ORIGIN);
    reg["challenge"] = serde_json::json!(challenge);
    reg["name"] = serde_json::json!("Soft key");
    let r = send("/admin/passkeys/finish", sess, reg).await.unwrap();
    assert_eq!(r.status().as_u16(), 200);

    // The session page says passkeys exist.
    let st = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st["passkeys"], true);

    // Wrong password: no passkey options are handed out.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": "nope nope nope nope"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // Right password, no code: the answer offers the passkey.
    let begin_login = || async {
        let r = send("/admin/login", None, serde_json::json!({"password": pw}))
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200);
        json(r).await
    };
    let first = begin_login().await;
    assert_eq!(first["code_required"], true);
    assert_eq!(first["passkey"]["rpId"], RP);
    assert_eq!(first["passkey"]["allowCredentials"][0]["id"], key.id());
    let ch = first["passkey"]["challenge"].as_str().unwrap().to_string();

    // A passkey this server does not know is refused (400, not "signed out"), and a
    // challenge that was answered once is gone.
    let stranger = SoftKey::new();
    let r = send(
        "/admin/login/passkey",
        None,
        stranger.assertion(&ch, RP, ORIGIN),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send("/admin/login/passkey", None, key.assertion(&ch, RP, ORIGIN))
        .await
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        400,
        "a used-up challenge stays used up"
    );

    // An answer made for another web address is refused.
    let second = begin_login().await;
    let ch = second["passkey"]["challenge"].as_str().unwrap().to_string();
    let r = send(
        "/admin/login/passkey",
        None,
        key.assertion(&ch, RP, "https://evil.example.net"),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // Without ever typing the password there is nothing to answer.
    let r = send(
        "/admin/login/passkey",
        None,
        key.assertion("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", RP, ORIGIN),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // The right passkey signs in.
    let third = begin_login().await;
    let ch = third["passkey"]["challenge"].as_str().unwrap().to_string();
    let r = send("/admin/login/passkey", None, key.assertion(&ch, RP, ORIGIN))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let cookie2 = cookie_of(&r);
    let csrf2 = json(r).await["csrf"].as_str().unwrap().to_string();
    let sess2 = Some((cookie2.as_str(), csrf2.as_str()));

    // A backup code still signs in too.
    let r = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[1]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);

    // Approving a protected action with a passkey. The approval is for the session that
    // asked: another session cannot finish it.
    let sb = json(
        send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sb["options"]["rpId"], RP);
    let ch = sb["options"]["challenge"].as_str().unwrap().to_string();
    let r = send(
        "/admin/passkeys/stepup/finish",
        sess,
        key.assertion(&ch, RP, ORIGIN),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400, "another session cannot use it");
    let sb = json(
        send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    let ch = sb["options"]["challenge"].as_str().unwrap().to_string();
    let fin = json(
        send(
            "/admin/passkeys/stepup/finish",
            sess2,
            key.assertion(&ch, RP, ORIGIN),
        )
        .await
        .unwrap(),
    )
    .await;
    let ticket = format!("pk:{}", fin["ticket"].as_str().unwrap());

    // Not signed in: nothing to approve.
    let r = send("/admin/passkeys/stepup/begin", None, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // The ticket does not skip the password.
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": "nope nope nope nope", "code": ticket}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    // With the password it stands in for the code, once.
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": pw, "code": ticket}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200, "the passkey approval is accepted");
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": pw, "code": ticket}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(json(r).await.to_string().contains("already used"));
    // A made-up ticket is no better.
    let r = send(
        "/admin/passkeys/begin",
        sess2,
        serde_json::json!({"admin_password": pw, "code": "pk:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 400);

    // With no passkeys there is nothing to approve with; the backup codes still work
    // for the turn-off buttons.
    let r = send(
        "/admin/passkeys/disable",
        sess2,
        serde_json::json!({"admin_password": pw, "code": codes[2]}),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let r = send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let r = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    assert_eq!(json(r).await["passkey"], serde_json::Value::Null);
}

#[tokio::test]
async fn passkey_first_sign_in_and_approvals_require_uv_keep_fallback_and_keep_backup_password() {
    use std::sync::atomic::{AtomicU32, Ordering};
    const RP: &str = "pay.example.com";
    const ORIGIN: &str = "https://pay.example.com";
    let step0 = now_unix() / 30;
    let config = Config {
        password_hash_iterations: 1_000,
        trust_proxy_headers: true,
        public_base_url: ORIGIN.to_string(),
        ..Config::default()
    };
    let (base, state, _store_id, _key) = serve_with(config).await;
    let pw = "a good long password";
    state
        .db
        .call(move |c| easy_bitcoin_payments::admin_auth::set_password(c, pw, 1_000))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let n = AtomicU32::new(1);
    let send = |path: &str, session: Option<(&str, &str)>, body: serde_json::Value| {
        let mut r = client
            .post(format!("{base}{path}"))
            .header("host", "localhost")
            .header(
                "x-forwarded-for",
                format!("10.9.0.{}", n.fetch_add(1, Ordering::SeqCst)),
            )
            .json(&body);
        if let Some((cookie, csrf)) = session {
            r = r.header("cookie", cookie).header("x-ebp-csrf", csrf);
        }
        r.send()
    };
    let json = |r: reqwest::Response| async move { r.json::<serde_json::Value>().await.unwrap() };
    let cookie_of = |r: &reqwest::Response| {
        r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    };

    // 1. Sign in, turn on 2FA, add a passkey.
    let login = send("/admin/login", None, serde_json::json!({"password": pw}))
        .await
        .unwrap();
    let cookie = cookie_of(&login);
    let csrf = json(login).await["csrf"].as_str().unwrap().to_string();
    let sess = Some((cookie.as_str(), csrf.as_str()));
    let started = json(
        send(
            "/admin/2fa/start",
            sess,
            serde_json::json!({"admin_password": pw}),
        )
        .await
        .unwrap(),
    )
    .await;
    let secret = started["secret"].as_str().unwrap().to_string();
    let done = json(
        send(
            "/admin/2fa/confirm",
            sess,
            serde_json::json!({"code": app_code(&secret, step0)}),
        )
        .await
        .unwrap(),
    )
    .await;
    let codes: Vec<String> = done["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    let key = SoftKey::new();
    let begun = json(
        send(
            "/admin/passkeys/begin",
            sess,
            serde_json::json!({"admin_password": pw, "code": codes[0]}),
        )
        .await
        .unwrap(),
    )
    .await;
    let challenge = begun["options"]["challenge"].as_str().unwrap().to_string();
    let mut reg = key.registration(&challenge, RP, ORIGIN);
    reg["challenge"] = serde_json::json!(challenge);
    reg["name"] = serde_json::json!("Phone");
    assert_eq!(
        send("/admin/passkeys/finish", sess, reg)
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // 2. While passkey-first is off (default), passwordless sign-in is refused.
    let st_off = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_off["passkey_first"], false);
    assert_eq!(st_off["passkey_first_login"], false);
    assert_eq!(
        send("/admin/login/passkey/begin", None, serde_json::json!({}))
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );

    // 3. Turn passkey-first on.
    let mode_on = send(
        "/admin/passkeys/mode",
        sess,
        serde_json::json!({"passkey_first": true, "admin_password": pw, "code": codes[1]}),
    )
    .await
    .unwrap();
    assert_eq!(mode_on.status().as_u16(), 200);
    assert_eq!(json(mode_on).await["passkey_first"], true);

    // Unauthenticated /admin/session now advertises passkey_first_login: true.
    let st_unauth = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_unauth["authenticated"], false);
    assert_eq!(st_unauth["passkey_first"], false);
    assert_eq!(st_unauth["passkey_first_login"], true);

    // 4. Passwordless sign-in: requires UV=1, rejects UV=0, and rejects replay.
    let b1 = json(
        send("/admin/login/passkey/begin", None, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(b1["options"]["userVerification"], "required");
    let ch1 = b1["options"]["challenge"].as_str().unwrap().to_string();
    // UV=0 must be rejected.
    let r_no_uv = send(
        "/admin/login/passkey/finish",
        None,
        key.assertion_uv(&ch1, RP, ORIGIN, false),
    )
    .await
    .unwrap();
    assert_eq!(r_no_uv.status().as_u16(), 400);

    // Fresh challenge + UV=1 signs in without a password.
    let b2 = json(
        send("/admin/login/passkey/begin", None, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    let ch2 = b2["options"]["challenge"].as_str().unwrap().to_string();
    let ans2 = key.assertion_uv(&ch2, RP, ORIGIN, true);
    let r_ok = send("/admin/login/passkey/finish", None, ans2.clone())
        .await
        .unwrap();
    assert_eq!(r_ok.status().as_u16(), 200);
    let cookie2 = cookie_of(&r_ok);
    let csrf2 = json(r_ok).await["csrf"].as_str().unwrap().to_string();
    let sess2 = Some((cookie2.as_str(), csrf2.as_str()));
    // Replay of the same challenge is rejected.
    assert_eq!(
        send("/admin/login/passkey/finish", None, ans2)
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );

    // 5. Passwordless step-up (`pkf:`): requires UV=1, approves /admin/payout without password.
    let sb1 = json(
        send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(sb1["passkey_first"], true);
    assert_eq!(sb1["options"]["userVerification"], "required");
    let sch1 = sb1["options"]["challenge"].as_str().unwrap().to_string();
    // UV=0 rejected.
    assert_eq!(
        send(
            "/admin/passkeys/stepup/finish",
            sess2,
            key.assertion_uv(&sch1, RP, ORIGIN, false),
        )
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    // Fresh step-up with UV=1 -> `pkf:` ticket.
    let get_pkf_ticket = || async {
        let sb = json(
            send("/admin/passkeys/stepup/begin", sess2, serde_json::json!({}))
                .await
                .unwrap(),
        )
        .await;
        let sch = sb["options"]["challenge"].as_str().unwrap().to_string();
        let sf = json(
            send(
                "/admin/passkeys/stepup/finish",
                sess2,
                key.assertion_uv(&sch, RP, ORIGIN, true),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(sf["prefix"], "pkf:");
        format!("pkf:{}", sf["ticket"].as_str().unwrap())
    };

    let t_payout = get_pkf_ticket().await;
    let r_po = send(
        "/admin/payout",
        sess2,
        serde_json::json!({
            "address": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
            "admin_password": "",
            "code": t_payout,
        }),
    )
    .await
    .unwrap();
    assert_eq!(r_po.status().as_u16(), 200);
    // Replaying the spent `pkf:` ticket is rejected.
    assert_eq!(
        send(
            "/admin/payout",
            sess2,
            serde_json::json!({
                "address": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
                "admin_password": "",
                "code": t_payout,
            }),
        )
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    // 6. Backup download STILL requires the admin password (encryption key), even with `pkf:`.
    {
        let _one_backup_at_a_time = BACKUP_LOCK.lock().await;
        let t_bk1 = get_pkf_ticket().await;
        assert_eq!(
            send(
                "/admin/backup",
                sess2,
                serde_json::json!({"admin_password": "", "code": t_bk1}),
            )
            .await
            .unwrap()
            .status()
            .as_u16(),
            400
        );
        // With the real password + `pkf:` ticket, backup download succeeds.
        let t_bk2 = get_pkf_ticket().await;
        assert_eq!(
            send(
                "/admin/backup",
                sess2,
                serde_json::json!({"admin_password": pw, "code": t_bk2}),
            )
            .await
            .unwrap()
            .status()
            .as_u16(),
            200
        );
    }

    // 7. Option A fallback: password + recovery code still signs in while passkey-first is on.
    let r_fb = send(
        "/admin/login",
        None,
        serde_json::json!({"password": pw, "code": codes[2]}),
    )
    .await
    .unwrap();
    assert_eq!(r_fb.status().as_u16(), 200);

    // 8. Disabling all passkeys (using a `pkf:` ticket!) automatically turns passkey-first off.
    let t_off = get_pkf_ticket().await;
    let r_dis = send(
        "/admin/passkeys/disable",
        sess2,
        serde_json::json!({"admin_password": "", "code": t_off}),
    )
    .await
    .unwrap();
    assert_eq!(r_dis.status().as_u16(), 200);
    assert_eq!(json(r_dis).await["passkey_first"], false);
    let st_after = json(
        client
            .get(format!("{base}/admin/session"))
            .header("host", "localhost")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_after["passkey_first_login"], false);
}
