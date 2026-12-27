//! Opt-in public Payment Links (`/pay` and `/pay/{slug}`).
//!
//! Off by default until the merchant turns it on in the Get Paid tab. Every visitor
//! submission creates a fresh, single-use invoice in `invoices` with
//! `source = 'pay_link'` (no address reuse, 15-minute expiry, strict per-IP,
//! global, and open-invoice caps). All validation, money conversion, bounds
//! enforcement, SQLite queries, and HTML rendering live here in Rust.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::error::AppError;
use crate::rates::{fiat_to_sats, RateQuote};
use crate::settings;
use crate::util::new_id;

/// Settings key controlling whether public `/pay` endpoints are live.
pub const ENABLED_KEY: &str = "pay_links_enabled";
/// Maximum payment links one store may create.
pub const MAX_LINKS_PER_STORE: i64 = 50;
/// Maximum open (`pending`, unexpired) invoices created via public payment
/// links across the entire server. Checked before calling `barkd` so a
/// distributed flood cannot exhaust wallet resources or fill SQLite.
pub const MAX_OPEN_INVOICES: i64 = 100;
/// Public payment-link invoices stay open for 15 minutes (short expiry so
/// unpaid spam clears out of `MAX_OPEN_INVOICES` quickly).
pub const OPEN_SECS: i64 = 15 * 60;
/// Minimum charge allowed on any public payment link (avoids dust spam).
pub const MIN_AMOUNT_SATS: i64 = 1_000;
/// Per-IP rate limit for `POST /pay/{slug}` (invoice creation).
pub const CREATE_PER_IP_PER_MINUTE: u32 = 5;
/// Per-IP hourly rate limit for `POST /pay/{slug}`.
pub const CREATE_PER_IP_PER_HOUR: u32 = 20;
/// Per-IP cap for invoice creations in one open-invoice window (15 minutes):
/// stays above `pow::IP_ATTEMPTS_BEFORE_POW` (3) so progressive PoW can gate
/// repeat attempts before hard-blocking, while capping one client well below
/// the per-link and global open-invoice pools.
pub const CREATE_PER_IP_PER_WINDOW: u32 = 10;
/// Global rate limit across ALL visitors combined for `POST /pay/{slug}`.
pub const CREATE_GLOBAL_PER_MINUTE: u32 = 30;
/// One payment link may hold at most this many open invoices at once; it keeps
/// a single link from consuming the shared open-invoice pool.
pub const MAX_OPEN_INVOICES_PER_LINK: i64 = 20;

const MAX_SLUG_LEN: usize = 48;
const MAX_TITLE_LEN: usize = 80;
const MAX_DESC_LEN: usize = 240;
const MAX_NOTE_LEN: usize = 120;
const MAX_PRESETS: usize = 6;

/// Default label for the copy-paste "Pay with Bitcoin" website button.
pub const DEFAULT_BUTTON_LABEL: &str = "Pay with Bitcoin";
/// Maximum character length of a custom website button label.
pub const MAX_BUTTON_LABEL_LEN: usize = 60;
/// Default accent colour used when the store has not set a custom brand colour.
const DEFAULT_BUTTON_ACCENT: &str = "#ff8a00";

const SUPPORTED_FIAT: &[&str] = &["USD", "EUR", "GBP", "CAD", "AUD", "CHF", "JPY"];
const RESERVED_SLUGS: &[&str] = &[
    "api",
    "admin",
    "assets",
    "brand",
    "checkout",
    "edit",
    "health",
    "new",
    "pay",
    "setup",
    "well-known",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PayLink {
    pub id: String,
    pub store_id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    /// `"SATS"` or one of [`SUPPORTED_FIAT`].
    pub currency: String,
    /// Fixed charge string in `currency` (e.g. `"25"` or `"10000"`). When set,
    /// client-submitted amounts are ignored completely.
    pub fixed_amount: Option<String>,
    /// Quick-pick preset amount strings in `currency` (e.g. `["5", "10", "25"]`).
    pub presets: Vec<String>,
    /// Whether visitors may type their own amount (ignored when `fixed_amount` is set).
    pub allow_custom: bool,
    pub min_sats: i64,
    pub max_sats: Option<i64>,
    pub allow_note: bool,
    pub return_url: Option<String>,
    pub active: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct CreatePayLink {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub currency: String,
    pub fixed_amount: Option<String>,
    pub presets: Vec<String>,
    pub allow_custom: bool,
    pub min_sats: Option<i64>,
    pub max_sats: Option<i64>,
    pub allow_note: bool,
    pub return_url: Option<String>,
}

/// Normalize and validate an optional owner-configured return page URL.
///
/// Blank / whitespace-only values mean "no custom return page" (paid checkouts
/// automatically return to this link's own `/pay/{slug}` page).
///
/// Beginner-friendly: if the owner omits `https://` (e.g. `yoursite.com/thanks`
/// or `easybitcoinpayments.xyz`), `https://` is added automatically as long as
/// no other scheme (`javascript:`, `data:`, `ftp://`, etc.) is present and the
/// host is a dot-separated domain. Explicit `http://` and `https://` prefixes
/// are also accepted (case-insensitively normalized to lowercase).
///
/// Final URLs must pass [`crate::routes::invoices::valid_return_url`] and be
/// at most 512 bytes, with no whitespace, control characters, backslashes, or
/// embedded `@` userinfo in the authority.
pub fn validate_return_url(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    if raw_str.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Return page must not contain control characters or line breaks.".into(),
        ));
    }
    let s = raw_str.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let err = || {
        AppError::BadRequest(
            "Return page must be a valid web address (for example, yoursite.com/thanks).".into(),
        )
    };
    if s.starts_with('/') || s.chars().any(|c| c.is_whitespace() || c == '\\') {
        return Err(err());
    }

    let lower = s.to_ascii_lowercase();
    let candidate = if lower.starts_with("https://") {
        format!("https://{}", &s[8..])
    } else if lower.starts_with("http://") {
        format!("http://{}", &s[7..])
    } else {
        // Reject any other explicit scheme (`ftp://`, `javascript:`, `data:`,
        // `mailto:`, etc.) before ever prepending `https://`.
        let authority = s.split(['/', '?', '#']).next().unwrap_or(s);
        if authority.contains("://") {
            return Err(err());
        }
        // Without a scheme, `:` is only valid before a numeric port
        // (e.g. `example.com:8443`), never as a scheme separator.
        let host = match authority.split_once(':') {
            Some((h, port)) => {
                if port.is_empty()
                    || port.len() > 5
                    || !port.bytes().all(|b| b.is_ascii_digit())
                    || !matches!(port.parse::<u16>(), Ok(1..))
                {
                    return Err(err());
                }
                h
            }
            None => authority,
        };
        if host.is_empty()
            || !host.contains('.')
            || host.starts_with('.')
            || host.ends_with('.')
            || host.contains("..")
        {
            return Err(err());
        }
        format!("https://{s}")
    };

    if candidate.len() > 512 || !crate::routes::invoices::valid_return_url(&candidate) {
        return Err(err());
    }
    Ok(Some(candidate))
}

/// Validated, Rust-computed charge for a single public payment-link submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCharge {
    pub amount_sats: i64,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub rate: Option<String>,
    pub rate_source: Option<String>,
    pub rate_locked_at: Option<i64>,
}

/// Strip ASCII control characters, trim whitespace, and cap length at `max_chars`.
pub fn clean_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    trimmed.chars().take(max_chars).collect()
}

/// Validate a URL slug: 1..=48 lowercase ASCII `[a-z0-9-]`, no leading/trailing
/// `-`, no `--`, and not a reserved path name.
pub fn validate_slug(raw: &str) -> Result<String, AppError> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > MAX_SLUG_LEN {
        return Err(AppError::BadRequest(format!(
            "Link address must be 1 to {MAX_SLUG_LEN} characters (letters, numbers, and hyphens)."
        )));
    }
    if s.starts_with('-') || s.ends_with('-') || s.contains("--") {
        return Err(AppError::BadRequest(
            "Link address cannot start or end with a hyphen or contain '--'.".into(),
        ));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(AppError::BadRequest(
            "Link address may only use lowercase letters, numbers, and hyphens.".into(),
        ));
    }
    if RESERVED_SLUGS.contains(&s.as_str()) {
        return Err(AppError::BadRequest(
            "That link address is reserved. Please pick another name.".into(),
        ));
    }
    Ok(s)
}

/// Validate currency: `"SATS"` or one of the 7 supported fiat currencies.
pub fn validate_currency(raw: &str) -> Result<String, AppError> {
    let c = raw.trim().to_ascii_uppercase();
    if c == "SATS" || SUPPORTED_FIAT.contains(&c.as_str()) {
        Ok(c)
    } else {
        Err(AppError::BadRequest(format!(
            "Unsupported currency '{c}'. Choose SATS or one of: {}.",
            SUPPORTED_FIAT.join(", ")
        )))
    }
}

/// Strip US/UK thousands commas (`"5,000"` → `"5000"`, `"1,250"` → `"1250"`).
/// Refuses ambiguous European decimal commas like `"10,50"` (every group after
/// the first comma must be exactly 3 digits) so a visitor can never accidentally
/// pay 100x what they meant.
fn strip_thousands_commas(whole: &str) -> Option<String> {
    if whole.is_empty() {
        return None;
    }
    if !whole.contains(',') {
        return whole
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| whole.to_string());
    }
    let mut groups = whole.split(',');
    let first = groups.next()?;
    if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut out = String::with_capacity(whole.len());
    out.push_str(first);
    for g in groups {
        if g.len() != 3 || !g.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push_str(g);
    }
    Some(out)
}

/// Validate a positive decimal (fiat) or integer (sats) amount string.
/// Accepts beginner-friendly formatting (`$5`, `€10.50`, `.50`), leading
/// decimals (`.50`), and thousands commas on sats (`5,000`); fiat commas are
/// refused because `1,500` means 1.50 in many countries and 1,500 in others.
/// Rejects `NaN`, `Inf`, scientific notation (`1e5`), negative, or zero.
pub fn validate_amount_str(raw: &str, is_sats: bool) -> Result<(String, f64), AppError> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 24 {
        return Err(AppError::BadRequest("Enter a valid amount.".into()));
    }
    if is_sats {
        let Some(clean) = strip_thousands_commas(t) else {
            return Err(AppError::BadRequest(
                "Enter a whole number of sats (for example 5000).".into(),
            ));
        };
        let n: i64 = clean
            .parse()
            .map_err(|_| AppError::BadRequest("That amount in sats is too large.".into()))?;
        if n <= 0 {
            return Err(AppError::BadRequest(
                "Enter an amount greater than zero.".into(),
            ));
        }
        return Ok((n.to_string(), n as f64));
    }
    // Fiat: allow a single optional leading currency symbol (`$5`, `€10.50`, `£25`, `¥1000`).
    let t = t
        .strip_prefix(['$', '€', '£', '¥'])
        .map(str::trim_start)
        .unwrap_or(t);
    if t.is_empty() {
        return Err(AppError::BadRequest(
            "Enter the amount as a number, like 10 or 10.50.".into(),
        ));
    }
    // Normalize leading decimal like `.50` -> `0.50`.
    let owned;
    let t = if t.starts_with('.') {
        owned = format!("0{t}");
        owned.as_str()
    } else {
        t
    };
    // Fiat: digits, at most one dot, and 1–2 decimals. Commas are refused for
    // fiat on purpose: `1,500` is read as 1.50 by a European visitor and as
    // 1,500 by a US visitor, so accepting it can charge 1,000x too much.
    if t.contains(',') {
        return Err(AppError::BadRequest(
            "Enter the amount with a dot for cents and no commas, like 10.50.".into(),
        ));
    }
    let mut parts = t.split('.');
    let whole = parts.next().unwrap_or("");
    let frac = parts.next();
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || frac
            .is_some_and(|f| f.is_empty() || f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(AppError::BadRequest(
            "Enter the amount as a number, like 10 or 10.50.".into(),
        ));
    }
    let clean_whole = whole.to_string();
    let normalized = match frac {
        Some(f) => format!("{clean_whole}.{f}"),
        None => clean_whole,
    };
    let parsed: f64 = normalized
        .parse()
        .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
    if !(parsed.is_finite() && parsed > 0.0) {
        return Err(AppError::BadRequest(
            "Enter an amount greater than zero.".into(),
        ));
    }
    Ok((normalized, parsed))
}

/// Does a leading currency symbol belong to `currency`?
fn symbol_matches_currency(symbol: char, currency: &str) -> bool {
    match symbol {
        '$' => matches!(currency, "USD" | "CAD" | "AUD"),
        '€' => currency == "EUR",
        '£' => currency == "GBP",
        '¥' => currency == "JPY",
        _ => false,
    }
}

/// Validate an amount string for a specific currency (enforcing whole numbers
/// on `JPY` and refusing a leading symbol that belongs to a different currency).
pub fn validate_amount_for_currency(raw: &str, currency: &str) -> Result<(String, f64), AppError> {
    let is_sats = currency.eq_ignore_ascii_case("SATS");
    if !is_sats {
        if let Some(symbol) = raw
            .trim()
            .chars()
            .next()
            .filter(|c| matches!(c, '$' | '€' | '£' | '¥'))
        {
            if !symbol_matches_currency(symbol, currency) {
                return Err(AppError::BadRequest(format!(
                    "Enter the amount in {currency} without a different currency symbol (for example 10.50)."
                )));
            }
        }
    }
    let (clean, parsed) = validate_amount_str(raw, is_sats)?;
    if currency.eq_ignore_ascii_case("JPY") && clean.contains('.') {
        return Err(AppError::BadRequest(
            "Enter a whole number for JPY (for example 1000).".into(),
        ));
    }
    Ok((clean, parsed))
}

/// Resolve the exact charge in sats for a public submission.
///
/// Security invariants:
/// - Fixed-amount links **always** ignore client-submitted amounts (prevents tampering).
/// - Non-custom links only accept one of the link's own configured presets.
/// - All fiat-to-sats arithmetic happens in Rust via [`fiat_to_sats`].
/// - Enforces both the link's `min_sats`/`max_sats` and the server's `server_max_sats`.
pub fn resolve_charge(
    link: &PayLink,
    submitted_preset: Option<&str>,
    submitted_custom: Option<&str>,
    quote: Option<&RateQuote>,
    server_max_sats: i64,
) -> Result<ResolvedCharge, AppError> {
    let is_sats = link.currency == "SATS";
    let chosen_raw: String = if let Some(fixed) = &link.fixed_amount {
        fixed.clone()
    } else if let Some(p) = submitted_preset.map(str::trim).filter(|s| !s.is_empty()) {
        if !link.presets.iter().any(|x| x == p) {
            return Err(AppError::BadRequest(
                "Please choose one of the listed amounts.".into(),
            ));
        }
        p.to_string()
    } else if link.allow_custom {
        let c = submitted_custom
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("Please enter or pick an amount.".into()))?;
        c.to_string()
    } else {
        return Err(AppError::BadRequest(
            "Please pick one of the listed amounts.".into(),
        ));
    };

    let (clean_str, parsed) = validate_amount_for_currency(&chosen_raw, &link.currency)?;
    let (amount_sats, fiat_currency, fiat_amount, rate, rate_source, rate_locked_at) = if is_sats {
        let sats: i64 = clean_str
            .parse()
            .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
        (sats, None, None, None, None, None)
    } else {
        let q = quote.ok_or_else(|| {
            AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            )
        })?;
        if !q.currency.eq_ignore_ascii_case(&link.currency) {
            return Err(AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            ));
        }
        let sats = fiat_to_sats(parsed, q.fiat_per_btc)?;
        (
            sats,
            Some(q.currency.clone()),
            Some(format_fiat_amount(&q.currency, &clean_str)),
            Some(format!("{:.2}", q.fiat_per_btc)),
            Some(q.source.clone()),
            Some(q.quoted_at),
        )
    };

    let floor = link.min_sats.max(MIN_AMOUNT_SATS);
    if amount_sats < floor {
        return Err(AppError::BadRequest(format!(
            "Minimum payment for this link is {} sats.",
            format_sats(floor)
        )));
    }
    let ceiling = link
        .max_sats
        .map(|m| m.min(server_max_sats))
        .unwrap_or(server_max_sats)
        .min(crate::invoice::MAX_INVOICE_SATS);
    if amount_sats > ceiling {
        return Err(AppError::BadRequest(format!(
            "Maximum payment for this link is {} sats.",
            format_sats(ceiling)
        )));
    }

    Ok(ResolvedCharge {
        amount_sats,
        fiat_currency,
        fiat_amount,
        rate,
        rate_source,
        rate_locked_at,
    })
}

/// Sanitize an optional customer note for a payment link.
pub fn clean_note(link: &PayLink, raw: Option<&str>) -> Option<String> {
    if !link.allow_note {
        return None;
    }
    let s = clean_text(raw.unwrap_or(""), MAX_NOTE_LEN);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn is_enabled(conn: &Connection) -> Result<bool, AppError> {
    Ok(settings::get(conn, ENABLED_KEY)?.as_deref() == Some("true"))
}

pub fn set_enabled(conn: &Connection, on: bool) -> Result<(), AppError> {
    settings::set(conn, ENABLED_KEY, if on { "true" } else { "false" })
}

/// Count currently open (`pending` or `underpaid`, and unexpired) invoices
/// created by public payment links across the whole server.
pub fn count_open_invoices(conn: &Connection, now: i64) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invoices
         WHERE source = 'pay_link' AND status IN ('pending', 'underpaid') AND expires_at > ?1",
        params![now],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// Open invoices created from one payment link. The link id is stored in the
/// invoice metadata (`pay_link_id`) when the invoice is created.
pub fn count_open_invoices_for_link(
    conn: &Connection,
    link_id: &str,
    now: i64,
) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invoices
         WHERE source = 'pay_link' AND status IN ('pending', 'underpaid') AND expires_at > ?1
           AND json_valid(metadata_json)
           AND json_extract(metadata_json, '$.pay_link_id') = ?2",
        params![now, link_id],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// Mark a newly inserted invoice as originating from a public payment link.
pub fn finish_new_invoice(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    note: Option<&str>,
) -> Result<(), AppError> {
    conn.execute(
        "UPDATE invoices SET source = 'pay_link', note = ?2 WHERE id = ?1 AND store_id = ?3",
        params![invoice_id, note, store_id],
    )?;
    Ok(())
}

/// True when the invoice was NOT created by a WooCommerce/API shop (i.e. it is
/// a manual invoice or a payment-link invoice, so no shop webhook should fire).
pub fn is_non_shop_invoice(conn: &Connection, invoice_id: &str) -> Result<bool, AppError> {
    let src: Option<String> = conn
        .query_row(
            "SELECT source FROM invoices WHERE id = ?1",
            params![invoice_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(matches!(src.as_deref(), Some("manual") | Some("pay_link")))
}

fn row_to_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<PayLink> {
    let presets_raw: String = r.get(7)?;
    let presets: Vec<String> = serde_json::from_str(&presets_raw).unwrap_or_default();
    Ok(PayLink {
        id: r.get(0)?,
        store_id: r.get(1)?,
        slug: r.get(2)?,
        title: r.get(3)?,
        description: r.get(4)?,
        currency: r.get(5)?,
        fixed_amount: r.get(6)?,
        presets,
        allow_custom: r.get::<_, i64>(8)? != 0,
        min_sats: r.get(9)?,
        max_sats: r.get(10)?,
        allow_note: r.get::<_, i64>(11)? != 0,
        active: r.get::<_, i64>(12)? != 0,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        return_url: r.get(15)?,
    })
}

pub fn create(
    conn: &Connection,
    store_id: &str,
    input: CreatePayLink,
    now: i64,
) -> Result<PayLink, AppError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pay_links WHERE store_id = ?1",
        params![store_id],
        |r| r.get(0),
    )?;
    if count >= MAX_LINKS_PER_STORE {
        return Err(AppError::BadRequest(format!(
            "You already have {MAX_LINKS_PER_STORE} payment links. Delete one before adding another."
        )));
    }

    let slug = validate_slug(&input.slug)?;
    let title = clean_text(&input.title, MAX_TITLE_LEN);
    if title.is_empty() {
        return Err(AppError::BadRequest("Enter a title for this link.".into()));
    }
    let description = clean_text(&input.description, MAX_DESC_LEN);
    let currency = validate_currency(&input.currency)?;
    let return_url = validate_return_url(input.return_url.as_deref())?;
    let is_sats = currency == "SATS";

    let fixed_amount = match input.fixed_amount.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => Some(validate_amount_for_currency(s, &currency)?.0),
        _ => None,
    };

    let mut presets = Vec::new();
    if fixed_amount.is_none() {
        for raw in input.presets.iter().take(MAX_PRESETS) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (clean, _) = validate_amount_for_currency(trimmed, &currency)?;
            if !presets.contains(&clean) {
                presets.push(clean);
            }
        }
        if presets.is_empty() && !input.allow_custom {
            return Err(AppError::BadRequest(
                "Set a fixed amount, add preset amounts, or allow visitors to enter an amount."
                    .into(),
            ));
        }
    }

    let allow_custom = fixed_amount.is_none() && input.allow_custom;
    let min_sats = input
        .min_sats
        .unwrap_or(MIN_AMOUNT_SATS)
        .max(MIN_AMOUNT_SATS);
    if min_sats > crate::invoice::MAX_INVOICE_SATS {
        return Err(AppError::BadRequest(format!(
            "Minimum amount cannot exceed {} sats.",
            format_sats(crate::invoice::MAX_INVOICE_SATS)
        )));
    }
    let max_sats = match input.max_sats {
        Some(m) if m < min_sats => {
            return Err(AppError::BadRequest(
                "Maximum amount must be at least the minimum amount.".into(),
            ));
        }
        Some(m) => Some(m.min(crate::invoice::MAX_INVOICE_SATS)),
        None => None,
    };
    if is_sats {
        let ceiling = max_sats.unwrap_or(crate::invoice::MAX_INVOICE_SATS);
        let check_sats = |amt: &str| -> Result<(), AppError> {
            let n: i64 = amt
                .parse()
                .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
            if n < min_sats || n > ceiling {
                return Err(AppError::BadRequest(format!(
                    "Amounts in sats must be between {} and {} sats.",
                    format_sats(min_sats),
                    format_sats(ceiling)
                )));
            }
            Ok(())
        };
        if let Some(fixed) = fixed_amount.as_deref() {
            check_sats(fixed)?;
        }
        for preset in &presets {
            check_sats(preset)?;
        }
    }

    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM pay_links WHERE slug = ?1",
            params![slug],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Err(AppError::Conflict(
            "A payment link with that address already exists. Choose a different one.".into(),
        ));
    }

    let id = new_id("pl");
    let presets_json = serde_json::to_string(&presets)
        .map_err(|e| AppError::Internal(format!("encode presets: {e}")))?;
    conn.execute(
        "INSERT INTO pay_links (
            id, store_id, slug, title, description, currency, fixed_amount,
            presets_json, allow_custom, min_sats, max_sats, allow_note,
            active, created_at, updated_at, return_url
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?13, ?14)",
        params![
            id,
            store_id,
            slug,
            title,
            description,
            currency,
            fixed_amount,
            presets_json,
            i64::from(allow_custom),
            min_sats,
            max_sats,
            i64::from(input.allow_note),
            now,
            return_url,
        ],
    )?;

    Ok(PayLink {
        id,
        store_id: store_id.to_string(),
        slug,
        title,
        description,
        currency,
        fixed_amount,
        presets,
        allow_custom,
        min_sats,
        max_sats,
        allow_note: input.allow_note,
        return_url,
        active: true,
        created_at: now,
        updated_at: now,
    })
}

pub fn list(conn: &Connection, store_id: &str) -> Result<Vec<PayLink>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, store_id, slug, title, description, currency, fixed_amount,
                presets_json, allow_custom, min_sats, max_sats, allow_note,
                active, created_at, updated_at, return_url
         FROM pay_links
         WHERE store_id = ?1
         ORDER BY created_at DESC",
    )?;
    let rows = stmt.query_map(params![store_id], row_to_link)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn list_active_public(conn: &Connection, store_id: &str) -> Result<Vec<PayLink>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, store_id, slug, title, description, currency, fixed_amount,
                presets_json, allow_custom, min_sats, max_sats, allow_note,
                active, created_at, updated_at, return_url
         FROM pay_links
         WHERE store_id = ?1 AND active = 1
         ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map(params![store_id], row_to_link)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_by_slug(conn: &Connection, slug: &str) -> Result<Option<PayLink>, AppError> {
    let Ok(clean) = validate_slug(slug) else {
        return Ok(None);
    };
    let row = conn
        .query_row(
            "SELECT id, store_id, slug, title, description, currency, fixed_amount,
                    presets_json, allow_custom, min_sats, max_sats, allow_note,
                    active, created_at, updated_at, return_url
             FROM pay_links
             WHERE slug = ?1",
            params![clean],
            row_to_link,
        )
        .optional()?;
    Ok(row)
}

pub fn set_active(
    conn: &Connection,
    store_id: &str,
    id: &str,
    active: bool,
    now: i64,
) -> Result<bool, AppError> {
    let changed = conn.execute(
        "UPDATE pay_links SET active = ?1, updated_at = ?2 WHERE id = ?3 AND store_id = ?4",
        params![i64::from(active), now, id, store_id],
    )?;
    Ok(changed > 0)
}

pub fn delete(conn: &Connection, store_id: &str, id: &str) -> Result<bool, AppError> {
    let changed = conn.execute(
        "DELETE FROM pay_links WHERE id = ?1 AND store_id = ?2",
        params![id, store_id],
    )?;
    Ok(changed > 0)
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Normalize a merchant-chosen button label for the copy-paste website button.
/// Strips control characters, collapses whitespace runs to single spaces, caps
/// at [`MAX_BUTTON_LABEL_LEN`] characters, and falls back to
/// [`DEFAULT_BUTTON_LABEL`] when blank.
pub fn clean_button_label(raw: &str) -> String {
    let mut out = String::new();
    let mut in_space = true;
    for c in raw.chars() {
        if c.is_control() {
            continue;
        }
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return DEFAULT_BUTTON_LABEL.to_string();
    }
    trimmed.chars().take(MAX_BUTTON_LABEL_LEN).collect()
}

fn build_pay_link_url(public_base: &str, slug: &str) -> Option<String> {
    let clean_slug = validate_slug(slug).ok()?;
    let base = public_base.trim().trim_end_matches('/');
    let url = format!("{base}/pay/{clean_slug}");
    if !crate::routes::invoices::valid_return_url(&url) {
        return None;
    }
    Some(url)
}

/// Build a zero-JavaScript, plain HTML `<a>` button snippet for a Pay Page.
///
/// Works on any static website, blog, newsletter, or profile page with no
/// third-party scripts or plugins. Carries an inert `data-ebp-pay="<slug>"`
/// attribute so future opt-in embeds (v1.1) can enhance the same pasted HTML
/// without breaking existing buttons.
pub fn website_button_html(
    public_base: &str,
    slug: &str,
    label: &str,
    accent: Option<&str>,
) -> Option<String> {
    let clean_slug = validate_slug(slug).ok()?;
    let url = build_pay_link_url(public_base, &clean_slug)?;
    let bg = accent
        .and_then(crate::brand::valid_accent)
        .unwrap_or_else(|| DEFAULT_BUTTON_ACCENT.to_string());
    let fg = crate::brand::on_accent(&bg);
    let text = escape_html(&clean_button_label(label));
    let safe_url = escape_html(&url);
    Some(format!(
        "<a href=\"{safe_url}\" target=\"_blank\" rel=\"noopener noreferrer\" data-ebp-pay=\"{clean_slug}\" style=\"display:inline-block;padding:12px 20px;background:{bg};color:{fg};font-family:system-ui,-apple-system,sans-serif;font-weight:600;font-size:16px;line-height:1.2;border-radius:10px;text-decoration:none\">{text}</a>"
    ))
}

/// Build a plain Markdown link snippet for a Pay Page (for newsletters, docs,
/// GitHub, Notion, or Substack).
pub fn website_button_markdown(public_base: &str, slug: &str, label: &str) -> Option<String> {
    let url = build_pay_link_url(public_base, slug)?;
    let cleaned = clean_button_label(label);
    let mut escaped = String::with_capacity(cleaned.len());
    for c in cleaned.chars() {
        match c {
            '\\' | '[' | ']' => {
                escaped.push('\\');
                escaped.push(c);
            }
            _ => escaped.push(c),
        }
    }
    Some(format!("[{escaped}]({url})"))
}

fn format_sats(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 && ch != '-' {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Format a fiat amount string with two decimal places for standard fiat
/// currencies (`"1"` → `"1.00"`, `"1.5"` → `"1.50"`, `"1.25"` → `"1.25"`),
/// while keeping zero-decimal `JPY` whole (`"500"` → `"500"`).
/// Uses pure string manipulation so there is zero floating-point rounding drift.
pub fn format_fiat_amount(currency: &str, amt: &str) -> String {
    let t = amt.trim();
    if currency.eq_ignore_ascii_case("JPY") {
        return t.to_string();
    }
    let mut parts = t.split('.');
    let whole_raw = parts.next().unwrap_or("");
    let frac_opt = parts.next();
    if parts.next().is_some()
        || whole_raw.is_empty()
        || !whole_raw.bytes().all(|b| b.is_ascii_digit())
    {
        return t.to_string();
    }
    let whole = whole_raw.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    match frac_opt {
        None => format!("{whole}.00"),
        Some(f) if f.len() == 1 && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{whole}.{f}0")
        }
        Some(f) if f.len() == 2 && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{whole}.{f}")
        }
        Some(_) => t.to_string(),
    }
}

fn format_display_amount(currency: &str, amt: &str) -> String {
    if currency == "SATS" {
        if let Ok(n) = amt.parse::<i64>() {
            return format!("{} sats", format_sats(n));
        }
        format!("{amt} sats")
    } else {
        format!("{currency} {}", format_fiat_amount(currency, amt))
    }
}

fn logo_markup(logo_url: Option<&str>) -> String {
    match logo_url.filter(|u| u.starts_with("/brand/logo")) {
        Some(u) => format!("<img class=\"logo\" src=\"{}\" alt=\"\">", escape_html(u)),
        None => "<span class=\"dot\" aria-hidden=\"true\"></span>".to_string(),
    }
}

/// Server-side rendered HTML for `GET /pay` (directory of active payment links).
/// Strict CSP-compliant: zero inline `<style>`, `<script>`, or `style=""`.
pub fn render_directory_html(
    store_name: &str,
    logo_url: Option<&str>,
    links: &[PayLink],
    is_test_mode: bool,
) -> String {
    let safe_store = escape_html(store_name);
    let logo = logo_markup(logo_url);
    let test_banner = if is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
    let items_html = if links.is_empty() {
        "<p class=\"muted\">No payment links are active right now.</p>".to_string()
    } else {
        let mut buf = String::from("<div class=\"link-list\">\n");
        for l in links {
            let safe_slug = escape_html(&l.slug);
            let safe_title = escape_html(&l.title);
            let safe_desc = if l.description.is_empty() {
                String::new()
            } else {
                format!(
                    "<span class=\"item-desc\">{}</span>",
                    escape_html(&l.description)
                )
            };
            let badge = match &l.fixed_amount {
                Some(a) => escape_html(&format_display_amount(&l.currency, a)),
                None => "Choose amount".to_string(),
            };
            buf.push_str(&format!(
                "<a class=\"item\" href=\"/pay/{safe_slug}\"><span class=\"item-text\"><strong>{safe_title}</strong>{safe_desc}</span><span class=\"pill\">{badge}</span></a>\n"
            ));
        }
        buf.push_str("</div>");
        buf
    };

    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>Pay {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css\">\n\
</head>\n\
<body>\n\
<main>\n\
{test_banner}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo}<div><h1>{safe_store}</h1><div class=\"sub\">Pay with Bitcoin (Lightning or Ark)</div></div></div></header>\n\
{items_html}\n\
<footer><span>Bitcoin payments cannot be reversed.</span><span>Powered by Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
</body>\n\
</html>"
    )
}

/// Server-side rendered HTML for `GET /pay/{slug}` (and validation errors on `POST`).
/// Zero JavaScript, zero inline styles, 100% CSP-compliant.
pub fn render_link_html(
    store_name: &str,
    logo_url: Option<&str>,
    link: &PayLink,
    is_test_mode: bool,
    paused: bool,
    error_msg: Option<&str>,
) -> String {
    render_link_html_inner(
        store_name,
        logo_url,
        link,
        is_test_mode,
        paused,
        error_msg,
        None,
    )
}

/// Same page, with a progressive proof-of-work challenge (loads the
/// self-hosted browser WebCrypto solver). Used only when the pool is under pressure
/// or the client has already created several invoices.
pub fn render_link_html_with_pow(
    store_name: &str,
    logo_url: Option<&str>,
    link: &PayLink,
    is_test_mode: bool,
    paused: bool,
    error_msg: Option<&str>,
    pow: Option<&crate::pow::PowChallenge>,
) -> String {
    render_link_html_inner(
        store_name,
        logo_url,
        link,
        is_test_mode,
        paused,
        error_msg,
        pow,
    )
}

fn render_link_html_inner(
    store_name: &str,
    logo_url: Option<&str>,
    link: &PayLink,
    is_test_mode: bool,
    paused: bool,
    error_msg: Option<&str>,
    pow: Option<&crate::pow::PowChallenge>,
) -> String {
    let safe_store = escape_html(store_name);
    let safe_slug = escape_html(&link.slug);
    let safe_title = escape_html(&link.title);
    let logo = logo_markup(logo_url);
    let test_banner = if is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
    let desc_html = if link.description.is_empty() {
        String::new()
    } else {
        format!("<p class=\"desc\">{}</p>\n", escape_html(&link.description))
    };
    let err_html = match error_msg {
        Some(e) => format!(
            "<div class=\"err\" role=\"alert\">{}</div>\n",
            escape_html(e)
        ),
        None => String::new(),
    };

    let form_html = if paused {
        "<div class=\"err\">Payments are paused right now. Please try again later.</div>"
            .to_string()
    } else {
        let pow_attr = match pow {
            Some(c) => format!(" data-pow-bits=\"{}\"", c.difficulty),
            None => String::new(),
        };
        let mut body = format!("<form method=\"post\" action=\"/pay/{safe_slug}\"{pow_attr}>\n");
        if let Some(c) = pow {
            body.push_str(&format!(
                "<input type=\"hidden\" name=\"pow_challenge\" value=\"{}\">\n\
<input type=\"hidden\" name=\"pow_nonce\" id=\"pow-nonce\" value=\"\">\n\
<p class=\"muted\" id=\"pow-status\" role=\"status\" aria-live=\"polite\">Quick anti-spam check…</p>\n\
<noscript><div class=\"err\">This payment page needs JavaScript for a quick anti-spam check. Enable JavaScript and reload.</div></noscript>\n",
                escape_html(&c.token)
            ));
        }
        if link.fixed_amount.is_none() && link.allow_custom {
            // HTML forms submit via their first submit button on Enter; put a
            // visually-hidden default button first so pressing Enter in the
            // custom amount or note box never accidentally picks preset #1.
            body.push_str(
                "<button class=\"sr-only\" type=\"submit\" tabindex=\"-1\" aria-hidden=\"true\">Continue to Bitcoin checkout</button>\n",
            );
        }
        if link.allow_note {
            body.push_str(&format!(
                "<label class=\"lbl\" for=\"note\">Note (optional)</label>\n\
<input id=\"note\" name=\"note\" type=\"text\" maxlength=\"{MAX_NOTE_LEN}\" autocomplete=\"off\" placeholder=\"For example, your order or message\">\n"
            ));
        }
        if let Some(fixed) = &link.fixed_amount {
            let amt_label = escape_html(&format_display_amount(&link.currency, fixed));
            body.push_str(&format!(
                "<div class=\"amt-box\"><div class=\"amt-lbl\">Amount</div><div class=\"amt\">{amt_label}</div></div>\n\
<button class=\"btn primary\" type=\"submit\">Pay {amt_label} with Bitcoin</button>\n"
            ));
        } else {
            if !link.presets.is_empty() {
                body.push_str("<div class=\"lbl\">Pick an amount</div>\n<div class=\"presets\">\n");
                for p in &link.presets {
                    let safe_p = escape_html(p);
                    let label = escape_html(&format_display_amount(&link.currency, p));
                    body.push_str(&format!(
                        "<button class=\"btn preset\" type=\"submit\" name=\"preset\" value=\"{safe_p}\">{label}</button>\n"
                    ));
                }
                body.push_str("</div>\n");
            }
            if link.allow_custom {
                let unit = if link.currency == "SATS" {
                    "sats".to_string()
                } else {
                    escape_html(&link.currency)
                };
                let ph = if link.currency == "SATS" {
                    "5000"
                } else if link.currency == "JPY" {
                    "1000"
                } else {
                    "10.00"
                };
                let input_mode = if link.currency == "SATS" {
                    "numeric"
                } else {
                    "decimal"
                };
                body.push_str(&format!(
                    "<div class=\"custom\">\n\
<label class=\"lbl\" for=\"amount\">Or enter an amount ({unit})</label>\n\
<input id=\"amount\" name=\"amount\" type=\"text\" inputmode=\"{input_mode}\" autocomplete=\"off\" placeholder=\"{ph}\">\n\
<button class=\"btn primary\" type=\"submit\">Continue to Bitcoin checkout</button>\n\
</div>\n"
                ));
            }
        }
        body.push_str("</form>");
        body
    };

    let pow_script = if pow.is_some() {
        "<script src=\"/assets/pay-pow.js\" defer></script>\n"
    } else {
        ""
    };
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>{safe_title} — {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css\">\n\
</head>\n\
<body>\n\
<main>\n\
{test_banner}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo}<div><h1>{safe_store}</h1><div class=\"sub\">Bitcoin payment (Lightning or Ark)</div></div></div></header>\n\
<h2 class=\"title\">{safe_title}</h2>\n\
{desc_html}\
{err_html}\
{form_html}\n\
<footer><span>Bitcoin payments cannot be reversed. No account or tracking.</span><span>Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
{pow_script}\
</body>\n\
</html>"
    )
}

/// Server-side rendered friendly HTML notice for paused, removed, or unavailable
/// Pay Pages (so visitors never hit raw JSON errors). Zero JS, strict CSP.
pub fn render_notice_html(
    store_name: Option<&str>,
    logo_url: Option<&str>,
    heading: &str,
    message: &str,
    action_href: Option<&str>,
    action_label: Option<&str>,
    is_test_mode: bool,
) -> String {
    let safe_store = escape_html(store_name.unwrap_or("Easy Bitcoin Payments"));
    let safe_heading = escape_html(heading);
    let safe_message = escape_html(message);
    let logo = logo_markup(logo_url);
    let test_banner = if is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
    let action_html = match (action_href, action_label) {
        (Some(href), Some(label)) if href.starts_with('/') && !href.starts_with("//") => {
            format!(
                "<p><a class=\"btn\" href=\"{}\">{}</a></p>\n",
                escape_html(href),
                escape_html(label)
            )
        }
        _ => String::new(),
    };
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>{safe_heading} — {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css\">\n\
</head>\n\
<body>\n\
<main>\n\
{test_banner}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo}<div><h1>{safe_store}</h1><div class=\"sub\">Bitcoin payments (Lightning or Ark)</div></div></div></header>\n\
<h2 class=\"title\">{safe_heading}</h2>\n\
<p class=\"desc\">{safe_message}</p>\n\
{action_html}\
<footer><span>No account or tracking.</span><span>Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
</body>\n\
</html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::store;

    fn usd_quote() -> RateQuote {
        RateQuote {
            currency: "USD".into(),
            fiat_per_btc: 100_000.0,
            source: "median(test)".into(),
            quoted_at: 1_700_000_000,
        }
    }

    #[test]
    fn slug_validation_rejects_reserved_and_unsafe_characters() {
        assert_eq!(validate_slug("Coffee-Tip").unwrap(), "coffee-tip");
        assert!(validate_slug("").is_err());
        assert!(validate_slug("-bad").is_err());
        assert!(validate_slug("bad-").is_err());
        assert!(validate_slug("a--b").is_err());
        assert!(validate_slug("a/b").is_err());
        assert!(validate_slug("a; DROP TABLE pay_links").is_err());
        assert!(validate_slug("admin").is_err());
        assert!(validate_slug("api").is_err());
        assert!(validate_slug(&"a".repeat(MAX_SLUG_LEN + 1)).is_err());
    }

    #[test]
    fn return_url_validation_rejects_unsafe_urls() {
        assert_eq!(validate_return_url(None).unwrap(), None);
        assert_eq!(validate_return_url(Some("   ")).unwrap(), None);
        assert_eq!(
            validate_return_url(Some(" https://example.org/donate ")).unwrap(),
            Some("https://example.org/donate".into())
        );
        assert_eq!(
            validate_return_url(Some("HTTPS://Example.Org/Thanks")).unwrap(),
            Some("https://Example.Org/Thanks".into())
        );
        assert_eq!(
            validate_return_url(Some("http://localhost:8080/thanks")).unwrap(),
            Some("http://localhost:8080/thanks".into())
        );
        // Bare domain addresses without a scheme default cleanly to https://.
        assert_eq!(
            validate_return_url(Some("easybitcoinpayments.xyz")).unwrap(),
            Some("https://easybitcoinpayments.xyz".into())
        );
        assert_eq!(
            validate_return_url(Some(" www.example.org/thanks?ok=1#done ")).unwrap(),
            Some("https://www.example.org/thanks?ok=1#done".into())
        );
        assert_eq!(
            validate_return_url(Some("example.com:8443/thanks")).unwrap(),
            Some("https://example.com:8443/thanks".into())
        );
        for bad in [
            "javascript:alert(1)",
            "javascript:123",
            "data:text/html,hi",
            "mailto:owner@example.com",
            "/pay/coffee",
            "//evil.example/donate",
            "thanks",
            ".example.com",
            "example..com",
            "example.com.",
            "example.org@evil.example/donate",
            "https://example.org@evil.example/donate",
            "https://\\evil.example/donate",
            "https://example.org\\@evil.example/donate",
            "https://#evil",
            "https://:443/",
            "https://[bad",
            "https://example.com/a b",
            "example.com/a b",
            "https://example.com/\n",
            "ftp://example.com",
        ] {
            assert!(
                validate_return_url(Some(bad)).is_err(),
                "{bad:?} must be refused"
            );
        }
        let overlong = format!("https://example.org/{}", "a".repeat(500));
        assert!(validate_return_url(Some(&overlong)).is_err());
    }

    #[test]
    fn fixed_link_ignores_tampered_client_amounts() {
        let link = PayLink {
            id: "pl_1".into(),
            store_id: "st_1".into(),
            slug: "consulting".into(),
            title: "Consulting".into(),
            description: String::new(),
            currency: "USD".into(),
            fixed_amount: Some("50".into()),
            presets: vec![],
            allow_custom: false,
            min_sats: MIN_AMOUNT_SATS,
            max_sats: None,
            allow_note: false,
            return_url: None,
            active: true,
            created_at: 1,
            updated_at: 1,
        };
        // Even if an attacker submits amount=0.01 or preset=1, fixed_amount (50 USD = 50,000 sats) wins.
        let r = resolve_charge(
            &link,
            Some("1"),
            Some("0.01"),
            Some(&usd_quote()),
            10_000_000,
        )
        .unwrap();
        assert_eq!(r.amount_sats, 50_000);
        assert_eq!(r.fiat_amount.as_deref(), Some("50.00"));

        // A quote in the wrong currency is refused instead of converting with the wrong rate.
        let mut eur_quote = usd_quote();
        eur_quote.currency = "EUR".into();
        assert!(matches!(
            resolve_charge(&link, None, None, Some(&eur_quote), 10_000_000),
            Err(AppError::Unavailable(_))
        ));
    }

    #[test]
    fn fiat_display_always_shows_two_decimals_except_jpy_and_sats() {
        assert_eq!(format_fiat_amount("USD", "1"), "1.00");
        assert_eq!(format_fiat_amount("USD", "001"), "1.00");
        assert_eq!(format_fiat_amount("USD", "0.5"), "0.50");
        assert_eq!(format_fiat_amount("EUR", "1.5"), "1.50");
        assert_eq!(format_fiat_amount("GBP", "12.34"), "12.34");
        assert_eq!(format_fiat_amount("USD", " 25 "), "25.00");
        // Zero-decimal currency stays whole.
        assert_eq!(format_fiat_amount("JPY", "500"), "500");
        assert_eq!(format_fiat_amount("jpy", "1000"), "1000");
        // Fallback leaves unexpected strings unchanged rather than corrupting them.
        assert_eq!(format_fiat_amount("USD", "abc"), "abc");
        assert_eq!(format_fiat_amount("USD", "1.2.3"), "1.2.3");
        assert_eq!(format_fiat_amount("USD", "1.234"), "1.234");
        assert_eq!(format_fiat_amount("USD", ".5"), ".5");
        assert_eq!(format_fiat_amount("USD", "1.a"), "1.a");
        assert_eq!(format_fiat_amount("USD", "1.2a"), "1.2a");

        assert_eq!(format_display_amount("USD", "1"), "USD 1.00");
        assert_eq!(format_display_amount("USD", "2.5"), "USD 2.50");
        assert_eq!(format_display_amount("JPY", "500"), "JPY 500");
        assert_eq!(format_display_amount("SATS", "5000"), "5,000 sats");
    }

    #[test]
    fn presets_and_bounds_are_strictly_enforced() {
        let link = PayLink {
            id: "pl_2".into(),
            store_id: "st_1".into(),
            slug: "tips".into(),
            title: "Tips".into(),
            description: String::new(),
            currency: "SATS".into(),
            fixed_amount: None,
            presets: vec!["5000".into(), "10000".into()],
            allow_custom: false,
            min_sats: 1_000,
            max_sats: Some(50_000),
            allow_note: true,
            return_url: None,
            active: true,
            created_at: 1,
            updated_at: 1,
        };
        // Unlisted preset rejected when allow_custom is false.
        assert!(resolve_charge(&link, Some("1000"), None, None, 10_000_000).is_err());
        assert!(resolve_charge(&link, None, Some("5000"), None, 10_000_000).is_err());
        // Valid preset accepted.
        let ok = resolve_charge(&link, Some("5000"), None, None, 10_000_000).unwrap();
        assert_eq!(ok.amount_sats, 5_000);

        // With custom allowed: enforce min_sats and max_sats.
        let mut custom = link.clone();
        custom.allow_custom = true;
        assert!(resolve_charge(&custom, None, Some("999"), None, 10_000_000).is_err());
        assert!(resolve_charge(&custom, None, Some("50001"), None, 10_000_000).is_err());
        assert!(resolve_charge(&custom, None, Some("NaN"), None, 10_000_000).is_err());
        assert_eq!(
            resolve_charge(&custom, None, Some("25000"), None, 10_000_000)
                .unwrap()
                .amount_sats,
            25_000
        );
    }

    #[test]
    fn rendered_html_escapes_xss_and_obeys_strict_csp() {
        let link = PayLink {
            id: "pl_xss".into(),
            store_id: "st_1".into(),
            slug: "tip-jar".into(),
            title: "<script>alert(1)</script>".into(),
            description: "Give \"a\" tip & smile".into(),
            currency: "USD".into(),
            fixed_amount: None,
            presets: vec!["5".into()],
            allow_custom: true,
            min_sats: 1_000,
            max_sats: None,
            allow_note: true,
            return_url: None,
            active: true,
            created_at: 1,
            updated_at: 1,
        };
        let html = render_link_html(
            "Bob's <Shop>",
            Some("https://evil.example/logo.png"),
            &link,
            true,
            false,
            Some("<b>bad</b>"),
        );
        assert!(html.contains("/assets/pay.css"));
        assert!(!html.contains("<style>"));
        assert!(!html.contains("style=\""));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("evil.example"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("Bob&#39;s &lt;Shop&gt;"));
        assert!(html.contains("&lt;b&gt;bad&lt;/b&gt;"));
        // Stored whole preset "5" renders as "USD 5.00" while keeping value="5" for backwards compatibility.
        assert!(html.contains("value=\"5\">USD 5.00</button>"));

        // Pressing Enter in the custom amount input must activate a default submit
        // button WITHOUT name="preset", not the first preset button.
        let form = html.split("<form ").nth(1).unwrap();
        let first_btn = form.split("<button ").nth(1).unwrap();
        assert!(
            !first_btn
                .split('>')
                .next()
                .unwrap()
                .contains("name=\"preset\""),
            "first submit button must not be a preset button: {first_btn}"
        );
    }

    #[tokio::test]
    async fn create_rejects_out_of_range_sats_amounts() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Test Shop", None)?;
            // Fixed sats below MIN_AMOUNT_SATS rejected at creation time.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "too-small".into(),
                    title: "Too small".into(),
                    description: String::new(),
                    currency: "SATS".into(),
                    fixed_amount: Some("500".into()),
                    presets: vec![],
                    allow_custom: false,
                    min_sats: None,
                    max_sats: None,
                    allow_note: false,
                    return_url: None,
                },
                1_700_000_000,
            )
            .is_err());
            // Preset above max_sats rejected at creation time.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "preset-over".into(),
                    title: "Preset over".into(),
                    description: String::new(),
                    currency: "SATS".into(),
                    fixed_amount: None,
                    presets: vec!["5000".into(), "60000".into()],
                    allow_custom: false,
                    min_sats: Some(1_000),
                    max_sats: Some(50_000),
                    allow_note: false,
                    return_url: None,
                },
                1_700_000_000,
            )
            .is_err());
            // min_sats above MAX_INVOICE_SATS rejected.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "min-over".into(),
                    title: "Min over".into(),
                    description: String::new(),
                    currency: "SATS".into(),
                    fixed_amount: None,
                    presets: vec![],
                    allow_custom: true,
                    min_sats: Some(crate::invoice::MAX_INVOICE_SATS + 1),
                    max_sats: None,
                    allow_note: false,
                    return_url: None,
                },
                1_700_000_000,
            )
            .is_err());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn crud_and_open_invoice_cap_round_trip() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Test Shop", None)?;
            assert!(!is_enabled(conn)?);
            set_enabled(conn, true)?;
            assert!(is_enabled(conn)?);

            let created = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Buy a coffee".into(),
                    description: "Thanks!".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("5".into()),
                    presets: vec![],
                    allow_custom: false,
                    min_sats: None,
                    max_sats: None,
                    allow_note: true,
                    return_url: Some("https://example.org/thanks".into()),
                },
                1_700_000_000,
            )?;
            assert_eq!(created.slug, "coffee");
            assert_eq!(
                created.return_url.as_deref(),
                Some("https://example.org/thanks")
            );
            assert_eq!(list(conn, &s.id)?.len(), 1);
            let fetched = get_by_slug(conn, "coffee")?.unwrap();
            assert_eq!(fetched.id, created.id);
            assert_eq!(
                fetched.return_url.as_deref(),
                Some("https://example.org/thanks")
            );

            // Duplicate slug refused.
            let dup = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Dup".into(),
                    description: String::new(),
                    currency: "SATS".into(),
                    fixed_amount: Some("2000".into()),
                    presets: vec![],
                    allow_custom: false,
                    min_sats: None,
                    max_sats: None,
                    allow_note: false,
                    return_url: None,
                },
                1_700_000_001,
            );
            assert!(matches!(dup, Err(AppError::Conflict(_))));

            // Toggle active off hides from public list.
            assert!(set_active(conn, &s.id, &created.id, false, 1_700_000_002)?);
            assert!(list_active_public(conn, &s.id)?.is_empty());

            // Delete removes link.
            assert!(delete(conn, &s.id, &created.id)?);
            assert!(list(conn, &s.id)?.is_empty());
            assert_eq!(count_open_invoices(conn, 1_700_000_000)?, 0);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn fuzz_pay_links_validation() {
        use crate::fuzz::{cases, Rng};

        let url_seeds: &[&[u8]] = &[
            b"https://example.org/thanks",
            b"http://localhost:8080/done",
            b"example.org/thanks",
            b"example.org:8443/done",
            b"example.org:0/done",
            b"https://example.org:0/done",
            b"javascript:alert(1)",
            b"javascript:123",
            b"//evil.example/donate",
            b"https://user:pass@example.org/",
            b"https://example.org/\r\nX-Injected: 1",
        ];

        assert!(validate_return_url(Some("example.org:0/done")).is_err());
        assert!(validate_return_url(Some("https://example.org:0/done")).is_err());

        for case in 0..cases(600) {
            let mut rng = Rng::for_case(0x9A71_110C, case);
            let raw_url = if rng.below(2) == 0 {
                let s = url_seeds[rng.below(url_seeds.len() as u64) as usize];
                rng.mutate(s)
            } else {
                rng.bytes(180)
            };
            let url_str = String::from_utf8_lossy(&raw_url);
            if let Ok(Some(u)) = validate_return_url(Some(&url_str)) {
                assert!(
                    u.starts_with("https://") || u.starts_with("http://"),
                    "case {case}: non-http(s) url accepted: {u}"
                );
                assert!(u.len() <= 512, "case {case}: overlong url");
                assert!(
                    !u.chars()
                        .any(|c| c.is_control() || c.is_whitespace() || c == '\\'),
                    "case {case}: control/whitespace/backslash in url: {u:?}"
                );
                let after_scheme = u
                    .strip_prefix("https://")
                    .or_else(|| u.strip_prefix("http://"))
                    .unwrap();
                let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
                assert!(
                    !authority.contains('@'),
                    "case {case}: credentials in authority: {u}"
                );
                let parsed = reqwest::Url::parse(&u).expect("accepted URL must parse");
                assert_ne!(parsed.port(), Some(0), "case {case}: port 0 accepted: {u}");
            }

            let raw_slug = rng.bytes(60);
            let slug_str = String::from_utf8_lossy(&raw_slug);
            if let Ok(slug) = validate_slug(&slug_str) {
                assert!((1..=MAX_SLUG_LEN).contains(&slug.len()), "case {case}");
                assert!(
                    slug.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                    "case {case}: bad slug {slug}"
                );
                assert!(!slug.starts_with('-') && !slug.ends_with('-') && !slug.contains("--"));
            }

            let raw_amt = rng.bytes(24);
            let amt_str = String::from_utf8_lossy(&raw_amt);
            let is_sats = rng.below(2) == 0;
            if let Ok((_canon, val)) = validate_amount_str(&amt_str, is_sats) {
                assert!(
                    val.is_finite() && val > 0.0,
                    "case {case}: non-positive {val}"
                );
            }
        }
    }

    #[test]
    fn fuzz_resolve_charge_bounds_and_tamper_resistance() {
        use crate::fuzz::{cases, Rng};

        let quote = usd_quote();
        let wrong_quote = RateQuote {
            currency: "EUR".into(),
            fiat_per_btc: 90_000.0,
            source: "median(test)".into(),
            quoted_at: 1_700_000_000,
        };
        let base_link = PayLink {
            id: "pl_fuzz".into(),
            store_id: "st_fuzz".into(),
            slug: "tip".into(),
            title: "Tip".into(),
            description: String::new(),
            currency: "USD".into(),
            fixed_amount: None,
            presets: vec!["5".into(), "10".into(), "25".into()],
            allow_custom: true,
            min_sats: 1_500,
            max_sats: Some(500_000),
            allow_note: true,
            return_url: None,
            active: true,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
        };

        for case in 0..cases(500) {
            let mut rng = Rng::for_case(0x7A39_E412, case);
            let raw_preset = rng.bytes(24);
            let raw_custom = rng.bytes(24);
            let preset_s = String::from_utf8_lossy(&raw_preset);
            let custom_s = String::from_utf8_lossy(&raw_custom);
            let server_max = (rng.below(400_000) as i64) + 50_000;

            // 1. Fixed-amount links must ALWAYS ignore tampered client preset/custom inputs.
            let mut fixed = base_link.clone();
            fixed.fixed_amount = Some("10".into());
            let fixed_res = resolve_charge(
                &fixed,
                Some(&preset_s),
                Some(&custom_s),
                Some(&quote),
                server_max,
            )
            .expect("fixed USD $10 at $100k/BTC = 10_000 sats fits bounds");
            assert_eq!(
                fixed_res.amount_sats, 10_000,
                "case {case}: tampered inputs altered fixed charge"
            );

            // 2. Wrong-currency quotes must ALWAYS fail closed for fiat links.
            assert!(
                resolve_charge(&fixed, None, None, Some(&wrong_quote), server_max).is_err(),
                "case {case}: wrong currency quote accepted"
            );

            // 3. Preset-only links must refuse any submitted preset not in link.presets.
            let mut preset_only = base_link.clone();
            preset_only.allow_custom = false;
            let trimmed_p = preset_s.trim();
            if !trimmed_p.is_empty() && !preset_only.presets.iter().any(|x| x == trimmed_p) {
                assert!(
                    resolve_charge(
                        &preset_only,
                        Some(&preset_s),
                        Some(&custom_s),
                        Some(&quote),
                        server_max
                    )
                    .is_err(),
                    "case {case}: non-preset {preset_s:?} accepted on preset-only link"
                );
            }

            // 4. Custom-amount links must obey floor and ceiling for every accepted submission.
            if let Ok(resolved) =
                resolve_charge(&base_link, None, Some(&custom_s), Some(&quote), server_max)
            {
                let floor = base_link.min_sats.max(MIN_AMOUNT_SATS);
                let ceiling = base_link
                    .max_sats
                    .map(|m| m.min(server_max))
                    .unwrap_or(server_max)
                    .min(crate::invoice::MAX_INVOICE_SATS);
                assert!(
                    resolved.amount_sats >= floor && resolved.amount_sats <= ceiling,
                    "case {case}: resolved {} outside [{floor}, {ceiling}]",
                    resolved.amount_sats
                );
            }
        }
    }

    #[test]
    fn fuzz_render_link_html_escapes_untrusted_text() {
        use crate::fuzz::{cases, Rng};

        let xss_seeds: &[&[u8]] = &[
            b"<script>alert(1)</script>",
            b"\"><img src=x onerror=alert(1)>",
            b"/brand/logo?v=\" onerror=\"alert(1)",
            b"javascript:alert(1)",
            b"' onmouseover='alert(1)",
            b"</title><script>evil()</script>",
        ];

        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0xB41D_8821, case);
            let mut pick = || {
                if rng.below(2) == 0 {
                    let s = xss_seeds[rng.below(xss_seeds.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(s)).into_owned()
                } else {
                    String::from_utf8_lossy(&rng.bytes(80)).into_owned()
                }
            };
            let store_name = pick();
            let logo = pick();
            let err = pick();
            let link = PayLink {
                id: "pl_xss".into(),
                store_id: "st_xss".into(),
                slug: "coffee".into(),
                title: pick(),
                description: pick(),
                currency: "USD".into(),
                fixed_amount: None,
                presets: vec!["5".into()],
                allow_custom: true,
                min_sats: 1_500,
                max_sats: None,
                allow_note: true,
                return_url: None,
                active: true,
                created_at: 1_700_000_000,
                updated_at: 1_700_000_000,
            };

            let html = render_link_html(
                &store_name,
                Some(&logo),
                &link,
                rng.below(2) == 0,
                rng.below(2) == 0,
                Some(&err),
            );
            let lower = html.to_ascii_lowercase();
            assert!(
                !lower.contains("<script"),
                "case {case}: raw <script in rendered HTML"
            );
            assert!(
                !lower.contains("src=\"javascript:"),
                "case {case}: javascript: img src in rendered HTML"
            );
            // Every `<img` tag in the output must come exclusively from our safe
            // `/brand/logo` template with exactly 6 double-quotes (`class`, `src`, `alt`).
            for (idx, _) in lower.match_indices("<img") {
                let tail = &html[idx..];
                let end = tail.find('>').expect("img tag must close");
                let tag = &tail[..=end];
                assert!(
                    tag.starts_with("<img class=\"logo\" src=\"/brand/logo")
                        && tag.ends_with("\" alt=\"\">")
                        && tag.bytes().filter(|&b| b == b'"').count() == 6,
                    "case {case}: unexpected img tag: {tag}"
                );
            }
        }
    }

    #[test]
    fn forgiving_amount_parsing_accepts_symbols_and_thousands_commas_safely() {
        // Currency symbols and leading decimals are accepted cleanly for fiat.
        assert_eq!(validate_amount_str("$5", false).unwrap().0, "5");
        assert_eq!(validate_amount_str("$ 5.00", false).unwrap().0, "5.00");
        assert_eq!(validate_amount_str("€10.50", false).unwrap().0, "10.50");
        assert_eq!(validate_amount_str("£25", false).unwrap().0, "25");
        assert_eq!(validate_amount_str("¥1000", false).unwrap().0, "1000");
        assert_eq!(validate_amount_str(".50", false).unwrap().0, "0.50");
        assert_eq!(validate_amount_str("$.5", false).unwrap().0, "0.5");

        // Fiat commas are ambiguous (`1,500` is 1.50 in much of Europe and 1,500
        // in the US), so every comma form is refused for fiat.
        for bad in [
            "10,50",
            "1,5",
            "0,99",
            ",500",
            "500,",
            "1,,000",
            "12,34",
            "1,2345",
            "1,500",
            "10,000",
            "0,500",
            "1,250.50",
            "1,000,000",
            "5,000",
            "$$5",
            "€$10",
            "$",
            ".,",
            "5.1,0",
        ] {
            assert!(
                validate_amount_str(bad, false).is_err(),
                "{bad:?} must be refused"
            );
        }

        // A symbol must match the Pay Page currency.
        assert_eq!(
            validate_amount_for_currency("€10.50", "EUR").unwrap().0,
            "10.50"
        );
        assert_eq!(
            validate_amount_for_currency("$5.00", "USD").unwrap().0,
            "5.00"
        );
        assert!(validate_amount_for_currency("$5", "EUR").is_err());
        assert!(validate_amount_for_currency("€5", "USD").is_err());
        assert!(validate_amount_for_currency("£5", "JPY").is_err());

        // JPY must be a whole number (no fractional yen), with no commas.
        assert_eq!(
            validate_amount_for_currency("¥1500", "JPY").unwrap().0,
            "1500"
        );
        assert!(validate_amount_for_currency("1,500", "JPY").is_err());
        assert!(validate_amount_for_currency("10.50", "JPY").is_err());
        assert!(validate_amount_for_currency("10.0", "JPY").is_err());

        // SATS accepts thousands commas like 5,000 and rejects decimals.
        assert_eq!(
            validate_amount_for_currency("5,000", "SATS").unwrap().0,
            "5000"
        );
        assert!(validate_amount_for_currency("5000.5", "SATS").is_err());

        // resolve_charge handles "$5.50" cleanly for a custom USD Pay Page and
        // refuses the ambiguous "$1,000" form.
        let link = PayLink {
            id: "pl_sym".into(),
            store_id: "st_1".into(),
            slug: "tips".into(),
            title: "Tips".into(),
            description: String::new(),
            currency: "USD".into(),
            fixed_amount: None,
            presets: vec!["5".into()],
            allow_custom: true,
            min_sats: MIN_AMOUNT_SATS,
            max_sats: None,
            allow_note: false,
            return_url: None,
            active: true,
            created_at: 1,
            updated_at: 1,
        };
        let r = resolve_charge(&link, None, Some("$5.50"), Some(&usd_quote()), 10_000_000).unwrap();
        assert_eq!(r.amount_sats, 5_500);
        assert_eq!(r.fiat_amount.as_deref(), Some("5.50"));

        let r2 =
            resolve_charge(&link, None, Some("$1000"), Some(&usd_quote()), 10_000_000).unwrap();
        assert_eq!(r2.amount_sats, 1_000_000);
        assert_eq!(r2.fiat_amount.as_deref(), Some("1000.00"));

        for bad in ["$1,000", "10,50", "1,500", "€5"] {
            assert!(
                resolve_charge(&link, None, Some(bad), Some(&usd_quote()), 10_000_000).is_err(),
                "{bad:?} must be refused for a USD pay page"
            );
        }
    }

    #[test]
    fn render_notice_html_is_escaped_strict_csp_and_only_allows_relative_actions() {
        let html = render_notice_html(
            Some("Joe's <Shop>"),
            Some("/brand/logo?v=1"),
            "Pay page paused",
            "Check <script>alert(1)</script> later.",
            Some("/pay"),
            Some("See other pay pages"),
            true,
        );
        assert!(html.contains("/assets/pay.css"));
        assert!(html.contains("Joe&#39;s &lt;Shop&gt;"));
        assert!(html.contains("Pay page paused"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("href=\"/pay\""));
        assert!(html.contains("See other pay pages"));
        assert!(html.contains("TEST MODE: play money (signet). Nothing here is real."));
        assert!(!html.to_ascii_lowercase().contains("<script"));
        assert!(!html.to_ascii_lowercase().contains("style="));

        // Unsafe action hrefs are omitted instead of rendered.
        for bad_href in [
            "https://evil.example",
            "//evil.example",
            "javascript:alert(1)",
        ] {
            let h = render_notice_html(
                None,
                None,
                "Unavailable",
                "Try again.",
                Some(bad_href),
                Some("Click"),
                false,
            );
            assert!(h.contains("Easy Bitcoin Payments"));
            assert!(
                !h.contains("<a ") && !h.contains(bad_href),
                "unsafe action_href {bad_href:?} must not render an anchor"
            );
            assert!(!h.contains("TEST MODE"));
        }
    }

    #[test]
    fn website_button_html_and_markdown_escape_and_validate() {
        let html = website_button_html(
            "https://pay.example.com/",
            "coffee",
            "  Buy   a   coffee  ",
            Some("#1A7F5A"),
        )
        .expect("valid button");
        assert!(html.contains("href=\"https://pay.example.com/pay/coffee\""));
        assert!(html.contains("data-ebp-pay=\"coffee\""));
        assert!(html.contains("background:#1a7f5a;color:#ffffff;"));
        assert!(html.contains(">Buy a coffee</a>"));
        assert!(html.contains("target=\"_blank\" rel=\"noopener noreferrer\""));
        assert!(!html.to_ascii_lowercase().contains("<script"));

        // Light accent gets dark readable text; invalid/missing accent falls back to default orange.
        let light = website_button_html("https://pay.example.com", "coffee", "", Some("#ffeeaa"))
            .expect("light accent");
        assert!(light.contains("background:#ffeeaa;color:#1d1530;"));
        assert!(light.contains(&format!(">{DEFAULT_BUTTON_LABEL}</a>")));

        let fallback = website_button_html(
            "https://pay.example.com",
            "coffee",
            "<script>alert(1)</script>",
            Some("red;background:url(evil)"),
        )
        .expect("invalid accent falls back");
        assert!(fallback.contains(&format!("background:{DEFAULT_BUTTON_ACCENT};")));
        assert!(fallback.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!fallback.to_ascii_lowercase().contains("<script"));

        // Bad bases or bad slugs return None.
        assert!(website_button_html("javascript:alert(1)", "coffee", "Pay", None).is_none());
        assert!(
            website_button_html("https://user:pw@pay.example.com", "coffee", "Pay", None).is_none()
        );
        assert!(website_button_html("https://pay.example.com", "../admin", "Pay", None).is_none());

        // Markdown escapes brackets and backslashes.
        let md = website_button_markdown("https://pay.example.com/", "coffee", "Pay [now]\\fast")
            .expect("valid markdown");
        assert_eq!(
            md,
            "[Pay \\[now\\]\\\\fast](https://pay.example.com/pay/coffee)"
        );
        assert!(website_button_markdown("javascript:alert(1)", "coffee", "Pay").is_none());
    }

    #[test]
    fn fuzz_website_button_snippets() {
        use crate::fuzz::{cases, Rng};

        let seeds: &[&[u8]] = &[
            b"<script>alert(1)</script>",
            b"\" onclick=\"alert(1)",
            b"Pay [now](https://evil.example)",
            b"#1a7f5a;position:fixed",
            b"javascript:alert(1)",
        ];
        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0xB077_0911, case);
            let mut pick = || {
                if rng.below(2) == 0 {
                    let s = seeds[rng.below(seeds.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(s)).into_owned()
                } else {
                    String::from_utf8_lossy(&rng.bytes(80)).into_owned()
                }
            };
            let label = pick();
            let accent = pick();
            let cleaned = clean_button_label(&label);
            assert!(
                !cleaned.is_empty() && cleaned.chars().count() <= MAX_BUTTON_LABEL_LEN,
                "case {case}: bad cleaned label {cleaned:?}"
            );
            assert!(!cleaned.chars().any(char::is_control), "case {case}");

            let html =
                website_button_html("https://pay.example.com", "coffee", &label, Some(&accent))
                    .expect("valid base and slug always produce a button");
            let lower = html.to_ascii_lowercase();
            assert!(!lower.contains("<script"), "case {case}: {html}");
            assert!(
                html.starts_with("<a href=\"https://pay.example.com/pay/coffee\" ")
                    && html.ends_with("</a>"),
                "case {case}: {html}"
            );
            // Exactly 10 double quotes across href, target, rel, data-ebp-pay, style attributes.
            assert_eq!(
                html.bytes().filter(|&b| b == b'"').count(),
                10,
                "case {case}: attribute breakout in {html}"
            );

            let md = website_button_markdown("https://pay.example.com", "coffee", &label)
                .expect("valid base and slug always produce markdown");
            assert!(
                md.starts_with('[') && md.ends_with("](https://pay.example.com/pay/coffee)"),
                "case {case}: {md}"
            );
        }
    }

    #[test]
    fn validate_return_url_rejects_relative_whitespace_backslash_and_bad_ports() {
        for bad in [
            "/thanks",
            "https://example.com/a b",
            r"https://example.com\thanks",
            "example.com:",
            "example.com:123456",
            "example.com:80a",
            "example.com:0",
            "example.com:65536",
        ] {
            assert!(
                validate_return_url(Some(bad)).is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert_eq!(
            validate_return_url(Some("example.com:8443/ok")).unwrap(),
            Some("https://example.com:8443/ok".to_string())
        );
        assert_eq!(
            validate_return_url(Some("example.com:65535/maxport")).unwrap(),
            Some("https://example.com:65535/maxport".to_string())
        );
        assert_eq!(
            validate_return_url(Some("HTTP://example.com/ok")).unwrap(),
            Some("http://example.com/ok".to_string())
        );
        for bad in [
            "example.com:+80",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://user:pass@example.com/ok",
            "https://example.com/\n",
        ] {
            assert!(
                validate_return_url(Some(bad)).is_err(),
                "{bad:?} must be rejected"
            );
        }

        // Exact 512-byte return URL passes; 513 bytes is rejected.
        let prefix = "https://example.com/";
        let exact_512 = format!("{prefix}{}", "a".repeat(512 - prefix.len()));
        assert_eq!(exact_512.len(), 512);
        assert_eq!(
            validate_return_url(Some(&exact_512)).unwrap(),
            Some(exact_512.clone())
        );
        assert!(validate_return_url(Some(&format!("{exact_512}b"))).is_err());
        assert_eq!(OPEN_SECS, 900);
    }
}
