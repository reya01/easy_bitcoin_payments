//! Opt-in Branta Guardrail v2 integration (wallet-side address verification).
//!
//! When enabled by the merchant in Settings, EBP registers newly issued
//! Lightning BOLT11 invoices (and Ark addresses lazily only when a customer
//! views the Ark rail, or up front when Lightning is unavailable) with Branta
//! Guardrail v2 in the background so compatible customer wallets can show a
//! verified checkmark before paying.
//!
//! Hard guarantees:
//! * Off by default. When off (or when no API key is saved), EBP inserts zero
//!   outbox rows and makes zero outbound calls to Branta.
//! * Strictly asynchronous. Invoice creation, checkout rendering, payment
//!   watching, payout sweeps, and shop webhooks never wait on Branta.
//! * Zero personal data. Only the zero-knowledge derived-key ciphertext of the
//!   Ark address / BOLT11 invoice and a numeric TTL are sent — never customer
//!   names, emails, order IDs, amounts, or notes.
//! * Bill-shock protection. Pay Pages are off by default (opt-in), a
//!   toggleable minimum payment size (default ON at 10,000 sats) skips tiny
//!   payments, Ark is registered lazily only if the buyer opens Ark, and a
//!   configurable monthly safety cap (default 500 billable destination codes)
//!   stops further API calls once reached.
//! * Uses the official `branta` Rust SDK (Guardrail v2) for zero-knowledge
//!   destination encryption, the wire format, health checks, and HMAC signing;
//!   there is no custom crypto implementation here. Play-money (`test`)
//!   servers use Branta Staging; real-money (`live`) servers use Production.
//! * At-rest API key encryption uses `crate::secrets::SecretBox`.

use std::sync::OnceLock;
use std::time::Duration;

use branta::{
    BrantaApiOptions, BrantaEnvironment, BrantaError, BrantaService, DestinationType,
    PaymentBuilder,
};
use chrono::{Datelike, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use tokio::sync::Notify;

use crate::db::Db;
use crate::error::AppError;
use crate::settings;
use crate::util::now_unix;

/// Default monthly safety cap on Branta billable destination registrations.
pub const DEFAULT_MONTHLY_CAP: i64 = 500;
/// Minimum allowed monthly cap.
pub const MIN_MONTHLY_CAP: i64 = 1;
/// Maximum allowed monthly cap.
pub const MAX_MONTHLY_CAP: i64 = 100_000;
/// Default hourly velocity safety cap on billable Branta registrations so an
/// automated flood cannot burn a full monthly budget in minutes.
pub const DEFAULT_HOURLY_CAP: i64 = 60;
/// Ceiling for auto-scaled hourly velocity caps even when `monthly_cap` is large.
pub const MAX_HOURLY_CAP: i64 = 500;
/// Ceiling for hourly registrations coming from public opt-in Pay Pages.
pub const MAX_PAY_PAGE_HOURLY_CAP: i64 = 20;
/// Maximum accepted length of a Branta API key.
pub const MAX_API_KEY_LEN: usize = 512;
/// Default minimum invoice size in sats for Branta registration (enabled by default).
pub const DEFAULT_MIN_SATS: i64 = 10_000;
/// Lowest configurable minimum invoice threshold in sats.
pub const MIN_THRESHOLD_SATS: i64 = 1;
/// Highest configurable minimum invoice threshold in sats.
pub const MAX_THRESHOLD_SATS: i64 = crate::invoice::MAX_INVOICE_SATS;
/// Maximum delivery attempts for retryable failures (connection refused / HTTP 429).
const MAX_ATTEMPTS: i64 = 6;
/// Polling interval for the background outbox worker while work is pending.
const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Longer safety-net sleep when Branta is disabled or has zero pending outbox
/// rows (still woken immediately via `wake_worker()` on settings save or enqueue).
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(60);
/// Wall-clock timeout around `BrantaService::add_payment` so a stalled upstream
/// connection can never freeze the outbox worker indefinitely.
const ADD_PAYMENT_TIMEOUT: Duration = Duration::from_secs(15);
/// Wall-clock timeout around `BrantaService::is_api_key_valid` in Settings.
const CHECK_KEY_TIMEOUT: Duration = Duration::from_secs(10);
/// Worker cooldown after HTTP 429 (ignores incoming invoice wakes during cooldown).
const COOLDOWN_429_SECS: u64 = 30;
/// Worker cooldown after an ambiguous 5xx or timeout.
const COOLDOWN_5XX_SECS: u64 = 15;
/// Retention window (24 h) for `skipped_*` outbox rows (not needed for monthly counts).
const SKIPPED_RETENTION_SECS: i64 = 86_400;
/// Maximum rows deleted per chunk in `prune_old` to keep SQLite lock holds short.
const PRUNE_CHUNK_LIMIT: i64 = 500;
/// AAD binding for the encrypted API key stored in `settings`.
const API_KEY_AAD: &str = "branta:api_key";

const KEY_ENABLED: &str = "branta_enabled";
const KEY_API_KEY_ENC: &str = "branta_api_key_enc";
const KEY_PAY_PAGES: &str = "branta_pay_pages";
const KEY_MONTHLY_CAP: &str = "branta_monthly_cap";
const KEY_MIN_SATS_ENABLED: &str = "branta_min_sats_enabled";
const KEY_MIN_SATS: &str = "branta_min_sats";
const KEY_ERROR: &str = "branta_key_error";
const KEY_HOURLY_ALERT_AT: &str = "branta_hourly_alert_at";

fn worker_notify() -> &'static Notify {
    static NOTIFY: OnceLock<Notify> = OnceLock::new();
    NOTIFY.get_or_init(Notify::new)
}

/// Wake the background Branta worker right away so newly queued destinations
/// (especially lazy Ark registrations when a customer taps the Ark tab) are
/// sent without waiting for the next polling tick.
pub fn wake_worker() {
    worker_notify().notify_one();
}

/// Branta environment for the server's mode: play-money (`test`) servers use
/// the free staging sandbox; real-money (`live`) servers use production.
pub fn environment_for_mode(mode: &str) -> BrantaEnvironment {
    if mode == "live" {
        BrantaEnvironment::Production
    } else {
        BrantaEnvironment::Staging
    }
}

/// Optional HMAC secret from `EBP_BRANTA_HMAC_SECRET` for signing POST requests
/// (needed when the Branta platform has Require HMAC turned on).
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
    pub hourly_cap: i64,
    pub pay_page_monthly_cap: i64,
    pub pay_page_hourly_cap: i64,
    pub min_sats_enabled: bool,
    pub min_sats: i64,
    pub used_this_month: i64,
    pub used_last_hour: i64,
    pub pay_page_used_this_month: i64,
    pub pay_page_used_last_hour: i64,
    pub key_error: Option<String>,
    pub pending_count: i64,
    pub sending_count: i64,
    pub failed_count: i64,
}

/// Outcome of checking an API key against Branta's health-check endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCheck {
    Valid,
    Invalid,
    Unreachable(String),
}

/// Effective hourly velocity cap derived from the configured `monthly_cap`.
/// For the default 500/mo cap this is 60/hr (~$1.20/hr max burn), giving the
/// owner hours to react to an automated spike; higher monthly caps scale to
/// `monthly_cap / 10` capped at `MAX_HOURLY_CAP` (500/hr).
pub fn hourly_cap_for_monthly(monthly_cap: i64) -> i64 {
    let m = monthly_cap.max(1);
    if m <= DEFAULT_HOURLY_CAP {
        m
    } else {
        (m / 10).clamp(DEFAULT_HOURLY_CAP, MAX_HOURLY_CAP)
    }
}

/// Maximum monthly Branta codes public opt-in Pay Pages may consume (20% of
/// `monthly_cap`, floor 10, never above `monthly_cap`) so public pages cannot
/// exhaust the shop/manual invoice budget.
pub fn pay_page_monthly_subcap(monthly_cap: i64) -> i64 {
    let m = monthly_cap.max(1);
    ((m.saturating_mul(20)) / 100).max(10).min(m)
}

/// Maximum hourly Branta codes public opt-in Pay Pages may consume.
pub fn pay_page_hourly_subcap(monthly_cap: i64) -> i64 {
    pay_page_monthly_subcap(monthly_cap)
        .min(MAX_PAY_PAGE_HOURLY_CAP)
        .min(hourly_cap_for_monthly(monthly_cap))
}

/// Lightweight 5-state summary for the Home dashboard status poll: avoids
/// decrypting the stored API key and running 4 outbox aggregate queries on
/// every 30-second Home refresh.
pub fn home_summary(conn: &Connection, mode: &str) -> &'static str {
    let enabled = is_enabled(conn).unwrap_or(false);
    if enabled {
        if key_error(conn).ok().flatten().is_some() || !has_api_key(conn).unwrap_or(false) {
            "on_problem"
        } else if mode == "live" {
            "on_production"
        } else {
            "on_staging"
        }
    } else if has_api_key(conn).unwrap_or(false) {
        "off_key_saved"
    } else {
        "off"
    }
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

/// Whether the minimum invoice size filter is active. Defaults to `true` (on)
/// when unset so tiny payments do not consume per-code Branta fees.
pub fn min_sats_enabled(conn: &Connection) -> Result<bool, AppError> {
    Ok(settings::get(conn, KEY_MIN_SATS_ENABLED)?.as_deref() != Some("0"))
}

/// Configured minimum invoice size in sats (defaults to `DEFAULT_MIN_SATS`).
pub fn min_sats(conn: &Connection) -> Result<i64, AppError> {
    let raw = settings::get(conn, KEY_MIN_SATS)?;
    let parsed = raw
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(DEFAULT_MIN_SATS);
    Ok(parsed.clamp(MIN_THRESHOLD_SATS, MAX_THRESHOLD_SATS))
}

pub fn key_error(conn: &Connection) -> Result<Option<String>, AppError> {
    Ok(settings::get(conn, KEY_ERROR)?.filter(|s| !s.trim().is_empty()))
}

pub fn load_api_key(conn: &Connection) -> Result<Option<zeroize::Zeroizing<String>>, AppError> {
    let Some(enc) = settings::get(conn, KEY_API_KEY_ENC)?.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let plain = zeroize::Zeroizing::new(crate::secrets::get().decrypt(&enc, API_KEY_AAD)?);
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
        if trimmed.len() > MAX_API_KEY_LEN {
            return Err(AppError::BadRequest("API key is too long.".into()));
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

/// Save the toggleable minimum invoice size filter for Branta registration.
pub fn save_min_sats(
    conn: &Connection,
    enabled: bool,
    threshold_sats: i64,
) -> Result<(), AppError> {
    let clamped = threshold_sats.clamp(MIN_THRESHOLD_SATS, MAX_THRESHOLD_SATS);
    settings::set(conn, KEY_MIN_SATS_ENABLED, if enabled { "1" } else { "0" })?;
    settings::set(conn, KEY_MIN_SATS, &clamped.to_string())?;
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct UsageCounts {
    month: i64,
    hour: i64,
    pay_page_month: i64,
    pay_page_hour: i64,
}

/// Count all four billable Branta destination windows (`month`, rolling `hour`,
/// and their `pay_page` subsets) in a single scan over `branta_outbox`, bounded
/// by `min(month_start, hour_cutoff)` so the first hour of a new UTC month still
/// counts rolling-hour usage accurately. `sending` and `failed_ambiguous` rows
/// are counted conservatively because Branta may have billed them before failure.
fn usage_counts(conn: &Connection, now: i64) -> Result<UsageCounts, AppError> {
    let month_start = month_start_unix(now);
    let hour_cutoff = now.saturating_sub(3_600);
    let earliest = month_start.min(hour_cutoff);
    conn.query_row(
        "SELECT
             COALESCE(SUM(CASE
                 WHEN (status = 'registered' AND registered_at >= ?2)
                   OR (status IN ('sending', 'failed_ambiguous') AND updated_at >= ?2)
                 THEN (ark_address IS NOT NULL) + (bolt11 IS NOT NULL)
                 ELSE 0
             END), 0),
             COALESCE(SUM(CASE
                 WHEN (status = 'registered' AND registered_at >= ?3)
                   OR (status IN ('sending', 'failed_ambiguous') AND updated_at >= ?3)
                 THEN (ark_address IS NOT NULL) + (bolt11 IS NOT NULL)
                 ELSE 0
             END), 0),
             COALESCE(SUM(CASE
                 WHEN source = 'pay_page'
                  AND ((status = 'registered' AND registered_at >= ?2)
                    OR (status IN ('sending', 'failed_ambiguous') AND updated_at >= ?2))
                 THEN (ark_address IS NOT NULL) + (bolt11 IS NOT NULL)
                 ELSE 0
             END), 0),
             COALESCE(SUM(CASE
                 WHEN source = 'pay_page'
                  AND ((status = 'registered' AND registered_at >= ?3)
                    OR (status IN ('sending', 'failed_ambiguous') AND updated_at >= ?3))
                 THEN (ark_address IS NOT NULL) + (bolt11 IS NOT NULL)
                 ELSE 0
             END), 0)
         FROM branta_outbox
         WHERE (status = 'registered' AND registered_at >= ?1)
            OR (status IN ('sending', 'failed_ambiguous') AND updated_at >= ?1)",
        params![earliest, month_start, hour_cutoff],
        |r| {
            Ok(UsageCounts {
                month: r.get(0)?,
                hour: r.get(1)?,
                pay_page_month: r.get(2)?,
                pay_page_hour: r.get(3)?,
            })
        },
    )
    .map_err(AppError::from)
}

/// Count billable Branta destination registrations in the current UTC month.
/// A single outbox row can hold two destinations (Ark + BOLT11), and Branta
/// prices per destination, so count destinations — not rows. `sending` and
/// `failed_ambiguous` (5xx / timeout) rows are counted conservatively too: the
/// request may have been billed even though confirmation failed.
pub fn used_this_month(conn: &Connection, now: i64) -> Result<i64, AppError> {
    Ok(usage_counts(conn, now)?.month)
}

/// Count billable Branta destination registrations in the rolling last hour.
pub fn used_last_hour(conn: &Connection, now: i64) -> Result<i64, AppError> {
    Ok(usage_counts(conn, now)?.hour)
}

/// Queue at most one `branta_hourly_cap` phone alert per hour when the hourly
/// velocity cap trips during a flood.
fn maybe_queue_hourly_cap_alert(conn: &Connection, now: i64) {
    let last = settings::get(conn, KEY_HOURLY_ALERT_AT)
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    if now.saturating_sub(last) >= 3_600 {
        let _ = settings::set(conn, KEY_HOURLY_ALERT_AT, &now.to_string());
        let _ = crate::alerts::queue_notice(conn, "branta_hourly_cap");
    }
}

pub fn status(conn: &Connection) -> Result<BrantaStatus, AppError> {
    let now = now_unix();
    let enabled = is_enabled(conn)?;
    let (key, decrypt_error) = match load_api_key(conn) {
        Ok(k) => (k, None),
        Err(_) => (
            None,
            Some("Could not decrypt the saved Branta API key with this server's encryption key. Save a new key in Settings to resume.".to_string()),
        ),
    };
    let has_key = key.is_some();
    let key_masked = key.as_ref().map(|k| mask_key(k.as_str()));
    let pay_pages = pay_pages_enabled(conn)?;
    let monthly_cap = monthly_cap(conn)?;
    let hourly_cap = hourly_cap_for_monthly(monthly_cap);
    let pay_page_monthly_cap = pay_page_monthly_subcap(monthly_cap);
    let pay_page_hourly_cap = pay_page_hourly_subcap(monthly_cap);
    let min_sats_enabled = min_sats_enabled(conn)?;
    let min_sats = min_sats(conn)?;
    let usage = usage_counts(conn, now)?;
    let used_this_month = usage.month;
    let used_last_hour = usage.hour;
    let pay_page_used_this_month = usage.pay_page_month;
    let pay_page_used_last_hour = usage.pay_page_hour;
    let key_error = key_error(conn)?.or(decrypt_error);
    let pending_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM branta_outbox WHERE status = 'pending' AND expires_at > ?1",
        params![now],
        |r| r.get(0),
    )?;
    // Only count rows that have been stuck in `sending` for at least 60 seconds
    // (ignoring normal in-flight HTTP calls) and within the last 24 hours
    // (matching `failed_count` so a single interrupted send does not warn for 40 days).
    let sending_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM branta_outbox WHERE status = 'sending' AND updated_at <= ?1 AND updated_at >= ?2",
        params![now - 60, now - 86_400],
        |r| r.get(0),
    )?;
    let failed_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM branta_outbox WHERE status IN ('failed', 'failed_ambiguous', 'failed_auth') AND updated_at >= ?1",
        params![now - 86_400],
        |r| r.get(0),
    )?;
    Ok(BrantaStatus {
        enabled,
        has_key,
        key_masked,
        pay_pages,
        monthly_cap,
        hourly_cap,
        pay_page_monthly_cap,
        pay_page_hourly_cap,
        min_sats_enabled,
        min_sats,
        used_this_month,
        used_last_hour,
        pay_page_used_this_month,
        pay_page_used_last_hour,
        key_error,
        pending_count,
        sending_count,
        failed_count,
    })
}

/// Map an `invoices.source` database value (`"shop"`, `"manual"`, `"pay_link"`)
/// to its Branta outbox source label (`"shop"`, `"invoice"`, `"pay_page"`).
pub fn source_for_invoice_source(db_source: &str) -> &'static str {
    match db_source {
        "manual" => "invoice",
        "pay_link" => "pay_page",
        _ => "shop",
    }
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

/// Choose the initial destination(s) to register at invoice creation time:
/// when a valid Lightning BOLT11 invoice is present, register only Lightning up
/// front (1 billable code) because checkout opens on Lightning by default;
/// Ark is registered lazily only if the customer actually opens the Ark rail
/// (`GET /i/{id}/qr/ark.svg`). When Lightning is unavailable, register the Ark
/// address immediately since checkout opens directly on Ark.
pub fn initial_destinations<'a>(
    ark_address: Option<&'a str>,
    bolt11: Option<&'a str>,
) -> (Option<&'a str>, Option<&'a str>) {
    let ln = bolt11.map(str::trim).filter(|s| is_valid_bolt11(s));
    if ln.is_some() {
        (None, ln)
    } else {
        (ark_address.map(str::trim).filter(|s| is_valid_ark(s)), None)
    }
}

/// Queue an invoice's Ark address and/or Lightning BOLT11 for background
/// Branta registration.
///
/// This is a pure SQLite insert (zero network I/O) and a strict no-op when
/// Branta is disabled, has no saved key, when `source == "pay_page"` and
/// Pay Pages opt-in is off, when the minimum sats filter is on and
/// `amount_sats` is below the configured minimum, or when the monthly cap,
/// hourly velocity cap, or Pay Page sub-cap is already exhausted.
#[allow(clippy::too_many_arguments)]
pub fn enqueue_for_invoice(
    conn: &Connection,
    invoice_id: &str,
    source: &str,
    amount_sats: i64,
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
    if min_sats_enabled(conn)? && amount_sats < min_sats(conn)? {
        return Ok(false);
    }
    if key_error(conn)?.is_some() {
        return Ok(false);
    }

    let now = now_unix();
    let cap = monthly_cap(conn)?;
    // Short-circuit BEFORE inserting into `branta_outbox` once any cap is full
    // so an attacker flood cannot bloat `branta_outbox` or wake the worker.
    let usage = usage_counts(conn, now)?;
    if usage.month >= cap {
        return Ok(false);
    }
    if usage.hour >= hourly_cap_for_monthly(cap) {
        maybe_queue_hourly_cap_alert(conn, now);
        return Ok(false);
    }
    if source == "pay_page"
        && (usage.pay_page_month >= pay_page_monthly_subcap(cap)
            || usage.pay_page_hour >= pay_page_hourly_subcap(cap))
    {
        return Ok(false);
    }

    let ark = ark_address.map(str::trim).filter(|s| is_valid_ark(s));
    let ln = bolt11.map(str::trim).filter(|s| is_valid_bolt11(s));
    if ark.is_none() && ln.is_none() {
        return Ok(false);
    }

    // When lazily registering Ark alone (e.g. via `GET /i/{id}/qr/ark.svg`),
    // skip if this invoice's Ark address was already queued or registered in
    // either an Ark-only row or a pre-upgrade combined `(ark, bolt11)` row.
    if let (Some(ark_addr), None) = (ark, ln) {
        let already_has_ark: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM branta_outbox WHERE invoice_id = ?1 AND ark_address = ?2)",
            params![invoice_id, ark_addr],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )?;
        if already_has_ark {
            return Ok(false);
        }
    }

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
    if inserted > 0 {
        wake_worker();
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Best-effort async helper for route handlers: never fails the caller.
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_best_effort(
    db: &Db,
    invoice_id: String,
    source: &'static str,
    amount_sats: i64,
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
                amount_sats,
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

/// Best-effort async helper for invoice creation handlers: registers only
/// Lightning up front when a BOLT11 invoice is present (leaving Ark to register
/// lazily if the buyer opens Ark on checkout), or Ark immediately when
/// Lightning is unavailable.
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_initial_best_effort(
    db: &Db,
    invoice_id: String,
    source: &'static str,
    amount_sats: i64,
    ark_address: Option<String>,
    bolt11: Option<String>,
    ttl_secs: i64,
    expires_at: i64,
) {
    let (ark, ln) = initial_destinations(ark_address.as_deref(), bolt11.as_deref());
    enqueue_best_effort(
        db,
        invoice_id,
        source,
        amount_sats,
        ark.map(str::to_string),
        ln.map(str::to_string),
        ttl_secs,
        expires_at,
    )
    .await;
}

// ---------------------------------------------------------------------------
// Official Branta Rust SDK integration
// ---------------------------------------------------------------------------

fn sdk_service(
    environment: BrantaEnvironment,
    api_key: &str,
    hmac_secret: Option<&str>,
) -> BrantaService {
    let mut options = BrantaApiOptions::new(environment);
    options.api_key = Some(api_key.trim().to_string());
    options.hmac_secret = hmac_secret
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    BrantaService::new(options)
}

/// Build a Branta payment with the official SDK builder. The SDK encrypts each
/// derived-key destination and chooses the wire shape itself.
fn build_payment(
    ark_address: Option<&str>,
    bolt11: Option<&str>,
    ttl_secs: i64,
) -> Option<branta::Payment> {
    let mut builder = PaymentBuilder::new();
    let mut any = false;
    if let Some(ark) = ark_address.filter(|s| is_valid_ark(s)) {
        builder = builder.add_destination(ark, Some(DestinationType::ArkAddress));
        any = true;
    }
    if let Some(ln) = bolt11.filter(|s| is_valid_bolt11(s)) {
        builder = builder.add_destination(ln, Some(DestinationType::Bolt11));
        any = true;
    }
    if !any {
        return None;
    }
    let ttl = ttl_secs.clamp(60, 86_400) as i32;
    Some(builder.set_ttl(ttl).build())
}

/// Disambiguate a `false` return from `BrantaService::is_api_key_valid`: the
/// SDK collapses non-2xx HTTP statuses into `Ok(false)`, which would otherwise
/// report temporary HTTP 429/5xx outages as a rejected API key.
async fn classify_non_ok_health_check(environment: BrantaEnvironment, api_key: &str) -> KeyCheck {
    let base = if environment == BrantaEnvironment::Production {
        "https://guardrail.branta.pro"
    } else if environment == BrantaEnvironment::Staging {
        "https://staging.guardrail.branta.pro"
    } else if environment == BrantaEnvironment::Localhost {
        "http://localhost:3000"
    } else {
        return KeyCheck::Invalid;
    };
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(CHECK_KEY_TIMEOUT)
        .build()
    else {
        return KeyCheck::Invalid;
    };
    let url = format!("{base}/v2/api-keys/health-check");
    let req = client.get(&url).bearer_auth(api_key.trim()).send();
    let Ok(res) = tokio::time::timeout(CHECK_KEY_TIMEOUT, req).await else {
        return KeyCheck::Unreachable("Branta did not respond in time".into());
    };
    match res {
        Ok(resp) => match resp.status().as_u16() {
            200..=299 => KeyCheck::Valid,
            401 | 403 => KeyCheck::Invalid,
            429 => KeyCheck::Unreachable("Branta is rate-limiting requests (HTTP 429)".into()),
            code => KeyCheck::Unreachable(format!("Branta returned HTTP {code}")),
        },
        Err(err) => KeyCheck::Unreachable(format!("Could not reach Branta ({err})")),
    }
}

/// Check an API key through the official SDK's `is_api_key_valid` call.
pub async fn check_api_key(environment: BrantaEnvironment, api_key: &str) -> KeyCheck {
    let service = sdk_service(environment, api_key, None);
    let Ok(res) = tokio::time::timeout(CHECK_KEY_TIMEOUT, service.is_api_key_valid(None)).await
    else {
        return KeyCheck::Unreachable("Branta did not respond in time".into());
    };
    match res {
        Ok(true) => KeyCheck::Valid,
        Err(BrantaError::Unauthorized) => KeyCheck::Invalid,
        Err(BrantaError::RequestFailed { status }) if status == 401 || status == 403 => {
            KeyCheck::Invalid
        }
        Err(BrantaError::RequestFailed { status: 429 }) => {
            KeyCheck::Unreachable("Branta is rate-limiting requests (HTTP 429)".into())
        }
        Err(BrantaError::RequestFailed { status }) => {
            KeyCheck::Unreachable(format!("Branta returned HTTP {status}"))
        }
        Ok(false) => classify_non_ok_health_check(environment, api_key).await,
        Err(BrantaError::Transport(err)) => {
            KeyCheck::Unreachable(format!("Could not reach Branta ({err})"))
        }
        Err(err) => KeyCheck::Unreachable(err.to_string()),
    }
}

/// Ensure covering indexes exist on `branta_outbox` so lazy `/qr/ark.svg` dedup
/// checks, worker priority ordering, and `prune_old` cleanup never full-scan up
/// to 40 days of outbox rows on a 1 GB VPS.
pub fn ensure_outbox_index(conn: &Connection) -> Result<(), rusqlite::Error> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'branta_outbox')",
        [],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )?;
    if has_table {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_branta_outbox_invoice_dest
             ON branta_outbox (invoice_id, ark_address, bolt11);
             CREATE INDEX IF NOT EXISTS idx_branta_outbox_updated_at
             ON branta_outbox (updated_at);",
        )?;
    }
    Ok(())
}

struct OutboxRow {
    id: i64,
    source: String,
    ark_address: Option<String>,
    bolt11: Option<String>,
    ttl_secs: i64,
    attempts: i64,
}

enum BatchGate {
    Disabled,
    Idle,
    PausedAtCap,
    Backoff(u64),
    Ready {
        api_key: zeroize::Zeroizing<String>,
        rows: Vec<OutboxRow>,
    },
}

enum RowGate {
    StopBatch,
    SkipRow,
    Send,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TickResult {
    registered: usize,
    has_more: bool,
    cooldown_secs: u64,
    idle: bool,
    next_sleep_secs: Option<u64>,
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

fn mark_skipped_cap(conn: &Connection, id: i64, reason: &str, ts: i64) -> Result<(), AppError> {
    conn.execute(
        "UPDATE branta_outbox
         SET status = 'skipped_cap', last_error = ?2, updated_at = ?3
         WHERE id = ?1 AND status = 'pending'",
        params![id, reason, ts],
    )?;
    Ok(())
}

async fn retry_db_write<M, F>(
    db: &Db,
    fallback_msg: &'static str,
    mut make_op: M,
) -> Result<(), AppError>
where
    M: FnMut() -> F,
    F: FnOnce(&mut Connection) -> Result<(), AppError> + Send + 'static,
{
    let mut last_err = None;
    for _ in 0..3 {
        match db.call(make_op()).await {
            Ok(()) => return Ok(()),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| AppError::Internal(fallback_msg.into())))
}

const OUTBOX_BATCH_LIMIT: usize = 10;

struct CachedService {
    api_key: zeroize::Zeroizing<String>,
    hmac_secret: Option<zeroize::Zeroizing<String>>,
    service: BrantaService,
}

/// Process due outbox rows once. Returns the number of rows registered with
/// Branta in this pass (one row can register one or two billable destinations).
/// Exposed publicly so tests can drive the worker deterministically.
///
/// Retry policy: the Branta API exposes no idempotency key, so only failures
/// where the request was definitely not accepted are retried (HTTP 429, or a
/// connection error before sending). Timeouts, 5xx responses, and ambiguous
/// post-send transport errors mark the row `failed_ambiguous` (never retried,
/// counted conservatively toward safety caps to prevent duplicate billing or
/// cap overshoot).
pub async fn process_once(
    db: &Db,
    environment: BrantaEnvironment,
    hmac_secret: Option<&str>,
) -> Result<usize, AppError> {
    let mut cached = None;
    let tick = process_once_tick(db, environment, hmac_secret, &mut cached).await?;
    Ok(tick.registered)
}

fn skip_pay_page_subcap_if_hit_with_usage(
    conn: &Connection,
    cap: i64,
    usage: UsageCounts,
    now: i64,
) -> Result<usize, AppError> {
    if usage.pay_page_month >= pay_page_monthly_subcap(cap)
        || usage.pay_page_hour >= pay_page_hourly_subcap(cap)
    {
        let skipped = conn.execute(
            "UPDATE branta_outbox
             SET status = 'skipped_cap', last_error = 'Pay Page safety cap reached', updated_at = ?1
             WHERE status = 'pending' AND source = 'pay_page' AND next_attempt_at <= ?1",
            params![now],
        )?;
        return Ok(skipped);
    }
    Ok(0)
}

#[cfg(test)]
fn skip_pay_page_subcap_if_hit(conn: &Connection, cap: i64, now: i64) -> Result<usize, AppError> {
    let usage = usage_counts(conn, now)?;
    skip_pay_page_subcap_if_hit_with_usage(conn, cap, usage, now)
}

#[cfg(test)]
async fn process_once_with_cache(
    db: &Db,
    environment: BrantaEnvironment,
    hmac_secret: Option<&str>,
    cached: &mut Option<CachedService>,
) -> Result<(usize, bool, u64), AppError> {
    let tick = process_once_tick(db, environment, hmac_secret, cached).await?;
    Ok((tick.registered, tick.has_more, tick.cooldown_secs))
}

async fn process_once_tick(
    db: &Db,
    environment: BrantaEnvironment,
    hmac_secret: Option<&str>,
    cached: &mut Option<CachedService>,
) -> Result<TickResult, AppError> {
    let now = now_unix();

    // Gate 1: check config + prune expired/closed rows inside a short DB call.
    let batch: BatchGate = db
        .call(move |conn| {
            if !is_enabled(conn)? || key_error(conn)?.is_some() {
                return Ok(BatchGate::Disabled);
            }
            let api_key = match load_api_key(conn) {
                Ok(Some(k)) => k,
                Ok(None) => return Ok(BatchGate::Disabled),
                Err(_) => {
                    let _ = settings::set(
                        conn,
                        KEY_ERROR,
                        "Your saved Branta API key could not be read (the server's encryption key may have changed). Paste your key again in Settings \u{2192} Safety \u{2192} Wallet checkmark (Branta).",
                    );
                    return Ok(BatchGate::Disabled);
                }
            };

            // Fast-path when there are zero pending rows (the common idle state):
            // one index seek on `idx_branta_outbox_due` avoids running both
            // cleanup UPDATEs and usage scans every tick on 1-vCPU droplets.
            let has_pending: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM branta_outbox WHERE status = 'pending')",
                [],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )?;
            if !has_pending {
                return Ok(BatchGate::Idle);
            }

            // If the owner turned off Pay Page Branta verification, immediately
            // stop billing already-queued / retrying `pay_page` rows.
            let pp_enabled = pay_pages_enabled(conn)?;
            if !pp_enabled {
                conn.execute(
                    "UPDATE branta_outbox
                     SET status = 'skipped_disabled', updated_at = ?1
                     WHERE status = 'pending' AND source = 'pay_page'",
                    params![now],
                )?;
            }

            // Skip rows whose invoice already expired or is no longer payable.
            // Keep Ark-only rows (`bolt11 IS NULL`) open on `underpaid` invoices
            // while the 15-minute top-up window is still open so lazy Ark top-up
            // addresses can register, while skipping pending BOLT11 rows
            // (Lightning is hidden during a top-up to prevent overpay) and
            // underpaid invoices whose top-up window has already closed.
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
                       WHERE i.id = branta_outbox.invoice_id
                         AND (
                             i.status NOT IN ('pending', 'underpaid')
                             OR (i.status = 'underpaid' AND branta_outbox.bolt11 IS NOT NULL)
                             OR (
                                 i.status = 'underpaid'
                                 AND EXISTS (
                                     SELECT 1 FROM payments p
                                     WHERE p.invoice_id = i.id
                                     GROUP BY p.invoice_id
                                     HAVING MIN(p.detected_at) + ?2 < ?1
                                 )
                             )
                         )
                   )",
                params![now, crate::invoice::TOPUP_WINDOW_SECS],
            )?;

            let cap = monthly_cap(conn)?;
            let usage = usage_counts(conn, now)?;
            if usage.month >= cap {
                conn.execute(
                    "UPDATE branta_outbox
                     SET status = 'skipped_cap', last_error = 'Monthly safety cap reached', updated_at = ?1
                     WHERE status = 'pending' AND next_attempt_at <= ?1",
                    params![now],
                )?;
                return Ok(BatchGate::PausedAtCap);
            }
            let hour_cap = hourly_cap_for_monthly(cap);
            if usage.hour >= hour_cap {
                maybe_queue_hourly_cap_alert(conn, now);
                conn.execute(
                    "UPDATE branta_outbox
                     SET status = 'skipped_cap', last_error = 'Hourly safety cap reached', updated_at = ?1
                     WHERE status = 'pending' AND next_attempt_at <= ?1",
                    params![now],
                )?;
                return Ok(BatchGate::PausedAtCap);
            }
            if pp_enabled {
                let _ = skip_pay_page_subcap_if_hit_with_usage(conn, cap, usage, now)?;
            }

            // Prioritize interactive lazy Ark-only rows (where the buyer just
            // tapped the Ark tab on a Lightning-first checkout, so a BOLT11 row
            // already exists for this invoice) ahead of background rows so the
            // Ark registration lands before the buyer scans.
            let mut stmt = conn.prepare(
                "SELECT id, source, ark_address, bolt11, ttl_secs, attempts
                 FROM branta_outbox
                 WHERE status = 'pending' AND next_attempt_at <= ?1
                 ORDER BY (
                     ark_address IS NOT NULL
                     AND bolt11 IS NULL
                     AND EXISTS (
                         SELECT 1 FROM branta_outbox b2
                         WHERE b2.invoice_id = branta_outbox.invoice_id
                           AND b2.bolt11 IS NOT NULL
                     )
                 ) DESC, id ASC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![now, OUTBOX_BATCH_LIMIT as i64], |r| {
                    Ok(OutboxRow {
                        id: r.get(0)?,
                        source: r.get(1)?,
                        ark_address: r.get(2)?,
                        bolt11: r.get(3)?,
                        ttl_secs: r.get(4)?,
                        attempts: r.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if rows.is_empty() {
                let next_at: Option<i64> = conn.query_row(
                    "SELECT MIN(next_attempt_at) FROM branta_outbox WHERE status = 'pending'",
                    [],
                    |r| r.get(0),
                )?;
                let min_s = POLL_INTERVAL.as_secs() as i64;
                let max_s = IDLE_POLL_INTERVAL.as_secs() as i64;
                let sleep_secs = next_at
                    .map(|ts| ts.saturating_sub(now).clamp(min_s, max_s) as u64)
                    .unwrap_or(IDLE_POLL_INTERVAL.as_secs());
                return Ok(BatchGate::Backoff(sleep_secs));
            }
            Ok(BatchGate::Ready { api_key, rows })
        })
        .await?;

    let (api_key, rows) = match batch {
        BatchGate::Disabled => {
            *cached = None;
            return Ok(TickResult {
                idle: true,
                ..Default::default()
            });
        }
        BatchGate::Idle => {
            // Keep the cached HTTP/TLS client warm while enabled and idle.
            return Ok(TickResult {
                idle: true,
                ..Default::default()
            });
        }
        BatchGate::PausedAtCap => {
            // Keep the cached HTTP/TLS client warm while paused at cap.
            return Ok(TickResult {
                idle: true,
                ..Default::default()
            });
        }
        BatchGate::Backoff(secs) => {
            // Pending rows exist, all waiting on retry backoff (or just pruned).
            return Ok(TickResult {
                next_sleep_secs: Some(secs),
                ..Default::default()
            });
        }
        BatchGate::Ready { api_key, rows } => (api_key, rows),
    };
    if rows.is_empty() {
        return Ok(TickResult::default());
    }
    let hit_batch_limit = rows.len() >= OUTBOX_BATCH_LIMIT;

    let hmac_trimmed = hmac_secret.map(str::trim).filter(|s| !s.is_empty());
    let reuse = cached.as_ref().is_some_and(|c| {
        cached_credentials_match(
            c.api_key.as_str(),
            c.hmac_secret.as_ref().map(|s| s.as_str()),
            api_key.as_str(),
            hmac_trimmed,
        )
    });
    if !reuse {
        *cached = Some(CachedService {
            api_key: api_key.clone(),
            hmac_secret: hmac_trimmed.map(|s| zeroize::Zeroizing::new(s.to_string())),
            service: sdk_service(environment, api_key.as_str(), hmac_trimmed),
        });
    }
    let service = &cached.as_ref().expect("cached service initialized").service;
    let mut registered = 0usize;
    let mut halted = false;
    let mut cooldown_secs = 0u64;

    for row in rows {
        // Build the payload before claiming the row so rows skipped for the
        // monthly/hourly cap or invalid destinations never transition through `sending`.
        let payment = build_payment(
            row.ark_address.as_deref(),
            row.bolt11.as_deref(),
            row.ttl_secs,
        );
        let destination_count = payment.as_ref().map(|p| p.destinations.len() as i64);

        // Re-check before every send so turning Branta off, turning Pay Pages
        // Branta off, clearing/rotating the key, lowering the monthly cap,
        // tripping the hourly/Pay Page cap, or closing the invoice stops the
        // rest of a batch loaded moments ago.
        let id = row.id;
        let row_source = row.source.clone();
        let row_has_bolt11 = row.bolt11.is_some();
        let expected_key = api_key.clone();
        let gate = db
            .call(move |conn| -> Result<RowGate, AppError> {
                if !is_enabled(conn)? || key_error(conn)?.is_some() {
                    return Ok(RowGate::StopBatch);
                }
                let Some(current_key) = load_api_key(conn)? else {
                    return Ok(RowGate::StopBatch);
                };
                if !crate::auth::ct_eq(current_key.as_str(), expected_key.as_str()) {
                    return Ok(RowGate::StopBatch);
                }
                let now = now_unix();
                if row_source == "pay_page" && !pay_pages_enabled(conn)? {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = 'skipped_disabled', updated_at = ?2
                         WHERE id = ?1 AND status = 'pending'",
                        params![id, now],
                    )?;
                    return Ok(RowGate::SkipRow);
                }
                let cap = monthly_cap(conn)?;
                let found: Option<(String, i64, String, Option<String>)> = conn
                    .query_row(
                        "SELECT o.status, o.expires_at, o.invoice_id,
                                (SELECT i.status FROM invoices i WHERE i.id = o.invoice_id)
                         FROM branta_outbox o WHERE o.id = ?1",
                        params![id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                let Some((status, expires_at, invoice_id, invoice_status)) = found else {
                    return Ok(RowGate::SkipRow);
                };
                if status != "pending" || expires_at <= now {
                    return Ok(RowGate::SkipRow);
                }
                let closed = match invoice_status.as_deref() {
                    Some("pending") | None => false,
                    Some("underpaid") => {
                        row_has_bolt11
                            || crate::invoice::topup_window_closed(conn, &invoice_id, now)?
                    }
                    Some(_) => true,
                };
                if closed {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = 'skipped_closed', updated_at = ?2
                         WHERE id = ?1 AND status = 'pending'",
                        params![id, now],
                    )?;
                    return Ok(RowGate::SkipRow);
                }
                let Some(dest_count) = destination_count else {
                    conn.execute(
                        "UPDATE branta_outbox
                         SET status = 'failed', last_error = 'no valid destination', updated_at = ?2
                         WHERE id = ?1 AND status = 'pending'",
                        params![id, now],
                    )?;
                    return Ok(RowGate::SkipRow);
                };
                // Re-read authoritative usage from SQLite inside Gate 2 so
                // concurrent ticks or ambiguous failures can never overshoot caps.
                let usage = usage_counts(conn, now)?;
                if usage.month + dest_count > cap {
                    mark_skipped_cap(conn, id, "Monthly safety cap reached", now)?;
                    return Ok(RowGate::SkipRow);
                }
                let hour_cap = hourly_cap_for_monthly(cap);
                if usage.hour + dest_count > hour_cap {
                    maybe_queue_hourly_cap_alert(conn, now);
                    mark_skipped_cap(conn, id, "Hourly safety cap reached", now)?;
                    return Ok(RowGate::SkipRow);
                }
                if row_source == "pay_page"
                    && (usage.pay_page_month + dest_count > pay_page_monthly_subcap(cap)
                        || usage.pay_page_hour + dest_count > pay_page_hourly_subcap(cap))
                {
                    mark_skipped_cap(conn, id, "Pay Page safety cap reached", now)?;
                    return Ok(RowGate::SkipRow);
                }
                // Claim the row BEFORE the HTTP POST. Branta has no
                // idempotency key, so a crash, timeout or failed local DB
                // update after this point must leave it in `sending` and never
                // let a later tick POST it again. Definite failures are put
                // back to `pending`/`failed` by the outcome handlers below.
                let claimed = conn.execute(
                    "UPDATE branta_outbox
                     SET status = 'sending', updated_at = ?2
                     WHERE id = ?1 AND status = 'pending' AND expires_at > ?2",
                    params![id, now],
                )?;
                if claimed == 0 {
                    return Ok(RowGate::SkipRow);
                }
                Ok(RowGate::Send)
            })
            .await?;
        match gate {
            RowGate::StopBatch => {
                halted = true;
                break;
            }
            RowGate::SkipRow => continue,
            RowGate::Send => {}
        }
        let Some(payment) = payment else {
            continue;
        };

        let timed_outcome =
            tokio::time::timeout(ADD_PAYMENT_TIMEOUT, service.add_payment(&payment, None)).await;
        let ts = now_unix();
        let id = row.id;

        match timed_outcome {
            Ok(Ok(_)) => {
                registered += 1;
                // Retry a transient DB update error a few times. If it still
                // fails, the row is already `sending` and is never re-POSTed
                // automatically (Branta has no idempotency key); stop the tick
                // and report the error instead of risking a duplicate charge.
                retry_db_write(db, "branta outbox update failed", || {
                    move |conn: &mut Connection| {
                        conn.execute(
                            "UPDATE branta_outbox
                             SET status = 'registered', attempts = attempts + 1, last_error = NULL,
                                 registered_at = ?2, updated_at = ?2
                             WHERE id = ?1",
                            params![id, ts],
                        )?;
                        Ok(())
                    }
                })
                .await?;
            }
            Err(_elapsed) => {
                let msg = "Branta timed out before confirming; not retried to avoid a duplicate registration".to_string();
                tracing::warn!(row_id = id, "branta: add_payment timed out (not retried)");
                retry_db_write(db, "branta timeout failure update failed", || {
                    let msg_try = msg.clone();
                    move |conn: &mut Connection| {
                        conn.execute(
                            "UPDATE branta_outbox
                             SET status = 'failed_ambiguous', attempts = attempts + 1, last_error = ?2, updated_at = ?3
                             WHERE id = ?1",
                            params![id, msg_try, ts],
                        )?;
                        Ok(())
                    }
                })
                .await?;
                halted = true;
                cooldown_secs = cooldown_secs.max(COOLDOWN_5XX_SECS);
                break;
            }
            Ok(Err(err)) => {
                if let BrantaError::RequestFailed { status } = &err {
                    if *status == 401 || *status == 403 {
                        let code = *status;
                        let msg = format!(
                            "Branta rejected the request (HTTP {code}). Check or replace your API key in Settings; if your Branta platform requires HMAC signing, also make sure the Branta signing secret is set on the server."
                        );
                        tracing::warn!(
                            row_id = id,
                            status = code,
                            "branta: request rejected; pausing background registration"
                        );
                        retry_db_write(db, "branta auth failure update failed", || {
                            let msg_try = msg.clone();
                            let failed_key = api_key.clone();
                            move |conn: &mut Connection| {
                                let tx = conn.unchecked_transaction()?;
                                // Only halt Branta with KEY_ERROR if the owner
                                // has not already rotated to a newer API key.
                                let same_key = load_api_key(&tx)?.is_some_and(|cur| {
                                    crate::auth::ct_eq(cur.as_str(), failed_key.as_str())
                                });
                                if same_key {
                                    settings::set(&tx, KEY_ERROR, &msg_try)?;
                                }
                                tx.execute(
                                    "UPDATE branta_outbox
                                     SET status = 'failed_auth', attempts = attempts + 1, last_error = ?2, updated_at = ?3
                                     WHERE id = ?1",
                                    params![id, msg_try, ts],
                                )?;
                                tx.commit()?;
                                Ok(())
                            }
                        })
                        .await?;
                        halted = true;
                        break;
                    }
                }

                // Only retry when Branta clearly did not accept the publish:
                // HTTP 429, or a connection error before the request was sent.
                let is_rate_limited = matches!(&err, BrantaError::RequestFailed { status: 429 });
                let retryable = match &err {
                    BrantaError::RequestFailed { status } => *status == 429,
                    BrantaError::Transport(e) => e.is_connect(),
                    _ => false,
                };

                if retryable {
                    let next_attempts = row.attempts + 1;
                    let (new_status, next_at) = if next_attempts >= MAX_ATTEMPTS {
                        ("failed", ts)
                    } else {
                        ("pending", ts + backoff_secs(next_attempts))
                    };
                    let msg = match &err {
                        BrantaError::RequestFailed { status } => {
                            format!("Branta returned HTTP {status}")
                        }
                        BrantaError::Transport(e) => format!("Connection error: {e}"),
                        other => other.to_string(),
                    };
                    tracing::warn!(
                        row_id = id,
                        error = %msg,
                        attempts = next_attempts,
                        "branta: retryable error"
                    );
                    retry_db_write(db, "branta retryable failure update failed", || {
                        let msg_try = msg.clone();
                        move |conn: &mut Connection| {
                            conn.execute(
                                "UPDATE branta_outbox
                                 SET status = ?2, attempts = ?3, next_attempt_at = ?4, last_error = ?5, updated_at = ?6
                                 WHERE id = ?1",
                                params![id, new_status, next_attempts, next_at, msg_try, ts],
                            )?;
                            Ok(())
                        }
                    })
                    .await?;
                    if is_rate_limited {
                        // Stop hammering the rest of the batch and cool down.
                        halted = true;
                        cooldown_secs = cooldown_secs.max(COOLDOWN_429_SECS);
                        break;
                    }
                } else {
                    let ambiguous = match &err {
                        BrantaError::RequestFailed { status } => *status >= 500,
                        BrantaError::Transport(_) => true,
                        _ => false,
                    };
                    let final_status = if ambiguous {
                        "failed_ambiguous"
                    } else {
                        "failed"
                    };
                    let msg = match &err {
                        BrantaError::RequestFailed { status } if *status >= 500 => format!(
                            "Branta returned HTTP {status}; not retried to avoid a duplicate registration"
                        ),
                        BrantaError::Transport(e) => format!(
                            "Network error before a confirmed response ({e}); not retried to avoid a duplicate registration"
                        ),
                        other => other.to_string(),
                    };
                    tracing::warn!(row_id = id, error = %msg, "branta: registration failed (not retried)");
                    retry_db_write(db, "branta permanent failure update failed", || {
                        let msg_try = msg.clone();
                        move |conn: &mut Connection| {
                            conn.execute(
                                "UPDATE branta_outbox
                                 SET status = ?2, attempts = attempts + 1, last_error = ?3, updated_at = ?4
                                 WHERE id = ?1",
                                params![id, final_status, msg_try, ts],
                            )?;
                            Ok(())
                        }
                    })
                    .await?;
                    if ambiguous {
                        halted = true;
                        cooldown_secs = cooldown_secs.max(COOLDOWN_5XX_SECS);
                        break;
                    }
                }
            }
        }
    }

    Ok(TickResult {
        registered,
        has_more: has_more_batch_work(hit_batch_limit, halted),
        cooldown_secs,
        idle: false,
        next_sleep_secs: None,
    })
}

fn cached_credentials_match(
    cached_key: &str,
    cached_hmac: Option<&str>,
    api_key: &str,
    hmac_trimmed: Option<&str>,
) -> bool {
    crate::auth::ct_eq(cached_key, api_key)
        && match (cached_hmac, hmac_trimmed) {
            (Some(a), Some(b)) => crate::auth::ct_eq(a, b),
            (None, None) => true,
            _ => false,
        }
}

fn has_more_batch_work(hit_batch_limit: bool, halted: bool) -> bool {
    hit_batch_limit && !halted
}

fn should_continue_immediately(has_more: bool, registered: usize, stopping: bool) -> bool {
    has_more && registered > 0 && !stopping
}

/// Remove `skipped_*` outbox rows older than 24 hours (never needed for monthly
/// usage counts) and all other rows older than 40 days, in bounded chunks so
/// cleanup never holds the SQLite mutex for long on a 1 GB VPS.
pub fn prune_old(conn: &Connection, now: i64) -> Result<usize, AppError> {
    let skipped_cutoff = now - SKIPPED_RETENTION_SECS;
    let old_cutoff = now - 40 * 86_400;
    let mut deleted = 0usize;
    for _ in 0..20 {
        let n = conn.execute(
            "DELETE FROM branta_outbox
             WHERE id IN (
                 SELECT id FROM branta_outbox
                 WHERE status LIKE 'skipped_%' AND updated_at < ?1
                 LIMIT ?2
             )",
            params![skipped_cutoff, PRUNE_CHUNK_LIMIT],
        )?;
        deleted += n;
        if (n as i64) < PRUNE_CHUNK_LIMIT {
            break;
        }
    }
    for _ in 0..20 {
        let n = conn.execute(
            "DELETE FROM branta_outbox
             WHERE id IN (
                 SELECT id FROM branta_outbox
                 WHERE updated_at < ?1
                 LIMIT ?2
             )",
            params![old_cutoff, PRUNE_CHUNK_LIMIT],
        )?;
        deleted += n;
        if (n as i64) < PRUNE_CHUNK_LIMIT {
            break;
        }
    }
    Ok(deleted)
}

/// Background worker loop spawned in `main.rs`. Completely idle when Branta is
/// disabled. Reuses the HTTP/TLS client across ticks while credentials stay
/// unchanged, respects HTTP 429 / 5xx cooldowns even when new invoices arrive,
/// sleeps 60 s when disabled or idle (waking immediately via `wake_worker()`),
/// and continues without sleeping when a full batch finishes with progress so
/// interactive lazy Ark registrations are never delayed behind a backlog.
pub async fn run(db: Db, environment: BrantaEnvironment) {
    let mut stopping = crate::wake::shutdown();
    let mut last_prune = now_unix();
    let mut cached_service: Option<CachedService> = None;

    loop {
        let hmac = hmac_secret();
        let mut continue_immediately = false;
        let mut cooldown_secs = 0u64;
        let mut idle = false;
        let mut next_sleep_secs = None;
        match process_once_tick(&db, environment, hmac.as_deref(), &mut cached_service).await {
            Ok(tick) => {
                cooldown_secs = tick.cooldown_secs;
                idle = tick.idle;
                next_sleep_secs = tick.next_sleep_secs;
                if tick.cooldown_secs == 0
                    && should_continue_immediately(
                        tick.has_more,
                        tick.registered,
                        *stopping.borrow(),
                    )
                {
                    continue_immediately = true;
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "branta worker tick failed");
            }
        }

        let now = now_unix();
        if now - last_prune >= 3600 {
            last_prune = now;
            let _ = db.call(move |conn| prune_old(conn, now)).await;
        }

        if continue_immediately {
            continue;
        }

        if cooldown_secs > 0 {
            // During a 429 / 5xx cooldown, do NOT let incoming invoice wakes
            // bypass the backoff; only shutdown interrupts the sleep.
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(cooldown_secs)) => {}
                _ = stopping.changed() => {
                    if *stopping.borrow() {
                        break;
                    }
                }
            }
            continue;
        }

        let sleep_for = if idle {
            IDLE_POLL_INTERVAL
        } else if let Some(secs) = next_sleep_secs {
            Duration::from_secs(secs)
        } else {
            POLL_INTERVAL
        };
        tokio::select! {
            _ = tokio::time::sleep(sleep_for) => {}
            _ = worker_notify().notified() => {}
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

    #[test]
    fn environment_follows_server_mode() {
        assert_eq!(environment_for_mode("test"), BrantaEnvironment::Staging);
        assert_eq!(environment_for_mode("live"), BrantaEnvironment::Production);
        assert_eq!(
            environment_for_mode("anything-else"),
            BrantaEnvironment::Staging
        );
    }

    #[test]
    fn initial_destinations_prefers_lightning_and_falls_back_to_ark() {
        let ark = "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq";
        let ln = "lnbc100n1ptestinvoice0000000000";

        assert_eq!(initial_destinations(Some(ark), Some(ln)), (None, Some(ln)));
        assert_eq!(initial_destinations(Some(ark), None), (Some(ark), None));
        assert_eq!(
            initial_destinations(Some(ark), Some("not-a-bolt11")),
            (Some(ark), None)
        );
        assert_eq!(initial_destinations(None, Some(ln)), (None, Some(ln)));
        assert_eq!(initial_destinations(None, None), (None, None));

        assert_eq!(source_for_invoice_source("shop"), "shop");
        assert_eq!(source_for_invoice_source("manual"), "invoice");
        assert_eq!(source_for_invoice_source("pay_link"), "pay_page");
        assert_eq!(source_for_invoice_source("other"), "shop");
    }

    #[test]
    fn disabled_by_default_and_enqueues_nothing() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            let inserted = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_1",
                        "shop",
                        25_000,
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
            assert!(st.min_sats_enabled, "minimum sats filter defaults to ON");
            assert_eq!(st.min_sats, DEFAULT_MIN_SATS);
            assert_eq!(st.pending_count, 0);
        });
    }

    #[test]
    fn min_sats_threshold_defaults_on_at_10k_and_is_configurable_and_toggleable() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            db.call(|c| save_settings(c, true, Some("branta_live_secret_9876"), false, 500))
                .await
                .unwrap();

            // Default: ON at 10,000 sats — 9,999 is skipped, 10,000 is queued.
            let below = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_9999",
                        "shop",
                        9_999,
                        None,
                        Some("lnbc100n1ptestinvoice9999999999"),
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(
                !below,
                "payments below default 10,000-sat minimum must skip"
            );

            let exact = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_10000",
                        "shop",
                        10_000,
                        None,
                        Some("lnbc100n1ptestinvoice1000000000"),
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(exact, "payments at exact 10,000-sat minimum must enqueue");

            // Raising the threshold to 25,000 sats skips 24,999 and allows 25,000.
            db.call(|c| save_min_sats(c, true, 25_000)).await.unwrap();
            let st = db.call(|c| status(c)).await.unwrap();
            assert!(st.min_sats_enabled);
            assert_eq!(st.min_sats, 25_000);

            let skipped_custom = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_24999",
                        "shop",
                        24_999,
                        None,
                        Some("lnbc100n1ptestinvoice2499999999"),
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(!skipped_custom);

            let queued_custom = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_25000",
                        "shop",
                        25_000,
                        None,
                        Some("lnbc100n1ptestinvoice2500000000"),
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(queued_custom);

            // Toggling minimum OFF allows tiny payments (while preserving threshold value).
            db.call(|c| save_min_sats(c, false, 25_000)).await.unwrap();
            let st = db.call(|c| status(c)).await.unwrap();
            assert!(!st.min_sats_enabled);
            assert_eq!(st.min_sats, 25_000);

            let tiny_when_off = db
                .call(|c| {
                    enqueue_for_invoice(
                        c,
                        "inv_100",
                        "shop",
                        100,
                        None,
                        Some("lnbc100n1ptestinvoice0000000100"),
                        900,
                        now_unix() + 900,
                    )
                })
                .await
                .unwrap();
            assert!(
                tiny_when_off,
                "tiny payments must enqueue once minimum sats filter is toggled off"
            );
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
                        15_000,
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
                        15_000,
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
                        15_000,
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
    fn used_this_month_counts_billable_destinations_not_rows() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            let now = now_unix();
            db.call(move |c| {
                let insert = |dedup: &str, ark: Option<&str>, ln: Option<&str>, status: &str| {
                    c.execute(
                        "INSERT INTO branta_outbox (
                            invoice_id, source, ark_address, bolt11, dedup_key,
                            ttl_secs, expires_at, status, attempts, next_attempt_at,
                            registered_at, created_at, updated_at
                        ) VALUES (?1, 'shop', ?2, ?3, ?4, 900, ?5, ?6, 1, 0, ?7, ?7, ?7)",
                        params![dedup, ark, ln, dedup, now + 900, status, now],
                    )
                    .unwrap();
                };
                insert(
                    "inv_one_row_two_dests",
                    Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq"),
                    Some("lnbc100n1ptestinvoice0000000000"),
                    "registered",
                );
                insert(
                    "inv_one_row_one_dest",
                    None,
                    Some("lnbc100n1ptestinvoice1111111111"),
                    "registered",
                );
                insert(
                    "inv_failed_not_counted",
                    Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq"),
                    Some("lnbc100n1ptestinvoice2222222222"),
                    "failed",
                );
                assert_eq!(used_this_month(c, now)?, 3, "2 + 1 billable destinations");
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn validators_backoff_and_enqueue_key_guard() {
        assert!(is_valid_ark("ark1qqqqqqqqqqqqqqqqqqqqqq"));
        assert!(is_valid_ark("tark1qqqqqqqqqqqqqqqqqqqqq"));
        assert!(!is_valid_ark("ark1short"));
        assert!(!is_valid_ark("bc1qqqqqqqqqqqqqqqqqqqqqqq"));

        assert!(is_valid_bolt11("lnbc100n1ptestinvoice11111"));
        assert!(is_valid_bolt11("lntb100n1ptestinvoice11111"));
        assert!(is_valid_bolt11("lnbcrt100n1ptestinvoice111"));
        assert!(!is_valid_bolt11("lnbc1short"));
        assert!(!is_valid_bolt11("ark1qqqqqqqqqqqqqqqqqqqqqq"));

        assert_eq!(backoff_secs(0), 15);
        assert_eq!(backoff_secs(1), 15);
        assert_eq!(backoff_secs(2), 60);
        assert_eq!(backoff_secs(3), 300);
        assert_eq!(backoff_secs(4), 900);
        assert_eq!(backoff_secs(5), 1800);

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = Db::open(":memory:").unwrap();
            db.call(|c| {
                // Enabled without an API key must never enqueue.
                crate::settings::set(c, KEY_ENABLED, "1")?;
                let queued = enqueue_for_invoice(
                    c,
                    "inv_no_key",
                    "shop",
                    20_000,
                    Some("ark1qqqqqqqqqqqqqqqqqqqqqq"),
                    None,
                    600,
                    now_unix() + 600,
                )?;
                assert!(!queued, "enabled without key must not enqueue");

                // Disabled with an API key must also not enqueue.
                save_settings(c, false, Some("branta_test_key"), false, 500)?;
                let queued_off = enqueue_for_invoice(
                    c,
                    "inv_disabled",
                    "shop",
                    20_000,
                    Some("ark1qqqqqqqqqqqqqqqqqqqqqq"),
                    None,
                    600,
                    now_unix() + 600,
                )?;
                assert!(!queued_off, "disabled with key must not enqueue");
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn hmac_secret_reads_and_trims_env_var() {
        let key = "EBP_BRANTA_HMAC_SECRET";
        let prev = std::env::var(key).ok();

        std::env::remove_var(key);
        assert_eq!(hmac_secret(), None);

        std::env::set_var(key, "   ");
        assert_eq!(hmac_secret(), None);

        std::env::set_var(key, "  branta_hmac_test_secret  ");
        assert_eq!(hmac_secret().as_deref(), Some("branta_hmac_test_secret"));

        match prev {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }

    #[test]
    fn ark_only_enqueue_dedupes_against_combined_row() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            let ark = "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq9999";
            let ln = "lnbc100n1ptestinvoice9999999999999999";
            let exp = now_unix() + 900;
            db.call(move |c| {
                save_settings(c, true, Some("branta_test_key_9999"), false, 500)?;
                // Combined row (manual invoice or pre-upgrade v0.4.0-rc1 row).
                assert!(enqueue_for_invoice(
                    c,
                    "inv_combo",
                    "shop",
                    25_000,
                    Some(ark),
                    Some(ln),
                    900,
                    exp,
                )?);
                // Lazy Ark-only enqueue for the same invoice + ark_address must no-op.
                assert!(
                    !enqueue_for_invoice(
                        c,
                        "inv_combo",
                        "shop",
                        25_000,
                        Some(ark),
                        None,
                        900,
                        exp
                    )?,
                    "Ark-only enqueue must dedupe against existing combined row"
                );
                // An invoice with only an LN row MUST still allow lazy Ark enqueue.
                assert!(enqueue_for_invoice(
                    c,
                    "inv_ln_first",
                    "shop",
                    25_000,
                    None,
                    Some(ln),
                    900,
                    exp,
                )?);
                assert!(
                    enqueue_for_invoice(
                        c,
                        "inv_ln_first",
                        "shop",
                        25_000,
                        Some(ark),
                        None,
                        900,
                        exp
                    )?,
                    "lazy Ark enqueue must succeed when only BOLT11 was queued"
                );
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn wake_worker_signals_notified_waiter() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let fut = worker_notify().notified();
            tokio::pin!(fut);
            fut.as_mut().enable();
            wake_worker();
            tokio::time::timeout(Duration::from_millis(200), fut)
                .await
                .expect("wake_worker must wake an armed worker_notify waiter immediately");
        });
    }

    #[test]
    fn ensure_outbox_index_skips_missing_table_and_creates_when_present() {
        // 1. Fresh connection with no branta_outbox table must succeed without error.
        let bare = Connection::open_in_memory().unwrap();
        ensure_outbox_index(&bare).unwrap();
        let bare_idx: i64 = bare
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_branta_outbox_invoice_dest'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bare_idx, 0);

        // 2. Migrated DB with branta_outbox table must recreate the covering index if dropped.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            db.call(|c| {
                c.execute_batch("DROP INDEX IF EXISTS idx_branta_outbox_invoice_dest;")?;
                ensure_outbox_index(c)?;
                let present: i64 = c.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_branta_outbox_invoice_dest'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(present, 1);
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn cached_credentials_and_batch_continuation_helpers() {
        assert!(cached_credentials_match("k1", None, "k1", None));
        assert!(cached_credentials_match("k1", Some("h1"), "k1", Some("h1")));
        assert!(!cached_credentials_match(
            "k1",
            Some("h1"),
            "k1",
            Some("h2")
        ));
        assert!(!cached_credentials_match("k1", Some("h1"), "k1", None));
        assert!(!cached_credentials_match("k1", None, "k1", Some("h1")));
        assert!(!cached_credentials_match(
            "k1",
            Some("h1"),
            "k2",
            Some("h1")
        ));
        assert!(!cached_credentials_match("k1", None, "k2", None));

        assert!(has_more_batch_work(true, false));
        assert!(!has_more_batch_work(true, true));
        assert!(!has_more_batch_work(false, false));
        assert!(!has_more_batch_work(false, true));

        assert!(should_continue_immediately(true, 1, false));
        assert!(!should_continue_immediately(true, 0, false));
        assert!(!should_continue_immediately(false, 1, false));
        assert!(!should_continue_immediately(true, 1, true));
    }

    #[test]
    fn branta_velocity_caps_short_circuit_ambiguous_accounting_and_prune() {
        assert_eq!(hourly_cap_for_monthly(10), 10);
        assert_eq!(hourly_cap_for_monthly(500), DEFAULT_HOURLY_CAP);
        assert_eq!(hourly_cap_for_monthly(10_000), MAX_HOURLY_CAP);
        assert_eq!(pay_page_monthly_subcap(500), 100);
        assert_eq!(pay_page_hourly_subcap(500), MAX_PAY_PAGE_HOURLY_CAP);

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            let now = now_unix();
            db.call(move |c| {
                assert_eq!(home_summary(c, "live"), "off");
                save_settings(c, false, Some("branta_key_test_1234"), true, 500)?;
                assert_eq!(home_summary(c, "live"), "off_key_saved");
                save_settings(c, true, None, true, 500)?;
                assert_eq!(home_summary(c, "live"), "on_production");
                assert_eq!(home_summary(c, "test"), "on_staging");

                // 1. `failed_ambiguous` counts toward used_this_month and used_last_hour,
                //    preventing 5xx/timeout cap overshoot; plain `failed` does not.
                c.execute(
                    "INSERT INTO branta_outbox (
                        invoice_id, source, ark_address, bolt11, dedup_key,
                        ttl_secs, expires_at, status, attempts, next_attempt_at,
                        created_at, updated_at
                    ) VALUES
                        ('amb1', 'shop', 'ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq0001', NULL, 'amb1:a:', 900, ?2, 'failed_ambiguous', 1, ?1, ?1, ?1),
                        ('def1', 'shop', 'ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq0002', NULL, 'def1:a:', 900, ?2, 'failed', 1, ?1, ?1, ?1)",
                    params![now, now + 900],
                )?;
                assert_eq!(used_this_month(c, now)?, 1);
                assert_eq!(used_last_hour(c, now)?, 1);
                assert_eq!(status(c)?.failed_count, 2);

                // 2. Pay Page hourly sub-cap (20) short-circuits enqueue_for_invoice
                //    while shop invoices still enqueue cleanly.
                for i in 0..MAX_PAY_PAGE_HOURLY_CAP {
                    c.execute(
                        "INSERT INTO branta_outbox (
                            invoice_id, source, ark_address, bolt11, dedup_key,
                            ttl_secs, expires_at, status, attempts, next_attempt_at,
                            registered_at, created_at, updated_at
                        ) VALUES (?1, 'pay_page', ?2, NULL, ?3, 900, ?4, 'registered', 1, ?5, ?5, ?5, ?5)",
                        params![
                            format!("pp_{i}"),
                            format!("ark1qqqqqqqqqqqqqqqqqqqqqqqqpp{i:06}"),
                            format!("pp_{i}:a:"),
                            now + 900,
                            now
                        ],
                    )?;
                }
                assert!(
                    !enqueue_for_invoice(
                        c,
                        "pp_over_subcap",
                        "pay_page",
                        25_000,
                        Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq9991"),
                        None,
                        900,
                        now + 900
                    )?,
                    "pay_page enqueue must short-circuit once pay_page hourly sub-cap is full"
                );
                assert!(
                    enqueue_for_invoice(
                        c,
                        "shop_still_ok",
                        "shop",
                        25_000,
                        Some("ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq9992"),
                        None,
                        900,
                        now + 900
                    )?,
                    "shop invoices must remain unaffected by pay_page sub-cap"
                );

                // 3. `prune_old` removes `skipped_*` rows after 24h while keeping recent
                //    and registered rows within 40 days.
                let old_skip = now - SKIPPED_RETENTION_SECS - 10;
                c.execute(
                    "INSERT INTO branta_outbox (
                        invoice_id, source, ark_address, bolt11, dedup_key,
                        ttl_secs, expires_at, status, attempts, next_attempt_at,
                        created_at, updated_at
                    ) VALUES ('skip_old', 'shop', 'ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqq8888', NULL, 'skip_old:a:', 900, ?1, 'skipped_cap', 0, ?1, ?1, ?1)",
                    params![old_skip],
                )?;
                let pruned = prune_old(c, now)?;
                assert_eq!(pruned, 1);
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn home_summary_flags_missing_key_and_gate1_skips_pay_page_subcap_backlog() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            let now = now_unix();
            db.call(move |c| {
                // Enabled without a saved API key must report `on_problem`, never `on_production`.
                settings::set(c, KEY_ENABLED, "1")?;
                assert_eq!(home_summary(c, "live"), "on_problem");

                // Save a corrupted encrypted key -> process_once_with_cache must persist KEY_ERROR
                // so Home flips to `on_problem` instead of silently returning Err.
                settings::set(c, KEY_API_KEY_ENC, "enc:v1:corrupted")?;
                Ok::<_, AppError>(())
            })
            .await
            .unwrap();

            let mut cache = None;
            let res = process_once_with_cache(&db, BrantaEnvironment::Staging, None, &mut cache)
                .await
                .unwrap();
            assert_eq!(res, (0, false, 0));
            let summary_after_corrupt = db
                .call(|c| Ok::<_, AppError>((home_summary(c, "live"), status(c)?.key_error)))
                .await
                .unwrap();
            assert_eq!(summary_after_corrupt.0, "on_problem");
            assert!(summary_after_corrupt.1.is_some());

            // Save a real key, saturate pay_page hourly subcap, and insert 25 pending pay_page rows
            // ahead of 1 pending shop row -> Gate 1 helper must bulk-skip all pending pay_page rows
            // so the shop row is never starved behind 25 pay_page rows.
            db.call(move |c| {
                save_settings(c, true, Some("branta_test_key"), true, 500)?;
                for i in 0..MAX_PAY_PAGE_HOURLY_CAP {
                    c.execute(
                        "INSERT INTO branta_outbox (
                            invoice_id, source, ark_address, bolt11, dedup_key,
                            ttl_secs, expires_at, status, attempts, next_attempt_at,
                            registered_at, created_at, updated_at
                        ) VALUES (?1, 'pay_page', ?2, NULL, ?3, 900, ?4, 'registered', 1, ?5, ?5, ?5, ?5)",
                        params![
                            format!("reg_pp_{i}"),
                            format!("ark1regpp{i:024}"),
                            format!("reg_pp_{i}:a:"),
                            now + 900,
                            now
                        ],
                    )?;
                }
                for i in 0..25 {
                    c.execute(
                        "INSERT INTO branta_outbox (
                            invoice_id, source, ark_address, bolt11, dedup_key,
                            ttl_secs, expires_at, status, attempts, next_attempt_at,
                            created_at, updated_at
                        ) VALUES (?1, 'pay_page', ?2, NULL, ?3, 900, ?4, 'pending', 0, ?5, ?5, ?5)",
                        params![
                            format!("pend_pp_{i}"),
                            format!("ark1pendpp{i:023}"),
                            format!("pend_pp_{i}:a:"),
                            now + 900,
                            now - 10
                        ],
                    )?;
                }
                c.execute(
                    "INSERT INTO branta_outbox (
                        invoice_id, source, ark_address, bolt11, dedup_key,
                        ttl_secs, expires_at, status, attempts, next_attempt_at,
                        created_at, updated_at
                    ) VALUES ('pend_shop_1', 'shop', 'ark1pendshop000000000000000001', NULL, 'pend_shop_1:a:', 900, ?1, 'pending', 0, ?2, ?2, ?2)",
                    params![now + 900, now - 5],
                )?;
                Ok::<_, AppError>(())
            })
            .await
            .unwrap();

            let (skipped_pp, remaining_shop) = db
                .call(move |c| {
                    let s = status(c)?;
                    let skipped = skip_pay_page_subcap_if_hit(c, s.monthly_cap, now)?;
                    let shop_pend: i64 = c.query_row(
                        "SELECT COUNT(*) FROM branta_outbox WHERE status = 'pending' AND source = 'shop'",
                        [],
                        |r| r.get(0),
                    )?;
                    Ok::<_, AppError>((skipped, shop_pend))
                })
                .await
                .unwrap();
            assert_eq!(skipped_pp, 25);
            assert_eq!(remaining_shop, 1);
        });
    }

    #[test]
    fn usage_counts_utc_month_boundary_and_idle_tick_fast_path() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = test_db();
            // 2026-06-01T00:15:00Z -> month_start is 2026-06-01T00:00:00Z (1780272000),
            // rolling hour starts at 2026-05-31T23:15:00Z (before month_start).
            let month_start = month_start_unix(1_780_272_900);
            let now = month_start + 900;
            let prev_month_recent = month_start - 900;
            let curr_month_recent = month_start + 300;
            db.call(move |c| {
                // Disabled -> tick must report idle = true.
                c.execute(
                    "INSERT INTO branta_outbox (
                        invoice_id, source, ark_address, bolt11, dedup_key,
                        ttl_secs, expires_at, status, attempts, next_attempt_at,
                        registered_at, created_at, updated_at
                    ) VALUES
                        ('prev_pp', 'pay_page', 'ark1prevpp00000000000000000001', NULL, 'prev_pp:a:', 900, ?1, 'registered', 1, ?2, ?2, ?2, ?2),
                        ('curr_shop', 'shop', 'ark1currshop000000000000000001', 'lnbc100n1pcurrshop0000000000', 'curr_shop:ab:', 900, ?1, 'registered', 1, ?3, ?3, ?3, ?3)",
                    params![now + 900, prev_month_recent, curr_month_recent],
                )?;
                let u = usage_counts(c, now)?;
                // `prev_pp` (1 dest, prev month but within last hour) counts in rolling hour ONLY.
                // `curr_shop` (2 dests, curr month and within last hour) counts in month + hour.
                assert_eq!(u.month, 2);
                assert_eq!(u.hour, 3);
                assert_eq!(u.pay_page_month, 0);
                assert_eq!(u.pay_page_hour, 1);
                Ok::<_, AppError>(())
            })
            .await
            .unwrap();

            let mut cache = None;
            let disabled_tick =
                process_once_tick(&db, BrantaEnvironment::Staging, None, &mut cache)
                    .await
                    .unwrap();
            assert!(disabled_tick.idle);

            // Enabled with valid key and zero pending rows -> idle fast-path returns idle = true.
            db.call(|c| save_settings(c, true, Some("branta_test_key"), true, 500))
                .await
                .unwrap();
            let idle_tick = process_once_tick(&db, BrantaEnvironment::Staging, None, &mut cache)
                .await
                .unwrap();
            assert!(idle_tick.idle);
            assert_eq!(idle_tick.registered, 0);

            // Pending row in future retry backoff -> adaptive sleep capped at 60s (not 3s spin).
            let now_real = now_unix();
            db.call(move |c| {
                let (store, _, _) = crate::store::create(c, "Branta Backoff Shop", None)?;
                c.execute(
                    "INSERT INTO invoices (id, store_id, amount_sats, status, ark_address, onchain_address, created_at, expires_at)
                     VALUES ('inv_backoff', ?1, 20000, 'pending', 'ark1backoff000000000000000001', '', ?2, ?3)",
                    params![store.id, now_real, now_real + 3600],
                )?;
                c.execute(
                    "INSERT INTO branta_outbox (
                        invoice_id, source, ark_address, bolt11, dedup_key,
                        ttl_secs, expires_at, status, attempts, next_attempt_at,
                        created_at, updated_at
                    ) VALUES (
                        'inv_backoff', 'shop', 'ark1backoff000000000000000001', NULL, 'inv_backoff:a:',
                        900, ?1, 'pending', 2, ?2, ?3, ?3
                    )",
                    params![now_real + 3600, now_real + 300, now_real],
                )?;
                Ok::<_, AppError>(())
            })
            .await
            .unwrap();
            let backoff_tick =
                process_once_tick(&db, BrantaEnvironment::Staging, None, &mut cache)
                    .await
                    .unwrap();
            assert!(!backoff_tick.idle);
            assert_eq!(backoff_tick.registered, 0);
            assert_eq!(backoff_tick.next_sleep_secs, Some(IDLE_POLL_INTERVAL.as_secs()));
        });
    }
}
