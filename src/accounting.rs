//! Accounting exports: files a bookkeeping program or a spreadsheet can take in.
//!
//! - **QuickBooks** (bank-statement upload, three columns: Date, Description, Amount).
//! - **Xero** (bank-statement import: Date, Amount, Payee, Description, Reference).
//! - **Monthly statement**: one line per month with the payments, their value, and the
//!   transfers to the owner's own wallet.
//!
//! These are new files next to the existing CSV downloads, which are not changed.
//! Nothing new is stored: each payment's value comes from the price kept with its
//! invoice when it was made (an invoice priced in a currency keeps its amount and
//! the bitcoin price used). Every paid invoice is in the files. A payment that was
//! not priced in the chosen currency (made in sats, or priced in another currency)
//! gets a good-faith estimate instead: the market price kept when an invoice made in
//! sats was made, or else the nearest bitcoin price on record in that currency (no
//! more than three days away). Each estimate is labelled "estimated value: please
//! check" in the file, followed by the price used and how it was found. A
//! payment with no price on record anywhere near it is still in the files, with no
//! value (the amount is left blank) and a note that the owner has to look the price up.
//! No payment is ever left out.
//!
//! Money values are worked out in whole cents with integer arithmetic, never floats.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::models::Invoice;
use crate::routes::invoices::{csv_cell, push_csv_cell};

/// How dates are written in the bookkeeping files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateStyle {
    /// 2026-11-28
    Iso,
    /// 11/28/2026 (QuickBooks in the US)
    Us,
    /// 28/11/2026 (most other countries)
    Intl,
}

impl DateStyle {
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("us") => DateStyle::Us,
            Some("intl") => DateStyle::Intl,
            _ => DateStyle::Iso,
        }
    }
}

/// A unix time as a local calendar date, `tz_minutes` east of UTC (the owner's
/// browser says which). Returns (year, month, day).
pub fn local_date(ts: i64, tz_minutes: i64) -> (i32, u32, u32) {
    use chrono::Datelike;
    let tz = tz_minutes.clamp(-14 * 60, 14 * 60);
    let d = chrono::DateTime::from_timestamp(ts.saturating_add(tz * 60), 0)
        .unwrap_or_default()
        .date_naive();
    (d.year(), d.month(), d.day())
}

fn write_date(out: &mut String, ts: i64, tz_minutes: i64, style: DateStyle) {
    let (y, m, d) = local_date(ts, tz_minutes);
    let _ = match style {
        DateStyle::Iso => write!(out, "{y:04}-{m:02}-{d:02}"),
        DateStyle::Us => write!(out, "{m:02}/{d:02}/{y:04}"),
        DateStyle::Intl => write!(out, "{d:02}/{m:02}/{y:04}"),
    };
}

pub fn fmt_date(ts: i64, tz_minutes: i64, style: DateStyle) -> String {
    let mut out = String::with_capacity(10);
    write_date(&mut out, ts, tz_minutes, style);
    out
}

/// "2026-11" for the monthly statement.
pub fn month_key(ts: i64, tz_minutes: i64) -> String {
    let (y, m, _) = local_date(ts, tz_minutes);
    format!("{y:04}-{m:02}")
}

/// A plain decimal ("1234", "1234.5", "1234.56") as whole cents, rounded half up
/// from the third decimal. `None` for anything else (signs, letters, empty).
pub fn cents(s: &str) -> Option<i128> {
    let s = s.trim();
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if whole.len() > 24 {
        return None;
    }
    let w: i128 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let f = frac.as_bytes();
    let digit = |i: usize| f.get(i).map(|b| i128::from(b - b'0')).unwrap_or(0);
    let mut c = w * 100 + digit(0) * 10 + digit(1);
    if digit(2) >= 5 {
        c += 1;
    }
    Some(c)
}

fn write_cents(out: &mut String, c: i128) {
    let sign = if c < 0 { "-" } else { "" };
    let a = c.unsigned_abs();
    let _ = write!(out, "{sign}{}.{:02}", a / 100, a % 100);
}

/// Cents as "1234.56".
pub fn fmt_cents(c: i128) -> String {
    let mut out = String::with_capacity(16);
    write_cents(&mut out, c);
    out
}

/// What the counted sats of an invoice were worth, in cents of its own currency:
/// exactly its price when paid in full, otherwise the counted sats at the price
/// kept with it. `None` when nothing was counted or no price was kept.
pub fn value_cents(inv: &Invoice) -> Option<i128> {
    if inv.paid_sats <= 0 {
        return None;
    }
    inv.fiat_currency.as_deref().filter(|c| !c.is_empty())?;
    if inv.paid_sats == inv.amount_sats {
        if let Some(c) = inv.fiat_amount.as_deref().and_then(cents) {
            return Some(c);
        }
    }
    let rate = inv.rate.as_deref().and_then(cents)?; // cents per bitcoin
    sats_at(inv.paid_sats, rate)
}

/// One payment as the bookkeeping files see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub at: i64,
    pub sats: i64,
    /// The invoice's own currency, when it was priced in one.
    pub currency: Option<String>,
    pub value_cents: Option<i128>,
    /// The market price kept when an invoice made in sats was made: currency,
    /// cents per bitcoin, and when. This is not a price the owner set.
    pub kept: Option<(String, i128, i64)>,
    pub description: String,
    pub payee: String,
    pub reference: String,
}

/// Extract `(at, currency, rate_text)` from an invoice's `est_price` metadata
/// without building a full [`Line`], for bounded export rate queries.
pub(crate) fn kept_price_raw(
    metadata_json: &str,
    created_at: i64,
) -> Option<(i64, String, String)> {
    if !metadata_json.contains("est_price") && !metadata_json.contains("\\u") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(metadata_json).ok()?;
    let e = v.get("est_price")?;
    let currency = e.get("currency")?.as_str()?.trim().to_ascii_uppercase();
    if currency.len() != 3 {
        return None;
    }
    let rate_str = e.get("rate")?.as_str()?;
    cents(rate_str).filter(|r| *r > 0)?;
    let at = e
        .get("at")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(created_at);
    Some((at, currency, rate_str.to_string()))
}

/// The market price kept in an invoice's `metadata_json` when it was made in sats
/// (`est_price`: currency, rate and time), if any.
fn kept_price(inv: &Invoice) -> Option<(String, i128, i64)> {
    let (at, currency, rate_str) = kept_price_raw(&inv.metadata_json, inv.created_at)?;
    let rate = cents(&rate_str).filter(|r| *r > 0)?;
    Some((currency, rate, at))
}

fn line_for(inv: &Invoice, number: Option<&str>, name: Option<&str>) -> Line {
    let number = number.unwrap_or("");
    let name = name.unwrap_or("");
    let what = if !number.is_empty() {
        format!("invoice {number}")
    } else if let Some(o) = inv.order_id.as_deref().filter(|o| !o.is_empty()) {
        format!("order {o}")
    } else {
        format!("payment {}", inv.id)
    };
    let reference = if !number.is_empty() {
        number.to_string()
    } else {
        inv.order_id.clone().unwrap_or_else(|| inv.id.clone())
    };
    Line {
        at: inv.paid_at.unwrap_or(inv.created_at),
        sats: inv.paid_sats,
        currency: inv.fiat_currency.clone().filter(|c| !c.is_empty()),
        value_cents: value_cents(inv),
        kept: kept_price(inv),
        description: format!(
            "Bitcoin payment, {what} ({} sats)",
            group_digits(inv.paid_sats)
        ),
        payee: name.to_string(),
        reference,
    }
}

/// The payments (invoices with counted sats), oldest first. `labels` are the
/// owner's invoice numbers and customer names.
pub fn lines(
    invoices: &[Invoice],
    labels: &HashMap<String, (Option<String>, Option<String>)>,
) -> Vec<Line> {
    let mut out: Vec<Line> = invoices
        .iter()
        .filter(|inv| inv.paid_sats > 0)
        .map(|inv| {
            let (number, name) = labels
                .get(&inv.id)
                .map(|(n, c)| (n.as_deref(), c.as_deref()))
                .unwrap_or((None, None));
            line_for(inv, number, name)
        })
        .collect();
    out.sort_by_key(|l| l.at);
    out
}

/// Like [`lines`], when each invoice row already carries its own
/// `(invoice_number, customer_name)` columns without a separate lookup table.
pub fn lines_with_labels(rows: &[(Invoice, Option<String>, Option<String>)]) -> Vec<Line> {
    let mut out: Vec<Line> = rows
        .iter()
        .filter(|(inv, _, _)| inv.paid_sats > 0)
        .map(|(inv, number, name)| line_for(inv, number.as_deref(), name.as_deref()))
        .collect();
    out.sort_by_key(|l| l.at);
    out
}

fn group_digits(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        out.insert(0, '-');
    }
    out
}

/// Which lines fall in the chosen dates (local, inclusive; "YYYY-MM-DD" or none).
pub fn in_range(l: &Line, tz: i64, from: Option<&str>, to: Option<&str>) -> bool {
    if from.is_none() && to.is_none() {
        return true;
    }
    let day = fmt_date(l.at, tz, DateStyle::Iso);
    from.is_none_or(|f| day.as_str() >= f) && to.is_none_or(|t| day.as_str() <= t)
}

/// A bitcoin price on record: when, in which currency, and cents per bitcoin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatePoint {
    pub at: i64,
    pub currency: String,
    pub cents_per_btc: i128,
}

impl RatePoint {
    /// From stored text such as "59083.19". `None` unless it is a plain positive
    /// decimal and the currency is a three-letter code.
    pub fn from_text(at: i64, currency: &str, rate: &str) -> Option<RatePoint> {
        let cents_per_btc = cents(rate).filter(|c| *c > 0)?;
        let currency = currency.trim().to_ascii_uppercase();
        if currency.len() != 3 {
            return None;
        }
        Some(RatePoint {
            at,
            currency,
            cents_per_btc,
        })
    }
}

/// The recorded prices plus the prices kept with invoices made in sats, in a fixed
/// order (so the nearest price is always the same one). Call it with ALL the
/// payments, before choosing dates, so a price just outside the dates still counts.
pub fn merged_points(lines: &[Line], points: &[RatePoint]) -> Vec<RatePoint> {
    let mut v: Vec<RatePoint> = points.to_vec();
    for l in lines {
        if let Some((c, rate, at)) = &l.kept {
            v.push(RatePoint {
                at: *at,
                currency: c.clone(),
                cents_per_btc: *rate,
            });
        }
    }
    v.sort_by(|a, b| {
        (a.at, &a.currency, a.cents_per_btc).cmp(&(b.at, &b.currency, b.cents_per_btc))
    });
    v
}

/// How a payment's value in the chosen currency was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// The price the payment was made at, in the chosen currency.
    Exact,
    /// The market price kept when an invoice made in sats was made.
    Kept,
    /// The nearest bitcoin price on record: `secs` after (positive) or before
    /// (negative) the payment.
    Nearest { secs: i64 },
}

/// A payment with its value in the chosen currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Valued<'a> {
    pub line: &'a Line,
    pub cents: i128,
    pub basis: Basis,
    /// Cents per bitcoin used, for an estimate.
    pub rate_cents: Option<i128>,
}

/// The furthest a recorded price may be from a payment to be used as an estimate.
pub const MAX_GAP_SECS: i64 = 3 * 86_400;

/// What the label for an estimate says in the files.
pub const ESTIMATE_TAG: &str = "estimated value: please check";

/// What `sats` are worth at `rate_cents` per bitcoin, in cents. `None` if the sum is
/// too big to hold, so an absurd stored price gives "no price" for that payment
/// instead of a wrong number.
fn sats_at(sats: i64, rate_cents: i128) -> Option<i128> {
    i128::from(sats)
        .checked_mul(rate_cents)?
        .checked_add(50_000_000)
        .map(|n| n / 100_000_000)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IndexedRate {
    at: i64,
    cents_per_btc: i128,
    orig_idx: usize,
}

/// Pre-indexed bitcoin prices grouped by uppercase currency code and sorted by
/// timestamp for `O(log P)` nearest-rate lookups, preserving the exact window,
/// overflow, rounding, and tie-breaking semantics of [`value_in`].
#[derive(Debug, Clone, Default)]
pub struct RateIndex {
    by_currency: HashMap<String, Vec<IndexedRate>>,
}

impl RateIndex {
    /// Index a slice of [`RatePoint`]s (sorted or unsorted) by currency.
    /// Runs in `O(P)` when each currency's points are already ordered by `at`
    /// (as returned by [`merged_points`]).
    pub fn from_points(points: &[RatePoint]) -> Self {
        let mut by_currency: HashMap<String, (Vec<IndexedRate>, bool)> = HashMap::new();
        for (orig_idx, p) in points.iter().enumerate() {
            let entry = if p.currency.bytes().all(|b| !b.is_ascii_lowercase()) {
                if let Some(e) = by_currency.get_mut(&p.currency) {
                    e
                } else {
                    by_currency
                        .entry(p.currency.clone())
                        .or_insert_with(|| (Vec::new(), false))
                }
            } else {
                by_currency
                    .entry(p.currency.to_ascii_uppercase())
                    .or_insert_with(|| (Vec::new(), false))
            };
            if entry.0.last().is_some_and(|prev| prev.at > p.at) {
                entry.1 = true;
            }
            entry.0.push(IndexedRate {
                at: p.at,
                cents_per_btc: p.cents_per_btc,
                orig_idx,
            });
        }
        let by_currency = by_currency
            .into_iter()
            .map(|(cur, (mut rates, needs_sort))| {
                if needs_sort {
                    rates.sort_by_key(|r| (r.at, r.orig_idx));
                }
                (cur, rates)
            })
            .collect();
        Self { by_currency }
    }

    /// Build a [`RateIndex`] directly from raw `(at, currency, rate_text)` rows
    /// and payment `lines` (including each line's `kept` price), matching
    /// `RateIndex::from_points(&merged_points(lines, parsed_points))` without
    /// allocating or cloning an intermediate `Vec<RatePoint>`.
    pub fn from_raw_and_lines(lines: &[Line], raw_rates: &[(i64, String, String)]) -> Self {
        let mut by_currency: HashMap<String, Vec<IndexedRate>> = HashMap::new();
        let mut push = |at: i64, currency: &str, cents_per_btc: i128| {
            let bucket = if let Some(v) = by_currency.get_mut(currency) {
                v
            } else {
                by_currency.entry(currency.to_string()).or_default()
            };
            bucket.push(IndexedRate {
                at,
                cents_per_btc,
                orig_idx: 0,
            });
        };
        for (at, currency, rate) in raw_rates {
            let trimmed = currency.trim();
            if trimmed.len() != 3 {
                continue;
            }
            let Some(cents_per_btc) = cents(rate).filter(|c| *c > 0) else {
                continue;
            };
            let mut buf = [0u8; 3];
            buf.copy_from_slice(trimmed.as_bytes());
            buf.make_ascii_uppercase();
            if let Ok(cur) = std::str::from_utf8(&buf) {
                push(*at, cur, cents_per_btc);
            }
        }
        for l in lines {
            if let Some((c, rate, at)) = &l.kept {
                if c.bytes().all(|b| !b.is_ascii_lowercase()) {
                    push(*at, c, *rate);
                } else {
                    let upper = c.to_ascii_uppercase();
                    push(*at, &upper, *rate);
                }
            }
        }
        for rates in by_currency.values_mut() {
            rates.sort_by_key(|r| (r.at, r.cents_per_btc));
            rates.dedup_by(|a, b| a.at == b.at && a.cents_per_btc == b.cents_per_btc);
            for (i, r) in rates.iter_mut().enumerate() {
                r.orig_idx = i;
            }
        }
        Self { by_currency }
    }

    fn slice_for(&self, currency: &str) -> &[IndexedRate] {
        if currency.bytes().all(|b| !b.is_ascii_lowercase()) {
            self.by_currency.get(currency).map_or(&[], Vec::as_slice)
        } else {
            self.by_currency
                .get(&currency.to_ascii_uppercase())
                .map_or(&[], Vec::as_slice)
        }
    }

    /// Indexed equivalent of [`value_in`].
    pub fn value_in<'a>(&self, l: &'a Line, currency: &str) -> Option<Valued<'a>> {
        value_in_with_slice(l, self.slice_for(currency), currency)
    }

    /// Indexed equivalent of [`estimate_counts`].
    pub fn estimate_counts(&self, lines: &[Line], currency: &str) -> (usize, usize) {
        estimate_counts_with_slice(lines, self.slice_for(currency), currency)
    }

    /// Indexed equivalent of [`quickbooks`].
    pub fn quickbooks(&self, lines: &[Line], currency: &str, tz: i64, style: DateStyle) -> Made {
        quickbooks_with_slice(lines, self.slice_for(currency), currency, tz, style)
    }

    /// Indexed equivalent of [`xero`].
    pub fn xero(&self, lines: &[Line], currency: &str, tz: i64, style: DateStyle) -> Made {
        xero_with_slice(lines, self.slice_for(currency), currency, tz, style)
    }

    /// Indexed equivalent of [`monthly`].
    pub fn monthly(
        &self,
        lines: &[Line],
        transfers: &[(i64, i64)],
        currency: &str,
        tz: i64,
    ) -> String {
        monthly_with_slice(lines, self.slice_for(currency), transfers, currency, tz)
    }
}

fn index_currency(points: &[RatePoint], currency: &str) -> Vec<IndexedRate> {
    let mut rates = Vec::new();
    let mut needs_sort = false;
    for (orig_idx, p) in points.iter().enumerate() {
        if p.currency.eq_ignore_ascii_case(currency) {
            if rates
                .last()
                .is_some_and(|prev: &IndexedRate| prev.at > p.at)
            {
                needs_sort = true;
            }
            rates.push(IndexedRate {
                at: p.at,
                cents_per_btc: p.cents_per_btc,
                orig_idx,
            });
        }
    }
    if needs_sort {
        rates.sort_by_key(|r| (r.at, r.orig_idx));
    }
    rates
}

/// Find the nearest usable rate point in a currency slice sorted ascending by
/// `(at, orig_idx)`, returning `(secs_offset, rate_cents, value_cents)`.
fn nearest_in_slice(slice: &[IndexedRate], target: i64, sats: i64) -> Option<(i64, i128, i128)> {
    if slice.is_empty() {
        return None;
    }
    let max_gap_limit = MAX_GAP_SECS as u64;
    let idx = slice.partition_point(|p| p.at < target);

    // Right side (`at >= target`): ascending by `(at, orig_idx)`, so the first
    // usable point within `MAX_GAP_SECS` minimizes `(gap, orig_idx)`.
    let mut right_best: Option<(u64, &IndexedRate, i128)> = None;
    for p in &slice[idx..] {
        let gap = p.at.abs_diff(target);
        if gap > max_gap_limit {
            break;
        }
        if let Some(cents) = sats_at(sats, p.cents_per_btc) {
            right_best = Some((gap, p, cents));
            break;
        }
    }

    // An exact-timestamp hit (`gap == 0`) cannot be beaten by any `at < target`.
    if let Some((0, rp, rc)) = right_best {
        return Some((rp.at - target, rp.cents_per_btc, rc));
    }

    // Left side (`at < target`): scan backwards from `idx - 1` up to `max_left_gap`.
    let max_left_gap = right_best.map_or(max_gap_limit, |(rg, _, _)| rg);
    let mut left_best: Option<(u64, &IndexedRate, i128)> = None;
    let mut i = idx;
    while i > 0 {
        i -= 1;
        let p = &slice[i];
        let gap = target.abs_diff(p.at);
        if gap > max_left_gap {
            break;
        }
        if let Some(cents) = sats_at(sats, p.cents_per_btc) {
            let best_at = p.at;
            let mut chosen = (gap, p, cents);
            // Multiple points may share `best_at`; keep the earliest `orig_idx`
            // that fits `sats_at` to match the linear scan's first-match tie-break.
            while i > 0 && slice[i - 1].at == best_at {
                i -= 1;
                let earlier = &slice[i];
                if let Some(c2) = sats_at(sats, earlier.cents_per_btc) {
                    chosen = (gap, earlier, c2);
                }
            }
            left_best = Some(chosen);
            break;
        }
    }

    let chosen = match (left_best, right_best) {
        (Some(l), None) => l,
        (None, Some(r)) => r,
        (None, None) => return None,
        (Some(l), Some(r)) => {
            if l.0 < r.0 || (l.0 == r.0 && l.1.orig_idx < r.1.orig_idx) {
                l
            } else {
                r
            }
        }
    };
    Some((chosen.1.at - target, chosen.1.cents_per_btc, chosen.2))
}

fn value_in_with_slice<'a>(
    l: &'a Line,
    slice: &[IndexedRate],
    currency: &str,
) -> Option<Valued<'a>> {
    if let (Some(c), Some(v)) = (&l.currency, l.value_cents) {
        if c.eq_ignore_ascii_case(currency) {
            return Some(Valued {
                line: l,
                cents: v,
                basis: Basis::Exact,
                rate_cents: None,
            });
        }
    }
    if l.sats <= 0 {
        return None;
    }
    if let Some((c, rate, _)) = &l.kept {
        if c.eq_ignore_ascii_case(currency) {
            // A kept price too big to use is skipped (the nearest usable price
            // on record is tried instead).
            if let Some(cents) = sats_at(l.sats, *rate) {
                return Some(Valued {
                    line: l,
                    cents,
                    basis: Basis::Kept,
                    rate_cents: Some(*rate),
                });
            }
        }
    }
    let (secs, rate_cents, cents) = nearest_in_slice(slice, l.at, l.sats)?;
    Some(Valued {
        line: l,
        cents,
        basis: Basis::Nearest { secs },
        rate_cents: Some(rate_cents),
    })
}

/// The value of one payment in `currency`: exact when it was priced in that
/// currency, otherwise an estimate from the price kept with it or the nearest price
/// on record (`points` as returned by [`merged_points`]). `None` when there is none.
pub fn value_in<'a>(l: &'a Line, points: &[RatePoint], currency: &str) -> Option<Valued<'a>> {
    if let (Some(c), Some(v)) = (&l.currency, l.value_cents) {
        if c.eq_ignore_ascii_case(currency) {
            return Some(Valued {
                line: l,
                cents: v,
                basis: Basis::Exact,
                rate_cents: None,
            });
        }
    }
    if l.sats <= 0 {
        return None;
    }
    if let Some((c, rate, _)) = &l.kept {
        if c.eq_ignore_ascii_case(currency) {
            // A kept price too big to use is skipped (the nearest usable price
            // on record is tried instead).
            if let Some(cents) = sats_at(l.sats, *rate) {
                return Some(Valued {
                    line: l,
                    cents,
                    basis: Basis::Kept,
                    rate_cents: Some(*rate),
                });
            }
        }
    }
    let max_gap = MAX_GAP_SECS as u64;
    let mut best: Option<(u64, &RatePoint, i128)> = None;
    for p in points
        .iter()
        .filter(|p| p.currency.eq_ignore_ascii_case(currency))
    {
        let gap = p.at.abs_diff(l.at);
        if gap <= max_gap && best.is_none_or(|(g, _, _)| gap < g) {
            // A price too big to use for this payment is not a candidate.
            if let Some(cents) = sats_at(l.sats, p.cents_per_btc) {
                best = Some((gap, p, cents));
            }
        }
    }
    let (_, p, cents) = best?;
    Some(Valued {
        line: l,
        cents,
        basis: Basis::Nearest { secs: p.at - l.at },
        rate_cents: Some(p.cents_per_btc),
    })
}

/// In words, for the label on an estimate.
pub fn basis_words(b: Basis) -> String {
    match b {
        Basis::Exact => "the price it was made at".to_string(),
        Basis::Kept => "market price kept when the invoice was made".to_string(),
        Basis::Nearest { secs } => {
            let h = secs.abs() / 3600;
            if h == 0 {
                "nearest price on record, within the hour".to_string()
            } else {
                format!(
                    "nearest price on record, about {h} hour{} {} the payment",
                    if h == 1 { "" } else { "s" },
                    if secs < 0 { "before" } else { "after" }
                )
            }
        }
    }
}

fn estimate_counts_with_slice(
    lines: &[Line],
    slice: &[IndexedRate],
    currency: &str,
) -> (usize, usize) {
    let (mut estimated, mut none) = (0, 0);
    for l in lines {
        match value_in_with_slice(l, slice, currency) {
            Some(v) if v.basis != Basis::Exact => estimated += 1,
            Some(_) => {}
            None => none += 1,
        }
    }
    (estimated, none)
}

/// How many payments have an estimated value in `currency`, and how many have no
/// value at all (no price on record near them).
pub fn estimate_counts(lines: &[Line], points: &[RatePoint], currency: &str) -> (usize, usize) {
    if lines.is_empty() {
        return (0, 0);
    }
    let slice = index_currency(points, currency);
    estimate_counts_with_slice(lines, &slice, currency)
}

/// What a bookkeeping file holds and what it had to leave out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Made {
    pub csv: String,
    /// How many payments are in the file (every payment in the chosen dates).
    pub included: usize,
    /// Of those, how many have an estimated value (labelled in the file).
    pub estimated: usize,
    /// Of those, how many have no value at all because no price on record is near
    /// them: the amount is blank and the owner has to look the price up.
    pub without_price: usize,
}

/// What the file says about a payment that has no value.
pub const NO_PRICE_TAG: &str = "value not found: please look up the price for this date";

/// The description with the label added where the value is a guess or is missing.
/// An estimate says which price it used and how it was found, so it can be checked.
fn labelled(l: &Line, x: Option<&Valued>, currency_upper: &str) -> String {
    match x {
        Some(x) if x.basis == Basis::Exact => l.description.clone(),
        Some(x) => {
            let price = x
                .rate_cents
                .map(|r| format!(", {} {currency_upper} per bitcoin", fmt_cents(r)))
                .unwrap_or_default();
            format!(
                "{} ({ESTIMATE_TAG}; {}{price})",
                l.description,
                basis_words(x.basis)
            )
        }
        None => format!("{} ({NO_PRICE_TAG})", l.description),
    }
}

fn quickbooks_with_slice(
    lines: &[Line],
    slice: &[IndexedRate],
    currency: &str,
    tz: i64,
    style: DateStyle,
) -> Made {
    let mut made = Made {
        included: lines.len(),
        ..Made::default()
    };
    let currency_upper = currency.to_ascii_uppercase();
    let mut csv = String::with_capacity(24 + lines.len().saturating_mul(96));
    csv.push_str("Date,Description,Amount\r\n");
    for l in lines {
        let x = value_in_with_slice(l, slice, currency);
        match &x {
            Some(v) if v.basis != Basis::Exact => made.estimated += 1,
            Some(_) => {}
            None => made.without_price += 1,
        }
        write_date(&mut csv, l.at, tz, style);
        csv.push(',');
        match &x {
            Some(v) if v.basis == Basis::Exact => push_csv_cell(&mut csv, &l.description),
            _ => push_csv_cell(&mut csv, &labelled(l, x.as_ref(), &currency_upper)),
        }
        csv.push(',');
        if let Some(v) = &x {
            write_cents(&mut csv, v.cents);
        }
        csv.push_str("\r\n");
    }
    made.csv = csv;
    made
}

/// QuickBooks bank-statement file: Date, Description, Amount (money in is positive).
pub fn quickbooks(
    lines: &[Line],
    points: &[RatePoint],
    currency: &str,
    tz: i64,
    style: DateStyle,
) -> Made {
    let slice = index_currency(points, currency);
    quickbooks_with_slice(lines, &slice, currency, tz, style)
}

fn xero_with_slice(
    lines: &[Line],
    slice: &[IndexedRate],
    currency: &str,
    tz: i64,
    style: DateStyle,
) -> Made {
    let mut made = Made {
        included: lines.len(),
        ..Made::default()
    };
    let currency_upper = currency.to_ascii_uppercase();
    let mut csv = String::with_capacity(42 + lines.len().saturating_mul(128));
    csv.push_str("Date,Amount,Payee,Description,Reference\r\n");
    for l in lines {
        let x = value_in_with_slice(l, slice, currency);
        match &x {
            Some(v) if v.basis != Basis::Exact => made.estimated += 1,
            Some(_) => {}
            None => made.without_price += 1,
        }
        write_date(&mut csv, l.at, tz, style);
        csv.push(',');
        if let Some(v) = &x {
            write_cents(&mut csv, v.cents);
        }
        csv.push(',');
        push_csv_cell(&mut csv, &l.payee);
        csv.push(',');
        match &x {
            Some(v) if v.basis == Basis::Exact => push_csv_cell(&mut csv, &l.description),
            _ => push_csv_cell(&mut csv, &labelled(l, x.as_ref(), &currency_upper)),
        }
        csv.push(',');
        push_csv_cell(&mut csv, &l.reference);
        csv.push_str("\r\n");
    }
    made.csv = csv;
    made
}

/// Xero bank-statement file: Date, Amount, Payee, Description, Reference.
pub fn xero(
    lines: &[Line],
    points: &[RatePoint],
    currency: &str,
    tz: i64,
    style: DateStyle,
) -> Made {
    let slice = index_currency(points, currency);
    xero_with_slice(lines, &slice, currency, tz, style)
}

fn monthly_with_slice(
    lines: &[Line],
    slice: &[IndexedRate],
    transfers: &[(i64, i64)],
    currency: &str,
    tz: i64,
) -> String {
    #[derive(Default)]
    struct Month {
        payments: u64,
        sats: i64,
        value: i128,
        other: u64,
        unpriced: u64,
        unpriced_sats: i64,
        transfers: u64,
        transfer_sats: i64,
        estimated: u64,
        estimated_value: i128,
        not_valued: u64,
        not_valued_sats: i64,
    }
    let mut months: HashMap<(i32, u32), Month> = HashMap::new();
    for l in lines {
        let (y, mo, _) = local_date(l.at, tz);
        let m = months.entry((y, mo)).or_default();
        m.payments += 1;
        m.sats += l.sats;
        match (&l.currency, l.value_cents) {
            (Some(c), Some(v)) if c.eq_ignore_ascii_case(currency) => m.value += v,
            (Some(c), _) if !c.eq_ignore_ascii_case(currency) => m.other += 1,
            _ => {
                m.unpriced += 1;
                m.unpriced_sats += l.sats;
            }
        }
        match value_in_with_slice(l, slice, currency) {
            Some(x) if x.basis != Basis::Exact => {
                m.estimated += 1;
                m.estimated_value += x.cents;
            }
            Some(_) => {}
            None => {
                m.not_valued += 1;
                m.not_valued_sats += l.sats;
            }
        }
    }
    for (at, sats) in transfers {
        let (y, mo, _) = local_date(*at, tz);
        let m = months.entry((y, mo)).or_default();
        m.transfers += 1;
        m.transfer_sats += sats;
    }
    let mut ordered: Vec<(String, Month)> = months
        .into_iter()
        .map(|((y, mo), m)| (format!("{y:04}-{mo:02}"), m))
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let cur = csv_cell(currency);
    let mut csv = String::with_capacity(256 + ordered.len().saturating_mul(96));
    csv.push_str(
        "\u{feff}month,payments,received_sats,value,currency,payments_in_other_currencies,payments_without_price,sats_without_price,transfers_to_your_wallet,transfer_sats,estimated_payments,estimated_value,value_with_estimates,payments_not_valued,sats_not_valued\r\n",
    );
    for (k, m) in ordered {
        let _ = write!(
            csv,
            "{k},{},{},{},{cur},{},{},{},{},{},{},{},{},{},{}\r\n",
            m.payments,
            m.sats,
            fmt_cents(m.value),
            m.other,
            m.unpriced,
            m.unpriced_sats,
            m.transfers,
            m.transfer_sats,
            m.estimated,
            fmt_cents(m.estimated_value),
            fmt_cents(m.value + m.estimated_value),
            m.not_valued,
            m.not_valued_sats
        );
    }
    csv
}

/// Monthly statement: per month, the payments and their value in `currency`, what
/// could not be valued in it, and the transfers to the owner's own wallet
/// (`transfers`: (time, sats) of transfers that went out). The first columns are as
/// they always were (`value` counts only values from the price each payment was made
/// at); the columns after `transfer_sats` add the estimates.
pub fn monthly(
    lines: &[Line],
    points: &[RatePoint],
    transfers: &[(i64, i64)],
    currency: &str,
    tz: i64,
) -> String {
    let slice = index_currency(points, currency);
    monthly_with_slice(lines, &slice, transfers, currency, tz)
}

/// The currencies the payments were priced in, most used first (for the menu).
pub fn currencies(lines: &[Line]) -> Vec<(String, usize)> {
    let mut count: HashMap<String, usize> = HashMap::new();
    for l in lines {
        if let Some(c) = &l.currency {
            *count.entry(c.to_ascii_uppercase()).or_default() += 1;
        }
    }
    let mut v: Vec<_> = count.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::InvoiceStatus;

    fn inv(id: &str, amount: i64, paid: i64, fiat: Option<(&str, &str, &str)>, at: i64) -> Invoice {
        Invoice {
            id: id.into(),
            store_id: "s".into(),
            order_id: Some(format!("wc-{id}")),
            status: InvoiceStatus::Paid,
            amount_sats: amount,
            fiat_currency: fiat.map(|f| f.0.to_string()),
            fiat_amount: fiat.map(|f| f.1.to_string()),
            rate: fiat.map(|f| f.2.to_string()),
            rate_source: None,
            rate_locked_at: None,
            ark_address: "ark1qx".into(),
            expires_at: 0,
            paid_at: Some(at),
            paid_sats: paid,
            confs_required: 1,
            metadata_json: "{}".into(),
            created_at: at - 60,
        }
    }

    #[test]
    fn an_absurd_stored_price_gives_no_value_instead_of_a_wrong_one() {
        // 22 whole digits is accepted as text, but times a big payment it does not
        // fit in the sum. It must be "no price", not a wrapped-around number.
        let huge = "1000000000000000000000.00";
        let at = 1_795_300_000;
        let big = inv("b1", 2_100_000_000_000_000, 2_100_000_000_000_000, None, at);
        let l = lines(&[big], &HashMap::new());
        let pts = merged_points(&l, &[RatePoint::from_text(at, "USD", huge).unwrap()]);
        assert!(value_in(&l[0], &pts, "USD").is_none());
        // The same price on a small payment still works (it fits).
        let small = inv("s1", 1_000, 1_000, None, at);
        let ls = lines(&[small], &HashMap::new());
        assert!(value_in(&ls[0], &pts, "USD").is_some());
        // A kept price that is too big is skipped; a normal nearby price is used.
        let mut k = inv("k2", 2_100_000_000_000_000, 2_100_000_000_000_000, None, at);
        k.metadata_json = format!(
            r#"{{"est_price":{{"currency":"USD","rate":"{huge}","source":"x","at":{at}}}}}"#
        );
        let lk = lines(&[k], &HashMap::new());
        let pts = merged_points(
            &lk,
            &[RatePoint::from_text(at + 5, "USD", "60000.00").unwrap()],
        );
        let v = value_in(&lk[0], &pts, "USD").unwrap();
        assert_eq!(v.rate_cents, Some(6_000_000), "the usable nearby price");
        assert_eq!(v.basis, Basis::Nearest { secs: 5 });
    }

    #[test]
    fn decimals_become_exact_cents() {
        assert_eq!(cents("25"), Some(2500));
        assert_eq!(cents("25.5"), Some(2550));
        assert_eq!(cents("25.50"), Some(2550));
        assert_eq!(cents("0.004"), Some(0));
        assert_eq!(cents("0.005"), Some(1));
        assert_eq!(cents("67000.00"), Some(6_700_000));
        assert_eq!(cents(".5"), Some(50));
        for bad in ["", ".", "-1", "1e3", "abc", "1,000", "1.2.3"] {
            assert_eq!(cents(bad), None, "{bad:?}");
        }
        assert_eq!(fmt_cents(123_456), "1234.56");
        assert_eq!(fmt_cents(5), "0.05");
        assert_eq!(fmt_cents(-250), "-2.50");
    }

    #[test]
    fn a_payment_is_worth_its_price_or_its_sats_at_the_kept_price() {
        // Paid in full: exactly the price asked.
        assert_eq!(
            value_cents(&inv(
                "a",
                25_000,
                25_000,
                Some(("USD", "16.75", "67000.00")),
                0
            )),
            Some(1675)
        );
        // Part paid: the counted sats at the kept price (10,000 sats at 67,000 = 6.70).
        assert_eq!(
            value_cents(&inv(
                "b",
                25_000,
                10_000,
                Some(("USD", "16.75", "67000.00")),
                0
            )),
            Some(670)
        );
        // Paid a little over: the counted sats at the kept price (rounded to the cent).
        assert_eq!(
            value_cents(&inv(
                "c",
                25_000,
                25_001,
                Some(("USD", "16.75", "67000.00")),
                0
            )),
            Some(1675)
        );
        // Made in sats: no price kept, no value.
        assert_eq!(value_cents(&inv("d", 25_000, 25_000, None, 0)), None);
        // Nothing counted: no value.
        assert_eq!(
            value_cents(&inv("e", 25_000, 0, Some(("USD", "16.75", "67000.00")), 0)),
            None
        );
    }

    #[test]
    fn dates_follow_the_owners_day_and_chosen_style() {
        let t = 1_795_921_755; // 2026-11-29 03:09:15 UTC
        assert_eq!(fmt_date(t, 0, DateStyle::Iso), "2026-11-29");
        assert_eq!(
            fmt_date(t, -8 * 60, DateStyle::Iso),
            "2026-11-28",
            "Pacific: still the 28th"
        );
        assert_eq!(fmt_date(t, -8 * 60, DateStyle::Us), "11/28/2026");
        assert_eq!(fmt_date(t, -8 * 60, DateStyle::Intl), "28/11/2026");
        assert_eq!(month_key(t, 0), "2026-11");
        assert_eq!(DateStyle::parse(Some("us")), DateStyle::Us);
        assert_eq!(DateStyle::parse(Some("nonsense")), DateStyle::Iso);
    }

    fn sample() -> Vec<Line> {
        let mut labels = HashMap::new();
        labels.insert(
            "m1".to_string(),
            (Some("7".to_string()), Some("Sam, \"Plumbing\"".to_string())),
        );
        let invs = vec![
            inv(
                "w1",
                25_000,
                25_000,
                Some(("USD", "16.75", "67000.00")),
                1_795_000_000,
            ),
            inv(
                "m1",
                10_000,
                10_000,
                Some(("USD", "6.70", "67000.00")),
                1_795_100_000,
            ),
            inv(
                "e1",
                30_000,
                30_000,
                Some(("EUR", "18.60", "62000.00")),
                1_795_200_000,
            ),
            inv("s1", 5_000, 5_000, None, 1_795_300_000),
            inv(
                "z1",
                5_000,
                0,
                Some(("USD", "3.35", "67000.00")),
                1_795_400_000,
            ),
        ];
        lines(&invs, &labels)
    }

    /// Prices on record next to the sample: 67,000 dollars when the two dollar
    /// invoices were made, 62,000 euros when the euro invoice was made.
    fn sample_points(l: &[Line]) -> Vec<RatePoint> {
        merged_points(
            l,
            &[
                RatePoint::from_text(1_794_999_940, "USD", "67000.00").unwrap(),
                RatePoint::from_text(1_795_099_940, "usd", "67000.00").unwrap(),
                RatePoint::from_text(1_795_199_940, "EUR", "62000.00").unwrap(),
            ],
        )
    }

    #[test]
    fn quickbooks_and_xero_files_have_their_columns_and_include_every_payment_with_estimates_labelled(
    ) {
        let l = sample();
        let pts = sample_points(&l);
        assert_eq!(l.len(), 4, "the unpaid invoice is not a payment");
        let q = quickbooks(&l, &pts, "USD", 0, DateStyle::Us);
        let rows: Vec<&str> = q.csv.lines().collect();
        assert_eq!(rows[0], "Date,Description,Amount");
        assert_eq!(rows.len(), 5, "every payment is in the file: {}", q.csv);
        assert!(
            rows[1].ends_with(",16.75") && rows[1].contains("order wc-w1"),
            "{}",
            rows[1]
        );
        assert!(
            !rows[1].contains("estimated"),
            "a payment priced in dollars is not an estimate: {}",
            rows[1]
        );
        assert!(
            rows[2].contains("invoice 7") && rows[2].ends_with(",6.70"),
            "{}",
            rows[2]
        );
        // The euro payment, valued in dollars at the nearest dollar price on
        // record (30,000 sats at 67,000 = 20.10), and labelled.
        assert!(
            rows[3].contains("order wc-e1")
                && rows[3].contains("(estimated value: please check; nearest price on record, about 27 hours before the payment, 67000.00 USD per bitcoin)")
                && rows[3].ends_with(",20.10"),
            "{}",
            rows[3]
        );
        // The payment made in sats (5,000 sats at 67,000 = 3.35), and labelled.
        assert!(
            rows[4].contains("(estimated value: please check; nearest price on record")
                && rows[4].ends_with(",3.35"),
            "{}",
            rows[4]
        );
        assert_eq!((q.included, q.estimated, q.without_price), (4, 2, 0));

        let x = xero(&l, &pts, "usd", 0, DateStyle::Intl);
        let rows: Vec<&str> = x.csv.lines().collect();
        assert_eq!(rows[0], "Date,Amount,Payee,Description,Reference");
        assert!(
            rows[2].contains("\"Sam, \"\"Plumbing\"\"\""),
            "names are quoted: {}",
            rows[2]
        );
        assert!(
            rows[2].ends_with(",7"),
            "the invoice number is the reference: {}",
            rows[2]
        );
        // In euros the euro payment is exact and the other three are estimates
        // (25,000 sats at 62,000 = 15.50; 10,000 = 6.20; 5,000 = 3.10).
        let e = xero(&l, &pts, "EUR", 0, DateStyle::Iso);
        assert_eq!((e.included, e.estimated, e.without_price), (4, 3, 0));
        assert!(
            e.csv.contains(",15.50,") && e.csv.contains(",18.60,"),
            "{}",
            e.csv
        );
        assert!(
            e.csv.contains(",6.20,") && e.csv.contains(",3.10,"),
            "{}",
            e.csv
        );
    }

    #[test]
    fn a_payment_with_no_price_on_record_near_it_is_still_in_the_file_with_no_value() {
        let l = sample();
        // No prices at all: the two dollar payments are exact, the other two have
        // no value, and all four are in the file.
        let q = quickbooks(&l, &merged_points(&l, &[]), "USD", 0, DateStyle::Iso);
        assert_eq!((q.included, q.estimated, q.without_price), (4, 0, 2));
        let rows: Vec<&str> = q.csv.lines().collect();
        assert_eq!(rows.len(), 5, "{}", q.csv);
        for r in [rows[3], rows[4]] {
            assert!(
                r.contains("(value not found: please look up the price for this date)\",")
                    && r.ends_with(','),
                "the amount is blank and the row says to look the price up: {r}"
            );
            assert!(!r.contains("estimated value"), "{r}");
        }
        assert!(rows[1].ends_with(",16.75"), "{}", rows[1]);
        // Xero: the amount (second column) is blank.
        let x = xero(&l, &merged_points(&l, &[]), "USD", 0, DateStyle::Iso);
        let rows: Vec<&str> = x.csv.lines().collect();
        assert_eq!(rows.len(), 5, "{}", x.csv);
        assert!(
            rows[3].contains(",,") && rows[3].contains("value not found"),
            "{}",
            rows[3]
        );
        assert!(rows[3].split(',').nth(1) == Some(""), "{}", rows[3]);
        // A price four days from every payment that needs one is too far.
        let far = merged_points(
            &l,
            &[RatePoint::from_text(1_795_300_000 + 4 * 86_400, "USD", "67000.00").unwrap()],
        );
        let q = quickbooks(&l, &far, "USD", 0, DateStyle::Iso);
        assert_eq!((q.included, q.estimated, q.without_price), (4, 0, 2));
        // Exactly three days from the euro payment (and nearer the other) is used.
        let near = merged_points(
            &l,
            &[RatePoint::from_text(1_795_200_000 + MAX_GAP_SECS, "USD", "67000.00").unwrap()],
        );
        let q = quickbooks(&l, &near, "USD", 0, DateStyle::Iso);
        assert_eq!((q.included, q.estimated, q.without_price), (4, 2, 0));
    }

    #[test]
    fn the_price_kept_when_an_invoice_was_made_in_sats_comes_before_the_nearest_price() {
        let mut k = inv("k1", 5_000, 5_000, None, 1_795_300_000);
        k.metadata_json = r#"{"est_price":{"currency":"USD","rate":"60000.00","source":"median(x)","at":1795299000}}"#.into();
        let l = lines(&[k], &HashMap::new());
        // A nearer price on record exists (67,000), but the kept one is used.
        let pts = merged_points(
            &l,
            &[RatePoint::from_text(1_795_300_000, "USD", "67000.00").unwrap()],
        );
        let v = value_in(&l[0], &pts, "USD").unwrap();
        assert_eq!(v.cents, 300, "5,000 sats at 60,000");
        assert_eq!(v.basis, Basis::Kept);
        assert_eq!(v.rate_cents, Some(6_000_000));
        // In another currency the kept dollar price does not apply.
        assert!(value_in(&l[0], &pts, "EUR").is_none());
        // The kept price is itself a price on record for other payments.
        let other = inv(
            "o1",
            10_000,
            10_000,
            Some(("EUR", "6.20", "62000.00")),
            1_795_300_500,
        );
        let l2 = lines(&[other], &HashMap::new());
        let mut both = l.clone();
        both.extend(l2);
        let pts = merged_points(&both, &[]);
        let v = value_in(&both[1], &pts, "USD").unwrap();
        assert_eq!(v.cents, 600, "10,000 sats at the kept 60,000");
        assert_eq!(
            v.basis,
            Basis::Nearest {
                secs: 1_795_299_000 - 1_795_300_500
            }
        );
        // A broken kept price is ignored.
        for bad in [
            r#"{"est_price":{"currency":"USD","rate":"abc"}}"#,
            r#"{"est_price":{"currency":"US","rate":"60000.00"}}"#,
            r#"{"est_price":{"currency":"USD","rate":"0"}}"#,
            r#"{"est_price":"x"}"#,
            "not json",
        ] {
            let mut k = inv("k2", 5_000, 5_000, None, 1_795_300_000);
            k.metadata_json = bad.into();
            assert!(lines(&[k], &HashMap::new())[0].kept.is_none(), "{bad}");
        }
    }

    #[test]
    fn an_estimate_says_how_it_was_priced() {
        assert_eq!(basis_words(Basis::Exact), "the price it was made at");
        assert_eq!(
            basis_words(Basis::Kept),
            "market price kept when the invoice was made"
        );
        assert_eq!(
            basis_words(Basis::Nearest { secs: -100_060 }),
            "nearest price on record, about 27 hours before the payment"
        );
        assert_eq!(
            basis_words(Basis::Nearest { secs: 3_600 }),
            "nearest price on record, about 1 hour after the payment"
        );
        assert_eq!(
            basis_words(Basis::Nearest { secs: 1_800 }),
            "nearest price on record, within the hour"
        );
    }

    #[test]
    fn estimates_are_counted_per_currency() {
        let l = sample();
        let pts = sample_points(&l);
        assert_eq!(estimate_counts(&l, &pts, "USD"), (2, 0));
        assert_eq!(estimate_counts(&l, &pts, "EUR"), (3, 0));
        // No pound price anywhere: nothing to estimate from, so all four have no value.
        assert_eq!(estimate_counts(&l, &pts, "GBP"), (0, 4));
    }

    #[test]
    fn a_name_that_looks_like_a_formula_cannot_run_in_a_spreadsheet() {
        let mut labels = HashMap::new();
        labels.insert(
            "m1".to_string(),
            (None, Some("=HYPERLINK(\"http://x\")".to_string())),
        );
        let l = lines(
            &[inv(
                "m1",
                1_000,
                1_000,
                Some(("USD", "1.00", "100000.00")),
                1_795_000_000,
            )],
            &labels,
        );
        let x = xero(&l, &[], "USD", 0, DateStyle::Iso);
        assert!(x.csv.contains("'=HYPERLINK"), "{}", x.csv);
    }

    #[test]
    fn the_monthly_statement_adds_up_by_month() {
        let l = sample();
        let transfers = [(1_795_050_000, 20_000), (1_795_350_000, 9_000)];
        let csv = monthly(&l, &sample_points(&l), &transfers, "USD", 0);
        let rows: Vec<&str> = csv.lines().collect();
        assert!(rows[0].contains("month,payments,received_sats,value,currency"));
        assert!(rows[0].ends_with(
            "transfer_sats,estimated_payments,estimated_value,value_with_estimates,payments_not_valued,sats_not_valued"
        ));
        // All of the sample falls in November 2026. The first columns are as they
        // always were; the estimates (20.10 and 3.35) come after them.
        assert_eq!(rows.len(), 2, "{csv}");
        assert_eq!(
            rows[1],
            "2026-11,4,70000,23.45,USD,1,1,5000,2,29000,2,23.45,46.90,0,0"
        );
        // With no prices on record to estimate from, the two are counted instead.
        let csv = monthly(&l, &merged_points(&l, &[]), &transfers, "USD", 0);
        assert_eq!(
            csv.lines().nth(1).unwrap(),
            "2026-11,4,70000,23.45,USD,1,1,5000,2,29000,0,0.00,23.45,2,35000"
        );
    }

    #[test]
    fn fuzz_cents_parses_only_plain_decimals_and_rounds_half_up() {
        use crate::fuzz::{cases, Rng};

        let seeds = [
            "0",
            "25",
            "25.5",
            "0.005",
            "999999999999999999999999.99",
            "-1",
            "1e3",
            "1.2.3",
        ];
        for case in 0..cases(3_000) {
            let mut rng = Rng::for_case(0xCE275, case);
            let raw = match rng.below(4) {
                0 => rng.bytes(40),
                1 => {
                    let seed = seeds[rng.below(seeds.len() as u64) as usize];
                    rng.mutate(seed.as_bytes())
                }
                2 => {
                    // A valid plain decimal with a known expected value (half up).
                    let whole_len = rng.below(26) as usize;
                    let frac_len = rng.below(6) as usize;
                    let mut s = String::new();
                    for _ in 0..whole_len {
                        s.push((b'0' + (rng.below(10) as u8)) as char);
                    }
                    s.push('.');
                    let mut frac = Vec::new();
                    for _ in 0..frac_len {
                        let d = rng.below(10) as u8;
                        frac.push(d);
                        s.push((b'0' + d) as char);
                    }
                    if rng.below(2) == 0 {
                        s.push(' ');
                    }
                    let expected = if whole_len > 24 || (whole_len == 0 && frac_len == 0) {
                        None
                    } else {
                        let w: i128 = if whole_len == 0 {
                            0
                        } else {
                            s.trim().split('.').next().unwrap().parse().unwrap()
                        };
                        let digit = |i: usize| frac.get(i).map(|&d| i128::from(d)).unwrap_or(0);
                        let mut c = w * 100 + digit(0) * 10 + digit(1);
                        if digit(2) >= 5 {
                            c += 1;
                        }
                        Some(c)
                    };
                    assert_eq!(cents(&s), expected, "case {case}: {s:?}");
                    continue;
                }
                _ => rng.bytes(20),
            };
            let s = String::from_utf8_lossy(&raw);
            if let Some(c) = cents(&s) {
                assert!(c >= 0, "case {case}: {s:?}");
                let t = s.trim();
                assert!(!t.is_empty() && t != ".", "case {case}: {s:?}");
                let mut parts = t.split('.');
                let whole = parts.next().unwrap();
                let frac = parts.next().unwrap_or("");
                assert!(parts.next().is_none(), "case {case}: {s:?}");
                assert!(whole.len() <= 24, "case {case}: {s:?}");
                assert!(
                    whole
                        .bytes()
                        .chain(frac.bytes())
                        .all(|b| b.is_ascii_digit()),
                    "case {case}: {s:?}"
                );
            }
        }
        for case in 0..cases(1_000) {
            let mut rng = Rng::for_case(0xCE276, case);
            let c = (rng.next() % 1_000_000_000_000_000_000) as i128;
            let text = fmt_cents(c);
            assert_eq!(cents(&text), Some(c), "case {case}: {text}");
            if c > 0 {
                assert_eq!(fmt_cents(-c), format!("-{text}"));
            }
        }
    }

    #[test]
    fn fuzz_dates_never_panic_and_stay_in_calendar_range() {
        use crate::fuzz::{cases, Rng};

        for case in 0..cases(2_000) {
            let mut rng = Rng::for_case(0xDA7E, case);
            let ts = match rng.below(5) {
                0 => i64::MIN,
                1 => i64::MAX,
                2 => -(rng.next() as i64),
                3 => rng.next() as i64,
                _ => (rng.below(4_000_000_000) as i64) - 1_000_000_000,
            };
            let tz = match rng.below(6) {
                0 => i64::MIN,
                1 => i64::MAX,
                2 => -14 * 60,
                3 => 14 * 60,
                _ => rng.next() as i64,
            };
            let (y, m, d) = local_date(ts, tz);
            assert!((1..=12).contains(&m), "case {case}");
            assert!((1..=31).contains(&d), "case {case}");
            assert_eq!(
                fmt_date(ts, tz, DateStyle::Iso),
                format!("{y:04}-{m:02}-{d:02}")
            );
            assert_eq!(month_key(ts, tz), format!("{y:04}-{m:02}"));
        }
    }

    #[test]
    fn dates_can_be_limited_and_currencies_are_listed_most_used_first() {
        let l = sample();
        let tz = 0;
        let first = fmt_date(l[0].at, tz, DateStyle::Iso);
        let kept: Vec<_> = l
            .iter()
            .filter(|x| in_range(x, tz, Some(&first), Some(&first)))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(
            currencies(&l),
            vec![("USD".to_string(), 2), ("EUR".to_string(), 1)]
        );
    }

    #[test]
    fn date_style_intl_local_date_tz_clamp_and_group_digits() {
        assert_eq!(DateStyle::parse(Some("intl")), DateStyle::Intl);
        assert_eq!(DateStyle::parse(Some("us")), DateStyle::Us);
        assert_eq!(DateStyle::parse(None), DateStyle::Iso);

        // 2026-11-28 23:30:00 UTC -> +60 min crosses into Nov 29; clamped at +14h max.
        let ts = 1_795_908_600i64;
        assert_eq!(local_date(ts, 0), (2026, 11, 28));
        assert_eq!(local_date(ts, 60), (2026, 11, 29));
        assert_eq!(local_date(ts, 14 * 60), local_date(ts, 24 * 60));
        assert_eq!(local_date(ts, -14 * 60), local_date(ts, -24 * 60));
        assert_eq!(fmt_date(ts, 0, DateStyle::Intl), "28/11/2026");

        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1_000), "1,000");
        assert_eq!(group_digits(12_345), "12,345");
        assert_eq!(group_digits(1_234_567), "1,234,567");
        assert_eq!(group_digits(-1_234_567), "-1,234,567");
    }

    #[test]
    fn rate_index_matches_linear_scan_on_ties_duplicates_overflows_and_window_edges() {
        let base = 1_795_300_000i64;
        let huge: i128 = 100_000_000_000_000_000_000_000;
        let unsorted_pts = vec![
            // Equidistant tie where later timestamp appears first in unsorted input.
            RatePoint {
                at: base + 100,
                currency: "usd".into(),
                cents_per_btc: 6_100_000,
            },
            RatePoint {
                at: base - 100,
                currency: "USD".into(),
                cents_per_btc: 6_200_000,
            },
            // Duplicate timestamps on the left with an overflowing rate first.
            RatePoint {
                at: base - 50,
                currency: "USD".into(),
                cents_per_btc: huge,
            },
            RatePoint {
                at: base - 50,
                currency: "USD".into(),
                cents_per_btc: 6_300_000,
            },
            RatePoint {
                at: base - 50,
                currency: "USD".into(),
                cents_per_btc: 6_400_000,
            },
            // Duplicate timestamps on the right with an overflowing rate first.
            RatePoint {
                at: base + 50,
                currency: "USD".into(),
                cents_per_btc: huge,
            },
            RatePoint {
                at: base + 50,
                currency: "USD".into(),
                cents_per_btc: 6_500_000,
            },
            // Exact timestamp with overflowing rate followed by two usable rates.
            RatePoint {
                at: base + 500,
                currency: "USD".into(),
                cents_per_btc: huge,
            },
            RatePoint {
                at: base + 500,
                currency: "USD".into(),
                cents_per_btc: 6_600_000,
            },
            RatePoint {
                at: base + 500,
                currency: "USD".into(),
                cents_per_btc: 6_700_000,
            },
            // Exact MAX_GAP_SECS boundary and 1 second beyond it.
            RatePoint {
                at: base + 10_000_000 + MAX_GAP_SECS,
                currency: "USD".into(),
                cents_per_btc: 6_800_000,
            },
            RatePoint {
                at: base + 20_000_000 + MAX_GAP_SECS + 1,
                currency: "USD".into(),
                cents_per_btc: 6_900_000,
            },
            // Another currency interspersed.
            RatePoint {
                at: base,
                currency: "EUR".into(),
                cents_per_btc: 5_500_000,
            },
        ];

        let line = |at: i64, sats: i64, kept: Option<(String, i128, i64)>| Line {
            at,
            sats,
            currency: None,
            value_cents: None,
            kept,
            description: format!("p-{at}-{sats}"),
            payee: String::new(),
            reference: format!("r-{at}"),
        };
        let test_lines = vec![
            line(base, 1_000, None),
            line(base, 2_100_000_000_000_000, None),
            line(base + 500, 2_100_000_000_000_000, None),
            line(base + 500, 1_000, None),
            line(base - 75, 2_100_000_000_000_000, None),
            line(base + 10_000_000, 10_000, None),
            line(base + 20_000_000, 10_000, None),
            line(base, 0, None),
            line(
                base,
                2_100_000_000_000_000,
                Some(("USD".into(), huge, base)),
            ),
        ];

        // Unsorted points: tie-breaking preserves first-match order of `points`.
        let idx_unsorted = RateIndex::from_points(&unsorted_pts);
        for cur in ["USD", "usd", "EUR", "GBP"] {
            for l in &test_lines {
                assert_eq!(
                    value_in(l, &unsorted_pts, cur),
                    idx_unsorted.value_in(l, cur),
                    "unsorted mismatch for {} in {cur}",
                    l.description
                );
            }
            assert_eq!(
                estimate_counts(&test_lines, &unsorted_pts, cur),
                idx_unsorted.estimate_counts(&test_lines, cur),
            );
            assert_eq!(
                quickbooks(&test_lines, &unsorted_pts, cur, -480, DateStyle::Us),
                idx_unsorted.quickbooks(&test_lines, cur, -480, DateStyle::Us),
            );
            assert_eq!(
                xero(&test_lines, &unsorted_pts, cur, 60, DateStyle::Intl),
                idx_unsorted.xero(&test_lines, cur, 60, DateStyle::Intl),
            );
            assert_eq!(
                monthly(&test_lines, &unsorted_pts, &[(base, 5_000)], cur, 0),
                idx_unsorted.monthly(&test_lines, &[(base, 5_000)], cur, 0),
            );
        }

        // Sorted merged_points: earlier timestamp wins equidistant ties.
        let sorted_pts = merged_points(&test_lines, &unsorted_pts);
        let idx_sorted = RateIndex::from_points(&sorted_pts);
        for cur in ["USD", "usd", "EUR", "GBP"] {
            for l in &test_lines {
                assert_eq!(
                    value_in(l, &sorted_pts, cur),
                    idx_sorted.value_in(l, cur),
                    "sorted mismatch for {} in {cur}",
                    l.description
                );
            }
        }
        // Explicitly verify equidistant tie on sorted points picks the earlier point.
        let tie_pts = merged_points(
            &[],
            &[
                RatePoint::from_text(base + 100, "USD", "61000.00").unwrap(),
                RatePoint::from_text(base - 100, "USD", "62000.00").unwrap(),
            ],
        );
        let tie_line = line(base, 10_000, None);
        let v_linear = value_in(&tie_line, &tie_pts, "USD").unwrap();
        let v_indexed = RateIndex::from_points(&tie_pts)
            .value_in(&tie_line, "USD")
            .unwrap();
        assert_eq!(v_linear, v_indexed);
        assert_eq!(v_indexed.basis, Basis::Nearest { secs: -100 });
        assert_eq!(v_indexed.rate_cents, Some(6_200_000));
    }

    #[test]
    fn fuzz_rate_index_matches_linear_scan_bit_for_bit() {
        use crate::fuzz::{cases, Rng};

        let base = 1_795_300_000i64;
        let huge: i128 = 100_000_000_000_000_000_000_000;
        let mut rng = Rng::for_case(0x10_10_10, 0);

        let mut raw_rates = Vec::new();
        let mut pts = Vec::new();
        for _ in 0..250 {
            let at = base + (rng.below(180) as i64) * 10;
            let cur = ["USD", "eur", "GBP"][rng.below(3) as usize];
            if rng.below(10) == 0 {
                let rate_str = "1000000000000000000000.00";
                raw_rates.push((at, cur.to_string(), rate_str.to_string()));
                pts.push(RatePoint::from_text(at, cur, rate_str).unwrap());
            } else {
                let dollars = 50_000 + rng.below(30_000);
                let c = rng.below(100);
                let rate_str = format!("{dollars}.{c:02}");
                raw_rates.push((at, cur.to_string(), rate_str.clone()));
                pts.push(RatePoint::from_text(at, cur, &rate_str).unwrap());
            }
        }

        let mut test_lines = Vec::new();
        let n_cases = cases(600) as usize;
        for i in 0..n_cases {
            let at = base + (rng.below(200) as i64) * 10 - 100;
            let sats = if rng.below(5) == 0 {
                2_100_000_000_000_000
            } else {
                1_000 + (rng.below(100_000) as i64)
            };
            let kept = if rng.below(6) == 0 {
                let c = ["USD", "EUR"][rng.below(2) as usize].to_string();
                let rate = if rng.below(4) == 0 { huge } else { 6_000_000 };
                Some((c, rate, at - 30))
            } else {
                None
            };
            test_lines.push(Line {
                at,
                sats,
                currency: None,
                value_cents: None,
                kept,
                description: format!("fuzz-{i}"),
                payee: String::new(),
                reference: format!("r-{i}"),
            });
        }

        let idx_unsorted = RateIndex::from_points(&pts);
        let merged = merged_points(&test_lines, &pts);
        let idx_merged = RateIndex::from_points(&merged);
        let idx_raw = RateIndex::from_raw_and_lines(&test_lines, &raw_rates);

        for cur in ["USD", "EUR", "GBP", "CAD"] {
            for l in &test_lines {
                assert_eq!(value_in(l, &pts, cur), idx_unsorted.value_in(l, cur));
                assert_eq!(value_in(l, &merged, cur), idx_merged.value_in(l, cur));
                assert_eq!(value_in(l, &merged, cur), idx_raw.value_in(l, cur));
            }
            assert_eq!(
                estimate_counts(&test_lines, &merged, cur),
                idx_raw.estimate_counts(&test_lines, cur)
            );
            assert_eq!(
                quickbooks(&test_lines, &merged, cur, 0, DateStyle::Iso),
                idx_raw.quickbooks(&test_lines, cur, 0, DateStyle::Iso)
            );
            assert_eq!(
                xero(&test_lines, &merged, cur, -300, DateStyle::Us),
                idx_raw.xero(&test_lines, cur, -300, DateStyle::Us)
            );
            assert_eq!(
                monthly(&test_lines, &merged, &[(base, 10_000)], cur, 60),
                idx_raw.monthly(&test_lines, &[(base, 10_000)], cur, 60)
            );
        }
    }

    #[test]
    fn lines_with_labels_matches_lines_with_label_map() {
        let mut labels = HashMap::new();
        labels.insert(
            "m1".to_string(),
            (Some("7".to_string()), Some("Sam, \"Plumbing\"".to_string())),
        );
        labels.insert("e1".to_string(), (None, Some("Eva".to_string())));
        let invs = vec![
            inv(
                "w1",
                25_000,
                25_000,
                Some(("USD", "16.75", "67000.00")),
                1_795_000_000,
            ),
            inv(
                "m1",
                10_000,
                10_000,
                Some(("USD", "6.70", "67000.00")),
                1_795_100_000,
            ),
            inv(
                "e1",
                30_000,
                30_000,
                Some(("EUR", "18.60", "62000.00")),
                1_795_200_000,
            ),
            inv(
                "z1",
                5_000,
                0,
                Some(("USD", "3.35", "67000.00")),
                1_795_400_000,
            ),
        ];
        let rows: Vec<_> = invs
            .iter()
            .cloned()
            .map(|i| {
                let (n, c) = labels.get(&i.id).cloned().unwrap_or((None, None));
                (i, n, c)
            })
            .collect();
        assert_eq!(lines(&invs, &labels), lines_with_labels(&rows));
    }

    #[test]
    fn rate_index_scales_to_large_histories_and_matches_free_functions() {
        let base = 1_750_000_000i64;
        let currencies = ["USD", "EUR", "GBP"];
        let mut raw_rates = Vec::with_capacity(15_000);
        let mut pts = Vec::with_capacity(15_000);
        for i in 0..15_000i64 {
            let at = base + i * 600;
            let cur = currencies[(i as usize) % currencies.len()];
            let rate = format!("{}.00", 60_000 + (i % 5_000));
            pts.push(RatePoint::from_text(at, cur, &rate).unwrap());
            raw_rates.push((at, cur.to_string(), rate));
        }
        let mut test_lines = Vec::with_capacity(2_000);
        for i in 0..2_000i64 {
            let at = base + i * 4_500 + 123;
            test_lines.push(Line {
                at,
                sats: 10_000 + i,
                currency: None,
                value_cents: None,
                kept: None,
                description: format!("Bitcoin payment, order wc-{i} ({} sats)", 10_000 + i),
                payee: String::new(),
                reference: format!("wc-{i}"),
            });
        }
        let merged = merged_points(&test_lines, &pts);
        let idx = RateIndex::from_raw_and_lines(&test_lines, &raw_rates);
        for cur in currencies {
            let counts = idx.estimate_counts(&test_lines, cur);
            assert_eq!(counts, (2_000, 0));
            assert_eq!(counts, estimate_counts(&test_lines, &merged, cur));
        }
        // Spot-check first and last lines against linear scan `value_in`.
        assert_eq!(
            value_in(&test_lines[0], &merged, "USD"),
            idx.value_in(&test_lines[0], "USD")
        );
        assert_eq!(
            value_in(test_lines.last().unwrap(), &merged, "EUR"),
            idx.value_in(test_lines.last().unwrap(), "EUR")
        );
    }
}
