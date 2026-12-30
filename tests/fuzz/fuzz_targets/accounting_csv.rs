//! Accounting decimal parser, calendar date formatting, CSV formula neutralization,
//! and buyer receipt HTML rendering: never panic, keep dates in valid calendar
//! ranges, defuse spreadsheet formula prefixes, and never emit raw `<script`.
#![no_main]
use easy_bitcoin_payments::accounting::{
    cents, fmt_cents, fmt_date, local_date, month_key, DateStyle,
};
use easy_bitcoin_payments::models::InvoiceStatus;
use easy_bitcoin_payments::receipts::{
    format_reference, looks_like_token, render_receipt_html, BuyerReceiptView,
};
use easy_bitcoin_payments::routes::invoices::csv_cell;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() >= 16 {
        let ts = i64::from_le_bytes(data[..8].try_into().unwrap());
        let tz = i64::from_le_bytes(data[8..16].try_into().unwrap());
        let (_y, m, d) = local_date(ts, tz);
        assert!((1..=12).contains(&m));
        assert!((1..=31).contains(&d));
        let _ = fmt_date(ts, tz, DateStyle::Iso);
        let _ = fmt_date(ts, tz, DateStyle::Us);
        let _ = fmt_date(ts, tz, DateStyle::Intl);
        let _ = month_key(ts, tz);
    }

    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };

    if let Some(c) = cents(s) {
        let formatted = fmt_cents(c);
        assert!(!formatted.is_empty());
    }

    let cell = csv_cell(s);
    let unquoted = cell
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(&cell);
    assert!(
        !unquoted.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']),
        "formula prefix survived csv_cell({s:?}) -> {cell:?}"
    );

    let _ = looks_like_token(s);
    let reference = format_reference(s);
    assert!(reference.starts_with("RCPT-"));

    let view = BuyerReceiptView {
        invoice_id: "inv_fuzz".to_string(),
        reference: s.to_string(),
        store_name: s.to_string(),
        status: InvoiceStatus::Paid,
        amount_sats: 1_000,
        paid_sats: 1_000,
        fiat_currency: Some("USD".to_string()),
        fiat_amount: Some(s.to_string()),
        paid_at: Some(1_764_000_000),
        created_at: 1_764_000_000,
        item_label: Some(s.to_string()),
        is_store_order: false,
        has_contact: false,
        is_pay_link: false,
        line_items: Vec::new(),
        shipping_display: None,
    };
    let html = render_receipt_html(&view, false, Some(s));
    assert!(!html.to_ascii_lowercase().contains("<script"));
});
