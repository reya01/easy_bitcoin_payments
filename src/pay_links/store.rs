use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};

use crate::display::format_commas as format_sats;
use crate::error::AppError;
use crate::settings;
use crate::util::new_id;

use super::validate::MAX_SCALED_FIAT_MINOR;
use super::*;

/// Persist immutable line-item snapshots for a cart invoice inside the invoice creation transaction.
pub fn store_invoice_line_items(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    items: &[StoredLineItem],
) -> Result<(), AppError> {
    let mut stmt = conn.prepare(
        "INSERT INTO invoice_line_items (
            invoice_id, store_id, pay_link_id, pay_link_slug, title_snapshot,
            currency, unit_amount_str, unit_amount_minor, quantity, position
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    for (pos, item) in items.iter().enumerate() {
        stmt.execute(params![
            invoice_id,
            store_id,
            item.pay_link_id.as_deref(),
            item.slug,
            item.title,
            item.currency,
            item.unit_amount,
            item.unit_amount_minor,
            i64::from(item.quantity),
            pos as i64,
        ])?;
    }
    Ok(())
}

fn line_item_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredLineItem> {
    let pay_link_id: Option<String> = r.get(0)?;
    let slug: String = r.get(1)?;
    let title: String = r.get(2)?;
    let currency: String = r.get(3)?;
    let unit_amount: String = r.get(4)?;
    let unit_amount_minor: i64 = r.get(5)?;
    let raw_qty: i64 = r.get(6)?;
    let quantity = u32::try_from(raw_qty)
        .unwrap_or(1)
        .clamp(1, MAX_QUANTITY_HARD_CAP);
    let line_minor = i128::from(unit_amount_minor).saturating_mul(i128::from(quantity));
    Ok(StoredLineItem {
        pay_link_id,
        slug,
        title,
        currency: currency.clone(),
        unit_amount,
        unit_amount_minor,
        quantity,
        line_total_display: format_minor_display(&currency, line_minor),
    })
}

/// Load stored line items for one invoice (returns empty Vec for legacy single-item invoices).
pub fn get_invoice_line_items(
    conn: &Connection,
    invoice_id: &str,
) -> Result<Vec<StoredLineItem>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT pay_link_id, pay_link_slug, title_snapshot, currency,
                unit_amount_str, unit_amount_minor, quantity
         FROM invoice_line_items
         WHERE invoice_id = ?1
         ORDER BY position ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![invoice_id], line_item_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Batch-load stored line items keyed by `invoice_id` for a set of orders.
pub fn get_invoice_line_items_for_invoices(
    conn: &Connection,
    store_id: &str,
    invoice_ids: &[String],
) -> Result<HashMap<String, Vec<StoredLineItem>>, AppError> {
    let mut out: HashMap<String, Vec<StoredLineItem>> = HashMap::new();
    if invoice_ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare(
        "SELECT pay_link_id, pay_link_slug, title_snapshot, currency,
                unit_amount_str, unit_amount_minor, quantity
         FROM invoice_line_items
         WHERE store_id = ?1 AND invoice_id = ?2
         ORDER BY position ASC, id ASC",
    )?;
    for inv_id in invoice_ids {
        let items = stmt
            .query_map(params![store_id, inv_id], line_item_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        if !items.is_empty() {
            out.insert(inv_id.clone(), items);
        }
    }
    Ok(out)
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

/// Open invoices directly targeting one payment link (direct `/pay/{slug}`
/// checkouts and single-item `/pay/cart` checkouts for that link).
///
/// Multi-item carts (2+ distinct items) are governed separately by
/// [`count_open_cart_invoices`] / [`MAX_OPEN_CART_INVOICES`] and the global
/// [`MAX_OPEN_INVOICES`] pool so a burst of 20-item carts cannot lock out
/// direct single-item `/pay/{slug}` checkouts across the entire catalog.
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

/// Count currently open (`pending` or `underpaid`, unexpired) multi-item cart
/// invoices (`pay_link_cart = true` with 2+ distinct items, i.e. no single
/// `pay_link_id`).
pub fn count_open_cart_invoices(conn: &Connection, now: i64) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invoices
         WHERE source = 'pay_link' AND status IN ('pending', 'underpaid') AND expires_at > ?1
           AND json_valid(metadata_json)
           AND json_extract(metadata_json, '$.pay_link_cart') = 1
           AND json_extract(metadata_json, '$.pay_link_id') IS NULL",
        params![now],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// Given candidate Pay Page invoice IDs tracked in memory for one client IP,
/// return only the subset that are still unpaid (`pending`/`underpaid`) and
/// unexpired in SQLite. Paid, cancelled, or expired invoices drop out
/// immediately so repeat paying customers never hit [`MAX_OPEN_INVOICES_PER_IP`].
pub fn filter_still_open_invoice_ids(
    conn: &Connection,
    ids: &[String],
    now: i64,
) -> Result<Vec<String>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let json_ids = serde_json::to_string(ids)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let mut stmt = conn.prepare(
        "SELECT id FROM invoices
         WHERE id IN (SELECT value FROM json_each(?1))
           AND source = 'pay_link'
           AND status IN ('pending', 'underpaid')
           AND expires_at > ?2",
    )?;
    let rows = stmt.query_map(params![json_ids, now], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Return the earliest `expires_at` Unix timestamp among the still-open Pay Page
/// invoices in `ids` so the per-IP open-invoice cap error can tell the buyer
/// approximately how many minutes remain until the oldest open payment expires.
pub fn oldest_open_invoice_expires_at(
    conn: &Connection,
    ids: &[String],
    now: i64,
) -> Result<Option<i64>, AppError> {
    if ids.is_empty() {
        return Ok(None);
    }
    let json_ids = serde_json::to_string(ids)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let earliest: Option<i64> = conn.query_row(
        "SELECT MIN(expires_at) FROM invoices
         WHERE id IN (SELECT value FROM json_each(?1))
           AND source = 'pay_link'
           AND status IN ('pending', 'underpaid')
           AND expires_at > ?2",
        params![json_ids, now],
        |r| r.get(0),
    )?;
    Ok(earliest)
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

fn row_to_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<PayLink> {
    let presets_raw: String = r.get(7)?;
    let presets: Vec<String> = serde_json::from_str(&presets_raw).unwrap_or_default();
    let max_quantity = u32::try_from(r.get::<_, i64>(17)?)
        .unwrap_or(DEFAULT_MAX_QUANTITY)
        .clamp(1, MAX_QUANTITY_HARD_CAP);
    let image_version: Option<String> = r.get(24)?;
    let image_versions = image_version.iter().cloned().collect();
    let custom_questions_raw: Option<String> = r.get(29)?;
    let custom_questions: Vec<CustomQuestion> = custom_questions_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<CustomQuestion>>(s).ok())
        .unwrap_or_default();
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
        allow_quantity: r.get::<_, i64>(16)? != 0,
        max_quantity,
        stock_limit: r.get(18)?,
        sold_count: r.get(19)?,
        closes_at: r.get(20)?,
        show_in_directory: r.get::<_, i64>(21)? != 0,
        hide_when_sold_out: r.get::<_, i64>(22)? != 0,
        sort_order: r.get(23)?,
        image_version,
        image_versions,
        require_contact: r.get::<_, i64>(25)? != 0,
        kind: {
            let raw: String = r.get(26)?;
            if raw.trim().is_empty() {
                KIND_SIMPLE.to_string()
            } else {
                raw
            }
        },
        shipping_amount: r.get(27)?,
        shipping_note: r.get(28)?,
        custom_questions,
        opens_at: r.get(30)?,
        allow_waitlist: r.get::<_, i64>(31)? != 0,
        waitlist_count: r.get(32)?,
    })
}

fn hydrate_gallery_versions_one(conn: &Connection, link: &mut PayLink) -> Result<(), AppError> {
    if link.image_version.is_none() {
        return Ok(());
    }
    let mut stmt = conn.prepare(
        "SELECT version
         FROM pay_link_gallery_images
         WHERE link_id = ?1
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![&link.id], |r| r.get::<_, String>(0))?;
    for v in rows {
        if link.image_versions.len() >= MAX_PHOTOS_PER_LINK {
            break;
        }
        link.image_versions.push(v?);
    }
    Ok(())
}

fn hydrate_gallery_versions_many(conn: &Connection, links: &mut [PayLink]) -> Result<(), AppError> {
    let ids: Vec<&str> = links
        .iter()
        .filter(|l| l.image_version.is_some())
        .map(|l| l.id.as_str())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let ids_json = serde_json::to_string(&ids)
        .map_err(|e| AppError::Internal(format!("serialize gallery link ids: {e}")))?;
    let mut by_id: HashMap<String, Vec<String>> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT link_id, version
         FROM pay_link_gallery_images
         WHERE link_id IN (SELECT value FROM json_each(?1))
         ORDER BY link_id ASC, position ASC",
    )?;
    let rows = stmt.query_map(params![ids_json], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (lid, ver) = row?;
        by_id.entry(lid).or_default().push(ver);
    }
    for link in links.iter_mut() {
        if let Some(extras) = by_id.remove(&link.id) {
            for ver in extras {
                if link.image_versions.len() >= MAX_PHOTOS_PER_LINK {
                    break;
                }
                link.image_versions.push(ver);
            }
        }
    }
    Ok(())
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
    let kind = validate_kind(&input.kind)?;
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
                "Set a fixed price, add quick-pick amounts, or allow a custom amount.".into(),
            ));
        }
    }

    if fixed_amount.is_none() && input.allow_quantity {
        return Err(AppError::BadRequest(
            "Quantity selection is only available on fixed-price payment pages.".into(),
        ));
    }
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
    let ceiling = max_sats.unwrap_or(crate::invoice::MAX_INVOICE_SATS);
    let shipping_amount =
        validate_shipping_amount(input.shipping_amount.as_deref(), &currency, ceiling)?;
    if fixed_amount.is_none() && shipping_amount.is_some() {
        return Err(AppError::BadRequest(
            "Flat shipping is only available on fixed-price payment pages.".into(),
        ));
    }
    let shipping_note = validate_shipping_note(input.shipping_note.as_deref());
    if fixed_amount.is_none() && shipping_note.is_some() {
        return Err(AppError::BadRequest(
            "Shipping requirements are only available on fixed-price payment pages.".into(),
        ));
    }
    let allow_custom = fixed_amount.is_none() && input.allow_custom;
    let allow_quantity = input.allow_quantity;
    let max_quantity = validate_max_quantity(input.max_quantity)?;
    let stock_limit = validate_stock_limit(input.stock_limit)?;
    let closes_at = validate_closes_at(input.closes_at)?;
    let opens_at = validate_opens_at(input.opens_at, closes_at)?;
    let custom_questions = validate_custom_questions(&input.custom_questions)?;
    let allow_waitlist = input.allow_waitlist;
    let sort_order = validate_sort_order(input.sort_order)?;
    // Keep persisted `kind` consistent with `PayLink::is_store_item()`:
    // any page with buyer contact, stock cap, quantity selection, shipping,
    // custom checkout questions, scheduled drop, or waitlist is tracked as
    // a Store item so orders never slip past fulfillment.
    let kind = if kind == KIND_STORE
        || input.require_contact
        || stock_limit.is_some()
        || allow_quantity
        || shipping_amount.is_some()
        || shipping_note.is_some()
        || !custom_questions.is_empty()
        || opens_at.is_some()
        || allow_waitlist
    {
        KIND_STORE
    } else {
        KIND_SIMPLE
    }
    .to_string();

    if is_sats {
        let check_sats = |amt: &str| -> Result<i64, AppError> {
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
            Ok(n)
        };
        if let Some(fixed) = fixed_amount.as_deref() {
            let unit = check_sats(fixed)?;
            if let Some(ship) = shipping_amount.as_deref() {
                let ship_n: i64 = ship
                    .parse()
                    .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
                if unit.checked_add(ship_n).is_none_or(|t| t > ceiling) {
                    return Err(AppError::BadRequest(format!(
                        "Item price plus flat shipping cannot exceed {} sats.",
                        format_sats(ceiling)
                    )));
                }
            }
        }
        for preset in &presets {
            check_sats(preset)?;
        }
    } else {
        if let Some(fixed) = fixed_amount.as_deref() {
            multiply_fiat_amount(&currency, fixed, 1)?;
            if let Some(ship) = shipping_amount.as_deref() {
                let unit_minor = amount_to_minor_units(&currency, fixed)?;
                let ship_minor = amount_to_minor_units(&currency, ship)?;
                if unit_minor
                    .checked_add(ship_minor)
                    .is_none_or(|t| t > MAX_SCALED_FIAT_MINOR)
                {
                    return Err(AppError::BadRequest("Total amount is too large.".into()));
                }
            }
        }
        for preset in &presets {
            multiply_fiat_amount(&currency, preset, 1)?;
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
    let custom_questions_json: Option<String> = if custom_questions.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(&custom_questions)
                .map_err(|e| AppError::Internal(format!("encode custom questions: {e}")))?,
        )
    };
    conn.execute(
        "INSERT INTO pay_links (
            id, store_id, slug, title, description, currency, fixed_amount,
            presets_json, allow_custom, min_sats, max_sats, allow_note,
            active, created_at, updated_at, return_url,
            allow_quantity, max_quantity, stock_limit, sold_count,
            closes_at, show_in_directory, hide_when_sold_out, sort_order,
            require_contact, kind, shipping_amount, shipping_note,
            custom_questions, opens_at, allow_waitlist
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
            1, ?13, ?13, ?14,
            ?15, ?16, ?17, 0,
            ?18, ?19, ?20, ?21,
            ?22, ?23, ?24, ?25,
            ?26, ?27, ?28
        )",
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
            i64::from(allow_quantity),
            i64::from(max_quantity),
            stock_limit,
            closes_at,
            i64::from(input.show_in_directory),
            i64::from(input.hide_when_sold_out),
            sort_order,
            i64::from(input.require_contact),
            kind,
            shipping_amount,
            shipping_note,
            custom_questions_json,
            opens_at,
            i64::from(allow_waitlist),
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
        allow_quantity,
        max_quantity,
        stock_limit,
        sold_count: 0,
        closes_at,
        show_in_directory: input.show_in_directory,
        hide_when_sold_out: input.hide_when_sold_out,
        sort_order,
        image_version: None,
        image_versions: Vec::new(),
        require_contact: input.require_contact,
        kind,
        shipping_amount,
        shipping_note,
        custom_questions,
        opens_at,
        allow_waitlist,
        waitlist_count: 0,
    })
}

/// Compile-time SQL builder for `PayLink` reads so all 33 column positions stay
/// locked to [`row_to_link`] with zero runtime string formatting.
macro_rules! pay_link_select {
    ($waitlist_col:literal, $clause:literal) => {
        concat!(
            "SELECT p.id, p.store_id, p.slug, p.title, p.description, p.currency, p.fixed_amount,\n",
            "       p.presets_json, p.allow_custom, p.min_sats, p.max_sats, p.allow_note,\n",
            "       p.active, p.created_at, p.updated_at, p.return_url,\n",
            "       p.allow_quantity, p.max_quantity, p.stock_limit, p.sold_count,\n",
            "       p.closes_at, p.show_in_directory, p.hide_when_sold_out, p.sort_order,\n",
            "       img.version, p.require_contact, p.kind, p.shipping_amount, p.shipping_note,\n",
            "       p.custom_questions, p.opens_at, p.allow_waitlist,\n",
            "       ",
            $waitlist_col,
            "\nFROM pay_links p\n",
            "LEFT JOIN pay_link_images img ON img.link_id = p.id\n",
            $clause,
        )
    };
}

pub fn list(conn: &Connection, store_id: &str) -> Result<Vec<PayLink>, AppError> {
    let mut stmt = conn.prepare(pay_link_select!(
        "(SELECT COUNT(*) FROM pay_link_waitlist w WHERE w.link_id = p.id)",
        "WHERE p.store_id = ?1 ORDER BY p.sort_order ASC, p.created_at DESC, p.id DESC"
    ))?;
    let rows = stmt.query_map(params![store_id], row_to_link)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    hydrate_gallery_versions_many(conn, &mut out)?;
    Ok(out)
}

pub fn list_active_public(conn: &Connection, store_id: &str) -> Result<Vec<PayLink>, AppError> {
    let mut stmt = conn.prepare(pay_link_select!(
        "0",
        "WHERE p.store_id = ?1
           AND p.active = 1
           AND p.show_in_directory = 1
           AND NOT (p.hide_when_sold_out = 1 AND p.stock_limit IS NOT NULL AND p.sold_count >= p.stock_limit)
         ORDER BY p.sort_order ASC, p.created_at ASC, p.id ASC"
    ))?;
    let rows = stmt.query_map(params![store_id], row_to_link)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    hydrate_gallery_versions_many(conn, &mut out)?;
    Ok(out)
}

/// Lightweight check for whether the store has at least one public storefront
/// Pay Page (used for notice pages without loading every row).
pub fn has_any_active_public(conn: &Connection, store_id: &str) -> Result<bool, AppError> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM pay_links
             WHERE store_id = ?1
               AND active = 1
               AND show_in_directory = 1
               AND NOT (hide_when_sold_out = 1 AND stock_limit IS NOT NULL AND sold_count >= stock_limit)
         )",
        params![store_id],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

/// Lightweight check for whether the store has at least one currently buyable
/// public storefront Pay Page (opened, not closed, and not sold out) so
/// unavailable pages never link visitors into an empty `/pay` dead end.
pub fn has_any_available_public(
    conn: &Connection,
    store_id: &str,
    now: i64,
) -> Result<bool, AppError> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM pay_links
             WHERE store_id = ?1
               AND active = 1
               AND show_in_directory = 1
               AND (opens_at IS NULL OR opens_at <= ?2)
               AND (closes_at IS NULL OR closes_at > ?2)
               AND (stock_limit IS NULL OR sold_count < stock_limit)
         )",
        params![store_id, now],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

/// Lightweight check for whether `/pay` currently displays at least one public
/// item (including scheduled drops or non-hidden sold-out items), so permanent
/// buyer receipts only show `"← Back to store"` when `/pay` is non-empty.
pub fn has_any_visible_public(
    conn: &Connection,
    store_id: &str,
    now: i64,
) -> Result<bool, AppError> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM pay_links
             WHERE store_id = ?1
               AND active = 1
               AND show_in_directory = 1
               AND (closes_at IS NULL OR closes_at > ?2)
               AND (hide_when_sold_out = 0 OR stock_limit IS NULL OR sold_count < stock_limit)
         )",
        params![store_id, now],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

/// Navigation and cart-chrome flags for a single `/pay/{slug}` page, computed
/// from sibling public storefront rows without loading descriptions, images,
/// gallery photos, or custom-question JSON.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SiblingNavFlags {
    pub has_other_active: bool,
    pub cart_enabled: bool,
    pub storefront_cart: bool,
}

/// Compute `has_other_active`, `cart_enabled`, and `storefront_cart` for `link`
/// using a narrow column projection over public storefront rows (zero image
/// joins, zero gallery hydration, zero JSON parsing).
pub fn storefront_sibling_flags(
    conn: &Connection,
    store_id: &str,
    link: &PayLink,
    now: i64,
    max_sats: i64,
) -> Result<SiblingNavFlags, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, currency, fixed_amount, max_sats, allow_quantity, max_quantity,
                stock_limit, sold_count, opens_at, closes_at, shipping_amount
         FROM pay_links
         WHERE store_id = ?1
           AND active = 1
           AND show_in_directory = 1
           AND NOT (hide_when_sold_out = 1 AND stock_limit IS NOT NULL AND sold_count >= stock_limit)",
    )?;
    let rows = stmt.query_map(params![store_id], |r| {
        let max_quantity = u32::try_from(r.get::<_, i64>(5)?)
            .unwrap_or(DEFAULT_MAX_QUANTITY)
            .clamp(1, MAX_QUANTITY_HARD_CAP);
        Ok(PayLink {
            id: r.get(0)?,
            store_id: String::new(),
            slug: String::new(),
            title: String::new(),
            description: String::new(),
            currency: r.get(1)?,
            fixed_amount: r.get(2)?,
            presets: Vec::new(),
            allow_custom: false,
            min_sats: 0,
            max_sats: r.get(3)?,
            allow_note: false,
            active: true,
            created_at: 0,
            updated_at: 0,
            return_url: None,
            allow_quantity: r.get::<_, i64>(4)? != 0,
            max_quantity,
            stock_limit: r.get(6)?,
            sold_count: r.get(7)?,
            closes_at: r.get(9)?,
            show_in_directory: true,
            hide_when_sold_out: false,
            sort_order: 0,
            image_version: None,
            image_versions: Vec::new(),
            require_contact: false,
            kind: String::new(),
            shipping_amount: r.get(10)?,
            shipping_note: None,
            custom_questions: Vec::new(),
            opens_at: r.get(8)?,
            allow_waitlist: false,
            waitlist_count: 0,
        })
    })?;

    let mut other_avail = false;
    let mut other_cart_eligible = false;
    let mut cur_counts: HashMap<String, usize> = HashMap::new();
    let mut storefront_cart_any = false;

    for row in rows {
        let other = row?;
        let cart_ok = is_cart_eligible(&other, now)
            && effective_cart_max_quantity(&other, now, Some(max_sats)) > 0;
        if cart_ok && !storefront_cart_any {
            let entry = cur_counts
                .entry(other.currency.to_ascii_uppercase())
                .or_insert(0);
            *entry += 1;
            if *entry >= 2 {
                storefront_cart_any = true;
            }
        }
        if other.id != link.id {
            if !other_avail
                && matches!(
                    availability(&other, now),
                    LinkAvailability::Available { .. } | LinkAvailability::Scheduled { .. }
                )
            {
                other_avail = true;
            }
            if !other_cart_eligible
                && cart_ok
                && other.currency.eq_ignore_ascii_case(&link.currency)
            {
                other_cart_eligible = true;
            }
        }
    }

    let has_other_active =
        if !link.active || !matches!(availability(link, now), LinkAvailability::Available { .. }) {
            other_avail
        } else {
            link.show_in_directory && other_avail
        };
    let cart_enabled = link.show_in_directory
        && is_cart_eligible(link, now)
        && effective_cart_max_quantity(link, now, Some(max_sats)) > 0
        && other_cart_eligible;
    let storefront_cart = link.show_in_directory && storefront_cart_any;

    Ok(SiblingNavFlags {
        has_other_active,
        cart_enabled,
        storefront_cart,
    })
}

/// Count Pay Pages for `store_id` whose `sold_count` currently exceeds their
/// configured `stock_limit`.
pub fn count_oversold(conn: &Connection, store_id: &str) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pay_links
         WHERE store_id = ?1 AND stock_limit IS NOT NULL AND sold_count > stock_limit",
        params![store_id],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// True when the specified Pay Page currently has `sold_count > stock_limit`.
pub fn is_oversold_by_id(conn: &Connection, store_id: &str, id: &str) -> Result<bool, AppError> {
    let row: Option<(Option<i64>, i64)> = conn
        .query_row(
            "SELECT stock_limit, sold_count FROM pay_links WHERE id = ?1 AND store_id = ?2",
            params![id, store_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.is_some_and(|(cap, sold)| cap.is_some_and(|c| sold > c)))
}

pub fn get_by_slug(conn: &Connection, slug: &str) -> Result<Option<PayLink>, AppError> {
    let Ok(clean) = validate_slug(slug) else {
        return Ok(None);
    };
    let mut row = conn
        .query_row(
            pay_link_select!("0", "WHERE p.slug = ?1"),
            params![clean],
            row_to_link,
        )
        .optional()?;
    if let Some(ref mut link) = row {
        hydrate_gallery_versions_one(conn, link)?;
    }
    Ok(row)
}

/// Batch-fetch payment links for `store_id` by slug in a single SQLite query
/// (eliminating the up-to-20 N+1 lookups on `GET`/`POST /pay/cart`).
pub fn get_by_slugs(
    conn: &Connection,
    store_id: &str,
    slugs: &[String],
) -> Result<HashMap<String, PayLink>, AppError> {
    let clean: Vec<String> = slugs.iter().filter_map(|s| validate_slug(s).ok()).collect();
    if clean.is_empty() {
        return Ok(HashMap::new());
    }
    let json_slugs = serde_json::to_string(&clean)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let mut stmt = conn.prepare(pay_link_select!(
        "0",
        "WHERE p.store_id = ?1 AND p.slug IN (SELECT value FROM json_each(?2))"
    ))?;
    let rows = stmt.query_map(params![store_id, json_slugs], row_to_link)?;
    let mut links = Vec::with_capacity(clean.len());
    for row in rows {
        links.push(row?);
    }
    hydrate_gallery_versions_many(conn, &mut links)?;
    let mut map = HashMap::with_capacity(links.len());
    for link in links {
        map.insert(link.slug.clone(), link);
    }
    Ok(map)
}

pub fn get_by_id(conn: &Connection, store_id: &str, id: &str) -> Result<Option<PayLink>, AppError> {
    let mut row = conn
        .query_row(
            pay_link_select!(
                "(SELECT COUNT(*) FROM pay_link_waitlist w WHERE w.link_id = p.id)",
                "WHERE p.id = ?1 AND p.store_id = ?2"
            ),
            params![id, store_id],
            row_to_link,
        )
        .optional()?;
    if let Some(ref mut link) = row {
        hydrate_gallery_versions_one(conn, link)?;
    }
    Ok(row)
}

/// Batch-fetch payment links for `store_id` by ID in a single SQLite query
/// without waitlist subqueries or gallery hydration (used inside the atomic
/// `POST /pay/cart` write transaction to avoid 2N queries per cart checkout).
pub fn get_by_ids(
    conn: &Connection,
    store_id: &str,
    ids: &[&str],
) -> Result<HashMap<String, PayLink>, AppError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let json_ids = serde_json::to_string(ids)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let mut stmt = conn.prepare(pay_link_select!(
        "0",
        "WHERE p.store_id = ?1 AND p.id IN (SELECT value FROM json_each(?2))"
    ))?;
    let rows = stmt.query_map(params![store_id, json_ids], row_to_link)?;
    let mut map = HashMap::with_capacity(ids.len());
    for row in rows {
        let link = row?;
        map.insert(link.id.clone(), link);
    }
    Ok(map)
}

/// Apply an owner partial update to an existing Pay Page (copy, price, flat
/// shipping, shipping requirements note, custom questions, scheduled drop,
/// waitlist, return page, quantity, stock cap / restock, close date, storefront
/// visibility, ordering). `sold_count` is managed exclusively by settled
/// invoices and is never edited here.
pub fn update(
    conn: &Connection,
    store_id: &str,
    id: &str,
    patch: UpdatePayLink,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let tx = conn.unchecked_transaction()?;
    let Some(existing) = get_by_id(&tx, store_id, id)? else {
        return Ok(None);
    };
    let ceiling = existing
        .max_sats
        .unwrap_or(crate::invoice::MAX_INVOICE_SATS);

    let title = match patch.title {
        Some(raw) => {
            let clean = clean_text(&raw, MAX_TITLE_LEN);
            if clean.is_empty() {
                return Err(AppError::BadRequest("Enter a title for this link.".into()));
            }
            clean
        }
        None => existing.title,
    };
    let description = match patch.description {
        Some(raw) => clean_text(&raw, MAX_DESC_LEN),
        None => existing.description,
    };
    let fixed_amount = match patch.fixed_amount {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(AppError::BadRequest("Enter a fixed price per item.".into()));
            }
            if existing.fixed_amount.is_none() {
                return Err(AppError::BadRequest(
                    "Price can only be edited on fixed-price pay pages.".into(),
                ));
            }
            let (clean, _) = validate_amount_for_currency(trimmed, &existing.currency)?;
            if existing.currency == "SATS" {
                let n: i64 = clean
                    .parse()
                    .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
                if n < existing.min_sats || n > ceiling {
                    return Err(AppError::BadRequest(format!(
                        "Amounts in sats must be between {} and {} sats.",
                        format_sats(existing.min_sats),
                        format_sats(ceiling)
                    )));
                }
            } else {
                multiply_fiat_amount(&existing.currency, &clean, 1)?;
            }
            Some(clean)
        }
        None => existing.fixed_amount,
    };
    let shipping_amount = match patch.shipping_amount {
        Some(opt) => {
            let validated = validate_shipping_amount(opt.as_deref(), &existing.currency, ceiling)?;
            if validated.is_some() && fixed_amount.is_none() {
                return Err(AppError::BadRequest(
                    "Flat shipping is only available on fixed-price payment pages.".into(),
                ));
            }
            validated
        }
        None => existing.shipping_amount,
    };
    let shipping_note = match patch.shipping_note {
        Some(opt) => {
            let validated = validate_shipping_note(opt.as_deref());
            if validated.is_some() && fixed_amount.is_none() {
                return Err(AppError::BadRequest(
                    "Shipping requirements are only available on fixed-price payment pages.".into(),
                ));
            }
            validated
        }
        None => existing.shipping_note,
    };
    if let (Some(fixed), Some(ship)) = (fixed_amount.as_deref(), shipping_amount.as_deref()) {
        if existing.currency == "SATS" {
            let unit_n: i64 = fixed
                .parse()
                .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
            let ship_n: i64 = ship
                .parse()
                .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
            if unit_n.checked_add(ship_n).is_none_or(|t| t > ceiling) {
                return Err(AppError::BadRequest(format!(
                    "Item price plus flat shipping cannot exceed {} sats.",
                    format_sats(ceiling)
                )));
            }
        } else {
            let unit_minor = amount_to_minor_units(&existing.currency, fixed)?;
            let ship_minor = amount_to_minor_units(&existing.currency, ship)?;
            if unit_minor
                .checked_add(ship_minor)
                .is_none_or(|t| t > MAX_SCALED_FIAT_MINOR)
            {
                return Err(AppError::BadRequest("Total amount is too large.".into()));
            }
        }
    }
    let allow_note = patch.allow_note.unwrap_or(existing.allow_note);
    let return_url = match patch.return_url {
        Some(opt) => validate_return_url(opt.as_deref())?,
        None => existing.return_url,
    };
    let allow_quantity = match patch.allow_quantity {
        Some(true) if fixed_amount.is_none() => {
            return Err(AppError::BadRequest(
                "Quantity selection is only available on fixed-price payment pages.".into(),
            ));
        }
        Some(v) => v,
        None => existing.allow_quantity,
    };
    let max_quantity = match patch.max_quantity {
        Some(v) => validate_max_quantity(Some(v))?,
        None => existing.max_quantity,
    };
    let stock_limit = match patch.stock_limit {
        Some(opt) => {
            let validated = validate_stock_limit(opt)?;
            if let Some(cap) = validated {
                if validated != existing.stock_limit && cap < existing.sold_count {
                    return Err(AppError::BadRequest(format!(
                        "Stock limit cannot be below {} (already sold). Raise the limit or leave blank for unlimited.",
                        existing.sold_count
                    )));
                }
            }
            validated
        }
        None => existing.stock_limit,
    };
    let closes_at = match patch.closes_at {
        Some(opt) => validate_closes_at(opt)?,
        None => existing.closes_at,
    };
    let opens_at_raw = match patch.opens_at {
        Some(opt) => opt,
        None => existing.opens_at,
    };
    let opens_at = validate_opens_at(opens_at_raw, closes_at)?;
    let custom_questions = match patch.custom_questions {
        Some(qs) => validate_custom_questions(&qs)?,
        None => existing.custom_questions,
    };
    let allow_waitlist = patch.allow_waitlist.unwrap_or(existing.allow_waitlist);
    let show_in_directory = patch
        .show_in_directory
        .unwrap_or(existing.show_in_directory);
    let hide_when_sold_out = patch
        .hide_when_sold_out
        .unwrap_or(existing.hide_when_sold_out);
    let sort_order = match patch.sort_order {
        Some(v) => validate_sort_order(v)?,
        None => existing.sort_order,
    };
    let require_contact = patch.require_contact.unwrap_or(existing.require_contact);
    let has_store_features = require_contact
        || stock_limit.is_some()
        || allow_quantity
        || shipping_amount.is_some()
        || shipping_note.is_some()
        || !custom_questions.is_empty()
        || opens_at.is_some()
        || allow_waitlist;
    let kind = match patch.kind {
        Some(raw) => {
            let k = validate_kind(&raw)?;
            if k == KIND_SIMPLE && has_store_features {
                return Err(AppError::BadRequest(
                    "Simple pay pages cannot use buyer contact, stock limit, quantity selection, shipping, custom questions, scheduled drops, or waitlist. Switch Pay page type to One-page store or turn those options off."
                        .into(),
                ));
            }
            k
        }
        None => {
            if has_store_features {
                KIND_STORE.to_string()
            } else {
                existing.kind
            }
        }
    };

    let custom_questions_json: Option<String> = if custom_questions.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(&custom_questions)
                .map_err(|e| AppError::Internal(format!("encode custom questions: {e}")))?,
        )
    };

    tx.execute(
        "UPDATE pay_links
         SET title = ?1,
             description = ?2,
             fixed_amount = ?3,
             allow_note = ?4,
             return_url = ?5,
             allow_quantity = ?6,
             max_quantity = ?7,
             stock_limit = ?8,
             closes_at = ?9,
             show_in_directory = ?10,
             hide_when_sold_out = ?11,
             sort_order = ?12,
             require_contact = ?13,
             kind = ?14,
             shipping_amount = ?15,
             shipping_note = ?16,
             custom_questions = ?17,
             opens_at = ?18,
             allow_waitlist = ?19,
             updated_at = ?20
         WHERE id = ?21 AND store_id = ?22",
        params![
            title,
            description,
            fixed_amount,
            i64::from(allow_note),
            return_url,
            i64::from(allow_quantity),
            i64::from(max_quantity),
            stock_limit,
            closes_at,
            i64::from(show_in_directory),
            i64::from(hide_when_sold_out),
            sort_order,
            i64::from(require_contact),
            kind,
            shipping_amount,
            shipping_note,
            custom_questions_json,
            opens_at,
            i64::from(allow_waitlist),
            now,
            id,
            store_id,
        ],
    )?;

    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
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
