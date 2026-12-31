use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::error::AppError;

use super::*;

/// Sanitized Pay Page item photo ready for storage or public serving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayLinkImage {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub version: String,
}

/// Strictly validate and strip metadata/EXIF/polyglot trailing bytes from an
/// uploaded Pay Page item photo (PNG, JPEG, or WebP, max 250 KB).
///
/// Reuses [`crate::brand::sanitize_logo`] and [`crate::brand::logo_type`] so
/// SVG and damaged files are refused and `Content-Type` is always derived from
/// magic bytes rather than caller headers.
pub fn sanitize_item_image(bytes: &[u8]) -> Result<PayLinkImage, AppError> {
    if bytes.is_empty() {
        return Err(AppError::BadRequest("Choose a picture first.".into()));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(AppError::BadRequest(
            "That picture is too big. Use one under 250 KB (a PNG, JPEG or WebP picture).".into(),
        ));
    }
    let cleaned = crate::brand::sanitize_logo(bytes)?;
    if cleaned.is_empty() || cleaned.len() > MAX_IMAGE_BYTES {
        return Err(AppError::BadRequest(
            "That picture is too big. Use one under 250 KB (a PNG, JPEG or WebP picture).".into(),
        ));
    }
    let mime = crate::brand::logo_type(&cleaned)
        .ok_or_else(|| AppError::BadRequest("Use a PNG, JPEG or WebP picture.".into()))?;
    let digest = Sha256::digest(&cleaned);
    let version = hex::encode(&digest[..6]);
    Ok(PayLinkImage {
        mime,
        bytes: cleaned,
        version,
    })
}

/// Target slot for uploading a Pay Page item photo (`0..5`, or `Append` to next free slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSlotTarget {
    Slot(u8),
    Append,
}

/// Target for deleting Pay Page item photo(s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageDeleteTarget {
    Slot(u8),
    All,
}

#[derive(Debug, Clone)]
struct StoredPhotoBlob {
    mime: String,
    bytes: Vec<u8>,
    version: String,
}

fn load_all_link_photos(conn: &Connection, id: &str) -> Result<Vec<StoredPhotoBlob>, AppError> {
    let mut out = Vec::with_capacity(MAX_PHOTOS_PER_LINK);
    let cover: Option<(String, Vec<u8>, String)> = conn
        .query_row(
            "SELECT mime, bytes, version FROM pay_link_images WHERE link_id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((mime, bytes, version)) = cover {
        out.push(StoredPhotoBlob {
            mime,
            bytes,
            version,
        });
    }
    let mut stmt = conn.prepare(
        "SELECT mime, bytes, version
         FROM pay_link_gallery_images
         WHERE link_id = ?1
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![id], |r| {
        Ok(StoredPhotoBlob {
            mime: r.get(0)?,
            bytes: r.get(1)?,
            version: r.get(2)?,
        })
    })?;
    for row in rows {
        if out.len() >= MAX_PHOTOS_PER_LINK {
            break;
        }
        out.push(row?);
    }
    Ok(out)
}

fn rewrite_all_link_photos(
    conn: &Connection,
    id: &str,
    photos: &[StoredPhotoBlob],
) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM pay_link_images WHERE link_id = ?1",
        params![id],
    )?;
    conn.execute(
        "DELETE FROM pay_link_gallery_images WHERE link_id = ?1",
        params![id],
    )?;
    if let Some(cover) = photos.first() {
        conn.execute(
            "INSERT INTO pay_link_images (link_id, mime, bytes, version)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, &cover.mime, &cover.bytes, &cover.version],
        )?;
    }
    for (idx, photo) in photos
        .iter()
        .skip(1)
        .take(MAX_PHOTOS_PER_LINK - 1)
        .enumerate()
    {
        let pos = (idx + 1) as i64;
        conn.execute(
            "INSERT INTO pay_link_gallery_images (link_id, position, mime, bytes, version)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, pos, &photo.mime, &photo.bytes, &photo.version],
        )?;
    }
    Ok(())
}

/// Persist an already-sanitized item photo (from [`sanitize_item_image`]) into
/// slot `0..4` or append it to the next free slot (up to [`MAX_PHOTOS_PER_LINK`]).
pub fn store_sanitized_image_slot(
    conn: &Connection,
    store_id: &str,
    id: &str,
    target: ImageSlotTarget,
    image: &PayLinkImage,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    if image.bytes.is_empty()
        || image.bytes.len() > MAX_IMAGE_BYTES
        || crate::brand::logo_type(&image.bytes) != Some(image.mime)
    {
        return Err(AppError::BadRequest(
            "Use a PNG, JPEG or WebP picture under 250 KB.".into(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    if get_by_id(&tx, store_id, id)?.is_none() {
        return Ok(None);
    }
    let mut photos = load_all_link_photos(&tx, id)?;
    let new_blob = StoredPhotoBlob {
        mime: image.mime.to_string(),
        bytes: image.bytes.clone(),
        version: image.version.clone(),
    };
    match target {
        ImageSlotTarget::Append => {
            if photos.len() >= MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "You can add up to {MAX_PHOTOS_PER_LINK} photos per pay page. Remove one before adding another."
                )));
            }
            photos.push(new_blob);
        }
        ImageSlotTarget::Slot(slot) => {
            let idx = usize::from(slot);
            if idx >= MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "Photo slot must be between 0 and {}.",
                    MAX_PHOTOS_PER_LINK - 1
                )));
            }
            if idx < photos.len() {
                photos[idx] = new_blob;
            } else {
                // Keep slots densely packed (`0..N-1`) with no sparse holes.
                photos.push(new_blob);
            }
        }
    }
    rewrite_all_link_photos(&tx, id, &photos)?;
    tx.execute(
        "UPDATE pay_links SET updated_at = ?1 WHERE id = ?2 AND store_id = ?3",
        params![now, id, store_id],
    )?;
    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
}

/// Persist an already-sanitized cover photo (slot 0) for one Pay Page so callers
/// can run image parsing outside the SQLite lock.
pub fn store_sanitized_image(
    conn: &Connection,
    store_id: &str,
    id: &str,
    image: &PayLinkImage,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    store_sanitized_image_slot(conn, store_id, id, ImageSlotTarget::Slot(0), image, now)
}

/// Store or replace a sanitized cover photo (slot 0) for one Pay Page.
/// Returns `Ok(None)` when the link does not exist for this store.
pub fn set_image(
    conn: &Connection,
    store_id: &str,
    id: &str,
    bytes: &[u8],
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let image = sanitize_item_image(bytes)?;
    store_sanitized_image(conn, store_id, id, &image, now)
}

/// Remove one photo slot (compacting remaining photos so slot 0 is always the cover)
/// or remove all photos (`ImageDeleteTarget::All`) for one Pay Page.
/// Returns `Ok(None)` when the link does not exist for this store.
pub fn delete_image_slot(
    conn: &Connection,
    store_id: &str,
    id: &str,
    target: ImageDeleteTarget,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let tx = conn.unchecked_transaction()?;
    if get_by_id(&tx, store_id, id)?.is_none() {
        return Ok(None);
    }
    match target {
        ImageDeleteTarget::All => {
            rewrite_all_link_photos(&tx, id, &[])?;
        }
        ImageDeleteTarget::Slot(slot) => {
            let idx = usize::from(slot);
            if idx >= MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "Photo slot must be between 0 and {}.",
                    MAX_PHOTOS_PER_LINK - 1
                )));
            }
            let mut photos = load_all_link_photos(&tx, id)?;
            if idx < photos.len() {
                photos.remove(idx);
                rewrite_all_link_photos(&tx, id, &photos)?;
            }
        }
    }
    tx.execute(
        "UPDATE pay_links SET updated_at = ?1 WHERE id = ?2 AND store_id = ?3",
        params![now, id, store_id],
    )?;
    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
}

/// Remove the cover photo (slot 0, promoting any next gallery photo to cover)
/// for one Pay Page. Returns `Ok(None)` when the link does not exist for this store.
pub fn delete_image(
    conn: &Connection,
    store_id: &str,
    id: &str,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    delete_image_slot(conn, store_id, id, ImageDeleteTarget::Slot(0), now)
}

/// Atomically reorder existing photos on a Pay Page according to `order` (a full
/// permutation of `0..N`, where `order[0]` becomes the new cover photo).
pub fn reorder_images(
    conn: &Connection,
    store_id: &str,
    id: &str,
    order: &[usize],
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let tx = conn.unchecked_transaction()?;
    if get_by_id(&tx, store_id, id)?.is_none() {
        return Ok(None);
    }
    let photos = load_all_link_photos(&tx, id)?;
    let n = photos.len();
    if n == 0 || order.len() != n {
        return Err(AppError::BadRequest(
            "Photo order must include every uploaded photo exactly once.".into(),
        ));
    }
    let mut seen = vec![false; n];
    let mut reordered = Vec::with_capacity(n);
    for &idx in order {
        if idx >= n || seen[idx] {
            return Err(AppError::BadRequest(
                "Photo order must include every uploaded photo exactly once.".into(),
            ));
        }
        seen[idx] = true;
        reordered.push(photos[idx].clone());
    }
    rewrite_all_link_photos(&tx, id, &reordered)?;
    tx.execute(
        "UPDATE pay_links SET updated_at = ?1 WHERE id = ?2 AND store_id = ?3",
        params![now, id, store_id],
    )?;
    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
}

fn validate_loaded_image(bytes: Vec<u8>, version: String) -> Option<PayLinkImage> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mime = crate::brand::logo_type(&bytes)?;
    Some(PayLinkImage {
        mime,
        bytes,
        version,
    })
}

/// Load a public Pay Page's photo for `slot` (`0` = cover, `1..=4` = gallery) by slug
/// (active links only). Re-verifies magic-byte MIME on read.
pub fn get_image_by_slug_slot(
    conn: &Connection,
    slug: &str,
    slot: u8,
) -> Result<Option<PayLinkImage>, AppError> {
    if usize::from(slot) >= MAX_PHOTOS_PER_LINK {
        return Ok(None);
    }
    let Ok(clean) = validate_slug(slug) else {
        return Ok(None);
    };
    let row: Option<(Vec<u8>, String)> = if slot == 0 {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.slug = ?1 AND p.active = 1",
            params![clean],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_gallery_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.slug = ?1 AND p.active = 1 AND img.position = ?2",
            params![clean, i64::from(slot)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    };
    Ok(row.and_then(|(bytes, version)| validate_loaded_image(bytes, version)))
}

/// Load a public Pay Page's cover photo (slot 0) by slug (active links only).
pub fn get_image_by_slug(conn: &Connection, slug: &str) -> Result<Option<PayLinkImage>, AppError> {
    get_image_by_slug_slot(conn, slug, 0)
}

/// Load a Pay Page's photo for `slot` (`0..=4`) by store + link ID for the
/// authenticated owner dashboard (including paused Pay Pages).
pub fn get_image_by_id_slot(
    conn: &Connection,
    store_id: &str,
    id: &str,
    slot: u8,
) -> Result<Option<PayLinkImage>, AppError> {
    if usize::from(slot) >= MAX_PHOTOS_PER_LINK {
        return Ok(None);
    }
    let row: Option<(Vec<u8>, String)> = if slot == 0 {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.id = ?1 AND p.store_id = ?2",
            params![id, store_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_gallery_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.id = ?1 AND p.store_id = ?2 AND img.position = ?3",
            params![id, store_id, i64::from(slot)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    };
    Ok(row.and_then(|(bytes, version)| validate_loaded_image(bytes, version)))
}

/// Load a Pay Page's cover photo (slot 0) by store + link ID for the owner dashboard.
pub fn get_image_by_id(
    conn: &Connection,
    store_id: &str,
    id: &str,
) -> Result<Option<PayLinkImage>, AppError> {
    get_image_by_id_slot(conn, store_id, id, 0)
}

/// Return the set of active Pay Page slugs that currently have a stored cover
/// photo (bounded by `MAX_LINKS_PER_STORE` = 50).
pub fn list_active_photo_slugs(
    conn: &Connection,
) -> Result<std::collections::HashSet<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT p.slug
         FROM pay_link_images img
         JOIN pay_links p ON p.id = img.link_id
         WHERE p.active = 1",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = std::collections::HashSet::new();
    for r in rows {
        out.insert(r?);
    }
    Ok(out)
}

/// Return the bounded set of active `(slug, slot)` photo pairs (`<= 50 * 5 = 250`)
/// so the HTTP image cache answers missing/404 probes without hitting SQLite.
pub fn list_active_photo_slots(
    conn: &Connection,
) -> Result<std::collections::HashSet<(String, u8)>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT p.slug, 0
         FROM pay_link_images img
         JOIN pay_links p ON p.id = img.link_id
         WHERE p.active = 1
         UNION ALL
         SELECT p.slug, img.position
         FROM pay_link_gallery_images img
         JOIN pay_links p ON p.id = img.link_id
         WHERE p.active = 1",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut out = std::collections::HashSet::new();
    for r in rows {
        let (slug, pos) = r?;
        if let Ok(slot) = u8::try_from(pos) {
            if usize::from(slot) < MAX_PHOTOS_PER_LINK {
                out.insert((slug, slot));
            }
        }
    }
    Ok(out)
}
