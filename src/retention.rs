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
    // invoice touched by money, on-chain sightings, or webhook deliveries.
    out.unpaid_pay_links += conn.execute(
        "DELETE FROM invoices
         WHERE id IN (
             SELECT i.id FROM invoices i
             WHERE i.source = 'pay_link'
               AND i.status = 'expired'
               AND i.paid_sats = 0
               AND i.expires_at < ?1
               AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM unmatched_payments u WHERE u.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM onchain_seen o WHERE o.invoice_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM webhook_deliveries w WHERE w.invoice_id = i.id)
             LIMIT ?2
         )",
        params![now - UNPAID_PAY_LINK_DAYS * DAY, UNPAID_PAY_LINK_BATCH],
    )?;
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
}
