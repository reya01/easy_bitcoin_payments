//! Advanced opt-in pool of pre-generated on-chain Bitcoin addresses for sweeps.
//!
//! Instead of sweeping every on-chain payout to a single reused address, an
//! advanced merchant can upload a CSV of pre-generated on-chain addresses from
//! their own wallet (for example Sparrow or Electrum). Each on-chain sweep
//! consumes the next unused active address once. When the list runs out,
//! sweeps safely fall back to the merchant's saved single payout address.
//!
//! Safety rules:
//! * Every uploaded address is validated with `crate::payout::validate` AND
//!   must be an on-chain Bitcoin address (`Rail::Onchain`) matching the server
//!   network (`bc1` on live, `tb1` on test). Ark addresses and silent payments
//!   are rejected.
//! * Uploads require the admin password (+ 2FA/passkey when on) and go through
//!   the exact same safety delay (`payout_rule::effective_delay`) as changing
//!   the single payout address, with a Cancel button while pending.
//! * If `EBP_SETTLEMENT_DESTINATION` is locked in server config, the pool is
//!   never used and uploads are refused.
//! * At sweep time, `settlement.rs` still re-checks the chosen address with
//!   `crate::payout::check` before sending, and marks the row used only once a
//!   real offboard begins (skipped/refused/fee-waiting cycles never burn an
//!   address).
//! * Addresses are encrypted at rest with `crate::secrets::SecretBox` (the
//!   same key as webhook/TOTP secrets), bound to their batch and position;
//!   legacy plaintext rows are encrypted at server startup.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::error::AppError;
use crate::payout::{self, Rail};
use crate::util::{new_id, now_unix};

/// Maximum CSV upload size (512 KiB — enough for ~5,000 addresses with metadata).
pub const MAX_CSV_BYTES: usize = 512 * 1024;
/// Maximum unique addresses accepted in a single CSV upload.
pub const MAX_POOL_ADDRESSES: usize = 5_000;
/// Warn in Settings when the active pool has this many or fewer unused addresses left.
pub const LOW_THRESHOLD: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCsv {
    pub addresses: Vec<String>,
    pub duplicates_skipped: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PoolStatus {
    pub active_total: i64,
    pub active_remaining: i64,
    pub active_used: i64,
    pub next_address: Option<String>,
    pub low: bool,
    pub exhausted: bool,
    pub pending_count: i64,
    pub pending_effective_at: Option<i64>,
    pub low_threshold: i64,
    pub decrypt_error: bool,
    pub active_decrypt_error: bool,
    pub pending_decrypt_error: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageResult {
    Now,
    Pending { effective_at: i64 },
}

fn split_csv_row(line: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if in_quotes => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            }
            '"' if cur.trim().is_empty() => {
                in_quotes = true;
            }
            ',' if !in_quotes => {
                cols.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    cols.push(cur.trim().to_string());
    cols
}

fn is_header_cell(cell: &str) -> bool {
    matches!(
        cell.trim().to_ascii_lowercase().as_str(),
        "address" | "addresses" | "bitcoin address" | "btc address" | "receiving address"
    )
}

/// Parse and strictly validate a CSV (or comma/newline-separated list) of
/// pre-generated on-chain Bitcoin addresses for `mode` (`"live"` or `"test"`).
///
/// Accepts:
/// * Comma-separated addresses on one or more lines (`bc1q...,bc1q...`)
/// * One address per line
/// * Multi-column wallet exports (e.g. Sparrow / Electrum `Index,Address,Label`)
///   where a header row names the `Address` column.
pub fn parse_csv_addresses(raw: &str, mode: &str) -> Result<ParsedCsv, AppError> {
    if raw.len() > MAX_CSV_BYTES {
        return Err(AppError::BadRequest(format!(
            "That file is too large (max {} KB).",
            MAX_CSV_BYTES / 1024
        )));
    }
    let cleaned = raw.trim_start_matches('\u{feff}');
    let non_empty_lines: Vec<(usize, &str)> = cleaned
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim()))
        .filter(|(_, l)| !l.is_empty())
        .collect();

    if non_empty_lines.is_empty() {
        return Err(AppError::BadRequest(
            "That file is empty. Upload a CSV containing at least one on-chain Bitcoin address."
                .into(),
        ));
    }

    // Detect a multi-column wallet CSV header like `Index,Address,Label`.
    let first_cols = split_csv_row(non_empty_lines[0].1);
    let address_col = if first_cols.len() > 1 {
        first_cols.iter().position(|c| is_header_cell(c))
    } else {
        None
    };

    let mut addresses = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut duplicates_skipped = 0usize;

    for (idx, (line_no, line)) in non_empty_lines.iter().enumerate() {
        if idx == 0
            && (address_col.is_some() || (first_cols.len() == 1 && is_header_cell(&first_cols[0])))
        {
            continue;
        }
        let cols = split_csv_row(line);
        let candidates: Vec<&str> = if let Some(col_idx) = address_col {
            match cols
                .get(col_idx)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                Some(v) => vec![v],
                None => continue,
            }
        } else {
            cols.iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect()
        };

        for candidate in candidates {
            let validated = payout::validate(candidate, mode)
                .map_err(|e| AppError::BadRequest(format!("Line {line_no}: {e}")))?;
            if Rail::of(&validated) != Rail::Onchain {
                return Err(AppError::BadRequest(format!(
                    "Line {line_no}: this address list is only for regular Bitcoin (on-chain) addresses. Remove any Ark addresses and try again."
                )));
            }
            if seen.insert(validated.clone()) {
                if addresses.len() >= MAX_POOL_ADDRESSES {
                    return Err(AppError::BadRequest(format!(
                        "Too many addresses in one file (maximum is {MAX_POOL_ADDRESSES}). Split the file into smaller batches."
                    )));
                }
                addresses.push(validated);
            } else {
                duplicates_skipped += 1;
            }
        }
    }

    if addresses.is_empty() {
        return Err(AppError::BadRequest(
            "No valid on-chain Bitcoin addresses were found in that CSV.".into(),
        ));
    }

    Ok(ParsedCsv {
        addresses,
        duplicates_skipped,
    })
}

fn pool_aad(batch_id: &str, position: i64) -> String {
    format!("payout_pool:{batch_id}:{position}")
}

fn decrypt_stored_address(stored: &str, batch_id: &str, position: i64) -> Result<String, AppError> {
    if !stored.starts_with(crate::secrets::PREFIX) {
        return Err(AppError::Internal(
            "payout pool row is not encrypted; refused to avoid unauthenticated address tampering"
                .into(),
        ));
    }
    crate::secrets::get().decrypt(stored, &pool_aad(batch_id, position))
}

/// Encrypt any addresses written by older EBP versions in plaintext. Runs
/// once at server startup (idempotent; encrypted rows are left untouched).
pub fn encrypt_legacy_addresses(conn: &Connection) -> Result<usize, AppError> {
    let rows: Vec<(i64, String, i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, batch_id, position, address
             FROM payout_address_pool
             WHERE address NOT LIKE 'enc:v1:%'",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    if rows.is_empty() {
        return Ok(0);
    }
    let tx = conn.unchecked_transaction()?;
    for (id, batch_id, position, address) in &rows {
        let encrypted = crate::secrets::get().encrypt(address, &pool_aad(batch_id, *position))?;
        tx.execute(
            "UPDATE payout_address_pool SET address = ?1 WHERE id = ?2",
            params![encrypted, id],
        )?;
    }
    tx.commit()?;
    Ok(rows.len())
}

fn log_audit(conn: &Connection, action: &str, detail: &str) {
    if let Ok(Some(store)) = crate::store::first(conn) {
        let _ = crate::audit::record(conn, &store.id, action, Some(detail));
    }
}

/// Promote a pending CSV batch to active once its safety delay has elapsed.
/// Re-checks every staged address against `mode` (matching `payout::promote_if_due`),
/// dropping the pending batch if any decrypted address no longer matches the
/// server network. If decryption fails (e.g. wrong/missing encryption key),
/// the batch is left pending rather than deleted so restoring the key recovers it.
pub fn promote_due(conn: &Connection, now: i64, mode: &str) -> Result<bool, AppError> {
    let pending_batch: Option<String> = conn
        .query_row(
            "SELECT batch_id FROM payout_address_pool
             WHERE state = 'pending' AND effective_at <= ?1
             ORDER BY id ASC LIMIT 1",
            params![now],
            |r| r.get(0),
        )
        .optional()?;

    let Some(batch_id) = pending_batch else {
        return Ok(false);
    };

    let staged: Vec<(i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT position, address FROM payout_address_pool
             WHERE batch_id = ?1 AND state = 'pending'
             ORDER BY position ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![&batch_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut all_valid_for_mode = true;
    for (pos, stored) in &staged {
        let addr = match decrypt_stored_address(stored, &batch_id, *pos) {
            Ok(a) => a,
            Err(err) => {
                tracing::warn!(
                    batch_id = %batch_id,
                    position = pos,
                    error = %err,
                    "payout_pool: could not decrypt due pending batch; keeping it pending"
                );
                return Ok(false);
            }
        };
        if crate::payout::Rail::of(&addr) != crate::payout::Rail::Onchain
            || crate::payout::check(&addr, mode).is_err()
        {
            all_valid_for_mode = false;
            break;
        }
    }
    if !all_valid_for_mode {
        let dropped = conn.execute(
            "DELETE FROM payout_address_pool WHERE batch_id = ?1 AND state = 'pending'",
            params![&batch_id],
        )?;
        tracing::warn!(
            batch_id = %batch_id,
            dropped,
            mode = %mode,
            "payout_pool: dropped due pending batch because at least one address no longer matches the server network"
        );
        log_audit(
            conn,
            "payout.pool_dropped",
            &format!(
                "dropped {dropped} pending on-chain sweep addresses (invalid for {mode} mode)"
            ),
        );
        let _ = crate::alerts::queue_notice(conn, "payout_dropped");
        return Ok(false);
    }

    // Replace any previous active batch with the newly promoted batch atomically.
    let promoted = {
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM payout_address_pool WHERE state = 'active'", [])?;
        let promoted = tx.execute(
            "UPDATE payout_address_pool SET state = 'active' WHERE batch_id = ?1 AND state = 'pending'",
            params![batch_id],
        )?;
        if promoted > 0 {
            let _ = crate::settings::set(&tx, crate::payout::KEY_CHANGED_AT, &now.to_string());
        }
        tx.commit()?;
        promoted
    };
    if promoted > 0 {
        log_audit(
            conn,
            "payout.pool_activated",
            &format!("{promoted} on-chain sweep addresses became active"),
        );
        let _ = crate::alerts::queue_notice(conn, "payout_changed");
    }
    Ok(promoted > 0)
}

/// Stage a validated list of on-chain addresses. Applies immediately if
/// `effective_delay == 0`, otherwise stays `pending` until `now + delay`.
pub fn stage_upload(
    conn: &Connection,
    addresses: &[String],
    configured_delay: i64,
    from_server_config: bool,
    mode: &str,
) -> Result<StageResult, AppError> {
    if from_server_config {
        return Err(AppError::Conflict(
            "Your payout address is set in the server's own configuration (EBP_SETTLEMENT_DESTINATION) and cannot be overridden by an uploaded list.".into(),
        ));
    }
    if addresses.is_empty() {
        return Err(AppError::BadRequest(
            "Upload at least one on-chain Bitcoin address.".into(),
        ));
    }

    let now = now_unix();
    promote_due(conn, now, mode)?;

    let delay = payout::effective_delay(configured_delay, mode);
    let batch_id = new_id("pool");
    let (state, effective_at, outcome) = if delay <= 0 {
        ("active", now, StageResult::Now)
    } else {
        (
            "pending",
            now + delay,
            StageResult::Pending {
                effective_at: now + delay,
            },
        )
    };

    // Pre-encrypt before starting the transaction so an encryption error never
    // leaves the previous pool deleted, and commit all rows atomically.
    let mut encrypted_rows = Vec::with_capacity(addresses.len());
    for (idx, addr) in addresses.iter().enumerate() {
        let position = idx as i64;
        let encrypted = crate::secrets::get().encrypt(addr, &pool_aad(&batch_id, position))?;
        encrypted_rows.push((position, encrypted));
    }

    {
        let tx = conn.unchecked_transaction()?;
        if state == "active" {
            tx.execute("DELETE FROM payout_address_pool", [])?;
        } else {
            tx.execute(
                "DELETE FROM payout_address_pool WHERE state = 'pending'",
                [],
            )?;
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO payout_address_pool (
                    batch_id, position, address, state, effective_at, used_at, settlement_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6)",
            )?;
            for (position, encrypted) in &encrypted_rows {
                stmt.execute(params![
                    batch_id,
                    position,
                    encrypted,
                    state,
                    effective_at,
                    now
                ])?;
            }
        }
        if state == "active" {
            let _ = crate::settings::set(&tx, crate::payout::KEY_CHANGED_AT, &now.to_string());
        }
        tx.commit()?;
    }

    let action = if state == "active" {
        "payout.pool_uploaded_active"
    } else {
        "payout.pool_uploaded_pending"
    };
    log_audit(
        conn,
        action,
        &format!("{} on-chain sweep addresses uploaded", addresses.len()),
    );
    if state == "active" {
        let _ = crate::alerts::queue_notice(conn, "payout_changed");
    } else {
        let _ = crate::alerts::queue_notice(conn, "payout_requested");
    }
    Ok(outcome)
}

/// Cancel any pending CSV upload before its safety delay elapses.
pub fn cancel_pending(conn: &Connection) -> Result<usize, AppError> {
    let deleted = conn.execute(
        "DELETE FROM payout_address_pool WHERE state = 'pending'",
        [],
    )?;
    if deleted > 0 {
        log_audit(
            conn,
            "payout.pool_pending_cancelled",
            &format!("cancelled pending list of {deleted} on-chain addresses"),
        );
    }
    Ok(deleted)
}

/// Remove all active and pending pooled addresses so sweeps use the single
/// saved payout address again.
pub fn clear_all(conn: &Connection) -> Result<usize, AppError> {
    let deleted = conn.execute("DELETE FROM payout_address_pool", [])?;
    if deleted > 0 {
        log_audit(
            conn,
            "payout.pool_cleared",
            "cleared on-chain sweep address list; reverting to single payout address",
        );
    }
    Ok(deleted)
}

/// Peek at the next unused active on-chain address (promoting any due pending
/// batch first). Does NOT mark it used yet.
pub fn peek_next(
    conn: &Connection,
    now: i64,
    mode: &str,
) -> Result<Option<(i64, String)>, AppError> {
    promote_due(conn, now, mode)?;
    let row: Option<(i64, String, String, i64)> = conn
        .query_row(
            "SELECT id, address, batch_id, position FROM payout_address_pool
             WHERE state = 'active' AND used_at IS NULL
             ORDER BY position ASC, id ASC
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    match row {
        Some((id, stored, batch_id, position)) => Ok(Some((
            id,
            decrypt_stored_address(&stored, &batch_id, position)?,
        ))),
        None => Ok(None),
    }
}

/// Mark a pooled address as consumed by a sweep settlement.
pub fn mark_used(
    conn: &Connection,
    pool_id: i64,
    settlement_id: &str,
    now: i64,
) -> Result<(), AppError> {
    let changed = conn.execute(
        "UPDATE payout_address_pool
         SET used_at = ?2, settlement_id = ?3
         WHERE id = ?1 AND used_at IS NULL",
        params![pool_id, now, settlement_id],
    )?;
    if changed != 1 {
        return Err(AppError::Conflict(
            "pooled payout address is no longer active or was already used".into(),
        ));
    }
    Ok(())
}

/// Release a pooled address when the sweep that reserved it failed with a
/// clear refusal (nothing was broadcast). Never called on ambiguous/unknown
/// send outcomes so an address that might have received funds is never reused.
pub fn release_unused(
    conn: &Connection,
    pool_id: i64,
    settlement_id: &str,
) -> Result<bool, AppError> {
    let changed = conn.execute(
        "UPDATE payout_address_pool
         SET used_at = NULL, settlement_id = NULL
         WHERE id = ?1 AND settlement_id = ?2",
        params![pool_id, settlement_id],
    )?;
    Ok(changed > 0)
}

/// Lightweight check for the Home status poll: promotes any due pending batch
/// and returns the earliest pending batch's `effective_at` timestamp (if any)
/// without decrypting or counting active pool addresses.
pub fn pending_effective_at(conn: &Connection, mode: &str) -> Result<Option<i64>, AppError> {
    let now = now_unix();
    promote_due(conn, now, mode)?;
    let ts: Option<i64> = conn.query_row(
        "SELECT MIN(effective_at) FROM payout_address_pool WHERE state = 'pending'",
        [],
        |r| r.get(0),
    )?;
    Ok(ts)
}

/// Snapshot of the pool for `GET /api/v1/payout`.
pub fn status(conn: &Connection, mode: &str) -> Result<PoolStatus, AppError> {
    let now = now_unix();
    promote_due(conn, now, mode)?;

    let active_total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM payout_address_pool WHERE state = 'active'",
        [],
        |r| r.get(0),
    )?;
    let active_remaining: i64 = conn.query_row(
        "SELECT COUNT(*) FROM payout_address_pool WHERE state = 'active' AND used_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let active_used = (active_total - active_remaining).max(0);
    let next_stored: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT address, batch_id, position FROM payout_address_pool
             WHERE state = 'active' AND used_at IS NULL
             ORDER BY position ASC, id ASC
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let mut active_decrypt_error = false;
    let next_address = match next_stored {
        Some((stored, batch_id, position)) => {
            match decrypt_stored_address(&stored, &batch_id, position) {
                Ok(addr) => Some(addr),
                Err(err) => {
                    active_decrypt_error = true;
                    tracing::warn!(
                        error = %err,
                        "payout_pool: could not decrypt next address; returning none so settings remains usable for clear/re-upload"
                    );
                    None
                }
            }
        }
        None => None,
    };

    let (pending_count, pending_effective_at): (i64, Option<i64>) = conn.query_row(
        "SELECT COUNT(*), MIN(effective_at) FROM payout_address_pool WHERE state = 'pending'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    // Independently check whether a due pending batch stayed pending because it
    // could not be decrypted so Settings never falsely claims the active list is
    // still usable when both lists failed to decrypt.
    let mut pending_decrypt_error = false;
    if pending_count > 0 && pending_effective_at.is_some_and(|t| t <= now) {
        let mut stmt = conn.prepare(
            "SELECT address, batch_id, position FROM payout_address_pool
             WHERE state = 'pending' AND effective_at <= ?1",
        )?;
        let due_rows = stmt
            .query_map(params![now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if due_rows
            .iter()
            .any(|(stored, batch_id, pos)| decrypt_stored_address(stored, batch_id, *pos).is_err())
        {
            pending_decrypt_error = true;
        }
    }

    let decrypt_error = active_decrypt_error || pending_decrypt_error;
    let exhausted = active_total > 0 && active_remaining == 0;
    let low = active_total > 0 && active_remaining > 0 && active_remaining <= LOW_THRESHOLD;

    Ok(PoolStatus {
        active_total,
        active_remaining,
        active_used,
        next_address,
        low,
        exhausted,
        pending_count,
        pending_effective_at,
        low_threshold: LOW_THRESHOLD,
        decrypt_error,
        active_decrypt_error,
        pending_decrypt_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    // Valid signet / testnet BIP-173 bech32 addresses (public test vectors).
    const TB1_A: &str = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    const TB1_B: &str = "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7";
    // Valid mainnet BIP-173 bech32 address (public test vector).
    const BC1_A: &str = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4";

    #[test]
    fn parses_comma_separated_newline_and_sparrow_csv_formats() {
        // Comma-separated with duplicates and whitespace.
        let p = parse_csv_addresses(&format!(" {TB1_A} , {TB1_B}, {TB1_A}\n"), "test").unwrap();
        assert_eq!(p.addresses, vec![TB1_A, TB1_B]);
        assert_eq!(p.duplicates_skipped, 1);

        // Sparrow-style multi-column CSV with BOM and quotes.
        let sparrow =
            format!("\u{feff}Index,Address,Label\r\n0,\"{TB1_A}\",first\r\n1,{TB1_B},second\r\n");
        let p2 = parse_csv_addresses(&sparrow, "test").unwrap();
        assert_eq!(p2.addresses, vec![TB1_A, TB1_B]);
        assert_eq!(p2.duplicates_skipped, 0);
    }

    #[test]
    fn rejects_wrong_network_invalid_checksum_and_empty_csv() {
        // Mainnet address on test server must be refused.
        assert!(parse_csv_addresses(BC1_A, "test").is_err());
        // Test address on live server must be refused.
        assert!(parse_csv_addresses(TB1_A, "live").is_err());
        // Typo / bad checksum must be refused with line number.
        let err = parse_csv_addresses(
            &format!("{TB1_A}\ntb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsy"),
            "test",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Line 2"), "{err}");
        // Empty file refused.
        assert!(parse_csv_addresses("   \n  ", "test").is_err());
    }

    #[test]
    fn stage_promote_consume_and_exhaust_lifecycle() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = Db::open(":memory:").unwrap();

            // Live mode enforces safety delay (pending).
            let res = db
                .call(|c| stage_upload(c, &[BC1_A.to_string()], 0, false, "live"))
                .await
                .unwrap();
            let eff = match res {
                StageResult::Pending { effective_at } => effective_at,
                StageResult::Now => panic!("live mode must enforce safety delay"),
            };

            // Not active yet before effective_at.
            assert!(db
                .call(|c| peek_next(c, now_unix(), "live"))
                .await
                .unwrap()
                .is_none());
            let st = db.call(|c| status(c, "live")).await.unwrap();
            assert_eq!(st.pending_count, 1);
            assert_eq!(st.active_total, 0);

            // Cancel pending works.
            let cancelled = db.call(|c| cancel_pending(c)).await.unwrap();
            assert_eq!(cancelled, 1);
            assert_eq!(
                db.call(|c| status(c, "live")).await.unwrap().pending_count,
                0
            );

            // Re-stage on test mode with 0 delay -> active immediately.
            let res2 = db
                .call(|c| {
                    stage_upload(c, &[TB1_A.to_string(), TB1_B.to_string()], 0, false, "test")
                })
                .await
                .unwrap();
            assert_eq!(res2, StageResult::Now);
            assert!(eff > 0);

            let (id1, addr1) = db
                .call(|c| peek_next(c, now_unix(), "test"))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(addr1, TB1_A);

            // Mark first used -> second becomes next.
            db.call(move |c| mark_used(c, id1, "stl_1", now_unix()))
                .await
                .unwrap();
            let (id2, addr2) = db
                .call(|c| peek_next(c, now_unix(), "test"))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(addr2, TB1_B);

            // Mark second used -> exhausted, peek_next returns None (falls back to single address).
            db.call(move |c| mark_used(c, id2, "stl_2", now_unix()))
                .await
                .unwrap();
            assert!(db
                .call(|c| peek_next(c, now_unix(), "test"))
                .await
                .unwrap()
                .is_none());

            let st = db.call(|c| status(c, "test")).await.unwrap();
            assert_eq!(st.active_total, 2);
            assert_eq!(st.active_remaining, 0);
            assert_eq!(st.active_used, 2);
            assert!(st.exhausted);
            assert!(!st.low);

            // A pending test-network batch must be dropped (not activated) if the
            // server is now on live mode when the delay elapses.
            let res3 = db
                .call(|c| stage_upload(c, &[TB1_A.to_string()], 60, false, "test"))
                .await
                .unwrap();
            let due = match res3 {
                StageResult::Pending { effective_at } => effective_at,
                StageResult::Now => panic!("expected pending batch"),
            };
            assert!(!db
                .call(move |c| promote_due(c, due + 1, "live"))
                .await
                .unwrap());
            let st = db.call(|c| status(c, "live")).await.unwrap();
            assert_eq!(st.pending_count, 0);
        });
    }

    #[test]
    fn addresses_are_encrypted_at_rest_and_legacy_rows_migrate() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../migrations/0021_payout_address_pool.sql"))
            .unwrap();

        // A new upload stores ciphertext, not the address.
        stage_upload(&conn, &[TB1_A.to_string()], 0, false, "test").unwrap();
        let stored: String = conn
            .query_row("SELECT address FROM payout_address_pool", [], |r| r.get(0))
            .unwrap();
        assert!(stored.starts_with(crate::secrets::PREFIX), "{stored}");
        assert!(!stored.contains(TB1_A));
        assert_eq!(
            peek_next(&conn, now_unix(), "test").unwrap().unwrap().1,
            TB1_A.to_string()
        );

        // A row written by the old plaintext version is migrated once and still works.
        conn.execute("DELETE FROM payout_address_pool", []).unwrap();
        conn.execute(
            "INSERT INTO payout_address_pool
                (batch_id, position, address, state, effective_at, used_at, settlement_id, created_at)
             VALUES ('old', 0, ?1, 'active', 0, NULL, NULL, 0)",
            params![TB1_B],
        )
        .unwrap();
        assert_eq!(encrypt_legacy_addresses(&conn).unwrap(), 1);
        let stored: String = conn
            .query_row("SELECT address FROM payout_address_pool", [], |r| r.get(0))
            .unwrap();
        assert!(stored.starts_with(crate::secrets::PREFIX), "{stored}");
        assert_eq!(encrypt_legacy_addresses(&conn).unwrap(), 0, "idempotent");
        assert_eq!(
            peek_next(&conn, now_unix(), "test").unwrap().unwrap().1,
            TB1_B.to_string()
        );
        assert_eq!(
            status(&conn, "test").unwrap().next_address.as_deref(),
            Some(TB1_B)
        );

        // A corrupted or wrong-key ciphertext must fail closed in peek_next
        // (never sweep to a bad row) while status() still succeeds with
        // next_address = None so the owner can clear or re-upload in Settings.
        conn.execute(
            "UPDATE payout_address_pool SET address = 'enc:v1:deadbeef'",
            [],
        )
        .unwrap();
        assert!(peek_next(&conn, now_unix(), "test").is_err());
        let st = status(&conn, "test").unwrap();
        assert_eq!(st.active_remaining, 1);
        assert_eq!(st.next_address, None);
        assert!(st.decrypt_error);
        assert!(st.active_decrypt_error);
        assert!(!st.pending_decrypt_error);

        // An unencrypted plaintext row written directly to SQLite must be
        // rejected at runtime (fail closed against DB tampering).
        conn.execute(
            "UPDATE payout_address_pool SET address = ?1",
            params![TB1_A],
        )
        .unwrap();
        assert!(peek_next(&conn, now_unix(), "test").is_err());

        // A due pending batch that cannot be decrypted must stay pending
        // (never deleted) so restoring the key recovers it.
        conn.execute("DELETE FROM payout_address_pool", []).unwrap();
        conn.execute(
            "INSERT INTO payout_address_pool
                (batch_id, position, address, state, effective_at, used_at, settlement_id, created_at)
             VALUES ('pend_bad', 0, 'enc:v1:deadbeef', 'pending', 0, NULL, NULL, 0)",
            [],
        )
        .unwrap();
        assert!(!promote_due(&conn, now_unix(), "test").unwrap());
        let st = status(&conn, "test").unwrap();
        assert_eq!(st.pending_count, 1);
        assert!(
            st.decrypt_error,
            "due pending batch with decrypt error must surface decrypt_error in Settings"
        );
        assert!(!st.active_decrypt_error);
        assert!(st.pending_decrypt_error);

        // When BOTH an active list and a due pending list fail to decrypt,
        // both flags must be true so Settings never falsely claims the active
        // list is still usable.
        conn.execute(
            "INSERT INTO payout_address_pool
                (batch_id, position, address, state, effective_at, used_at, settlement_id, created_at)
             VALUES ('act_bad', 0, 'enc:v1:deadbeef', 'active', 0, NULL, NULL, 0)",
            [],
        )
        .unwrap();
        let st = status(&conn, "test").unwrap();
        assert!(st.decrypt_error);
        assert!(st.active_decrypt_error);
        assert!(st.pending_decrypt_error);
    }

    #[test]
    fn fuzz_parse_csv_addresses_never_panics_and_only_yields_unique_valid_onchain_addresses() {
        const SEEDS: &[&str] = &[
            "Index,Address,Label\r\n0,\"tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx\",a\r\n1,tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7,b\r\n",
            "\u{feff}bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4,bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4\n",
            "Address\n\"tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx\"\n",
            "\"\"\"\",,,,\r\n\n",
        ];

        for case in 0..crate::fuzz::cases(4_000) {
            let mut rng = crate::fuzz::Rng::for_case(0xC570, case);
            let raw = match rng.below(3) {
                0 => {
                    let seed = SEEDS[rng.below(SEEDS.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(seed.as_bytes())).into_owned()
                }
                1 => {
                    let bytes = rng.bytes(256);
                    String::from_utf8_lossy(&bytes).into_owned()
                }
                _ => {
                    // Mix valid addresses with random separators, quotes, and headers.
                    let mut s = String::new();
                    if rng.below(2) == 0 {
                        s.push('\u{feff}');
                    }
                    let count = 1 + rng.below(8);
                    for _ in 0..count {
                        let tok = match rng.below(5) {
                            0 => TB1_A,
                            1 => TB1_B,
                            2 => BC1_A,
                            3 => "Address",
                            _ => "\"\"",
                        };
                        s.push_str(tok);
                        s.push(match rng.below(4) {
                            0 => ',',
                            1 => '\n',
                            2 => ' ',
                            _ => '"',
                        });
                    }
                    s
                }
            };

            for mode in ["live", "test"] {
                if let Ok(parsed) = parse_csv_addresses(&raw, mode) {
                    assert!(
                        !parsed.addresses.is_empty()
                            && parsed.addresses.len() <= MAX_POOL_ADDRESSES,
                        "case {case} ({mode}): bad len {}",
                        parsed.addresses.len()
                    );
                    let mut seen = HashSet::new();
                    for addr in &parsed.addresses {
                        assert!(
                            seen.insert(addr.as_str()),
                            "case {case} ({mode}): duplicate {addr}"
                        );
                        assert_eq!(
                            payout::check(addr, mode),
                            Ok(addr.clone()),
                            "case {case} ({mode}): unstable {addr}"
                        );
                        assert_eq!(
                            Rail::of(addr),
                            Rail::Onchain,
                            "case {case} ({mode}): non-onchain {addr}"
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn release_unused_returns_address_and_uploads_queue_alerts() {
        let db = Db::open(":memory:").unwrap();
        let before = now_unix();
        let due = db
            .call(|conn| {
                let res = stage_upload(
                    conn,
                    &[TB1_A.to_string(), TB1_B.to_string()],
                    3600,
                    false,
                    "test",
                )?;
                let due = match res {
                    StageResult::Pending { effective_at } => effective_at,
                    StageResult::Now => panic!("expected delayed staging"),
                };
                let notices = crate::settings::get(conn, "alert_notices")?.unwrap_or_default();
                assert!(
                    notices.split(',').any(|n| n == "payout_requested"),
                    "notices={notices}"
                );
                Ok(due)
            })
            .await
            .unwrap();
        let after = now_unix();
        assert!(
            (before + 3600..=after + 3600).contains(&due),
            "expected effective_at near now + 3600, got {due} (now in {before}..={after})"
        );

        db.call(move |conn| {
            assert!(promote_due(conn, due + 1, "test")?);
            let notices = crate::settings::get(conn, "alert_notices")?.unwrap_or_default();
            assert!(
                notices.split(',').any(|n| n == "payout_changed"),
                "notices={notices}"
            );
            assert!(crate::settings::get(conn, crate::payout::KEY_CHANGED_AT)?.is_some());

            let (row_id, addr) = peek_next(conn, due + 2, "test")?.unwrap();
            assert_eq!(addr, TB1_A);
            mark_used(conn, row_id, "set_1", due + 2)?;
            // Second mark_used on an already-used row must fail closed with Conflict.
            assert!(matches!(
                mark_used(conn, row_id, "set_2", due + 2),
                Err(AppError::Conflict(_))
            ));
            // Wrong settlement_id must not release it.
            assert!(!release_unused(conn, row_id, "set_other")?);
            // Matching settlement_id releases it so the next sweep reuses the fresh address.
            assert!(release_unused(conn, row_id, "set_1")?);
            let (again_id, again_addr) = peek_next(conn, due + 3, "test")?.unwrap();
            assert_eq!(again_id, row_id);
            assert_eq!(again_addr, TB1_A);
            // Clearing the pool between peek_next and mark_used must fail closed
            // so settlement aborts before broadcasting to a retired address.
            clear_all(conn)?;
            assert!(matches!(
                mark_used(conn, again_id, "set_3", due + 4),
                Err(AppError::Conflict(_))
            ));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn split_csv_row_and_csv_bounds_handle_quotes_headers_and_exact_caps() {
        assert_eq!(MAX_CSV_BYTES, 524_288);

        // Quoted commas, escaped double quotes, leading whitespace, and empty cells.
        assert_eq!(
            split_csv_row(r#"0,"a,b","say ""hi""",plain"#),
            vec!["0", "a,b", "say \"hi\"", "plain"]
        );
        assert_eq!(split_csv_row(r#"  "a,b" ,  ""  , "#), vec!["a,b", "", ""]);
        // Quote appearing after non-whitespace is literal and does not suppress the next comma.
        assert_eq!(split_csv_row(r#"a"b,c"#), vec!["a\"b", "c"]);

        // Single-column header is skipped without restricting later rows to 1 column.
        let single_header_multi = format!("Address\n{TB1_A},{TB1_B}\n");
        assert_eq!(
            parse_csv_addresses(&single_header_multi, "test")
                .unwrap()
                .addresses,
            vec![TB1_A, TB1_B]
        );
        // Single-column without header keeps row 0.
        let no_header = format!("{TB1_A}\n{TB1_B}\n");
        assert_eq!(
            parse_csv_addresses(&no_header, "test").unwrap().addresses,
            vec![TB1_A, TB1_B]
        );

        // Exact MAX_CSV_BYTES is accepted; +1 and +2 bytes are rejected.
        let exact = format!("{TB1_A}{}", " ".repeat(MAX_CSV_BYTES - TB1_A.len()));
        assert_eq!(exact.len(), MAX_CSV_BYTES);
        assert_eq!(
            parse_csv_addresses(&exact, "test").unwrap().addresses,
            vec![TB1_A]
        );
        assert!(parse_csv_addresses(&format!("{exact} "), "test").is_err());
        assert!(parse_csv_addresses(&format!("{exact}  "), "test").is_err());
    }
}
