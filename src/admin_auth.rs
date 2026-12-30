//! Merchant admin login: password hashing, sessions, cookies.
//!
//! Threat model: the admin page is reachable from the internet. The only way
//! to CREATE the password is the setup wizard (protected by the one-time setup
//! code) or the `ebp admin set-password` command on the server, so a stranger
//! who finds an installed server cannot claim it. Login is rate limited, the
//! hash is slow and memory-hard (new passwords use Argon2id with OWASP's
//! 19 MiB / t=2 / p=1 settings; old PBKDF2-HMAC-SHA256 600k-round hashes are
//! still verified), the session cookie is HttpOnly + SameSite=Strict (+ Secure
//! on https), the server stores only a hash of the session token, and every
//! state-changing request must carry the session's CSRF token in a header.

use std::num::NonZeroU32;

use axum::http::{header, HeaderMap};
use rusqlite::{params, Connection, OptionalExtension};

use crate::auth::{ct_eq, hash_secret};
use crate::error::AppError;
use crate::util::{now_unix, random_hex};

/// Session cookie name. Over HTTPS it carries the `__Host-` prefix, which makes
/// the browser refuse any copy that is not Secure, host-only and Path=/ (so a
/// sibling subdomain cannot plant a session cookie). Plain http (localhost
/// testing) cannot use the prefix.
pub const COOKIE_NAME: &str = "ebp_session";
pub const COOKIE_NAME_SECURE: &str = "__Host-ebp_session";

pub fn cookie_name(secure: bool) -> &'static str {
    if secure {
        COOKIE_NAME_SECURE
    } else {
        COOKIE_NAME
    }
}

/// Is the public address https? Decides the cookie name and the Secure flag.
pub fn is_secure(public_base_url: &str) -> bool {
    public_base_url
        .trim()
        .to_ascii_lowercase()
        .starts_with("https://")
}
pub const CSRF_HEADER: &str = "x-ebp-csrf";
pub const DEFAULT_ITERATIONS: u32 = 600_000;
pub const MIN_ITERATIONS: u32 = 1_000;
pub const MIN_PASSWORD_LEN: usize = 16;
pub const MAX_PASSWORD_LEN: usize = 200;
const SESSION_ABSOLUTE_SECS: i64 = 7 * 86_400;
const SESSION_IDLE_SECS: i64 = 12 * 3_600;

/// PBKDF2-HMAC-SHA256 key derivation backed by `ring` (BoringSSL hardware-
/// accelerated SHA-256). Produces byte-for-byte identical output to the
/// standard RFC 7914 / OWASP 600k-round recipe while using ~4-5x less CPU on
/// logins and encrypted backups.
pub fn pbkdf2(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let iters = NonZeroU32::new(iterations.max(1)).expect("max(1) is always non-zero");
    let mut out = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        salt,
        password,
        &mut out,
    );
    out
}

pub fn validate_password(password: &str) -> Result<(), AppError> {
    let n = password.chars().count();
    if n < MIN_PASSWORD_LEN {
        return Err(AppError::BadRequest(format!(
            "choose a password of at least {MIN_PASSWORD_LEN} characters (a few random words works well)"
        )));
    }
    if n > MAX_PASSWORD_LEN {
        return Err(AppError::BadRequest("that password is too long".into()));
    }
    crate::weak_password::check(password)
}

/// Argon2id cost parameters for new password hashes (OWASP's 19 MiB / t=2 / p=1).
///
/// Why Argon2id: it is memory-hard, so every guess must spend RAM as well as
/// CPU, which makes GPU/ASIC cracking expensive. Its hybrid design ("id")
/// resists side channels and GPUs, and it is OWASP's recommended default.
/// Quantum computers would only halve the work per guess (Grover) while
/// memory-hardness still limits parallel speed-ups. Brief summary of
/// <https://www.onlinehashcrack.com/guides/post-quantum-crypto/post-quantum-password-hashes-argon2-fate.php>.
///
/// Verification reads the parameters from each stored PHC hash, so these can be
/// raised later without invalidating existing passwords.
const ARGON2_MEMORY_KIB: u32 = 19_456;
const ARGON2_ITERS: u32 = 2;
const ARGON2_LANES: u32 = 1;

fn argon2id() -> argon2::Argon2<'static> {
    let params = argon2::Params::new(ARGON2_MEMORY_KIB, ARGON2_ITERS, ARGON2_LANES, None)
        .expect("valid Argon2id parameters");
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
}

/// Hash a password. New hashes are Argon2id PHC strings. The `iterations`
/// argument is kept for call-site compatibility with older PBKDF2 settings
/// (and so existing tests/CLI code need no signature changes); it does not
/// weaken or control the Argon2id parameters.
pub fn hash_password(password: &str, _iterations: u32) -> String {
    use argon2::password_hash::PasswordHasher;
    argon2id()
        .hash_password(password.as_bytes())
        .expect("Argon2id hashing in memory cannot fail")
        .to_string()
}

/// Verify against both new Argon2id PHC hashes and legacy `pbkdf2-sha256$...`
/// hashes written by earlier EBP versions. Legacy hashes stay valid forever; no
/// password reset is needed when upgrading.
pub fn verify_password(password: &str, stored: &str) -> bool {
    if stored.starts_with("$argon2") {
        use argon2::password_hash::{phc::PasswordHash, PasswordVerifier};
        let Ok(parsed) = PasswordHash::new(stored) else {
            return false;
        };
        return argon2id()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
    }
    verify_legacy_pbkdf2(password, stored)
}

/// Verify an old `pbkdf2-sha256$<iterations>$<salt hex>$<hash hex>` hash.
fn verify_legacy_pbkdf2(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    let [scheme, iters, salt, hash] = parts.as_slice() else {
        return false;
    };
    if *scheme != "pbkdf2-sha256" {
        return false;
    }
    let (Ok(iters), Ok(salt)) = (iters.parse::<u32>(), hex::decode(salt)) else {
        return false;
    };
    if iters < MIN_ITERATIONS {
        return false;
    }
    let h = pbkdf2(password.as_bytes(), &salt, iters);
    ct_eq(&hex::encode(h), hash)
}

pub fn password_is_set(conn: &Connection) -> Result<bool, AppError> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM admin_account", [], |r| r.get(0))?;
    Ok(n > 0)
}

/// Create or replace the admin password. Replacing signs out every session.
pub fn set_password(conn: &Connection, password: &str, iterations: u32) -> Result<(), AppError> {
    validate_password(password)?;
    let hash = hash_password(password, iterations);
    store_password_hash(conn, &hash)
}

/// Persist a precomputed admin password hash and revoke every active session
/// atomically in one transaction (used with [`hash_password_slow`] so Argon2id
/// never blocks the single SQLite connection).
pub fn store_password_hash(conn: &Connection, hash: &str) -> Result<(), AppError> {
    // One transaction: a crash can never leave the new password in place
    // with the old sessions still signed in.
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO admin_account (id, password_hash, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET password_hash = excluded.password_hash,
                                       updated_at = excluded.updated_at",
        params![hash, now_unix()],
    )?;
    tx.execute("DELETE FROM admin_sessions", [])?;
    tx.commit()?;
    Ok(())
}

/// Hash a validated new admin password on a blocking thread via [`run_slow`]
/// (bounded to [`SLOW_CHECK_SLOTS`], off the SQLite mutex).
pub async fn hash_password_slow(
    password: zeroize::Zeroizing<String>,
    iterations: u32,
) -> Result<String, AppError> {
    validate_password(&password)?;
    run_slow(move || hash_password(&password, iterations)).await
}

/// The stored password hash, if a password has been set. Cheap: callers read
/// this inside the database lock, then run the SLOW check outside it with
/// [`verify_login`] so a flood of login attempts cannot stall the database.
pub fn stored_hash(conn: &Connection) -> Result<Option<String>, AppError> {
    Ok(conn
        .query_row(
            "SELECT password_hash FROM admin_account WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}

/// The slow part of a login check (Argon2id, or legacy PBKDF2). Does the work
/// even when no password is set, so timing does not reveal that. Run it on a
/// blocking thread, never while holding the database.
pub fn verify_login(stored: Option<&str>, password: &str) -> bool {
    match stored {
        Some(s) => verify_password(password, s),
        None => {
            // Spend a comparable password-hashing cost even when no account
            // exists so timing does not reveal whether a password is set.
            use argon2::password_hash::PasswordHasher;
            let _ = argon2id().hash_password(password.as_bytes());
            false
        }
    }
}

/// At most this many slow password checks (Argon2id / legacy PBKDF2) run at
/// once. Each takes a good fraction of a second on purpose; without a limit a
/// flood of guesses could keep a one-CPU server busy and slow down checkout.
const SLOW_CHECK_SLOTS: usize = 2;
/// How long a check waits for a free slot before giving up.
const SLOW_CHECK_WAIT_SECS: u64 = 10;
static SLOW_CHECKS: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(SLOW_CHECK_SLOTS)));

/// Run a slow password-derived-key job (a login check, opening a backup) on a
/// blocking thread, with at most [`SLOW_CHECK_SLOTS`] at once.
pub async fn run_slow<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AppError> {
    let permit = tokio::time::timeout(
        std::time::Duration::from_secs(SLOW_CHECK_WAIT_SECS),
        SLOW_CHECKS.clone().acquire_owned(),
    )
    .await
    .map_err(|_| {
        AppError::TooManyRequests(
            "The server is busy checking passwords. Wait a moment and try again.".into(),
        )
    })?
    .map_err(|_| AppError::Internal("password check unavailable".into()))?;
    // The slot travels with the work: if the caller hangs up, it is still
    // held until the check really finishes, so hang-ups cannot stack up
    // more than the allowed number of checks.
    tokio::task::spawn_blocking(move || {
        let _slot = permit;
        job()
    })
    .await
    .map_err(|_| AppError::Internal("password check failed".into()))
}

/// [`verify_login`] through [`run_slow`]: what every route uses.
/// The submitted password is wiped when the check finishes (success or not).
pub async fn verify_login_slow(stored: Option<String>, password: String) -> Result<bool, AppError> {
    let password = zeroize::Zeroizing::new(password);
    run_slow(move || verify_login(stored.as_deref(), &password)).await
}

/// Check a login attempt (hash read and verified together). Convenience for
/// tests and low-traffic callers; the login route uses the split form.
pub fn check_password(conn: &Connection, password: &str) -> Result<bool, AppError> {
    let stored = stored_hash(conn)?;
    Ok(verify_login(stored.as_deref(), password))
}

pub struct Session {
    pub token: String,
    pub csrf: String,
}

pub fn create_session(conn: &Connection) -> Result<Session, AppError> {
    let token = random_hex(32);
    let csrf = random_hex(16);
    let now = now_unix();
    // Housekeeping: drop dead sessions.
    conn.execute(
        "DELETE FROM admin_sessions WHERE expires_at <= ?1 OR last_seen <= ?2",
        params![now, now - SESSION_IDLE_SECS],
    )?;
    conn.execute(
        "INSERT INTO admin_sessions (token_hash, csrf, created_at, expires_at, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?3)",
        params![hash_secret(&token), csrf, now, now + SESSION_ABSOLUTE_SECS],
    )?;
    Ok(Session { token, csrf })
}

/// Session tokens are 32 random bytes as lower-case hex (64 chars). Reject
/// anything else before hashing/querying so fake cookies cannot flood SQLite.
fn looks_like_session_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Only refresh `admin_sessions.last_seen` once every 5 minutes (idle expiry
/// is 12 hours), avoiding a SQLite write on every parallel dashboard request.
const SESSION_TOUCH_SECS: i64 = 300;

/// The CSRF token of a live session, refreshing its idle timer at most every
/// [`SESSION_TOUCH_SECS`] seconds.
pub fn lookup_session(conn: &Connection, token: &str) -> Result<Option<String>, AppError> {
    if !looks_like_session_token(token) {
        return Ok(None);
    }
    let now = now_unix();
    let h = hash_secret(token);
    let found: Option<(String, i64)> = conn
        .query_row(
            "SELECT csrf, last_seen FROM admin_sessions
             WHERE token_hash = ?1 AND expires_at > ?2 AND last_seen > ?3",
            params![h, now, now - SESSION_IDLE_SECS],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((csrf, last_seen)) = found {
        if now - last_seen >= SESSION_TOUCH_SECS {
            conn.execute(
                "UPDATE admin_sessions SET last_seen = ?1 WHERE token_hash = ?2",
                params![now, h],
            )?;
        }
        return Ok(Some(csrf));
    }
    Ok(None)
}

pub fn delete_session(conn: &Connection, token: &str) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM admin_sessions WHERE token_hash = ?1",
        params![hash_secret(token)],
    )?;
    Ok(())
}

/// The session token from the request's Cookie header, if any.
pub fn token_from_headers(headers: &HeaderMap, secure: bool) -> Option<String> {
    let name = cookie_name(secure);
    headers.get_all(header::COOKIE).iter().find_map(|val| {
        let raw = val.to_str().ok()?;
        raw.split(';').find_map(|part| {
            let (k, v) = part.trim().split_once('=')?;
            (k == name && !v.is_empty()).then(|| v.to_string())
        })
    })
}

pub fn set_cookie_value(token: &str, secure: bool) -> String {
    format!(
        "{}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_ABSOLUTE_SECS}{}",
        cookie_name(secure),
        if secure { "; Secure" } else { "" }
    )
}

pub fn clear_cookie_value(secure: bool) -> String {
    format!(
        "{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{}",
        cookie_name(secure),
        if secure { "; Secure" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hexs(b: &[u8]) -> String {
        hex::encode(b)
    }

    #[test]
    fn pbkdf2_matches_known_vectors() {
        assert_eq!(
            hexs(&pbkdf2(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            hexs(&pbkdf2(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            hexs(&pbkdf2(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
        assert_eq!(
            hexs(&pbkdf2(
                b"passwordPASSWORDpassword",
                b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
                4096
            )),
            "348c89dbcbd32b2f32d814b8116e84cf2b17347ebc1800181c4e2a1fb8dd53e1"
        );
        // Password longer than SHA-256's 64-byte block size exercises HMAC key pre-hashing.
        assert_eq!(
            hexs(&pbkdf2(
                &[b'x'; 100],
                b"long-salt-long-salt-long-salt-long-salt-long-salt-",
                3
            )),
            "14e70e9cf5471c64c53f1675f31305ca89fe1a8005197289b7166d6f868683cf"
        );
        // Zero iterations clamps safely to 1 instead of panicking.
        assert_eq!(
            pbkdf2(b"password", b"salt", 0),
            pbkdf2(b"password", b"salt", 1)
        );
    }

    #[test]
    fn fuzz_pbkdf2_matches_reference() {
        use crate::fuzz::{cases, Rng};
        use hmac::digest::KeyInit;
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        fn reference_pbkdf2(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
            let base =
                Hmac::<Sha256>::new_from_slice(password).expect("hmac accepts any key length");
            let mut first = base.clone();
            first.update(salt);
            first.update(&1u32.to_be_bytes());
            let mut u: [u8; 32] = first.finalize().into_bytes().into();
            let mut t = u;
            for _ in 1..iterations.max(1) {
                let mut m = base.clone();
                m.update(&u);
                u = m.finalize().into_bytes().into();
                for (a, b) in t.iter_mut().zip(u.iter()) {
                    *a ^= b;
                }
            }
            t
        }

        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0x9BDF_2560, case);
            let pw = rng.bytes(160);
            let salt = rng.bytes(64);
            let iters = (rng.below(16) as u32) + 1;
            assert_eq!(
                pbkdf2(&pw, &salt, iters),
                reference_pbkdf2(&pw, &salt, iters),
                "case {case}: ring::pbkdf2 diverged from reference"
            );
        }
    }

    #[test]
    fn hash_and_verify_round_trip() {
        let h = hash_password("correct horse battery", 1_000);
        assert!(
            h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "new hashes must keep OWASP Argon2id parameters: {h}"
        );
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("correct horse batterz", &h));
        assert!(!verify_password("x", "garbage"));
        assert!(!verify_password("x", "$argon2id$malformed"));
        assert!(
            !verify_password("x", "pbkdf2-sha256$1$aa$bb"),
            "iteration floor"
        );
    }

    #[test]
    fn existing_argon2_0_5_phc_hashes_still_verify() {
        // Official RustCrypto/RFC 9106 Argon2id v=19 PHC test vectors matching
        // the exact PHC wire format produced by argon2 0.5.3, proving stored
        // admin password hashes verify unchanged after upgrading to 0.6.0.
        let kat_64m =
            "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
        let kat_256k =
            "$argon2id$v=19$m=256,t=2,p=1$c29tZXNhbHQ$nf65EOgLrQMR/uIPnA4rEsF5h7TKyQwu9U1bMCHGi/4";
        assert!(verify_password("password", kat_64m));
        assert!(!verify_password("passworx", kat_64m));
        assert!(verify_password("password", kat_256k));
        assert!(!verify_password("wrong", kat_256k));
    }

    #[test]
    fn legacy_pbkdf2_hashes_still_verify() {
        // A hash written by EBP before Argon2id keeps working unchanged.
        let salt = b"0123456789abcdef";
        let iterations = 1_000;
        let hash = pbkdf2("correct horse battery".as_bytes(), salt, iterations);
        let legacy = format!(
            "pbkdf2-sha256${iterations}${}${}",
            hex::encode(salt),
            hex::encode(hash)
        );
        assert!(!legacy.starts_with("$argon2"));
        assert!(verify_password("correct horse battery", &legacy));
        assert!(!verify_password("wrong horse battery", &legacy));
    }

    #[test]
    fn password_rules() {
        assert!(validate_password("short").is_err());
        // 15 is too short, 16 is enough (a few random words easily clears it).
        assert!(validate_password("fifteen chars!!").is_err());
        assert!(validate_password("sixteen chars!!!").is_ok());
        assert!(validate_password("long enough password").is_ok());
        // Long enough is not enough: the obvious ones are refused.
        assert!(validate_password("passwordpassword").is_err());
        assert!(validate_password("aaaaaaaaaaaaaaaa").is_err());
        assert!(validate_password("1234567890123456").is_err());
        assert!(validate_password(&"a".repeat(201)).is_err());
    }

    #[test]
    fn sessions_work_and_die() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../migrations/0009_admin_login.sql"))
            .unwrap();
        set_password(&conn, "a perfectly fine password", 1_000).unwrap();
        assert!(check_password(&conn, "a perfectly fine password").unwrap());
        assert!(!check_password(&conn, "nope nope nope nope").unwrap());
        let s = create_session(&conn).unwrap();
        assert_eq!(
            lookup_session(&conn, &s.token).unwrap(),
            Some(s.csrf.clone())
        );
        // Recent lookups skip rewriting last_seen; stale ones (>= 5m) refresh it.
        let recent = now_unix() - 60;
        conn.execute("UPDATE admin_sessions SET last_seen = ?1", params![recent])
            .unwrap();
        assert_eq!(
            lookup_session(&conn, &s.token).unwrap(),
            Some(s.csrf.clone())
        );
        let after_recent: i64 = conn
            .query_row("SELECT last_seen FROM admin_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(after_recent, recent);
        let stale = now_unix() - SESSION_TOUCH_SECS - 10;
        conn.execute("UPDATE admin_sessions SET last_seen = ?1", params![stale])
            .unwrap();
        assert_eq!(
            lookup_session(&conn, &s.token).unwrap(),
            Some(s.csrf.clone())
        );
        let after_stale: i64 = conn
            .query_row("SELECT last_seen FROM admin_sessions", [], |r| r.get(0))
            .unwrap();
        assert!(after_stale >= stale + SESSION_TOUCH_SECS);
        assert_eq!(lookup_session(&conn, "bogus").unwrap(), None);
        // A new password signs everything out.
        set_password(&conn, "another fine password", 1_000).unwrap();
        assert_eq!(lookup_session(&conn, &s.token).unwrap(), None);
        let s = create_session(&conn).unwrap();
        delete_session(&conn, &s.token).unwrap();
        assert_eq!(lookup_session(&conn, &s.token).unwrap(), None);
    }

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            "a=1; ebp_session=abc123; b=2".parse().unwrap(),
        );
        assert_eq!(token_from_headers(&h, false).as_deref(), Some("abc123"));
        // Over https only the __Host- cookie counts: a planted plain one is ignored.
        assert_eq!(token_from_headers(&h, true), None);
        h.insert(
            header::COOKIE,
            "ebp_session=planted; __Host-ebp_session=real"
                .parse()
                .unwrap(),
        );
        assert_eq!(token_from_headers(&h, true).as_deref(), Some("real"));
        let c = set_cookie_value("t", true);
        assert!(
            c.starts_with("__Host-ebp_session=t;") && c.contains("Secure") && c.contains("Path=/")
        );
        assert!(!c.contains("Domain"));
        assert!(clear_cookie_value(true).starts_with("__Host-ebp_session=;"));
        assert!(set_cookie_value("t", false).starts_with("ebp_session=t;"));
        assert!(set_cookie_value("t", true).contains("Secure"));
        assert!(set_cookie_value("t", false).contains("SameSite=Strict"));
    }

    #[test]
    fn legacy_pbkdf2_enforces_exact_iteration_floor() {
        let salt = b"0123456789abcdef";
        let pw = "correct horse battery";
        let make = |iters: u32| {
            let hash = pbkdf2(pw.as_bytes(), salt, iters);
            format!(
                "pbkdf2-sha256${iters}${}${}",
                hex::encode(salt),
                hex::encode(hash)
            )
        };
        assert!(!verify_password(pw, &make(MIN_ITERATIONS - 1)));
        assert!(verify_password(pw, &make(MIN_ITERATIONS)));
        assert!(verify_password(pw, &make(MIN_ITERATIONS + 1)));
    }

    #[test]
    fn password_length_accepts_exact_max_and_rejects_above_max() {
        let exact_max = format!("k9!mP2$x{}", "z".repeat(MAX_PASSWORD_LEN - 8));
        assert_eq!(exact_max.chars().count(), MAX_PASSWORD_LEN);
        assert!(validate_password(&exact_max).is_ok());

        let one_over = format!("{exact_max}q");
        assert_eq!(one_over.chars().count(), MAX_PASSWORD_LEN + 1);
        assert!(validate_password(&one_over).is_err());

        let two_over = format!("{exact_max}qr");
        assert_eq!(two_over.chars().count(), MAX_PASSWORD_LEN + 2);
        assert!(validate_password(&two_over).is_err());
    }

    #[test]
    fn session_token_format_and_duration_constants_are_strict() {
        assert_eq!(SESSION_ABSOLUTE_SECS, 604_800);
        assert_eq!(SESSION_IDLE_SECS, 43_200);

        let valid = "0123456789abcdef".repeat(4);
        assert_eq!(valid.len(), 64);
        assert!(looks_like_session_token(&valid));
        // Valid hex characters but wrong length.
        assert!(!looks_like_session_token(&valid[..63]));
        assert!(!looks_like_session_token(&format!("{valid}0")));
        assert!(!looks_like_session_token("deadbeef"));
        // Exact 64-byte length but non-lowercase-hex characters.
        assert!(!looks_like_session_token(&"g".repeat(64)));
        assert!(!looks_like_session_token(&"A".repeat(64)));
    }
}
