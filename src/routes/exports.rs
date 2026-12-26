//! `GET /api/v1/admin/exports/…` — the accounting files (see `crate::accounting`).
//! Signed-in session (or the admin token), read only. The older CSV downloads
//! (`/api/v1/invoices.csv`, `/api/v1/admin/settlements.csv`) are unchanged.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::accounting::{self, DateStyle, Line, RateIndex};
use crate::error::AppError;
use crate::routes::AppState;

#[derive(Debug, Default, serde::Deserialize)]
pub struct ExportQuery {
    /// The currency the amounts are in (for example `USD`).
    pub currency: Option<String>,
    /// `iso` (default), `us` or `intl`.
    pub dates: Option<String>,
    /// Minutes east of UTC of the owner's own clock (the page sends it).
    pub tz: Option<i64>,
    /// First and last day to include, `YYYY-MM-DD`, in the owner's time.
    pub from: Option<String>,
    pub to: Option<String>,
}

/// Raw database rows loaded under the SQLite connection lock. All JSON parsing,
/// rate indexing, sorting, and CSV rendering happen after the lock is released
/// so large exports never stall checkouts or payment watcher ticks.
struct RawLoaded {
    invoice_rows: Vec<(crate::models::Invoice, Option<String>, Option<String>)>,
    fallback_currencies: std::collections::HashMap<String, usize>,
    transfers: Vec<(i64, i64)>,
    raw_rates: Vec<(i64, String, String)>,
    truncated: bool,
}

/// What the files are made from: the payments, the transfers to the owner's own
/// wallet that went out, and every bitcoin price on record (indexed by currency
/// to estimate a value for a payment that was not priced in the chosen currency).
struct Loaded {
    lines: Vec<Line>,
    fallback_currencies: std::collections::HashMap<String, usize>,
    transfers: Vec<(i64, i64)>,
    rates: RateIndex,
    truncated: bool,
}

struct RenderedFile {
    csv: String,
    currency: String,
    name: &'static str,
    counts: Option<(usize, usize, usize)>,
    truncated: bool,
}

fn is_test_metadata(metadata_json: &str) -> bool {
    (metadata_json.contains("\"test\"") || metadata_json.contains("\\u"))
        && crate::invoice::is_test_invoice(metadata_json)
}

/// Coarse UTC timestamp bounds for a local `from`/`to` date filter (`YYYY-MM-DD`).
/// Widened by ±14 hours (the full range of valid UTC offsets) so SQL pre-filtering
/// never drops any row that `accounting::in_range` would keep for any `tz`.
fn coarse_bounds(from: Option<&str>, to: Option<&str>) -> (Option<i64>, Option<i64>) {
    const MAX_TZ_SECS: i64 = 14 * 3600;
    let from_ts = from.and_then(|d| {
        chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
            .ok()
            .and_then(|nd| nd.and_hms_opt(0, 0, 0))
            .map(|dt| dt.and_utc().timestamp().saturating_sub(MAX_TZ_SECS))
    });
    let to_ts = to.and_then(|d| {
        chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
            .ok()
            .and_then(|nd| nd.and_hms_opt(23, 59, 59))
            .map(|dt| dt.and_utc().timestamp().saturating_add(MAX_TZ_SECS))
    });
    (from_ts, to_ts)
}

fn query_raw(
    conn: &rusqlite::Connection,
    live_mode: bool,
    tz: i64,
    from: Option<&str>,
    to: Option<&str>,
    include_transfers: bool,
) -> Result<RawLoaded, AppError> {
    let cap = crate::invoice::EXPORT_MAX_ROWS as usize;
    let (from_ts, to_ts) = coarse_bounds(from, to);

    let mut sql = String::from("SELECT * FROM invoices WHERE paid_sats > 0");
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(lo) = from_ts {
        args.push(Box::new(lo));
        sql.push_str(&format!(
            " AND COALESCE(paid_at, created_at) >= ?{}",
            args.len()
        ));
    }
    if let Some(hi) = to_ts {
        args.push(Box::new(hi));
        sql.push_str(&format!(
            " AND COALESCE(paid_at, created_at) <= ?{}",
            args.len()
        ));
    }
    sql.push_str(" ORDER BY COALESCE(paid_at, created_at) ASC, id");
    let arg_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|a| a.as_ref()).collect();
    let mut invoice_rows = Vec::new();
    let mut fallback_currencies: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut truncated = false;
    {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(arg_refs.as_slice(), |row| {
            Ok((
                crate::invoice::row_to_invoice(row)?,
                row.get::<_, Option<String>>("invoice_number")?,
                row.get::<_, Option<String>>("customer_name")?,
            ))
        })?;
        for row in rows {
            let (inv, number, name) = row?;
            if live_mode && is_test_metadata(&inv.metadata_json) {
                continue;
            }
            if from.is_some() || to.is_some() {
                let at = inv.paid_at.unwrap_or(inv.created_at);
                let day = accounting::fmt_date(at, tz, DateStyle::Iso);
                let inside =
                    from.is_none_or(|f| day.as_str() >= f) && to.is_none_or(|t| day.as_str() <= t);
                if !inside {
                    if let Some(cur) = inv
                        .fiat_currency
                        .as_deref()
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                    {
                        *fallback_currencies
                            .entry(cur.to_ascii_uppercase())
                            .or_insert(0) += 1;
                    }
                    continue;
                }
            }
            if invoice_rows.len() >= cap {
                truncated = true;
                break;
            }
            invoice_rows.push((inv, number, name));
        }
    }

    let transfers = if include_transfers {
        let mut t_sql = String::from(
            "SELECT created_at, amount_sats FROM settlements
             WHERE kind LIKE 'sweep%' AND status IN ('broadcast', 'done', 'confirmed')",
        );
        let mut t_args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(lo) = from_ts {
            t_args.push(Box::new(lo));
            t_sql.push_str(&format!(" AND created_at >= ?{}", t_args.len()));
        }
        if let Some(hi) = to_ts {
            t_args.push(Box::new(hi));
            t_sql.push_str(&format!(" AND created_at <= ?{}", t_args.len()));
        }
        t_args.push(Box::new(crate::invoice::EXPORT_MAX_ROWS.saturating_add(1)));
        t_sql.push_str(&format!(" ORDER BY created_at ASC LIMIT ?{}", t_args.len()));
        let t_refs: Vec<&dyn rusqlite::ToSql> = t_args.iter().map(|a| a.as_ref()).collect();
        let mut stmt = conn.prepare(&t_sql)?;
        let mut rows = stmt
            .query_map(t_refs.as_slice(), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.len() > cap {
            truncated = true;
            rows.truncate(cap);
        }
        rows
    } else {
        Vec::new()
    };

    // Every price on record within the requested period (± MAX_GAP_SECS so
    // nearest-rate lookups and est_price parity hold across period boundaries),
    // excluding test invoices in live mode so test rates never leak into live
    // valuations.
    let rate_lo = from_ts.map(|lo| lo.saturating_sub(accounting::MAX_GAP_SECS));
    let rate_hi = to_ts.map(|hi| hi.saturating_add(accounting::MAX_GAP_SECS));
    let mut raw_rates = Vec::new();
    {
        let mut r_sql = String::from(
            "SELECT COALESCE(rate_locked_at, created_at), created_at, paid_sats, fiat_currency, rate, metadata_json
             FROM invoices
             WHERE ((rate IS NOT NULL AND fiat_currency IS NOT NULL)
                    OR (paid_sats > 0 AND (instr(metadata_json, 'est_price') > 0 OR instr(metadata_json, '\\u') > 0)))",
        );
        let mut r_args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(lo) = rate_lo {
            r_args.push(Box::new(lo));
            r_sql.push_str(&format!(
                " AND COALESCE(rate_locked_at, created_at) >= ?{}",
                r_args.len()
            ));
        }
        if let Some(hi) = rate_hi {
            r_args.push(Box::new(hi));
            r_sql.push_str(&format!(
                " AND COALESCE(rate_locked_at, created_at) <= ?{}",
                r_args.len()
            ));
        }
        r_sql.push_str(" ORDER BY COALESCE(rate_locked_at, created_at) ASC, id");
        let r_refs: Vec<&dyn rusqlite::ToSql> = r_args.iter().map(|a| a.as_ref()).collect();
        let mut stmt = conn.prepare(&r_sql)?;
        let mut count = 0usize;
        let rows = stmt.query_map(r_refs.as_slice(), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        for row in rows {
            let (at, created_at, paid_sats, fiat_currency, rate, metadata_json) = row?;
            if live_mode && is_test_metadata(&metadata_json) {
                continue;
            }
            if let (Some(cur), Some(r)) = (fiat_currency, rate) {
                raw_rates.push((at, cur, r));
                count += 1;
                if count >= cap {
                    break;
                }
            }
            if paid_sats > 0 {
                if let Some(kept) = accounting::kept_price_raw(&metadata_json, created_at) {
                    raw_rates.push(kept);
                    count += 1;
                    if count >= cap {
                        break;
                    }
                }
            }
        }
    }
    {
        let mut s_sql = String::from(
            "SELECT created_at, fiat_currency, rate FROM settlements
             WHERE rate IS NOT NULL AND fiat_currency IS NOT NULL",
        );
        let mut s_args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(lo) = rate_lo {
            s_args.push(Box::new(lo));
            s_sql.push_str(&format!(" AND created_at >= ?{}", s_args.len()));
        }
        if let Some(hi) = rate_hi {
            s_args.push(Box::new(hi));
            s_sql.push_str(&format!(" AND created_at <= ?{}", s_args.len()));
        }
        s_args.push(Box::new(crate::invoice::EXPORT_MAX_ROWS));
        s_sql.push_str(&format!(
            " ORDER BY created_at ASC, id LIMIT ?{}",
            s_args.len()
        ));
        let s_refs: Vec<&dyn rusqlite::ToSql> = s_args.iter().map(|a| a.as_ref()).collect();
        let mut stmt = conn.prepare(&s_sql)?;
        for row in stmt.query_map(s_refs.as_slice(), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            raw_rates.push(row?);
        }
    }

    Ok(RawLoaded {
        invoice_rows,
        fallback_currencies,
        transfers,
        raw_rates,
        truncated,
    })
}

async fn load_raw(
    state: &AppState,
    live_mode: bool,
    tz: i64,
    from: Option<String>,
    to: Option<String>,
    include_transfers: bool,
) -> Result<RawLoaded, AppError> {
    state
        .db
        .call(move |conn| {
            query_raw(
                conn,
                live_mode,
                tz,
                from.as_deref(),
                to.as_deref(),
                include_transfers,
            )
        })
        .await
}

fn build_loaded(raw: RawLoaded) -> Loaded {
    let lines = accounting::lines_with_labels(&raw.invoice_rows);
    let rates = RateIndex::from_raw_and_lines(&lines, &raw.raw_rates);
    Loaded {
        lines,
        fallback_currencies: raw.fallback_currencies,
        transfers: raw.transfers,
        rates,
        truncated: raw.truncated,
    }
}

fn valid_day(s: &Option<String>) -> Result<Option<String>, AppError> {
    use chrono::Datelike;
    match s.as_deref().filter(|d| !d.is_empty()) {
        None => Ok(None),
        Some(d) => {
            let parsed = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .map_err(|_| AppError::BadRequest("dates must look like 2026-11-28".into()))?;
            let year = parsed.year();
            if !(0..=9999).contains(&year) {
                return Err(AppError::BadRequest(
                    "dates must look like 2026-11-28".into(),
                ));
            }
            Ok(Some(format!(
                "{:04}-{:02}-{:02}",
                year,
                parsed.month(),
                parsed.day()
            )))
        }
    }
}

fn validate_explicit_currency(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(raw) = raw.map(str::trim).filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    let c = raw.to_ascii_uppercase();
    if c.len() != 3 || !c.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(AppError::BadRequest(
            "the currency must be a three-letter code like USD".into(),
        ));
    }
    Ok(Some(c))
}

fn default_currency(
    lines: &[Line],
    fallback_currencies: &std::collections::HashMap<String, usize>,
) -> String {
    if let Some((code, _)) = accounting::currencies(lines).first() {
        return code.clone();
    }
    let mut fallback: Vec<(&String, &usize)> = fallback_currencies.iter().collect();
    fallback.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    if let Some((code, _)) = fallback.first() {
        if code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) {
            return (*code).clone();
        }
    }
    "USD".to_string()
}

/// `GET /api/v1/admin/exports/summary` — what the files will hold: the currencies
/// to choose from (the ones payments were priced in, most used first, and USD), how
/// many payments each would have to estimate or leave out, and how many have no
/// price kept.
pub async fn summary(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    super::admin::authorize(&state, &headers).await?;
    let live_mode = state.config.mode == "live";
    let raw = load_raw(&state, live_mode, 0, None, None, false).await?;
    let body = tokio::task::spawn_blocking(move || {
        let Loaded {
            lines,
            rates,
            truncated,
            ..
        } = build_loaded(raw);
        let without_price = lines.iter().filter(|l| l.value_cents.is_none()).count();
        let mut menu = accounting::currencies(&lines);
        if !menu.iter().any(|(c, _)| c == "USD") {
            menu.push(("USD".to_string(), 0));
        }
        let currencies: Vec<Value> = menu
            .into_iter()
            .map(|(c, n)| {
                let (estimated, not_valued) = rates.estimate_counts(&lines, &c);
                json!({
                    "code": c,
                    "payments": n,
                    "estimated": estimated,
                    "not_valued": not_valued,
                })
            })
            .collect();
        json!({
            "payments": lines.len(),
            "currencies": currencies,
            "without_price": without_price,
            "truncated": truncated,
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("export summary task failed: {e}")))?;
    Ok(Json(body))
}

/// `GET /api/v1/admin/exports/{kind}` with kind `quickbooks.csv`, `xero.csv` or `monthly.csv`.
pub async fn file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, AppError> {
    use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
    super::admin::authorize(&state, &headers).await?;
    if !matches!(kind.as_str(), "quickbooks.csv" | "xero.csv" | "monthly.csv") {
        return Err(AppError::NotFound);
    }
    let explicit_currency = validate_explicit_currency(q.currency.as_deref())?;
    let from = valid_day(&q.from)?;
    let to = valid_day(&q.to)?;
    let tz = q.tz.unwrap_or(0).clamp(-14 * 60, 14 * 60);
    let style = DateStyle::parse(q.dates.as_deref());
    let live_mode = state.config.mode == "live";
    let include_transfers = kind == "monthly.csv";
    let raw = load_raw(
        &state,
        live_mode,
        tz,
        from.clone(),
        to.clone(),
        include_transfers,
    )
    .await?;
    let rendered = tokio::task::spawn_blocking(move || {
        let Loaded {
            lines,
            fallback_currencies,
            transfers,
            rates,
            truncated,
        } = build_loaded(raw);
        let currency =
            explicit_currency.unwrap_or_else(|| default_currency(&lines, &fallback_currencies));
        let from_ref = from.as_deref();
        let to_ref = to.as_deref();
        let (csv, name, counts) = match kind.as_str() {
            "quickbooks.csv" => {
                let m = rates.quickbooks(&lines, &currency, tz, style);
                let counts = (m.included, m.estimated, m.without_price);
                (m.csv, "ebp-quickbooks", Some(counts))
            }
            "xero.csv" => {
                let m = rates.xero(&lines, &currency, tz, style);
                let counts = (m.included, m.estimated, m.without_price);
                (m.csv, "ebp-xero", Some(counts))
            }
            "monthly.csv" => {
                let transfers: Vec<(i64, i64)> = if from_ref.is_none() && to_ref.is_none() {
                    transfers
                } else {
                    transfers
                        .into_iter()
                        .filter(|(at, _)| {
                            let day = accounting::fmt_date(*at, tz, DateStyle::Iso);
                            from_ref.is_none_or(|f| day.as_str() >= f)
                                && to_ref.is_none_or(|t| day.as_str() <= t)
                        })
                        .collect()
                };
                (
                    rates.monthly(&lines, &transfers, &currency, tz),
                    "ebp-monthly-statement",
                    None,
                )
            }
            _ => return Err(AppError::NotFound),
        };
        Ok::<_, AppError>(RenderedFile {
            csv,
            currency,
            name,
            counts,
            truncated,
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("export file task failed: {e}")))??;
    let disposition = format!(
        "attachment; filename=\"{}-{}.csv\"",
        rendered.name,
        rendered.currency.to_ascii_lowercase()
    );
    let mut resp = (
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (CONTENT_DISPOSITION, disposition),
            (CACHE_CONTROL, "no-store".to_string()),
        ],
        rendered.csv,
    )
        .into_response();
    if let Some((included, estimated, without_price)) = rendered.counts {
        // How many are estimates, and how many have no value, so the page can say so.
        let h = resp.headers_mut();
        for (k, v) in [
            ("x-ebp-included", included),
            ("x-ebp-estimated", estimated),
            ("x-ebp-without-price", without_price),
        ] {
            if let Ok(v) = axum::http::HeaderValue::from_str(&v.to_string()) {
                h.insert(k, v);
            }
        }
    }
    if rendered.truncated {
        resp.headers_mut().insert(
            "x-ebp-truncated",
            axum::http::HeaderValue::from_static("true"),
        );
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::invoice::{self, NewInvoice};
    use rusqlite::params;

    #[test]
    fn valid_day_normalizes_single_digit_dates_and_rejects_out_of_range_years() {
        assert_eq!(valid_day(&None).unwrap(), None);
        assert_eq!(valid_day(&Some(String::new())).unwrap(), None);
        assert_eq!(
            valid_day(&Some("2026-2-1".into())).unwrap().as_deref(),
            Some("2026-02-01")
        );
        assert_eq!(
            valid_day(&Some("2026-11-28".into())).unwrap().as_deref(),
            Some("2026-11-28")
        );
        assert!(valid_day(&Some("10000-01-01".into())).is_err());
        assert!(valid_day(&Some("-0001-01-01".into())).is_err());
        assert!(valid_day(&Some("not-a-date".into())).is_err());
    }

    #[tokio::test]
    async fn query_raw_reads_inline_labels_and_filters_test_invoices_and_rates_in_live_mode() {
        let db = Db::open(":memory:").unwrap();
        let at = 1_795_000_000i64;
        db.call(move |conn| {
            let (s, _, _) = crate::store::create(conn, "Shop", None)?;
            // Paid invoice with owner-chosen number and customer name.
            invoice::insert(
                conn,
                &NewInvoice {
                    id: "inv-real".into(),
                    store_id: s.id.clone(),
                    order_id: Some("wc-1".into()),
                    amount_sats: 10_000,
                    fiat_currency: Some("USD".into()),
                    fiat_amount: Some("6.70".into()),
                    rate: Some("67000.00".into()),
                    rate_source: None,
                    rate_locked_at: Some(at),
                    ark_address: "ark1qreal".into(),
                    expires_at: at + 1200,
                    confs_required: 1,
                    metadata_json: "{}".into(),
                },
            )?;
            conn.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 10000, paid_at = ?1,
                 invoice_number = 'INV-9', customer_name = 'Sam' WHERE id = 'inv-real'",
                params![at],
            )?;
            // Paid test invoice with a bogus EUR rate that live mode must omit
            // from BOTH invoice_rows and raw_rates.
            invoice::insert(
                conn,
                &NewInvoice {
                    id: "inv-test".into(),
                    store_id: s.id,
                    order_id: None,
                    amount_sats: 5_000,
                    fiat_currency: Some("EUR".into()),
                    fiat_amount: Some("1.00".into()),
                    rate: Some("999999.00".into()),
                    rate_source: None,
                    rate_locked_at: Some(at + 60),
                    ark_address: "ark1qtest".into(),
                    expires_at: at + 1200,
                    confs_required: 1,
                    metadata_json: r#"{"test":true}"#.into(),
                },
            )?;
            conn.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 5000, paid_at = ?1
                 WHERE id = 'inv-test'",
                params![at + 60],
            )?;
            Ok(())
        })
        .await
        .unwrap();

        let raw_live = db
            .call(|conn| query_raw(conn, true, 0, None, None, false))
            .await
            .unwrap();
        assert!(raw_live.transfers.is_empty());
        assert!(
            raw_live.raw_rates.iter().all(|(_, cur, _)| cur != "EUR"),
            "test-invoice rates must not leak into live mode: {:?}",
            raw_live.raw_rates
        );
        let loaded_live = build_loaded(raw_live);
        assert_eq!(loaded_live.lines.len(), 1);
        assert_eq!(loaded_live.lines[0].payee, "Sam");
        assert_eq!(loaded_live.lines[0].reference, "INV-9");
        assert!(loaded_live.lines[0].description.contains("invoice INV-9"));

        let raw_test = db
            .call(|conn| query_raw(conn, false, 0, None, None, false))
            .await
            .unwrap();
        let loaded_test = build_loaded(raw_test);
        assert_eq!(loaded_test.lines.len(), 2);
        let xero = loaded_test
            .rates
            .xero(&loaded_test.lines, "USD", 0, DateStyle::Iso);
        assert_eq!(
            (xero.included, xero.estimated, xero.without_price),
            (2, 1, 0)
        );
        assert!(xero.csv.contains(",Sam,"));
        assert!(xero.csv.contains(",INV-9\r\n"));
    }

    #[tokio::test]
    async fn query_raw_keeps_est_price_within_max_gap_outside_date_range() {
        let db = Db::open(":memory:").unwrap();
        // 2026-11-20 12:00:00 UTC
        let day_in_range = 1_795_176_000i64;
        // 48 hours earlier (outside the ±14h coarse window, inside 72h MAX_GAP_SECS)
        let two_days_earlier = day_in_range - 48 * 3600;
        db.call(move |conn| {
            let (s, _, _) = crate::store::create(conn, "Shop", None)?;
            // Earlier sats-only paid invoice carrying an est_price quote.
            invoice::insert(
                conn,
                &NewInvoice {
                    id: "inv-early".into(),
                    store_id: s.id.clone(),
                    order_id: None,
                    amount_sats: 10_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qearly".into(),
                    expires_at: two_days_earlier + 1200,
                    confs_required: 1,
                    metadata_json: format!(
                        r#"{{"est_price":{{"currency":"USD","rate":"80000.00","at":{two_days_earlier}}}}}"#
                    ),
                },
            )?;
            conn.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 10000, paid_at = ?1, created_at = ?1
                 WHERE id = 'inv-early'",
                params![two_days_earlier],
            )?;
            // In-range sats-only paid invoice with no rate of its own.
            invoice::insert(
                conn,
                &NewInvoice {
                    id: "inv-range".into(),
                    store_id: s.id,
                    order_id: None,
                    amount_sats: 10_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qrange".into(),
                    expires_at: day_in_range + 1200,
                    confs_required: 1,
                    metadata_json: "{}".into(),
                },
            )?;
            conn.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 10000, paid_at = ?1, created_at = ?1
                 WHERE id = 'inv-range'",
                params![day_in_range],
            )?;
            Ok(())
        })
        .await
        .unwrap();

        let target_day = accounting::fmt_date(day_in_range, 0, DateStyle::Iso);
        let raw = db
            .call(move |conn| query_raw(conn, true, 0, Some(&target_day), Some(&target_day), false))
            .await
            .unwrap();
        let loaded = build_loaded(raw);
        assert_eq!(loaded.lines.len(), 1);
        let valued = loaded
            .rates
            .value_in(&loaded.lines[0], "USD")
            .expect("est_price 48h outside [from, to] must still value in-range payment");
        assert_eq!(valued.cents, 800);
    }
}
