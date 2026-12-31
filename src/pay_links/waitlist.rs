use rusqlite::{params, Connection};
use zeroize::Zeroize;

use crate::error::AppError;
use crate::util::new_id;

use super::*;

fn waitlist_aad(store_id: &str, link_id: &str) -> String {
    format!("waitlist:{store_id}:{link_id}")
}

fn waitlist_contact_hash(link_id: &str, contact: &BuyerContact) -> String {
    let email = contact
        .email
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let handle = contact
        .handle
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let mut normalized = format!("e:{email}|h:{handle}");
    let domain = format!("waitlist-dedup:v1:{link_id}");
    let digest = crate::secrets::get().keyed_hmac_hex(&domain, &normalized);
    normalized.zeroize();
    digest
}

fn decrypt_waitlist_contact(store_id: &str, link_id: &str, enc: &str) -> Option<BuyerContact> {
    let aad = waitlist_aad(store_id, link_id);
    let mut plaintext = match crate::secrets::get().decrypt(enc, &aad) {
        Ok(pt) => pt,
        Err(_) => {
            tracing::warn!(
                link_id = %link_id,
                "could not decrypt stored waitlist contact; omitting it"
            );
            return None;
        }
    };
    let parsed = serde_json::from_str::<BuyerContact>(&plaintext).ok();
    plaintext.zeroize();
    parsed.filter(|c| c.email.is_some() || c.handle.is_some())
}

/// Add a validated buyer contact to a Pay Page's waitlist (encrypted at rest via
/// `SecretBox` with AAD bound to `(store_id, link_id)` and deduplicated via a
/// keyed HMAC-SHA256 digest). Enforces per-link (`MAX_WAITLIST_PER_LINK`) and
/// global (`MAX_WAITLIST_TOTAL`) caps so waitlists stay lean on a 1 GB VPS.
pub fn add_waitlist_entry(
    conn: &Connection,
    store_id: &str,
    link_id: &str,
    contact: &BuyerContact,
    now: i64,
) -> Result<WaitlistJoinOutcome, AppError> {
    if contact.email.is_none() && contact.handle.is_none() {
        return Err(AppError::BadRequest(
            "Enter an email address or an X / Nostr handle to join the waitlist.".into(),
        ));
    }
    let contact_hash = waitlist_contact_hash(link_id, contact);
    let tx = conn.unchecked_transaction()?;
    let exists: i64 = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pay_link_waitlist WHERE link_id = ?1 AND contact_hash = ?2)",
        params![link_id, &contact_hash],
        |r| r.get(0),
    )?;
    if exists != 0 {
        tx.commit()?;
        return Ok(WaitlistJoinOutcome::AlreadyJoined);
    }
    let per_link: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pay_link_waitlist WHERE link_id = ?1",
        params![link_id],
        |r| r.get(0),
    )?;
    if per_link >= MAX_WAITLIST_PER_LINK {
        return Ok(WaitlistJoinOutcome::Full);
    }
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM pay_link_waitlist", [], |r| r.get(0))?;
    if total >= MAX_WAITLIST_TOTAL {
        return Ok(WaitlistJoinOutcome::Full);
    }
    let mut json = serde_json::to_string(contact)
        .map_err(|e| AppError::Internal(format!("encode waitlist contact: {e}")))?;
    let aad = waitlist_aad(store_id, link_id);
    let enc_res = crate::secrets::get().encrypt(&json, &aad);
    json.zeroize();
    let enc = enc_res?;
    let id = new_id("wl");
    tx.execute(
        "INSERT INTO pay_link_waitlist (id, store_id, link_id, contact_hash, contact_enc, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, store_id, link_id, contact_hash, enc, now],
    )?;
    tx.commit()?;
    Ok(WaitlistJoinOutcome::Added)
}

/// Current waitlist row counts `(for_this_link, server_total)` used to drive
/// waitlist PoW pressure independently of open invoice counts.
pub fn count_waitlist_counts(
    conn: &Connection,
    link_id: Option<&str>,
) -> Result<(i64, i64), AppError> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM pay_link_waitlist", [], |r| r.get(0))?;
    let per_link: i64 = match link_id {
        Some(id) => conn.query_row(
            "SELECT COUNT(*) FROM pay_link_waitlist WHERE link_id = ?1",
            params![id],
            |r| r.get(0),
        )?,
        None => 0,
    };
    Ok((per_link, total))
}

/// Atomic outcome of `POST /pay/{slug}/waitlist` re-checking enabled, paused,
/// link existence, active state, `allow_waitlist`, and availability inside one
/// SQLite transaction so concurrent deletion or state change never 500s.
#[derive(Debug, Clone)]
pub enum WaitlistSubmitOutcome {
    Joined(WaitlistJoinOutcome, String),
    Disabled,
    Paused,
    NotFound,
    NotOpen(Box<PayLink>),
}

pub fn try_join_waitlist_tx(
    conn: &Connection,
    slug: &str,
    contact: &BuyerContact,
    now: i64,
) -> Result<WaitlistSubmitOutcome, AppError> {
    if contact.email.is_none() && contact.handle.is_none() {
        return Err(AppError::BadRequest(
            "Enter an email address or an X / Nostr handle to join the waitlist.".into(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    if !is_enabled(&tx)? {
        return Ok(WaitlistSubmitOutcome::Disabled);
    }
    if crate::shopkey::is_paused(&tx)? {
        return Ok(WaitlistSubmitOutcome::Paused);
    }
    let Some(link) = get_by_slug(&tx, slug)? else {
        return Ok(WaitlistSubmitOutcome::NotFound);
    };
    if !link.active {
        return Ok(WaitlistSubmitOutcome::NotFound);
    }
    let avail = availability(&link, now);
    if !link.allow_waitlist
        || !matches!(
            avail,
            LinkAvailability::Scheduled { .. } | LinkAvailability::SoldOut
        )
    {
        return Ok(WaitlistSubmitOutcome::NotOpen(Box::new(link)));
    }
    let contact_hash = waitlist_contact_hash(&link.id, contact);
    let exists: i64 = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pay_link_waitlist WHERE link_id = ?1 AND contact_hash = ?2)",
        params![&link.id, &contact_hash],
        |r| r.get(0),
    )?;
    if exists != 0 {
        tx.commit()?;
        return Ok(WaitlistSubmitOutcome::Joined(
            WaitlistJoinOutcome::AlreadyJoined,
            link.slug,
        ));
    }
    let per_link: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pay_link_waitlist WHERE link_id = ?1",
        params![&link.id],
        |r| r.get(0),
    )?;
    if per_link >= MAX_WAITLIST_PER_LINK {
        return Ok(WaitlistSubmitOutcome::Joined(
            WaitlistJoinOutcome::Full,
            link.slug,
        ));
    }
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM pay_link_waitlist", [], |r| r.get(0))?;
    if total >= MAX_WAITLIST_TOTAL {
        return Ok(WaitlistSubmitOutcome::Joined(
            WaitlistJoinOutcome::Full,
            link.slug,
        ));
    }
    let mut json = serde_json::to_string(contact)
        .map_err(|e| AppError::Internal(format!("encode waitlist contact: {e}")))?;
    let aad = waitlist_aad(&link.store_id, &link.id);
    let enc_res = crate::secrets::get().encrypt(&json, &aad);
    json.zeroize();
    let enc = enc_res?;
    let id = new_id("wl");
    tx.execute(
        "INSERT INTO pay_link_waitlist (id, store_id, link_id, contact_hash, contact_enc, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, &link.store_id, &link.id, contact_hash, enc, now],
    )?;
    tx.commit()?;
    Ok(WaitlistSubmitOutcome::Joined(
        WaitlistJoinOutcome::Added,
        link.slug,
    ))
}

/// List decrypted waitlist entries for one Pay Page (newest first) for the owner dashboard.
pub fn list_waitlist_entries(
    conn: &Connection,
    store_id: &str,
    link_id: &str,
) -> Result<Vec<WaitlistEntry>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, contact_enc, created_at
         FROM pay_link_waitlist
         WHERE store_id = ?1 AND link_id = ?2
         ORDER BY created_at DESC, id DESC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![store_id, link_id, MAX_WAITLIST_PER_LINK], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (id, enc, created_at) = r?;
        if let Some(contact) = decrypt_waitlist_contact(store_id, link_id, &enc) {
            out.push(WaitlistEntry {
                id,
                email: contact.email,
                handle: contact.handle,
                created_at: crate::util::to_rfc3339(created_at),
            });
        }
    }
    Ok(out)
}

/// Delete all waitlist signups for one Pay Page (owner action after notifying buyers).
pub fn clear_waitlist(conn: &Connection, store_id: &str, link_id: &str) -> Result<usize, AppError> {
    let removed = conn.execute(
        "DELETE FROM pay_link_waitlist WHERE store_id = ?1 AND link_id = ?2",
        params![store_id, link_id],
    )?;
    Ok(removed)
}

/// Render waitlist signups as a UTF-8 CSV (Excel BOM + formula neutralization).
pub fn render_waitlist_csv(entries: &[WaitlistEntry]) -> String {
    use crate::routes::invoices::push_csv_cell;
    let mut out = String::from("\u{feff}signed_up_at,email,contact_handle\r\n");
    for e in entries {
        push_csv_cell(&mut out, &e.created_at);
        out.push(',');
        push_csv_cell(&mut out, e.email.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, e.handle.as_deref().unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}
