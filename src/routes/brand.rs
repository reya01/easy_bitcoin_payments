//! The shop's own look on the checkout page (see `crate::brand`).
//!
//! * `GET  /brand/logo` — the logo, for the checkout page (public; 404 when there is none)
//! * `GET  /admin/brand` — what is set
//! * `POST /admin/brand/logo` — the picture's bytes as the body (PNG, JPEG or WebP, at most 500 KB)
//! * `POST /admin/brand/logo/remove` — back to no logo
//! * `POST /admin/brand/accent` — `{"accent": "#1a7f5a"}`, or `null` for the standard orange

use std::sync::{Arc, RwLock};

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::Value;

use crate::brand;
use crate::error::AppError;
use crate::routes::admin_session::require_session;
use crate::routes::page_assets::{
    etag_header, etag_matches_version, if_none_match, VersionQuery, IMMUTABLE_CACHE,
};
use crate::routes::AppState;

const FALLBACK_LOGO_CACHE: &str = "public, max-age=86400";

/// Decoded shop logo cached in memory so `GET /brand/logo` never acquires the
/// SQLite mutex, hex-decodes up to 1 MB, or SHA-256 hashes 500 KB per request
/// (including `304 Not Modified` and absent-logo `404` responses).
#[derive(Clone, Debug)]
pub struct CachedLogo {
    pub content_type: &'static str,
    pub bytes: Bytes,
    pub etag: HeaderValue,
    /// 12-char hex SHA-256 prefix emitted by `brand::logo_version` (`/brand/logo?v=<version>`).
    pub version: String,
}

impl CachedLogo {
    pub(crate) fn new(content_type: &'static str, bytes: Vec<u8>) -> Self {
        let etag = etag_header(&bytes);
        // `etag_header` is `"<24-char-hex>"` (first 12 bytes of SHA-256); its
        // first 12 hex chars (6 bytes) are identical to `brand::logo_version`.
        let version = etag
            .to_str()
            .expect("hex etag is ASCII")
            .trim_matches('"')
            .chars()
            .take(12)
            .collect();
        Self {
            content_type,
            bytes: Bytes::from(bytes),
            etag,
            version,
        }
    }

    fn matches_version(&self, version: Option<&str>) -> bool {
        let Some(v) = version.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        if v == self.version {
            return true;
        }
        let etag_str = self.etag.to_str().unwrap_or("");
        etag_matches_version(etag_str, Some(v))
    }
}

#[derive(Default)]
struct LogoCacheInner {
    generation: u64,
    /// `None` = cache cold (not yet read from SQLite);
    /// `Some(None)` = verified no logo in SQLite;
    /// `Some(Some(logo))` = cached decoded logo + ETag.
    entry: Option<Option<Arc<CachedLogo>>>,
}

/// Per-`AppState` in-memory cache for `/brand/logo` (isolated across tests).
#[derive(Clone, Default)]
pub struct LogoCache {
    inner: Arc<RwLock<LogoCacheInner>>,
}

impl LogoCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the cached entry (`Some(logo)` or `None` for verified absence),
    /// or `Err(generation)` when the cache is cold.
    fn get_cached(&self) -> Result<Option<Arc<CachedLogo>>, u64> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        match &guard.entry {
            Some(val) => Ok(val.clone()),
            None => Err(guard.generation),
        }
    }

    /// Populate the cache after a cold SQLite load, unless a concurrent write
    /// bumped `generation` in the meantime.
    fn populate_if_unchanged(&self, generation: u64, value: Option<Arc<CachedLogo>>) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if guard.generation == generation {
            guard.entry = Some(value);
        }
    }

    /// Update the cached logo after a write (`set_logo` / `remove_logo`).
    pub fn set(&self, value: Option<Arc<CachedLogo>>) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.generation = guard.generation.wrapping_add(1);
        guard.entry = Some(value);
    }

    /// Mark the cache cold so the next request reloads from SQLite.
    pub fn invalidate(&self) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.generation = guard.generation.wrapping_add(1);
        guard.entry = None;
    }
}

pub async fn logo(
    State(state): State<AppState>,
    Query(q): Query<VersionQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(cached) = (match state.logo_cache.get_cached() {
        Ok(val) => val,
        Err(generation) => {
            let loaded = state
                .db
                .call(|c| brand::logo(c))
                .await?
                .map(|(ty, bytes)| Arc::new(CachedLogo::new(ty, bytes)));
            state
                .logo_cache
                .populate_if_unchanged(generation, loaded.clone());
            loaded
        }
    }) else {
        let mut resp = AppError::NotFound.into_response();
        resp.headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(resp);
    };

    let cache_control = if cached.matches_version(q.v.as_deref()) {
        IMMUTABLE_CACHE
    } else {
        FALLBACK_LOGO_CACHE
    };
    let etag_str = cached.etag.to_str().unwrap_or("");
    if if_none_match(&headers, etag_str) {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
                (ETAG, cached.etag.clone()),
            ],
        )
            .into_response());
    }
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static(cached.content_type)),
            (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
            (ETAG, cached.etag.clone()),
        ],
        cached.bytes.clone(),
    )
        .into_response())
}

pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    Ok(Json(state.db.call(|c| brand::admin_view(c)).await?))
}

pub async fn set_logo(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let cleaned = brand::sanitize_logo(&body)?;
    let ty = brand::logo_type(&cleaned)
        .ok_or_else(|| AppError::BadRequest("Use a PNG, JPEG or WebP picture.".into()))?;
    let cached = Arc::new(CachedLogo::new(ty, cleaned));
    let hex_body = hex::encode(cached.bytes.as_ref());
    let ver = cached.version.clone();
    let logo_cache = state.logo_cache.clone();
    let view = state
        .db
        .call(move |c| {
            brand::store_sanitized_logo_hex(c, &hex_body, &ver)?;
            logo_cache.set(Some(cached));
            brand::admin_view(c)
        })
        .await?;
    Ok(Json(view))
}

pub async fn remove_logo(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let logo_cache = state.logo_cache.clone();
    let view = state
        .db
        .call(move |c| {
            brand::clear_logo(c)?;
            logo_cache.set(None);
            brand::admin_view(c)
        })
        .await?;
    Ok(Json(view))
}

#[derive(Deserialize)]
pub struct AccentRequest {
    pub accent: Option<String>,
}

pub async fn set_accent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AccentRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    Ok(Json(
        state
            .db
            .call(move |c| {
                brand::set_accent(c, req.accent.as_deref())?;
                brand::admin_view(c)
            })
            .await?,
    ))
}

#[derive(Deserialize)]
pub struct NameRequest {
    pub name: String,
}

pub async fn set_name(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<NameRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    Ok(Json(
        state
            .db
            .call(move |c| {
                brand::set_store_name(c, &req.name)?;
                brand::admin_view(c)
            })
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db::Db;
    use crate::rates::RateService;
    use crate::wallet::StubWallet;
    use crate::webhook::WebhookEmitter;
    use axum::http::header::IF_NONE_MATCH;

    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D', b'A',
        b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4,
        0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    fn test_state() -> AppState {
        AppState {
            db: Db::open(":memory:").unwrap(),
            config: Arc::new(Config::default()),
            rates: Arc::new(RateService::new()),
            wallet: Arc::new(StubWallet::new()),
            webhooks: Arc::new(WebhookEmitter::new(5)),
            pow: crate::pow::PowTracker::new(),
            logo_cache: LogoCache::new(),
            pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache::new(),
        }
    }

    #[test]
    fn cached_logo_version_matches_brand_logo_version_and_etag() {
        let cached = CachedLogo::new("image/png", PNG.to_vec());
        assert_eq!(cached.version, brand::logo_version(PNG));
        assert!(cached.matches_version(Some(&cached.version)));
        let etag_str = cached.etag.to_str().unwrap();
        let bare = etag_str.trim_matches('"');
        assert!(cached.matches_version(Some(bare)));
        assert!(cached.matches_version(Some(etag_str)));
        assert!(!cached.matches_version(None));
        assert!(!cached.matches_version(Some("")));
        assert!(!cached.matches_version(Some("stale0000000")));
    }

    #[test]
    fn logo_cache_distinguishes_cold_from_absent_and_guards_stale_population() {
        let cache = LogoCache::new();
        // Cold cache returns Err(generation).
        let gen0 = cache.get_cached().unwrap_err();

        // Populate verified absence -> Ok(None) (subsequent calls avoid DB).
        cache.populate_if_unchanged(gen0, None);
        assert!(cache.get_cached().unwrap().is_none());

        // Invalidate returns cache to cold with a bumped generation.
        cache.invalidate();
        let gen1 = cache.get_cached().unwrap_err();
        assert_ne!(gen0, gen1);

        // Concurrent write bumps generation; stale populate_if_unchanged must be ignored.
        let newer = Arc::new(CachedLogo::new("image/png", PNG.to_vec()));
        cache.set(Some(Arc::clone(&newer)));
        cache.populate_if_unchanged(gen1, None);
        let got = cache.get_cached().unwrap().unwrap();
        assert_eq!(got.bytes, newer.bytes);

        // Clearing updates cache to verified absence immediately.
        cache.set(None);
        assert!(cache.get_cached().unwrap().is_none());
    }

    #[tokio::test]
    async fn logo_route_caches_absence_hits_invalidation_and_immutable_headers() {
        let state = test_state();

        // Cold absent -> 404 with Cache-Control: no-store, and caches verified absence (`Ok(None)`).
        let absent = logo(
            State(state.clone()),
            Query(VersionQuery::default()),
            HeaderMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(absent.status(), StatusCode::NOT_FOUND);
        assert_eq!(absent.headers()[CACHE_CONTROL], "no-store");
        assert!(state.logo_cache.get_cached().unwrap().is_none());

        // Write logo to DB + invalidate cache -> next GET populates cache.
        state.db.call(|c| brand::set_logo(c, PNG)).await.unwrap();
        state.logo_cache.invalidate();

        // Unversioned GET -> 200 with fallback 1-day Cache-Control.
        let resp = logo(
            State(state.clone()),
            Query(VersionQuery::default()),
            HeaderMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[CONTENT_TYPE], "image/png");
        assert_eq!(resp.headers()[CACHE_CONTROL], FALLBACK_LOGO_CACHE);
        let etag = resp.headers()[ETAG].clone();
        assert!(state.logo_cache.get_cached().unwrap().is_some());

        // Delete DB row WITHOUT invalidating cache to prove subsequent GETs serve from memory.
        state.db.call(|c| brand::clear_logo(c)).await.unwrap();

        // Matching ?v=<version> -> 200 with 1-year immutable Cache-Control.
        let ver = brand::logo_version(PNG);
        let imm = logo(
            State(state.clone()),
            Query(VersionQuery {
                v: Some(ver.clone()),
            }),
            HeaderMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(imm.status(), StatusCode::OK);
        assert_eq!(imm.headers()[CACHE_CONTROL], IMMUTABLE_CACHE);
        assert_eq!(imm.headers()[ETAG], etag);

        // Matching ?v=<version> + If-None-Match -> 304 Not Modified with immutable Cache-Control.
        let mut cond = HeaderMap::new();
        cond.insert(IF_NONE_MATCH, etag.clone());
        let not_mod = logo(
            State(state.clone()),
            Query(VersionQuery { v: Some(ver) }),
            cond,
        )
        .await
        .unwrap();
        assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(not_mod.headers()[CACHE_CONTROL], IMMUTABLE_CACHE);
        assert_eq!(not_mod.headers()[ETAG], etag);

        // Mismatched ?v= -> safe fallback Cache-Control.
        let stale = logo(
            State(state.clone()),
            Query(VersionQuery {
                v: Some("staleversion".into()),
            }),
            HeaderMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(stale.status(), StatusCode::OK);
        assert_eq!(stale.headers()[CACHE_CONTROL], FALLBACK_LOGO_CACHE);

        // Invalidating after DB clear immediately restores 404 with no-store.
        state.logo_cache.invalidate();
        let gone = logo(
            State(state),
            Query(VersionQuery::default()),
            HeaderMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);
        assert_eq!(gone.headers()[CACHE_CONTROL], "no-store");
    }
}
