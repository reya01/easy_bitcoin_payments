//! `GET /api/v1/admin/exports/…` — the accounting files (see `crate::accounting`).
//! Signed-in session (or the admin token), read only. The older CSV downloads
//! (`/api/v1/invoices.csv`, `/api/v1/admin/settlements.csv`) are unchanged.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::params;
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
    transfers: Vec<(i64, i64)>,
    raw_rates: Vec<(i64, String, String)>,
    truncated: bool,
}

/// What the files are made from: the payments, the transfers to the owner's own
/// wallet that went out, and every bitcoin price on record (indexed by currency
/// to estimate a value for a payment that was not priced in the chosen currency).
struct Loaded {
    lines: Vec<Line>,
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
    from_ts: Option<i64>,
    to_ts: Option<i64>,
    include_transfers: bool,
) -> Result<RawLoaded, AppError> {
    let cap = crate::invoice::EXPORT_MAX_ROWS;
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
    args.push(Box::new(cap.saturating_add(1)));
    sql.push_str(&format!(
        " ORDER BY COALESCE(paid_at, created_at) ASC, id LIMIT ?{}",
        args.len()
    ));
    let arg_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|a| a.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let mut invoice_rows = stmt
        .query_map(arg_refs.as_slice(), |row| {
            Ok((
                crate::invoice::row_to_invoice(row)?,
                row.get::<_, Option<String>>("invoice_number")?,
                row.get::<_, Option<String>>("customer_name")?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let truncated = (invoice_rows.len() as i64) > cap;
    if truncated {
        invoice_rows.truncate(cap as usize);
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
        t_sql.push_str(" ORDER BY created_at ASC");
        let t_refs: Vec<&dyn rusqlite::ToSql> = t_args.iter().map(|a| a.as_ref()).collect();
        let mut stmt = conn.prepare(&t_sql)?;
        let rows = stmt
            .query_map(t_refs.as_slice(), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    } else {
        Vec::new()
    };

    // Every price on record, from any invoice (paid or not) and any
    // transfer: when it was quoted, the currency, and the price per bitcoin.
    let mut raw_rates = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT COALESCE(rate_locked_at, created_at), fiat_currency, rate FROM invoices
         WHERE rate IS NOT NULL AND fiat_currency IS NOT NULL
         ORDER BY COALESCE(rate_locked_at, created_at) ASC, id LIMIT ?1",
    )?;
    for row in stmt.query_map(params![crate::invoice::EXPORT_MAX_ROWS], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        raw_rates.push(row?);
    }
    let mut stmt = conn.prepare(
        "SELECT created_at, fiat_currency, rate FROM settlements
         WHERE rate IS NOT NULL AND fiat_currency IS NOT NULL
         ORDER BY created_at ASC, id LIMIT ?1",
    )?;
    for row in stmt.query_map(params![crate::invoice::EXPORT_MAX_ROWS], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        raw_rates.push(row?);
    }

    Ok(RawLoaded {
        invoice_rows,
        transfers,
        raw_rates,
        truncated,
    })
}

async fn load_raw(
    state: &AppState,
    from_ts: Option<i64>,
    to_ts: Option<i64>,
    include_transfers: bool,
) -> Result<RawLoaded, AppError> {
    state
        .db
        .call(move |conn| query_raw(conn, from_ts, to_ts, include_transfers))
        .await
}

fn build_loaded(mut raw: RawLoaded, live_mode: bool) -> Loaded {
    if live_mode {
        raw.invoice_rows.retain(|(inv, _, _)| {
            (!inv.metadata_json.contains("\"test\"") && !inv.metadata_json.contains("\\u"))
                || !crate::invoice::is_test_invoice(&inv.metadata_json)
        });
    }
    let lines = accounting::lines_with_labels(&raw.invoice_rows);
    let rates = RateIndex::from_raw_and_lines(&lines, &raw.raw_rates);
    Loaded {
        lines,
        transfers: raw.transfers,
        rates,
        truncated: raw.truncated,
    }
}

fn valid_day(s: &Option<String>) -> Result<Option<&str>, AppError> {
    match s.as_deref().filter(|d| !d.is_empty()) {
        None => Ok(None),
        Some(d) if chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok() => Ok(Some(d)),
        Some(_) => Err(AppError::BadRequest(
            "dates must look like 2026-11-28".into(),
        )),
    }
}

fn currency_of(q: &ExportQuery, lines: &[Line]) -> Result<String, AppError> {
    let c = q
        .currency
        .clone()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| {
            accounting::currencies(lines)
                .first()
                .map(|(c, _)| c.clone())
        })
        .unwrap_or_else(|| "USD".to_string())
        .trim()
        .to_ascii_uppercase();
    if c.len() != 3 || !c.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(AppError::BadRequest(
            "the currency must be a three-letter code like USD".into(),
        ));
    }
    Ok(c)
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
    let raw = load_raw(&state, None, None, false).await?;
    let body = tokio::task::spawn_blocking(move || {
        let Loaded {
            lines,
            rates,
            truncated,
            ..
        } = build_loaded(raw, live_mode);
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
    let from = valid_day(&q.from)?.map(str::to_owned);
    let to = valid_day(&q.to)?.map(str::to_owned);
    let tz = q.tz.unwrap_or(0).clamp(-14 * 60, 14 * 60);
    let style = DateStyle::parse(q.dates.as_deref());
    let (from_ts, to_ts) = coarse_bounds(from.as_deref(), to.as_deref());
    let live_mode = state.config.mode == "live";
    let include_transfers = kind == "monthly.csv";
    let raw = load_raw(&state, from_ts, to_ts, include_transfers).await?;
    let rendered = tokio::task::spawn_blocking(move || {
        let Loaded {
            lines: all,
            transfers,
            rates,
            truncated,
        } = build_loaded(raw, live_mode);
        let currency = currency_of(&q, &all)?;
        let from_ref = from.as_deref();
        let to_ref = to.as_deref();
        let lines: Vec<Line> = if from_ref.is_none() && to_ref.is_none() {
            all
        } else {
            all.into_iter()
                .filter(|l| accounting::in_range(l, tz, from_ref, to_ref))
                .collect()
        };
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

    #[tokio::test]
    async fn query_raw_reads_inline_labels_and_build_loaded_filters_test_invoices_in_live_mode() {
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
            // Paid test invoice that live mode must omit.
            invoice::insert(
                conn,
                &NewInvoice {
                    id: "inv-test".into(),
                    store_id: s.id,
                    order_id: None,
                    amount_sats: 5_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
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
            .call(|conn| query_raw(conn, None, None, false))
            .await
            .unwrap();
        assert!(raw_live.transfers.is_empty());
        let loaded_live = build_loaded(raw_live, true);
        assert_eq!(loaded_live.lines.len(), 1);
        assert_eq!(loaded_live.lines[0].payee, "Sam");
        assert_eq!(loaded_live.lines[0].reference, "INV-9");
        assert!(loaded_live.lines[0].description.contains("invoice INV-9"));

        let raw_test = db
            .call(|conn| query_raw(conn, None, None, false))
            .await
            .unwrap();
        let loaded_test = build_loaded(raw_test, false);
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
}
