use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use zeroize::Zeroize;

use crate::error::AppError;

use super::validate::parse_quantity_from_meta;
use super::*;

fn contact_aad(store_id: &str, invoice_id: &str) -> String {
    format!("invoice_contact:{store_id}:{invoice_id}")
}

fn decrypt_contact(store_id: &str, invoice_id: &str, enc: &str) -> Option<BuyerContact> {
    let aad = contact_aad(store_id, invoice_id);
    let mut plaintext = match crate::secrets::get().decrypt(enc, &aad) {
        Ok(pt) => pt,
        Err(_) => {
            tracing::warn!(
                invoice_id = %invoice_id,
                "could not decrypt stored buyer contact; omitting it"
            );
            return None;
        }
    };
    let parsed = serde_json::from_str::<BuyerContact>(&plaintext).ok();
    plaintext.zeroize();
    parsed.filter(|c| c.email.is_some() || c.handle.is_some())
}

/// Encrypt and store a validated buyer contact for one Pay Page invoice.
/// Bound to `(store_id, invoice_id)` via AEAD associated data.
pub fn store_invoice_contact(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    contact: &BuyerContact,
    now: i64,
) -> Result<(), AppError> {
    if contact.email.is_none() && contact.handle.is_none() {
        return Ok(());
    }
    let mut json = serde_json::to_string(contact)
        .map_err(|e| AppError::Internal(format!("encode buyer contact: {e}")))?;
    let aad = contact_aad(store_id, invoice_id);
    let enc_res = crate::secrets::get().encrypt(&json, &aad);
    json.zeroize();
    let enc = enc_res?;
    conn.execute(
        "INSERT INTO invoice_contacts (invoice_id, store_id, contact_enc, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(invoice_id) DO UPDATE
         SET store_id = excluded.store_id,
             contact_enc = excluded.contact_enc,
             created_at = excluded.created_at",
        params![invoice_id, store_id, enc, now],
    )?;
    Ok(())
}

/// Load and decrypt the buyer contact for a single invoice (owner/webhook use only).
pub fn get_invoice_contact(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
) -> Result<Option<BuyerContact>, AppError> {
    let enc: Option<String> = conn
        .query_row(
            "SELECT contact_enc FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2",
            params![invoice_id, store_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(enc.and_then(|raw| decrypt_contact(store_id, invoice_id, &raw)))
}

/// Batch-load and decrypt buyer contacts for a page of invoice IDs (owner use only).
pub fn get_invoice_contacts_for_invoices(
    conn: &Connection,
    store_id: &str,
    invoice_ids: &[String],
) -> Result<HashMap<String, BuyerContact>, AppError> {
    let mut out = HashMap::new();
    if invoice_ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare(
        "SELECT contact_enc FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2",
    )?;
    for inv_id in invoice_ids {
        if let Some(enc) = stmt
            .query_row(params![inv_id, store_id], |r| r.get::<_, String>(0))
            .optional()?
        {
            if let Some(contact) = decrypt_contact(store_id, inv_id, &enc) {
                out.insert(inv_id.clone(), contact);
            }
        }
    }
    Ok(out)
}

/// Delete a stored buyer contact for one invoice (owner "Clear contact" action).
pub fn clear_invoice_contact(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
) -> Result<bool, AppError> {
    let changed = conn.execute(
        "DELETE FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2",
        params![invoice_id, store_id],
    )?;
    Ok(changed > 0)
}

/// Purge buyer contacts attached to unpaid invoices that can no longer auto-settle:
/// `expired` or `cancelled` invoices with `paid_sats = 0` whose 3-hour
/// late-payment window (`expires_at + LATE_FULL_PAYMENT_SECS`) has closed.
///
/// Driven from `invoice_contacts` via correlated `EXISTS` so the watcher's
/// 10–30 s tick does zero work when no contacts are stored (and O(active
/// contacts) otherwise, instead of scanning every historical expired invoice).
/// Preserves contact info for any invoice that currently has an open unmatched
/// alert so the owner can still reach a buyer who paid late.
pub fn purge_expired_unpaid_contacts(conn: &Connection, now: i64) -> Result<usize, AppError> {
    let empty = std::collections::HashSet::new();
    purge_expired_unpaid_contacts_excluding(conn, now, &empty)
}

/// Same as [`purge_expired_unpaid_contacts`], skipping invoices whose Ark or
/// Lightning payment address is in `skip_addresses` (transient save-error
/// protection so an in-flight revival payment never loses its buyer contact).
pub fn purge_expired_unpaid_contacts_excluding(
    conn: &Connection,
    now: i64,
    skip_addresses: &std::collections::HashSet<String>,
) -> Result<usize, AppError> {
    let late_cutoff = now - crate::credit_rule::LATE_FULL_PAYMENT_SECS;
    if skip_addresses.is_empty() {
        let deleted = conn.execute(
            "DELETE FROM invoice_contacts
             WHERE EXISTS (
                 SELECT 1 FROM invoices i
                 WHERE i.id = invoice_contacts.invoice_id
                   AND i.paid_sats = 0
                   AND i.status IN ('cancelled', 'expired')
                   AND i.expires_at <= ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM unmatched_payments u
                       WHERE u.invoice_id = i.id AND u.resolved_at IS NULL
                   )
             )",
            params![late_cutoff],
        )?;
        return Ok(deleted);
    }

    let mut stmt = conn.prepare(
        "SELECT ic.invoice_id, i.ark_address
         FROM invoice_contacts ic
         INNER JOIN invoices i ON i.id = ic.invoice_id
         WHERE i.paid_sats = 0
           AND i.status IN ('cancelled', 'expired')
           AND i.expires_at <= ?1
           AND NOT EXISTS (
               SELECT 1 FROM unmatched_payments u
               WHERE u.invoice_id = i.id AND u.resolved_at IS NULL
           )",
    )?;
    let candidates: Vec<(String, String)> = stmt
        .query_map(params![late_cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut deleted = 0usize;
    for (invoice_id, ark_address) in candidates {
        if skip_addresses.contains(&ark_address) {
            continue;
        }
        let mut hstmt = conn.prepare(
            "SELECT bolt11 FROM ln_invoice_history WHERE invoice_id = ?1
             UNION
             SELECT bolt11 FROM ln_invoices WHERE invoice_id = ?1",
        )?;
        let mut bolt11_hit = false;
        for row in hstmt.query_map(params![&invoice_id], |r| r.get::<_, String>(0))? {
            if skip_addresses.contains(&row?) {
                bolt11_hit = true;
                break;
            }
        }
        if bolt11_hit {
            continue;
        }
        deleted += conn.execute(
            "DELETE FROM invoice_contacts WHERE invoice_id = ?1",
            params![&invoice_id],
        )?;
    }
    Ok(deleted)
}

/// Atomically credit a settled Pay Page invoice's units into `pay_links.sold_count`
/// inside the caller's payment-recording transaction.
///
/// Returns `Ok(true)` if the Pay Page now exceeds its configured `stock_limit`
/// (e.g. two simultaneous buyers paid for the final unit). The payment itself
/// is never refused — funds are always accounted for and the owner is alerted.
pub fn record_paid_sale(
    conn: &Connection,
    store_id: &str,
    metadata_json: &str,
    now: i64,
) -> Result<bool, AppError> {
    let meta =
        serde_json::from_str::<serde_json::Value>(metadata_json).unwrap_or(serde_json::Value::Null);
    let Some(link_id) = meta
        .get("pay_link_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    let qty = i64::from(parse_quantity_from_meta(&meta));
    let changed = conn.execute(
        "UPDATE pay_links
         SET sold_count = sold_count + ?1, updated_at = ?2
         WHERE id = ?3 AND store_id = ?4",
        params![qty, now, link_id, store_id],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    let (stock_limit, sold_count): (Option<i64>, i64) = conn.query_row(
        "SELECT stock_limit, sold_count FROM pay_links WHERE id = ?1 AND store_id = ?2",
        params![link_id, store_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(stock_limit.is_some_and(|cap| sold_count > cap))
}

/// True when any Pay Page referenced by this invoice (either via multi-item
/// `invoice_line_items` or legacy `metadata_json.pay_link_id`) currently has
/// `sold_count > stock_limit`.
pub fn is_invoice_oversold(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    metadata_json: &str,
) -> Result<bool, AppError> {
    let line_items = get_invoice_line_items(conn, invoice_id)?;
    if !line_items.is_empty() {
        for item in &line_items {
            let Some(ref lid) = item.pay_link_id else {
                continue;
            };
            if is_oversold_by_id(conn, store_id, lid)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let meta =
        serde_json::from_str::<serde_json::Value>(metadata_json).unwrap_or(serde_json::Value::Null);
    let Some(link_id) = meta
        .get("pay_link_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    is_oversold_by_id(conn, store_id, link_id)
}

struct SaleLinkFlags {
    stock_limit: Option<i64>,
    sold_count: i64,
    kind: String,
    req_contact: i64,
    allow_qty: i64,
    ship_amt: Option<String>,
    ship_note: Option<String>,
    custom_q: Option<String>,
    opens_at: Option<i64>,
    allow_wl: i64,
}

impl SaleLinkFlags {
    fn is_oversold(&self) -> bool {
        self.stock_limit.is_some_and(|cap| self.sold_count > cap)
    }

    fn is_store_like(&self) -> bool {
        self.kind == KIND_STORE
            || self.req_contact != 0
            || self.stock_limit.is_some()
            || self.allow_qty != 0
            || self.ship_amt.is_some()
            || self.ship_note.is_some()
            || self
                .custom_q
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty() && s.trim() != "[]")
            || self.opens_at.is_some()
            || self.allow_wl != 0
    }
}

fn read_sale_link_flags(
    conn: &Connection,
    link_id: &str,
    store_id: &str,
) -> Result<SaleLinkFlags, AppError> {
    conn.query_row(
        "SELECT stock_limit, sold_count, kind, require_contact, allow_quantity, shipping_amount, shipping_note, custom_questions, opens_at, allow_waitlist
         FROM pay_links WHERE id = ?1 AND store_id = ?2",
        params![link_id, store_id],
        |r| {
            Ok(SaleLinkFlags {
                stock_limit: r.get(0)?,
                sold_count: r.get(1)?,
                kind: r.get(2)?,
                req_contact: r.get(3)?,
                allow_qty: r.get(4)?,
                ship_amt: r.get(5)?,
                ship_note: r.get(6)?,
                custom_q: r.get(7)?,
                opens_at: r.get(8)?,
                allow_wl: r.get(9)?,
            })
        },
    )
    .map_err(AppError::from)
}

/// Atomically credit a settled Pay Page invoice's units into `pay_links.sold_count`
/// (across every item for multi-item cart invoices, or the single Pay Page for
/// direct `/pay/{slug}` checkouts) and insert an open fulfillment row into
/// `pay_link_fulfillments` whenever the order tracks fulfillment.
pub fn record_paid_sale_and_order(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    metadata_json: &str,
    now: i64,
) -> Result<PaidSaleOutcome, AppError> {
    let meta =
        serde_json::from_str::<serde_json::Value>(metadata_json).unwrap_or(serde_json::Value::Null);
    let mut oversold = false;
    let mut is_store_link = meta
        .get("pay_link_track_order")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    let line_items = get_invoice_line_items(conn, invoice_id)?;
    let fulfillment_link_id: Option<String>;

    if !line_items.is_empty() {
        if line_items.len() > 1 {
            is_store_link = true;
        }
        fulfillment_link_id = if line_items.len() == 1 {
            line_items[0].pay_link_id.clone()
        } else {
            None
        };
        for item in &line_items {
            let Some(ref lid) = item.pay_link_id else {
                continue;
            };
            let qty = i64::from(item.quantity);
            let changed = conn.execute(
                "UPDATE pay_links
                 SET sold_count = sold_count + ?1, updated_at = ?2
                 WHERE id = ?3 AND store_id = ?4",
                params![qty, now, lid, store_id],
            )?;
            if changed > 0 {
                let flags = read_sale_link_flags(conn, lid, store_id)?;
                if flags.is_oversold() {
                    oversold = true;
                }
                is_store_link = is_store_link || flags.is_store_like();
            }
        }
    } else {
        let link_id = meta
            .get("pay_link_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        fulfillment_link_id = link_id.map(str::to_string);

        if let Some(lid) = link_id {
            let qty = i64::from(parse_quantity_from_meta(&meta));
            let changed = conn.execute(
                "UPDATE pay_links
                 SET sold_count = sold_count + ?1, updated_at = ?2
                 WHERE id = ?3 AND store_id = ?4",
                params![qty, now, lid, store_id],
            )?;
            if changed > 0 {
                let flags = read_sale_link_flags(conn, lid, store_id)?;
                oversold = flags.is_oversold();
                is_store_link = is_store_link || flags.is_store_like();
            }
        }
    }

    // Also track any paid Pay Page invoice that collected a buyer contact (even if
    // the merchant deleted or edited the Pay Page mid-checkout) so no order is lost.
    let has_contact: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2)",
        params![invoice_id, store_id],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )?;
    let order_tracked = is_store_link || has_contact;
    if order_tracked {
        conn.execute(
            "INSERT INTO pay_link_fulfillments (invoice_id, store_id, pay_link_id, handled_at, created_at)
             VALUES (?1, ?2, ?3, NULL, ?4)
             ON CONFLICT(invoice_id) DO NOTHING",
            params![invoice_id, store_id, fulfillment_link_id.as_deref(), now],
        )?;
    }
    Ok(PaidSaleOutcome {
        oversold,
        order_tracked,
    })
}

/// Ensure an idempotent expression index exists for [`list_orders`] so reading
/// the newest 200 orders never performs a full historical join + in-memory temp
/// B-tree sort on 1 GB VPSs (no schema version bump).
pub fn ensure_orders_index(conn: &Connection) -> Result<(), rusqlite::Error> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'pay_link_fulfillments')",
        [],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )?;
    if has_table {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_pay_link_fulfillments_list_order
             ON pay_link_fulfillments(store_id, handled_at IS NOT NULL, created_at DESC, invoice_id);",
        )?;
    }
    Ok(())
}

/// Count unsettled/unprocessed Store item orders awaiting owner fulfillment.
pub fn count_open_orders(conn: &Connection, store_id: &str) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pay_link_fulfillments WHERE store_id = ?1 AND handled_at IS NULL",
        params![store_id],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// List Store item orders (unprocessed first, then processed newest first) with
/// decrypted buyer contacts, line items (for multi-item carts), and receipt
/// references for the signed-in owner.
pub fn list_orders(
    conn: &Connection,
    store_id: &str,
    limit: i64,
) -> Result<Vec<PayLinkOrder>, AppError> {
    let cap = limit.clamp(1, 500);
    let mut stmt = conn.prepare(
        "SELECT f.invoice_id, f.pay_link_id, f.handled_at, f.created_at,
                i.status, i.amount_sats, i.paid_sats, i.fiat_currency, i.fiat_amount,
                i.paid_at, i.metadata_json, i.note
         FROM pay_link_fulfillments f
         INNER JOIN invoices i ON i.id = f.invoice_id AND i.store_id = f.store_id
         WHERE f.store_id = ?1
         ORDER BY (f.handled_at IS NOT NULL), f.created_at DESC, f.invoice_id
         LIMIT ?2",
    )?;
    let mut rows = stmt
        .query_map(params![store_id, cap], |r| {
            let invoice_id: String = r.get(0)?;
            let pay_link_id: Option<String> = r.get(1)?;
            let handled_at: Option<i64> = r.get(2)?;
            let created_at: i64 = r.get(3)?;
            let status: String = r.get(4)?;
            let amount_sats: i64 = r.get(5)?;
            let paid_sats: i64 = r.get(6)?;
            let fiat_currency: Option<String> = r.get(7)?;
            let fiat_amount: Option<String> = r.get(8)?;
            let paid_at_ts: i64 = r.get::<_, Option<i64>>(9)?.unwrap_or(created_at);
            let meta_raw: String = r.get(10)?;
            let raw_note: Option<String> = r.get(11)?;

            let meta = serde_json::from_str::<serde_json::Value>(&meta_raw)
                .unwrap_or(serde_json::Value::Null);
            let pay_link_slug = meta
                .get("pay_link_slug")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let pay_link_title = meta
                .get("pay_link_title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Pay Page order")
                .to_string();
            let quantity = parse_quantity_from_meta(&meta);
            let shipping_display = format_metadata_shipping(&meta);
            let answers = parse_metadata_answers(&meta);
            let default_label = if quantity > 1 {
                format!("{pay_link_title} × {quantity}")
            } else {
                pay_link_title.clone()
            };
            let note = raw_note
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != &pay_link_title && s != &default_label);

            Ok(PayLinkOrder {
                invoice_id,
                pay_link_id,
                pay_link_slug,
                pay_link_title,
                quantity,
                items: Vec::new(),
                status,
                amount_sats,
                paid_sats,
                fiat_currency,
                fiat_amount,
                shipping_display,
                note,
                answers,
                receipt_ref: None,
                buyer_contact: None,
                paid_at: crate::util::to_rfc3339(paid_at_ts),
                handled_at: handled_at.map(crate::util::to_rfc3339),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let ids: Vec<String> = rows.iter().map(|r| r.invoice_id.clone()).collect();
    if !ids.is_empty() {
        let contacts = get_invoice_contacts_for_invoices(conn, store_id, &ids)?;
        let refs = crate::receipts::references_for_invoices(conn, &ids)?;
        let line_items = get_invoice_line_items_for_invoices(conn, store_id, &ids)?;
        for row in &mut rows {
            row.buyer_contact = contacts.get(&row.invoice_id).cloned();
            row.receipt_ref = refs.get(&row.invoice_id).cloned();
            if let Some(items) = line_items.get(&row.invoice_id) {
                row.items = items.clone();
            }
        }
    }
    Ok(rows)
}

/// Maximum rows exported in one `orders.csv` download (keeps peak memory small
/// on 1 GB RAM VPSs even for high-volume stores).
pub const MAX_ORDERS_CSV_ROWS: i64 = 10_000;

/// Lean line-item projection used by [`render_orders_csv`] (avoids loading
/// unused currency/amount columns or running `format_minor_display` under the
/// SQLite mutex).
pub struct OrdersCsvLineItem {
    pub title: String,
    pub slug: String,
    pub quantity: u32,
}

/// Raw order row loaded from SQLite for [`render_orders_csv`] so ChaCha20-Poly1305
/// buyer contact decryption, JSON parsing, and CSV formatting run outside the
/// single SQLite connection mutex (preventing stalls on 1 vCPU / 1 GB VPSs).
pub struct OrdersCsvRow {
    pub invoice_id: String,
    pub handled_at: Option<i64>,
    pub status: String,
    pub amount_sats: i64,
    pub paid_sats: i64,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub paid_at_ts: i64,
    pub meta_raw: String,
    pub raw_note: Option<String>,
    pub contact_enc: Option<String>,
    pub receipt_id: Option<String>,
    pub line_items: Vec<OrdersCsvLineItem>,
}

/// Load raw One-page store fulfillment rows from SQLite (pure DB reads, zero
/// decryption or CSV formatting) for [`render_orders_csv`].
///
/// Uses a dedicated `WHERE f.store_id = ?1 AND f.handled_at IS NULL` query when
/// `open_only` is true so SQLite seeks `idx_pay_link_fulfillments_store_open`
/// directly instead of scanning processed history, and batch-loads cart line
/// items in 500-invoice chunks via `json_each` (zero N+1 queries).
pub fn load_orders_csv_rows(
    conn: &Connection,
    store_id: &str,
    open_only: bool,
) -> Result<Vec<OrdersCsvRow>, AppError> {
    let sql = if open_only {
        "SELECT f.invoice_id, f.handled_at, f.created_at,
                i.status, i.amount_sats, i.paid_sats, i.fiat_currency, i.fiat_amount,
                i.paid_at, i.metadata_json, i.note,
                ic.contact_enc,
                r.id
         FROM pay_link_fulfillments f
         INNER JOIN invoices i ON i.id = f.invoice_id AND i.store_id = f.store_id
         LEFT JOIN invoice_contacts ic ON ic.invoice_id = f.invoice_id AND ic.store_id = f.store_id
         LEFT JOIN buyer_receipts r ON r.invoice_id = f.invoice_id AND r.revoked_at IS NULL
         WHERE f.store_id = ?1
           AND f.handled_at IS NULL
         ORDER BY f.created_at DESC, f.invoice_id
         LIMIT ?2"
    } else {
        "SELECT f.invoice_id, f.handled_at, f.created_at,
                i.status, i.amount_sats, i.paid_sats, i.fiat_currency, i.fiat_amount,
                i.paid_at, i.metadata_json, i.note,
                ic.contact_enc,
                r.id
         FROM pay_link_fulfillments f
         INNER JOIN invoices i ON i.id = f.invoice_id AND i.store_id = f.store_id
         LEFT JOIN invoice_contacts ic ON ic.invoice_id = f.invoice_id AND ic.store_id = f.store_id
         LEFT JOIN buyer_receipts r ON r.invoice_id = f.invoice_id AND r.revoked_at IS NULL
         WHERE f.store_id = ?1
         ORDER BY (f.handled_at IS NOT NULL), f.created_at DESC, f.invoice_id
         LIMIT ?2"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt
        .query_map(params![store_id, MAX_ORDERS_CSV_ROWS], |r| {
            let created_at: i64 = r.get(2)?;
            let paid_at_ts: i64 = r.get::<_, Option<i64>>(8)?.unwrap_or(created_at);
            Ok(OrdersCsvRow {
                invoice_id: r.get(0)?,
                handled_at: r.get(1)?,
                status: r.get(3)?,
                amount_sats: r.get(4)?,
                paid_sats: r.get(5)?,
                fiat_currency: r.get(6)?,
                fiat_amount: r.get(7)?,
                paid_at_ts,
                meta_raw: r.get(9)?,
                raw_note: r.get(10)?,
                contact_enc: r.get(11)?,
                receipt_id: r.get(12)?,
                line_items: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let cart_indices: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(idx, row)| {
            let is_cart = serde_json::from_str::<serde_json::Value>(&row.meta_raw)
                .ok()
                .and_then(|v| v.get("pay_link_cart").and_then(|b| b.as_bool()))
                == Some(true);
            is_cart.then_some(idx)
        })
        .collect();
    if !cart_indices.is_empty() {
        let has_line_items: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM invoice_line_items WHERE store_id = ?1)",
            params![store_id],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )?;
        if has_line_items {
            let mut row_by_id: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(cart_indices.len());
            for &idx in &cart_indices {
                row_by_id.insert(rows[idx].invoice_id.clone(), idx);
            }
            let mut item_stmt = conn.prepare(
                "SELECT invoice_id, title_snapshot, pay_link_slug, quantity
                 FROM invoice_line_items
                 WHERE store_id = ?1
                   AND invoice_id IN (SELECT value FROM json_each(?2))
                 ORDER BY invoice_id ASC, position ASC, id ASC",
            )?;
            for chunk in cart_indices.chunks(500) {
                let ids: Vec<&str> = chunk
                    .iter()
                    .map(|&idx| rows[idx].invoice_id.as_str())
                    .collect();
                let ids_json = serde_json::to_string(&ids)
                    .map_err(|e| AppError::Internal(format!("serialize cart ids: {e}")))?;
                let mut qrows = item_stmt.query(params![store_id, ids_json])?;
                while let Some(r) = qrows.next()? {
                    let inv_id: String = r.get(0)?;
                    let title: String = r.get(1)?;
                    let slug: String = r.get(2)?;
                    let raw_qty: i64 = r.get(3)?;
                    let quantity = u32::try_from(raw_qty)
                        .unwrap_or(1)
                        .clamp(1, MAX_QUANTITY_HARD_CAP);
                    if let Some(&idx) = row_by_id.get(&inv_id) {
                        rows[idx].line_items.push(OrdersCsvLineItem {
                            title,
                            slug,
                            quantity,
                        });
                    }
                }
            }
        }
    }
    Ok(rows)
}

/// Pure-CPU renderer for [`OrdersCsvRow`]s (decrypts buyer contacts, parses
/// metadata, and formats UTF-8 CSV with Excel BOM and formula neutralization).
/// Safe to execute on `spawn_blocking` outside the SQLite connection mutex.
pub fn render_orders_csv(store_id: &str, rows: &[OrdersCsvRow]) -> String {
    use crate::routes::invoices::push_csv_cell;
    use std::fmt::Write as _;

    let mut out = String::from(
        "\u{feff}receipt_ref,fulfillment_status,paid_at,processed_at,item_title,item_slug,quantity,payment_status,paid_sats,expected_sats,fiat_currency,fiat_amount,buyer_email,buyer_contact_handle,note,invoice_id,shipping_amount,answers\r\n",
    );
    for row in rows {
        let meta = serde_json::from_str::<serde_json::Value>(&row.meta_raw)
            .unwrap_or(serde_json::Value::Null);
        let meta_slug = meta
            .get("pay_link_slug")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let meta_title = meta
            .get("pay_link_title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Pay Page order");
        let meta_qty = parse_quantity_from_meta(&meta);
        let shipping_cell = format_metadata_shipping(&meta).unwrap_or_default();
        let answers_cell = format_answers_for_csv(&parse_metadata_answers(&meta));
        let default_label = if meta_qty > 1 {
            format!("{meta_title} × {meta_qty}")
        } else {
            meta_title.to_string()
        };

        let (csv_title, csv_slug, csv_qty): (String, String, u32) = if row.line_items.len() > 1 {
            let full_title = row
                .line_items
                .iter()
                .map(|it| format!("{} × {}", it.title, it.quantity))
                .collect::<Vec<_>>()
                .join("; ");
            let slugs = row
                .line_items
                .iter()
                .map(|it| it.slug.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let total_units = row
                .line_items
                .iter()
                .fold(0u32, |acc, it| acc.saturating_add(it.quantity));
            (full_title, slugs, total_units)
        } else if let Some(only) = row.line_items.first() {
            (only.title.clone(), only.slug.clone(), only.quantity)
        } else {
            (meta_title.to_string(), meta_slug.to_string(), meta_qty)
        };

        let note = row
            .raw_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != meta_title && *s != default_label)
            .unwrap_or("");
        let contact = row
            .contact_enc
            .as_deref()
            .and_then(|enc| decrypt_contact(store_id, &row.invoice_id, enc));
        let receipt_ref = row
            .receipt_id
            .as_deref()
            .map(crate::receipts::format_reference)
            .unwrap_or_default();
        let paid_at_str = crate::util::to_rfc3339(row.paid_at_ts);
        let processed_at_str = row
            .handled_at
            .map(crate::util::to_rfc3339)
            .unwrap_or_default();
        let fulfillment_status = if row.handled_at.is_some() {
            "processed"
        } else {
            "open"
        };

        push_csv_cell(&mut out, &receipt_ref);
        out.push(',');
        push_csv_cell(&mut out, fulfillment_status);
        out.push(',');
        push_csv_cell(&mut out, &paid_at_str);
        out.push(',');
        push_csv_cell(&mut out, &processed_at_str);
        out.push(',');
        push_csv_cell(&mut out, &csv_title);
        out.push(',');
        push_csv_cell(&mut out, &csv_slug);
        out.push(',');
        let _ = write!(&mut out, "{csv_qty},");
        push_csv_cell(&mut out, &row.status);
        let _ = write!(&mut out, ",{},{},", row.paid_sats, row.amount_sats);
        push_csv_cell(&mut out, row.fiat_currency.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, row.fiat_amount.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(
            &mut out,
            contact
                .as_ref()
                .and_then(|c| c.email.as_deref())
                .unwrap_or(""),
        );
        out.push(',');
        push_csv_cell(
            &mut out,
            contact
                .as_ref()
                .and_then(|c| c.handle.as_deref())
                .unwrap_or(""),
        );
        out.push(',');
        push_csv_cell(&mut out, note);
        out.push(',');
        push_csv_cell(&mut out, &row.invoice_id);
        out.push(',');
        push_csv_cell(&mut out, &shipping_cell);
        out.push(',');
        push_csv_cell(&mut out, &answers_cell);
        out.push_str("\r\n");
    }
    out
}

/// Render One-page store fulfillment orders as a UTF-8 CSV (with BOM for Excel)
/// containing receipt references, fulfillment status, item details, amounts,
/// decrypted buyer email/handle, notes, flat shipping, and custom answers.
///
/// When `open_only` is true, only unprocessed orders (`handled_at IS NULL`) are
/// exported so owners can send a clean fulfillment batch straight to shipping or
/// delivery tools without filtering out already-processed orders.
pub fn export_orders_csv(
    conn: &Connection,
    store_id: &str,
    open_only: bool,
) -> Result<String, AppError> {
    let rows = load_orders_csv_rows(conn, store_id, open_only)?;
    Ok(render_orders_csv(store_id, &rows))
}

/// Mark a Store item order processed (`handled = true`) or reopen it (`handled = false`).
pub fn set_order_handled(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    handled: bool,
    now: i64,
) -> Result<bool, AppError> {
    let val = handled.then_some(now);
    let changed = conn.execute(
        "UPDATE pay_link_fulfillments
         SET handled_at = ?1
         WHERE invoice_id = ?2 AND store_id = ?3",
        params![val, invoice_id, store_id],
    )?;
    Ok(changed > 0)
}
