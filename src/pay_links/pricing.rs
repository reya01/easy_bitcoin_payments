use std::collections::HashMap;

use crate::display::format_commas as format_sats;
use crate::error::AppError;
use crate::rates::{fiat_to_sats, RateQuote};

use super::validate::MAX_SCALED_FIAT_MINOR;
use super::*;

/// Parse a Pay Page's optional flat shipping into exact `i128` minor units
/// (`0` for non-fixed pages or pages without flat shipping).
pub fn shipping_minor_for_link(link: &PayLink) -> Result<i128, AppError> {
    if link.fixed_amount.is_none() {
        return Ok(0);
    }
    let Some(ref raw) = link.shipping_amount else {
        return Ok(0);
    };
    let (clean, _) = validate_amount_for_currency(raw, &link.currency)?;
    amount_to_minor_units(&link.currency, &clean)
}

/// Compute live availability of an active Pay Page at Unix timestamp `now`.
pub fn availability(link: &PayLink, now: i64) -> LinkAvailability {
    if link.closes_at.is_some_and(|t| now >= t) {
        return LinkAvailability::Closed;
    }
    if let Some(limit) = link.stock_limit {
        let rem = limit.saturating_sub(link.sold_count);
        if rem <= 0 {
            return LinkAvailability::SoldOut;
        }
        if let Some(opens_at) = link.opens_at {
            if now > 0 && now < opens_at {
                return LinkAvailability::Scheduled { opens_at };
            }
        }
        return LinkAvailability::Available {
            remaining: Some(rem),
        };
    }
    if let Some(opens_at) = link.opens_at {
        if now > 0 && now < opens_at {
            return LinkAvailability::Scheduled { opens_at };
        }
    }
    LinkAvailability::Available { remaining: None }
}

/// Verify that `link` can accept an order of `qty` units at Unix timestamp `now`.
pub fn check_availability(link: &PayLink, qty: u32, now: i64) -> Result<(), AvailabilityError> {
    match availability(link, now) {
        LinkAvailability::Closed => Err(AvailabilityError::Closed),
        LinkAvailability::Scheduled { opens_at } => Err(AvailabilityError::NotOpenYet { opens_at }),
        LinkAvailability::SoldOut => Err(AvailabilityError::SoldOut),
        LinkAvailability::Available {
            remaining: Some(rem),
        } if i64::from(qty) > rem => Err(AvailabilityError::InsufficientStock { remaining: rem }),
        LinkAvailability::Available { .. } => Ok(()),
    }
}

/// Effective maximum selectable quantity in the public `<select>`, capped by
/// `link.max_quantity` (within [`MAX_QUANTITY_HARD_CAP`]), remaining stock, and
/// (for fixed SATS links) `min(link.max_sats, server_max_sats) / unit_sats`.
pub fn effective_max_quantity(link: &PayLink, remaining: Option<i64>) -> u32 {
    effective_max_quantity_with_cap(link, remaining, None)
}

/// Same as [`effective_max_quantity`], also honoring the server's configured
/// `max_invoice_sats` (`EBP_MAX_INVOICE_SATS`) and any flat shipping in sats so
/// fixed-SATS `<select>` options never offer quantities that `POST /pay/{slug}` will reject.
pub fn effective_max_quantity_with_cap(
    link: &PayLink,
    remaining: Option<i64>,
    server_max_sats: Option<i64>,
) -> u32 {
    let mut cap = link.max_quantity.clamp(1, MAX_QUANTITY_HARD_CAP);
    if link.currency.eq_ignore_ascii_case("SATS") {
        let effective_sats_cap = match (link.max_sats, server_max_sats) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let (Some(max_sats), Some(fixed)) = (effective_sats_cap, link.fixed_amount.as_deref()) {
            if let Ok(unit) = fixed.trim().parse::<i64>() {
                let ship_sats = link
                    .shipping_amount
                    .as_deref()
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(0);
                if unit > 0 && max_sats > 0 {
                    let units_budget = max_sats.saturating_sub(ship_sats).max(0);
                    let by_sats = u32::try_from(units_budget / unit)
                        .unwrap_or(u32::MAX)
                        .max(1);
                    cap = cap.min(by_sats);
                }
            }
        }
    }
    match remaining {
        Some(rem) if rem <= 0 => 0,
        Some(rem) => cap.min(u32::try_from(rem).unwrap_or(u32::MAX)),
        None => cap,
    }
}

/// Multiply a validated fiat unit amount by `qty` using exact `i128` minor units
/// (cents for 2-decimal fiat, whole yen for `JPY`), eliminating IEEE-754 float
/// accumulation drift like `19.99 * 3 = 59.970000000000006`.
pub fn multiply_fiat_amount(
    currency: &str,
    unit_clean: &str,
    qty: u32,
) -> Result<(String, f64), AppError> {
    if !(1..=MAX_QUANTITY_HARD_CAP).contains(&qty) {
        return Err(AppError::BadRequest(format!(
            "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
        )));
    }
    let q = i128::from(qty);
    let trimmed = unit_clean.trim();
    if currency.eq_ignore_ascii_case("JPY") {
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest("Enter a valid amount.".into()));
        }
        let whole: i128 = trimmed
            .parse()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
        let total = whole
            .checked_mul(q)
            .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        return Ok((total.to_string(), total as f64));
    }
    let mut parts = trimmed.split('.');
    let whole_str = parts.next().unwrap_or("");
    let frac_opt = parts.next();
    if parts.next().is_some()
        || whole_str.is_empty()
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(AppError::BadRequest("Enter a valid amount.".into()));
    }
    let whole: i128 = whole_str
        .parse()
        .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
    let frac: i128 = match frac_opt {
        None => 0,
        Some(f) if f.len() == 1 && f.bytes().all(|b| b.is_ascii_digit()) => {
            f.parse::<i128>()
                .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?
                * 10
        }
        Some(f) if f.len() == 2 && f.bytes().all(|b| b.is_ascii_digit()) => f
            .parse::<i128>()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?,
        Some(_) => return Err(AppError::BadRequest("Enter a valid amount.".into())),
    };
    let unit_minor = whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
    let total_minor = unit_minor
        .checked_mul(q)
        .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
    let formatted = format!("{}.{:02}", total_minor / 100, total_minor % 100);
    Ok((formatted, (total_minor as f64) / 100.0))
}

/// Resolve the exact charge in sats for a public submission (default quantity 1).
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
    resolve_charge_with_qty(
        link,
        submitted_preset,
        submitted_custom,
        None,
        quote,
        server_max_sats,
    )
}

/// Resolve the exact charge in sats for a public submission, including optional
/// server-validated quantity multiplication and flat shipping (charged once per
/// order) for fixed-price Pay Pages.
pub fn resolve_charge_with_qty(
    link: &PayLink,
    submitted_preset: Option<&str>,
    submitted_custom: Option<&str>,
    submitted_quantity: Option<&str>,
    quote: Option<&RateQuote>,
    server_max_sats: i64,
) -> Result<ResolvedCharge, AppError> {
    let quantity = parse_quantity(link, submitted_quantity)?;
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

    let (clean_str, _parsed) = validate_amount_for_currency(&chosen_raw, &link.currency)?;
    let shipping_minor = shipping_minor_for_link(link)?;
    let shipping_amount =
        (shipping_minor > 0).then(|| format_minor_plain(&link.currency, shipping_minor));

    let (amount_sats, fiat_currency, fiat_amount, rate, rate_source, rate_locked_at) = if is_sats {
        let unit_sats: i64 = clean_str
            .parse()
            .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
        let ship_sats: i64 = i64::try_from(shipping_minor)
            .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?;
        let total_sats = unit_sats
            .checked_mul(i64::from(quantity))
            .and_then(|sub| sub.checked_add(ship_sats))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        (total_sats, None, None, None, None, None)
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
        let unit_minor = amount_to_minor_units(&link.currency, &clean_str)?;
        let total_minor = unit_minor
            .checked_mul(i128::from(quantity))
            .and_then(|sub| sub.checked_add(shipping_minor))
            .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        let total_fiat_str = format_minor_plain(&link.currency, total_minor);
        let total_fiat_val = if link.currency.eq_ignore_ascii_case("JPY") {
            total_minor as f64
        } else {
            (total_minor as f64) / 100.0
        };
        let sats = fiat_to_sats(total_fiat_val, q.fiat_per_btc)?;
        (
            sats,
            Some(q.currency.clone()),
            Some(total_fiat_str),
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
        quantity,
        fiat_currency,
        fiat_amount,
        shipping_amount,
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

/// Sanitize an optional customer note for a multi-item cart (when any item allows notes).
pub fn clean_cart_note(allow_note: bool, raw: Option<&str>) -> Option<String> {
    if !allow_note {
        return None;
    }
    let s = clean_text(raw.unwrap_or(""), MAX_NOTE_LEN);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// True when a Pay Page can be added to a storefront cart right now: active,
/// fixed-price, and currently available (not closed or sold out).
pub fn is_cart_eligible(link: &PayLink, now: i64) -> bool {
    link.active
        && link.fixed_amount.is_some()
        && matches!(availability(link, now), LinkAvailability::Available { .. })
}

/// Maximum quantity a buyer may place in a cart for `link` right now, honoring
/// `allow_quantity`, `max_quantity`, remaining `stock_limit`, and for fixed-SATS
/// items the server's `server_max_sats` cap (including any flat shipping).
pub fn effective_cart_max_quantity(link: &PayLink, now: i64, server_max_sats: Option<i64>) -> u32 {
    let remaining = match availability(link, now) {
        LinkAvailability::Available { remaining } => remaining,
        _ => return 0,
    };
    if link.currency.eq_ignore_ascii_case("SATS") {
        let effective_sats_cap = match (link.max_sats, server_max_sats) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let (Some(max_sats), Some(fixed)) = (effective_sats_cap, link.fixed_amount.as_deref()) {
            if let Ok(unit) = fixed.trim().parse::<i64>() {
                let ship_sats = link
                    .shipping_amount
                    .as_deref()
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(0);
                let min_total = unit.checked_add(ship_sats);
                if unit <= 0 || max_sats <= 0 || min_total.is_none_or(|t| t > max_sats) {
                    return 0;
                }
            }
        }
    }
    if !link.allow_quantity {
        return if remaining == Some(0) { 0 } else { 1 };
    }
    effective_max_quantity_with_cap(link, remaining, server_max_sats).min(MAX_CART_TOTAL_UNITS)
}

/// Parse a validated amount string for `currency` into exact `i128` minor units
/// (sats for `SATS`, whole yen for `JPY`, cents for 2-decimal fiat).
pub fn amount_to_minor_units(currency: &str, clean_str: &str) -> Result<i128, AppError> {
    let trimmed = clean_str.trim();
    if currency.eq_ignore_ascii_case("SATS") {
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest("Invalid sats amount.".into()));
        }
        let sats: i128 = trimmed
            .parse()
            .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
        if sats <= 0 || sats > i128::from(crate::invoice::MAX_INVOICE_SATS) {
            return Err(AppError::BadRequest("Total amount is too large.".into()));
        }
        return Ok(sats);
    }
    if currency.eq_ignore_ascii_case("JPY") {
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest("Enter a valid amount.".into()));
        }
        let yen: i128 = trimmed
            .parse()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
        if !(1..=MAX_SCALED_FIAT_MINOR).contains(&yen) {
            return Err(AppError::BadRequest("Total amount is too large.".into()));
        }
        return Ok(yen);
    }
    let mut parts = trimmed.split('.');
    let whole_str = parts.next().unwrap_or("");
    let frac_opt = parts.next();
    if parts.next().is_some()
        || whole_str.is_empty()
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(AppError::BadRequest("Enter a valid amount.".into()));
    }
    let whole: i128 = whole_str
        .parse()
        .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
    let frac: i128 = match frac_opt {
        None => 0,
        Some(f) if f.len() == 1 && f.bytes().all(|b| b.is_ascii_digit()) => {
            f.parse::<i128>()
                .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?
                * 10
        }
        Some(f) if f.len() == 2 && f.bytes().all(|b| b.is_ascii_digit()) => f
            .parse::<i128>()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?,
        Some(_) => return Err(AppError::BadRequest("Enter a valid amount.".into())),
    };
    whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))
}

/// Format an exact `i128` minor-unit total as a display string (e.g. `"USD 55.00"`,
/// `"JPY 1500"`, or `"15,000 sats"`).
pub fn format_minor_display(currency: &str, minor: i128) -> String {
    if currency.eq_ignore_ascii_case("SATS") {
        format!("{} sats", format_sats(minor as i64))
    } else if currency.eq_ignore_ascii_case("JPY") {
        format!("JPY {minor}")
    } else {
        format!("{currency} {}.{:02}", minor / 100, (minor % 100).abs())
    }
}

/// Format an exact `i128` minor-unit fiat total as a plain amount string (`"55.00"` or `"1500"`).
pub fn format_minor_plain(currency: &str, minor: i128) -> String {
    if currency.eq_ignore_ascii_case("SATS") || currency.eq_ignore_ascii_case("JPY") {
        minor.to_string()
    } else {
        format!("{}.{:02}", minor / 100, (minor % 100).abs())
    }
}

/// Parse a compact cart spec string (`"slug1:2,slug2:1"`) into deduplicated
/// `(slug, quantity)` entries in first-seen order.
///
/// Enforces slug syntax, per-item hard cap (`MAX_QUANTITY_HARD_CAP`), distinct
/// item cap (`MAX_CART_ITEMS`), and total unit cap (`MAX_CART_TOTAL_UNITS`).
pub fn parse_cart_spec(raw: &str) -> Result<Vec<CartItemInput>, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.len() > 2048 {
        return Err(AppError::BadRequest(
            "Too many items in cart. Please remove a few items and try again.".into(),
        ));
    }
    let mut out: Vec<CartItemInput> = Vec::new();
    let mut idx_by_slug: HashMap<String, usize> = HashMap::new();
    let mut total_units: u32 = 0;

    for part in trimmed.split(',') {
        let seg = part.trim();
        if seg.is_empty() {
            continue;
        }
        let (raw_slug, raw_qty) = match seg.split_once(':') {
            Some((s, q)) => (s.trim(), q.trim()),
            None => (seg, "1"),
        };
        let slug = validate_slug(raw_slug)?;
        if raw_qty.is_empty() || !raw_qty.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest(format!(
                "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
            )));
        }
        let qty: u32 = raw_qty
            .parse()
            .ok()
            .filter(|q| (1..=MAX_QUANTITY_HARD_CAP).contains(q))
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
                ))
            })?;
        total_units = total_units
            .checked_add(qty)
            .filter(|&u| u <= MAX_CART_TOTAL_UNITS)
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Cart is limited to {MAX_CART_TOTAL_UNITS} total units per checkout."
                ))
            })?;

        if let Some(&pos) = idx_by_slug.get(&slug) {
            let merged = out[pos]
                .quantity
                .checked_add(qty)
                .filter(|&q| q <= MAX_QUANTITY_HARD_CAP)
                .ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
                    ))
                })?;
            out[pos].quantity = merged;
        } else {
            if out.len() >= MAX_CART_ITEMS {
                return Err(AppError::BadRequest(format!(
                    "Cart is limited to {MAX_CART_ITEMS} different items per checkout."
                )));
            }
            idx_by_slug.insert(slug.clone(), out.len());
            out.push(CartItemInput {
                slug,
                quantity: qty,
            });
        }
    }
    Ok(out)
}

/// Encode `(slug, quantity)` entries back into a canonical cart query/form value.
pub fn encode_cart_spec(items: &[(String, u32)]) -> String {
    items
        .iter()
        .filter(|(_, q)| *q > 0)
        .map(|(slug, qty)| format!("{slug}:{qty}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Short human-readable summary label for a cart's line items (e.g.
/// `"Coffee Beans × 2, Bitcoin Mug"` or `"Item A × 2, Item B, Item C, +2 more"`).
pub fn format_cart_summary(items: &[StoredLineItem]) -> String {
    let fmt_one = |it: &StoredLineItem| {
        if it.quantity > 1 {
            format!("{} × {}", it.title, it.quantity)
        } else {
            it.title.clone()
        }
    };
    if items.is_empty() {
        return "Store order".to_string();
    }
    if items.len() <= 4 {
        items.iter().map(fmt_one).collect::<Vec<_>>().join(", ")
    } else {
        let head = items
            .iter()
            .take(3)
            .map(fmt_one)
            .collect::<Vec<_>>()
            .join(", ");
        format!("{head}, +{} more", items.len() - 3)
    }
}

/// Maximum UTF-8 byte length sent as a Lightning BOLT11 description (`d` tag).
/// BOLT11 caps descriptions at 639 bytes; staying at <= 160 bytes ensures
/// Lightning invoice creation never fails on multi-byte Unicode / emoji cart
/// titles and keeps Lightning QR codes easy to scan.
pub const MAX_BOLT11_DESC_BYTES: usize = 160;

/// Cap a Pay Page or cart label to a valid UTF-8 BOLT11 description within
/// [`MAX_BOLT11_DESC_BYTES`] bytes (truncating cleanly on a character boundary
/// with an ellipsis when longer).
pub fn bolt11_description_for_label(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.len() <= MAX_BOLT11_DESC_BYTES {
        return trimmed.to_string();
    }
    let ellipsis = "…";
    let budget = MAX_BOLT11_DESC_BYTES.saturating_sub(ellipsis.len());
    let mut end = 0;
    for (idx, ch) in trimmed.char_indices() {
        let next = idx + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let mut out = trimmed[..end].trim_end().to_string();
    out.push_str(ellipsis);
    out
}

/// Resolve the exact charge in sats for a multi-item cart checkout in Rust.
///
/// Security invariants:
/// - Every item must be fixed-price (`fixed_amount.is_some()`); client prices are never trusted.
/// - All items must share one currency (no ambiguous cross-currency mixing).
/// - Exact `i128` minor-unit multiplication, summation, and once-per-order max flat
///   shipping before a single `fiat_to_sats` conversion (zero float rounding drift).
/// - Enforces per-item quantity rules (`allow_quantity` / `max_quantity`), per-link
///   `max_sats` caps, cart caps, `MIN_AMOUNT_SATS`, and `server_max_sats`.
pub fn resolve_cart_charge(
    items: &[(&PayLink, u32)],
    quote: Option<&RateQuote>,
    server_max_sats: i64,
) -> Result<ResolvedCartCharge, AppError> {
    if items.is_empty() {
        return Err(AppError::BadRequest("Your cart is empty.".into()));
    }
    if items.len() > MAX_CART_ITEMS {
        return Err(AppError::BadRequest(format!(
            "Cart is limited to {MAX_CART_ITEMS} different items per checkout."
        )));
    }

    let currency = items[0].0.currency.clone();
    let is_sats = currency == "SATS";
    let limit_minor = if is_sats {
        i128::from(crate::invoice::MAX_INVOICE_SATS)
    } else {
        MAX_SCALED_FIAT_MINOR
    };
    let mut seen_ids = std::collections::HashSet::with_capacity(items.len());
    let mut total_units: u32 = 0;
    let mut subtotal_minor: i128 = 0;
    let mut max_shipping_minor: i128 = 0;
    let mut min_floor: i64 = MIN_AMOUNT_SATS;
    let mut require_contact = false;
    let mut allow_note = false;
    let mut any_store = items.len() > 1;
    let mut stored_items: Vec<StoredLineItem> = Vec::with_capacity(items.len());
    let mut line_caps: Vec<(&PayLink, i128)> = Vec::with_capacity(items.len());

    for (link, qty) in items {
        if !seen_ids.insert(link.id.as_str()) {
            return Err(AppError::BadRequest(
                "Duplicate item in cart. Refresh the cart and try again.".into(),
            ));
        }
        if !link.currency.eq_ignore_ascii_case(&currency) {
            return Err(AppError::BadRequest(
                "All items in a cart must use the same currency. Please pay for items in other currencies separately."
                    .into(),
            ));
        }
        let Some(ref fixed) = link.fixed_amount else {
            return Err(AppError::BadRequest(format!(
                "{} does not have a fixed price and must be paid on its own page.",
                link.title
            )));
        };
        let cap = if link.allow_quantity {
            link.max_quantity.clamp(1, MAX_QUANTITY_HARD_CAP)
        } else {
            1
        };
        if *qty == 0 || *qty > cap {
            return Err(AppError::BadRequest(if cap == 1 {
                format!("{} is limited to 1 per order.", link.title)
            } else {
                format!("{} allows a quantity between 1 and {cap}.", link.title)
            }));
        }
        total_units = total_units
            .checked_add(*qty)
            .filter(|&u| u <= MAX_CART_TOTAL_UNITS)
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Cart is limited to {MAX_CART_TOTAL_UNITS} total units per checkout."
                ))
            })?;

        let (clean_str, _) = validate_amount_for_currency(fixed, &link.currency)?;
        let unit_minor = amount_to_minor_units(&link.currency, &clean_str)?;
        let line_minor = unit_minor
            .checked_mul(i128::from(*qty))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        subtotal_minor = subtotal_minor
            .checked_add(line_minor)
            .filter(|v| (1..=limit_minor).contains(v))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;

        let item_shipping_minor = shipping_minor_for_link(link)?;
        if item_shipping_minor > max_shipping_minor {
            max_shipping_minor = item_shipping_minor;
        }

        min_floor = min_floor.max(link.min_sats);
        require_contact |= link.require_contact;
        allow_note |= link.allow_note;
        any_store |= link.is_store_item();
        if link.max_sats.is_some() {
            line_caps.push((link, line_minor));
        }

        stored_items.push(StoredLineItem {
            pay_link_id: Some(link.id.clone()),
            slug: link.slug.clone(),
            title: link.title.clone(),
            currency: link.currency.clone(),
            unit_amount: clean_str,
            unit_amount_minor: i64::try_from(unit_minor)
                .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?,
            quantity: *qty,
            line_total_display: format_minor_display(&link.currency, line_minor),
        });
    }

    let grand_minor = subtotal_minor
        .checked_add(max_shipping_minor)
        .filter(|v| (1..=limit_minor).contains(v))
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;

    let (
        amount_sats,
        fiat_currency,
        fiat_amount,
        rate,
        rate_source,
        rate_locked_at,
        fiat_per_btc_opt,
    ) = if is_sats {
        let sats = i64::try_from(grand_minor)
            .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?;
        (sats, None, None, None, None, None, None)
    } else {
        let q = quote.ok_or_else(|| {
            AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            )
        })?;
        if !q.currency.eq_ignore_ascii_case(&currency) {
            return Err(AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            ));
        }
        let total_fiat_str = format_minor_plain(&currency, grand_minor);
        let total_fiat_val = if currency.eq_ignore_ascii_case("JPY") {
            grand_minor as f64
        } else {
            (grand_minor as f64) / 100.0
        };
        let sats = fiat_to_sats(total_fiat_val, q.fiat_per_btc)?;
        (
            sats,
            Some(q.currency.clone()),
            Some(total_fiat_str),
            Some(format!("{:.2}", q.fiat_per_btc)),
            Some(q.source.clone()),
            Some(q.quoted_at),
            Some(q.fiat_per_btc),
        )
    };

    let ceiling = server_max_sats.min(crate::invoice::MAX_INVOICE_SATS);
    let single_item_cart = items.len() == 1;
    for (link, line_minor) in &line_caps {
        if let Some(link_max) = link.max_sats {
            let item_cap = link_max.min(ceiling);
            let checked_minor = if single_item_cart {
                grand_minor
            } else {
                *line_minor
            };
            let line_sats = if is_sats {
                i64::try_from(checked_minor)
                    .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?
            } else {
                let line_fiat_val = if currency.eq_ignore_ascii_case("JPY") {
                    checked_minor as f64
                } else {
                    (checked_minor as f64) / 100.0
                };
                let rate_f64 = fiat_per_btc_opt.ok_or_else(|| {
                    AppError::Unavailable(
                        "Bitcoin price is temporarily unavailable. Please try again in a minute."
                            .into(),
                    )
                })?;
                fiat_to_sats(line_fiat_val, rate_f64)?
            };
            if line_sats > item_cap {
                return Err(AppError::BadRequest(format!(
                    "Maximum payment for {} is {} sats.",
                    link.title,
                    format_sats(item_cap)
                )));
            }
        }
    }

    if amount_sats < min_floor {
        return Err(AppError::BadRequest(format!(
            "Minimum payment for this cart is {} sats.",
            format_sats(min_floor)
        )));
    }
    if amount_sats > ceiling {
        return Err(AppError::BadRequest(format!(
            "Maximum payment for this cart is {} sats.",
            format_sats(ceiling)
        )));
    }

    let subtotal_display = format_minor_display(&currency, subtotal_minor);
    let shipping_amount =
        (max_shipping_minor > 0).then(|| format_minor_plain(&currency, max_shipping_minor));
    let shipping_display =
        (max_shipping_minor > 0).then(|| format_minor_display(&currency, max_shipping_minor));
    let total_display = format_minor_display(&currency, grand_minor);
    let summary_label = format_cart_summary(&stored_items);

    Ok(ResolvedCartCharge {
        amount_sats,
        currency,
        fiat_currency,
        fiat_amount,
        subtotal_display,
        shipping_amount,
        shipping_display,
        total_display,
        rate,
        rate_source,
        rate_locked_at,
        items: stored_items,
        require_contact,
        allow_note,
        track_order: any_store,
        summary_label,
    })
}
