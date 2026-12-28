//! Late / unmatched payment ledger (beta hardening).
//!
//! The watcher records payments that arrive at the address of an invoice
//! that is no longer `pending` (expired, cancelled, already settled) in the
//! `unmatched_payments` table instead of dropping them (see
//! `invoice::record_unmatched`). The funds are in the till; the merchant
//! decides what to do (refund the customer, or fulfil the order manually).
//! These endpoints let a store see its own rows and mark them handled.
//!
//! Scoping: a row belongs to a store through `invoice_id -> invoices.store_id`.
//! Rows are never returned across stores.

use axum::extract::{Path, Query, State};
use axum::Json;
use rusqlite::params;
use serde::Serialize;

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::routes::AppState;
use crate::util::{now_unix, to_rfc3339};

/// `?limit=` (default 100, max 500) and `?offset=` (R12).
#[derive(Debug, serde::Deserialize)]
pub struct ListQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct UnmatchedPaymentView {
    pub id: String,
    pub invoice_id: Option<String>,
    pub order_id: Option<String>,
    /// `shop`, `manual` (an invoice from the Invoices tab) or `none` (money at
    /// an address of no payment request: reason `unknown_address`, or
    /// `exit_fees` for the emergency withdrawal's fee money).
    pub source: String,
    /// For an invoice from the Invoices tab: its number and customer name, so
    /// Alerts can say which invoice the money was for.
    pub invoice_number: Option<String>,
    pub customer_name: Option<String>,
    /// For a late/duplicate payment on a Pay Page invoice: the page title,
    /// unit quantity, and optional buyer contact, so Alerts can identify which
    /// Pay Page was paid and how to reach the buyer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_link_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_link_qty: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buyer_contact: Option<crate::pay_links::BuyerContact>,
    pub rail: String,
    pub amount_sats: i64,
    /// `invoice_expired` | `invoice_closed` | `paid_after_expiry` | `onchain_rail_disabled` | `could_not_be_recorded`
    pub reason: String,
    pub detected_at: String,
    /// RFC 3339 once the merchant marked it handled; `null` while open.
    pub resolved_at: Option<String>,
}

/// `GET /api/v1/unmatched-payments` — this store's late/unmatched payments,
/// open ones first, newest first.
pub async fn list(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Query(page): Query<ListQuery>,
) -> Result<Json<Vec<UnmatchedPaymentView>>, AppError> {
    let store_id = auth.store.id.clone();
    let limit = page.limit.unwrap_or(100).clamp(1, 500);
    let offset = page.offset.unwrap_or(0).max(0);
    let rows = state
        .db
        .call(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT u.id, u.invoice_id, i.order_id, u.rail, u.amount_sats, u.reason,
                        u.detected_at, u.resolved_at, i.source, i.invoice_number, i.customer_name,
                        i.metadata_json
                 FROM unmatched_payments u
                 LEFT JOIN invoices i ON i.id = u.invoice_id
                 -- One store per server: money at an address of no payment
                 -- request (no invoice) belongs to it too.
                 WHERE i.store_id = ?1 OR u.invoice_id IS NULL
                 ORDER BY (u.resolved_at IS NOT NULL), u.detected_at DESC, u.id
                 LIMIT ?2 OFFSET ?3",
            )?;
            let mut rows = stmt
                .query_map(params![store_id, limit, offset], |row| {
                    let source = row
                        .get::<_, Option<String>>(8)?
                        .unwrap_or_else(|| "none".to_string());
                    let metadata_json: Option<String> = row.get(11)?;
                    let (pay_link_title, pay_link_qty) = if source == "pay_link" {
                        let meta_str = metadata_json.as_deref().unwrap_or("");
                        let title = serde_json::from_str::<serde_json::Value>(meta_str)
                            .ok()
                            .and_then(|v| {
                                v.get("pay_link_title")
                                    .and_then(|t| t.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            });
                        let qty = Some(crate::pay_links::parse_metadata_quantity(meta_str));
                        (title, qty)
                    } else {
                        (None, None)
                    };
                    Ok(UnmatchedPaymentView {
                        id: row.get(0)?,
                        invoice_id: row.get(1)?,
                        order_id: row.get(2)?,
                        rail: row.get(3)?,
                        amount_sats: row.get(4)?,
                        reason: row.get(5)?,
                        detected_at: to_rfc3339(row.get::<_, i64>(6)?),
                        resolved_at: row.get::<_, Option<i64>>(7)?.map(to_rfc3339),
                        source,
                        invoice_number: row.get(9)?,
                        customer_name: row.get(10)?,
                        pay_link_title,
                        pay_link_qty,
                        buyer_contact: None,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let pl_ids: Vec<String> = rows
                .iter()
                .filter(|r| r.source == "pay_link")
                .filter_map(|r| r.invoice_id.clone())
                .collect();
            if !pl_ids.is_empty() {
                let contacts =
                    crate::pay_links::get_invoice_contacts_for_invoices(conn, &store_id, &pl_ids)?;
                for r in &mut rows {
                    if r.source == "pay_link" {
                        if let Some(ref inv_id) = r.invoice_id {
                            r.buyer_contact = contacts.get(inv_id).cloned();
                        }
                    }
                }
            }
            Ok(rows)
        })
        .await?;
    Ok(Json(rows))
}

/// `POST /api/v1/unmatched-payments/{id}/resolve` — mark a row handled
/// (refunded / fulfilled manually). Idempotent; 404 for other stores' rows.
pub async fn resolve(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let changed = state
        .db
        .call(move |conn| {
            let owned: i64 = conn.query_row(
                "SELECT COUNT(*) FROM unmatched_payments u
                 LEFT JOIN invoices i ON i.id = u.invoice_id
                 WHERE u.id = ?1 AND (i.store_id = ?2 OR u.invoice_id IS NULL)",
                params![id, store_id],
                |row| row.get(0),
            )?;
            if owned == 0 {
                return Err(AppError::NotFound);
            }
            conn.execute(
                "UPDATE unmatched_payments SET resolved_at = ?1
                 WHERE id = ?2 AND resolved_at IS NULL",
                params![now_unix(), id],
            )?;
            crate::audit::record(conn, &store_id, "unmatched_payment.resolved", Some(&id))?;
            Ok(true)
        })
        .await?;
    Ok(Json(serde_json::json!({ "resolved": changed })))
}
