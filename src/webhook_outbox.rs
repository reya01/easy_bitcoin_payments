//! Durable webhook outbox (beta hardening).
//!
//! Flow: the watcher calls [`enqueue`] when an invoice changes state; the
//! single dispatcher task ([`run`]) wakes every few seconds, picks rows that
//! are `pending` and due, delivers them through
//! [`crate::webhook::WebhookEmitter`], and records the outcome.
//!
//! Guarantees / limits (read before changing):
//! * At-least-once. Receivers must dedupe on the `X-EBP-Idempotency-Key`
//!   header (unchanged contract).
//! * Survives restarts: state lives in `webhook_deliveries` (migration 0006).
//! * Retry schedule: first attempt immediately, then after
//!   [`BACKOFF_SECS`]; after [`MAX_ATTEMPTS`] total attempts the row is
//!   `failed` and stays for inspection. No UI / manual re-send yet.
//! * One dispatcher only (rows are not locked). Do not run two.
//! * The target URL is re-validated at delivery time
//!   ([`crate::webhook::validate_webhook_url`]); a rejected URL is a
//!   permanent failure, not a retry.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::db::Db;
use crate::error::AppError;
use crate::util::{new_id, now_unix};
use crate::webhook::{
    validate_custom_webhook_url, validate_webhook_url, WebhookEmitter, WebhookError,
};

/// Delay before attempt N+2 after attempt N+1 failed (seconds).
pub const BACKOFF_SECS: [i64; 5] = [30, 300, 1800, 7200, 43200];
/// Total attempts (first try + retries) before a row becomes `failed`.
pub const MAX_ATTEMPTS: i64 = 6;
/// Rows delivered per dispatcher pass.
const BATCH: i64 = 20;

/// Queue an event for the store's legacy shop webhook (`endpoint_id = NULL`).
/// Returns `true` if a new row was written, `false` if this idempotency key
/// was already queued (re-observed payment).
pub fn enqueue(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    event: &str,
    idempotency_key: &str,
    payload: &serde_json::Value,
) -> Result<bool, AppError> {
    enqueue_for_endpoint(
        conn,
        store_id,
        invoice_id,
        None,
        event,
        idempotency_key,
        payload,
    )
}

/// Queue an event for either the store's shop webhook (`endpoint_id = None`)
/// or a custom webhook endpoint (`endpoint_id = Some("whe_...")`), returning
/// the new delivery ID when inserted (`None` if already queued for the key).
pub fn enqueue_for_endpoint_returning_id(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    endpoint_id: Option<&str>,
    event: &str,
    idempotency_key: &str,
    payload: &serde_json::Value,
) -> Result<Option<String>, AppError> {
    let now = now_unix();
    let id = new_id("whd");
    let changed = conn.execute(
        "INSERT OR IGNORE INTO webhook_deliveries
            (id, store_id, invoice_id, endpoint_id, event, idempotency_key, payload_json,
             status, attempts, next_attempt_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', 0, ?8, ?8)",
        params![
            id,
            store_id,
            invoice_id,
            endpoint_id,
            event,
            idempotency_key,
            payload.to_string(),
            now
        ],
    )?;
    Ok((changed > 0).then_some(id))
}

/// Queue an event for either the store's shop webhook (`endpoint_id = None`)
/// or a custom webhook endpoint (`endpoint_id = Some("whe_...")`).
pub fn enqueue_for_endpoint(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    endpoint_id: Option<&str>,
    event: &str,
    idempotency_key: &str,
    payload: &serde_json::Value,
) -> Result<bool, AppError> {
    Ok(enqueue_for_endpoint_returning_id(
        conn,
        store_id,
        invoice_id,
        endpoint_id,
        event,
        idempotency_key,
        payload,
    )?
    .is_some())
}

struct Due {
    id: String,
    store_id: String,
    endpoint_id: Option<String>,
    event: String,
    idempotency_key: String,
    payload_json: String,
    attempts: i64,
}

fn claim_due(conn: &Connection, now: i64) -> Result<Vec<Due>, AppError> {
    // Select up to `BATCH` due candidates per target (`''` = shop webhook,
    // `ep_id` = custom endpoint) BEFORE interleaving round-robin, so a large
    // backlog on one custom endpoint can never crowd out WooCommerce shop
    // webhooks or other healthy endpoints.
    let mut stmt = conn.prepare(
        "SELECT id, store_id, endpoint_id, event, idempotency_key, payload_json, attempts
         FROM (
             SELECT id, store_id, endpoint_id, event, idempotency_key, payload_json, attempts,
                    next_attempt_at,
                    ROW_NUMBER() OVER (
                        PARTITION BY COALESCE(endpoint_id, '')
                        ORDER BY next_attempt_at ASC, id ASC
                    ) AS rn
             FROM webhook_deliveries
             WHERE status = 'pending' AND next_attempt_at <= ?1
               AND NOT EXISTS (
                   SELECT 1 FROM webhook_endpoints e
                   WHERE e.id = webhook_deliveries.endpoint_id AND e.active = 0
               )
         )
         WHERE rn <= ?2
         ORDER BY (endpoint_id IS NOT NULL) ASC, next_attempt_at ASC, id ASC",
    )?;
    let candidates = stmt
        .query_map(params![now, BATCH], |row| {
            Ok(Due {
                id: row.get(0)?,
                store_id: row.get(1)?,
                endpoint_id: row.get(2)?,
                event: row.get(3)?,
                idempotency_key: row.get(4)?,
                payload_json: row.get(5)?,
                attempts: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut groups: Vec<(Option<String>, std::collections::VecDeque<Due>)> = Vec::new();
    for item in candidates {
        if let Some((_, q)) = groups.iter_mut().find(|(k, _)| *k == item.endpoint_id) {
            q.push_back(item);
        } else {
            let key = item.endpoint_id.clone();
            let mut q = std::collections::VecDeque::new();
            q.push_back(item);
            groups.push((key, q));
        }
    }

    let mut out =
        Vec::with_capacity((BATCH as usize).min(groups.iter().map(|(_, q)| q.len()).sum()));
    while out.len() < BATCH as usize {
        let mut progressed = false;
        for (_, q) in &mut groups {
            if out.len() >= BATCH as usize {
                break;
            }
            if let Some(item) = q.pop_front() {
                out.push(item);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    Ok(out)
}

/// Release any backed-off pending deliveries for a resumed custom endpoint so
/// they go out immediately on the next wake.
pub fn release_paused_endpoint(
    conn: &Connection,
    store_id: &str,
    endpoint_id: &str,
    now: i64,
) -> Result<usize, AppError> {
    let changed = conn.execute(
        "UPDATE webhook_deliveries
         SET next_attempt_at = ?1
         WHERE store_id = ?2 AND endpoint_id = ?3 AND status = 'pending' AND next_attempt_at > ?1",
        params![now, store_id, endpoint_id],
    )?;
    Ok(changed)
}

/// Outcome of a single delivery attempt.
struct DeliveryFailure {
    message: String,
    permanent: bool,
    retry_after_secs: Option<i64>,
}

/// Record the outcome of one attempt.
fn record_attempt(
    conn: &Connection,
    id: &str,
    attempts_before: i64,
    outcome: &Result<(), DeliveryFailure>,
) -> Result<(), AppError> {
    let attempts = attempts_before + 1;
    let now = now_unix();
    match outcome {
        Ok(()) => {
            conn.execute(
                "UPDATE webhook_deliveries
                 SET status = 'delivered', attempts = ?1, last_error = NULL, delivered_at = ?2
                 WHERE id = ?3",
                params![attempts, now, id],
            )?;
        }
        Err(fail) => {
            if fail.permanent || attempts >= MAX_ATTEMPTS {
                conn.execute(
                    "UPDATE webhook_deliveries
                     SET status = 'failed', attempts = ?1, last_error = ?2
                     WHERE id = ?3",
                    params![attempts, fail.message, id],
                )?;
            } else {
                let idx = ((attempts - 1) as usize).min(BACKOFF_SECS.len() - 1);
                let delay = fail.retry_after_secs.unwrap_or(BACKOFF_SECS[idx]);
                conn.execute(
                    "UPDATE webhook_deliveries
                     SET attempts = ?1, last_error = ?2, next_attempt_at = ?3
                     WHERE id = ?4",
                    params![attempts, fail.message, now + delay, id],
                )?;
            }
        }
    }
    Ok(())
}

fn classify_webhook_error(err: WebhookError, is_custom: bool) -> DeliveryFailure {
    match err {
        WebhookError::RetryAfter {
            status,
            retry_after_secs,
        } => DeliveryFailure {
            message: format!("webhook endpoint returned HTTP {status}"),
            permanent: false,
            retry_after_secs: Some(retry_after_secs),
        },
        WebhookError::Status(code) => {
            // For custom webhook endpoints, permanent client errors (4xx except
            // 401/403 during secret rotation or transient WAF blocks, 408 Request
            // Timeout, and 429 Too Many Requests) will not succeed on retry — fail
            // fast instead of retrying for ~15 hours. Legacy WooCommerce shop
            // webhooks keep retrying all HTTP statuses across transient plugin
            // updates or maintenance windows.
            let permanent =
                is_custom && (400..500).contains(&code) && !matches!(code, 401 | 403 | 408 | 429);
            DeliveryFailure {
                message: format!("webhook endpoint returned HTTP {code}"),
                permanent,
                retry_after_secs: None,
            }
        }
        other => DeliveryFailure {
            message: other.to_string(),
            permanent: false,
            retry_after_secs: None,
        },
    }
}

async fn deliver_one(
    db: &Db,
    emitter: &WebhookEmitter,
    allow_private_targets: bool,
    item: Due,
) -> Result<bool, AppError> {
    let is_custom = item.endpoint_id.is_some();
    // Resolve delivery target: either a custom webhook endpoint (`endpoint_id = Some`)
    // or the store's legacy shop webhook (`endpoint_id = None`).
    let target: Result<(String, zeroize::Zeroizing<String>), DeliveryFailure> = if let Some(ep_id) =
        item.endpoint_id.clone()
    {
        match db
            .call(move |conn| crate::webhook_endpoints::get_target(conn, &ep_id))
            .await
        {
            Ok(Some((url, secret, true))) => Ok((url, secret)),
            Ok(Some((_, _, false))) => {
                // Paused between `claim_due` and delivery: leave the row pending
                // so resuming the endpoint sends it cleanly without losing it.
                return Ok(false);
            }
            Ok(None) => Err(DeliveryFailure {
                message: "webhook endpoint was deleted".to_string(),
                permanent: true,
                retry_after_secs: None,
            }),
            Err(err) => {
                tracing::error!(error = %err, "custom webhook secret could not be decrypted; delivery will retry");
                Err(DeliveryFailure {
                    message: format!("webhook secret could not be read: {err}"),
                    permanent: false,
                    retry_after_secs: None,
                })
            }
        }
    } else {
        let store_id = item.store_id.clone();
        let store = db
            .call(move |conn| crate::store::get(conn, &store_id))
            .await?;
        match store {
            Some(s) => match crate::store::webhook_secret_plain(&s) {
                Ok(secret) => match (s.webhook_url.clone(), secret) {
                    (Some(url), Some(secret)) => Ok((url, secret)),
                    _ => Err(DeliveryFailure {
                        message: "store has no webhook configured".to_string(),
                        permanent: true,
                        retry_after_secs: None,
                    }),
                },
                Err(err) => {
                    tracing::error!(error = %err, "webhook secret could not be decrypted; delivery will retry");
                    Err(DeliveryFailure {
                        message: format!("webhook secret could not be read: {err}"),
                        permanent: false,
                        retry_after_secs: None,
                    })
                }
            },
            None => Err(DeliveryFailure {
                message: "store has no webhook configured".to_string(),
                permanent: true,
                retry_after_secs: None,
            }),
        }
    };

    let outcome: Result<(), DeliveryFailure> = match target {
        Err(err) => Err(err),
        Ok((url, secret)) => {
            let url_check = if is_custom {
                validate_custom_webhook_url(&url, allow_private_targets)
            } else {
                validate_webhook_url(&url, allow_private_targets)
            };
            match url_check {
                Err(reason) => Err(DeliveryFailure {
                    message: format!("webhook url rejected: {reason}"),
                    permanent: true,
                    retry_after_secs: None,
                }),
                Ok(()) => {
                    let payload: serde_json::Value =
                        serde_json::from_str(&item.payload_json).unwrap_or(serde_json::Value::Null);
                    let res = if is_custom {
                        emitter
                            .emit_custom(
                                &url,
                                secret.as_str(),
                                &item.event,
                                &item.idempotency_key,
                                &payload,
                            )
                            .await
                    } else {
                        emitter
                            .emit(
                                &url,
                                secret.as_str(),
                                &item.event,
                                &item.idempotency_key,
                                &payload,
                            )
                            .await
                    };
                    res.map_err(|err| classify_webhook_error(err, is_custom))
                }
            }
        }
    };

    let ok = outcome.is_ok();
    if let Err(fail) = &outcome {
        tracing::warn!(event = %item.event, attempt = item.attempts + 1, error = %fail.message, "webhook delivery failed");
    }

    let id = item.id.clone();
    let attempts = item.attempts;
    db.call(move |conn| record_attempt(conn, &id, attempts, &outcome))
        .await?;
    Ok(ok)
}

/// Deliver every due row once (up to 4 in parallel per wave so one slow custom
/// endpoint cannot stall WooCommerce shop notifications). Returns how many were
/// delivered successfully.
pub async fn dispatch_due(
    db: &Db,
    emitter: &WebhookEmitter,
    allow_private_targets: bool,
) -> Result<usize, AppError> {
    let now = now_unix();
    let due = db.call(move |conn| claim_due(conn, now)).await?;
    let mut delivered = 0usize;
    let mut iter = due.into_iter();

    loop {
        let a = iter.next();
        let b = iter.next();
        let c = iter.next();
        let d = iter.next();
        if a.is_none() {
            break;
        }
        let run = |opt: Option<Due>| async move {
            match opt {
                Some(item) => deliver_one(db, emitter, allow_private_targets, item).await,
                None => Ok(false),
            }
        };
        let (ra, rb, rc, rd) = tokio::join!(run(a), run(b), run(c), run(d));
        for res in [ra, rb, rc, rd] {
            if res? {
                delivered += 1;
            }
        }
    }
    Ok(delivered)
}

/// Run the dispatcher forever (one pass every 5 s). Each pass runs in its own
/// task so a panic is logged and the loop continues.
pub async fn run(db: Db, emitter: Arc<WebhookEmitter>, allow_private_targets: bool) {
    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // The timer, or a payment just credited (`crate::wake::invoice_changed`).
        tokio::select! {
            _ = ticker.tick() => {}
            _ = crate::wake::outbox().notified() => {}
        }
        let (db, emitter) = (db.clone(), Arc::clone(&emitter));
        match tokio::spawn(async move { dispatch_due(&db, &emitter, allow_private_targets).await })
            .await
        {
            Ok(Ok(n)) if n > 0 => tracing::info!(delivered = n, "webhooks delivered"),
            Ok(Ok(_)) => {}
            Ok(Err(err)) => tracing::warn!(error = %err, "webhook dispatch pass failed"),
            Err(join_err) => {
                tracing::error!(error = %join_err, "webhook dispatch PANICKED; continuing")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(conn: &Connection, where_sql: &str) -> i64 {
        conn.query_row(
            &format!("SELECT COUNT(*) FROM webhook_deliveries WHERE {where_sql}"),
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn test_db() -> Connection {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../migrations/0001_init.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/0006_webhook_outbox.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/0023_webhook_endpoints.sql"))
            .unwrap();
        db
    }

    #[test]
    fn enqueue_is_idempotent_per_key() {
        let db = test_db();
        let payload = serde_json::json!({"event": "invoice.paid"});
        assert!(enqueue(
            &db,
            "s",
            "inv_1",
            "invoice.paid",
            "inv_1:invoice.paid:1000",
            &payload
        )
        .unwrap());
        assert!(!enqueue(
            &db,
            "s",
            "inv_1",
            "invoice.paid",
            "inv_1:invoice.paid:1000",
            &payload
        )
        .unwrap());
        assert_eq!(count(&db, "1=1"), 1);
    }

    #[test]
    fn failures_back_off_then_give_up() {
        let db = test_db();
        enqueue(
            &db,
            "s",
            "inv_1",
            "invoice.paid",
            "k1",
            &serde_json::json!({}),
        )
        .unwrap();
        let id: String = db
            .query_row("SELECT id FROM webhook_deliveries", [], |r| r.get(0))
            .unwrap();

        let fail: Result<(), DeliveryFailure> = Err(DeliveryFailure {
            message: "HTTP 500".into(),
            permanent: false,
            retry_after_secs: None,
        });
        record_attempt(&db, &id, 0, &fail).unwrap();
        assert_eq!(count(&db, "status = 'pending' AND attempts = 1"), 1);
        let next: i64 = db
            .query_row("SELECT next_attempt_at FROM webhook_deliveries", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            next >= now_unix() + BACKOFF_SECS[0] - 1,
            "first retry waits ~30s"
        );

        // The final allowed attempt flips the row to failed.
        record_attempt(&db, &id, MAX_ATTEMPTS - 1, &fail).unwrap();
        assert_eq!(count(&db, "status = 'failed'"), 1);

        // A permanent failure fails immediately.
        enqueue(
            &db,
            "s",
            "inv_2",
            "invoice.paid",
            "k2",
            &serde_json::json!({}),
        )
        .unwrap();
        let id2: String = db
            .query_row(
                "SELECT id FROM webhook_deliveries WHERE idempotency_key='k2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        record_attempt(
            &db,
            &id2,
            0,
            &Err(DeliveryFailure {
                message: "bad url".into(),
                permanent: true,
                retry_after_secs: None,
            }),
        )
        .unwrap();
        assert_eq!(
            count(&db, "idempotency_key = 'k2' AND status = 'failed'"),
            1
        );
    }

    #[test]
    fn paused_custom_endpoint_keeps_due_rows_pending_until_resumed() {
        let db = test_db();
        db.execute(
            "INSERT INTO stores (id, name, policy_json, created_at) VALUES ('s', 'Store', '{}', 0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO webhook_endpoints
                (id, store_id, label, url, secret_hash, secret_enc, events_json, active, created_at, updated_at)
             VALUES ('whe_paused', 's', 'Paused hook', 'https://hooks.example.com/ebp', 'h', 'enc', '[]', 0, 0, 0)",
            [],
        )
        .unwrap();
        assert!(enqueue_for_endpoint(
            &db,
            "s",
            "inv_1",
            Some("whe_paused"),
            "pay_link.paid",
            "inv_1:pay_link.paid:5000:whe_paused",
            &serde_json::json!({"event": "pay_link.paid"}),
        )
        .unwrap());

        let now = now_unix() + 1_000;
        assert!(
            claim_due(&db, now).unwrap().is_empty(),
            "a paused endpoint's due delivery must stay pending, not be claimed or failed"
        );
        let (status, attempts): (String, i64) = db
            .query_row(
                "SELECT status, attempts FROM webhook_deliveries WHERE endpoint_id = 'whe_paused'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((status.as_str(), attempts), ("pending", 0));

        // Resuming makes the waiting delivery due again with the same row.
        db.execute(
            "UPDATE webhook_endpoints SET active = 1 WHERE id = 'whe_paused'",
            [],
        )
        .unwrap();
        let due = claim_due(&db, now).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].endpoint_id.as_deref(), Some("whe_paused"));
        assert_eq!(due[0].event, "pay_link.paid");
        assert_eq!(due[0].attempts, 0);
    }

    #[test]
    fn success_marks_delivered() {
        let db = test_db();
        enqueue(
            &db,
            "s",
            "inv_1",
            "invoice.paid",
            "k1",
            &serde_json::json!({}),
        )
        .unwrap();
        let id: String = db
            .query_row("SELECT id FROM webhook_deliveries", [], |r| r.get(0))
            .unwrap();
        record_attempt(&db, &id, 0, &Ok(())).unwrap();
        assert_eq!(
            count(&db, "status = 'delivered' AND delivered_at IS NOT NULL"),
            1
        );
    }

    #[test]
    fn claim_due_orders_pending_due_rows_and_honours_the_batch_limit() {
        let db = test_db();
        let insert = |id: &str, status: &str, next: i64| {
            db.execute(
                "INSERT INTO webhook_deliveries
                    (id, store_id, invoice_id, event, idempotency_key, payload_json,
                     status, attempts, next_attempt_at, created_at)
                 VALUES (?1, 's', 'inv', 'invoice.paid', ?2, '{}', ?3, 0, ?4, ?4)",
                rusqlite::params![id, id, status, next],
            )
            .unwrap();
        };
        let now = 2_000_000;
        // 25 pending rows are already due, with distinct times oldest first.
        for i in 0..25 {
            insert(&format!("due_{i:02}"), "pending", now - 25 + i);
        }
        // One exactly at `now` (claimed), plus future and already-finished rows (skipped).
        insert("boundary", "pending", now);
        insert("future", "pending", now + 1);
        insert("delivered", "delivered", now - 100);
        insert("failed", "failed", now - 100);

        let first = claim_due(&db, now).unwrap();
        assert_eq!(first.len(), BATCH as usize);
        let ids: Vec<&str> = first.iter().map(|d| d.id.as_str()).collect();
        let want: Vec<String> = (0..20).map(|i| format!("due_{i:02}")).collect();
        assert_eq!(ids, want);
        assert!(first
            .iter()
            .all(|d| d.attempts == 0 && d.payload_json == "{}"));

        // Simulate delivering the first batch; the remaining due rows include the
        // exact-boundary row, still ordered by next_attempt_at.
        for d in &first {
            record_attempt(&db, &d.id, d.attempts, &Ok(())).unwrap();
        }
        let rest = claim_due(&db, now).unwrap();
        let ids: Vec<&str> = rest.iter().map(|d| d.id.as_str()).collect();
        let mut want: Vec<String> = (20..25).map(|i| format!("due_{i:02}")).collect();
        want.push("boundary".into());
        assert_eq!(ids, want);
        assert!(
            !ids.contains(&"future") && !ids.contains(&"delivered") && !ids.contains(&"failed")
        );

        for d in &rest {
            record_attempt(&db, &d.id, d.attempts, &Ok(())).unwrap();
        }
        assert!(claim_due(&db, now).unwrap().is_empty());
    }

    #[test]
    fn record_attempt_walks_the_backoff_ladder_and_stops_at_max_attempts() {
        let db = test_db();
        enqueue(
            &db,
            "s",
            "inv_1",
            "invoice.paid",
            "ladder",
            &serde_json::json!({}),
        )
        .unwrap();
        let id: String = db
            .query_row(
                "SELECT id FROM webhook_deliveries WHERE idempotency_key='ladder'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let fail: Result<(), DeliveryFailure> = Err(DeliveryFailure {
            message: "HTTP 500".into(),
            permanent: false,
            retry_after_secs: None,
        });
        for attempt in 0..MAX_ATTEMPTS - 1 {
            let before = now_unix();
            record_attempt(&db, &id, attempt, &fail).unwrap();
            let after = now_unix();
            let (status, attempts, next, last_error, delivered): (
                String,
                i64,
                i64,
                Option<String>,
                Option<i64>,
            ) = db
                .query_row(
                    "SELECT status, attempts, next_attempt_at, last_error, delivered_at
                     FROM webhook_deliveries WHERE id = ?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .unwrap();
            assert_eq!(status, "pending", "attempt {attempt}");
            assert_eq!(attempts, attempt + 1);
            assert_eq!(last_error.as_deref(), Some("HTTP 500"));
            assert!(delivered.is_none());
            let backoff = BACKOFF_SECS[(attempt as usize).min(BACKOFF_SECS.len() - 1)];
            assert!(next >= before + backoff, "attempt {attempt}");
            assert!(next <= after + backoff, "attempt {attempt}");
        }
        record_attempt(&db, &id, MAX_ATTEMPTS - 1, &fail).unwrap();
        let (status, attempts, delivered): (String, i64, Option<i64>) = db
            .query_row(
                "SELECT status, attempts, delivered_at FROM webhook_deliveries WHERE id = ?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (status.as_str(), attempts, delivered),
            ("failed", MAX_ATTEMPTS, None)
        );

        // A permanent failure stops at once, at any attempt count.
        enqueue(
            &db,
            "s",
            "inv_3",
            "invoice.paid",
            "permanent",
            &serde_json::json!({}),
        )
        .unwrap();
        let id3: String = db
            .query_row(
                "SELECT id FROM webhook_deliveries WHERE idempotency_key='permanent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        record_attempt(
            &db,
            &id3,
            0,
            &Err(DeliveryFailure {
                message: "bad url".into(),
                permanent: true,
                retry_after_secs: None,
            }),
        )
        .unwrap();
        assert_eq!(
            count(
                &db,
                "idempotency_key='permanent' AND status='failed' AND attempts=1"
            ),
            1
        );

        // A late success marks delivered, clears last_error and records attempts.
        enqueue(
            &db,
            "s",
            "inv_2",
            "invoice.paid",
            "eventual",
            &serde_json::json!({}),
        )
        .unwrap();
        let id2: String = db
            .query_row(
                "SELECT id FROM webhook_deliveries WHERE idempotency_key='eventual'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        record_attempt(&db, &id2, 0, &fail).unwrap();
        record_attempt(&db, &id2, 1, &Ok(())).unwrap();
        let (status, attempts, last_error): (String, i64, Option<String>) = db
            .query_row(
                "SELECT status, attempts, last_error FROM webhook_deliveries WHERE id=?1",
                [&id2],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (status.as_str(), attempts, last_error.as_deref()),
            ("delivered", 2, None)
        );
    }

    #[test]
    fn classify_webhook_error_fails_fast_on_4xx_and_honors_retry_after() {
        // Custom webhook endpoints fail fast on permanent 4xx (except 401/403/408/429).
        assert!(classify_webhook_error(WebhookError::Status(400), true).permanent);
        assert!(classify_webhook_error(WebhookError::Status(404), true).permanent);
        assert!(classify_webhook_error(WebhookError::Status(410), true).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(401), true).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(403), true).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(408), true).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(429), true).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(500), true).permanent);

        // Legacy WooCommerce shop webhooks keep retrying 4xx across transient
        // WordPress/plugin updates or maintenance windows.
        assert!(!classify_webhook_error(WebhookError::Status(400), false).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(404), false).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(409), false).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(410), false).permanent);
        assert!(!classify_webhook_error(WebhookError::Status(500), false).permanent);

        let ra = classify_webhook_error(
            WebhookError::RetryAfter {
                status: 429,
                retry_after_secs: 600,
            },
            true,
        );
        assert!(!ra.permanent);
        assert_eq!(ra.retry_after_secs, Some(600));
    }

    #[test]
    fn release_paused_endpoint_makes_backed_off_rows_immediately_due() {
        let db = test_db();
        enqueue_for_endpoint(
            &db,
            "s",
            "inv_p",
            Some("whe_1"),
            "pay_link.paid",
            "k_p",
            &serde_json::json!({}),
        )
        .unwrap();
        let now = now_unix();
        db.execute(
            "UPDATE webhook_deliveries SET next_attempt_at = ?1 WHERE idempotency_key = 'k_p'",
            params![now + 7200],
        )
        .unwrap();
        assert_eq!(release_paused_endpoint(&db, "s", "whe_1", now).unwrap(), 1);
        let next: i64 = db
            .query_row(
                "SELECT next_attempt_at FROM webhook_deliveries WHERE idempotency_key = 'k_p'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(next, now);
    }
}
