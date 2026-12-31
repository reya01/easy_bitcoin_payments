use std::collections::HashMap;

use sha2::{Digest, Sha256};

use crate::display::format_commas as format_sats;
use crate::error::AppError;

use super::render::format_display_amount;
use super::*;

pub(super) fn valid_ascii_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return false;
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    let tld = labels[labels.len() - 1];
    let is_alpha_tld = tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic());
    let is_punycode_tld = tld.len() >= 6
        && tld[..4].eq_ignore_ascii_case("xn--")
        && tld[4..].bytes().all(|b| b.is_ascii_alphanumeric());
    is_alpha_tld || is_punycode_tld
}

/// Basic RFC-aligned email format check (single `@`, clean local part, valid
/// domain with dot + alphabetic TLD, no whitespace or control characters).
pub fn validate_contact_email(raw: &str) -> Result<String, AppError> {
    if raw.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CONTACT_EMAIL_LEN {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || !c.is_ascii())
    {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    let mut parts = trimmed.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    };
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(
                    b,
                    b'<' | b'>'
                        | b'('
                        | b')'
                        | b'['
                        | b']'
                        | b'\\'
                        | b','
                        | b';'
                        | b':'
                        | b'"'
                        | b'@'
                        | b'?'
                        | b'&'
                        | b'#'
                        | b'%'
                )
        })
        || !valid_ascii_domain(domain)
    {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    Ok(format!("{local}@{}", domain.to_ascii_lowercase()))
}

/// Verify a 63-character NIP-19 Nostr `npub1…` using the standard BIP-173
/// Bech32 error-detecting checksum (catches truncated or mistyped npubs).
fn valid_bech32_npub(lower: &str) -> bool {
    const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    const GEN: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    if lower.len() != 63 || !lower.starts_with("npub1") {
        return false;
    }
    // HRP expansion for "npub": [b >> 5 for b in "npub"] + [0] + [b & 31 for b in "npub"].
    let mut chk: u32 = 1;
    let step = |chk: &mut u32, v: u32| {
        let b = *chk >> 25;
        *chk = ((*chk & 0x01ff_ffff) << 5) ^ v;
        for (i, &g) in GEN.iter().enumerate() {
            if ((b >> i) & 1) != 0 {
                *chk ^= g;
            }
        }
    };
    for &b in b"npub" {
        step(&mut chk, u32::from(b >> 5));
    }
    step(&mut chk, 0);
    for &b in b"npub" {
        step(&mut chk, u32::from(b & 31));
    }
    for (idx, &ch) in lower.as_bytes()[5..].iter().enumerate() {
        let Some(pos) = CHARSET.iter().position(|&c| c == ch) else {
            return false;
        };
        // A 32-byte (256-bit) pubkey encodes into 52 5-bit groups (260 bits);
        // BIP-173 / NIP-19 mandates the 4 trailing padding bits of group 51 be 0.
        if idx == 51 && (pos & 0x0f) != 0 {
            return false;
        }
        step(&mut chk, pos as u32);
    }
    chk == 1
}

/// Validate a Nostr `npub1…` (contactable via White Noise chat) or an X `@handle`
/// (`@` followed by 1–15 letters, numbers, or underscores).
///
/// Friendly normalization: strips a leading `nostr:` URI prefix before `npub1…`
/// and converts `https://x.com/<handle>` / `x.com/<handle>` / `twitter.com/<handle>`
/// profile URLs into `@<handle>`.
pub fn validate_contact_handle(raw: &str) -> Result<String, AppError> {
    if raw.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    let head = trimmed
        .chars()
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    if head.starts_with("nprofile") || head.starts_with("nostr:nprofile") {
        return Err(AppError::BadRequest(
            "Please paste your Nostr npub1… public key (not an nprofile1… link) so the seller can reach you on White Noise chat."
                .into(),
        ));
    }
    if trimmed.len() > MAX_CONTACT_HANDLE_LEN {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || !c.is_ascii())
    {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let nostr_candidate = lower.strip_prefix("nostr:").unwrap_or(&lower);
    if nostr_candidate.starts_with("npub") {
        if valid_bech32_npub(nostr_candidate) {
            return Ok(nostr_candidate.to_string());
        }
        return Err(AppError::BadRequest(
            "That does not look like a valid Nostr npub1… (check for typos or missing characters)."
                .into(),
        ));
    }
    // Normalize common X / Twitter profile URLs (e.g. from mobile "Share profile"
    // or iOS auto-capitalized "Https://...").
    let x_url_tail = if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        &trimmed[8..]
    } else if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        &trimmed[7..]
    } else {
        trimmed
    };
    let x_url_lower = x_url_tail.to_ascii_lowercase();
    let x_path_offset = [
        "www.x.com/",
        "mobile.x.com/",
        "x.com/",
        "www.twitter.com/",
        "mobile.twitter.com/",
        "twitter.com/",
    ]
    .iter()
    .find(|prefix| x_url_lower.starts_with(**prefix))
    .map(|prefix| prefix.len());
    if let Some(off) = x_path_offset {
        let rest = x_url_tail[off..]
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        let bare = rest.strip_prefix('@').unwrap_or(rest);
        if !bare.is_empty()
            && bare.len() <= 15
            && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Ok(format!("@{bare}"));
        }
        return Err(AppError::BadRequest(
            "Enter a valid X handle starting with @ (1–15 letters, numbers, or underscores)."
                .into(),
        ));
    }
    if let Some(bare) = trimmed.strip_prefix('@') {
        if !bare.is_empty()
            && bare.len() <= 15
            && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Ok(trimmed.to_string());
        }
        return Err(AppError::BadRequest(
            "Enter a valid X handle starting with @ (1–15 letters, numbers, or underscores)."
                .into(),
        ));
    }
    Err(AppError::BadRequest(
        "Enter a Nostr npub1… (for White Noise chat) or an X @handle starting with @ (for example, @satoshi)."
            .into(),
    ))
}

/// Validate buyer contact inputs for a Pay Page submission.
///
/// When `required` is `false`, returns `Ok(None)` and discards any submitted
/// values so contact-off Pay Pages never store buyer data.
/// When `required` is `true`, requires at least one of `email` or `handle`
/// (both allowed) and validates whichever field(s) are filled.
pub fn validate_buyer_contact(
    required: bool,
    raw_email: Option<&str>,
    raw_handle: Option<&str>,
) -> Result<Option<BuyerContact>, AppError> {
    if !required {
        return Ok(None);
    }
    let email_in = raw_email.filter(|s| !s.trim().is_empty());
    let handle_in = raw_handle.filter(|s| !s.trim().is_empty());
    if email_in.is_none() && handle_in.is_none() {
        return Err(AppError::BadRequest(
            "Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle so the seller can reach you.".into(),
        ));
    }
    let email = match email_in {
        Some(v) => Some(validate_contact_email(v)?),
        None => None,
    };
    let handle = match handle_in {
        Some(v) => Some(validate_contact_handle(v)?),
        None => None,
    };
    Ok(Some(BuyerContact { email, handle }))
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
    pub quantity: u32,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub shipping_amount: Option<String>,
    pub rate: Option<String>,
    pub rate_source: Option<String>,
    pub rate_locked_at: Option<i64>,
}

/// Strip ASCII control characters, UTF-8 BOM, and zero-width/bidi format chars,
/// trim whitespace, and cap length at `max_chars`.
pub fn clean_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{feff}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
            )
        })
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
pub(super) fn strip_thousands_commas(whole: &str) -> Option<String> {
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

/// True when `raw` represents an explicit zero amount for `currency` (e.g.
/// `"0"`, `"0.00"`, `"$0.00"`, `"0,000"` for SATS) after refusing mismatched
/// currency symbols and non-whole JPY decimals.
fn is_explicit_zero_for_currency(raw: &str, currency: &str) -> Result<bool, AppError> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 24 {
        return Ok(false);
    }
    let is_sats = currency.eq_ignore_ascii_case("SATS");
    if is_sats {
        let Some(clean) = strip_thousands_commas(t) else {
            return Ok(false);
        };
        return Ok(!clean.is_empty() && clean.bytes().all(|b| b == b'0'));
    }
    if let Some(symbol) = t
        .chars()
        .next()
        .filter(|c| matches!(c, '$' | '€' | '£' | '¥'))
    {
        if !symbol_matches_currency(symbol, currency) {
            return Err(AppError::BadRequest(format!(
                "Enter the flat shipping amount in {currency} without a different currency symbol (for example 5.00)."
            )));
        }
    }
    let t = t
        .strip_prefix(['$', '€', '£', '¥'])
        .map(str::trim_start)
        .unwrap_or(t);
    if t.is_empty() || t.contains(',') {
        return Ok(false);
    }
    let owned;
    let t = if t.starts_with('.') {
        owned = format!("0{t}");
        owned.as_str()
    } else {
        t
    };
    if currency.eq_ignore_ascii_case("JPY") {
        if t.contains('.') {
            return Ok(false);
        }
        return Ok(!t.is_empty() && t.bytes().all(|b| b == b'0'));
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
        return Ok(false);
    }
    let whole_zero = whole.bytes().all(|b| b == b'0');
    let frac_zero = frac.is_none_or(|f| f.bytes().all(|b| b == b'0'));
    Ok(whole_zero && frac_zero)
}

/// Validate and canonicalize an optional flat-rate shipping amount in `currency`.
///
/// Blank or explicit zero (`"0"`, `"0.00"`, `"$0"`) normalizes to `Ok(None)`
/// (no flat shipping). Positive values are canonicalized (`"5"` → `"5.00"` for
/// 2-decimal fiat, whole integers for `JPY` and `SATS`) and bounded by
/// `ceiling_sats` (for `SATS`) or [`MAX_SCALED_FIAT_MINOR`] (for fiat).
pub fn validate_shipping_amount(
    raw: Option<&str>,
    currency: &str,
    ceiling_sats: i64,
) -> Result<Option<String>, AppError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if is_explicit_zero_for_currency(trimmed, currency)? {
        return Ok(None);
    }
    let (clean, _) = validate_amount_for_currency(trimmed, currency)?;
    let minor = amount_to_minor_units(currency, &clean)?;
    if currency.eq_ignore_ascii_case("SATS") {
        let cap = ceiling_sats.min(crate::invoice::MAX_INVOICE_SATS);
        if minor > i128::from(cap) {
            return Err(AppError::BadRequest(format!(
                "Flat shipping cannot exceed {} sats.",
                format_sats(cap)
            )));
        }
    }
    Ok(Some(format_minor_plain(currency, minor)))
}

/// Clean an optional buyer-facing shipping requirements note (replaces control
/// characters with spaces, trims ends, caps at [`MAX_SHIPPING_NOTE_LEN`]).
/// Blank or whitespace-only inputs normalize to `None`.
pub fn validate_shipping_note(raw: Option<&str>) -> Option<String> {
    let clean = clean_text(raw?, MAX_SHIPPING_NOTE_LEN);
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Maximum scaled minor-unit total accepted for quantity multiplication
/// (9 trillion major units in 2-decimal fiat or 900 trillion JPY; fits
/// exactly inside IEEE-754 `f64` integer mantissa without rounding drift).
pub(super) const MAX_SCALED_FIAT_MINOR: i128 = 900_000_000_000_000;

/// Validate optional per-order quantity cap (`1..=MAX_QUANTITY_HARD_CAP`).
pub fn validate_max_quantity(raw: Option<u32>) -> Result<u32, AppError> {
    let n = raw.unwrap_or(DEFAULT_MAX_QUANTITY);
    if !(1..=MAX_QUANTITY_HARD_CAP).contains(&n) {
        return Err(AppError::BadRequest(format!(
            "Max quantity per order must be between 1 and {MAX_QUANTITY_HARD_CAP}."
        )));
    }
    Ok(n)
}

/// Validate optional total stock cap (`1..=MAX_STOCK_LIMIT`).
pub fn validate_stock_limit(raw: Option<i64>) -> Result<Option<i64>, AppError> {
    match raw {
        None => Ok(None),
        Some(n) if (1..=MAX_STOCK_LIMIT).contains(&n) => Ok(Some(n)),
        Some(_) => Err(AppError::BadRequest(format!(
            "Stock limit must be between 1 and {}.",
            format_sats(MAX_STOCK_LIMIT)
        ))),
    }
}

/// Validate optional close date Unix timestamp (`1..=MAX_CLOSES_AT`).
pub fn validate_closes_at(raw: Option<i64>) -> Result<Option<i64>, AppError> {
    match raw {
        None => Ok(None),
        Some(ts) if (1..=MAX_CLOSES_AT).contains(&ts) => Ok(Some(ts)),
        Some(_) => Err(AppError::BadRequest(
            "Close date must be a valid timestamp before year 2100.".into(),
        )),
    }
}

/// Validate optional scheduled drop open timestamp (`1..=MAX_CLOSES_AT`),
/// ensuring `opens_at < closes_at` when both are configured.
pub fn validate_opens_at(
    raw: Option<i64>,
    closes_at: Option<i64>,
) -> Result<Option<i64>, AppError> {
    let opens = match raw {
        None => None,
        Some(ts) if (1..=MAX_CLOSES_AT).contains(&ts) => Some(ts),
        Some(_) => {
            return Err(AppError::BadRequest(
                "Drop open date must be a valid timestamp before year 2100.".into(),
            ));
        }
    };
    if let (Some(o), Some(c)) = (opens, closes_at) {
        if o >= c {
            return Err(AppError::BadRequest(
                "Drop open date must be earlier than the close date.".into(),
            ));
        }
    }
    Ok(opens)
}

pub(super) fn is_valid_question_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 16
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && id.as_bytes()[0].is_ascii_lowercase()
}

/// Validate and normalize up to [`MAX_CUSTOM_QUESTIONS`] custom checkout form questions.
/// Assigns stable short random IDs (`q_<6hex>`) when omitted and enforces safe text & option limits.
pub fn validate_custom_questions(raw: &[CustomQuestion]) -> Result<Vec<CustomQuestion>, AppError> {
    if raw.len() > MAX_CUSTOM_QUESTIONS {
        return Err(AppError::BadRequest(format!(
            "You can add up to {MAX_CUSTOM_QUESTIONS} custom questions per pay page."
        )));
    }
    let mut used_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for q in raw {
        let label = clean_text(&q.label, MAX_QUESTION_LABEL_LEN);
        if label.is_empty() {
            return Err(AppError::BadRequest(
                "Enter a label for each custom question (or remove blank rows).".into(),
            ));
        }
        let kind = match q.kind.trim().to_ascii_lowercase().as_str() {
            "" | "text" => "text".to_string(),
            "select" => "select".to_string(),
            _ => {
                return Err(AppError::BadRequest(
                    "Question type must be 'text' or 'select'.".into(),
                ));
            }
        };
        let options = if kind == "select" {
            let mut opts: Vec<String> = Vec::new();
            let mut seen_lower: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for opt in &q.options {
                let clean = clean_text(opt, MAX_QUESTION_OPTION_LEN);
                if clean.is_empty() {
                    continue;
                }
                let lower = clean.to_ascii_lowercase();
                if seen_lower.insert(lower) {
                    opts.push(clean);
                }
            }
            if opts.len() < 2 || opts.len() > MAX_QUESTION_OPTIONS {
                return Err(AppError::BadRequest(format!(
                    "Dropdown question \"{label}\" needs between 2 and {MAX_QUESTION_OPTIONS} unique choices."
                )));
            }
            opts
        } else {
            Vec::new()
        };
        let candidate_id = q.id.trim().to_ascii_lowercase();
        let id = if is_valid_question_id(&candidate_id) && !used_ids.contains(&candidate_id) {
            candidate_id
        } else {
            loop {
                let next = format!("q_{}", crate::util::random_hex(3));
                if !used_ids.contains(&next) {
                    break next;
                }
            }
        };
        used_ids.insert(id.clone());
        out.push(CustomQuestion {
            id,
            label,
            kind,
            options,
            required: q.required,
        });
    }
    Ok(out)
}

/// Short deterministic SHA-256 fingerprint of a Pay Page's custom questions
/// (`id`, `label`, `kind`, `options`, `required`) used as a hidden `q_ver`
/// snapshot field so mid-checkout question edits fail cleanly with `409 Conflict`
/// instead of silently attaching a buyer's answer to a changed question label.
pub fn questions_fingerprint(questions: &[CustomQuestion]) -> String {
    if questions.is_empty() {
        return String::new();
    }
    let json = serde_json::to_string(questions).unwrap_or_default();
    let hash = Sha256::digest(json.as_bytes());
    hex::encode(&hash[..8])
}

/// Validate buyer-submitted answers for one Pay Page's custom questions.
///
/// Field keys are `q_{id}` on single-item `/pay/{slug}` forms (`include_item_prefix = false`)
/// and `q_{slug}__{id}` on multi-item `/pay/cart` forms (`include_item_prefix = true`).
pub fn validate_question_answers(
    link: &PayLink,
    raw_fields: &HashMap<String, String>,
    include_item_prefix: bool,
) -> Result<Vec<QuestionAnswer>, AppError> {
    let mut answers = Vec::new();
    for q in &link.custom_questions {
        let key = if include_item_prefix {
            format!("q_{}__{}", link.slug, q.id)
        } else {
            format!("q_{}", q.id)
        };
        let raw_val = raw_fields.get(&key).map(String::as_str).unwrap_or("");
        let cleaned = clean_text(raw_val, MAX_QUESTION_ANSWER_LEN);
        if cleaned.is_empty() {
            if q.required {
                let suffix = if include_item_prefix {
                    format!(" for {}", link.title)
                } else {
                    String::new()
                };
                return Err(AppError::BadRequest(format!(
                    "Please answer \"{}\"{suffix}.",
                    q.label
                )));
            }
            continue;
        }
        if q.kind == "select" && !q.options.iter().any(|opt| opt == &cleaned) {
            let suffix = if include_item_prefix {
                format!(" for {}", link.title)
            } else {
                String::new()
            };
            return Err(AppError::BadRequest(format!(
                "Choose one of the listed options for \"{}\"{suffix}.",
                q.label
            )));
        }
        answers.push(QuestionAnswer {
            item_slug: include_item_prefix.then(|| link.slug.clone()),
            item_title: include_item_prefix.then(|| link.title.clone()),
            label: q.label.clone(),
            value: cleaned,
        });
    }
    Ok(answers)
}

/// Parse validated `pay_link_answers` stored inside an invoice's `metadata_json`.
pub fn parse_metadata_answers(meta: &serde_json::Value) -> Vec<QuestionAnswer> {
    let Some(arr) = meta.get("pay_link_answers").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_CART_ITEMS * MAX_CUSTOM_QUESTIONS) {
        let Ok(mut parsed) = serde_json::from_value::<QuestionAnswer>(item.clone()) else {
            continue;
        };
        parsed.label = clean_text(&parsed.label, MAX_QUESTION_LABEL_LEN);
        parsed.value = clean_text(&parsed.value, MAX_QUESTION_ANSWER_LEN);
        if parsed.label.is_empty() || parsed.value.is_empty() {
            continue;
        }
        parsed.item_title = parsed
            .item_title
            .map(|t| clean_text(&t, MAX_TITLE_LEN))
            .filter(|t| !t.is_empty());
        parsed.item_slug = parsed.item_slug.and_then(|s| validate_slug(&s).ok());
        out.push(parsed);
    }
    out
}

/// Format custom checkout question answers as one compact string for CSV exports.
pub fn format_answers_for_csv(answers: &[QuestionAnswer]) -> String {
    answers
        .iter()
        .map(|a| match a.item_title.as_deref() {
            Some(title) if !title.is_empty() => format!("{title} — {}: {}", a.label, a.value),
            _ => format!("{}: {}", a.label, a.value),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Validate storefront sort order (`MIN_SORT_ORDER..=MAX_SORT_ORDER`).
pub fn validate_sort_order(raw: i64) -> Result<i64, AppError> {
    if !(MIN_SORT_ORDER..=MAX_SORT_ORDER).contains(&raw) {
        return Err(AppError::BadRequest(format!(
            "Sort order must be between {MIN_SORT_ORDER} and {MAX_SORT_ORDER}."
        )));
    }
    Ok(raw)
}

/// Parse and bound a visitor-submitted quantity for `link`.
///
/// Security invariants:
/// - Variable-price links or links with `allow_quantity == false` **always**
///   resolve to `1` (ignoring tampered form fields).
/// - Fixed-price links with `allow_quantity == true` default omitted/blank
///   quantity to `1` and strictly require ASCII digits in `1..=cap`.
pub fn parse_quantity(link: &PayLink, raw: Option<&str>) -> Result<u32, AppError> {
    if link.fixed_amount.is_none() || !link.allow_quantity {
        return Ok(1);
    }
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(1);
    };
    let cap = link.max_quantity.clamp(1, MAX_QUANTITY_HARD_CAP);
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::BadRequest(format!(
            "Choose a quantity between 1 and {cap}."
        )));
    }
    let qty = s
        .parse::<u32>()
        .ok()
        .filter(|q| (1..=cap).contains(q))
        .ok_or_else(|| AppError::BadRequest(format!("Choose a quantity between 1 and {cap}.")))?;
    Ok(qty)
}

pub(super) fn parse_quantity_from_meta(meta: &serde_json::Value) -> u32 {
    meta.get("pay_link_qty")
        .and_then(|q| q.as_u64())
        .filter(|&n| (1..=u64::from(MAX_QUANTITY_HARD_CAP)).contains(&n))
        .map(|n| n as u32)
        .unwrap_or(1)
}

/// Read the validated `pay_link_qty` stored inside an invoice's `metadata_json`,
/// defaulting safely to `1` for legacy invoices or missing/invalid values.
pub fn parse_metadata_quantity(metadata_json: &str) -> u32 {
    serde_json::from_str::<serde_json::Value>(metadata_json)
        .ok()
        .map(|v| parse_quantity_from_meta(&v))
        .unwrap_or(1)
}

/// Parse validated `(canonical_amount, currency)` flat shipping details from a
/// parsed invoice `metadata_json` object, returning `None` if absent or invalid.
pub fn parse_metadata_shipping_parts(meta: &serde_json::Value) -> Option<(String, String)> {
    let raw_amt = meta.get("pay_link_shipping_amount")?.as_str()?.trim();
    let raw_cur = meta.get("pay_link_shipping_currency")?.as_str()?.trim();
    if raw_amt.is_empty() || raw_cur.is_empty() {
        return None;
    }
    let cur = validate_currency(raw_cur).ok()?;
    let (clean, _) = validate_amount_for_currency(raw_amt, &cur).ok()?;
    let minor = amount_to_minor_units(&cur, &clean).ok()?;
    Some((format_minor_plain(&cur, minor), cur))
}

/// Format flat shipping from a parsed invoice `metadata_json` object for display
/// (e.g. `"USD 5.00"`, `"JPY 500"`, or `"2,000 sats"`), or `None` when absent.
pub fn format_metadata_shipping(meta: &serde_json::Value) -> Option<String> {
    let (amt, cur) = parse_metadata_shipping_parts(meta)?;
    Some(format_display_amount(&cur, &amt))
}
