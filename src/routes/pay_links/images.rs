use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, RwLock};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header::X_CONTENT_TYPE_OPTIONS, HeaderMap, HeaderName, HeaderValue};
use axum::response::Response;
use axum::Json;

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::pay_links::{self, PayLink};
use crate::routes::page_assets::{CachedImage, IMMUTABLE_CACHE};
use crate::routes::AppState;
use crate::util::now_unix;

use super::*;

/// Bounded in-memory cache cap for `GET /pay/{slug}/image`: at most 64 items
/// AND at most 8 MiB total bytes so item photos stay lean on 1 GB RAM VPSs.
const MAX_CACHED_IMAGES: usize = 64;
pub(super) const MAX_CACHED_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const FALLBACK_IMAGE_CACHE: &str = "public, max-age=3600";
const ADMIN_IMMUTABLE_IMAGE_CACHE: &str = "private, max-age=31536000, immutable";
const ADMIN_FALLBACK_IMAGE_CACHE: &str = "private, max-age=3600";

/// Decoded Pay Page item photo cached in memory so `/pay/{slug}/image` serves
/// repeat storefront visitors without acquiring the SQLite mutex or re-hashing.
pub type CachedPayLinkImage = CachedImage;

pub(super) enum ImageCacheLookup {
    Hit(Arc<CachedPayLinkImage>),
    NotFound,
    Miss(u64),
}

#[derive(Default)]
struct PayLinkImageCacheInner {
    generation: u64,
    enabled: Option<bool>,
    /// Bounded set (≤ 50 × 5 = 250 entries) of active `(slug, slot)` photo pairs.
    /// Allows arbitrary 404 slug/slot probes to be rejected without hitting SQLite
    /// and without storing attacker-supplied strings in memory.
    active_photo_slots: Option<HashSet<(String, u8)>>,
    entries: HashMap<(String, u8), Arc<CachedPayLinkImage>>,
    order: VecDeque<(String, u8)>,
    total_bytes: usize,
}

/// Per-`AppState` bounded cache for active Pay Page item photos (cover + gallery).
/// Tracks the global enabled flag and the bounded set of active `(slug, slot)`
/// entries (≤ 250) so disabled/missing probes never touch SQLite and never
/// evict real catalog photos.
#[derive(Clone, Default)]
pub struct PayLinkImageCache {
    inner: Arc<RwLock<PayLinkImageCacheInner>>,
}

impl PayLinkImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn lookup(&self, slug: &str, slot: u8) -> ImageCacheLookup {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if guard.enabled == Some(false) {
            return ImageCacheLookup::NotFound;
        }
        let key = (slug.to_string(), slot);
        if guard.enabled == Some(true) {
            if let Some(img) = guard.entries.get(&key) {
                return ImageCacheLookup::Hit(img.clone());
            }
            if guard
                .active_photo_slots
                .as_ref()
                .is_some_and(|set| !set.contains(&key))
            {
                return ImageCacheLookup::NotFound;
            }
        }
        ImageCacheLookup::Miss(guard.generation)
    }

    pub(super) fn populate_disabled_if_unchanged(&self, generation: u64) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if guard.generation == generation {
            guard.enabled = Some(false);
            guard.active_photo_slots = None;
            guard.entries.clear();
            guard.order.clear();
            guard.total_bytes = 0;
        }
    }

    pub(super) fn populate_if_unchanged(
        &self,
        generation: u64,
        active_slots: HashSet<(String, u8)>,
        loaded: Option<((String, u8), Arc<CachedPayLinkImage>)>,
    ) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if guard.generation != generation {
            return;
        }
        guard.enabled = Some(true);
        guard.active_photo_slots = Some(active_slots);
        if let Some((key, img)) = loaded {
            let new_len = img.bytes.len();
            if let Some(prev) = guard.entries.remove(&key) {
                guard.total_bytes = guard.total_bytes.saturating_sub(prev.bytes.len());
                guard.order.retain(|k| k != &key);
            }
            while !guard.entries.is_empty()
                && (guard.entries.len() >= MAX_CACHED_IMAGES
                    || guard.total_bytes.saturating_add(new_len) > MAX_CACHED_IMAGE_BYTES)
            {
                if let Some(evicted) = guard.order.pop_front() {
                    if let Some(old) = guard.entries.remove(&evicted) {
                        guard.total_bytes = guard.total_bytes.saturating_sub(old.bytes.len());
                    }
                } else {
                    break;
                }
            }
            guard.order.push_back(key.clone());
            guard.total_bytes = guard.total_bytes.saturating_add(new_len);
            guard.entries.insert(key, img);
        }
    }

    /// Clear all cached photos and metadata and bump the generation counter so
    /// any in-flight cold read cannot repopulate stale bytes after a mutation.
    pub fn invalidate_all(&self) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.generation = guard.generation.wrapping_add(1);
        guard.enabled = None;
        guard.active_photo_slots = None;
        guard.entries.clear();
        guard.order.clear();
        guard.total_bytes = 0;
    }
}

/// `GET /pay/{slug}/image` — serve the sanitized PNG/JPEG/WebP item photo for
/// an active public Pay Page (`?n=0..4`, defaulting to cover slot `0`; 404 when
/// Pay Pages are disabled, the link is paused/missing, or the slot is empty).
pub async fn public_link_image(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<ImageQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let slot = q.n.unwrap_or(0);
    if usize::from(slot) >= pay_links::MAX_PHOTOS_PER_LINK {
        return Ok(not_found_no_store());
    }
    let Ok(clean_slug) = pay_links::validate_slug(&slug) else {
        return Ok(not_found_no_store());
    };
    let cached = match state.pay_link_image_cache.lookup(&clean_slug, slot) {
        ImageCacheLookup::Hit(img) => img,
        ImageCacheLookup::NotFound => return Ok(not_found_no_store()),
        ImageCacheLookup::Miss(generation) => {
            let slug_for_db = clean_slug.clone();
            let loaded = state
                .db
                .call(move |conn| {
                    if !pay_links::is_enabled(conn)? {
                        return Ok(None);
                    }
                    let active_slots = pay_links::list_active_photo_slots(conn)?;
                    let img = if active_slots.contains(&(slug_for_db.clone(), slot)) {
                        pay_links::get_image_by_slug_slot(conn, &slug_for_db, slot)?
                    } else {
                        None
                    };
                    Ok(Some((active_slots, img)))
                })
                .await?;
            let Some((active_slots, img_opt)) = loaded else {
                state
                    .pay_link_image_cache
                    .populate_disabled_if_unchanged(generation);
                return Ok(not_found_no_store());
            };
            let cached_opt =
                img_opt.map(|img| Arc::new(CachedPayLinkImage::new(img.mime, img.bytes)));
            state.pay_link_image_cache.populate_if_unchanged(
                generation,
                active_slots,
                cached_opt.clone().map(|img| ((clean_slug, slot), img)),
            );
            let Some(img) = cached_opt else {
                return Ok(not_found_no_store());
            };
            img
        }
    };

    Ok(cached.respond(
        &headers,
        q.v.as_deref(),
        IMMUTABLE_CACHE,
        FALLBACK_IMAGE_CACHE,
    ))
}

/// `GET /api/v1/admin/pay-links/{id}/image` — serve a Pay Page's sanitized
/// item photo (`?n=0..4`, defaulting to cover slot `0`) to the signed-in owner
/// dashboard (including paused Pay Pages or while public Pay Pages are turned off).
pub async fn admin_get_image(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Query(q): Query<ImageQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let slot = q.n.unwrap_or(0);
    if usize::from(slot) >= pay_links::MAX_PHOTOS_PER_LINK {
        return Ok(not_found_no_store());
    }
    let store_id = auth.store.id.clone();
    let Some(img) = state
        .db
        .call(move |conn| pay_links::get_image_by_id_slot(conn, &store_id, &id, slot))
        .await?
    else {
        return Ok(not_found_no_store());
    };
    let cached = CachedPayLinkImage::new(img.mime, img.bytes);
    let mut resp = cached.respond(
        &headers,
        q.v.as_deref(),
        ADMIN_IMMUTABLE_IMAGE_CACHE,
        ADMIN_FALLBACK_IMAGE_CACHE,
    );
    let hdrs = resp.headers_mut();
    hdrs.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    hdrs.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    Ok(resp)
}

/// `POST /api/v1/admin/pay-links/{id}/image` — upload or replace a Pay Page item
/// photo (sanitized PNG, JPEG, or WebP, max 250 KB).
/// Defaults to cover slot `0`; pass `?mode=append` to add up to 5 photos or
/// `?slot=0..4` to target a specific slot.
pub async fn admin_set_image(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Query(q): Query<ImageUploadQuery>,
    body: Bytes,
) -> Result<Json<PayLink>, AppError> {
    let target = match q.mode.as_deref().map(str::trim) {
        Some("append") => pay_links::ImageSlotTarget::Append,
        Some("") | None => {
            let slot = q.slot.unwrap_or(0);
            if usize::from(slot) >= pay_links::MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "Photo slot must be between 0 and {}.",
                    pay_links::MAX_PHOTOS_PER_LINK - 1
                )));
            }
            pay_links::ImageSlotTarget::Slot(slot)
        }
        Some(_) => {
            return Err(AppError::BadRequest("Invalid image upload mode.".into()));
        }
    };
    let image = pay_links::sanitize_item_image(&body)?;
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let img_cache = state.pay_link_image_cache.clone();
    let updated = state
        .db
        .call(move |conn| {
            let link =
                pay_links::store_sanitized_image_slot(conn, &store_id, &id, target, &image, now)?;
            if link.is_some() {
                img_cache.invalidate_all();
            }
            Ok(link)
        })
        .await?;
    let Some(link) = updated else {
        return Err(AppError::NotFound);
    };
    Ok(Json(link))
}

/// `DELETE /api/v1/admin/pay-links/{id}/image` — remove a Pay Page photo slot
/// (`?slot=0..4`, defaulting to `0` and compacting remaining photos) or all
/// photos (`?slot=all`).
pub async fn admin_delete_image(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Query(q): Query<ImageDeleteQuery>,
) -> Result<Json<PayLink>, AppError> {
    let target = match q.slot.as_deref().map(str::trim) {
        None | Some("") => pay_links::ImageDeleteTarget::Slot(0),
        Some("all") => pay_links::ImageDeleteTarget::All,
        Some(s) => {
            let slot: u8 = s.parse().map_err(|_| {
                AppError::BadRequest(format!(
                    "Photo slot must be 'all' or 0..={}.",
                    pay_links::MAX_PHOTOS_PER_LINK - 1
                ))
            })?;
            if usize::from(slot) >= pay_links::MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "Photo slot must be 'all' or 0..={}.",
                    pay_links::MAX_PHOTOS_PER_LINK - 1
                )));
            }
            pay_links::ImageDeleteTarget::Slot(slot)
        }
    };
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let img_cache = state.pay_link_image_cache.clone();
    let updated = state
        .db
        .call(move |conn| {
            let link = pay_links::delete_image_slot(conn, &store_id, &id, target, now)?;
            if link.is_some() {
                img_cache.invalidate_all();
            }
            Ok(link)
        })
        .await?;
    let Some(link) = updated else {
        return Err(AppError::NotFound);
    };
    Ok(Json(link))
}

/// `POST /api/v1/admin/pay-links/{id}/images/reorder` — atomically reorder
/// uploaded photos (`order` is a permutation of `0..N`, `order[0]` becomes cover).
pub async fn admin_reorder_images(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<ReorderImagesRequest>,
) -> Result<Json<PayLink>, AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let img_cache = state.pay_link_image_cache.clone();
    let order = req.order;
    let updated = state
        .db
        .call(move |conn| {
            let link = pay_links::reorder_images(conn, &store_id, &id, &order, now)?;
            if link.is_some() {
                img_cache.invalidate_all();
            }
            Ok(link)
        })
        .await?;
    let Some(link) = updated else {
        return Err(AppError::NotFound);
    };
    Ok(Json(link))
}
