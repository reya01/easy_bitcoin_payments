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

use std::collections::{HashMap, HashSet, VecDeque};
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
/// Maximum concurrent outbound webhook deliveries across all targets.
const MAX_IN_FLIGHT: usize = 8;
/// Maximum concurrent outbound deliveries to any single target (shop or custom
/// endpoint), so one hung or slow target can never starve other targets or
/// overwhelm a small shared-hosting WooCommerce site.
const MAX_IN_FLIGHT_PER_TARGET: usize = 2;

/// Ensure the partial index backing [`claim_due`] exists.
///
/// Created idempotently on startup (`Db::from_connection`) without bumping the
/// schema version, letting `claim_due` jump directly over paused or large
/// per-target backlogs in O(log N) without scanning or window-sorting.
pub(crate) fn ensure_outbox_index(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_pending_target
             ON webhook_deliveries(status, COALESCE(endpoint_id, ''), next_attempt_at, id)
             WHERE status = 'pending';",
    )
}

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
    invoice_id: String,
    endpoint_id: Option<String>,
    event: String,
    idempotency_key: String,
    payload_json: String,
    attempts: i64,
    next_attempt_at: i64,
}

fn claim_due(conn: &Connection, now: i64) -> Result<Vec<Due>, AppError> {
    // Discover distinct targets (`''` = shop webhook, `ep_id` = custom endpoint)
    // with pending rows via a loose index scan over
    // `idx_webhook_deliveries_pending_target`, jumping over arbitrarily large
    // paused or active per-target backlogs in O(log N) per target, then fetch
    // at most `BATCH` due rows per unpaused target in exact `(next_attempt_at,
    // id)` order before round-robin interleaving.
    let mut target_stmt = conn.prepare(
        "WITH RECURSIVE distinct_targets(t) AS (
             SELECT (
                 SELECT COALESCE(endpoint_id, '')
                 FROM webhook_deliveries
                 WHERE status = 'pending' AND COALESCE(endpoint_id, '') >= ''
                 ORDER BY COALESCE(endpoint_id, '') ASC
                 LIMIT 1
             )
             UNION ALL
             SELECT (
                 SELECT COALESCE(endpoint_id, '')
                 FROM webhook_deliveries
                 WHERE status = 'pending' AND COALESCE(endpoint_id, '') > t
                 ORDER BY COALESCE(endpoint_id, '') ASC
                 LIMIT 1
             )
             FROM distinct_targets
             WHERE t IS NOT NULL
         )
         SELECT d.t
         FROM distinct_targets d
         WHERE d.t IS NOT NULL
           AND (d.t = '' OR NOT EXISTS (
               SELECT 1 FROM webhook_endpoints e
               WHERE e.id = d.t AND e.active = 0
           ))",
    )?;
    let targets: Vec<String> = target_stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(target_stmt);

    if targets.is_empty() {
        return Ok(Vec::new());
    }

    let mut per_target_stmt = conn.prepare(
        "SELECT id, store_id, invoice_id, endpoint_id, event, idempotency_key, payload_json, attempts, next_attempt_at
         FROM webhook_deliveries
         WHERE status = 'pending' AND COALESCE(endpoint_id, '') = ?1 AND next_attempt_at <= ?2
         ORDER BY next_attempt_at ASC, id ASC
         LIMIT ?3",
    )?;

    let mut groups: Vec<(Option<String>, VecDeque<Due>)> = Vec::with_capacity(targets.len());
    for target in targets {
        let rows: VecDeque<Due> = per_target_stmt
            .query_map(params![target, now, BATCH], |row| {
                Ok(Due {
                    id: row.get(0)?,
                    store_id: row.get(1)?,
                    invoice_id: row.get(2)?,
                    endpoint_id: row.get(3)?,
                    event: row.get(4)?,
                    idempotency_key: row.get(5)?,
                    payload_json: row.get(6)?,
                    attempts: row.get(7)?,
                    next_attempt_at: row.get(8)?,
                })
            })?
            .collect::<Result<VecDeque<_>, _>>()?;
        if let Some(first) = rows.front() {
            groups.push((first.endpoint_id.clone(), rows));
        }
    }
    drop(per_target_stmt);

    // Shop webhook (`endpoint_id = None`) always comes first, followed by custom
    // endpoints ordered by their oldest due delivery.
    groups.sort_by(|(ka, qa), (kb, qb)| {
        ka.is_some().cmp(&kb.is_some()).then_with(|| {
            let fa = qa.front().map(|d| (d.next_attempt_at, d.id.as_str()));
            let fb = qb.front().map(|d| (d.next_attempt_at, d.id.as_str()));
            fa.cmp(&fb)
        })
    });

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

fn is_pay_link_payment_event(event: &str) -> bool {
    matches!(event, "pay_link.paid" | "pay_link.overpaid")
}

fn apply_pay_link_contact(
    payload: &mut serde_json::Value,
    contact: Option<&crate::pay_links::BuyerContact>,
) {
    if let Some(pl) = payload.get_mut("pay_link").and_then(|v| v.as_object_mut()) {
        let val = contact
            .and_then(|c| serde_json::to_value(c).ok())
            .unwrap_or(serde_json::Value::Null);
        pl.insert("contact".to_string(), val);
    }
}

/// Populate `pay_link.contact` on a `pay_link.paid` / `pay_link.overpaid`
/// webhook payload from encrypted `invoice_contacts` immediately before
/// delivery. Plaintext buyer contact is never stored in `webhook_deliveries`,
/// so `Clear contact` and the 90-day retention sweep take effect immediately
/// even for resends and paused endpoints.
#[cfg(test)]
pub(crate) fn hydrate_pay_link_contact(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    event: &str,
    payload: &mut serde_json::Value,
) {
    if !is_pay_link_payment_event(event) {
        return;
    }
    let contact = if invoice_id.is_empty() {
        None
    } else {
        crate::pay_links::get_invoice_contact(conn, store_id, invoice_id)
            .ok()
            .flatten()
    };
    apply_pay_link_contact(payload, contact.as_ref());
}

enum DeliverOutcome {
    Delivered,
    Failed { throttle: bool },
    SkippedPaused,
}

async fn deliver_one(
    db: Db,
    emitter: WebhookEmitter,
    allow_private_targets: bool,
    item: Due,
) -> Result<DeliverOutcome, AppError> {
    let is_custom = item.endpoint_id.is_some();
    let wants_pay_link_contact = is_custom && is_pay_link_payment_event(&item.event);
    let mut hydrated_contact: Option<crate::pay_links::BuyerContact> = None;
    // Resolve delivery target: either a custom webhook endpoint (`endpoint_id = Some`)
    // or the store's legacy shop webhook (`endpoint_id = None`). For custom
    // `pay_link.paid` / `pay_link.overpaid` deliveries, also read the live
    // encrypted buyer contact inside the same DB call so plaintext PII is never
    // persisted in `webhook_deliveries.payload_json`.
    let target: Result<(String, zeroize::Zeroizing<String>), DeliveryFailure> = if let Some(ep_id) =
        item.endpoint_id.clone()
    {
        let store_id = item.store_id.clone();
        let invoice_id = item.invoice_id.clone();
        match db
            .call(move |conn| {
                let tgt = crate::webhook_endpoints::get_target(conn, &ep_id)?;
                let contact = if wants_pay_link_contact
                    && !invoice_id.is_empty()
                    && matches!(tgt, Some((_, _, true)))
                {
                    crate::pay_links::get_invoice_contact(conn, &store_id, &invoice_id)
                        .ok()
                        .flatten()
                } else {
                    None
                };
                Ok((tgt, contact))
            })
            .await
        {
            Ok((Some((url, secret, true)), contact)) => {
                hydrated_contact = contact;
                Ok((url, secret))
            }
            Ok((Some((_, _, false)), _)) => {
                // Paused between `claim_due` and delivery: leave the row pending
                // so resuming the endpoint sends it cleanly without losing it.
                return Ok(DeliverOutcome::SkippedPaused);
            }
            Ok((None, _)) => Err(DeliveryFailure {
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

    let (outcome, throttle_target): (Result<(), DeliveryFailure>, bool) = match target {
        Err(err) => (Err(err), false),
        Ok((url, secret)) => {
            let url_check = if is_custom {
                validate_custom_webhook_url(&url, allow_private_targets)
            } else {
                validate_webhook_url(&url, allow_private_targets)
            };
            match url_check {
                Err(reason) => (
                    Err(DeliveryFailure {
                        message: format!("webhook url rejected: {reason}"),
                        permanent: true,
                        retry_after_secs: None,
                    }),
                    false,
                ),
                Ok(()) => {
                    let mut payload: serde_json::Value =
                        serde_json::from_str(&item.payload_json).unwrap_or(serde_json::Value::Null);
                    if wants_pay_link_contact {
                        apply_pay_link_contact(&mut payload, hydrated_contact.as_ref());
                    }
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
                    match res {
                        Ok(()) => (Ok(()), false),
                        Err(err) => {
                            let should_throttle = matches!(
                                err,
                                WebhookError::Transport(_)
                                    | WebhookError::RetryAfter { .. }
                                    | WebhookError::Status(429 | 503)
                            );
                            (Err(classify_webhook_error(err, is_custom)), should_throttle)
                        }
                    }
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
    Ok(if ok {
        DeliverOutcome::Delivered
    } else {
        DeliverOutcome::Failed {
            throttle: throttle_target,
        }
    })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct DispatchStats {
    claimed: usize,
    delivered: usize,
    progressed: usize,
    deferred: usize,
}

fn should_continue_draining(stats: &DispatchStats) -> bool {
    stats.claimed >= BATCH as usize
        && stats.progressed > 0
        && (stats.delivered > 0 || stats.deferred == 0)
}

struct InFlightResult {
    target: Option<String>,
    outcome: Result<DeliverOutcome, AppError>,
}

#[allow(clippy::too_many_arguments)]
fn fill_in_flight(
    db: &Db,
    emitter: &WebhookEmitter,
    allow_private_targets: bool,
    groups: &mut [(Option<String>, VecDeque<Due>)],
    next_group: &mut usize,
    in_flight_per_target: &mut HashMap<Option<String>, usize>,
    throttled_targets: &HashSet<Option<String>>,
    join_set: &mut tokio::task::JoinSet<InFlightResult>,
) {
    let n = groups.len();
    if n == 0 {
        return;
    }
    while join_set.len() < MAX_IN_FLIGHT {
        let mut spawned_any = false;
        let start = *next_group % n;
        for step in 0..n {
            if join_set.len() >= MAX_IN_FLIGHT {
                break;
            }
            let idx = (start + step) % n;
            let (ref target, ref mut queue) = groups[idx];
            if queue.is_empty() || throttled_targets.contains(target) {
                continue;
            }
            let active = in_flight_per_target.get(target).copied().unwrap_or(0);
            if active >= MAX_IN_FLIGHT_PER_TARGET {
                continue;
            }
            if let Some(item) = queue.pop_front() {
                let target_key = target.clone();
                *in_flight_per_target.entry(target_key.clone()).or_insert(0) += 1;
                let db_clone = db.clone();
                let emitter_clone = emitter.clone();
                join_set.spawn(async move {
                    let outcome =
                        deliver_one(db_clone, emitter_clone, allow_private_targets, item).await;
                    InFlightResult {
                        target: target_key,
                        outcome,
                    }
                });
                *next_group = (idx + 1) % n;
                spawned_any = true;
            }
        }
        if !spawned_any {
            break;
        }
    }
}

async fn dispatch_due_batch(
    db: &Db,
    emitter: &WebhookEmitter,
    allow_private_targets: bool,
) -> Result<DispatchStats, AppError> {
    let now = now_unix();
    let due = db.call(move |conn| claim_due(conn, now)).await?;
    let claimed = due.len();
    if claimed == 0 {
        return Ok(DispatchStats::default());
    }

    let mut groups: Vec<(Option<String>, VecDeque<Due>)> = Vec::new();
    for item in due {
        if let Some((_, q)) = groups.iter_mut().find(|(k, _)| *k == item.endpoint_id) {
            q.push_back(item);
        } else {
            let key = item.endpoint_id.clone();
            let mut q = VecDeque::new();
            q.push_back(item);
            groups.push((key, q));
        }
    }

    let mut join_set: tokio::task::JoinSet<InFlightResult> = tokio::task::JoinSet::new();
    let mut in_flight_per_target: HashMap<Option<String>, usize> = HashMap::new();
    let mut throttled_targets: HashSet<Option<String>> = HashSet::new();
    let mut next_group = 0usize;
    let mut delivered = 0usize;
    let mut progressed = 0usize;

    fill_in_flight(
        db,
        emitter,
        allow_private_targets,
        &mut groups,
        &mut next_group,
        &mut in_flight_per_target,
        &throttled_targets,
        &mut join_set,
    );

    let mut first_err: Option<AppError> = None;
    let mut stop_spawning = false;

    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(res) => {
                if let Some(count) = in_flight_per_target.get_mut(&res.target) {
                    *count = count.saturating_sub(1);
                }
                match res.outcome {
                    Ok(DeliverOutcome::Delivered) => {
                        delivered += 1;
                        progressed += 1;
                    }
                    Ok(DeliverOutcome::Failed { throttle }) => {
                        progressed += 1;
                        if throttle {
                            throttled_targets.insert(res.target);
                        }
                    }
                    Ok(DeliverOutcome::SkippedPaused) => {}
                    Err(err) => {
                        first_err.get_or_insert(err);
                        stop_spawning = true;
                    }
                }
            }
            Err(e) => {
                first_err
                    .get_or_insert_with(|| AppError::Internal(format!("webhook task failed: {e}")));
                stop_spawning = true;
            }
        }
        if !stop_spawning {
            fill_in_flight(
                db,
                emitter,
                allow_private_targets,
                &mut groups,
                &mut next_group,
                &mut in_flight_per_target,
                &throttled_targets,
                &mut join_set,
            );
        }
    }

    if let Some(err) = first_err {
        return Err(err);
    }

    let deferred: usize = groups.iter().map(|(_, q)| q.len()).sum();
    Ok(DispatchStats {
        claimed,
        delivered,
        progressed,
        deferred,
    })
}

/// Deliver one batch of due rows with bounded work-stealing concurrency (up to
/// [`MAX_IN_FLIGHT`] total and [`MAX_IN_FLIGHT_PER_TARGET`] per target, so one
/// hung custom endpoint cannot stall WooCommerce shop notifications). Returns
/// how many were delivered successfully.
pub async fn dispatch_due(
    db: &Db,
    emitter: &WebhookEmitter,
    allow_private_targets: bool,
) -> Result<usize, AppError> {
    Ok(dispatch_due_batch(db, emitter, allow_private_targets)
        .await?
        .delivered)
}

/// Return the earliest `next_attempt_at` among pending deliveries for active
/// targets (excluding paused custom endpoints with `webhook_endpoints.active = 0`,
/// matching [`claim_due`]), or `None` when no active pending deliveries exist.
fn next_pending_attempt_at(conn: &Connection) -> Result<Option<i64>, AppError> {
    let ts: Option<i64> = conn.query_row(
        "SELECT MIN(wd.next_attempt_at)
         FROM webhook_deliveries wd
         WHERE wd.status = 'pending'
           AND (wd.endpoint_id IS NULL OR NOT EXISTS (
               SELECT 1 FROM webhook_endpoints e
               WHERE e.id = wd.endpoint_id AND e.active = 0
           ))",
        [],
        |r| r.get(0),
    )?;
    Ok(ts)
}

/// Run the dispatcher forever: wakes immediately when an event is queued or
/// retried, drains consecutive full batches without sleeping between them, and
/// sleeps adaptively up to 60 s when idle (or until the next retry backoff) to
/// avoid unnecessary SQLite polling on 1-vCPU droplets. Each pass runs in its
/// own task so a panic is logged and the loop continues.
pub async fn run(db: Db, emitter: Arc<WebhookEmitter>, allow_private_targets: bool) {
    loop {
        let mut deferred_only = false;
        loop {
            let (db, emitter) = (db.clone(), Arc::clone(&emitter));
            match tokio::spawn(async move {
                dispatch_due_batch(&db, &emitter, allow_private_targets).await
            })
            .await
            {
                Ok(Ok(stats)) => {
                    if stats.delivered > 0 {
                        tracing::info!(delivered = stats.delivered, "webhooks delivered");
                    }
                    if should_continue_draining(&stats) {
                        tokio::task::yield_now().await;
                        continue;
                    }
                    deferred_only = stats.deferred > 0 && stats.delivered == 0;
                    break;
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "webhook dispatch pass failed");
                    break;
                }
                Err(join_err) => {
                    tracing::error!(error = %join_err, "webhook dispatch PANICKED; continuing");
                    break;
                }
            }
        }
        let min_sleep: i64 = if deferred_only { 5 } else { 1 };
        let sleep_secs = match db.call(|c| next_pending_attempt_at(c)).await {
            Ok(Some(next_at)) => next_at.saturating_sub(now_unix()).clamp(min_sleep, 60) as u64,
            Ok(None) => 60,
            Err(_) => 5,
        };
        // Wait for the next scheduled retry/safety tick, or wake immediately
        // when a payment or manual retry queues work (`crate::wake::outbox`).
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
            _ = crate::wake::outbox().notified() => {}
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
        ensure_outbox_index(&db).unwrap();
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

    #[test]
    fn claim_due_skips_large_paused_backlog_and_interleaves_shop_first() {
        let mut db = test_db();
        db.execute(
            "INSERT INTO stores (id, name, policy_json, created_at) VALUES ('s', 'Store', '{}', 0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO webhook_endpoints
                (id, store_id, label, url, secret_hash, secret_enc, events_json, active, created_at, updated_at)
             VALUES
                ('whe_paused', 's', 'Paused', 'https://p.example/h', 'h', 'e', '[]', 0, 0, 0),
                ('whe_active', 's', 'Active', 'https://a.example/h', 'h', 'e', '[]', 1, 0, 0)",
            [],
        )
        .unwrap();

        let now = 2_000_000;
        {
            let tx = db.transaction().unwrap();
            let mut ins = tx
                .prepare(
                    "INSERT INTO webhook_deliveries
                        (id, store_id, invoice_id, endpoint_id, event, idempotency_key, payload_json,
                         status, attempts, next_attempt_at, created_at)
                     VALUES (?1, 's', 'inv', ?2, 'invoice.paid', ?3, '{}', 'pending', 0, ?4, ?4)",
                )
                .unwrap();
            for i in 0..5_000 {
                ins.execute(params![
                    format!("whd_p_{i:05}"),
                    "whe_paused",
                    format!("kp_{i}"),
                    now - 10_000 + i
                ])
                .unwrap();
            }
            for i in 0..25 {
                ins.execute(params![
                    format!("whd_a_{i:02}"),
                    "whe_active",
                    format!("ka_{i}"),
                    now - 500 + i
                ])
                .unwrap();
            }
            for i in 0..4 {
                ins.execute(params![
                    format!("whd_s_{i:02}"),
                    Option::<&str>::None,
                    format!("ks_{i}"),
                    now - 100 + i
                ])
                .unwrap();
            }
            drop(ins);
            tx.commit().unwrap();
        }

        let claimed = claim_due(&db, now).unwrap();
        assert_eq!(claimed.len(), BATCH as usize);
        assert!(
            claimed
                .iter()
                .all(|d| d.endpoint_id.as_deref() != Some("whe_paused")),
            "paused endpoint backlog must never be claimed"
        );
        // Shop webhook (`None`) leads round-robin interleaving, followed by active custom endpoint.
        assert_eq!(claimed[0].endpoint_id, None);
        assert_eq!(claimed[0].id, "whd_s_00");
        assert_eq!(claimed[1].endpoint_id.as_deref(), Some("whe_active"));
        assert_eq!(claimed[1].id, "whd_a_00");
        assert_eq!(
            claimed.iter().filter(|d| d.endpoint_id.is_none()).count(),
            4
        );
        assert_eq!(
            claimed
                .iter()
                .filter(|d| d.endpoint_id.as_deref() == Some("whe_active"))
                .count(),
            16
        );
    }

    #[test]
    fn should_continue_draining_continues_only_on_full_progressing_batches() {
        let full = BATCH as usize;
        // Full healthy batch -> keep draining immediately without sleeping 5s.
        assert!(should_continue_draining(&DispatchStats {
            claimed: full,
            delivered: full,
            progressed: full,
            deferred: 0,
        }));
        // Partial batch -> queue caught up, go idle.
        assert!(!should_continue_draining(&DispatchStats {
            claimed: full - 1,
            delivered: full - 1,
            progressed: full - 1,
            deferred: 0,
        }));
        // Full batch with mixed healthy shop + deferred hung endpoint -> keep draining healthy backlog.
        assert!(should_continue_draining(&DispatchStats {
            claimed: full,
            delivered: 10,
            progressed: 12,
            deferred: 8,
        }));
        // Full batch where ONLY hung endpoint timed out and deferred the rest -> pause before retrying.
        assert!(!should_continue_draining(&DispatchStats {
            claimed: full,
            delivered: 0,
            progressed: 2,
            deferred: full - 2,
        }));
        // Full batch with fast non-transport failures (e.g. HTTP 500) -> keep backing them off.
        assert!(should_continue_draining(&DispatchStats {
            claimed: full,
            delivered: 0,
            progressed: full,
            deferred: 0,
        }));
        // Full batch where every row was skipped (paused mid-pass) -> never busy-spin.
        assert!(!should_continue_draining(&DispatchStats {
            claimed: full,
            delivered: 0,
            progressed: 0,
            deferred: 0,
        }));
    }

    #[tokio::test]
    async fn dispatch_due_isolates_healthy_shop_webhooks_from_hung_custom_endpoint() {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;

        // Fast shop receiver: answers 200 OK immediately and records completion time.
        let shop_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let shop_addr = shop_listener.local_addr().unwrap();
        let shop_count = Arc::new(AtomicUsize::new(0));
        let shop_last_done = Arc::new(Mutex::new(None::<std::time::Instant>));
        let shop_count_srv = Arc::clone(&shop_count);
        let shop_last_srv = Arc::clone(&shop_last_done);
        std::thread::spawn(move || {
            for stream in shop_listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let cnt = Arc::clone(&shop_count_srv);
                let last = Arc::clone(&shop_last_srv);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                std::thread::spawn(move || {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        req.extend_from_slice(&buf[..n]);
                        if req.windows(4).any(|w| w == b"\r\n\r\n") {
                            cnt.fetch_add(1, Ordering::SeqCst);
                            *last.lock().unwrap() = Some(std::time::Instant::now());
                            let body = b"{\"ok\":true}";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(body);
                            let _ = stream.flush();
                            break;
                        }
                    }
                });
            }
        });

        // Hung custom endpoint: accepts TCP and never replies until long after client timeout.
        let hung_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hung_addr = hung_listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for incoming in hung_listener.incoming() {
                let Ok(stream) = incoming else { break };
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(4));
                    drop(stream);
                });
            }
        });

        let db = Db::open(":memory:").unwrap();
        let shop_url = format!("http://{shop_addr}/shop");
        let hung_url = format!("http://{hung_addr}/hung");
        let now = now_unix();
        db.call(move |conn| {
            let (store, _, _) = crate::store::create(conn, "Fast Shop", Some(&shop_url))?;
            let (ep, _) = crate::webhook_endpoints::create(
                conn,
                &store.id,
                "Hung Hook",
                &hung_url,
                None,
                true,
                now,
            )?;
            for i in 0..6 {
                enqueue(
                    conn,
                    &store.id,
                    &format!("inv_s_{i}"),
                    "invoice.paid",
                    &format!("ks_{i}"),
                    &serde_json::json!({"i": i}),
                )?;
            }
            for i in 0..6 {
                enqueue_for_endpoint(
                    conn,
                    &store.id,
                    &format!("inv_h_{i}"),
                    Some(&ep.id),
                    "pay_link.paid",
                    &format!("kh_{i}"),
                    &serde_json::json!({"i": i}),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

        let emitter = WebhookEmitter::new(1);
        let started = std::time::Instant::now();
        let stats = dispatch_due_batch(&db, &emitter, true).await.unwrap();
        let total_elapsed = started.elapsed();

        assert_eq!(stats.delivered, 6, "all 6 healthy shop webhooks delivered");
        assert_eq!(shop_count.load(Ordering::SeqCst), 6);
        let shop_elapsed = shop_last_done
            .lock()
            .unwrap()
            .expect("shop received webhooks")
            .duration_since(started);
        assert!(
            shop_elapsed < Duration::from_millis(600),
            "all 6 healthy shop webhooks must complete before the 1s hung endpoint times out (took {shop_elapsed:?})"
        );
        assert!(
            total_elapsed < Duration::from_millis(2_500),
            "timed-out custom target must defer remaining rows instead of stalling for multiple 1s timeout waves (took {total_elapsed:?})"
        );
        assert!(
            stats.deferred > 0,
            "remaining hung-endpoint rows must be deferred for this pass"
        );
    }

    #[tokio::test]
    async fn fill_in_flight_allocates_fairly_across_six_and_two_targets() {
        let make_due = |id: &str, ep: Option<&str>| Due {
            id: id.to_string(),
            store_id: "s".to_string(),
            invoice_id: String::new(),
            endpoint_id: ep.map(str::to_string),
            event: "invoice.paid".to_string(),
            idempotency_key: id.to_string(),
            payload_json: "{}".to_string(),
            attempts: 0,
            next_attempt_at: 0,
        };

        let db = Db::open(":memory:").unwrap();
        let emitter = WebhookEmitter::new(1);
        let throttled: HashSet<Option<String>> = HashSet::new();

        // 6 targets, each with 3 queued deliveries: all 6 must receive at least
        // 1 initial slot (first 2 get 2, remaining 4 get 1; total MAX_IN_FLIGHT = 8).
        let mut groups6: Vec<(Option<String>, VecDeque<Due>)> = (0..6)
            .map(|g| {
                let key = if g == 0 {
                    None
                } else {
                    Some(format!("ep_{g}"))
                };
                let q: VecDeque<Due> = (0..3)
                    .map(|j| make_due(&format!("g{g}_{j}"), key.as_deref()))
                    .collect();
                (key, q)
            })
            .collect();
        let mut next6 = 0usize;
        let mut in_flight6: HashMap<Option<String>, usize> = HashMap::new();
        let mut join_set6: tokio::task::JoinSet<InFlightResult> = tokio::task::JoinSet::new();
        fill_in_flight(
            &db,
            &emitter,
            true,
            &mut groups6,
            &mut next6,
            &mut in_flight6,
            &throttled,
            &mut join_set6,
        );
        assert_eq!(join_set6.len(), MAX_IN_FLIGHT);
        for (idx, (key, _)) in groups6.iter().enumerate() {
            let count = in_flight6.get(key).copied().unwrap_or(0);
            let expected = if idx < MAX_IN_FLIGHT - 6 { 2 } else { 1 };
            assert_eq!(
                count, expected,
                "target {idx} should receive {expected} slot(s), got {count}"
            );
        }
        assert_eq!(next6, 2);
        join_set6.abort_all();

        // 2 targets, each with 4 queued deliveries: both get MAX_IN_FLIGHT_PER_TARGET (2).
        let mut groups2: Vec<(Option<String>, VecDeque<Due>)> = [None, Some("ep_1".to_string())]
            .into_iter()
            .enumerate()
            .map(|(g, key)| {
                let q: VecDeque<Due> = (0..4)
                    .map(|j| make_due(&format!("t{g}_{j}"), key.as_deref()))
                    .collect();
                (key, q)
            })
            .collect();
        let mut next2 = 0usize;
        let mut in_flight2: HashMap<Option<String>, usize> = HashMap::new();
        let mut join_set2: tokio::task::JoinSet<InFlightResult> = tokio::task::JoinSet::new();
        fill_in_flight(
            &db,
            &emitter,
            true,
            &mut groups2,
            &mut next2,
            &mut in_flight2,
            &throttled,
            &mut join_set2,
        );
        assert_eq!(join_set2.len(), 2 * MAX_IN_FLIGHT_PER_TARGET);
        for (idx, (key, _)) in groups2.iter().enumerate() {
            assert_eq!(
                in_flight2.get(key).copied().unwrap_or(0),
                MAX_IN_FLIGHT_PER_TARGET,
                "target {idx} must get full per-target share"
            );
        }
        assert_eq!(next2, 0);
        join_set2.abort_all();
    }

    #[test]
    fn next_pending_attempt_at_ignores_paused_endpoints() {
        let db = test_db();
        let now = now_unix();
        db.execute(
            "INSERT INTO stores (id, name, policy_json, created_at) VALUES ('s', 'Store', '{}', 0)",
            [],
        )
        .unwrap();
        // Paused custom endpoint (`active = 0`) with an overdue pending delivery.
        db.execute(
            "INSERT INTO webhook_endpoints
                (id, store_id, label, url, secret_hash, secret_enc, events_json, active, created_at, updated_at)
             VALUES ('whe_paused', 's', 'Paused', 'https://example.test/p', 'h', 'enc', '[\"invoice.paid\"]', 0, ?1, ?1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO webhook_deliveries
                (id, store_id, invoice_id, endpoint_id, event, idempotency_key, payload_json,
                 status, attempts, next_attempt_at, created_at)
             VALUES ('whd_paused', 's', 'inv_1', 'whe_paused', 'invoice.paid', 'k_paused', '{}',
                     'pending', 0, ?1, ?1)",
            params![now - 60],
        )
        .unwrap();
        assert_eq!(
            next_pending_attempt_at(&db).unwrap(),
            None,
            "paused endpoint deliveries must not cause 1s spin-polling"
        );

        // Adding an active endpoint pending delivery surfaces its scheduled attempt time.
        db.execute(
            "INSERT INTO webhook_endpoints
                (id, store_id, label, url, secret_hash, secret_enc, events_json, active, created_at, updated_at)
             VALUES ('whe_active', 's', 'Active', 'https://example.test/a', 'h', 'enc', '[\"invoice.paid\"]', 1, ?1, ?1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO webhook_deliveries
                (id, store_id, invoice_id, endpoint_id, event, idempotency_key, payload_json,
                 status, attempts, next_attempt_at, created_at)
             VALUES ('whd_active', 's', 'inv_1', 'whe_active', 'invoice.paid', 'k_active', '{}',
                     'pending', 1, ?1, ?2)",
            params![now + 45, now],
        )
        .unwrap();
        assert_eq!(next_pending_attempt_at(&db).unwrap(), Some(now + 45));
    }
}
