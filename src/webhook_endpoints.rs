//! Opt-in custom webhook endpoints for Pay Pages and merchant automations.
//!
//! Kept deliberately separate from `stores.webhook_url` (WooCommerce) so:
//! * Existing WooCommerce shops never receive unexpected Pay Page events.
//! * Creators without WooCommerce can send signed `pay_link.paid` events to
//!   Zapier, n8n, Make, Discord bots, or custom scripts using the exact same
//!   `X-EBP-Signature`, `PublicOnlyResolver` SSRF guard, and durable outbox.
//! * Future 1.x events (`digital.delivered`, `order.paid`, `order.shipped`)
//!   simply add to [`ALLOWED_EVENTS`] with zero schema changes.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::auth::{generate_webhook_secret, hash_secret};
use crate::error::AppError;
use crate::util::{new_id, to_rfc3339};
use crate::webhook::validate_custom_webhook_url;

/// Maximum custom webhook endpoints per store (bounds outbound fan-out).
pub const MAX_ENDPOINTS_PER_STORE: i64 = 5;
/// Maximum character length of an endpoint label.
pub const MAX_LABEL_LEN: usize = 60;
/// Maximum byte length of an endpoint URL.
pub const MAX_URL_LEN: usize = 2048;

/// Allowlisted event names a custom endpoint may subscribe to.
pub const ALLOWED_EVENTS: &[&str] = &[
    "pay_link.paid",
    "pay_link.overpaid",
    "invoice.paid",
    "invoice.overpaid",
    "invoice.underpaid",
    "invoice.expired",
];

/// Default events subscribed when creating a new custom endpoint.
pub const DEFAULT_EVENTS: &[&str] = &["pay_link.paid", "pay_link.overpaid"];

fn endpoint_aad(id: &str) -> String {
    format!("webhook_endpoint:{id}")
}

/// Safe public/admin view of a custom webhook endpoint (never exposes secrets).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WebhookEndpointView {
    pub id: String,
    pub label: String,
    pub url: String,
    pub events: Vec<String>,
    pub active: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Normalize an endpoint label: strip control chars, collapse whitespace, cap
/// at [`MAX_LABEL_LEN`] chars, default to `"Custom webhook"` when blank.
pub fn clean_label(raw: &str) -> String {
    let mut out = String::new();
    let mut in_space = true;
    for c in raw.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else if !c.is_control() {
            out.push(c);
            in_space = false;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return "Custom webhook".to_string();
    }
    trimmed.chars().take(MAX_LABEL_LEN).collect()
}

/// Validate and deduplicate an event subscription list against
/// [`ALLOWED_EVENTS`]. Empty input when `None` defaults to [`DEFAULT_EVENTS`];
/// an explicit empty list is rejected.
pub fn validate_events(raw: Option<&[String]>) -> Result<Vec<String>, AppError> {
    let Some(items) = raw else {
        return Ok(DEFAULT_EVENTS.iter().map(|s| (*s).to_string()).collect());
    };
    if items.is_empty() {
        return Err(AppError::BadRequest(
            "Choose at least one event to send to this webhook.".into(),
        ));
    }
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !ALLOWED_EVENTS.contains(&trimmed) {
            return Err(AppError::BadRequest(format!(
                "Unknown webhook event: {trimmed}"
            )));
        }
        if !out.iter().any(|e| e == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn parse_events_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| ALLOWED_EVENTS.contains(&e.as_str()))
        .collect()
}

/// Create a new custom webhook endpoint for `store_id`. Returns the saved view
/// plus the one-time plaintext signing secret (`whsec_...`).
pub fn create(
    conn: &Connection,
    store_id: &str,
    raw_label: &str,
    raw_url: &str,
    raw_events: Option<&[String]>,
    allow_private: bool,
    now: i64,
) -> Result<(WebhookEndpointView, String), AppError> {
    let url = raw_url.trim();
    if url.is_empty() {
        return Err(AppError::BadRequest(
            "Enter a webhook address first.".into(),
        ));
    }
    if url.len() > MAX_URL_LEN {
        return Err(AppError::BadRequest("Webhook address is too long.".into()));
    }
    validate_custom_webhook_url(url, allow_private).map_err(AppError::BadRequest)?;

    let events = validate_events(raw_events)?;
    let label = clean_label(raw_label);

    let existing: i64 = conn.query_row(
        "SELECT COUNT(*) FROM webhook_endpoints WHERE store_id = ?1",
        params![store_id],
        |r| r.get(0),
    )?;
    if existing >= MAX_ENDPOINTS_PER_STORE {
        return Err(AppError::BadRequest(format!(
            "You can save at most {MAX_ENDPOINTS_PER_STORE} custom webhook endpoints."
        )));
    }

    let id = new_id("whe");
    let secret = generate_webhook_secret();
    let secret_hash = hash_secret(&secret);
    let secret_enc = crate::secrets::get().encrypt(&secret, &endpoint_aad(&id))?;
    let events_json = serde_json::to_string(&events)
        .map_err(|e| AppError::Internal(format!("serialize events: {e}")))?;

    conn.execute(
        "INSERT INTO webhook_endpoints
            (id, store_id, label, url, secret_hash, secret_enc, events_json, active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8)",
        params![id, store_id, label, url, secret_hash, secret_enc, events_json, now],
    )?;
    crate::audit::record(conn, store_id, "webhook_endpoint.created", Some(&id))?;

    Ok((
        WebhookEndpointView {
            id,
            label,
            url: url.to_string(),
            events,
            active: true,
            created_at: to_rfc3339(now),
            updated_at: to_rfc3339(now),
        },
        secret,
    ))
}

/// List all custom webhook endpoints for `store_id` (newest first).
pub fn list(conn: &Connection, store_id: &str) -> Result<Vec<WebhookEndpointView>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, label, url, events_json, active, created_at, updated_at
         FROM webhook_endpoints
         WHERE store_id = ?1
         ORDER BY created_at DESC, id DESC",
    )?;
    let rows = stmt
        .query_map(params![store_id], |r| {
            let events_raw: String = r.get(3)?;
            Ok(WebhookEndpointView {
                id: r.get(0)?,
                label: r.get(1)?,
                url: r.get(2)?,
                events: parse_events_json(&events_raw),
                active: r.get::<_, i64>(4)? != 0,
                created_at: to_rfc3339(r.get::<_, i64>(5)?),
                updated_at: to_rfc3339(r.get::<_, i64>(6)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Pause or resume one custom webhook endpoint. Returns `true` if found.
pub fn set_active(
    conn: &Connection,
    store_id: &str,
    id: &str,
    active: bool,
    now: i64,
) -> Result<bool, AppError> {
    let changed = conn.execute(
        "UPDATE webhook_endpoints SET active = ?1, updated_at = ?2 WHERE id = ?3 AND store_id = ?4",
        params![if active { 1 } else { 0 }, now, id, store_id],
    )?;
    if changed > 0 {
        crate::audit::record(
            conn,
            store_id,
            if active {
                "webhook_endpoint.resumed"
            } else {
                "webhook_endpoint.paused"
            },
            Some(id),
        )?;
    }
    Ok(changed > 0)
}

/// Replace the signing secret of one endpoint. Returns the new plaintext secret
/// once, or `None` if not found.
pub fn rotate_secret(
    conn: &Connection,
    store_id: &str,
    id: &str,
    now: i64,
) -> Result<Option<String>, AppError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM webhook_endpoints WHERE id = ?1 AND store_id = ?2",
        params![id, store_id],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Ok(None);
    }
    let secret = generate_webhook_secret();
    let secret_hash = hash_secret(&secret);
    let secret_enc = crate::secrets::get().encrypt(&secret, &endpoint_aad(id))?;
    conn.execute(
        "UPDATE webhook_endpoints
         SET secret_hash = ?1, secret_enc = ?2, updated_at = ?3
         WHERE id = ?4 AND store_id = ?5",
        params![secret_hash, secret_enc, now, id, store_id],
    )?;
    crate::audit::record(conn, store_id, "webhook_endpoint.secret_rotated", Some(id))?;
    Ok(Some(secret))
}

/// Delete a custom webhook endpoint. Returns `true` if found.
/// Also removes any still-`pending` deliveries queued for this endpoint so the
/// outbox dispatcher does not flip them into permanent `failed` rows.
pub fn delete(conn: &Connection, store_id: &str, id: &str) -> Result<bool, AppError> {
    let changed = conn.execute(
        "DELETE FROM webhook_endpoints WHERE id = ?1 AND store_id = ?2",
        params![id, store_id],
    )?;
    if changed > 0 {
        conn.execute(
            "DELETE FROM webhook_deliveries
             WHERE store_id = ?1 AND endpoint_id = ?2 AND status = 'pending'",
            params![store_id, id],
        )?;
        crate::audit::record(conn, store_id, "webhook_endpoint.deleted", Some(id))?;
    }
    Ok(changed > 0)
}

/// Look up an endpoint's delivery target `(url, decrypted_secret, active)` for
/// the outbox dispatcher. Returns `Err` if decryption fails so the outbox
/// retries instead of silently dropping the delivery.
pub fn get_target(
    conn: &Connection,
    endpoint_id: &str,
) -> Result<Option<(String, Zeroizing<String>, bool)>, AppError> {
    let row = conn
        .query_row(
            "SELECT url, secret_enc, active FROM webhook_endpoints WHERE id = ?1",
            params![endpoint_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                ))
            },
        )
        .optional()?;
    let Some((url, secret_enc, active)) = row else {
        return Ok(None);
    };
    let secret =
        Zeroizing::new(crate::secrets::get().decrypt(&secret_enc, &endpoint_aad(endpoint_id))?);
    Ok(Some((url, secret, active)))
}

/// Return IDs of every endpoint in `store_id` subscribed to `event` that
/// existed at or before `event_at`. Includes paused endpoints so deliveries
/// queue and wait in the outbox until resumed, and excludes endpoints created
/// after the event so newly added endpoints never receive historical replays.
pub fn matching_for_event(
    conn: &Connection,
    store_id: &str,
    event: &str,
    event_at: i64,
) -> Result<Vec<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, events_json FROM webhook_endpoints
         WHERE store_id = ?1 AND created_at <= ?2
         ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![store_id, event_at], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter(|(_, raw)| parse_events_json(raw).iter().any(|e| e == event))
        .map(|(id, _)| id)
        .collect())
}

/// Return IDs of every active endpoint in `store_id` subscribed to `event`.
pub fn matching_active(
    conn: &Connection,
    store_id: &str,
    event: &str,
) -> Result<Vec<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, events_json FROM webhook_endpoints WHERE store_id = ?1 AND active = 1 ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![store_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter(|(_, raw)| parse_events_json(raw).iter().any(|e| e == event))
        .map(|(id, _)| id)
        .collect())
}

/// Active custom webhook endpoint count for one store (for Connections & privacy).
pub fn count_active_for_store(conn: &Connection, store_id: &str) -> Result<i64, AppError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM webhook_endpoints WHERE store_id = ?1 AND active = 1",
        params![store_id],
        |r| r.get(0),
    )?)
}

/// Verify an endpoint belongs to `store_id` and is currently active.
pub fn exists_for_store(
    conn: &Connection,
    store_id: &str,
    id: &str,
) -> Result<Option<bool>, AppError> {
    conn.query_row(
        "SELECT active FROM webhook_endpoints WHERE id = ?1 AND store_id = ?2",
        params![id, store_id],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )
    .optional()
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::store;

    #[test]
    fn label_and_event_validation_work_and_reject_unknown_events() {
        assert_eq!(clean_label("  My\n\tZapier   Hook  "), "My Zapier Hook");
        assert_eq!(clean_label("   "), "Custom webhook");
        assert_eq!(clean_label(&"a".repeat(100)).chars().count(), MAX_LABEL_LEN);

        assert_eq!(
            validate_events(None).unwrap(),
            vec!["pay_link.paid", "pay_link.overpaid"]
        );
        assert_eq!(
            validate_events(Some(&[
                "pay_link.paid".into(),
                "pay_link.paid".into(),
                "invoice.paid".into(),
            ]))
            .unwrap(),
            vec!["pay_link.paid", "invoice.paid"]
        );
        assert!(validate_events(Some(&[])).is_err());
        assert!(validate_events(Some(&["evil.event".into()])).is_err());
    }

    #[tokio::test]
    async fn endpoint_crud_encryption_cap_and_matching_work() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Shop", None)?;

            // SSRF URL refused when allow_private = false.
            assert!(create(
                conn,
                &s.id,
                "Local",
                "http://127.0.0.1:9999/hook",
                None,
                false,
                100
            )
            .is_err());

            // Valid endpoint stores encrypted secret, returns plaintext once.
            let (ep, sec) = create(
                conn,
                &s.id,
                "Zapier",
                "https://hooks.example.com/ebp",
                None,
                false,
                100,
            )?;
            assert!(sec.starts_with("whsec_"));
            assert_eq!(ep.events, vec!["pay_link.paid", "pay_link.overpaid"]);

            let raw_enc: String = conn.query_row(
                "SELECT secret_enc FROM webhook_endpoints WHERE id = ?1",
                params![ep.id],
                |r| r.get(0),
            )?;
            assert!(raw_enc.starts_with(crate::secrets::PREFIX));
            assert!(!raw_enc.contains(&sec));

            let (url, plain, active) = get_target(conn, &ep.id)?.unwrap();
            assert_eq!(url, "https://hooks.example.com/ebp");
            assert_eq!(plain.as_str(), sec);
            assert!(active);

            assert_eq!(
                matching_active(conn, &s.id, "pay_link.paid")?,
                vec![ep.id.clone()]
            );
            assert!(matching_active(conn, &s.id, "invoice.paid")?.is_empty());
            assert_eq!(count_active_for_store(conn, &s.id)?, 1);

            // The active count is scoped to the queried store, not server-wide.
            let (other, _, _) = store::create(conn, "Other shop", None)?;
            create(
                conn,
                &other.id,
                "Other hook",
                "https://hooks.example.com/other",
                None,
                false,
                99,
            )?;
            assert_eq!(count_active_for_store(conn, &s.id)?, 1);
            assert_eq!(count_active_for_store(conn, &other.id)?, 1);

            // Pause stops matching and lowers only this store's count.
            assert!(set_active(conn, &s.id, &ep.id, false, 101)?);
            assert!(matching_active(conn, &s.id, "pay_link.paid")?.is_empty());
            assert_eq!(count_active_for_store(conn, &s.id)?, 0);
            assert_eq!(count_active_for_store(conn, &other.id)?, 1);

            // Rotate changes secret cleanly.
            let sec2 = rotate_secret(conn, &s.id, &ep.id, 102)?.unwrap();
            assert_ne!(sec2, sec);
            let (_, plain2, active2) = get_target(conn, &ep.id)?.unwrap();
            assert_eq!(plain2.as_str(), sec2);
            assert!(!active2);

            // Cap at MAX_ENDPOINTS_PER_STORE.
            for i in 1..MAX_ENDPOINTS_PER_STORE {
                create(
                    conn,
                    &s.id,
                    &format!("Hook {i}"),
                    &format!("https://hooks.example.com/ebp/{i}"),
                    None,
                    false,
                    103 + i,
                )?;
            }
            assert!(create(
                conn,
                &s.id,
                "Too many",
                "https://hooks.example.com/ebp/overflow",
                None,
                false,
                200
            )
            .is_err());

            // Delete removes endpoint.
            assert!(delete(conn, &s.id, &ep.id)?);
            assert!(get_target(conn, &ep.id)?.is_none());

            // Custom endpoints require https:// when allow_private is false.
            assert!(create(
                conn,
                &s.id,
                "Plain HTTP",
                "http://hooks.example.com/ebp",
                None,
                false,
                300,
            )
            .is_err());

            // matching_for_event excludes endpoints created after the event,
            // and includes paused endpoints so deliveries wait until resumed.
            let (ep_new, _) = create(
                conn,
                &s.id,
                "Created Later",
                "https://hooks.example.com/ebp/later",
                None,
                false,
                500,
            )?;
            assert!(
                !matching_for_event(conn, &s.id, "pay_link.paid", 499)?.contains(&ep_new.id),
                "endpoint created after event must not receive historical replay"
            );
            assert!(matching_for_event(conn, &s.id, "pay_link.paid", 500)?.contains(&ep_new.id));
            assert!(set_active(conn, &s.id, &ep_new.id, false, 501)?);
            assert!(
                matching_for_event(conn, &s.id, "pay_link.paid", 505)?.contains(&ep_new.id),
                "paused endpoint still enqueues so outbox holds delivery until resumed"
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn fuzz_webhook_endpoint_inputs() {
        use crate::fuzz::{cases, Rng};
        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0xAE88_0023, case);
            let raw_label = String::from_utf8_lossy(&rng.bytes(100)).into_owned();
            let cleaned = clean_label(&raw_label);
            assert!(
                !cleaned.is_empty() && cleaned.chars().count() <= MAX_LABEL_LEN,
                "case {case}: {cleaned:?}"
            );
            assert!(!cleaned.chars().any(char::is_control), "case {case}");

            let raw_ev = String::from_utf8_lossy(&rng.bytes(32)).into_owned();
            let res = validate_events(Some(std::slice::from_ref(&raw_ev)));
            if let Ok(v) = res {
                assert_eq!(v.len(), 1);
                assert!(ALLOWED_EVENTS.contains(&v[0].as_str()), "case {case}");
            }
        }
    }

    #[tokio::test]
    async fn list_set_active_and_matching_for_event_filter_accurately() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Filter Shop", None)?;
            let (ep, _) = create(
                conn,
                &s.id,
                "Paid Only",
                "https://hooks.example.com/paid",
                Some(&["pay_link.paid".to_string()]),
                false,
                100,
            )?;

            // list() reports active = true initially and active = false after pause.
            let initial = list(conn, &s.id)?;
            assert_eq!(initial.len(), 1);
            assert!(initial[0].active);

            // matching_for_event matches only subscribed events, never unsubscribed ones.
            assert_eq!(
                matching_for_event(conn, &s.id, "pay_link.paid", 100)?,
                vec![ep.id.clone()]
            );
            assert!(matching_for_event(conn, &s.id, "invoice.paid", 100)?.is_empty());

            // set_active on a nonexistent endpoint returns false and writes no audit entry.
            let audits_before: i64 =
                conn.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))?;
            assert!(!set_active(conn, &s.id, "wh_missing", false, 101)?);
            let audits_after_missing: i64 =
                conn.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))?;
            assert_eq!(audits_after_missing, audits_before);

            // set_active on the real endpoint returns true, writes an audit entry, and flips list().
            assert!(set_active(conn, &s.id, &ep.id, false, 102)?);
            let audits_after_pause: i64 =
                conn.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))?;
            assert_eq!(audits_after_pause, audits_before + 1);
            let paused = list(conn, &s.id)?;
            assert_eq!(paused.len(), 1);
            assert!(!paused[0].active);

            assert!(set_active(conn, &s.id, &ep.id, true, 103)?);
            assert!(list(conn, &s.id)?[0].active);
            Ok(())
        })
        .await
        .unwrap();
    }
}
