//! Rolling cleanup so the database cannot grow without bound.
//!
//! Operational logs and abandoned unpaid Pay Page invoices (`source = 'pay_link'`,
//! `status = 'expired'`, `paid_sats = 0`, older than 7 days, with zero payment /
//! unmatched / on-chain / webhook rows) are trimmed. NEVER touched: paid or
//! part-paid invoices, WooCommerce or manual invoices, payments, unmatched
//! payments, settlements, stores, keys (the merchant's accounting record).
//! Deleted pages are reused by SQLite, so the file stops growing even though it
//! does not shrink.

use std::time::Duration;

use rusqlite::{params, Connection};

use crate::db::Db;
use crate::error::AppError;
use crate::util::now_unix;

const DAY: i64 = 86_400;
/// Failed-login rows are noise an attacker can generate: keep little.
const FAILED_LOGIN_DAYS: i64 = 14;
const FAILED_LOGIN_MAX_ROWS: i64 = 500;
const AUDIT_DAYS: i64 = 365;
const AUDIT_MAX_ROWS: i64 = 20_000;
const DELIVERED_WEBHOOK_DAYS: i64 = 90;
const FAILED_WEBHOOK_DAYS: i64 = 180;
const ONCHAIN_SEEN_DAYS: i64 = 90;
/// Expired, completely unpaid (`paid_sats = 0`) public Pay Page invoices are
/// pruned after 7 days (well past the 3-hour late-payment window) so spam
/// floods cannot bloat SQLite or OOM backups on a 1 GB VPS.
const UNPAID_PAY_LINK_DAYS: i64 = 7;
const UNPAID_PAY_LINK_BATCH: i64 = 2_000;
const SWEEP_EVERY: Duration = Duration::from_secs(6 * 3600);

/// Settings key storing counts of pruned abandoned unpaid Pay Page invoices so
/// Home analytics conversion rates (`30d` / `all`) stay honest after 7-day pruning.
pub const PRUNED_EXPIRED_PAY_LINK_SETTING: &str = "analytics_pruned_pay_link_expired";
const PRUNED_DAYS_KEEP: i64 = 35;

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PrunedPayLinkCounts {
    pub all: i64,
    /// UTC day (`created_at / 86_400`) -> pruned unpaid expired Pay Page count
    /// (trimmed to the most recent 35 days so the setting stays tiny forever).
    #[serde(default)]
    pub days: std::collections::BTreeMap<i64, i64>,
}

/// Read persisted counts of pruned abandoned unpaid Pay Page invoices.
/// Defensively returns zeroes when absent, malformed, or in minimal test DBs.
pub fn read_pruned_pay_link_counts(conn: &Connection) -> PrunedPayLinkCounts {
    match crate::settings::get(conn, PRUNED_EXPIRED_PAY_LINK_SETTING) {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_default(),
        _ => PrunedPayLinkCounts::default(),
    }
}

fn record_pruned_pay_link_days(
    conn: &Connection,
    pruned_created_at: &[i64],
    now: i64,
) -> Result<(), AppError> {
    if pruned_created_at.is_empty() {
        return Ok(());
    }
    let has_settings: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'settings'",
        [],
        |r| r.get(0),
    )?;
    if has_settings == 0 {
        return Ok(());
    }
    let mut counts = read_pruned_pay_link_counts(conn);
    counts.all = counts.all.saturating_add(pruned_created_at.len() as i64);
    for &ts in pruned_created_at {
        let day = ts.div_euclid(DAY);
        let entry = counts.days.entry(day).or_insert(0);
        *entry = entry.saturating_add(1);
    }
    let keep_since_day = now.div_euclid(DAY) - PRUNED_DAYS_KEEP;
    counts.days.retain(|&day, _| day >= keep_since_day);
    let encoded = serde_json::to_string(&counts)
        .map_err(|e| AppError::Internal(format!("encode pruned pay_link counts: {e}")))?;
    crate::settings::set(conn, PRUNED_EXPIRED_PAY_LINK_SETTING, &encoded)?;
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub audit: usize,
    pub webhooks: usize,
    pub onchain_seen: usize,
    pub sessions: usize,
    pub contacts: usize,
    pub waitlist: usize,
    pub unpaid_pay_links: usize,
}

pub fn sweep(conn: &Connection) -> Result<Swept, AppError> {
    sweep_at(conn, now_unix())
}

pub fn sweep_at(conn: &Connection, now: i64) -> Result<Swept, AppError> {
    let mut out = Swept::default();

    out.audit += conn.execute(
        "DELETE FROM audit_log WHERE action = 'admin.login_failed' AND created_at < ?1",
        params![now - FAILED_LOGIN_DAYS * DAY],
    )?;
    out.audit += conn.execute(
        "DELETE FROM audit_log WHERE action = 'admin.login_failed' AND id NOT IN (
           SELECT id FROM audit_log WHERE action = 'admin.login_failed'
           ORDER BY created_at DESC, rowid DESC LIMIT ?1)",
        params![FAILED_LOGIN_MAX_ROWS],
    )?;
    out.audit += conn.execute(
        "DELETE FROM audit_log WHERE created_at < ?1",
        params![now - AUDIT_DAYS * DAY],
    )?;
    out.audit += conn.execute(
        "DELETE FROM audit_log WHERE id NOT IN (
           SELECT id FROM audit_log ORDER BY created_at DESC, rowid DESC LIMIT ?1)",
        params![AUDIT_MAX_ROWS],
    )?;

    out.webhooks += conn.execute(
        "DELETE FROM webhook_deliveries WHERE status = 'delivered' AND created_at < ?1",
        params![now - DELIVERED_WEBHOOK_DAYS * DAY],
    )?;
    out.webhooks += conn.execute(
        "DELETE FROM webhook_deliveries WHERE status = 'failed' AND created_at < ?1",
        params![now - FAILED_WEBHOOK_DAYS * DAY],
    )?;

    // Only for invoices that are finished; an open invoice still needs them.
    out.onchain_seen += conn.execute(
        "DELETE FROM onchain_seen WHERE first_seen_at < ?1 AND invoice_id IN (
           SELECT id FROM invoices WHERE status NOT IN ('pending', 'underpaid'))",
        params![now - ONCHAIN_SEEN_DAYS * DAY],
    )?;

    out.sessions += conn.execute(
        "DELETE FROM admin_sessions WHERE expires_at <= ?1 OR last_seen <= ?2",
        params![now, now - 12 * 3600],
    )?;

    // Purge abandoned unpaid Pay Page buyer contacts once the 3-hour late window closes,
    // and enforce the hard 90-day ceiling on all stored buyer contacts and waitlist entries.
    out.contacts += crate::pay_links::purge_expired_unpaid_contacts(conn, now)?;
    out.contacts += conn.execute(
        "DELETE FROM invoice_contacts WHERE created_at < ?1",
        params![now - crate::pay_links::CONTACT_RETENTION_DAYS * DAY],
    )?;
    out.waitlist += conn.execute(
        "DELETE FROM pay_link_waitlist WHERE created_at < ?1",
        params![now - crate::pay_links::CONTACT_RETENTION_DAYS * DAY],
    )?;

    // Prune abandoned unpaid expired public Pay Page invoices (and their
    // cascaded line items / BOLT11 rows) after 7 days, strictly excluding any
    // invoice touched by money, on-chain sightings, or webhook deliveries, and
    // persist their daily/all-time counts so Home conversion stays accurate.
    {
        let tx = conn.unchecked_transaction()?;
        let has_created_at: i64 = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('invoices') WHERE name = 'created_at'",
            [],
            |r| r.get(0),
        )?;
        let select_sql = if has_created_at > 0 {
            "SELECT i.id, i.created_at FROM invoices i
             WHERE i.source = 'pay_link'
               AND i.status = 'expired'
               AND i.paid_sats = 0
               AND i.expires_at < ?1
               AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM unmatched_payments u WHERE u.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM onchain_seen o WHERE o.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM webhook_deliveries w WHERE w.invoice_id = i.id)
             LIMIT ?2"
        } else {
            "SELECT i.id, i.expires_at FROM invoices i
             WHERE i.source = 'pay_link'
               AND i.status = 'expired'
               AND i.paid_sats = 0
               AND i.expires_at < ?1
               AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM unmatched_payments u WHERE u.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM onchain_seen o WHERE o.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM webhook_deliveries w WHERE w.invoice_id = i.id)
             LIMIT ?2"
        };
        let mut stmt = tx.prepare(select_sql)?;
        let doomed: Vec<(String, i64)> = stmt
            .query_map(
                params![now - UNPAID_PAY_LINK_DAYS * DAY, UNPAID_PAY_LINK_BATCH],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        if !doomed.is_empty() {
            let ids: Vec<&str> = doomed.iter().map(|(id, _)| id.as_str()).collect();
            let ids_json = serde_json::to_string(&ids)
                .map_err(|e| AppError::Internal(format!("encode doomed invoice ids: {e}")))?;
            let deleted = tx.execute(
                "DELETE FROM invoices WHERE id IN (SELECT value FROM json_each(?1))",
                params![ids_json],
            )?;
            let created_ts: Vec<i64> = doomed.iter().take(deleted).map(|(_, ts)| *ts).collect();
            record_pruned_pay_link_days(&tx, &created_ts, now)?;
            out.unpaid_pay_links += deleted;
        }
        tx.commit()?;
    }
    Ok(out)
}

/// Sweep at startup and every six hours, then truncate the WAL and refresh
/// SQLite query-planner stats so disk usage stays bounded on small VPSs.
pub async fn run(db: Db) {
    loop {
        match db
            .call(|c| {
                let swept = sweep(c)?;
                if let Err(err) = crate::db::tidy_wal(c) {
                    tracing::warn!(error = %err, "database WAL checkpoint failed");
                }
                Ok(swept)
            })
            .await
        {
            Ok(s) if s != Swept::default() => {
                tracing::info!(?s, "retention sweep removed old log rows")
            }
            Ok(_) => {}
            Err(err) => tracing::warn!(error = %err, "retention sweep failed"),
        }
        tokio::time::sleep(SWEEP_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        for m in [
            include_str!("../migrations/0005_unmatched_payments.sql"),
            include_str!("../migrations/0006_webhook_outbox.sql"),
            include_str!("../migrations/0007_audit_log.sql"),
            include_str!("../migrations/0009_admin_login.sql"),
        ] {
            db.execute_batch(m).unwrap();
        }
        db.execute_batch(
            "CREATE TABLE invoices (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL DEFAULT 'shop',
                status TEXT NOT NULL,
                paid_sats INTEGER NOT NULL DEFAULT 0,
                expires_at INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE payments (
                id TEXT PRIMARY KEY,
                invoice_id TEXT NOT NULL
             );
             CREATE TABLE onchain_seen (invoice_id TEXT, txid TEXT, vout INTEGER, amount_sats INTEGER,
               first_seen_at INTEGER, confirmations INTEGER);
             CREATE TABLE invoice_contacts (
               invoice_id TEXT PRIMARY KEY,
               store_id TEXT NOT NULL,
               contact_enc TEXT NOT NULL,
               created_at INTEGER NOT NULL
             );
             CREATE TABLE pay_link_waitlist (
               id TEXT PRIMARY KEY,
               store_id TEXT NOT NULL,
               link_id TEXT NOT NULL,
               contact_hash TEXT NOT NULL,
               contact_enc TEXT NOT NULL,
               created_at INTEGER NOT NULL
             );",
        )
        .unwrap();
        db
    }

    fn audit(c: &Connection, id: &str, action: &str, at: i64) {
        c.execute(
            "INSERT INTO audit_log (id, store_id, action, created_at) VALUES (?1, 's', ?2, ?3)",
            params![id, action, at],
        )
        .unwrap();
    }

    fn count(c: &Connection, sql: &str) -> i64 {
        c.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn trims_old_logs_and_keeps_recent_and_open_work() {
        let c = conn();
        let now = 10_000_000_i64;
        audit(&c, "old_fail", "admin.login_failed", now - 30 * DAY);
        audit(&c, "new_fail", "admin.login_failed", now - DAY);
        audit(&c, "ancient", "store.api_keys_rotated", now - 400 * DAY);
        audit(&c, "recent", "store.api_keys_rotated", now - 10 * DAY);
        for (id, status, age) in [
            ("d_old", "delivered", 100),
            ("d_new", "delivered", 10),
            ("f_old", "failed", 200),
            ("f_new", "failed", 100),
            ("p_old", "pending", 300),
        ] {
            c.execute(
                "INSERT INTO webhook_deliveries (id, store_id, invoice_id, event, idempotency_key, payload_json, status, next_attempt_at, created_at)
                 VALUES (?1,'s','i','e',?1,'{}',?2,0,?3)",
                params![id, status, now - age * DAY],
            )
            .unwrap();
        }
        c.execute_batch(
            "INSERT INTO invoices (id, status, paid_sats, expires_at) VALUES
                ('paid','paid',1000,0),
                ('paid_old','paid',1000,0),
                ('open','pending',0,99999999),
                ('exp_old','expired',0,100);",
        )
        .unwrap();
        for inv in ["paid", "open"] {
            c.execute(
                "INSERT INTO onchain_seen VALUES (?1,'t',0,1,?2,1)",
                params![inv, now - 100 * DAY],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO invoice_contacts VALUES ('paid','s','enc',?1),('paid_old','s','enc',?2),('exp_old','s','enc',?3)",
            params![now - 10 * DAY, now - 91 * DAY, now - 4 * 3600],
        )
        .unwrap();

        let s = sweep_at(&c, now).unwrap();
        assert_eq!(s.audit, 2);
        assert_eq!(s.webhooks, 2);
        assert_eq!(s.onchain_seen, 1);
        assert_eq!(s.contacts, 2);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM invoice_contacts"), 1);
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM invoice_contacts WHERE invoice_id = 'paid'"
            ),
            1
        );
        let left: Vec<String> = c
            .prepare("SELECT id FROM audit_log ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(left, vec!["new_fail", "recent"]);
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM webhook_deliveries WHERE status = 'pending'"
            ),
            1,
            "pending deliveries are never swept"
        );
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM onchain_seen WHERE invoice_id = 'open'"
            ),
            1
        );
        // Idempotent.
        assert_eq!(sweep_at(&c, now).unwrap(), Swept::default());
    }

    #[test]
    fn prunes_only_abandoned_old_unpaid_pay_link_invoices() {
        let c = conn();
        let now = 20_000_000_i64;
        let old = now - 8 * DAY;
        let recent = now - 2 * DAY;
        c.execute(
            "INSERT INTO invoices (id, source, status, paid_sats, expires_at) VALUES
                ('pl_old_unpaid', 'pay_link', 'expired', 0, ?1),
                ('pl_recent_unpaid', 'pay_link', 'expired', 0, ?2),
                ('pl_old_paid', 'pay_link', 'paid', 5000, ?1),
                ('pl_old_with_payment', 'pay_link', 'expired', 0, ?1),
                ('pl_old_with_unmatched', 'pay_link', 'expired', 0, ?1),
                ('shop_old_unpaid', 'shop', 'expired', 0, ?1),
                ('manual_old_unpaid', 'manual', 'expired', 0, ?1)",
            params![old, recent],
        )
        .unwrap();
        c.execute(
            "INSERT INTO payments (id, invoice_id) VALUES ('p1', 'pl_old_with_payment')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO unmatched_payments (id, address, invoice_id, rail, amount_sats, reason, detected_at, created_at)
             VALUES ('u1', 'addr', 'pl_old_with_unmatched', 'ark', 1000, 'late', ?1, ?1)",
            params![old],
        )
        .unwrap();

        let s = sweep_at(&c, now).unwrap();
        assert_eq!(s.unpaid_pay_links, 1);
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM invoices WHERE id = 'pl_old_unpaid'"
            ),
            0
        );
        // Every other invoice must survive untouched.
        assert_eq!(count(&c, "SELECT COUNT(*) FROM invoices"), 6);
    }

    #[test]
    fn caps_failed_login_flood_and_total_audit_rows() {
        let c = conn();
        let now = 10_000_000_i64;
        let tx = c.unchecked_transaction().unwrap();
        for i in 0..(FAILED_LOGIN_MAX_ROWS + 50) {
            audit(
                &c,
                &format!("f{i:05}"),
                "admin.login_failed",
                now - 1000 + i,
            );
        }
        tx.commit().unwrap();
        sweep_at(&c, now).unwrap();
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM audit_log WHERE action = 'admin.login_failed'"
            ),
            FAILED_LOGIN_MAX_ROWS
        );
        // The newest survive.
        assert_eq!(
            count(&c, "SELECT COUNT(*) FROM audit_log WHERE id = 'f00549'"),
            1
        );
    }

    #[test]
    fn purges_waitlist_entries_older_than_90_days() {
        let c = conn();
        let now = 20_000_000_i64;
        let old = now - (crate::pay_links::CONTACT_RETENTION_DAYS + 1) * DAY;
        let fresh = now - 5 * DAY;
        c.execute(
            "INSERT INTO pay_link_waitlist (id, store_id, link_id, contact_hash, contact_enc, created_at)
             VALUES
               ('wl_old', 's', 'pl1', 'h1', 'enc:v1:00', ?1),
               ('wl_new', 's', 'pl1', 'h2', 'enc:v1:00', ?2)",
            params![old, fresh],
        )
        .unwrap();
        let s = sweep_at(&c, now).unwrap();
        assert_eq!(s.waitlist, 1);
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM pay_link_waitlist WHERE id = 'wl_old'"
            ),
            0
        );
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM pay_link_waitlist WHERE id = 'wl_new'"
            ),
            1
        );
    }

    #[test]
    fn pruning_unpaid_pay_links_records_analytics_day_counts_without_double_counting() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let now = 20_000_000_i64;
        let old_a = now - 10 * DAY;
        let old_b = now - 40 * DAY;
        let recent = now - 2 * DAY;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            db.call(move |c| {
                let (s, _, _) = crate::store::create(c, "Ret Shop", None)?;
                let insert = |id: &str, created_at: i64, expires_at: i64| -> Result<(), crate::error::AppError> {
                    c.execute(
                        "INSERT INTO invoices (id, store_id, source, status, amount_sats, paid_sats, ark_address, onchain_address, created_at, expires_at, metadata_json)
                         VALUES (?1, ?2, 'pay_link', 'expired', 5000, 0, ?3, '', ?4, ?5, '{}')",
                        params![id, &s.id, format!("ark1_{id}"), created_at, expires_at],
                    )?;
                    Ok(())
                };
                insert("old_a1", old_a, old_a + 900)?;
                insert("old_a2", old_a + 60, old_a + 960)?;
                insert("old_b1", old_b, old_b + 900)?;
                insert("recent1", recent, recent + 900)?;

                let first = sweep_at(c, now)?;
                assert_eq!(first.unpaid_pay_links, 3);
                let counts = read_pruned_pay_link_counts(c);
                assert_eq!(counts.all, 3);
                // `old_a` (10 days ago) stays in the 35-day map; `old_b` (40 days ago) is trimmed from `days` but kept in `all`.
                assert_eq!(counts.days.get(&old_a.div_euclid(DAY)).copied(), Some(2));
                assert!(!counts.days.contains_key(&old_b.div_euclid(DAY)));

                // Re-running sweep is idempotent and must not double-count.
                let second = sweep_at(c, now)?;
                assert_eq!(second.unpaid_pay_links, 0);
                assert_eq!(read_pruned_pay_link_counts(c).all, 3);
                Ok::<_, crate::error::AppError>(())
            })
            .await
            .unwrap();
        });
    }
}
