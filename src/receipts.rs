//! Unguessable buyer receipt links (`/r/{token}`) for paid invoices.
//!
//! Gives every buyer a clean, printable payment receipt after paying — with no
//! buyer account, password, or email required — and establishes a permanent,
//! revocable capability URL that grows additively across 1.x (v1.1 quantity,
//! v1.2 digital downloads & license codes, v1.3 micro-store shipping status).
//!
//! Security & privacy invariants:
//! * Tokens are 256-bit OS-random (`rcpt_` + 64 lowercase hex chars).
//! * Lookups reject malformed tokens before touching SQLite and match only
//!   `SHA-256(token)` on non-revoked rows whose invoice is `paid` or `overpaid`.
//! * Tokens are stored encrypted at rest (`SecretBox`, AAD bound to
//!   `buyer_receipt:<invoice_id>`) so reloading `/i/{id}` after payment shows
//!   the same link; plaintext tokens are never logged.
//! * The rendered receipt never includes customer names, Ark addresses,
//!   Lightning invoices, or internal store settings, and uses zero inline JS
//!   or external assets so EBP's strict CSP holds.

use rusqlite::{params, Connection, OptionalExtension};
use zeroize::Zeroizing;

use crate::auth::hash_secret;
use crate::error::AppError;
use crate::models::{Invoice, InvoiceStatus};
use crate::util::{new_id, now_unix, random_hex, to_rfc3339};

/// Prefix of every buyer receipt capability token.
pub const TOKEN_PREFIX: &str = "rcpt_";
const TOKEN_RANDOM_BYTES: usize = 32;

/// True when `status` represents a completed payment eligible for a receipt.
pub fn is_paid_status(status: InvoiceStatus) -> bool {
    matches!(status, InvoiceStatus::Paid | InvoiceStatus::Overpaid)
}

/// Fast syntactic check (`rcpt_` + 64 lowercase hex chars) run before hashing
/// or hitting SQLite so junk traffic cannot churn the database.
pub fn looks_like_token(token: &str) -> bool {
    token.strip_prefix(TOKEN_PREFIX).is_some_and(|rest| {
        rest.len() == TOKEN_RANDOM_BYTES * 2
            && rest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Relative URL path for a valid buyer receipt token.
pub fn receipt_path(token: &str) -> String {
    format!("/r/{token}")
}

fn receipt_aad(invoice_id: &str) -> String {
    format!("buyer_receipt:{invoice_id}")
}

/// Return the existing active receipt token for a paid invoice, or mint one
/// atomically if none exists yet.
///
/// * Unpaid invoices (`pending`, `underpaid`, `expired`, `cancelled`) return
///   `Ok(None)` and never create a row.
/// * Revoked receipts return `Ok(None)` and are never silently re-minted.
/// * Concurrent first-time callers race safely via `INSERT OR IGNORE` on the
///   `UNIQUE(invoice_id)` constraint and converge on the same token.
pub fn get_or_create_for_paid(
    conn: &Connection,
    inv: &Invoice,
) -> Result<Option<String>, AppError> {
    if !is_paid_status(inv.status) {
        return Ok(None);
    }
    let aad = receipt_aad(&inv.id);
    if let Some((token_enc, revoked_at)) = load_row(conn, &inv.id)? {
        if revoked_at.is_some() {
            return Ok(None);
        }
        let plain = Zeroizing::new(crate::secrets::get().decrypt(&token_enc, &aad)?);
        return Ok(Some(plain.to_string()));
    }

    let token = Zeroizing::new(format!("{TOKEN_PREFIX}{}", random_hex(TOKEN_RANDOM_BYTES)));
    let token_hash = hash_secret(&token);
    let token_enc = crate::secrets::get().encrypt(&token, &aad)?;
    let now = now_unix();
    let changed = conn.execute(
        "INSERT OR IGNORE INTO buyer_receipts
            (id, invoice_id, token_hash, token_enc, revoked_at, created_at)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
        params![new_id("br"), inv.id, token_hash, token_enc, now],
    )?;
    if changed > 0 {
        return Ok(Some(token.to_string()));
    }

    // Another request won the race to mint the receipt; read back its row.
    if let Some((winner_enc, revoked_at)) = load_row(conn, &inv.id)? {
        if revoked_at.is_some() {
            return Ok(None);
        }
        let plain = Zeroizing::new(crate::secrets::get().decrypt(&winner_enc, &aad)?);
        return Ok(Some(plain.to_string()));
    }
    Ok(None)
}

fn load_row(
    conn: &Connection,
    invoice_id: &str,
) -> Result<Option<(String, Option<i64>)>, AppError> {
    conn.query_row(
        "SELECT token_enc, revoked_at FROM buyer_receipts WHERE invoice_id = ?1",
        params![invoice_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(Into::into)
}

/// Revoke an invoice's buyer receipt link (owner control; also used by v1.2
/// digital-download revocation). Returns `true` if an active receipt was
/// revoked.
pub fn revoke_for_invoice(conn: &Connection, invoice_id: &str, now: i64) -> Result<bool, AppError> {
    let changed = conn.execute(
        "UPDATE buyer_receipts SET revoked_at = ?1 WHERE invoice_id = ?2 AND revoked_at IS NULL",
        params![now, invoice_id],
    )?;
    Ok(changed > 0)
}

/// Buyer-safe projection rendered at `GET /r/{token}`. Deliberately omits
/// customer PII (`customer_name`), payment addresses (`ark_address`, `bolt11`),
/// and internal store data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuyerReceiptView {
    pub invoice_id: String,
    /// Non-capability reference shown on the receipt page (human invoice
    /// number for manual invoices, or a short receipt-row reference — never
    /// the raw `invoice_id`, which grants access to `/i/{id}/json`).
    pub reference: String,
    pub store_name: String,
    pub status: InvoiceStatus,
    pub amount_sats: i64,
    pub paid_sats: i64,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub paid_at: Option<i64>,
    pub created_at: i64,
    /// Public item/page label or non-PII description, if any.
    pub item_label: Option<String>,
    /// True for Pay Page Store orders (tracks fulfillment / buyer contact) so
    /// the receipt confirms the seller was notified to fulfill the order.
    pub is_store_order: bool,
    /// True when buyer contact info was collected on this invoice (boolean only —
    /// never exposes PII on shareable receipts).
    pub has_contact: bool,
    /// True when this invoice came from a public Pay Page / One-page store.
    pub is_pay_link: bool,
    /// Itemized line items for multi-item cart receipts (empty on single-item
    /// or non-cart invoices). Contains only merchant-authored item titles and prices.
    pub line_items: Vec<crate::pay_links::StoredLineItem>,
    /// Formatted flat shipping charge included in the total (e.g. `"USD 5.00"`), if any.
    pub shipping_display: Option<String>,
}

/// Non-capability human reference printed on buyer receipts (`RCPT-XXXXXXXX`)
/// and surfaced to the merchant in the admin invoice API so support inquiries
/// can match a buyer's receipt without exposing the raw `invoice_id` or
/// capability token.
pub fn format_reference(receipt_id: &str) -> String {
    let short: String = receipt_id
        .strip_prefix("br_")
        .unwrap_or(receipt_id)
        .chars()
        .take(8)
        .collect::<String>()
        .to_ascii_uppercase();
    format!("RCPT-{short}")
}

/// Look up the active buyer receipt reference (`RCPT-XXXXXXXX`) for one invoice.
pub fn reference_for_invoice(
    conn: &Connection,
    invoice_id: &str,
) -> Result<Option<String>, AppError> {
    let receipt_id: Option<String> = conn
        .query_row(
            "SELECT id FROM buyer_receipts WHERE invoice_id = ?1 AND revoked_at IS NULL",
            params![invoice_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(receipt_id.map(|id| format_reference(&id)))
}

/// Batch-fetch active buyer receipt references (`invoice_id -> RCPT-XXXXXXXX`)
/// for a list of invoices using a single static prepared statement.
pub fn references_for_invoices(
    conn: &Connection,
    invoice_ids: &[String],
) -> Result<std::collections::HashMap<String, String>, AppError> {
    let mut out = std::collections::HashMap::new();
    if invoice_ids.is_empty() {
        return Ok(out);
    }
    let mut stmt =
        conn.prepare("SELECT id FROM buyer_receipts WHERE invoice_id = ?1 AND revoked_at IS NULL")?;
    for inv_id in invoice_ids {
        if let Some(receipt_id) = stmt
            .query_row(params![inv_id], |r| r.get::<_, String>(0))
            .optional()?
        {
            out.insert(inv_id.clone(), format_reference(&receipt_id));
        }
    }
    Ok(out)
}

/// Look up an active, paid buyer receipt by its capability token.
pub fn lookup_by_token(
    conn: &Connection,
    token: &str,
) -> Result<Option<BuyerReceiptView>, AppError> {
    if !looks_like_token(token) {
        return Ok(None);
    }
    let token_hash = hash_secret(token);
    let row = conn
        .query_row(
            "SELECT r.id, i.id, i.invoice_number, s.name, i.status, i.amount_sats, i.paid_sats,
                    i.fiat_currency, i.fiat_amount, i.paid_at, i.created_at,
                    i.source, i.note, i.metadata_json,
                    (EXISTS(SELECT 1 FROM pay_link_fulfillments WHERE invoice_id = i.id)
                     OR EXISTS(SELECT 1 FROM invoice_contacts WHERE invoice_id = i.id)),
                    EXISTS(SELECT 1 FROM invoice_contacts WHERE invoice_id = i.id)
             FROM buyer_receipts r
             JOIN invoices i ON i.id = r.invoice_id
             JOIN stores s ON s.id = i.store_id
             WHERE r.token_hash = ?1
               AND r.revoked_at IS NULL
               AND i.status IN ('paid', 'overpaid')",
            params![token_hash],
            |r| {
                let status_str: String = r.get(4)?;
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    status_str,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, String>(13)?,
                    r.get::<_, i64>(14)? != 0,
                    r.get::<_, i64>(15)? != 0,
                ))
            },
        )
        .optional()?;

    let Some((
        receipt_id,
        invoice_id,
        invoice_number,
        store_name,
        status_str,
        amount_sats,
        paid_sats,
        fiat_currency,
        fiat_amount,
        paid_at,
        created_at,
        source,
        note,
        metadata_json,
        has_store_order_rows,
        db_has_contact,
    )) = row
    else {
        return Ok(None);
    };

    let status = status_str
        .parse::<InvoiceStatus>()
        .unwrap_or(InvoiceStatus::Paid);
    if !is_paid_status(status) {
        return Ok(None);
    }

    let parsed_meta = serde_json::from_str::<serde_json::Value>(&metadata_json).ok();
    let pay_link_title = parsed_meta.as_ref().and_then(|m| {
        m.get("pay_link_title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });
    let pay_link_track_order = parsed_meta
        .as_ref()
        .and_then(|m| m.get("pay_link_track_order").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    let pay_link_had_contact = parsed_meta
        .as_ref()
        .and_then(|m| m.get("pay_link_had_contact").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    let is_pay_link = source == "pay_link";
    let is_store_order = is_pay_link && (pay_link_track_order || has_store_order_rows);
    let has_contact = db_has_contact || pay_link_had_contact;
    let pay_link_qty = crate::pay_links::parse_metadata_quantity(&metadata_json);
    let clean_note = note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Never display buyer-entered Pay Page notes on permanent shareable receipts
    // (they can contain PII); keep merchant-authored Pay Page titles and manual
    // invoice descriptions.
    let item_label = match source.as_str() {
        "pay_link" => pay_link_title.map(|t| {
            if pay_link_qty > 1 {
                format!("{t} × {pay_link_qty}")
            } else {
                t
            }
        }),
        "manual" => clean_note,
        _ => None,
    };

    // Never print raw `invoice_id` on buyer receipts: `/i/{id}/json` exposes
    // the shop's `return_url` (e.g. WooCommerce order-received key).
    let reference = match (
        source.as_str(),
        invoice_number
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        ("manual", Some(num)) => num.to_string(),
        _ => format_reference(&receipt_id),
    };

    let line_items = if is_pay_link {
        crate::pay_links::get_invoice_line_items(conn, &invoice_id)?
    } else {
        Vec::new()
    };
    let shipping_display = if is_pay_link {
        parsed_meta
            .as_ref()
            .and_then(crate::pay_links::format_metadata_shipping)
    } else {
        None
    };

    Ok(Some(BuyerReceiptView {
        invoice_id,
        reference,
        store_name,
        status,
        amount_sats,
        paid_sats,
        fiat_currency,
        fiat_amount,
        paid_at,
        created_at,
        item_label,
        is_store_order,
        has_contact,
        is_pay_link,
        line_items,
        shipping_display,
    }))
}

use crate::display::{escape_html, format_sats};

fn format_human_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.format("%b %-d, %Y · %H:%M UTC").to_string())
        .unwrap_or_else(|| to_rfc3339(ts))
}

fn amount_label(v: &BuyerReceiptView) -> String {
    let sats = format_sats(v.amount_sats);
    match (v.fiat_currency.as_deref(), v.fiat_amount.as_deref()) {
        (Some(cur), Some(amt)) if !cur.is_empty() && !amt.is_empty() => {
            format!("{cur} {amt} ({sats})")
        }
        _ => sats,
    }
}

/// Self-contained, zero-JavaScript, CSP-safe printable buyer receipt HTML.
/// Reuses `/assets/invoice-print.css` and loads zero external assets.
pub fn render_receipt_html(
    v: &BuyerReceiptView,
    test_mode: bool,
    logo_url: Option<&str>,
) -> String {
    render_receipt_html_with_store_link(v, test_mode, logo_url, v.is_pay_link)
}

/// Like [`render_receipt_html`], allowing the caller to suppress the
/// `"← Back to store"` link when Pay Pages are disabled or `/pay` has no
/// visible public items.
pub fn render_receipt_html_with_store_link(
    v: &BuyerReceiptView,
    test_mode: bool,
    logo_url: Option<&str>,
    show_store_link: bool,
) -> String {
    let safe_store = escape_html(&v.store_name);
    let safe_ref = escape_html(&v.reference);
    let safe_amt = escape_html(&amount_label(v));
    let logo_html = match logo_url.filter(|u| u.starts_with("/brand/logo")) {
        Some(u) => format!("<img class=\"logo\" src=\"{}\" alt=\"\">", escape_html(u)),
        None => "<span class=\"dot\" aria-hidden=\"true\"></span>".to_string(),
    };
    let test_html = if test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>"
    } else {
        ""
    };
    let status_text = match v.status {
        InvoiceStatus::Overpaid => "✓ Paid (overpaid)",
        _ => "✓ Paid in full",
    };
    let item_row = if v.line_items.len() > 1 {
        let mut buf =
            String::from("<div class=\"rcpt-items\"><div class=\"rcpt-items-hd\">Items</div>");
        for it in &v.line_items {
            let safe_title = escape_html(&it.title);
            let safe_line = escape_html(&it.line_total_display);
            buf.push_str(&format!(
                "<div class=\"rcpt-item-row\"><span>{safe_title} × {}</span><strong>{safe_line}</strong></div>",
                it.quantity
            ));
        }
        buf.push_str("</div>");
        buf
    } else {
        match v.item_label.as_deref().filter(|s| !s.is_empty()) {
            Some(lbl) => format!(
                "<div class=\"row\"><span>For</span><strong>{}</strong></div>",
                escape_html(lbl)
            ),
            None => String::new(),
        }
    };
    let shipping_row = match v.shipping_display.as_deref().filter(|s| !s.is_empty()) {
        Some(ship) => {
            let lbl = if v.line_items.len() <= 1 {
                "Flat shipping (included)"
            } else {
                "Flat shipping"
            };
            format!(
                "<div class=\"row\"><span>{lbl}</span><strong>{}</strong></div>",
                escape_html(ship)
            )
        }
        None => String::new(),
    };
    let paid_ts = v.paid_at.unwrap_or(v.created_at);
    let paid_label = escape_html(&format_human_ts(paid_ts));
    let amt_heading = if v.status == InvoiceStatus::Overpaid {
        "Invoice amount"
    } else {
        "Amount paid"
    };
    let contact_note = if v.is_store_order && v.has_contact {
        " They'll reach out using the contact info you provided."
    } else {
        ""
    };
    let ok_msg = match (v.status, v.is_store_order) {
        (InvoiceStatus::Overpaid, true) => format!(
            "<strong>Order received (overpaid).</strong> The seller has been notified to fulfill your order.{contact_note} Keep your reference above — and please contact the store about the extra amount you sent."
        ),
        (InvoiceStatus::Overpaid, false) => {
            "<strong>Payment complete (overpaid).</strong> If you sent extra by mistake, please contact the store with your reference above.".to_string()
        }
        (_, true) => format!(
            "<strong>Order received.</strong> The seller has been notified to fulfill your order.{contact_note} Save this receipt and keep your reference above in case you need to contact the store."
        ),
        (_, false) => "<strong>Payment complete.</strong> Thank you!".to_string(),
    };
    let noprint_back = if show_store_link {
        "<br><a class=\"noprint-back\" href=\"/pay\">← Back to store</a>"
    } else {
        ""
    };
    let overpaid_row = if v.status == InvoiceStatus::Overpaid {
        format!(
            "<div class=\"row\"><span>Amount received</span><strong>{}</strong></div>",
            escape_html(&format_sats(v.paid_sats))
        )
    } else {
        String::new()
    };

    let print_css_v = crate::routes::page_assets::invoice_print_css_etag_hex();
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>Payment receipt — {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/invoice-print.css?v={print_css_v}\">\n\
</head>\n\
<body>\n\
<main>\n\
<div class=\"noprint\">Save, screenshot, or bookmark this page, or use your browser's <strong>Print</strong> menu (Ctrl+P / Cmd+P, or Share → Print on a phone) to <strong>Save as PDF</strong>.{noprint_back}</div>\n\
{test_html}\n\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo_html}<div><h1>{safe_store}</h1><div class=\"sub\">Payment receipt</div></div></div><span class=\"pill ok\">{status_text}</span></header>\n\
<div class=\"amt-card paid\"><div class=\"amt-lbl\">{amt_heading}</div><div class=\"amt\">{safe_amt}</div></div>\n\
<div class=\"details\">\n\
<div class=\"row\"><span>Reference</span><strong>{safe_ref}</strong></div>\n\
{item_row}\n\
{shipping_row}\n\
<div class=\"row\"><span>Paid on</span><strong>{paid_label}</strong></div>\n\
{overpaid_row}\n\
</div>\n\
<section class=\"box okbox\">{ok_msg}</section>\n\
<footer><span>Bitcoin payments cannot be reversed.</span><span>Generated by Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
</body>\n\
</html>"
    )
}

/// Friendly, self-contained buyer-facing page shown when a `/r/{token}` link
/// is malformed, unknown, revoked, or belongs to an invoice that is not paid.
/// Deliberately identical for every unavailable case so it never reveals
/// whether a receipt exists, and carries zero user data, scripts, or external
/// assets.
pub fn render_receipt_unavailable_html() -> String {
    let print_css_v = crate::routes::page_assets::invoice_print_css_etag_hex();
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>Receipt not available</title>\n\
<link rel=\"stylesheet\" href=\"/assets/invoice-print.css?v={print_css_v}\">\n\
</head>\n\
<body>\n\
<main>\n\
<article class=\"sheet\">\n\
<header><div class=\"brand\"><span class=\"dot\" aria-hidden=\"true\"></span><div><h1>Receipt not available</h1><div class=\"sub\">Easy Bitcoin Payments</div></div></div></header>\n\
<section class=\"box\"><strong>This receipt link isn't available.</strong><br>It may be incomplete, or the store may have turned it off. If you paid, ask the store for a copy and share your payment reference.</section>\n\
<footer><span>Bitcoin payments cannot be reversed.</span><span>Generated by Easy Bitcoin Payments</span></footer>\n\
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
    use crate::invoice::{insert, NewInvoice};
    use crate::store;

    fn sample_invoice(store_id: &str, id: &str, metadata_json: &str) -> NewInvoice {
        NewInvoice {
            id: id.into(),
            store_id: store_id.into(),
            order_id: Some("wc-42".into()),
            amount_sats: 25_000,
            fiat_currency: Some("USD".into()),
            fiat_amount: Some("25.00".into()),
            rate: Some("100000.00".into()),
            rate_source: Some("test".into()),
            rate_locked_at: Some(1_700_000_000),
            ark_address: format!("tark1qsecretaddress{id}"),
            expires_at: 1_700_001_200,
            confs_required: 1,
            metadata_json: metadata_json.into(),
        }
    }

    #[test]
    fn token_syntax_validation_rejects_malformed_inputs() {
        let good = format!("{TOKEN_PREFIX}{}", "a1".repeat(32));
        assert!(looks_like_token(&good));
        for bad in [
            "",
            "rcpt_",
            "rcpt_1234",
            &format!("rcpt_{}", "A1".repeat(32)),
            &format!("rcpt_{}", "g1".repeat(32)),
            &format!("inv_{}", "a1".repeat(32)),
            &format!("rcpt_{}0", "a1".repeat(32)),
            "../admin",
        ] {
            assert!(!looks_like_token(bad), "{bad:?} must be rejected");
        }
    }

    #[tokio::test]
    async fn receipt_lifecycle_paid_idempotent_revoked_and_no_pii() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Coffee <Roasters>", None)?;
            let new_inv = sample_invoice(
                &s.id,
                "inv_rcpt1",
                r#"{"pay_link_title":"Buy me a coffee"}"#,
            );
            insert(conn, &new_inv)?;
            conn.execute(
                "UPDATE invoices SET source = 'pay_link', note = 'Extra shot', customer_name = 'Secret Buyer' WHERE id = 'inv_rcpt1'",
                [],
            )?;

            // Pending invoice never gets a receipt.
            let pending = crate::invoice::get(conn, &s.id, "inv_rcpt1")?.unwrap();
            assert!(get_or_create_for_paid(conn, &pending)?.is_none());

            // Mark paid -> mints a 256-bit token once and returns the exact same one on repeat calls.
            conn.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 25000, paid_at = 1700000100 WHERE id = 'inv_rcpt1'",
                [],
            )?;
            let paid = crate::invoice::get(conn, &s.id, "inv_rcpt1")?.unwrap();
            let t1 = get_or_create_for_paid(conn, &paid)?.expect("paid invoice gets a receipt");
            assert!(looks_like_token(&t1));
            let t2 = get_or_create_for_paid(conn, &paid)?.expect("idempotent second call");
            assert_eq!(t1, t2);

            // Raw plaintext token is NOT stored in the database.
            let stored_enc: String = conn.query_row(
                "SELECT token_enc FROM buyer_receipts WHERE invoice_id = 'inv_rcpt1'",
                [],
                |r| r.get(0),
            )?;
            assert!(stored_enc.starts_with(crate::secrets::PREFIX));
            assert!(!stored_enc.contains(&t1));

            // Lookup works and HTML renders safely with zero PII / zero addresses /
            // no raw invoice_id capability and no buyer-entered Pay Link note.
            let view = lookup_by_token(conn, &t1)?.expect("token resolves");
            assert_eq!(view.store_name, "Coffee <Roasters>");
            assert_eq!(view.item_label.as_deref(), Some("Buy me a coffee"));
            assert!(view.reference.starts_with("RCPT-"));
            let html = render_receipt_html(&view, true, Some("/brand/logo?v=1"));
            assert!(html.contains("Coffee &lt;Roasters&gt;"));
            assert!(html.contains("Buy me a coffee"));
            assert!(html.contains(&view.reference));
            assert!(html.contains("USD 25.00 (25,000 sats)"));
            assert!(html.contains("TEST MODE: play money"));
            assert!(html.contains("/assets/invoice-print.css"));
            assert!(!html.contains("inv_rcpt1"), "must never leak raw invoice_id");
            assert!(
                !html.contains("Extra shot"),
                "must never publish buyer-entered Pay Link note on permanent receipt"
            );
            assert!(!html.contains("Secret Buyer"), "must never leak customer_name");
            assert!(!html.contains("tark1qsecretaddress"), "must never leak ark_address");
            assert!(!html.to_ascii_lowercase().contains("<script"));

            // Revocation immediately invalidates lookup and prevents re-minting.
            assert!(revoke_for_invoice(conn, "inv_rcpt1", 1_700_000_200)?);
            assert!(!revoke_for_invoice(conn, "inv_rcpt1", 1_700_000_201)?);
            assert!(lookup_by_token(conn, &t1)?.is_none());
            assert!(get_or_create_for_paid(conn, &paid)?.is_none());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn receipt_unavailable_html_is_safe_static_and_does_not_echo_input() {
        let html = render_receipt_unavailable_html();
        assert!(html.contains("Receipt not available"));
        assert!(html.contains("This receipt link isn't available."));
        assert!(html.contains("/assets/invoice-print.css"));
        assert!(!html.contains("okbox"));
        assert!(!html.to_ascii_lowercase().contains("<script"));
        assert!(!html.contains("http"));
        assert!(!html.contains("Private Buyer"));
        assert_eq!(html, render_receipt_unavailable_html());
    }

    #[test]
    fn fuzz_receipt_token_and_html_escaping() {
        use crate::fuzz::{cases, Rng};

        let xss_seeds: &[&[u8]] = &[
            b"<script>alert(1)</script>",
            b"\"><img src=x onerror=alert(1)>",
            b"/brand/logo?v=\" onerror=\"alert(1)",
            b"javascript:alert(1)",
        ];
        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0x7EC1_9701, case);
            let raw_tok = String::from_utf8_lossy(&rng.bytes(80)).into_owned();
            if looks_like_token(&raw_tok) {
                assert_eq!(raw_tok.len(), TOKEN_PREFIX.len() + TOKEN_RANDOM_BYTES * 2);
            }
            let mut pick = || {
                if rng.below(2) == 0 {
                    let s = xss_seeds[rng.below(xss_seeds.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(s)).into_owned()
                } else {
                    String::from_utf8_lossy(&rng.bytes(80)).into_owned()
                }
            };
            let invoice_id = pick();
            let store_name = pick();
            let item_label = Some(pick());
            let logo = pick();
            drop(pick);
            let v = BuyerReceiptView {
                reference: invoice_id.clone(),
                invoice_id,
                store_name,
                status: if rng.below(2) == 0 {
                    InvoiceStatus::Paid
                } else {
                    InvoiceStatus::Overpaid
                },
                amount_sats: 10_000,
                paid_sats: 10_500,
                fiat_currency: Some("USD".into()),
                fiat_amount: Some("10.00".into()),
                paid_at: Some(1_700_000_000),
                created_at: 1_700_000_000,
                item_label,
                is_store_order: rng.below(2) == 0,
                has_contact: rng.below(2) == 0,
                is_pay_link: rng.below(2) == 0,
                line_items: Vec::new(),
                shipping_display: None,
            };
            let html = render_receipt_html(&v, rng.below(2) == 0, Some(&logo));
            let lower = html.to_ascii_lowercase();
            assert!(!lower.contains("<script"), "case {case}: raw script tag");
            assert!(!lower.contains("src=\"javascript:"), "case {case}: js img");
            for (idx, _) in lower.match_indices("<img") {
                let tail = &html[idx..];
                let end = tail.find('>').expect("img closes");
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
    fn escape_html_amount_label_and_overpaid_receipt_html() {
        assert_eq!(
            escape_html(r#"A & B < C > D "E" 'F'"#),
            "A &amp; B &lt; C &gt; D &quot;E&quot; &#39;F&#39;"
        );

        let mut view = BuyerReceiptView {
            invoice_id: "inv_1".to_string(),
            reference: "INV-42".to_string(),
            store_name: "Tea & Co's".to_string(),
            status: InvoiceStatus::Overpaid,
            amount_sats: 1_000,
            paid_sats: 1_500,
            fiat_currency: Some("USD".to_string()),
            fiat_amount: Some("1.00".to_string()),
            paid_at: Some(1_764_000_000),
            created_at: 1_764_000_000,
            item_label: Some("Matcha".to_string()),
            is_store_order: false,
            has_contact: false,
            is_pay_link: false,
            line_items: Vec::new(),
            shipping_display: None,
        };
        assert_eq!(amount_label(&view), "USD 1.00 (1,000 sats)");

        // Empty currency or empty fiat amount falls back to plain sats.
        view.fiat_currency = Some(String::new());
        assert_eq!(amount_label(&view), "1,000 sats");
        view.fiat_currency = Some("USD".to_string());
        view.fiat_amount = Some(String::new());
        assert_eq!(amount_label(&view), "1,000 sats");

        let overpaid_html = render_receipt_html(&view, false, None);
        assert!(overpaid_html.contains("✓ Paid (overpaid)"));
        assert!(overpaid_html.contains("Invoice amount"));
        assert!(overpaid_html.contains("Amount received"));
        assert!(overpaid_html.contains("1,500 sats"));
        assert!(overpaid_html.contains("Tea &amp; Co&#39;s"));

        view.status = InvoiceStatus::Paid;
        let paid_html = render_receipt_html(&view, false, None);
        assert!(paid_html.contains("✓ Paid in full"));
        assert!(paid_html.contains("Amount paid"));
        assert!(!paid_html.contains("Amount received"));

        view.is_store_order = true;
        let store_paid_html = render_receipt_html(&view, false, None);
        assert!(store_paid_html.contains("Order received."));
        assert!(store_paid_html.contains("seller has been notified to fulfill your order"));
        view.status = InvoiceStatus::Overpaid;
        let store_overpaid_html = render_receipt_html(&view, false, None);
        assert!(store_overpaid_html.contains("Order received (overpaid)."));
        assert!(store_overpaid_html.contains("seller has been notified to fulfill your order"));
    }

    #[tokio::test]
    async fn lookup_by_token_uses_manual_invoice_number_and_ignores_blank_note_or_number() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Manual Shop", None)?;
            let inv1 = sample_invoice(&s.id, "inv_man1", "{}");
            insert(conn, &inv1)?;
            conn.execute(
                "UPDATE invoices SET source = 'manual', invoice_number = 'INV-99', note = 'Design work', status = 'paid', paid_sats = 25000, paid_at = 1764000000 WHERE id = 'inv_man1'",
                [],
            )?;
            let inv2 = sample_invoice(&s.id, "inv_man2", "{}");
            insert(conn, &inv2)?;
            conn.execute(
                "UPDATE invoices SET source = 'manual', invoice_number = '   ', note = '   ', status = 'paid', paid_sats = 25000, paid_at = 1764000000 WHERE id = 'inv_man2'",
                [],
            )?;

            let i1 = crate::invoice::get(conn, &s.id, "inv_man1")?.unwrap();
            let t1 = get_or_create_for_paid(conn, &i1)?.unwrap();
            let v1 = lookup_by_token(conn, &t1)?.unwrap();
            assert_eq!(v1.reference, "INV-99");
            assert_eq!(v1.item_label.as_deref(), Some("Design work"));
            assert!(!v1.is_store_order);

            let i2 = crate::invoice::get(conn, &s.id, "inv_man2")?.unwrap();
            let t2 = get_or_create_for_paid(conn, &i2)?.unwrap();
            let v2 = lookup_by_token(conn, &t2)?.unwrap();
            assert!(v2.reference.starts_with("RCPT-"));
            assert_eq!(v2.item_label, None);
            assert!(!v2.is_store_order);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn pay_link_receipt_displays_quantity_suffix_only_when_above_one() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Bean Roasters", None)?;
            let inv_one = sample_invoice(
                &s.id,
                "inv_pl_q1",
                r#"{"pay_link_title":"Espresso Bag","pay_link_qty":1}"#,
            );
            insert(conn, &inv_one)?;
            conn.execute(
                "UPDATE invoices SET source = 'pay_link', status = 'paid', paid_sats = 25000, paid_at = 1764000000 WHERE id = 'inv_pl_q1'",
                [],
            )?;
            let inv_three = sample_invoice(
                &s.id,
                "inv_pl_q3",
                r#"{"pay_link_title":"Espresso Bag","pay_link_qty":3,"pay_link_track_order":true}"#,
            );
            insert(conn, &inv_three)?;
            conn.execute(
                "UPDATE invoices SET source = 'pay_link', status = 'paid', paid_sats = 75000, paid_at = 1764000000 WHERE id = 'inv_pl_q3'",
                [],
            )?;

            let i1 = crate::invoice::get(conn, &s.id, "inv_pl_q1")?.unwrap();
            let t1 = get_or_create_for_paid(conn, &i1)?.unwrap();
            let v1 = lookup_by_token(conn, &t1)?.unwrap();
            assert_eq!(v1.item_label.as_deref(), Some("Espresso Bag"));
            assert!(!v1.is_store_order);

            let i3 = crate::invoice::get(conn, &s.id, "inv_pl_q3")?.unwrap();
            let t3 = get_or_create_for_paid(conn, &i3)?.unwrap();
            let v3 = lookup_by_token(conn, &t3)?.unwrap();
            assert_eq!(v3.item_label.as_deref(), Some("Espresso Bag × 3"));
            assert!(v3.is_store_order);
            let html = render_receipt_html(&v3, false, None);
            assert!(html.contains("Espresso Bag × 3"));
            assert!(html.contains("Order received."));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn pay_link_cart_receipt_renders_itemized_lines_without_pii() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Bean Roasters", None)?;
            let inv = sample_invoice(
                &s.id,
                "inv_cart_rcpt",
                r#"{"pay_link_cart":true,"pay_link_title":"Coffee Beans × 2, Bitcoin Mug","pay_link_qty":1,"pay_link_track_order":true}"#,
            );
            insert(conn, &inv)?;
            conn.execute(
                "UPDATE invoices SET source = 'pay_link', status = 'paid', paid_sats = 55000, note = 'Secret buyer PII note', paid_at = 1764000000 WHERE id = 'inv_cart_rcpt'",
                [],
            )?;
            crate::pay_links::store_invoice_line_items(
                conn,
                &s.id,
                "inv_cart_rcpt",
                &[
                    crate::pay_links::StoredLineItem {
                        pay_link_id: None,
                        slug: "coffee".into(),
                        title: "Coffee Beans".into(),
                        currency: "USD".into(),
                        unit_amount: "20.00".into(),
                        unit_amount_minor: 2000,
                        quantity: 2,
                        line_total_display: "USD 40.00".into(),
                    },
                    crate::pay_links::StoredLineItem {
                        pay_link_id: None,
                        slug: "mug".into(),
                        title: "Bitcoin Mug".into(),
                        currency: "USD".into(),
                        unit_amount: "15.00".into(),
                        unit_amount_minor: 1500,
                        quantity: 1,
                        line_total_display: "USD 15.00".into(),
                    },
                ],
            )?;
            crate::pay_links::store_invoice_contact(
                conn,
                &s.id,
                "inv_cart_rcpt",
                &crate::pay_links::BuyerContact {
                    email: Some("private-buyer@example.com".into()),
                    handle: Some("@privatehandle".into()),
                },
                1_764_000_000,
            )?;

            let paid = crate::invoice::get(conn, &s.id, "inv_cart_rcpt")?.unwrap();
            let token = get_or_create_for_paid(conn, &paid)?.unwrap();
            let view = lookup_by_token(conn, &token)?.unwrap();
            assert!(view.is_store_order);
            assert_eq!(view.line_items.len(), 2);

            let html = render_receipt_html(&view, false, None);
            assert!(html.contains("class=\"rcpt-items\""), "{html}");
            assert!(html.contains("Coffee Beans × 2"), "{html}");
            assert!(html.contains("USD 40.00"), "{html}");
            assert!(html.contains("Bitcoin Mug × 1"), "{html}");
            assert!(html.contains("USD 15.00"), "{html}");
            assert!(html.contains("Order received."), "{html}");
            assert!(!html.contains("private-buyer@example.com"));
            assert!(!html.contains("@privatehandle"));
            assert!(!html.contains("Secret buyer PII note"));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn pay_link_receipt_renders_flat_shipping_without_pii() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Bean Roasters", None)?;
            let inv = sample_invoice(
                &s.id,
                "inv_ship_rcpt",
                r#"{"pay_link_title":"Espresso Bag","pay_link_qty":2,"pay_link_track_order":true,"pay_link_shipping_amount":"5.00","pay_link_shipping_currency":"USD"}"#,
            );
            insert(conn, &inv)?;
            conn.execute(
                "UPDATE invoices SET source = 'pay_link', status = 'paid', paid_sats = 45000, note = '123 Private St', paid_at = 1764000000 WHERE id = 'inv_ship_rcpt'",
                [],
            )?;
            crate::pay_links::store_invoice_contact(
                conn,
                &s.id,
                "inv_ship_rcpt",
                &crate::pay_links::BuyerContact {
                    email: Some("buyer@example.com".into()),
                    handle: None,
                },
                1_764_000_000,
            )?;

            let paid = crate::invoice::get(conn, &s.id, "inv_ship_rcpt")?.unwrap();
            let token = get_or_create_for_paid(conn, &paid)?.unwrap();
            let view = lookup_by_token(conn, &token)?.unwrap();
            assert_eq!(view.shipping_display.as_deref(), Some("USD 5.00"));
            assert!(view.is_store_order);

            let html = render_receipt_html(&view, false, None);
            assert!(
                html.contains("<div class=\"row\"><span>Flat shipping (included)</span><strong>USD 5.00</strong></div>"),
                "{html}"
            );
            assert!(!html.contains("buyer@example.com"));
            assert!(!html.contains("123 Private St"));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn single_item_cart_shipping_label_and_store_link_toggle() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Bean Roasters", None)?;
            let inv = sample_invoice(
                &s.id,
                "inv_single_cart_ship",
                r#"{"pay_link_title":"Espresso Bag","pay_link_qty":1,"pay_link_track_order":true,"pay_link_shipping_amount":"5.00","pay_link_shipping_currency":"USD"}"#,
            );
            insert(conn, &inv)?;
            conn.execute(
                "UPDATE invoices SET source = 'pay_link', status = 'paid', paid_sats = 30000, paid_at = 1764000000 WHERE id = 'inv_single_cart_ship'",
                [],
            )?;
            crate::pay_links::store_invoice_line_items(
                conn,
                &s.id,
                "inv_single_cart_ship",
                &[crate::pay_links::StoredLineItem {
                    pay_link_id: None,
                    slug: "espresso".into(),
                    title: "Espresso Bag".into(),
                    currency: "USD".into(),
                    unit_amount: "20.00".into(),
                    unit_amount_minor: 2000,
                    quantity: 1,
                    line_total_display: "USD 20.00".into(),
                }],
            )?;

            let paid = crate::invoice::get(conn, &s.id, "inv_single_cart_ship")?.unwrap();
            let token = get_or_create_for_paid(conn, &paid)?.unwrap();
            let view = lookup_by_token(conn, &token)?.unwrap();
            assert_eq!(view.line_items.len(), 1);
            assert_eq!(view.shipping_display.as_deref(), Some("USD 5.00"));

            let html_with_store = render_receipt_html_with_store_link(&view, false, None, true);
            assert!(
                html_with_store.contains(
                    "<div class=\"row\"><span>Flat shipping (included)</span><strong>USD 5.00</strong></div>"
                ),
                "{html_with_store}"
            );
            assert!(
                html_with_store.contains("href=\"/pay\">← Back to store</a>"),
                "{html_with_store}"
            );

            let html_no_store = render_receipt_html_with_store_link(&view, false, None, false);
            assert!(
                !html_no_store.contains("← Back to store"),
                "{html_no_store}"
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}
