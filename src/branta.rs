//! Opt-in Branta Guardrail v2 integration (wallet-side address verification).
//!
//! When enabled by the merchant in Settings, EBP registers newly issued Ark
//! addresses and Lightning BOLT11 invoices with Branta Guardrail v2 in the
//! background so compatible customer wallets can show a verified checkmark
//! before paying.
//!
//! Hard guarantees:
//! * Off by default. When off (or when no API key is saved), EBP inserts zero
//!   outbox rows and makes zero outbound calls to Branta.
//! * Strictly asynchronous. Invoice creation, checkout rendering, payment
//!   watching, payout sweeps, and shop webhooks never wait on Branta.
//! * Zero personal data. Only the zero-knowledge derived-key ciphertext of the
//!   Ark address / BOLT11 invoice and a numeric TTL are sent — never customer
//!   names, emails, order IDs, amounts, or notes.
//! * Bill-shock protection. Pay Pages are off by default (opt-in), and a
//!   configurable monthly safety cap (default 500 registrations/month) stops
//!   further API calls once reached.
//! * No hand-rolled crypto. Derived-key encryption uses `ring::aead::AES_256_GCM`,
//!   `sha2::Sha256`, and `hmac::Hmac<Sha256>`; at-rest API key encryption uses
//!   `crate::secrets::SecretBox`.

use std::time::Duration;

use chrono::{Datelike, TimeZone, Utc};
use hmac::digest::KeyInit;
use hmac::{Hmac, Mac};
use rand::RngCore;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use rusqlite::{params, Connection};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::error::AppError;
use crate::settings;
use crate::util::now_unix;

/// Production Branta Guardrail v2 base URL (no trailing slash).
pub const DEFAULT_BASE_URL: &str = "https://guardrail.branta.pro";
/// Default monthly safety cap on Branta registrations.
pub const DEFAULT_MONTHLY_CAP: i64 = 500;
/// Minimum allowed monthly cap.
pub const MIN_MONTHLY_CAP: i64 = 1;
/// Maximum allowed monthly cap.
pub const MAX_MONTHLY_CAP: i64 = 100_000;
/// Maximum delivery attempts before a queued registration is marked failed.
const MAX_ATTEMPTS: i64 = 6;
/// HTTP timeout for every Branta API call.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// Polling interval for the background outbox worker.
const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// AAD binding for the encrypted API key stored in `settings`.
const API_KEY_AAD: &str = "branta:api_key";

const KEY_ENABLED: &str = "branta_enabled";
const KEY_API_KEY_ENC: &str = "branta_api_key_enc";
const KEY_PAY_PAGES: &str = "branta_pay_pages";
const KEY_MONTHLY_CAP: &str = "branta_monthly_cap";
const KEY_ERROR: &str = "branta_key_error";

type HmacSha256 = Hmac<Sha256>;

/// Base URL for Branta Guardrail v2. Uses `EBP_BRANTA_BASE_URL` when set
/// (for staging or local tests), otherwise production.
pub fn base_url() -> String {
    std::env::var("EBP_BRANTA_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
}

/// Optional HMAC secret from `EBP_BRANTA_HMAC_SECRET` for signing POST requests.
pub fn hmac_secret() -> Option<String> {
    std::env::var("EBP_BRANTA_HMAC_SECRET")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Current settings & usage snapshot for the Settings UI (never includes raw key).
#[derive(Debug, Clone, Serialize)]
pub struct BrantaStatus {
    pub enabled: bool,
    pub has_key: bool,
    pub key_masked: Option<String>,
    pub pay_pages: bool,
    pub monthly_cap: i64,
    pub used_this_month: i64,
    pub key_error: Option<String>,
    pub pending_count: i64,
    pub failed_count: i64,
}

/// Outcome of checking an API key against Branta's health-check endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCheck {
    Valid,
    Invalid,
    Unreachable(String),
}

pub fn is_enabled(conn: &Connection) -> Result<bool, AppError> {
    Ok(settings::get(conn, KEY_ENABLED)?.as_deref() == Some("1"))
}

pub fn pay_pages_enabled(conn: &Connection) -> Result<bool, AppError> {
    Ok(settings::get(conn, KEY_PAY_PAGES)?.as_deref() == Some("1"))
}

pub fn monthly_cap(conn: &Connection) -> Result<i64, AppError> {
    let raw = settings::get(conn, KEY_MONTHLY_CAP)?;
    let parsed = raw
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(DEFAULT_MONTHLY_CAP);
    Ok(parsed.clamp(MIN_MONTHLY_CAP, MAX_MONTHLY_CAP))
}

pub fn key_error(conn: &Connection) -> Result<Option<String>, AppError> {
    Ok(settings::get(conn, KEY_ERROR)?.filter(|s| !s.trim().is_empty()))
}

pub fn load_api_key(conn: &Connection) -> Result<Option<String>, AppError> {
    let Some(enc) = settings::get(conn, KEY_API_KEY_ENC)?.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let plain = crate::secrets::get().decrypt(&enc, API_KEY_AAD)?;
    if plain.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(plain))
    }
}

pub fn has_api_key(conn: &Connection) -> Result<bool, AppError> {
    Ok(settings::get(conn, KEY_API_KEY_ENC)?
        .filter(|s| !s.is_empty())
        .is_some())
}

/// Mask an API key for display in Settings (last 4 characters only).
pub fn mask_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.len() <= 8 {
        "••••••••".to_string()
    } else {
        let suffix: String = trimmed
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("••••••••{suffix}")
    }
}

/// Save Branta settings. `new_api_key` replaces the stored encrypted key when
/// `Some`; `None` preserves the existing key.
pub fn save_settings(
    conn: &Connection,
    enabled: bool,
    new_api_key: Option<&str>,
    pay_pages: bool,
    cap: i64,
) -> Result<(), AppError> {
    let clamped_cap = cap.clamp(MIN_MONTHLY_CAP, MAX_MONTHLY_CAP);
    if let Some(key) = new_api_key {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(AppError::BadRequest("API key cannot be empty".into()));
        }
        let enc = crate::secrets::get().encrypt(trimmed, API_KEY_AAD)?;
        settings::set(conn, KEY_API_KEY_ENC, &enc)?;
        settings::delete(conn, KEY_ERROR)?;
    }
    if enabled && !has_api_key(conn)? {
        return Err(AppError::BadRequest(
            "Add your Branta API key before turning this on.".into(),
        ));
    }
    settings::set(conn, KEY_ENABLED, if enabled { "1" } else { "0" })?;
    settings::set(conn, KEY_PAY_PAGES, if pay_pages { "1" } else { "0" })?;
    settings::set(conn, KEY_MONTHLY_CAP, &clamped_cap.to_string())?;
    if enabled {
        settings::delete(conn, KEY_ERROR)?;
    }
    Ok(())
}

/// Turn Branta off. When `clear_key` is true, also deletes the saved API key.
pub fn disable(conn: &Connection, clear_key: bool) -> Result<(), AppError> {
    settings::set(conn, KEY_ENABLED, "0")?;
    settings::delete(conn, KEY_ERROR)?;
    if clear_key {
        settings::delete(conn, KEY_API_KEY_ENC)?;
    }
    Ok(())
}

/// Unix timestamp of the start of the current UTC calendar month.
pub fn month_start_unix(now: i64) -> i64 {
    let dt = Utc.timestamp_opt(now, 0).single().unwrap_or_else(Utc::now);
    Utc.with_ymd_and_hms(dt.year(), dt.month(), 1, 0, 0, 0)
        .single()
        .map(|d| d.timestamp())
        .unwrap_or(0)
}

/// Count how many registrations succeeded in the current UTC month.
pub fn used_this_month(conn: &Connection, now: i64) -> Result<i64, AppError> {
    let start = month_start_unix(now);
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM branta_outbox WHERE status = 'registered' AND registered_at >= ?1",
        params![start],
        |r| r.get(0),
    )?;
    Ok(count)
}

pub fn status(conn: &Connection) -> Result<BrantaStatus, AppError> {
    let now = now_unix();
    let enabled = is_enabled(conn)?;
    let key = load_api_key(conn).ok().flatten();
    let has_key = key.is_some();
    let key_masked = key.as_deref().map(mask_key);
    let pay_pages = pay_pages_enabled(conn)?;
    let monthly_cap = monthly_cap(conn)?;
    let used_this_month = used_this_month(conn, now)?;
    let key_error = key_error(conn)?;
    let pending_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM branta_outbox WHERE status = 'pending'",
        [],
        |r| r.get(0),
    )?;
    let failed_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM branta_outbox WHERE status IN ('failed', 'failed_auth') AND updated_at >= ?1",
        params![now - 86_400],
        |r| r.get(0),
    )?;
    Ok(BrantaStatus {
        enabled,
        has_key,
        key_masked,
        pay_pages,
        monthly_cap,
        used_this_month,
        key_error,
        pending_count,
        failed_count,
    })
}

/// Returns true if `value` is a mainnet/testnet Ark address Branta accepts.
fn is_valid_ark(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    (lower.starts_with("ark1") || lower.starts_with("tark1")) && lower.len() >= 20
}

/// Returns true if `value` is a BOLT11 Lightning invoice Branta accepts.
fn is_valid_bolt11(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    (lower.starts_with("lnbc") || lower.starts_with("lntb") || lower.starts_with("lnbcrt"))
        && lower.len() >= 20
}

/// Queue an invoice's Ark address and/or Lightning BOLT11 for background
/// Branta registration.
///
/// This is a pure SQLite insert (zero network I/O) and a strict no-op when
/// Branta is disabled, has no saved key, or when `source == "pay_page"` and
/// Pay Pages opt-in is off.
pub fn enqueue_for_invoice(
    conn: &Connection,
    invoice_id: &str,
    source: &str,
    ark_address: Option<&str>,
    bolt11: Option<&str>,
    ttl_secs: i64,
    expires_at: i64,
) -> Result<bool, AppError> {
    if !is_enabled(conn)? || !has_api_key(conn)? {
        return Ok(false);
    }
    if source == "pay_page" && !pay_pages_enabled(conn)? {
        return Ok(false);
    }
    if key_error(conn)?.is_some() {
        return Ok(false);
    }

    let ark = ark_address.map(str::trim).filter(|s| is_valid_ark(s));
    let ln = bolt11.map(str::trim).filter(|s| is_valid_bolt11(s));
    if ark.is_none() && ln.is_none() {
        return Ok(false);
    }

    let now = now_unix();
    let dedup_key = format!("{}:{}:{}", invoice_id, ark.unwrap_or(""), ln.unwrap_or(""));
    let clamped_ttl = ttl_secs.clamp(60, 86_400);
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO branta_outbox (
            invoice_id, source, ark_address, bolt11, dedup_key,
            ttl_secs, expires_at, status, attempts, next_attempt_at,
            created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', 0, ?8, ?8, ?8)",
        params![
            invoice_id,
            source,
            ark,
            ln,
            dedup_key,
            clamped_ttl,
            expires_at,
            now
        ],
    )?;
    Ok(inserted > 0)
}

/// Best-effort async helper for route handlers: never fails the caller.
pub async fn enqueue_best_effort(
    db: &Db,
    invoice_id: String,
    source: &'static str,
    ark_address: Option<String>,
    bolt11: Option<String>,
    ttl_secs: i64,
    expires_at: i64,
) {
    let res = db
        .call(move |conn| {
            enqueue_for_invoice(
                conn,
                &invoice_id,
                source,
                ark_address.as_deref(),
                bolt11.as_deref(),
                ttl_secs,
                expires_at,
            )
        })
        .await;
    if let Err(err) = res {
        tracing::warn!(error = %err, "branta: failed to enqueue payment for verification");
    }
}

// ---------------------------------------------------------------------------
// Branta Guardrail v2 wire format & derived-key zero-knowledge encryption
// ---------------------------------------------------------------------------

/// SHA-256 of the lowercased value as 64-char uppercase hex.
/// Matches `branta-rust::extensions::to_normalized_hash`.
pub fn to_normalized_hash(value: &str) -> String {
    let digest = Sha256::digest(value.to_lowercase().as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02X}"));
    }
    out
}

/// Standard Base64 (RFC 4648 with `=` padding).
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Generate a random RFC 4122 UUID v4 string using `OsRng`.
fn random_uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Branta Guardrail v2 deterministic AES-256-GCM encryption (`zk: true`).
///
/// Uses `ring::aead::AES_256_GCM`, `sha2::Sha256`, and `hmac::Hmac<Sha256>`.
/// Matches `BrantaOps/branta-rust::v2::encryption::encrypt(value, secret, true)`.
pub fn encrypt_deterministic(value: &str, secret: &str) -> Result<String, AppError> {
    let key_data = Sha256::digest(secret.as_bytes());
    let mut mac = HmacSha256::new_from_slice(&key_data)
        .map_err(|e| AppError::Internal(format!("branta hmac init failed: {e}")))?;
    mac.update(value.as_bytes());
    let derived = mac.finalize().into_bytes();
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&derived[..12]);

    let unbound = UnboundKey::new(&AES_256_GCM, &key_data)
        .map_err(|_| AppError::Internal("branta aes key init failed".into()))?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(iv);
    let mut buf = value.as_bytes().to_vec();
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut buf)
        .map_err(|_| AppError::Internal("branta aes seal failed".into()))?;

    let mut combined = Vec::with_capacity(12 + buf.len());
    combined.extend_from_slice(&iv);
    combined.extend_from_slice(&buf);
    Ok(base64_encode(&combined))
}

/// Encrypt an Ark address or BOLT11 invoice using Branta's derived-key scheme.
pub fn encrypt_derived_destination(value: &str) -> Result<String, AppError> {
    let normalized = value.trim().to_lowercase();
    let key = to_normalized_hash(&normalized);
    encrypt_deterministic(&normalized, &key)
}

/// Compute `X-HMAC-Signature` for Branta's optional request HMAC auth.
pub fn sign_hmac(secret: &str, method: &str, url: &str, body: &str, timestamp: &str) -> String {
    let message = format!("{method}|{url}|{body}|{timestamp}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .expect("HMAC-SHA256 accepts keys of any length");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[derive(Serialize)]
struct WireDestination {
    value: String,
    primary: bool,
    zk: bool,
    #[serde(rename = "type")]
    dest_type: &'static str,
    zk_id: String,
}

#[derive(Serialize)]
struct WirePayment {
    destinations: Vec<WireDestination>,
    ttl: i32,
}

fn build_payment_json(
    ark_address: Option<&str>,
    bolt11: Option<&str>,
    ttl_secs: i64,
) -> Result<Option<String>, AppError> {
    let mut destinations = Vec::new();
    if let Some(ark) = ark_address.filter(|s| is_valid_ark(s)) {
        destinations.push(WireDestination {
            value: encrypt_derived_destination(ark)?,
            primary: true,
            zk: true,
            dest_type: "ark_address",
            zk_id: random_uuid_v4(),
        });
    }
    if let Some(ln) = bolt11.filter(|s| is_valid_bolt11(s)) {
        destinations.push(WireDestination {
            value: encrypt_derived_destination(ln)?,
            primary: destinations.is_empty(),
            zk: true,
            dest_type: "bolt11",
            zk_id: random_uuid_v4(),
        });
    }
    if destinations.is_empty() {
        return Ok(None);
    }
    let ttl = ttl_secs.clamp(60, 86_400) as i32;
    let payload = WirePayment { destinations, ttl };
    let body = serde_json::to_string(&payload)
        .map_err(|e| AppError::Internal(format!("branta json serialize failed: {e}")))?;
    Ok(Some(body))
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Check an API key against `GET {base_url}/v2/api-keys/health-check`.
pub async fn check_api_key(base_url: &str, api_key: &str) -> KeyCheck {
    let client = http_client();
    let url = format!(
        "{}/v2/api-keys/health-check",
        base_url.trim_end_matches('/')
    );
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", api_key.trim()))
        .header("X-Branta-SDK", format!("ebp/{}", crate::VERSION))
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => KeyCheck::Valid,
        Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => KeyCheck::Invalid,
        Ok(r) => KeyCheck::Unreachable(format!("Branta returned HTTP {}", r.status().as_u16())),
        Err(err) => KeyCheck::Unreachable(format!("Could not reach Branta ({err})")),
    }
}

struct OutboxRow {
    id: i64,
    ark_address: Option<String>,
    bolt11: Option<String>,
    ttl_secs: i64,
    attempts: i64,
}

fn backoff_secs(attempts: i64) -> i64 {
    match attempts {
        0 | 1 => 15,
        2 => 60,
        3 => 300,
        4 => 900,
        _ => 1800,
    }
}

/// Process due outbox rows once. Returns the number of rows registered with
/// Branta in this pass. Exposed publicly so tests can drive the worker
/// deterministically against a local mock server.
pub async fn process_once(
    db: &Db,
    client: &reqwest::Client,
    base_url: &str,
    hmac_secret: Option<&str>,
) -> Result<usize, AppError> {
    let now = now_unix();

    // Gate 1: check config + prune expired/closed rows inside a short DB call.
    let batch: Option<(String, i64, i64, Vec<OutboxRow>)> = db
        .call(move |conn| {
            if !is_enabled(conn)? || key_error(conn)?.is_some() {
                return Ok(None);
            }
            let Some(api_key) = load_api_key(conn)? else {
                return Ok(None);
            };

            // Skip rows whose invoice already expired or is no longer pending.
            conn.execute(
                "UPDATE branta_outbox
                 SET status = 'skipped_expired', updated_at = ?1
                 WHERE status = 'pending' AND expires_at <= ?1",
                params![now],
            )?;
            conn.execute(
                "UPDATE branta_outbox
                 SET status = 'skipped_closed', updated_at = ?1
                 WHERE status = 'pending'
                   AND EXISTS (
                       SELECT 1 FROM invoices i
                       WHERE i.id = branta_outbox.invoice_id AND i.status != 'pending'
                   )",
                params![now],
            )?;

            let cap = monthly_cap(conn)?;
            let used = used_this_month(conn, now)?;
            if used >= cap {
                conn.execute(
                    "UPDATE branta_outbox
                     SET status = 'skipped_cap', last_error = 'Monthly safety cap reached', updated_at = ?1
                     WHERE status = 'pending' AND next_attempt_at <= ?1",
                    params![now],
                )?;
                return Ok(None);
            }

            let mut stmt = conn.prepare(
                "SELECT id, ark_address, bolt11, ttl_secs, attempts
                 FROM branta_outbox
                 WHERE status = 'pending' AND next_attempt_at <= ?1
                 ORDER BY id ASC
                 LIMIT 10",
            )?;
            let rows = stmt
                .query_map(params![now], |r| {
                    Ok(OutboxRow {
                        id: r.get(0)?,
                        ark_address: r.get(1)?,
                        bolt11: r.get(2)?,
                        ttl_secs: r.get(3)?,
                        attempts: r.get(4)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Some((api_key, cap, used, rows)))
        })
        .await?;

    let Some((api_key, cap, mut used, rows)) = batch else {
        return Ok(0);
    };
    if rows.is_empty() {
        return Ok(0);
    }

    let url = format!("{}/v2/payments", base_url.trim_end_matches('/'));
    let mut registered = 0usize;

    for row in rows {
        if used >= cap {
            let id = row.id;
            let ts = now_unix();
            let _ = db
                .call(move |conn| {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = 'skipped_cap', last_error = 'Monthly safety cap reached', updated_at = ?2
                         WHERE id = ?1",
                        params![id, ts],
                    )?;
                    Ok(())
                })
                .await;
            continue;
        }

        let body = match build_payment_json(
            row.ark_address.as_deref(),
            row.bolt11.as_deref(),
            row.ttl_secs,
        ) {
            Ok(Some(b)) => b,
            Ok(None) => {
                let id = row.id;
                let ts = now_unix();
                let _ = db
                    .call(move |conn| {
                        conn.execute(
                            "UPDATE branta_outbox SET status = 'failed', last_error = 'no valid destination', updated_at = ?2 WHERE id = ?1",
                            params![id, ts],
                        )?;
                        Ok(())
                    })
                    .await;
                continue;
            }
            Err(err) => {
                let id = row.id;
                let ts = now_unix();
                let msg = err.to_string();
                let _ = db
                    .call(move |conn| {
                        conn.execute(
                            "UPDATE branta_outbox SET status = 'failed', last_error = ?2, updated_at = ?3 WHERE id = ?1",
                            params![id, msg, ts],
                        )?;
                        Ok(())
                    })
                    .await;
                continue;
            }
        };

        let mut req = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", api_key.trim()))
            .header("Content-Type", "application/json; charset=utf-8")
            .header("X-Branta-SDK", format!("ebp/{}", crate::VERSION));

        if let Some(secret) = hmac_secret {
            let ts_str = now_unix().to_string();
            let sig = sign_hmac(secret, "POST", &url, &body, &ts_str);
            req = req
                .header("X-HMAC-Signature", sig)
                .header("X-HMAC-Timestamp", ts_str);
        }

        let resp = req.body(body).send().await;
        let ts = now_unix();
        let id = row.id;

        match resp {
            Ok(r) if r.status().is_success() => {
                registered += 1;
                used += 1;
                db.call(move |conn| {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = 'registered', attempts = attempts + 1, last_error = NULL,
                             registered_at = ?2, updated_at = ?2
                         WHERE id = ?1",
                        params![id, ts],
                    )?;
                    Ok(())
                })
                .await?;
            }
            Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => {
                let code = r.status().as_u16();
                let msg = format!(
                    "Branta rejected the API key (HTTP {code}). Check or replace your key in Settings."
                );
                tracing::warn!(
                    status = code,
                    "branta: API key rejected; pausing background registration"
                );
                db.call(move |conn| {
                    settings::set(conn, KEY_ERROR, &msg)?;
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = 'failed_auth', attempts = attempts + 1, last_error = ?2, updated_at = ?3
                         WHERE id = ?1",
                        params![id, msg, ts],
                    )?;
                    Ok(())
                })
                .await?;
                break;
            }
            Ok(r) if r.status().is_client_error() && r.status().as_u16() != 429 => {
                let code = r.status().as_u16();
                let msg = format!("Branta returned HTTP {code}");
                tracing::warn!(status = code, "branta: non-retryable client error");
                db.call(move |conn| {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = 'failed', attempts = attempts + 1, last_error = ?2, updated_at = ?3
                         WHERE id = ?1",
                        params![id, msg, ts],
                    )?;
                    Ok(())
                })
                .await?;
            }
            Ok(r) => {
                let code = r.status().as_u16();
                let msg = format!("Branta returned HTTP {code}");
                let next_attempts = row.attempts + 1;
                let (new_status, next_at) = if next_attempts >= MAX_ATTEMPTS {
                    ("failed", ts)
                } else {
                    ("pending", ts + backoff_secs(next_attempts))
                };
                tracing::warn!(
                    status = code,
                    attempts = next_attempts,
                    "branta: transient error"
                );
                db.call(move |conn| {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = ?2, attempts = ?3, next_attempt_at = ?4, last_error = ?5, updated_at = ?6
                         WHERE id = ?1",
                        params![id, new_status, next_attempts, next_at, msg, ts],
                    )?;
                    Ok(())
                })
                .await?;
            }
            Err(err) => {
                let msg = format!("Network error: {err}");
                let next_attempts = row.attempts + 1;
                let (new_status, next_at) = if next_attempts >= MAX_ATTEMPTS {
                    ("failed", ts)
                } else {
                    ("pending", ts + backoff_secs(next_attempts))
                };
                tracing::warn!(error = %err, attempts = next_attempts, "branta: network error");
                db.call(move |conn| {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = ?2, attempts = ?3, next_attempt_at = ?4, last_error = ?5, updated_at = ?6
                         WHERE id = ?1",
                        params![id, new_status, next_attempts, next_at, msg, ts],
                    )?;
                    Ok(())
                })
                .await?;
            }
        }
    }

    Ok(registered)
}

/// Remove outbox rows older than 40 days so the table stays small while
/// preserving the full current-month usage count.
pub fn prune_old(conn: &Connection, now: i64) -> Result<usize, AppError> {
    let cutoff = now - 40 * 86_400;
    let deleted = conn.execute(
        "DELETE FROM branta_outbox WHERE updated_at < ?1",
        params![cutoff],
    )?;
    Ok(deleted)
}

/// Background worker loop spawned in `main.rs`. Completely idle when Branta is
/// disabled.
pub async fn run(db: Db) {
    let client = http_client();
    let mut stopping = crate::wake::shutdown();
    let mut last_prune = now_unix();

    loop {
        let base = base_url();
        let hmac = hmac_secret();
        if let Err(err) = process_once(&db, &client, &base, hmac.as_deref()).await {
            tracing::warn!(error = %err, "branta worker tick failed");
        }

        let now = now_unix();
        if now - last_prune >= 3600 {
            last_prune = now;
            let _ = db.call(move |conn| prune_old(conn, now)).await;
        }

        tokio::select! {
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
            _ = stopping.changed() => {
                if *stopping.borrow() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn test_db() -> Db {
        Db::open(":memory:").unwrap()
    }

    /// Cross-SDK fixed test vector from `BrantaOps/branta-rust/src/v2/encryption.rs`.
    #[test]
    fn deterministic_encryption_matches_branta_cross_sdk_vector() {
        let expected = "mPIKHc3ywVlsBHf3Lv2Rwpz2+fKE0kgUePq2m4fPIUidMuGEHVIB";
        let got = encrypt_deterministic("hello world", "my-secret").unwrap();
        assert_eq!(got, expected);
    }

    /// Derived-key fixed test vector from `BrantaOps/branta-rust/src/v2/encryption.rs`.
    #[test]
    fn derived_key_bolt11_matches_branta_cross_sdk_vector() {
        let invoice = "LNBC10U1PTestInvoice";
        assert_eq!(
            to_normalized_hash(invoice),
            "261D7974DC0541402A222AC17973D3FF412878C1C179FCD4D866094D610B4496"
        );
        let expected = "WywBRexAiHTi2mnHK/W1DIN79bF1XVhU3BdC3DWpUsdhs5NMbdyZyzWsdjfuFgIV";
        assert_eq!(encrypt_derived_destination(invoice).unwrap(), expected);
    }

    #[test]
    fn disabled_by_default_and_enqueues_nothing() {
        let db = test_db();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let _ = db; // keep helper used
        drop(conn);

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            let inserted = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_1",
                        "shop",
                        Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq"),
                        Some("lnbc100n1ptestinvoice0000000000"),
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(!inserted);

            let st = db.call(|c| status(c)).await.unwrap();
            assert!(!st.enabled);
            assert!(!st.has_key);
            assert!(!st.pay_pages);
            assert_eq!(st.monthly_cap, DEFAULT_MONTHLY_CAP);
            assert_eq!(st.pending_count, 0);
        });
    }

    #[test]
    fn encrypted_key_round_trips_and_pay_pages_is_opt_in() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            db.call(|c| save_settings(c, true, Some("branta_live_secret_9876"), false, 500))
                .await
                .unwrap();

            // Raw stored setting must be encrypted, never plaintext.
            let raw = db
                .call(|c| settings::get(c, KEY_API_KEY_ENC))
                .await
                .unwrap()
                .unwrap();
            assert!(raw.starts_with(crate::secrets::PREFIX));
            assert!(!raw.contains("branta_live_secret_9876"));

            let st = db.call(|c| status(c)).await.unwrap();
            assert!(st.enabled);
            assert!(st.has_key);
            assert_eq!(st.key_masked.as_deref(), Some("••••••••9876"));
            assert!(!st.pay_pages);

            // Shop invoice is enqueued; Pay Page invoice is skipped while pay_pages = false.
            let shop_q = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_shop",
                        "shop",
                        Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq"),
                        Some("lnbc100n1ptestinvoice0000000000"),
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(shop_q);

            let pay_page_q = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_pp",
                        "pay_page",
                        Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq"),
                        None,
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(!pay_page_q);

            // Opting Pay Pages in allows Pay Page invoices to enqueue.
            db.call(|c| save_settings(c, true, None, true, 500))
                .await
                .unwrap();
            let pay_page_q2 = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_pp",
                        "pay_page",
                        Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq"),
                        None,
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(pay_page_q2);
        });
    }

    #[test]
    fn hmac_signature_is_64_hex_chars_and_deterministic() {
        let a = sign_hmac(
            "sec",
            "POST",
            "https://guardrail.branta.pro/v2/payments",
            "{}",
            "1700000000",
        );
        let b = sign_hmac(
            "sec",
            "POST",
            "https://guardrail.branta.pro/v2/payments",
            "{}",
            "1700000000",
        );
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
