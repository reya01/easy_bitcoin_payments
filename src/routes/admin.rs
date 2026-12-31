//! Operator status endpoint (beta hardening).
//!
//! `GET /api/v1/admin/status` — authenticated with `EBP_ADMIN_TOKEN`
//! (`Authorization: Bearer <admin token>`), NOT a store API key. When no admin
//! token is configured the endpoint does not exist (404). It answers the
//! questions an operator has that the public `/health` deliberately must not:
//! how much is in the till, is anything waiting for the merchant (late
//! payments, failed webhooks).
//!
//! Wallet figures come from barkd on a best-effort basis: any failure is
//! reported in `wallet.error` and the DB-derived counters are still returned.

use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::routes::AppState;
use crate::util::to_rfc3339;
use crate::wallet::barkd::BarkdClient;

pub(crate) async fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), AppError> {
    // A signed-in browser session may read the status (GET only).
    if let Some(token) = crate::admin_auth::token_from_headers(
        headers,
        crate::admin_auth::is_secure(&state.config.public_base_url),
    ) {
        let live = state
            .db
            .call(move |c| crate::admin_auth::lookup_session(c, &token))
            .await?;
        if live.is_some() {
            return Ok(());
        }
    }
    // Endpoint is invisible unless an admin token is configured.
    let Some(expected) = state
        .config
        .admin_token
        .as_deref()
        .filter(|t| !t.is_empty())
    else {
        return Err(AppError::NotFound);
    };
    let supplied = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if crate::auth::ct_eq(expected, supplied) {
        Ok(())
    } else {
        Err(AppError::Unauthorized)
    }
}

/// Extractor verifying read-only owner/admin access BEFORE typed `Query<T>`
/// extraction runs, so unauthenticated requests with malformed query params
/// return `401`/`404` (refunding `cred_global` and charging `forged_per_ip`)
/// instead of `400 Bad Request`.
pub(crate) struct AdminReadAuth;

impl axum::extract::FromRequestParts<AppState> for AdminReadAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        authorize(state, &parts.headers).await?;
        Ok(Self)
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct SettlementsQuery {
    /// `transfers` (money sent to the owner) or `upkeep` (renewals and tidy-ups).
    pub group: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// Newest timestamp of any completed transfer (`sweep*` with status broadcast,
/// done, or confirmed). A `waiting` transfer is `sent_later` iff a completed
/// transfer exists with a strictly newer `created_at` — equivalent to
/// `created_at < latest_completed_sweep_at`, computed once via
/// `idx_settlements_created` instead of a per-row correlated `EXISTS` scan.
fn latest_completed_sweep_at(conn: &rusqlite::Connection) -> Result<Option<i64>, rusqlite::Error> {
    conn.query_row(
        "SELECT created_at FROM settlements
         WHERE kind LIKE 'sweep%'
           AND status IN ('broadcast', 'done', 'confirmed')
         ORDER BY created_at DESC LIMIT 1",
        [],
        |r| r.get::<_, i64>(0),
    )
    .optional()
}

/// Map a row from the `settlements` list queries into its admin JSON object.
fn map_settlement_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let kind = row.get::<_, String>(0)?;
    let destination = row.get::<_, Option<String>>(2)?;
    let detail = row.get::<_, Option<String>>(4)?;
    let txid = offboard_txid(detail.as_deref());
    let mempool_url = txid
        .as_deref()
        .and_then(|t| crate::display::mempool_tx_url(destination.as_deref(), t));
    Ok(json!({
        "kind": kind,
        "kind_label": kind_label(&kind),
        "amount_sats": row.get::<_, i64>(1)?,
        "destination": destination,
        "status": row.get::<_, String>(3)?,
        "txid": txid,
        "mempool_url": mempool_url,
        "detail": detail,
        "created_at": to_rfc3339(row.get::<_, i64>(5)?),
        "sent_later": row.get::<_, i64>(6)? != 0,
    }))
}

/// `GET /api/v1/admin/settlements?group=&limit=&offset=` — one page of the
/// wallet's transfers or upkeep, newest first.
pub async fn settlements(
    State(state): State<AppState>,
    _auth: AdminReadAuth,
    axum::extract::Query(q): axum::extract::Query<SettlementsQuery>,
) -> Result<Json<Vec<Value>>, AppError> {
    let upkeep = match q.group.as_deref() {
        Some("upkeep") => true,
        Some("transfers") | None => false,
        Some(other) => return Err(AppError::BadRequest(format!("unknown group: {other}"))),
    };
    let limit = q.limit.unwrap_or(10).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let rows = state
        .db
        .call(move |conn| {
            // `sent_later`: a transfer that was held back ("waiting", for example too
            // small to send) whose money went out with a later transfer. Each transfer
            // sends everything that is free, so once a later one went out, the held
            // amount went with it; the line is shown as sent instead of waiting forever.
            if upkeep {
                let mut stmt = conn.prepare(
                    "SELECT kind, amount_sats, destination, status, detail, created_at, 0
                     FROM settlements WHERE kind IN ('renew', 'consolidate')
                     ORDER BY created_at DESC, id LIMIT ?1 OFFSET ?2",
                )?;
                let rows = stmt
                    .query_map(params![limit, offset], map_settlement_row)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            } else {
                let latest_sent = latest_completed_sweep_at(conn)?;
                let mut stmt = conn.prepare(
                    "SELECT kind, amount_sats, destination, status, detail, created_at,
                            (status = 'waiting' AND kind LIKE 'sweep%' AND ?3 IS NOT NULL AND created_at < ?3)
                     FROM settlements WHERE kind NOT IN ('renew', 'consolidate')
                     ORDER BY created_at DESC, id LIMIT ?1 OFFSET ?2",
                )?;
                let rows = stmt
                    .query_map(params![limit, offset, latest_sent], map_settlement_row)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            }
        })
        .await?;
    Ok(Json(rows))
}

/// The Bitcoin transaction id of an on-chain transfer, when the wallet's answer
/// (kept in `detail`) names one. Only a plain 64-character hex id is passed on,
/// because the page turns it into a link.
pub(crate) fn offboard_txid(detail: Option<&str>) -> Option<String> {
    let v: Value = serde_json::from_str(detail?).ok()?;
    let id = v.get("offboard_txid")?.as_str()?;
    (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_ascii_lowercase())
}

/// Plain words for a `settlements.kind`, the same ones Home shows.
fn kind_label(kind: &str) -> &str {
    match kind {
        "sweep" => "Transfer to your wallet",
        "sweep_ark" => "Transfer to your wallet (Ark)",
        "sweep_onchain" => "Transfer to your wallet (on-chain)",
        "sweep_refused" => "Transfer blocked: payout address problem",
        "exit_start" => "Emergency withdrawal started",
        "exit_claim" => "Emergency withdrawal claimed",
        "exit_leftover" => "Emergency fee balance returned",
        "renew" => "Routine wallet upkeep",
        "consolidate" => "Tidy-up",
        "offboard" => "Withdrawal",
        other => other,
    }
}

/// The most rows one transfers file holds.
const TRANSFERS_CSV_MAX_ROWS: i64 = 100_000;

/// `GET /api/v1/admin/settlements.csv` — every transfer to the owner's own
/// wallet and every piece of routine upkeep, oldest first, as a file the owner
/// can open in a spreadsheet. Signed-in session (or the admin token), read only.
pub async fn settlements_csv(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<axum::response::Response, AppError> {
    use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
    use axum::response::IntoResponse;

    authorize(&state, &headers).await?;
    let rows = state
        .db
        .call(|conn| {
            let latest_sent = latest_completed_sweep_at(conn)?;
            let mut stmt = conn.prepare(
                "SELECT created_at, kind, amount_sats, status, destination, detail,
                        fiat_currency, fiat_amount, rate, rate_source,
                        (status = 'waiting' AND kind LIKE 'sweep%' AND ?2 IS NOT NULL AND created_at < ?2)
                 FROM settlements ORDER BY created_at ASC, id LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![TRANSFERS_CSV_MAX_ROWS, latest_sent], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, Option<String>>(9)?,
                        r.get::<_, i64>(10)? != 0,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    let cut = rows.len() as i64 >= TRANSFERS_CSV_MAX_ROWS;
    let cell = crate::routes::invoices::csv_cell;
    // A byte-order mark so Excel reads the file as UTF-8.
    let mut out = String::from("\u{feff}date,type,group,amount_sats,status,destination,txid,fiat_currency,fiat_amount,rate,rate_source,note,sent_later\r\n");
    for (at, kind, sats, status, dest, detail, fcur, famt, rate, rsrc, later) in &rows {
        let group = if kind.as_str() == "renew" || kind.as_str() == "consolidate" {
            "routine upkeep"
        } else {
            "transfer to your wallet"
        };
        let cells = [
            cell(&to_rfc3339(*at)),
            cell(kind_label(kind)),
            cell(group),
            sats.to_string(),
            cell(status),
            cell(dest.as_deref().unwrap_or("")),
            cell(&offboard_txid(detail.as_deref()).unwrap_or_default()),
            cell(fcur.as_deref().unwrap_or("")),
            cell(famt.as_deref().unwrap_or("")),
            cell(rate.as_deref().unwrap_or("")),
            cell(rsrc.as_deref().unwrap_or("")),
            cell(detail.as_deref().unwrap_or("")),
            // A transfer held back ("waiting", for example too small to send) whose
            // money went out with a later transfer: the same "Sent later" Home shows.
            cell(if *later { "Sent later" } else { "" }),
        ];
        out.push_str(&cells.join(","));
        out.push_str("\r\n");
    }
    if cut {
        out.push_str(&format!(
            "# Only the oldest {TRANSFERS_CSV_MAX_ROWS} rows are included.\r\n"
        ));
    }
    Ok((
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"ebp-transfers.csv\"",
            ),
            (CACHE_CONTROL, "no-store"),
        ],
        out,
    )
        .into_response())
}

/// Did the newest *withdrawal* (a send to the owner's wallet) fail? Routine
/// upkeep (renewals, tidy-ups) is not a withdrawal: it has its own warning
/// after repeated failures, and one failed round is ordinary and heals itself.
/// Counting it here showed "the last automatic withdrawal did not complete"
/// for a failed 995-sat renewal.
fn last_withdrawal_failed(rows: &[Value]) -> bool {
    rows.iter()
        .find(|s| s["kind"] != "renew" && s["kind"] != "consolidate")
        .map(|s| s["status"] == "failed")
        .unwrap_or(false)
}

/// Every database-backed figure `GET /api/v1/admin/status` needs, read in one
/// SQLite round-trip (one `spawn_blocking` hop, one connection lock, one
/// consistent point-in-time snapshot) before any network calls to barkd.
struct StatusSnapshot {
    counters: Value,
    recent_settlements: Vec<Value>,
    webhook_configured: bool,
    custom_webhooks_active: i64,
    newest_withdrawal: Vec<Value>,
    display: Value,
    brand: Value,
    backup_downloaded_at: Option<i64>,
    transfer_unknown: bool,
    payment_save_trouble: bool,
    wallet_update_needed: bool,
    exit_started_at: Option<i64>,
    exit_claimable: bool,
    payout: Option<crate::payout::Status>,
    payout_pool_pending_at: Option<i64>,
    plugin_seen: Option<String>,
    newest_payment_at: Option<i64>,
    price_sources_config: Value,
    phone_alerts: &'static str,
    branta: &'static str,
    get_paid_active: bool,
    analytics: Value,
}

const ANALYTICS_DAY: i64 = 86_400;

fn calc_trend_pct(current: i64, previous: i64) -> Option<i64> {
    if previous <= 0 {
        return None;
    }
    let delta = i128::from(current) - i128::from(previous);
    let pct = (delta * 100) / i128::from(previous);
    Some(pct.clamp(-999, 999) as i64)
}

fn calc_conversion_pct(paid: i64, finished: i64) -> Option<i64> {
    if finished <= 0 {
        return None;
    }
    Some(((i128::from(paid) * 100) / i128::from(finished)).clamp(0, 100) as i64)
}

#[derive(Default)]
struct AnalyticsWindow {
    sales_sats: i64,
    paid_count: i64,
    finished_count: i64,
    paid_created_count: i64,
    shop_paid: i64,
    pay_link_paid: i64,
    manual_paid: i64,
}

impl AnalyticsWindow {
    fn to_json(&self, prev_sales_sats: Option<i64>, top_item: Option<Value>) -> Value {
        let avg_order_sats = if self.paid_count > 0 {
            self.sales_sats / self.paid_count
        } else {
            0
        };
        let trend_pct = prev_sales_sats.and_then(|p| calc_trend_pct(self.sales_sats, p));
        let conversion_pct = calc_conversion_pct(self.paid_created_count, self.finished_count);
        json!({
            "sales_sats": self.sales_sats,
            "paid_count": self.paid_count,
            "avg_order_sats": avg_order_sats,
            "trend_pct": trend_pct,
            "finished_count": self.finished_count,
            "paid_created_count": self.paid_created_count,
            "conversion_pct": conversion_pct,
            "by_source": {
                "shop": self.shop_paid,
                "pay_link": self.pay_link_paid,
                "manual": self.manual_paid,
            },
            "top_item": top_item,
        })
    }
}

fn pick_top_item(map: &std::collections::HashMap<String, (i64, i64)>) -> Option<Value> {
    map.iter()
        .max_by(
            |(title_a, (units_a, orders_a)), (title_b, (units_b, orders_b))| {
                units_a
                    .cmp(units_b)
                    .then_with(|| orders_a.cmp(orders_b))
                    .then_with(|| title_b.cmp(title_a))
            },
        )
        .map(|(title, &(units, orders))| {
            json!({
                "title": title,
                "units": units,
                "orders": orders,
            })
        })
}

/// Compute top-selling Pay Page item for `7d`, `30d`, and `all` in a single
/// pass over paid `pay_link` invoices (driving from `idx_invoices_pay_link_open`
/// into `idx_invoice_line_items_invoice`, and guarding legacy JSON with
/// `json_valid`).
type TopItemsByWindow = (Option<Value>, Option<Value>, Option<Value>);

fn query_top_pay_link_items(
    conn: &rusqlite::Connection,
    d7_start: i64,
    d30_start: i64,
) -> Result<TopItemsByWindow, AppError> {
    use std::collections::HashMap;
    let mut by_d7: HashMap<String, (i64, i64)> = HashMap::new();
    let mut by_d30: HashMap<String, (i64, i64)> = HashMap::new();
    let mut by_all: HashMap<String, (i64, i64)> = HashMap::new();

    let mut stmt = conn.prepare(
        "SELECT inv_id, MIN(ts), title, SUM(units)
         FROM (
             SELECT i.id AS inv_id,
                    COALESCE(i.paid_at, i.created_at) AS ts,
                    li.title_snapshot AS title,
                    li.quantity AS units
             FROM invoices i
             JOIN invoice_line_items li ON li.invoice_id = i.id
             WHERE i.source = 'pay_link'
               AND i.status IN ('paid', 'overpaid')
             UNION ALL
             SELECT i.id AS inv_id,
                    COALESCE(i.paid_at, i.created_at) AS ts,
                    TRIM(json_extract(i.metadata_json, '$.pay_link_title')) AS title,
                    MAX(1, COALESCE(CAST(json_extract(i.metadata_json, '$.pay_link_qty') AS INTEGER), 1)) AS units
             FROM invoices i
             WHERE i.source = 'pay_link'
               AND i.status IN ('paid', 'overpaid')
               AND NOT EXISTS (SELECT 1 FROM invoice_line_items li WHERE li.invoice_id = i.id)
               AND json_valid(i.metadata_json)
               AND json_type(i.metadata_json, '$.pay_link_title') = 'text'
               AND TRIM(json_extract(i.metadata_json, '$.pay_link_title')) <> ''
         )
         GROUP BY inv_id, title",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    for row in rows {
        let (ts, title, units) = row?;
        let add = |m: &mut HashMap<String, (i64, i64)>, t: &str, u: i64| {
            let e = m.entry(t.to_string()).or_insert((0, 0));
            e.0 = e.0.saturating_add(u);
            e.1 = e.1.saturating_add(1);
        };
        add(&mut by_all, &title, units);
        if ts >= d30_start {
            add(&mut by_d30, &title, units);
        }
        if ts >= d7_start {
            add(&mut by_d7, &title, units);
        }
    }
    Ok((
        pick_top_item(&by_d7),
        pick_top_item(&by_d30),
        pick_top_item(&by_all),
    ))
}

#[derive(Default)]
struct PendingInvoiceCounts {
    total: i64,
    shop: i64,
    manual: i64,
    pay_link: i64,
}

#[cfg(test)]
fn read_home_analytics(conn: &rusqlite::Connection, now: i64) -> Result<Value, AppError> {
    read_home_analytics_and_pending(conn, now).map(|(analytics, _)| analytics)
}

fn read_home_analytics_and_pending(
    conn: &rusqlite::Connection,
    now: i64,
) -> Result<(Value, PendingInvoiceCounts), AppError> {
    let d7_start = now.saturating_sub(7 * ANALYTICS_DAY);
    let d14_start = now.saturating_sub(14 * ANALYTICS_DAY);
    let d30_start = now.saturating_sub(30 * ANALYTICS_DAY);
    let d60_start = now.saturating_sub(60 * ANALYTICS_DAY);

    let mut d7 = AnalyticsWindow::default();
    let mut d30 = AnalyticsWindow::default();
    let mut all = AnalyticsWindow::default();
    let mut pending = PendingInvoiceCounts::default();
    let mut prev_7d_sales: i64 = 0;
    let mut prev_30d_sales: i64 = 0;
    let mut daily_sats = [0i64; 7];
    let mut daily_counts = [0i64; 7];

    // 1. All-time totals grouped by status and source (small cardinality).
    {
        let mut stmt = conn.prepare(
            "SELECT status, source, COUNT(*), COALESCE(SUM(paid_sats), 0)
             FROM invoices
             GROUP BY status, source",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (status, source, cnt, paid_sats) = row?;
            match status.as_str() {
                "pending" => {
                    pending.total = pending.total.saturating_add(cnt);
                    match source.as_str() {
                        "shop" => pending.shop = pending.shop.saturating_add(cnt),
                        "manual" => pending.manual = pending.manual.saturating_add(cnt),
                        "pay_link" => pending.pay_link = pending.pay_link.saturating_add(cnt),
                        _ => {}
                    }
                }
                "paid" | "overpaid" => {
                    all.sales_sats = all.sales_sats.saturating_add(paid_sats);
                    all.paid_count = all.paid_count.saturating_add(cnt);
                    all.finished_count = all.finished_count.saturating_add(cnt);
                    all.paid_created_count = all.paid_created_count.saturating_add(cnt);
                    match source.as_str() {
                        "pay_link" => all.pay_link_paid = all.pay_link_paid.saturating_add(cnt),
                        "manual" => all.manual_paid = all.manual_paid.saturating_add(cnt),
                        _ => all.shop_paid = all.shop_paid.saturating_add(cnt),
                    }
                }
                "expired" | "cancelled" => {
                    all.finished_count = all.finished_count.saturating_add(cnt);
                }
                _ => {}
            }
        }
    }

    // Fold abandoned unpaid Pay Page checkouts pruned by 7-day retention back
    // into `finished_count` so `30d` and `All` conversion rates never drift up.
    let pruned = crate::retention::read_pruned_pay_link_counts(conn);
    all.finished_count = all.finished_count.saturating_add(pruned.all.max(0));

    let has_activity = all.paid_count > 0 || all.finished_count > 0;
    if has_activity {
        // 2. Paid/overpaid invoices in the last 60 days using an indexed UNION ALL
        //    over `idx_invoices_paid_at` and `idx_invoices_created` (avoiding a
        //    `COALESCE(paid_at, created_at)` predicate that defeats indexes).
        let mut stmt = conn.prepare(
            "SELECT paid_at, paid_sats, source
             FROM invoices
             WHERE status IN ('paid', 'overpaid')
               AND paid_at >= ?1
             UNION ALL
             SELECT created_at, paid_sats, source
             FROM invoices
             WHERE status IN ('paid', 'overpaid')
               AND paid_at IS NULL
               AND created_at >= ?1",
        )?;
        let rows = stmt.query_map(params![d60_start], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (ts, sats, source) = row?;
            if ts >= d30_start {
                d30.sales_sats = d30.sales_sats.saturating_add(sats);
                d30.paid_count = d30.paid_count.saturating_add(1);
                match source.as_str() {
                    "pay_link" => d30.pay_link_paid += 1,
                    "manual" => d30.manual_paid += 1,
                    _ => d30.shop_paid += 1,
                }
            } else {
                prev_30d_sales = prev_30d_sales.saturating_add(sats);
            }
            if ts >= d7_start {
                d7.sales_sats = d7.sales_sats.saturating_add(sats);
                d7.paid_count = d7.paid_count.saturating_add(1);
                match source.as_str() {
                    "pay_link" => d7.pay_link_paid += 1,
                    "manual" => d7.manual_paid += 1,
                    _ => d7.shop_paid += 1,
                }
                let idx = ((ts - d7_start) / ANALYTICS_DAY).clamp(0, 6) as usize;
                daily_sats[idx] = daily_sats[idx].saturating_add(sats);
                daily_counts[idx] = daily_counts[idx].saturating_add(1);
            } else if ts >= d14_start {
                prev_7d_sales = prev_7d_sales.saturating_add(sats);
            }
        }

        // 3. Checkout conversion for invoices created in the last 30d / 7d
        //    (uses idx_invoices_created; excludes currently open checkouts).
        let (f7, p7, f30, p30): (i64, i64, i64, i64) = conn.query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN created_at >= ?1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_at >= ?1 AND status IN ('paid', 'overpaid') THEN 1 ELSE 0 END), 0),
                COUNT(*),
                COALESCE(SUM(CASE WHEN status IN ('paid', 'overpaid') THEN 1 ELSE 0 END), 0)
             FROM invoices
             WHERE created_at >= ?2
               AND status IN ('paid', 'overpaid', 'expired', 'cancelled')",
            params![d7_start, d30_start],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let d7_min_day = d7_start.div_euclid(ANALYTICS_DAY);
        let d30_min_day = d30_start.div_euclid(ANALYTICS_DAY);
        let mut pruned_7d: i64 = 0;
        let mut pruned_30d: i64 = 0;
        for (&day, &cnt) in &pruned.days {
            if cnt <= 0 {
                continue;
            }
            if day >= d30_min_day {
                pruned_30d = pruned_30d.saturating_add(cnt);
            }
            if day >= d7_min_day {
                pruned_7d = pruned_7d.saturating_add(cnt);
            }
        }
        d7.finished_count = f7.saturating_add(pruned_7d);
        d7.paid_created_count = p7;
        d30.finished_count = f30.saturating_add(pruned_30d);
        d30.paid_created_count = p30;
    }

    let (top_d7, top_d30, top_all) = if all.pay_link_paid > 0 {
        query_top_pay_link_items(conn, d7_start, d30_start)?
    } else {
        (None, None, None)
    };

    let max_day_sats = daily_sats.iter().copied().max().unwrap_or(0);
    let daily_7d: Vec<Value> = daily_sats
        .iter()
        .zip(daily_counts.iter())
        .enumerate()
        .map(|(i, (&sats, &paid_count))| {
            let level = if sats <= 0 || max_day_sats <= 0 {
                0
            } else {
                ((i128::from(sats) * 10 + i128::from(max_day_sats) - 1) / i128::from(max_day_sats))
                    .clamp(1, 10) as i64
            };
            json!({
                "days_ago": (6 - i) as i64,
                "sales_sats": sats,
                "paid_count": paid_count,
                "level": level,
            })
        })
        .collect();

    Ok((
        json!({
            "has_activity": has_activity,
            "d7": d7.to_json(Some(prev_7d_sales), top_d7),
            "d30": d30.to_json(Some(prev_30d_sales), top_d30),
            "all": all.to_json(None, top_all),
            "daily_7d": daily_7d,
        }),
        pending,
    ))
}

fn read_status_snapshot(
    conn: &rusqlite::Connection,
    rates: &crate::rates::RateService,
    settlement_destination: Option<&str>,
    mode: &str,
    now: i64,
) -> Result<StatusSnapshot, AppError> {
    let count = |sql: &str| -> Result<i64, AppError> {
        Ok(conn.query_row(sql, [], |r| r.get::<_, i64>(0))?)
    };
    // Everything counted to an order or invoice since this server started (money that
    // could not be counted is in unmatched_payments and not here), read in one scan
    // together with the newest payment time used for the upcoming-sweep check.
    let (received_sats_total, payments_counted, newest_payment_at): (i64, i64, Option<i64>) = conn
        .query_row(
            "SELECT COALESCE(SUM(amount_sats), 0), COUNT(*), MAX(detected_at) FROM payments",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
    let milestone_sats = crate::milestones::reached(received_sats_total);
    let milestone_label =
        (milestone_sats > 0).then(|| crate::display::milestone_label(milestone_sats));
    let primary_store = crate::store::first(conn)?;
    let (
        webhooks_pending,
        shop_webhooks_failed,
        custom_webhooks_failed,
        oversold_pay_links,
        pay_link_orders_open,
        custom_webhooks_active,
    ) = match primary_store.as_ref() {
        Some(store) => {
            let sid = store.id.as_str();
            let pending: i64 = conn.query_row(
                "SELECT COUNT(*) FROM webhook_deliveries WHERE store_id = ?1 AND status = 'pending'",
                params![sid],
                |r| r.get(0),
            )?;
            let shop_failed: i64 = conn.query_row(
                "SELECT COUNT(*) FROM webhook_deliveries \
                 WHERE store_id = ?1 AND status = 'failed' AND endpoint_id IS NULL",
                params![sid],
                |r| r.get(0),
            )?;
            // Only count failed deliveries for custom endpoints that still exist
            // so deleting a broken/typo'd endpoint clears the Home alarm immediately.
            let custom_failed: i64 = conn.query_row(
                "SELECT COUNT(*) FROM webhook_deliveries d \
                 JOIN webhook_endpoints e ON e.id = d.endpoint_id \
                 WHERE d.store_id = ?1 AND d.status = 'failed'",
                params![sid],
                |r| r.get(0),
            )?;
            let oversold = crate::pay_links::count_oversold(conn, sid)?;
            let open_orders = crate::pay_links::count_open_orders(conn, sid)?;
            let active_custom = crate::webhook_endpoints::count_active_for_store(conn, sid)?;
            (
                pending,
                shop_failed,
                custom_failed,
                oversold,
                open_orders,
                active_custom,
            )
        }
        None => (0, 0, 0, 0, 0, 0),
    };
    let webhooks_failed = shop_webhooks_failed + custom_webhooks_failed;
    let (analytics, pending) = read_home_analytics_and_pending(conn, now)?;
    let counters = json!({
        "invoices_pending": pending.total,
        "invoices_pending_shop": pending.shop,
        "invoices_pending_manual": pending.manual,
        "invoices_pending_pay_link": pending.pay_link,
        "unmatched_payments_open":
            count("SELECT COUNT(*) FROM unmatched_payments WHERE resolved_at IS NULL")?,
        "oversold_pay_links": oversold_pay_links,
        "pay_link_orders_open": pay_link_orders_open,
        "webhooks_pending": webhooks_pending,
        "webhooks_failed": webhooks_failed,
        "shop_webhooks_failed": shop_webhooks_failed,
        "custom_webhooks_failed": custom_webhooks_failed,
        // Renewals still waiting for an Ark round: Home then says when it starts.
        "renewals_waiting":
            count("SELECT COUNT(*) FROM settlements WHERE kind = 'renew' AND status IN ('requested', 'waiting')")?,
        "received_sats_total": received_sats_total,
        "payments_counted": payments_counted,
        // The largest milestone reached (0, 1 for the first payment, 100,000, 500,000,
        // then every million). Home celebrates each one once.
        "milestone_sats": milestone_sats,
        "milestone_label": milestone_label,
    });
    // `sent_later`: the same rule as the transfers list (see `settlements`).
    let latest_sent = latest_completed_sweep_at(conn)?;
    let mut stmt = conn.prepare(
        "SELECT kind, amount_sats, destination, status, detail, created_at,
                (status = 'waiting' AND kind LIKE 'sweep%' AND ?1 IS NOT NULL AND created_at < ?1)
         FROM settlements ORDER BY created_at DESC LIMIT 40",
    )?;
    let recent_settlements = stmt
        .query_map(params![latest_sent], |row| {
            Ok(json!({
                "kind": row.get::<_, String>(0)?,
                "amount_sats": row.get::<_, i64>(1)?,
                "destination": row.get::<_, Option<String>>(2)?,
                "status": row.get::<_, String>(3)?,
                "detail": row.get::<_, Option<String>>(4)?,
                "created_at": to_rfc3339(row.get::<_, i64>(5)?),
                "sent_later": row.get::<_, i64>(6)? != 0,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let webhook_configured =
        count("SELECT COUNT(*) FROM stores WHERE webhook_url IS NOT NULL AND webhook_url <> ''")?
            > 0;
    // The newest withdrawal, looked up on its own: many renewals since
    // must not push a failed withdrawal out of sight.
    let newest_withdrawal: Vec<Value> = conn
        .query_row(
            "SELECT kind, status FROM settlements
             WHERE kind NOT IN ('renew', 'consolidate')
             ORDER BY created_at DESC, rowid DESC LIMIT 1",
            [],
            |r| {
                Ok(json!({
                    "kind": r.get::<_, String>(0)?,
                    "status": r.get::<_, String>(1)?,
                }))
            },
        )
        .optional()?
        .into_iter()
        .collect();
    // The money Home shows next to sats (display only; see display_currency).
    let display = crate::display_currency::view(conn, rates).unwrap_or_else(|_| {
        json!({
            "code": "USD",
            "source": "default",
            "per_btc": rates.usd_per_btc(),
            "choices": crate::rates::CURRENCIES,
        })
    });
    let brand =
        crate::brand::admin_view_for_store(conn, primary_store.as_ref().map(|s| s.name.as_str()))
            .unwrap_or_else(|_| json!({"accent": null, "logo": null, "store_name": null}));
    // How old the last downloaded backup is (Settings, Download a backup writes it to the log).
    let backup_downloaded_at = conn.query_row(
        "SELECT MAX(created_at) FROM audit_log WHERE action = 'admin.backup_downloaded'",
        [],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    let transfer_unknown = crate::wallet::settlement::transfer_unknown_showing(conn);
    let payment_save_trouble = crate::watcher::save_trouble_showing(conn, now);
    let wallet_update_needed = crate::wallet::settlement::update_needed_showing(conn, now);
    let (exit_started_at, exit_claimable) = match (
        crate::settings::get(conn, crate::emergency_exit::EXIT_STARTED_AT_KEY),
        crate::settings::get(conn, crate::emergency_exit::EXIT_CLAIMABLE_KEY),
    ) {
        (Ok(started), Ok(claimable)) => (
            started.and_then(|v| v.parse::<i64>().ok()),
            claimable.as_deref() == Some("true"),
        ),
        _ => (None, false),
    };
    let payout = crate::payout::status(conn, settlement_destination, mode).ok();
    let payout_pool_pending_at = crate::payout_pool::pending_effective_at(conn, mode)
        .ok()
        .flatten();
    let plugin_seen = crate::settings::get(conn, crate::shop_plugin::KEY)
        .ok()
        .flatten();
    let price_sources_config = crate::rates::sources_view(conn, rates);
    let phone_alerts = match crate::alerts::state(conn)? {
        crate::alerts::State::On => {
            if crate::alerts::server(conn).unwrap_or_default() == crate::alerts::DEFAULT_SERVER {
                "on_default"
            } else {
                "on_custom"
            }
        }
        crate::alerts::State::Off => "off",
        crate::alerts::State::Undecided => "not_set_up",
    };
    let branta = crate::branta::home_summary(conn, mode);
    let get_paid_active = crate::pay_links::is_enabled(conn).unwrap_or(false)
        || crate::manual_invoice::is_enabled(conn).unwrap_or(false);
    Ok(StatusSnapshot {
        counters,
        recent_settlements,
        webhook_configured,
        custom_webhooks_active,
        newest_withdrawal,
        display,
        brand,
        backup_downloaded_at,
        transfer_unknown,
        payment_save_trouble,
        wallet_update_needed,
        exit_started_at,
        exit_claimable,
        payout,
        payout_pool_pending_at,
        plugin_seen,
        newest_payment_at,
        price_sources_config,
        phone_alerts,
        branta,
        get_paid_active,
        analytics,
    })
}

const WALLET_STATUS_TTL: std::time::Duration = std::time::Duration::from_secs(5);
/// Short negative cache TTL so an unresponsive barkd or multi-tab burst does
/// not hammer the daemon on every dashboard poll while still recovering quickly.
const WALLET_STATUS_ERROR_TTL: std::time::Duration = std::time::Duration::from_secs(5);
/// Wall-clock cap for best-effort barkd status probes on Home/Doctor.
const WALLET_STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

type WalletStatusKey = (String, [u8; 32], bool);

struct WalletStatusEntry {
    at: std::time::Instant,
    ttl: std::time::Duration,
    value: Value,
}

type InFlightEntry = (
    u64,
    std::sync::Arc<tokio::sync::watch::Sender<Option<Value>>>,
);

#[derive(Default)]
struct WalletStatusState {
    generation: u64,
    next_flight_id: u64,
    cache: std::collections::HashMap<WalletStatusKey, WalletStatusEntry>,
    in_flight: std::collections::HashMap<WalletStatusKey, InFlightEntry>,
}

static WALLET_STATUS_STATE: std::sync::LazyLock<std::sync::Mutex<WalletStatusState>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(WalletStatusState::default()));

/// Drop any cached Home wallet status (called after manual sweeps, exits, or
/// wallet restarts so the next Home load reflects the updated balance immediately).
pub fn invalidate_wallet_status_cache() {
    let mut state = WALLET_STATUS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    state.generation = state.generation.wrapping_add(1);
    state.cache.clear();
    state.in_flight.clear();
}

/// Remove an in-flight singleflight slot if the leader future is dropped or
/// panics before publishing a result, waking waiting callers to retry cleanly.
struct InFlightGuard {
    key: WalletStatusKey,
    flight_id: u64,
    disarmed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let mut state = WALLET_STATUS_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state
            .in_flight
            .get(&self.key)
            .is_some_and(|(id, _)| *id == self.flight_id)
        {
            state.in_flight.remove(&self.key);
        }
    }
}

/// Cached, singleflight-coalesced wrapper around [`fetch_wallet_status`]
/// (5-second positive and negative TTLs, 3-second probe timeout, keyed by
/// `(barkd_url, sha256(token), renewals_waiting)`).
async fn fetch_wallet_status_cached(client: &BarkdClient, renewals_waiting: bool) -> Value {
    fetch_wallet_status_cached_with_timeout(client, renewals_waiting, WALLET_STATUS_TIMEOUT).await
}

async fn fetch_wallet_status_cached_with_timeout(
    client: &BarkdClient,
    renewals_waiting: bool,
    timeout: std::time::Duration,
) -> Value {
    use sha2::{Digest, Sha256};

    enum Action {
        Hit(Value),
        Wait(tokio::sync::watch::Receiver<Option<Value>>),
        Lead {
            generation: u64,
            flight_id: u64,
            tx: std::sync::Arc<tokio::sync::watch::Sender<Option<Value>>>,
        },
    }

    let token_hash: [u8; 32] = Sha256::digest(client.config().token().as_bytes()).into();
    let key = (
        client.config().base_url.clone(),
        token_hash,
        renewals_waiting,
    );
    loop {
        let action = {
            let mut state = WALLET_STATUS_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = state.cache.get(&key).filter(|e| e.at.elapsed() < e.ttl) {
                Action::Hit(entry.value.clone())
            } else if let Some((_, tx)) = state.in_flight.get(&key) {
                Action::Wait(tx.subscribe())
            } else {
                let flight_id = state.next_flight_id;
                state.next_flight_id = state.next_flight_id.wrapping_add(1);
                let (tx, _rx) = tokio::sync::watch::channel(None);
                let tx = std::sync::Arc::new(tx);
                state
                    .in_flight
                    .insert(key.clone(), (flight_id, std::sync::Arc::clone(&tx)));
                Action::Lead {
                    generation: state.generation,
                    flight_id,
                    tx,
                }
            }
        };

        match action {
            Action::Hit(val) => return val,
            Action::Wait(mut rx) => {
                if let Some(val) = rx.borrow().clone() {
                    return val;
                }
                if rx.changed().await.is_err() {
                    // Leader was cancelled/dropped before answering; retry.
                    continue;
                }
                if let Some(val) = rx.borrow().clone() {
                    return val;
                }
            }
            Action::Lead {
                generation,
                flight_id,
                tx,
            } => {
                let mut guard = InFlightGuard {
                    key: key.clone(),
                    flight_id,
                    disarmed: false,
                };
                let val = fetch_wallet_status_with_timeout(client, renewals_waiting, timeout).await;
                let ttl = if val.get("offchain_sats").is_some() {
                    WALLET_STATUS_TTL
                } else {
                    WALLET_STATUS_ERROR_TTL
                };
                {
                    let mut state = WALLET_STATUS_STATE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if state
                        .in_flight
                        .get(&key)
                        .is_some_and(|(id, _)| *id == flight_id)
                    {
                        state.in_flight.remove(&key);
                    }
                    if state.generation == generation {
                        state.cache.retain(|_, e| e.at.elapsed() < e.ttl);
                        if state.cache.len() >= 8 {
                            state.cache.clear();
                        }
                        state.cache.insert(
                            key,
                            WalletStatusEntry {
                                at: std::time::Instant::now(),
                                ttl,
                                value: val.clone(),
                            },
                        );
                    }
                }
                guard.disarmed = true;
                let _ = tx.send(Some(val.clone()));
                return val;
            }
        }
    }
}

async fn timed_status_rpc<T, F>(
    timeout: std::time::Duration,
    fut: F,
) -> Result<T, crate::wallet::WalletError>
where
    F: std::future::Future<Output = Result<T, crate::wallet::WalletError>>,
{
    tokio::time::timeout(timeout, fut)
        .await
        .unwrap_or_else(|_| {
            Err(crate::wallet::WalletError::Unavailable(format!(
                "barkd request timed out after {timeout:?}"
            )))
        })
}

/// Read all best-effort wallet figures from `barkd` concurrently so Home and
/// Doctor load in one round trip instead of 6–7 sequential HTTP calls.
#[cfg(test)]
async fn fetch_wallet_status(client: &BarkdClient, renewals_waiting: bool) -> Value {
    fetch_wallet_status_with_timeout(client, renewals_waiting, WALLET_STATUS_TIMEOUT).await
}

async fn fetch_wallet_status_with_timeout(
    client: &BarkdClient,
    renewals_waiting: bool,
    timeout: std::time::Duration,
) -> Value {
    let started = std::time::Instant::now();
    let mut out = serde_json::Map::new();
    let mut errors: Vec<String> = Vec::new();

    let (balances, onchain, vtxos, rounds, connected, network, pre_next_round) = tokio::join!(
        timed_status_rpc(timeout, client.balances()),
        timed_status_rpc(timeout, client.onchain_balance_raw()),
        timed_status_rpc(timeout, client.vtxos()),
        timed_status_rpc(timeout, client.round_participations()),
        timed_status_rpc(timeout, client.connected()),
        timed_status_rpc(timeout, client.ark_network()),
        async {
            if renewals_waiting {
                tokio::time::timeout(timeout, client.next_round_unix())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
            } else {
                None
            }
        }
    );

    match balances {
        Ok(b) => {
            out.insert("offchain_sats".into(), json!(b.offchain_sats));
            out.insert("needs_refresh_sats".into(), json!(b.needs_refresh_sats));
            out.insert("in_transit_sats".into(), json!(b.in_transit_sats()));
        }
        Err(e) => errors.push(format!("balances: {e}")),
    }
    // The on-chain side lives on its own endpoint (the balances call reports 0
    // for it). Only confirmed coins can pay exit fees, so that is the figure.
    // If it cannot be read it is left out, and nothing is said about fee money
    // rather than a false warning.
    if let Ok(v) = onchain {
        if let Some(n) = crate::emergency_exit::confirmed_onchain_sats(&v) {
            out.insert("onchain_sats".into(), json!(n));
        }
    }
    // Coins the wallet's own round list holds, whoever started the round (this
    // server or the wallet itself). The wallet's balance figure can say 0
    // "in a round" while a round holds them, so the round list is read
    // directly. Best effort: left out when either list cannot be read.
    let mut in_round_sats = 0i64;
    if let (Ok(coins), Ok(rounds)) = (vtxos, rounds) {
        let (sats, count) = crate::wallet::settlement::locked_in_rounds(&coins.spendable, &rounds);
        in_round_sats = sats;
        out.insert("in_round_sats".into(), json!(sats));
        out.insert("in_round_coins".into(), json!(count));
    }
    // Only asked while a renewal is waiting for a round; best effort. If we
    // already knew a renewal was waiting, it ran in the join! above; otherwise
    // fetch it now within the remaining wall-clock budget.
    let next_round_at = if pre_next_round.is_some() {
        pre_next_round
    } else if !renewals_waiting && in_round_sats > 0 {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            None
        } else {
            tokio::time::timeout(remaining, client.next_round_unix())
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
        }
    } else {
        None
    };
    if let Some(at) = next_round_at {
        out.insert("next_round_at".into(), json!(to_rfc3339(at)));
    }
    if let Ok(c) = connected {
        if let Some(v) = c.connected {
            out.insert("asp_connected".into(), json!(v));
        }
    }
    if let Ok(Some(net)) = network {
        out.insert("network".into(), json!(net));
    }
    if !errors.is_empty() {
        out.insert("error".into(), json!(errors.join("; ")));
    }
    Value::Object(out)
}

pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    authorize(&state, &headers).await?;

    let now = crate::util::now_unix();
    let rates = state.rates.clone();
    let cfg_dest = state.config.settlement_destination.clone();
    let cfg_mode = state.config.mode.clone();
    let snap = state
        .db
        .call(move |conn| read_status_snapshot(conn, &rates, cfg_dest.as_deref(), &cfg_mode, now))
        .await?;

    let renewals_waiting = snap.counters["renewals_waiting"].as_i64().unwrap_or(0) > 0;

    // Wallet figures straight from barkd (best effort, fetched concurrently and cached 5s).
    let wallet = match BarkdClient::shared_from_app_config(&state.config) {
        Err(err) => json!({ "error": err.to_string() }),
        Ok(client) => fetch_wallet_status_cached(&client, renewals_waiting).await,
    };

    // Plain-language checklist for the Home tab (pure rules in health_checks).
    let usd_per_btc = state.usd_per_btc();
    let display_fiat = snap.display["code"]
        .as_str()
        .and_then(|c| crate::rates::CURRENCIES.iter().copied().find(|x| *x == c))
        .zip(snap.display["per_btc"].as_f64());
    let mut facts = crate::health_checks::Facts {
        fiat: display_fiat,
        price_age_secs: state.rates.newest_age_secs(),
        https: state
            .config
            .public_base_url
            .to_ascii_lowercase()
            .starts_with("https://"),
        local_only: {
            let u = state.config.public_base_url.to_lowercase();
            let authority = u
                .split("://")
                .nth(1)
                .unwrap_or("")
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("");
            let host = match authority.strip_prefix('[') {
                Some(v6) => v6.split(']').next().unwrap_or(""),
                None => authority.split(':').next().unwrap_or(""),
            };
            crate::config::is_loopback_host(host)
        },
        private_targets_allowed: crate::webhook::allow_private_from_env(),
        // Filled in below from the payout settings (the most the server normally holds).
        hot_wallet_cap_sats: 0,
        unmatched_open: snap.counters["unmatched_payments_open"]
            .as_i64()
            .unwrap_or(0),
        webhooks_failed: snap.counters["shop_webhooks_failed"].as_i64().unwrap_or(0),
        webhook_configured: snap.webhook_configured,
        custom_webhooks_failed: snap.counters["custom_webhooks_failed"]
            .as_i64()
            .unwrap_or(0),
        custom_webhooks_active: snap.custom_webhooks_active,
        last_settlement_failed: last_withdrawal_failed(&snap.newest_withdrawal),
        // Pre-0.3.7 servers wrote kind='renew' rows into settlements; 0.3.7+
        // delegates renewals to barkd 0.9.1 and no longer writes those rows.
        // Never feed legacy failed rows into the alarm (they could never clear
        // on upgrade); renewal health is tracked via needs_refresh_sats and
        // alerts::count_unprotected_near_expiry instead.
        renewals_failing: 0,
        ..Default::default()
    };
    facts.wallet_reachable = wallet.get("offchain_sats").is_some();
    facts.offchain_sats = wallet.get("offchain_sats").and_then(Value::as_i64);
    facts.needs_refresh_sats = wallet.get("needs_refresh_sats").and_then(Value::as_i64);
    facts.asp_connected = wallet.get("asp_connected").and_then(Value::as_bool);
    facts.onchain_sats = wallet.get("onchain_sats").and_then(Value::as_i64);
    facts.exit_available = crate::emergency_exit::not_enabled_reason(
        &state.config.mode,
        wallet.get("network").and_then(Value::as_str),
    )
    .is_none();
    facts.live = state.config.mode == "live";
    facts.backup_checked = true;
    facts.backup_age_secs = snap.backup_downloaded_at.map(|t| now - t);
    facts.payout_delay_floored = state.config.payout_delay_is_floored();
    facts.transfer_unknown = snap.transfer_unknown;
    facts.payment_save_trouble = snap.payment_save_trouble;
    facts.wallet_update_needed = snap.wallet_update_needed;
    facts.exit_running_for_secs = snap.exit_started_at.map(|t| now - t);
    facts.exit_claimable = snap.exit_claimable;
    facts.wallet_network = wallet
        .get("network")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut payout_set = false;
    if let Some(s) = snap.payout {
        use crate::health_checks::Payout;
        facts.exit_opted_in = s.exit_opted_in;
        payout_set = s.active.is_some();
        if let Some(active) = s.active.as_deref() {
            // The most the server normally holds: the amount at which it
            // sends everything on.
            use crate::payout::Rail;
            let rail = Rail::of(active);
            let min = match rail {
                Rail::Ark => s.ark_min_override,
                Rail::Onchain => s.onchain_min_override,
            }
            .unwrap_or(rail.floor());
            facts.hot_wallet_cap_sats = min;
        }
        let invalid = s
            .active
            .as_deref()
            .is_some_and(|a| crate::payout::check(a, &state.config.mode).is_err());
        let pending_at = match (
            s.pending.as_ref().and(s.effective_at),
            snap.payout_pool_pending_at,
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        facts.payout = match (s.active.is_some(), pending_at) {
            (_, Some(at)) => Payout::ChangePending(at),
            (true, _) if invalid => Payout::Invalid,
            (true, _) => Payout::Set,
            (false, _) => Payout::NotSet,
        };
        facts.payout_changed_age_secs = s.changed_at.map(|t| now - t);
    }
    facts.server_version = crate::VERSION.to_string();
    facts.plugin_seen = snap.plugin_seen;
    facts.branta_key_error = snap.branta == "on_problem";
    facts.get_paid_active = snap.get_paid_active;
    // An automatic sweep is upcoming if a payment arrived recently (within two sweep
    // intervals plus a minute, so the sweep timer has not had time to run yet) or if
    // coins are currently renewing in an Ark round before sweeping.
    let sweep_grace_secs = (state.config.settlement_interval_secs as i64)
        .saturating_mul(2)
        .saturating_add(60);
    let payment_recent = snap
        .newest_payment_at
        .is_some_and(|at| now.saturating_sub(at) <= sweep_grace_secs);
    let renewing = wallet
        .get("in_round_sats")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        > 0
        || snap.counters["renewals_waiting"].as_i64().unwrap_or(0) > 0;
    facts.sweep_upcoming = payment_recent || renewing;
    // Add each check's Help-tab topic id (additive) so Home can open the
    // matching plain-English explanation without a second lookup. The warning
    // mapping itself lives in `crate::help`.
    let checks: Vec<Value> = crate::health_checks::build(&facts)
        .into_iter()
        .map(|c| {
            let mut v = serde_json::to_value(&c).unwrap_or(Value::Null);
            if let Some(topic) = crate::help::topic_for_warning(c.id) {
                v["help_topic"] = json!(topic);
            }
            v
        })
        .collect();

    let connections = json!({
        // Plain service names (`mempool`, `kraken`, ...), never host names.
        "price_sources": state.rates.configured_sources().iter().map(|s| s.config_name()).collect::<Vec<_>>(),
        "price_sources_answered": state.rates.usd_sources(),
        "price_sources_total": state.rates.sources_total(),
        "price_age_secs": state.rates.newest_age_secs(),
        "update_check": state.config.update_check,
        "shop_notifications": snap.webhook_configured,
        "custom_webhooks": snap.custom_webhooks_active,
        "phone_alerts": snap.phone_alerts,
        "branta": snap.branta,
    });

    Ok(Json(json!({
        "checks": checks,
        "mode": state.config.mode,
        "version": crate::VERSION,
        "counters": snap.counters,
        "recent_settlements": snap.recent_settlements,
        "wallet": wallet,
        // Dollars per bitcoin, for showing "(about $0.40)" next to sats; null when no price is known.
        "usd_per_btc": usd_per_btc,
        // The money Home shows next to sats: {code, source ("chosen", "shop" or "default"),
        // per_btc (null when no recent price: then only sats), choices}. Display only.
        "display_currency": snap.display,
        // The shop's optional logo and button colour, shown on checkout and admin screens.
        "brand": snap.brand,
        // Whether an automatic transfer has somewhere to go (Home explains a wait only then).
        "payout_set": payout_set,
        // Seconds since the price was last refreshed; null = never yet.
        "price_age_secs": state.rates.newest_age_secs(),
        // Which of the configured price sources answered last time.
        "price_sources": state.rates.usd_sources(),
        "price_sources_total": state.rates.sources_total(),
        // Settings -> Your money -> Bitcoin price sources.
        "price_sources_config": snap.price_sources_config,
        // Read-only summary of every outside service EBP may contact (additive).
        "connections": connections,
        // Read-only server-computed sales & checkout snapshot for the Home tab (additive).
        "analytics": snap.analytics,
    })))
}

#[derive(serde::Deserialize)]
pub struct PriceSourcesRequest {
    pub sources: Option<Vec<String>>,
}

/// `POST /admin/price-sources` — choose which public price sources to ask
/// (minimum 2 for resiliency), or `{"sources": null}` to reset to the default.
pub async fn set_price_sources(
    State(state): State<AppState>,
    _session: crate::routes::admin_session::AdminSession,
    Json(req): Json<PriceSourcesRequest>,
) -> Result<Json<Value>, AppError> {
    let next = match req.sources {
        Some(list) => Some(crate::rates::parse_source_names(&list).map_err(AppError::BadRequest)?),
        None => None,
    };
    let active = next
        .clone()
        .unwrap_or_else(|| state.config.rates_sources.clone());
    let rates = state.rates.clone();
    let view = state
        .db
        .call(move |c| {
            crate::rates::save_sources(c, next.as_deref())?;
            if let Ok(Some(store)) = crate::store::first(c) {
                let names = active
                    .iter()
                    .map(|k| k.name())
                    .collect::<Vec<_>>()
                    .join(", ");
                let (action, detail) = if next.is_some() {
                    (
                        "rates.sources_changed",
                        format!("price sources set to {names}"),
                    )
                } else {
                    (
                        "rates.sources_reset",
                        format!("price sources reset to default ({names})"),
                    )
                };
                let _ = crate::audit::record(c, &store.id, action, Some(&detail));
            }
            rates.set_sources(active);
            Ok(crate::rates::sources_view(c, &rates))
        })
        .await?;
    Ok(Json(view))
}

#[cfg(test)]
mod txid_link_tests {
    #[test]
    fn only_a_plain_transaction_id_is_passed_on_for_the_link() {
        let id = "ab".repeat(32);
        let ok = format!(r#"{{"offboard_txid":"{id}","movement_id":7}}"#);
        assert_eq!(super::offboard_txid(Some(&ok)), Some(id.clone()));
        let upper = format!(r#"{{"offboard_txid":"{}"}}"#, id.to_uppercase());
        assert_eq!(super::offboard_txid(Some(&upper)), Some(id));
        for bad in [
            r#"{"offboard_txid":"short"}"#,
            r#"{"offboard_txid":"javascript:alert(1)"}"#,
            r#"{"vtxos":["a"]}"#,
            "not json",
        ] {
            assert_eq!(super::offboard_txid(Some(bad)), None, "{bad}");
        }
        assert_eq!(super::offboard_txid(None), None);
    }
}

#[cfg(test)]
mod withdrawal_banner_tests {
    use super::*;

    fn row(kind: &str, status: &str) -> Value {
        json!({ "kind": kind, "status": status })
    }

    #[test]
    fn a_failed_renewal_is_not_a_failed_withdrawal() {
        // Newest first, as the status query returns them.
        let rows = vec![row("renew", "failed"), row("sweep_ark", "broadcast")];
        assert!(!last_withdrawal_failed(&rows));
        assert!(!last_withdrawal_failed(&[row("renew", "failed")]));
        assert!(!last_withdrawal_failed(&[row("consolidate", "failed")]));
    }

    #[test]
    fn a_failed_withdrawal_still_warns_until_a_later_one_works() {
        assert!(last_withdrawal_failed(&[
            row("renew", "renewed"),
            row("sweep_ark", "failed"),
            row("sweep_ark", "broadcast"),
        ]));
        assert!(last_withdrawal_failed(&[row("sweep_refused", "failed")]));
        assert!(!last_withdrawal_failed(&[
            row("sweep_ark", "broadcast"),
            row("sweep_ark", "failed"),
        ]));
        assert!(!last_withdrawal_failed(&[]));
    }
}

#[cfg(test)]
mod status_snapshot_tests {
    use super::*;

    #[tokio::test]
    async fn single_db_snapshot_collects_counters_payments_and_settings() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let rates = crate::rates::RateService::new();
        let now = 1_800_000_000_i64;

        db.call(move |conn| {
            let (store, _, _) =
                crate::store::create(conn, "Snapshot Shop", Some("https://shop.example/hook"))?;
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, ark_address, onchain_address, expires_at, created_at, source)
                 VALUES ('inv_1', ?1, 'paid', 120000, 'tark1a', 'tb1a', ?2, ?2, 'shop'),
                        ('inv_2', ?1, 'pending', 5000, 'tark1b', 'tb1b', ?2, ?2, 'shop'),
                        ('inv_3', ?1, 'pending', 6000, 'tark1c', 'tb1c', ?2, ?2, 'manual'),
                        ('inv_4', ?1, 'pending', 7000, 'tark1d', 'tb1d', ?2, ?2, 'pay_link')",
                params![store.id, now - 60],
            )?;
            conn.execute(
                "INSERT INTO payments (id, invoice_id, rail, amount_sats, detected_at)
                 VALUES ('p1', 'inv_1', 'ark', 70000, ?1),
                        ('p2', 'inv_1', 'ark', 50000, ?2)",
                params![now - 120, now - 30],
            )?;
            conn.execute(
                "INSERT INTO audit_log (id, store_id, action, created_at)
                 VALUES ('a1', ?1, 'admin.backup_downloaded', ?2)",
                params![store.id, now - 3600],
            )?;
            crate::settings::set(conn, crate::shop_plugin::KEY, "0.3.5-rc1")?;
            Ok(())
        })
        .await
        .unwrap();

        let snap = db
            .call(move |conn| read_status_snapshot(conn, &rates, None, "test", now))
            .await
            .unwrap();

        assert_eq!(snap.counters["invoices_pending"], 3);
        assert_eq!(snap.counters["invoices_pending_shop"], 1);
        assert_eq!(snap.counters["invoices_pending_manual"], 1);
        assert_eq!(snap.counters["invoices_pending_pay_link"], 1);
        assert_eq!(snap.counters["received_sats_total"], 120_000);
        assert_eq!(snap.counters["payments_counted"], 2);
        assert_eq!(snap.counters["milestone_sats"], 100_000);
        assert_eq!(snap.newest_payment_at, Some(now - 30));
        assert_eq!(snap.backup_downloaded_at, Some(now - 3600));
        assert!(snap.webhook_configured);
        assert_eq!(snap.plugin_seen.as_deref(), Some("0.3.5-rc1"));
        assert_eq!(snap.display["code"], "USD");
    }

    #[tokio::test]
    async fn fetch_wallet_status_runs_barkd_calls_concurrently_and_handles_partial_errors() {
        use axum::{http::StatusCode, routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let delay = Duration::from_millis(120);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));

        let bump = |cur: Arc<AtomicUsize>, max: Arc<AtomicUsize>| {
            let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
            max.fetch_max(now, Ordering::SeqCst);
        };

        let make_delayed = |body: &'static str,
                            status: StatusCode,
                            cur: Arc<AtomicUsize>,
                            max: Arc<AtomicUsize>| {
            move || {
                let cur = cur.clone();
                let max = max.clone();
                async move {
                    bump(cur.clone(), max);
                    tokio::time::sleep(delay).await;
                    cur.fetch_sub(1, Ordering::SeqCst);
                    (status, [("content-type", "application/json")], body)
                }
            }
        };

        let app = Router::new()
            .route(
                "/api/v1/wallet/balance",
                get(make_delayed(
                    r#"{"spendable_sat":1500,"needs_refresh_sat":0,"pending_lightning_send_sat":0,"claimable_lightning_receive_sat":0,"pending_in_round_sat":0,"pending_board_sat":0,"pending_arkoor_send_sat":0,"pending_offboard_sat":0,"pending_exit_sat":0}"#,
                    StatusCode::OK,
                    in_flight.clone(),
                    max_in_flight.clone(),
                )),
            )
            .route(
                "/api/v1/onchain/balance",
                get(make_delayed(
                    r#"{"trusted_spendable_sat":10000,"immature_sat":0,"trusted_pending_sat":0,"untrusted_pending_sat":0,"confirmed_sat":10000}"#,
                    StatusCode::OK,
                    in_flight.clone(),
                    max_in_flight.clone(),
                )),
            )
            .route(
                "/api/v1/wallet/vtxos",
                get(make_delayed(
                    r#"[{"id":"v1","amount_sat":1500,"expiry_height":900500,"state":{"type":"spendable"}}]"#,
                    StatusCode::OK,
                    in_flight.clone(),
                    max_in_flight.clone(),
                )),
            )
            .route(
                "/api/v1/wallet/rounds",
                get(make_delayed(
                    r#"[{"id":1,"state":"delegated-pending","scheduled_height":900400,"status":{"status":"pending"},"participation":{"inputs":["v1"],"outputs":[]},"unlock_hash":null,"funding_txid":null}]"#,
                    StatusCode::OK,
                    in_flight.clone(),
                    max_in_flight.clone(),
                )),
            )
            .route(
                "/api/v1/wallet/connected",
                get(make_delayed(
                    r#"{"connected":true}"#,
                    StatusCode::OK,
                    in_flight.clone(),
                    max_in_flight.clone(),
                )),
            )
            .route(
                "/api/v1/wallet/ark-info",
                get(make_delayed(
                    r#"{"network":"signet"}"#,
                    StatusCode::OK,
                    in_flight.clone(),
                    max_in_flight.clone(),
                )),
            )
            .route(
                "/api/v1/wallet/next-round",
                get(make_delayed(
                    r#"{"start_time":"2027-01-01T00:00:00Z"}"#,
                    StatusCode::OK,
                    in_flight.clone(),
                    max_in_flight.clone(),
                )),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(
            format!("http://{addr}/api/v1"),
            "test-token",
        ))
        .unwrap();

        let t0 = Instant::now();
        let w = fetch_wallet_status(&client, true).await;
        let elapsed = t0.elapsed();
        srv.abort();

        // All 7 requests ran concurrently (peak concurrency >= 4) and finished
        // well under the 7 * 120ms = 840ms sequential floor.
        assert!(
            max_in_flight.load(Ordering::SeqCst) >= 4,
            "expected concurrent barkd calls, max_in_flight={}",
            max_in_flight.load(Ordering::SeqCst)
        );
        assert!(
            elapsed < Duration::from_millis(650),
            "expected concurrent fetch under 650ms, took {elapsed:?}"
        );
        assert_eq!(w["offchain_sats"], 1500);
        assert_eq!(w["onchain_sats"], 10000);
        assert_eq!(w["in_round_sats"], 0);
        assert_eq!(w["in_round_coins"], 0);
        assert_eq!(w["asp_connected"], true);
        assert_eq!(w["network"], "signet");
        assert!(w["next_round_at"].as_str().is_some());
        assert!(w.get("error").is_none());

        // Partial failure: balances fails (500), connected + ark-info still succeed.
        let flaky = Router::new()
            .route(
                "/api/v1/wallet/balance",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
            )
            .route(
                "/api/v1/onchain/balance",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
            )
            .route(
                "/api/v1/wallet/vtxos",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
            )
            .route(
                "/api/v1/wallet/rounds",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
            )
            .route(
                "/api/v1/wallet/connected",
                get(|| async {
                    (
                        [("content-type", "application/json")],
                        r#"{"connected":true}"#,
                    )
                }),
            )
            .route(
                "/api/v1/wallet/ark-info",
                get(|| async {
                    (
                        [("content-type", "application/json")],
                        r#"{"network":"bitcoin"}"#,
                    )
                }),
            );
        let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a2 = l2.local_addr().unwrap();
        let s2 = tokio::spawn(async move {
            let _ = axum::serve(l2, flaky).await;
        });
        let c2 = BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(
            format!("http://{a2}/api/v1"),
            "test-token",
        ))
        .unwrap();
        let w2 = fetch_wallet_status(&c2, false).await;
        s2.abort();
        assert!(w2["error"].as_str().is_some_and(|e| e.contains("balances")));
        assert_eq!(w2["asp_connected"], true);
        assert_eq!(w2["network"], "bitcoin");
        assert!(w2.get("onchain_sats").is_none());
    }

    #[tokio::test]
    async fn latest_completed_sweep_at_matches_sent_later_edges_and_uses_index() {
        let db = crate::db::Db::open(":memory:").unwrap();
        db.call(|conn| {
            // Empty table -> None.
            assert_eq!(latest_completed_sweep_at(conn)?, None);

            // Non-completed sweeps and upkeep rows must not count.
            for (id, kind, status, at) in [
                ("w1", "sweep_ark", "waiting", 100_i64),
                ("f1", "sweep_onchain", "failed", 200),
                ("r1", "renew", "broadcast", 300),
                ("c1", "consolidate", "confirmed", 400),
                ("e1", "exit_claim", "done", 500),
            ] {
                conn.execute(
                    "INSERT INTO settlements (id, kind, amount_sats, destination, status, created_at)
                     VALUES (?1, ?2, 1000, 'ark1testdestination', ?3, ?4)",
                    params![id, kind, status, at],
                )?;
            }
            assert_eq!(latest_completed_sweep_at(conn)?, None);

            // Completed sweeps (broadcast, done, confirmed) advance the watermark,
            // including edge cases at the exact same timestamp and newer waiting rows.
            for (id, kind, status, at) in [
                ("s_done", "sweep", "done", 150_i64),
                ("s_bcast", "sweep_ark", "broadcast", 250),
                ("s_conf", "sweep_onchain", "confirmed", 350),
                ("w_same", "sweep_ark", "waiting", 350),
                ("w_after", "sweep_ark", "waiting", 351),
                ("r_wait", "renew", "waiting", 100),
            ] {
                conn.execute(
                    "INSERT INTO settlements (id, kind, amount_sats, destination, status, created_at)
                     VALUES (?1, ?2, 1000, 'ark1testdestination', ?3, ?4)",
                    params![id, kind, status, at],
                )?;
            }
            assert_eq!(latest_completed_sweep_at(conn)?, Some(350));

            // Verify exact row-by-row equivalence with the previous correlated EXISTS.
            let latest_sent = latest_completed_sweep_at(conn)?;
            let mut stmt = conn.prepare(
                "SELECT id,
                        (status = 'waiting' AND kind LIKE 'sweep%' AND ?1 IS NOT NULL AND created_at < ?1),
                        (status = 'waiting' AND kind LIKE 'sweep%' AND EXISTS (
                            SELECT 1 FROM settlements later
                            WHERE later.kind LIKE 'sweep%'
                              AND later.status IN ('broadcast', 'done', 'confirmed')
                              AND later.created_at > settlements.created_at))
                 FROM settlements ORDER BY id",
            )?;
            let pairs: Vec<(String, i64, i64)> = stmt
                .query_map(params![latest_sent], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            assert!(!pairs.is_empty());
            for (id, fast, legacy) in &pairs {
                assert_eq!(fast, legacy, "mismatch on row {id}");
            }
            // Spot-check the tricky boundaries explicitly.
            let flag = |id: &str| pairs.iter().find(|p| p.0 == id).unwrap().1 != 0;
            assert!(flag("w1"), "waiting sweep before latest completed sweep");
            assert!(
                !flag("w_same"),
                "same-second waiting sweep is not sent_later"
            );
            assert!(
                !flag("w_after"),
                "waiting sweep after latest completed sweep"
            );
            assert!(!flag("r_wait"), "waiting renew is not a sweep");
            assert!(!flag("s_conf"), "completed sweep itself is not sent_later");

            // Confirm SQLite walks idx_settlements_created with no correlated subquery.
            let plan: String = conn
                .prepare(
                    "EXPLAIN QUERY PLAN
                     SELECT created_at FROM settlements
                     WHERE kind LIKE 'sweep%'
                       AND status IN ('broadcast', 'done', 'confirmed')
                     ORDER BY created_at DESC LIMIT 1",
                )?
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<Result<Vec<_>, _>>()?
                .join("\n");
            assert!(
                plan.contains("idx_settlements_created"),
                "expected idx_settlements_created in plan: {plan}"
            );
            assert!(
                !plan.contains("CORRELATED"),
                "unexpected correlated subquery in plan: {plan}"
            );
            Ok::<(), AppError>(())
        })
        .await
        .unwrap();
    }

    static TEST_CACHE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn wallet_status_cache_coalesces_concurrent_probes_into_single_flight() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        let _guard = TEST_CACHE_LOCK.lock().await;
        let balance_hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&balance_hits);

        let (base, _) = crate::wallet::barkd::mock::spawn(move |req| {
            std::thread::sleep(Duration::from_millis(120));
            match req.route() {
                "/api/v1/wallet/balance" => {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    (
                        200,
                        r#"{"spendable_sat":4200,"needs_refresh_sat":0}"#.to_string(),
                    )
                }
                "/api/v1/onchain/balance" => (
                    200,
                    r#"{"trusted_spendable_sat":5000,"confirmed_sat":5000}"#.to_string(),
                ),
                "/api/v1/wallet/vtxos" => (200, "[]".to_string()),
                "/api/v1/wallet/rounds" => (200, "[]".to_string()),
                "/api/v1/wallet/connected" => (200, r#"{"connected":true}"#.to_string()),
                "/api/v1/wallet/ark-info" => (200, r#"{"network":"signet"}"#.to_string()),
                _ => (404, "{}".to_string()),
            }
        });

        let client = Arc::new(
            BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(base, "test-token")).unwrap(),
        );
        let mut tasks = Vec::new();
        for _ in 0..10 {
            let c = Arc::clone(&client);
            tasks.push(tokio::spawn(async move {
                fetch_wallet_status_cached(&c, false).await
            }));
        }
        for t in tasks {
            let w = t.await.unwrap();
            assert_eq!(w["offchain_sats"], 4200);
            assert_eq!(w["asp_connected"], true);
        }
        assert_eq!(
            balance_hits.load(Ordering::SeqCst),
            1,
            "10 concurrent dashboard loads must coalesce into 1 barkd probe"
        );

        // Immediate follow-up hits the 5s positive cache (0 new RPCs).
        let cached = fetch_wallet_status_cached(&client, false).await;
        assert_eq!(cached["offchain_sats"], 4200);
        assert_eq!(balance_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn wallet_status_cache_bounds_hung_barkd_and_caches_errors_until_invalidated() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let _guard = TEST_CACHE_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_srv = Arc::clone(&accepted);

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                accepted_srv.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 512];
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                    }
                });
            }
        });

        let client = Arc::new(
            BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(
                format!("http://{addr}/api/v1"),
                "test-token",
            ))
            .unwrap(),
        );

        // 6 concurrent callers against a hung barkd coalesce into 1 bounded probe.
        let t0 = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..6 {
            let c = Arc::clone(&client);
            tasks.push(tokio::spawn(async move {
                fetch_wallet_status_cached_with_timeout(&c, false, Duration::from_millis(200)).await
            }));
        }
        for t in tasks {
            let w = t.await.unwrap();
            assert!(w.get("offchain_sats").is_none());
            assert!(
                w["error"].as_str().is_some_and(|e| e.contains("timed out")),
                "expected timeout error, got: {w}"
            );
        }
        assert!(
            t0.elapsed() < Duration::from_millis(850),
            "hung barkd probe must complete near timeout, took {:?}",
            t0.elapsed()
        );
        let hits_after_first = accepted.load(Ordering::SeqCst);
        assert!(
            hits_after_first <= 6,
            "singleflight must issue at most 1 probe (6 RPCs), saw {hits_after_first}"
        );

        // Follow-up within the negative cache TTL returns immediately with 0 new RPCs.
        let t1 = Instant::now();
        let cached_err =
            fetch_wallet_status_cached_with_timeout(&client, false, Duration::from_millis(200))
                .await;
        assert!(cached_err["error"].is_string());
        assert!(
            t1.elapsed() < Duration::from_millis(50),
            "negative cache hit should be instant, took {:?}",
            t1.elapsed()
        );
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            hits_after_first,
            "negative cache must prevent hammering hung barkd"
        );

        // Explicit invalidation clears the negative cache immediately.
        invalidate_wallet_status_cache();
        let _ = fetch_wallet_status_cached_with_timeout(&client, false, Duration::from_millis(150))
            .await;
        assert!(
            accepted.load(Ordering::SeqCst) > hits_after_first,
            "invalidation must trigger a fresh probe"
        );
    }

    #[tokio::test]
    async fn home_analytics_computes_windows_trends_conversion_top_item_and_sparkline() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let (store, _, _) = db
            .call(|c| crate::store::create(c, "Test Shop", None))
            .await
            .unwrap();
        let now: i64 = 1_770_000_000;

        // 1. Brand-new empty store reports has_activity = false and zeroed windows.
        let empty = db.call(move |c| read_home_analytics(c, now)).await.unwrap();
        assert_eq!(empty["has_activity"], false);
        assert_eq!(empty["d30"]["sales_sats"], 0);
        assert_eq!(empty["d30"]["conversion_pct"], Value::Null);
        assert_eq!(empty["d30"]["trend_pct"], Value::Null);
        assert_eq!(empty["daily_7d"].as_array().unwrap().len(), 7);

        // 2. Populate realistic multi-window, multi-channel invoices + cart line items.
        let sid = store.id.clone();
        db.call(move |c| {
            let insert_inv = |id: &str,
                              source: &str,
                              status: &str,
                              sats: i64,
                              paid_sats: i64,
                              created_at: i64,
                              paid_at: Option<i64>,
                              meta: &str| {
                c.execute(
                    "INSERT INTO invoices (
                        id, store_id, status, amount_sats, ark_address, onchain_address,
                        expires_at, paid_at, paid_sats, metadata_json, created_at, source
                     ) VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        id,
                        &sid,
                        status,
                        sats,
                        format!("tark1{id}"),
                        created_at + 900,
                        paid_at,
                        paid_sats,
                        meta,
                        created_at,
                        source
                    ],
                )
                .unwrap();
            };

            // Inside last 7 days:
            // - Paid cart Pay Page invoice (2 Zines + 1 Mug, 50,000 sats) 2 hours ago
            insert_inv(
                "inv_cart",
                "pay_link",
                "paid",
                50_000,
                50_000,
                now - 7_200,
                Some(now - 7_100),
                r#"{"pay_link_title":"Cart order","pay_link_qty":3}"#,
            );
            c.execute(
                "INSERT INTO invoice_line_items (
                    invoice_id, store_id, pay_link_id, pay_link_slug, title_snapshot,
                    currency, unit_amount_str, unit_amount_minor, quantity, position
                 ) VALUES
                    ('inv_cart', ?1, NULL, 'zine', 'Bitcoin Zine', 'SATS', '20000', 20000, 2, 0),
                    ('inv_cart', ?1, NULL, 'mug', 'Coffee Mug', 'SATS', '10000', 10000, 1, 1)",
                params![&sid],
            )
            .unwrap();
            // - Single-item Pay Page overpaid (2 more Zines, 40,500 sats) 3 days ago
            insert_inv(
                "inv_single",
                "pay_link",
                "overpaid",
                40_000,
                40_500,
                now - 3 * ANALYTICS_DAY,
                Some(now - 3 * ANALYTICS_DAY + 60),
                r#"{"pay_link_title":"Bitcoin Zine","pay_link_qty":2}"#,
            );
            // - Shop paid order (30,000 sats) 2 days ago
            insert_inv(
                "inv_shop_7d",
                "shop",
                "paid",
                30_000,
                30_000,
                now - 2 * ANALYTICS_DAY,
                Some(now - 2 * ANALYTICS_DAY + 30),
                "{}",
            );
            // - Expired checkout 1 day ago (counts in finished_count)
            insert_inv(
                "inv_exp_7d",
                "shop",
                "expired",
                10_000,
                0,
                now - ANALYTICS_DAY,
                None,
                "{}",
            );
            // - Currently pending checkout (must NOT lower conversion rate)
            insert_inv(
                "inv_pend_now",
                "shop",
                "pending",
                10_000,
                0,
                now - 60,
                None,
                "{}",
            );

            // Prior 7d window (10 days ago, still inside 30d): manual invoice 60,000 sats
            insert_inv(
                "inv_man_10d",
                "manual",
                "paid",
                60_000,
                60_000,
                now - 10 * ANALYTICS_DAY,
                Some(now - 10 * ANALYTICS_DAY + 100),
                "{}",
            );
            // Prior 30d window (40 days ago): shop invoice 90,000 sats
            insert_inv(
                "inv_shop_40d",
                "shop",
                "paid",
                90_000,
                90_000,
                now - 40 * ANALYTICS_DAY,
                Some(now - 40 * ANALYTICS_DAY + 100),
                "{}",
            );
            Ok::<_, AppError>(())
        })
        .await
        .unwrap();

        let an = db.call(move |c| read_home_analytics(c, now)).await.unwrap();
        assert_eq!(an["has_activity"], true);

        // 7d: 50,000 + 40,500 + 30,000 = 120,500 sats across 3 paid (avg 40,166); prev 7d = 60,000 -> +100%
        // conversion: 3 paid out of 4 finished (pending excluded) = 75%
        assert_eq!(an["d7"]["sales_sats"], 120_500);
        assert_eq!(an["d7"]["paid_count"], 3);
        assert_eq!(an["d7"]["avg_order_sats"], 40_166);
        assert_eq!(an["d7"]["trend_pct"], 100);
        assert_eq!(an["d7"]["finished_count"], 4);
        assert_eq!(an["d7"]["paid_created_count"], 3);
        assert_eq!(an["d7"]["conversion_pct"], 75);
        assert_eq!(an["d7"]["by_source"]["pay_link"], 2);
        assert_eq!(an["d7"]["by_source"]["shop"], 1);
        assert_eq!(an["d7"]["by_source"]["manual"], 0);
        // Top item combines cart line item (2) + single-item metadata (2) = 4 units across 2 orders (no double-count of 'Cart order').
        assert_eq!(an["d7"]["top_item"]["title"], "Bitcoin Zine");
        assert_eq!(an["d7"]["top_item"]["units"], 4);
        assert_eq!(an["d7"]["top_item"]["orders"], 2);

        // 30d: 120,500 + 60,000 = 180,500 sats across 4 paid; prev 30d = 90,000 -> +100%
        // conversion: 4 paid out of 5 finished = 80%
        assert_eq!(an["d30"]["sales_sats"], 180_500);
        assert_eq!(an["d30"]["paid_count"], 4);
        assert_eq!(an["d30"]["trend_pct"], 100);
        assert_eq!(an["d30"]["conversion_pct"], 80);
        assert_eq!(an["d30"]["by_source"]["manual"], 1);

        // All time: 180,500 + 90,000 = 270,500 across 5 paid (6 finished -> 83%), trend_pct is null.
        assert_eq!(an["all"]["sales_sats"], 270_500);
        assert_eq!(an["all"]["paid_count"], 5);
        assert_eq!(an["all"]["finished_count"], 6);
        assert_eq!(an["all"]["conversion_pct"], 83);
        assert_eq!(an["all"]["trend_pct"], Value::Null);

        // Sparkline: bucket 6 (days_ago=0) has peak 50,000 sats -> level 10; empty buckets -> level 0.
        let bars = an["daily_7d"].as_array().unwrap();
        assert_eq!(bars.len(), 7);
        assert_eq!(bars[6]["days_ago"], 0);
        assert_eq!(bars[6]["sales_sats"], 50_000);
        assert_eq!(bars[6]["level"], 10);
        assert_eq!(bars[0]["sales_sats"], 0);
        assert_eq!(bars[0]["level"], 0);
    }

    #[tokio::test]
    async fn analytics_folds_pruned_pay_links_and_survives_malformed_metadata() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let now = 1_780_000_000_i64;
        db.call(move |c| {
            let (s, _, _) = crate::store::create(c, "Robust Shop", None)?;
            // Paid Pay Page invoice with valid metadata + another with malformed metadata_json
            c.execute(
                "INSERT INTO invoices (id, store_id, source, status, amount_sats, paid_sats, ark_address, onchain_address, created_at, expires_at, paid_at, metadata_json)
                 VALUES
                   ('p_ok', ?1, 'pay_link', 'paid', 20000, 20000, 'ark1_p_ok', '', ?2, ?3, ?2, '{\"pay_link_title\":\"Coffee\",\"pay_link_qty\":2}'),
                   ('p_bad_json', ?1, 'pay_link', 'paid', 10000, 10000, 'ark1_p_bad', '', ?2, ?3, ?2, '{not valid json'),
                   ('exp_10d', ?1, 'pay_link', 'expired', 10000, 0, 'ark1_exp_10d', '', ?4, ?5, NULL, '{}'),
                   ('exp_40d', ?1, 'pay_link', 'expired', 10000, 0, 'ark1_exp_40d', '', ?6, ?7, NULL, '{}')",
                params![
                    &s.id,
                    now - ANALYTICS_DAY,
                    now,
                    now - 10 * ANALYTICS_DAY,
                    now - 10 * ANALYTICS_DAY + 900,
                    now - 40 * ANALYTICS_DAY,
                    now - 40 * ANALYTICS_DAY + 900,
                ],
            )?;
            let before = read_home_analytics(c, now)?;
            assert_eq!(before["d30"]["finished_count"], 3);
            assert_eq!(before["all"]["finished_count"], 4);
            assert_eq!(before["d7"]["top_item"]["title"], "Coffee");
            assert_eq!(before["d7"]["top_item"]["units"], 2);

            // Sweep prunes both 10d-old and 40d-old unpaid pay_links; conversion denominators
            // must remain identical (`d30` finished = 3, `all` finished = 4).
            let swept = crate::retention::sweep_at(c, now)?;
            assert_eq!(swept.unpaid_pay_links, 2);

            let after = read_home_analytics(c, now)?;
            assert_eq!(after["d30"]["finished_count"], 3);
            assert_eq!(after["d30"]["conversion_pct"], before["d30"]["conversion_pct"]);
            assert_eq!(after["all"]["finished_count"], 4);
            assert_eq!(after["all"]["conversion_pct"], before["all"]["conversion_pct"]);
            Ok::<_, AppError>(())
        })
        .await
        .unwrap();
    }
}
