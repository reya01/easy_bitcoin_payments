//! Webhook delivery log, one-tap re-send, and the audit trail (store-scoped).
//!
//! Closes the spec's Phase 2 "delivery log + re-send" for the API surface
//! (a dashboard UI is separate). Payload bodies are not returned.

use axum::extract::{Path, Query, State};
use axum::Json;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::routes::AppState;
use crate::util::{now_unix, to_rfc3339};

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Deliveries only: `pending` | `delivered` | `failed`.
    pub status: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DeliveryView {
    pub id: String,
    pub invoice_id: String,
    pub event: String,
    pub status: String,
    pub attempts: i64,
    pub next_attempt_at: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub delivered_at: Option<String>,
    /// Custom webhook endpoint id when delivered to a custom endpoint (`None` for the shop webhook; additive).
    pub endpoint_id: Option<String>,
    /// Custom webhook endpoint label when available (additive).
    pub endpoint_label: Option<String>,
    /// Whether the custom webhook endpoint is currently active (`None` for shop
    /// webhooks or deleted custom endpoints; additive).
    pub endpoint_active: Option<bool>,
}

/// `GET /api/v1/webhook-deliveries?status=&limit=&offset=`
pub async fn list(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Query(q): Query<PageQuery>,
) -> Result<Json<Vec<DeliveryView>>, AppError> {
    let store_id = auth.store.id.clone();
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0).max(0);
    let status = match q.status.as_deref() {
        None => None,
        Some(s @ ("pending" | "delivered" | "failed")) => Some(s.to_string()),
        Some(_) => {
            return Err(AppError::BadRequest(
                "status must be pending, delivered or failed".into(),
            ))
        }
    };
    let rows = state
        .db
        .call(move |conn| {
            let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<DeliveryView> {
                let pending: String = r.get(3)?;
                Ok(DeliveryView {
                    id: r.get(0)?,
                    invoice_id: r.get(1)?,
                    event: r.get(2)?,
                    attempts: r.get(4)?,
                    next_attempt_at: if pending == "pending" {
                        Some(to_rfc3339(r.get::<_, i64>(5)?))
                    } else {
                        None
                    },
                    status: pending,
                    last_error: r.get(6)?,
                    created_at: to_rfc3339(r.get::<_, i64>(7)?),
                    delivered_at: r.get::<_, Option<i64>>(8)?.map(to_rfc3339),
                    endpoint_id: r.get(9)?,
                    endpoint_label: r.get(10)?,
                    endpoint_active: r.get::<_, Option<i64>>(11)?.map(|v| v != 0),
                })
            };
            let rows = match status {
                Some(st) => {
                    let mut stmt = conn.prepare(
                        "SELECT d.id, d.invoice_id, d.event, d.status, d.attempts, d.next_attempt_at,
                                d.last_error, d.created_at, d.delivered_at, d.endpoint_id, e.label, e.active
                         FROM webhook_deliveries d
                         LEFT JOIN webhook_endpoints e ON e.id = d.endpoint_id
                         WHERE d.store_id = ?1 AND d.status = ?2
                         ORDER BY d.created_at DESC, d.id
                         LIMIT ?3 OFFSET ?4",
                    )?;
                    let mapped = stmt
                        .query_map(params![store_id, st, limit, offset], map_row)?
                        .collect::<Result<Vec<_>, _>>()?;
                    mapped
                }
                None => {
                    let mut stmt = conn.prepare(
                        "SELECT d.id, d.invoice_id, d.event, d.status, d.attempts, d.next_attempt_at,
                                d.last_error, d.created_at, d.delivered_at, d.endpoint_id, e.label, e.active
                         FROM webhook_deliveries d
                         LEFT JOIN webhook_endpoints e ON e.id = d.endpoint_id
                         WHERE d.store_id = ?1
                         ORDER BY d.created_at DESC, d.id
                         LIMIT ?2 OFFSET ?3",
                    )?;
                    let mapped = stmt
                        .query_map(params![store_id, limit, offset], map_row)?
                        .collect::<Result<Vec<_>, _>>()?;
                    mapped
                }
            };
            Ok(rows)
        })
        .await?;
    Ok(Json(rows))
}

/// `POST /api/v1/webhook-deliveries/{id}/resend` — queue the delivery again
/// now (attempts reset). The idempotency key is unchanged, so a receiver that
/// already processed it should dedupe; this is for outages on their side.
pub async fn resend(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    use rusqlite::OptionalExtension as _;
    let store_id = auth.store.id.clone();
    state
        .db
        .call(move |conn| {
            let row: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT status, endpoint_id FROM webhook_deliveries
                     WHERE id = ?1 AND store_id = ?2",
                    params![id, store_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((cur_status, endpoint_id)) = row else {
                return Err(AppError::NotFound);
            };
            if let Some(ref ep_id) = endpoint_id {
                let active: Option<i64> = conn
                    .query_row(
                        "SELECT active FROM webhook_endpoints WHERE id = ?1 AND store_id = ?2",
                        params![ep_id, store_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                match active {
                    None => {
                        return Err(AppError::BadRequest(
                            "That webhook endpoint was deleted.".into(),
                        ));
                    }
                    Some(0) => {
                        return Err(AppError::BadRequest(
                            "Resume this webhook endpoint before resending.".into(),
                        ));
                    }
                    Some(_) => {}
                }
            }
            let now = now_unix();
            if cur_status != "pending" {
                conn.execute(
                    "UPDATE webhook_deliveries
                     SET status = 'pending', attempts = 0, next_attempt_at = ?1,
                         last_error = NULL, delivered_at = NULL
                     WHERE id = ?2 AND store_id = ?3 AND status != 'pending'",
                    params![now, id, store_id],
                )?;
            } else {
                conn.execute(
                    "UPDATE webhook_deliveries
                     SET attempts = 0, next_attempt_at = ?1, last_error = NULL
                     WHERE id = ?2 AND store_id = ?3 AND status = 'pending' AND next_attempt_at > ?1",
                    params![now, id, store_id],
                )?;
            }
            crate::audit::record(conn, &store_id, "webhook.resend", Some(&id))?;
            Ok(())
        })
        .await?;
    crate::wake::outbox().notify_one();
    Ok(Json(serde_json::json!({ "queued": true })))
}

#[derive(Debug, Serialize)]
pub struct AuditView {
    pub id: String,
    pub action: String,
    pub detail: Option<String>,
    pub created_at: String,
}

/// `GET /api/v1/audit-log?limit=&offset=` — this store's security trail.
pub async fn audit(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Query(q): Query<PageQuery>,
) -> Result<Json<Vec<AuditView>>, AppError> {
    let store_id = auth.store.id.clone();
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0).max(0);
    let rows = state
        .db
        .call(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, action, detail, created_at FROM audit_log
                 WHERE store_id = ?1 ORDER BY created_at DESC, id LIMIT ?2 OFFSET ?3",
            )?;
            let rows = stmt
                .query_map(params![store_id, limit, offset], |r| {
                    Ok(AuditView {
                        id: r.get(0)?,
                        action: r.get(1)?,
                        detail: r.get(2)?,
                        created_at: to_rfc3339(r.get::<_, i64>(3)?),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(rows))
}
