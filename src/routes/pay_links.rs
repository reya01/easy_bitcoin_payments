//! HTTP routes for opt-in public Payment Links (`/pay`, `/pay/{slug}`) and
//! their owner-authenticated admin API (`/api/v1/admin/pay-links/...`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Form, Path, Query, Request, State};
use axum::http::{
    header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS},
    HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::invoice::{self, NewInvoice};
use crate::pay_links::{self, CreatePayLink, PayLink};
use crate::routes::manual_invoices::issue_lightning;
use crate::routes::page_assets::{
    etag_header, etag_matches_version, if_none_match, IMMUTABLE_CACHE,
};
use crate::routes::AppState;
use crate::store;
use crate::util::{new_id, now_unix};
use tokio::sync::Semaphore;

/// How many public Pay Page invoice creations may talk to the wallet at once.
/// Bounds blocking-pool/wallet work even if many clients arrive in one burst.
const PUBLIC_CREATE_SLOTS: usize = 4;
static CREATE_SLOTS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(PUBLIC_CREATE_SLOTS)));

/// Bounded in-memory cache cap for `GET /pay/{slug}/image`: at most 64 items
/// AND at most 8 MiB total bytes so item photos stay lean on 1 GB RAM VPSs.
const MAX_CACHED_IMAGES: usize = 64;
const MAX_CACHED_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const FALLBACK_IMAGE_CACHE: &str = "public, max-age=3600";
const ADMIN_IMMUTABLE_IMAGE_CACHE: &str = "private, max-age=31536000, immutable";
const ADMIN_FALLBACK_IMAGE_CACHE: &str = "private, max-age=3600";

/// Decoded Pay Page item photo cached in memory so `/pay/{slug}/image` serves
/// repeat storefront visitors without acquiring the SQLite mutex or re-hashing.
#[derive(Clone, Debug)]
pub struct CachedPayLinkImage {
    pub content_type: &'static str,
    pub bytes: Bytes,
    pub etag: HeaderValue,
    pub version: String,
}

impl CachedPayLinkImage {
    fn new(content_type: &'static str, bytes: Vec<u8>) -> Self {
        let etag = etag_header(&bytes);
        // `etag_header` is `"<24-char-hex>"` (first 12 bytes of SHA-256); its
        // first 12 hex chars (6 bytes) match `pay_links::sanitize_item_image`.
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

enum ImageCacheLookup {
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

    fn lookup(&self, slug: &str, slot: u8) -> ImageCacheLookup {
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

    fn populate_disabled_if_unchanged(&self, generation: u64) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if guard.generation == generation {
            guard.enabled = Some(false);
            guard.active_photo_slots = None;
            guard.entries.clear();
            guard.order.clear();
            guard.total_bytes = 0;
        }
    }

    fn populate_if_unchanged(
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

#[derive(Debug, Default, Deserialize)]
pub struct ImageQuery {
    #[serde(default)]
    pub v: Option<String>,
    #[serde(default)]
    pub n: Option<u8>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ImageUploadQuery {
    #[serde(default)]
    pub slot: Option<u8>,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ImageDeleteQuery {
    #[serde(default)]
    pub slot: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReorderImagesRequest {
    pub order: Vec<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PublicLinkQuery {
    #[serde(default)]
    pub waitlist: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WaitlistSubmit {
    #[serde(default)]
    pub contact_email: Option<String>,
    #[serde(default)]
    pub contact_handle: Option<String>,
    #[serde(default)]
    pub pow_challenge: Option<String>,
    #[serde(default)]
    pub pow_nonce: Option<String>,
}

#[derive(Debug, Default)]
pub struct PaySubmit {
    pub preset: Option<String>,
    pub amount: Option<String>,
    pub quantity: Option<String>,
    pub note: Option<String>,
    pub contact_email: Option<String>,
    pub contact_handle: Option<String>,
    pub pow_challenge: Option<String>,
    pub pow_nonce: Option<String>,
    pub q_ver: Option<String>,
    pub answers: HashMap<String, String>,
}

const MAX_FORM_ANSWER_FIELDS: usize = 120;

fn parse_pay_submit_pairs(pairs: Vec<(String, String)>) -> PaySubmit {
    let mut out = PaySubmit::default();
    for (k, v) in pairs {
        match k.as_str() {
            "preset" => out.preset = Some(v),
            "amount" => out.amount = Some(v),
            "quantity" => out.quantity = Some(v),
            "note" => out.note = Some(v),
            "contact_email" => out.contact_email = Some(v),
            "contact_handle" => out.contact_handle = Some(v),
            "pow_challenge" => out.pow_challenge = Some(v),
            "pow_nonce" => out.pow_nonce = Some(v),
            "q_ver" => out.q_ver = Some(v.chars().take(64).collect()),
            _ if k.starts_with("q_")
                && k.len() <= 80
                && out.answers.len() < MAX_FORM_ANSWER_FIELDS =>
            {
                let cut: String = v
                    .chars()
                    .take(pay_links::MAX_QUESTION_ANSWER_LEN * 2)
                    .collect();
                out.answers.insert(k, cut);
            }
            _ => {}
        }
    }
    out
}

#[derive(Debug, Deserialize, Default)]
pub struct CartQuery {
    #[serde(default)]
    pub i: Option<String>,
}

#[derive(Debug, Default)]
pub struct CartSubmit {
    pub items: String,
    pub note: Option<String>,
    pub contact_email: Option<String>,
    pub contact_handle: Option<String>,
    pub pow_challenge: Option<String>,
    pub pow_nonce: Option<String>,
    pub q_vers: HashMap<String, String>,
    pub answers: HashMap<String, String>,
}

fn parse_cart_submit_pairs(pairs: Vec<(String, String)>) -> CartSubmit {
    let mut out = CartSubmit::default();
    for (k, v) in pairs {
        match k.as_str() {
            "items" => out.items = v,
            "note" => out.note = Some(v),
            "contact_email" => out.contact_email = Some(v),
            "contact_handle" => out.contact_handle = Some(v),
            "pow_challenge" => out.pow_challenge = Some(v),
            "pow_nonce" => out.pow_nonce = Some(v),
            _ if k.starts_with("q_ver_")
                && k.len() <= 72
                && out.q_vers.len() < pay_links::MAX_CART_ITEMS =>
            {
                if let Some(slug) = k.strip_prefix("q_ver_") {
                    out.q_vers
                        .insert(slug.to_string(), v.chars().take(64).collect());
                }
            }
            _ if k.starts_with("q_")
                && k.len() <= 80
                && out.answers.len() < MAX_FORM_ANSWER_FIELDS =>
            {
                let cut: String = v
                    .chars()
                    .take(pay_links::MAX_QUESTION_ANSWER_LEN * 2)
                    .collect();
                out.answers.insert(k, cut);
            }
            _ => {}
        }
    }
    out
}

/// The rate-limit client key carried from middleware to the Pay Page handlers.
#[derive(Clone)]
pub struct ClientIp(pub String);

/// Stamp every public Pay Page request with its client IP so the progressive
/// PoW decision uses the same address as the rate limiter.
pub async fn stamp_client_ip(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let ip = crate::ratelimit::client_ip(
        req.headers(),
        req.extensions(),
        state.config.trust_proxy_headers,
    );
    req.extensions_mut().insert(ClientIp(ip));
    next.run(req).await
}

#[derive(Debug, Deserialize)]
pub struct SetEnabledRequest {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct ToggleRequest {
    pub active: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateLinkRequest {
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default)]
    pub fixed_amount: Option<String>,
    #[serde(default)]
    pub presets: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_custom: bool,
    #[serde(default)]
    pub min_sats: Option<i64>,
    #[serde(default)]
    pub max_sats: Option<i64>,
    #[serde(default)]
    pub allow_note: bool,
    #[serde(default)]
    pub return_url: Option<String>,
    #[serde(default)]
    pub allow_quantity: bool,
    #[serde(default)]
    pub max_quantity: Option<u32>,
    #[serde(default)]
    pub stock_limit: Option<i64>,
    #[serde(default)]
    pub closes_at: Option<i64>,
    #[serde(default = "default_true")]
    pub show_in_directory: bool,
    #[serde(default)]
    pub hide_when_sold_out: bool,
    #[serde(default)]
    pub sort_order: i64,
    #[serde(default)]
    pub require_contact: bool,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub shipping_amount: Option<String>,
    #[serde(default)]
    pub shipping_note: Option<String>,
    #[serde(default)]
    pub custom_questions: Vec<pay_links::CustomQuestion>,
    #[serde(default)]
    pub opens_at: Option<i64>,
    #[serde(default)]
    pub allow_waitlist: bool,
}

fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

#[derive(Debug, Deserialize, Default)]
pub struct UpdateLinkRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub fixed_amount: Option<String>,
    #[serde(default)]
    pub allow_note: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub return_url: Option<Option<String>>,
    #[serde(default)]
    pub allow_quantity: Option<bool>,
    #[serde(default)]
    pub max_quantity: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub stock_limit: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub closes_at: Option<Option<i64>>,
    #[serde(default)]
    pub show_in_directory: Option<bool>,
    #[serde(default)]
    pub hide_when_sold_out: Option<bool>,
    #[serde(default)]
    pub sort_order: Option<i64>,
    #[serde(default)]
    pub require_contact: Option<bool>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub shipping_amount: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub shipping_note: Option<Option<String>>,
    #[serde(default)]
    pub custom_questions: Option<Vec<pay_links::CustomQuestion>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub opens_at: Option<Option<i64>>,
    #[serde(default)]
    pub allow_waitlist: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct AdminWaitlistResponse {
    pub entries: Vec<pay_links::WaitlistEntry>,
    pub count: usize,
}

fn default_currency() -> String {
    "SATS".to_string()
}

fn default_kind() -> String {
    pay_links::KIND_SIMPLE.to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, Default)]
pub struct OrdersQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
pub struct OrdersCsvQuery {
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AdminOrdersResponse {
    pub orders: Vec<pay_links::PayLinkOrder>,
    pub open_count: i64,
}

#[derive(Debug, Deserialize)]
pub struct HandleOrderRequest {
    #[serde(default = "default_true")]
    pub handled: bool,
    #[serde(default)]
    pub clear_contact: bool,
}

#[derive(Debug, Serialize)]
pub struct AdminListResponse {
    pub enabled: bool,
    pub public_base: String,
    pub links: Vec<PayLink>,
    /// Store's validated `#rrggbb` brand accent colour, if configured (additive).
    pub accent: Option<String>,
}

fn html_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            (CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (REFERRER_POLICY, HeaderValue::from_static("same-origin")),
        ],
        Html(html),
    )
        .into_response()
}

fn html_no_store_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (REFERRER_POLICY, HeaderValue::from_static("same-origin")),
        ],
        Html(html),
    )
        .into_response()
}

/// `GET /pay` — public directory of active payment links for this server's store.
pub async fn public_directory(State(state): State<AppState>) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    let (enabled, paused, store_opt, links, brand) = state
        .db
        .call(|conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((false, false, None, Vec::new(), serde_json::Value::Null));
            }
            let Some(s) = store::first(conn)? else {
                return Ok((true, false, None, Vec::new(), serde_json::Value::Null));
            };
            let paused = crate::shopkey::is_paused(conn)?;
            let links = pay_links::list_active_public(conn, &s.id)?;
            let brand = crate::brand::view(conn)?;
            Ok((true, paused, Some(s), links, brand))
        })
        .await?;

    if !enabled {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not enabled",
                "This server is not accepting payments through public pay pages right now.",
                None,
                None,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not ready yet",
                "Please check back shortly.",
                None,
                None,
                is_test,
            ),
        ));
    };
    let html = pay_links::render_directory_html_full(
        &s.name,
        brand["logo"].as_str(),
        &links,
        is_test,
        paused,
        Some(now_unix()),
        Some(state.config.max_invoice_sats),
    );
    Ok(html_response(StatusCode::OK, html))
}

fn not_found_no_store() -> Response {
    let mut resp = AppError::NotFound.into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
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

    let cache_control = if cached.matches_version(q.v.as_deref()) {
        IMMUTABLE_CACHE
    } else {
        FALLBACK_IMAGE_CACHE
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

fn is_private_lan_ip(raw: &str) -> bool {
    let stripped = raw
        .trim()
        .split('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']');
    match stripped.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_private() || v4.is_link_local(),
        Ok(std::net::IpAddr::V6(v6)) => {
            let seg0 = v6.segments()[0];
            (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

fn host_without_port(host: &str) -> &str {
    let trimmed = host.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        trimmed.split(':').next().unwrap_or("")
    }
}

fn is_lan_hostname(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() || crate::config::is_loopback_host(&lower) {
        return false;
    }
    // Check IP literals FIRST (both bare and bracketed IPv6). A public IPv6
    // literal like `2606:4700:4700::1111` or `[2001:db8::1]` contains no dots
    // and must NEVER fall through to the single-label hostname check below.
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if unbracketed.parse::<std::net::IpAddr>().is_ok() {
        return is_private_lan_ip(&lower);
    }
    // Reject anything that is not a valid ASCII hostname (e.g. colons, brackets,
    // slashes, or whitespace).
    if !lower
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
    {
        return false;
    }
    if !lower.contains('.') {
        // Single-label hostnames (e.g. `shopbox`, `umbrel`) must contain at
        // least one letter so decimal IPv4 literals like `3232235777` are rejected.
        return lower.bytes().any(|b| b.is_ascii_lowercase());
    }
    lower.ends_with(".local")
        || lower.ends_with(".lan")
        || lower.ends_with(".home.arpa")
        || lower.ends_with(".internal")
}

fn configured_public_host_is_public(public_base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(public_base_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    !crate::config::is_loopback_host(host) && !is_lan_hostname(host)
}

/// Browsers only expose `crypto.subtle` in Secure Contexts (`https://`,
/// `localhost`, `127.0.0.1`, `[::1]`). On a direct trusted-LAN plain-HTTP
/// deployment (e.g. `http://192.168.1.50:8080`, `http://[fd00::1]:8080`, or
/// `http://pay.lan:8080`), WebCrypto is unavailable, so skip PoW only when:
/// - the server is not configured for HTTPS or a public internet hostname
///   (preventing a spoofed `Host: 192.168.x.x` behind Docker bridge NAT from
///   bypassing PoW for internet visitors),
/// - no reverse-proxy forwarding headers are present (and `trust_proxy_headers` is off),
/// - the `Host` header is a private/link-local LAN IP or LAN hostname
///   (single-label, `.local`, `.lan`, `.home.arpa`, `.internal`), and
/// - the client IP (including IPv6 `/64` buckets) is private/link-local LAN.
///
/// Loopback clients still run PoW so local tests exercise the full flow.
fn is_plain_http_lan(config: &crate::config::Config, headers: &HeaderMap, ip: &str) -> bool {
    if config.trust_proxy_headers {
        return false;
    }
    if config
        .public_base_url
        .trim()
        .to_ascii_lowercase()
        .starts_with("https://")
    {
        return false;
    }
    if configured_public_host_is_public(&config.public_base_url) {
        return false;
    }
    if headers.contains_key("x-forwarded-for")
        || headers.contains_key("x-forwarded-host")
        || headers.contains_key("x-real-ip")
        || headers.contains_key("forwarded")
        || headers.contains_key("x-forwarded-proto")
    {
        return false;
    }
    let Some(host) = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(host_without_port)
    else {
        return false;
    };
    is_lan_hostname(host) && is_private_lan_ip(ip)
}

fn storefront_has_cart(pub_links: &[PayLink], now: i64, max_sats: i64) -> bool {
    let mut cur_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for l in pub_links {
        if pay_links::is_cart_eligible(l, now)
            && pay_links::effective_cart_max_quantity(l, now, Some(max_sats)) > 0
        {
            let entry = cur_counts
                .entry(l.currency.to_ascii_uppercase())
                .or_insert(0);
            *entry += 1;
            if *entry >= 2 {
                return true;
            }
        }
    }
    false
}

fn open_limit_message(oldest_exp: Option<i64>, now: i64) -> String {
    let wait_mins = oldest_exp
        .map(|exp| (exp.saturating_sub(now).max(60) + 59) / 60)
        .unwrap_or(15);
    let min_word = if wait_mins == 1 { "minute" } else { "minutes" };
    format!(
        "You already have several open unpaid payment requests on this connection. Finish paying one or wait about {wait_mins} {min_word} for the oldest one to expire before starting another."
    )
}

/// `GET /pay/{slug}` — public payment link form (zero JS unless PoW triggers, strict CSP).
pub async fn public_link(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<PublicLinkQuery>,
    headers: HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    let now = now_unix();
    let max_sats = state.config.max_invoice_sats;
    let (
        enabled,
        store_opt,
        link_opt,
        brand,
        paused,
        has_other_active,
        cart_enabled,
        storefront_cart_enabled,
        open_count,
        open_for_link,
        wl_link,
        wl_total,
    ) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    None,
                    serde_json::Value::Null,
                    false,
                    false,
                    false,
                    false,
                    0,
                    0,
                    0,
                    0,
                ));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let s = match &link {
                Some(l) => store::get(conn, &l.store_id)?,
                None => store::first(conn)?,
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let open_count = pay_links::count_open_invoices(conn, now)?;
            let open_for_link = match &link {
                Some(l) => pay_links::count_open_invoices_for_link(conn, &l.id, now)?,
                None => 0,
            };
            let (wl_link, wl_total) =
                pay_links::count_waitlist_counts(conn, link.as_ref().map(|l| l.id.as_str()))?;
            let (has_other_active, cart_enabled, storefront_cart) = if paused {
                (false, false, false)
            } else {
                match (&s, &link) {
                    (Some(st), None) => (
                        pay_links::has_any_available_public(conn, &st.id, now)?,
                        false,
                        false,
                    ),
                    (Some(st), Some(l)) => {
                        let pub_links = pay_links::list_active_public(conn, &st.id)?;
                        let other_avail = pub_links.iter().any(|other| {
                            other.id != l.id
                                && matches!(
                                    pay_links::availability(other, now),
                                    pay_links::LinkAvailability::Available { .. }
                                        | pay_links::LinkAvailability::Scheduled { .. }
                                )
                        });
                        let other_cart_eligible = pub_links.iter().any(|other| {
                            other.id != l.id
                                && other.currency.eq_ignore_ascii_case(&l.currency)
                                && pay_links::is_cart_eligible(other, now)
                                && pay_links::effective_cart_max_quantity(
                                    other,
                                    now,
                                    Some(max_sats),
                                ) > 0
                        });
                        let has_other = if !l.active
                            || !matches!(
                                pay_links::availability(l, now),
                                pay_links::LinkAvailability::Available { .. }
                            ) {
                            other_avail
                        } else {
                            l.show_in_directory && other_avail
                        };
                        let cart_on = l.show_in_directory
                            && pay_links::is_cart_eligible(l, now)
                            && pay_links::effective_cart_max_quantity(l, now, Some(max_sats)) > 0
                            && other_cart_eligible;
                        let sf_cart =
                            l.show_in_directory && storefront_has_cart(&pub_links, now, max_sats);
                        (has_other, cart_on, sf_cart)
                    }
                    _ => (false, false, false),
                }
            };
            Ok((
                true,
                s,
                link,
                brand,
                paused,
                has_other_active,
                cart_enabled,
                storefront_cart,
                open_count,
                open_for_link,
                wl_link,
                wl_total,
            ))
        })
        .await?;

    if !enabled {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not enabled",
                "This server is not accepting payments through public pay pages right now.",
                None,
                None,
                is_test,
            ),
        ));
    }
    let (action_href, action_label) = if has_other_active {
        (Some("/pay"), Some("Browse available items"))
    } else {
        (None, None)
    };
    let store_name = store_opt.as_ref().map(|s| s.name.as_str());
    let Some(link) = link_opt else {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page. It may have been removed or the link may have a typo.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    };
    if !link.active {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                &format!("{} is paused", link.title),
                "This payment page is paused right now. Please check back later.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment page not found",
                "We couldn't find that payment page.",
                None,
                None,
                is_test,
            ),
        ));
    };
    let avail = pay_links::availability(&link, now);
    let waitlist_status = match q.waitlist.as_deref().map(str::trim) {
        Some("joined") => Some("joined"),
        Some("already") => Some("already"),
        Some("full") => Some("full"),
        _ => None,
    };
    let is_waitlist_open = !paused
        && link.allow_waitlist
        && matches!(
            avail,
            pay_links::LinkAvailability::Scheduled { .. } | pay_links::LinkAvailability::SoldOut
        );
    let challenge = if !paused && !is_plain_http_lan(&state.config, &headers, &ip) {
        if matches!(avail, pay_links::LinkAvailability::Available { .. }) {
            state
                .pow
                .difficulty_for_link(&ip, open_count, open_for_link, now)
                .map(|bits| crate::pow::issue_for_client(&link.slug, &ip, now, bits))
        } else if is_waitlist_open && waitlist_status.is_none() {
            state
                .pow
                .difficulty_for_waitlist(&ip, wl_link, wl_total, now)
                .map(|bits| {
                    crate::pow::issue_for_client(&format!("wl:{}", link.slug), &ip, now, bits)
                })
        } else {
            None
        }
    } else {
        None
    };
    let html = pay_links::render_link_html_with_opts(
        &s.name,
        brand["logo"].as_str(),
        &link,
        pay_links::RenderLinkOpts {
            is_test_mode: is_test,
            paused,
            error_msg: None,
            pow: challenge.as_ref(),
            now: Some(now),
            server_max_sats: Some(state.config.max_invoice_sats),
            storefront_href: has_other_active.then_some("/pay"),
            cart_enabled,
            storefront_cart_enabled,
            waitlist_status,
            ..Default::default()
        },
    );
    if challenge.is_some() || waitlist_status.is_some() {
        Ok(html_no_store_response(StatusCode::OK, html))
    } else {
        Ok(html_response(StatusCode::OK, html))
    }
}

/// `GET /pay/{slug}/waitlist` — redirect cleanly to `/pay/{slug}` (or `/pay` if
/// the slug is invalid) so refreshing or navigating back to a waitlist POST URL
/// never lands on a raw HTTP 405 page.
pub async fn public_waitlist_get(Path(slug): Path<String>) -> Response {
    match pay_links::validate_slug(&slug) {
        Ok(clean) => Redirect::to(&format!("/pay/{clean}")).into_response(),
        Err(_) => Redirect::to("/pay").into_response(),
    }
}

/// `POST /pay/{slug}/waitlist` — add a validated email or X/Nostr handle to a
/// scheduled drop or sold-out Pay Page's encrypted waitlist (PRG 303 redirect).
pub async fn public_waitlist_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Form(form): Form<WaitlistSubmit>,
) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    if is_cross_site_post(&headers, &state.config.public_base_url) {
        let path = format!("/pay/{slug}");
        return Ok(cross_site_forbidden_response(&path, is_test));
    }
    let now = now_unix();
    let (enabled, store_opt, link_opt, brand, paused, has_other_active, wl_link, wl_total) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    None,
                    serde_json::Value::Null,
                    false,
                    false,
                    0,
                    0,
                ));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let s = match &link {
                Some(l) => store::get(conn, &l.store_id)?,
                None => store::first(conn)?,
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let (wl_link, wl_total) =
                pay_links::count_waitlist_counts(conn, link.as_ref().map(|l| l.id.as_str()))?;
            let other_avail = match (&s, paused) {
                (Some(st), false) => pay_links::has_any_available_public(conn, &st.id, now)?,
                _ => false,
            };
            Ok((true, s, link, brand, paused, other_avail, wl_link, wl_total))
        })
        .await?;

    if !enabled {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not enabled",
                "This server is not accepting payments through public pay pages right now.",
                None,
                None,
                is_test,
            ),
        ));
    }
    let (action_href, action_label) = if has_other_active {
        (Some("/pay"), Some("Browse available items"))
    } else {
        (None, None)
    };
    let store_name = store_opt.as_ref().map(|s| s.name.as_str());
    let Some(link) = link_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    };
    if !link.active {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                &format!("{} is paused", link.title),
                "This payment page is paused right now. Please check back later.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment page not found",
                "We couldn't find that payment page.",
                None,
                None,
                is_test,
            ),
        ));
    };

    let avail = pay_links::availability(&link, now);
    if !paused && matches!(avail, pay_links::LinkAvailability::Available { .. }) {
        // Item is already live / back in stock — redirect directly so the buyer can purchase.
        return Ok(Redirect::to(&format!("/pay/{}", link.slug)).into_response());
    }

    let plain_lan = is_plain_http_lan(&state.config, &headers, &ip);
    let render_wl_err_for = |current: &PayLink, status: StatusCode, msg: &str| {
        let eval_now = now_unix();
        let challenge = if !paused
            && current.allow_waitlist
            && matches!(
                pay_links::availability(current, eval_now),
                pay_links::LinkAvailability::Scheduled { .. }
                    | pay_links::LinkAvailability::SoldOut
            )
            && !plain_lan
        {
            state
                .pow
                .difficulty_for_waitlist(&ip, wl_link, wl_total, eval_now)
                .map(|bits| {
                    crate::pow::issue_for_client(
                        &format!("wl:{}", current.slug),
                        &ip,
                        eval_now,
                        bits,
                    )
                })
        } else {
            None
        };
        let html = pay_links::render_link_html_with_opts(
            &s.name,
            brand["logo"].as_str(),
            current,
            pay_links::RenderLinkOpts {
                is_test_mode: is_test,
                paused,
                error_msg: Some(msg),
                pow: challenge.as_ref(),
                now: Some(eval_now),
                contact_email: form.contact_email.as_deref(),
                contact_handle: form.contact_handle.as_deref(),
                server_max_sats: Some(state.config.max_invoice_sats),
                storefront_href: has_other_active.then_some("/pay"),
                ..Default::default()
            },
        );
        let mut resp = html_no_store_response(status, html);
        if status == StatusCode::TOO_MANY_REQUESTS {
            resp.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                HeaderValue::from_static("60"),
            );
        }
        resp
    };
    let render_wl_err = |status: StatusCode, msg: &str| render_wl_err_for(&link, status, msg);

    if paused {
        return Ok(render_wl_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "Payments are paused right now. Please try again later.",
        ));
    }
    if !link.allow_waitlist
        || !matches!(
            avail,
            pay_links::LinkAvailability::Scheduled { .. } | pay_links::LinkAvailability::SoldOut
        )
    {
        return Ok(render_wl_err(
            StatusCode::CONFLICT,
            "The waitlist is not open for this item right now.",
        ));
    }

    let contact = match pay_links::validate_buyer_contact(
        true,
        form.contact_email.as_deref(),
        form.contact_handle.as_deref(),
    ) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Ok(render_wl_err(
                StatusCode::BAD_REQUEST,
                "Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle to join the waitlist.",
            ));
        }
        Err(AppError::BadRequest(msg)) => return Ok(render_wl_err(StatusCode::BAD_REQUEST, &msg)),
        Err(e) => return Err(e),
    };

    let required_bits = state
        .pow
        .check_and_note_waitlist_attempt(&ip, wl_link, wl_total, now);
    if !plain_lan {
        if let Some(req_bits) = required_bits {
            let pow_scope = format!("wl:{}", link.slug);
            let outcome = match (form.pow_challenge.as_deref(), form.pow_nonce.as_deref()) {
                (Some(challenge), Some(nonce)) => crate::pow::verify_outcome_for_client(
                    &pow_scope, &ip, challenge, nonce, now, req_bits,
                ),
                _ => crate::pow::VerifyOutcome::Invalid,
            };
            match outcome {
                crate::pow::VerifyOutcome::Valid => {}
                crate::pow::VerifyOutcome::Expired => {
                    return Ok(render_wl_err(
                        StatusCode::BAD_REQUEST,
                        "The quick anti-spam check expired while this page was open. Please wait a moment and try again.",
                    ));
                }
                crate::pow::VerifyOutcome::Invalid => {
                    return Ok(render_wl_err(
                        StatusCode::BAD_REQUEST,
                        "Please wait a moment for the quick anti-spam check below to finish, then try again.",
                    ));
                }
            }
        }
    }

    // Charge global waitlist quota ONLY after valid slug, availability, contact,
    // and PoW checks succeed so junk probes cannot starve real waitlist signups.
    if !state.pow.allow_global_waitlist() {
        return Ok(render_wl_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many waitlist requests right now. Please wait a moment and try again.",
        ));
    }

    let slug_clean = link.slug.clone();
    let outcome = state
        .db
        .call(move |conn| pay_links::try_join_waitlist_tx(conn, &slug_clean, &contact, now))
        .await?;
    match outcome {
        pay_links::WaitlistSubmitOutcome::Joined(join_res, final_slug) => {
            let param = match join_res {
                pay_links::WaitlistJoinOutcome::Added => "joined",
                pay_links::WaitlistJoinOutcome::AlreadyJoined => "already",
                pay_links::WaitlistJoinOutcome::Full => "full",
            };
            Ok(Redirect::to(&format!("/pay/{final_slug}?waitlist={param}")).into_response())
        }
        pay_links::WaitlistSubmitOutcome::Disabled => Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not enabled",
                "This server is not accepting payments through public pay pages right now.",
                None,
                None,
                is_test,
            ),
        )),
        pay_links::WaitlistSubmitOutcome::Paused => Ok(render_wl_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "Payments are paused right now. Please try again later.",
        )),
        pay_links::WaitlistSubmitOutcome::NotFound => Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                Some(&s.name),
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page. It may have been paused or removed.",
                action_href,
                action_label,
                is_test,
            ),
        )),
        pay_links::WaitlistSubmitOutcome::NotOpen(fresh_link) => {
            if matches!(
                pay_links::availability(&fresh_link, now_unix()),
                pay_links::LinkAvailability::Available { .. }
            ) {
                Ok(Redirect::to(&format!("/pay/{}", fresh_link.slug)).into_response())
            } else {
                Ok(render_wl_err_for(
                    &fresh_link,
                    StatusCode::CONFLICT,
                    "The waitlist is not open for this item right now.",
                ))
            }
        }
    }
}

/// Block drive-by cross-site POSTs (e.g. a hidden form on an attacker's page
/// trying to burn our rate limit or open invoices). Normal visitors clicking a
/// link land on `GET /pay/{slug}` first and submit from our own origin.
///
/// Fails closed whenever `Sec-Fetch-Site` is present and not `"same-origin"`,
/// or whenever `Origin` is present and unparseable or does not match
/// `(scheme, host, port)` of `public_base_url` / the request `Host`.
///
/// Note: per the WHATWG Fetch spec, browsers send `Origin: null` alongside
/// `Sec-Fetch-Site: same-origin` on HTML `<form method="post">` submissions
/// whenever a page or privacy extension enforces `Referrer-Policy: no-referrer`.
/// Because `Sec-Fetch-Site` is a browser-enforced forbidden request header
/// (sandboxed iframes and cross-site forms send `Sec-Fetch-Site: cross-site`),
/// `Origin: null` is accepted **only** when `Sec-Fetch-Site: same-origin` is
/// explicitly present; otherwise `Origin: null` is still rejected.
fn is_cross_site_post(headers: &axum::http::HeaderMap, public_base_url: &str) -> bool {
    if headers.get_all("sec-fetch-site").iter().count() > 1
        || headers.get_all(axum::http::header::ORIGIN).iter().count() > 1
        || headers.get_all(axum::http::header::HOST).iter().count() > 1
    {
        return true;
    }
    let mut sfs_same_origin = false;
    if let Some(raw_sfs) = headers.get("sec-fetch-site") {
        let Some(sfs) = raw_sfs.to_str().ok() else {
            return true;
        };
        if !sfs.trim().eq_ignore_ascii_case("same-origin") {
            return true;
        }
        sfs_same_origin = true;
    }
    if let Some(raw_origin) = headers.get(axum::http::header::ORIGIN) {
        let Some(origin_str) = raw_origin.to_str().ok().map(str::trim) else {
            return true;
        };
        if origin_str.eq_ignore_ascii_case("null") {
            return !sfs_same_origin;
        }
        let Ok(origin_url) = reqwest::Url::parse(origin_str) else {
            return true;
        };
        if !matches!(origin_url.scheme(), "http" | "https") {
            return true;
        }
        let Some(origin_host) = origin_url.host_str() else {
            return true;
        };
        let origin_port = origin_url.port_or_known_default();

        let base_url = reqwest::Url::parse(public_base_url).ok();
        let matches_base = base_url.as_ref().is_some_and(|b| {
            b.scheme() == origin_url.scheme()
                && b.host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(origin_host))
                && b.port_or_known_default() == origin_port
        });

        let matches_req = headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|h| {
                !h.is_empty()
                    && !h.contains('/')
                    && !h.contains('@')
                    && !h.contains('\\')
                    && !h.contains('?')
                    && !h.contains('#')
            })
            .and_then(|h| reqwest::Url::parse(&format!("{}://{h}", origin_url.scheme())).ok())
            .is_some_and(|req_url| {
                let host_ok = req_url
                    .host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(origin_host));
                let port_ok = req_url.port_or_known_default() == origin_port;
                let scheme_ok = match base_url.as_ref().map(|b| b.scheme()) {
                    Some("https")
                        if !matches!(
                            origin_host.to_ascii_lowercase().as_str(),
                            "localhost" | "127.0.0.1" | "[::1]"
                        ) =>
                    {
                        origin_url.scheme() == "https"
                    }
                    _ => true,
                };
                host_ok && port_ok && scheme_ok
            });

        if !matches_base && !matches_req {
            return true;
        }
    }
    false
}

fn cross_site_forbidden_response(path: &str, is_test: bool) -> Response {
    let normalized = path.strip_suffix("/waitlist").unwrap_or(path);
    let back_href = if normalized.starts_with("/pay/")
        && normalized.len() <= 64
        && normalized[5..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some(normalized)
    } else {
        None
    };
    let html = pay_links::render_notice_html(
        None,
        None,
        "Please open this payment page directly",
        "Cross-site payment submissions are not allowed. Open the payment page directly in your browser and try again.",
        back_href,
        back_href.map(|_| "Open payment page"),
        is_test,
    );
    html_no_store_response(StatusCode::FORBIDDEN, html)
}

/// Outermost middleware on `POST /pay/{slug}`: refuses cross-site POSTs BEFORE
/// rate limiters run so a third-party site cannot burn our global or per-IP
/// invoice-creation quota.
pub async fn reject_cross_site_post(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if req.method() == Method::POST
        && is_cross_site_post(req.headers(), &state.config.public_base_url)
    {
        return cross_site_forbidden_response(req.uri().path(), state.config.mode == "test");
    }
    next.run(req).await
}

/// `POST /pay/{slug}` — validate submission in Rust, create a fresh single-use
/// invoice, and redirect (`303 See Other`) to `/i/{invoice_id}`.
pub async fn public_submit(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(slug): Path<String>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let form = parse_pay_submit_pairs(pairs);
    let is_test = state.config.mode == "test";
    if is_cross_site_post(&headers, &state.config.public_base_url) {
        let path = format!("/pay/{slug}");
        return Ok(cross_site_forbidden_response(&path, is_test));
    }
    let now = now_unix();
    let max_sats = state.config.max_invoice_sats;
    let candidate_ip_open = state.pow.candidate_open_invoice_ids(&ip, now);
    let candidate_ip_open_db = candidate_ip_open.clone();
    let (
        enabled,
        store_opt,
        link_opt,
        brand,
        paused,
        open_count,
        has_other_active,
        cart_enabled,
        storefront_cart_enabled,
        open_for_link,
        still_open_for_ip,
        oldest_open_exp,
        (wl_link, wl_total),
    ) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    None,
                    serde_json::Value::Null,
                    false,
                    0,
                    false,
                    false,
                    false,
                    0,
                    Vec::new(),
                    None,
                    (0, 0),
                ));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let s = match &link {
                Some(l) => store::get(conn, &l.store_id)?,
                None => store::first(conn)?,
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let open = pay_links::count_open_invoices(conn, now)?;
            let open_for_link = match &link {
                Some(l) => pay_links::count_open_invoices_for_link(conn, &l.id, now)?,
                None => 0,
            };
            let wl_counts = if link.as_ref().is_some_and(|l| l.allow_waitlist) {
                pay_links::count_waitlist_counts(conn, link.as_ref().map(|l| l.id.as_str()))?
            } else {
                (0, 0)
            };
            let still_open_for_ip =
                pay_links::filter_still_open_invoice_ids(conn, &candidate_ip_open_db, now)?;
            let oldest_open_exp = if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP
            {
                pay_links::oldest_open_invoice_expires_at(conn, &still_open_for_ip, now)?
            } else {
                None
            };
            let (has_other_active, cart_enabled, storefront_cart) = if paused {
                (false, false, false)
            } else {
                match (&s, &link) {
                    (Some(st), None) => (
                        pay_links::has_any_available_public(conn, &st.id, now)?,
                        false,
                        false,
                    ),
                    (Some(st), Some(l)) => {
                        let pub_links = pay_links::list_active_public(conn, &st.id)?;
                        let other_avail = pub_links.iter().any(|other| {
                            other.id != l.id
                                && matches!(
                                    pay_links::availability(other, now),
                                    pay_links::LinkAvailability::Available { .. }
                                        | pay_links::LinkAvailability::Scheduled { .. }
                                )
                        });
                        let other_cart_eligible = pub_links.iter().any(|other| {
                            other.id != l.id
                                && other.currency.eq_ignore_ascii_case(&l.currency)
                                && pay_links::is_cart_eligible(other, now)
                                && pay_links::effective_cart_max_quantity(
                                    other,
                                    now,
                                    Some(max_sats),
                                ) > 0
                        });
                        let has_other = if !l.active
                            || !matches!(
                                pay_links::availability(l, now),
                                pay_links::LinkAvailability::Available { .. }
                            ) {
                            other_avail
                        } else {
                            l.show_in_directory && other_avail
                        };
                        let cart_on = l.show_in_directory
                            && pay_links::is_cart_eligible(l, now)
                            && pay_links::effective_cart_max_quantity(l, now, Some(max_sats)) > 0
                            && other_cart_eligible;
                        let sf_cart =
                            l.show_in_directory && storefront_has_cart(&pub_links, now, max_sats);
                        (has_other, cart_on, sf_cart)
                    }
                    _ => (false, false, false),
                }
            };
            Ok((
                true,
                s,
                link,
                brand,
                paused,
                open,
                has_other_active,
                cart_enabled,
                storefront_cart,
                open_for_link,
                still_open_for_ip,
                oldest_open_exp,
                wl_counts,
            ))
        })
        .await?;
    if enabled {
        state
            .pow
            .reconcile_open_invoice_ids(&ip, &candidate_ip_open, &still_open_for_ip, now);
    }

    if !enabled {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not enabled",
                "This server is not accepting payments through public pay pages right now.",
                None,
                None,
                is_test,
            ),
        ));
    }
    let (action_href, action_label) = if has_other_active {
        (Some("/pay"), Some("Browse available items"))
    } else {
        (None, None)
    };
    let store_name = store_opt.as_ref().map(|s| s.name.as_str());
    let Some(link) = link_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page. It may have been removed or the link may have a typo.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    };
    if !link.active {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                &format!("{} is paused", link.title),
                "This payment page is paused right now. Please check back later.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment page not found",
                "We couldn't find that payment page.",
                None,
                None,
                is_test,
            ),
        ));
    };

    let plain_lan = is_plain_http_lan(&state.config, &headers, &ip);
    let submitted_qty = form
        .quantity
        .as_deref()
        .and_then(|s| s.trim().parse::<u32>().ok());

    let render_err_opts =
        |current: &PayLink, status: StatusCode, msg: Option<&str>, open_limit_hit: bool| {
            let eval_now = now_unix();
            let avail_cur = pay_links::availability(current, eval_now);
            let challenge = if !paused
                && matches!(avail_cur, pay_links::LinkAvailability::Available { .. })
                && !plain_lan
            {
                state
                    .pow
                    .difficulty_for_link(&ip, open_count, open_for_link, eval_now)
                    .map(|bits| crate::pow::issue_for_client(&current.slug, &ip, eval_now, bits))
            } else if !paused
                && current.allow_waitlist
                && matches!(
                    avail_cur,
                    pay_links::LinkAvailability::Scheduled { .. }
                        | pay_links::LinkAvailability::SoldOut
                )
                && !plain_lan
            {
                state
                    .pow
                    .difficulty_for_waitlist(&ip, wl_link, wl_total, eval_now)
                    .map(|bits| {
                        crate::pow::issue_for_client(
                            &format!("wl:{}", current.slug),
                            &ip,
                            eval_now,
                            bits,
                        )
                    })
            } else {
                None
            };
            let html = pay_links::render_link_html_with_opts(
                &s.name,
                brand["logo"].as_str(),
                current,
                pay_links::RenderLinkOpts {
                    is_test_mode: is_test,
                    paused,
                    error_msg: msg,
                    pow: challenge.as_ref(),
                    now: Some(eval_now),
                    contact_email: form.contact_email.as_deref(),
                    contact_handle: form.contact_handle.as_deref(),
                    note: form.note.as_deref(),
                    answers: Some(&form.answers),
                    amount: form.amount.as_deref(),
                    preset: form.preset.as_deref(),
                    quantity: submitted_qty,
                    server_max_sats: Some(state.config.max_invoice_sats),
                    storefront_href: has_other_active.then_some("/pay"),
                    cart_enabled,
                    storefront_cart_enabled,
                    open_limit_hit,
                    waitlist_status: None,
                },
            );
            let mut resp = html_no_store_response(status, html);
            if status == StatusCode::TOO_MANY_REQUESTS {
                resp.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    HeaderValue::from_static("60"),
                );
            }
            resp
        };
    let render_err_for = |current: &PayLink, status: StatusCode, msg: Option<&str>| {
        render_err_opts(current, status, msg, false)
    };
    let render_err = |status: StatusCode, msg: &str| render_err_for(&link, status, Some(msg));
    let render_avail_err = |current: &PayLink, err: pay_links::AvailabilityError| {
        let msg = match err {
            pay_links::AvailabilityError::Closed
            | pay_links::AvailabilityError::SoldOut
            | pay_links::AvailabilityError::NotOpenYet { .. } => None,
            pay_links::AvailabilityError::InsufficientStock { .. } => Some(err.message()),
        };
        render_err_for(current, StatusCode::CONFLICT, msg.as_deref())
    };

    if paused {
        // `render_link_html_with_opts` already renders the paused `.err` box when `paused: true`.
        return Ok(render_err_for(&link, StatusCode::SERVICE_UNAVAILABLE, None));
    }
    if let Err(err) = pay_links::check_availability(&link, 1, now) {
        return Ok(render_avail_err(&link, err));
    }
    if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP {
        let msg = open_limit_message(oldest_open_exp, now);
        return Ok(render_err_opts(
            &link,
            StatusCode::TOO_MANY_REQUESTS,
            Some(&msg),
            true,
        ));
    }
    if open_count >= pay_links::MAX_OPEN_INVOICES {
        return Ok(render_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many open payments right now. Please try again in a few minutes.",
        ));
    }
    if open_for_link >= pay_links::MAX_OPEN_INVOICES_PER_LINK {
        return Ok(render_err(
            StatusCode::TOO_MANY_REQUESTS,
            "This payment page has too many open payments right now. Please try again in a few minutes.",
        ));
    }

    let buyer_contact = match pay_links::validate_buyer_contact(
        link.require_contact,
        form.contact_email.as_deref(),
        form.contact_handle.as_deref(),
    ) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => return Ok(render_err(StatusCode::BAD_REQUEST, &msg)),
        Err(e) => return Err(e),
    };
    if let Some(ref submitted_ver) = form.q_ver {
        let expected_ver = pay_links::questions_fingerprint(&link.custom_questions);
        if submitted_ver.trim() != expected_ver {
            return Ok(render_err(
                StatusCode::CONFLICT,
                "The checkout questions for this item were updated — please review and answer them below.",
            ));
        }
    }
    if let Err(err) = pay_links::validate_question_answers(&link, &form.answers, false) {
        match err {
            AppError::BadRequest(msg) => return Ok(render_err(StatusCode::BAD_REQUEST, &msg)),
            other => return Err(other),
        }
    }

    let quote = if link.currency == "SATS" {
        None
    } else {
        match state.rates.quote(&link.currency) {
            Ok(q) => Some(q),
            Err(_) => {
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Bitcoin price is temporarily unavailable. Please try again in a minute.",
                ));
            }
        }
    };

    let charge = match pay_links::resolve_charge_with_qty(
        &link,
        form.preset.as_deref(),
        form.amount.as_deref(),
        form.quantity.as_deref(),
        quote.as_ref(),
        state.config.max_invoice_sats,
    ) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => return Ok(render_err(StatusCode::BAD_REQUEST, &msg)),
        Err(AppError::Unavailable(msg)) => {
            return Ok(render_err(StatusCode::SERVICE_UNAVAILABLE, &msg));
        }
        Err(e) => return Err(e),
    };

    if let Err(err) = pay_links::check_availability(&link, charge.quantity, now) {
        return Ok(render_avail_err(&link, err));
    }

    // Acquire a creation slot BEFORE consuming the single-use PoW nonce so a
    // busy-server 503 never wastes a legitimate buyer's solved challenge.
    let _slot = match tokio::time::timeout(
        Duration::from_millis(500),
        CREATE_SLOTS.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(slot)) => slot,
        _ => {
            return Ok(render_err(
                StatusCode::SERVICE_UNAVAILABLE,
                "The payment server is busy right now. Please try again in a moment.",
            ))
        }
    };

    // Atomically claim an in-flight per-IP slot AND evaluate+increment the
    // attempt counter so concurrent bursts from one IP cannot race past
    // `MAX_OPEN_INVOICES_PER_IP` or `IP_ATTEMPTS_BEFORE_POW`.
    let Some((in_flight_guard, required_bits)) = state.pow.try_claim_create_turn(
        &ip,
        still_open_for_ip.len(),
        pay_links::MAX_OPEN_INVOICES_PER_IP,
        open_count,
        open_for_link,
        now,
    ) else {
        let msg = open_limit_message(oldest_open_exp, now);
        return Ok(render_err_opts(
            &link,
            StatusCode::TOO_MANY_REQUESTS,
            Some(&msg),
            true,
        ));
    };

    if !plain_lan {
        if let Some(req_bits) = required_bits {
            let outcome = match (form.pow_challenge.as_deref(), form.pow_nonce.as_deref()) {
                (Some(challenge), Some(nonce)) => crate::pow::verify_outcome_for_client(
                    &link.slug, &ip, challenge, nonce, now, req_bits,
                ),
                _ => crate::pow::VerifyOutcome::Invalid,
            };
            match outcome {
                crate::pow::VerifyOutcome::Valid => {}
                crate::pow::VerifyOutcome::Expired => {
                    return Ok(render_err(
                        StatusCode::BAD_REQUEST,
                        "The quick anti-spam check expired while this page was open. Please wait a moment for the fresh check below and try again.",
                    ));
                }
                crate::pow::VerifyOutcome::Invalid => {
                    return Ok(render_err(
                        StatusCode::BAD_REQUEST,
                        "Please wait a moment for the quick anti-spam check below to finish, then try again.",
                    ));
                }
            }
        }
    }

    // Charge the global Pay Page creation quota ONLY after valid slug, contact,
    // availability, and PoW checks succeed so unauthenticated junk cannot burn it.
    if !state.pow.allow_global_create() {
        return Ok(render_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many payment attempts right now. Please wait a moment and try again.",
        ));
    }

    let invoice_id = new_id("inv");
    let est_price_meta: Option<serde_json::Value> = if charge.fiat_currency.is_none() {
        state.rates.quote("USD").ok().map(|q| {
            serde_json::json!({
                "currency": "USD",
                "rate": format!("{:.2}", q.fiat_per_btc),
                "source": q.source,
                "at": q.quoted_at,
            })
        })
    } else {
        None
    };

    let fresh_address = || {
        let wallet = state.wallet.clone();
        let id = invoice_id.clone();
        async move {
            tokio::task::spawn_blocking(move || wallet.receive_addresses(&id))
                .await
                .map_err(|e| AppError::Internal(format!("wallet task failed: {e}")))?
                .map_err(|e| AppError::Internal(format!("wallet unavailable: {e}")))
        }
    };

    enum InsertOutcome {
        Created(String),
        AddressInUse,
        Disabled,
        GlobalPaused,
        Deleted(bool),
        Paused(String, bool),
        PriceChanged(Box<PayLink>),
        ContactRequired(Box<PayLink>),
        QuestionsChanged(Box<PayLink>, String),
        QuantityPolicyChanged(Box<PayLink>),
        Unavailable(Box<PayLink>, pay_links::AvailabilityError),
    }

    // Fetch a fresh address and atomically re-check global toggles, link
    // state, price/currency, contact requirement, custom questions, quantity
    // policy, availability, open caps, address uniqueness, insert, and source
    // tagging inside one SQLite transaction. Retry once if an address collides
    // concurrently.
    let mut created_label: Option<String> = None;
    let public_base_trimmed = state
        .config
        .public_base_url
        .trim_end_matches('/')
        .to_string();
    for attempt in 0..2 {
        let addresses = match fresh_address().await {
            Ok(a) => a,
            Err(err) => {
                tracing::warn!(error = %err, "pay_links: wallet unavailable while creating invoice");
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The wallet is temporarily unavailable. Please try again in a moment.",
                ));
            }
        };
        let mut new_invoice = NewInvoice {
            id: invoice_id.clone(),
            store_id: s.id.clone(),
            order_id: None,
            amount_sats: charge.amount_sats,
            fiat_currency: charge.fiat_currency.clone(),
            fiat_amount: charge.fiat_amount.clone(),
            rate: charge.rate.clone(),
            rate_source: charge.rate_source.clone(),
            rate_locked_at: charge.rate_locked_at,
            ark_address: addresses.ark_address,
            // Stamped from `tx_now` inside the insert transaction right before commit.
            expires_at: 0,
            confs_required: 1,
            metadata_json: "{}".to_string(),
        };
        let store_id = s.id.clone();
        let raw_note_for_tx = form.note.clone();
        let raw_answers_for_tx = form.answers.clone();
        let link_id_for_cap = link.id.clone();
        let expected_fixed_for_tx = link.fixed_amount.clone();
        let expected_shipping_for_tx = link.shipping_amount.clone();
        let expected_currency_for_tx = link.currency.clone();
        let expected_questions_for_tx = link.custom_questions.clone();
        let shipping_amount_for_tx = charge.shipping_amount.clone();
        let qty_for_tx = charge.quantity;
        let contact_for_tx = buyer_contact.clone();
        let est_price_for_tx = est_price_meta.clone();
        let public_base_for_tx = public_base_trimmed.clone();
        let res = state
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let tx_now = now_unix();
                if !pay_links::is_enabled(&tx)? {
                    return Ok(InsertOutcome::Disabled);
                }
                if crate::shopkey::is_paused(&tx)? {
                    return Ok(InsertOutcome::GlobalPaused);
                }
                let Some(fresh) = pay_links::get_by_id(&tx, &store_id, &link_id_for_cap)? else {
                    let other = pay_links::has_any_available_public(&tx, &store_id, tx_now)?;
                    return Ok(InsertOutcome::Deleted(other));
                };
                if !fresh.active {
                    let other = pay_links::has_any_available_public(&tx, &store_id, tx_now)?;
                    return Ok(InsertOutcome::Paused(fresh.title, other));
                }
                if fresh.fixed_amount != expected_fixed_for_tx
                    || fresh.shipping_amount != expected_shipping_for_tx
                    || !fresh
                        .currency
                        .eq_ignore_ascii_case(&expected_currency_for_tx)
                {
                    return Ok(InsertOutcome::PriceChanged(Box::new(fresh)));
                }
                if fresh.require_contact && contact_for_tx.is_none() {
                    return Ok(InsertOutcome::ContactRequired(Box::new(fresh)));
                }
                if fresh.custom_questions != expected_questions_for_tx {
                    return Ok(InsertOutcome::QuestionsChanged(
                        Box::new(fresh),
                        "The checkout questions for this item were updated while you were checking out — please review and answer them below."
                            .to_string(),
                    ));
                }
                let fresh_answers =
                    match pay_links::validate_question_answers(&fresh, &raw_answers_for_tx, false) {
                        Ok(a) => a,
                        Err(AppError::BadRequest(msg)) => {
                            return Ok(InsertOutcome::QuestionsChanged(Box::new(fresh), msg));
                        }
                        Err(e) => return Err(e),
                    };
                let qty_allowed = qty_for_tx == 1
                    || (fresh.fixed_amount.is_some()
                        && fresh.allow_quantity
                        && qty_for_tx
                            <= fresh
                                .max_quantity
                                .clamp(1, pay_links::MAX_QUANTITY_HARD_CAP));
                if !qty_allowed {
                    return Ok(InsertOutcome::QuantityPolicyChanged(Box::new(fresh)));
                }
                if let Err(err) = pay_links::check_availability(&fresh, qty_for_tx, tx_now) {
                    return Ok(InsertOutcome::Unavailable(Box::new(fresh), err));
                }
                if pay_links::count_open_invoices(&tx, tx_now)? >= pay_links::MAX_OPEN_INVOICES {
                    return Err(AppError::TooManyRequests(
                        "Too many open payments right now. Please try again in a few minutes."
                            .into(),
                    ));
                }
                if pay_links::count_open_invoices_for_link(&tx, &link_id_for_cap, tx_now)?
                    >= pay_links::MAX_OPEN_INVOICES_PER_LINK
                {
                    return Err(AppError::TooManyRequests(
                        "This payment page has too many open payments right now. Please try again in a few minutes."
                            .into(),
                    ));
                }
                if invoice::ark_address_in_use(&tx, &new_invoice.ark_address)? {
                    return Ok(InsertOutcome::AddressInUse);
                }
                // Build invoice metadata and note from the freshly read PayLink so
                // concurrent title/return_url/allow_note edits or later Pay Page
                // deletions cannot desync checkout metadata or drop order tracking.
                let mut metadata = serde_json::Map::new();
                metadata.insert(
                    "pay_link_id".into(),
                    serde_json::Value::String(fresh.id.clone()),
                );
                metadata.insert(
                    "pay_link_slug".into(),
                    serde_json::Value::String(fresh.slug.clone()),
                );
                metadata.insert(
                    "pay_link_title".into(),
                    serde_json::Value::String(fresh.title.clone()),
                );
                metadata.insert(
                    "pay_link_qty".into(),
                    serde_json::Value::Number(serde_json::Number::from(qty_for_tx)),
                );
                if let Some(ref ship_amt) = shipping_amount_for_tx {
                    metadata.insert(
                        "pay_link_shipping_amount".into(),
                        serde_json::Value::String(ship_amt.clone()),
                    );
                    metadata.insert(
                        "pay_link_shipping_currency".into(),
                        serde_json::Value::String(fresh.currency.clone()),
                    );
                }
                if !fresh_answers.is_empty() {
                    if let Ok(val) = serde_json::to_value(&fresh_answers) {
                        metadata.insert("pay_link_answers".into(), val);
                    }
                }
                if fresh.is_store_item() {
                    metadata.insert("pay_link_track_order".into(), serde_json::Value::Bool(true));
                }
                if fresh.require_contact && contact_for_tx.is_some() {
                    metadata.insert("pay_link_had_contact".into(), serde_json::Value::Bool(true));
                }
                let has_custom_return = fresh.return_url.is_some();
                let ret_url = fresh
                    .return_url
                    .clone()
                    .unwrap_or_else(|| format!("{public_base_for_tx}/pay/{}", fresh.slug));
                if crate::routes::invoices::valid_return_url(&ret_url) {
                    metadata.insert("return_url".into(), serde_json::Value::String(ret_url));
                    if has_custom_return {
                        metadata.insert(
                            "pay_link_custom_return".into(),
                            serde_json::Value::Bool(true),
                        );
                    }
                }
                if is_test {
                    metadata.insert("test".into(), serde_json::Value::Bool(true));
                }
                if let Some(ep) = est_price_for_tx {
                    metadata.insert("est_price".into(), ep);
                }
                new_invoice.metadata_json = serde_json::Value::Object(metadata).to_string();
                let default_label = if qty_for_tx > 1 {
                    format!("{} × {}", fresh.title, qty_for_tx)
                } else {
                    fresh.title.clone()
                };
                let note_for_db = pay_links::clean_note(&fresh, raw_note_for_tx.as_deref())
                    .or_else(|| Some(default_label.clone()));

                new_invoice.expires_at = tx_now + pay_links::OPEN_SECS;
                invoice::insert_with_cap(
                    &tx,
                    &new_invoice,
                    invoice::MAX_OPEN_INVOICES,
                    invoice::MAX_OPEN_INVOICES_PER_STORE,
                )?;
                pay_links::finish_new_invoice(
                    &tx,
                    &store_id,
                    &new_invoice.id,
                    note_for_db.as_deref(),
                )?;
                if fresh.require_contact {
                    if let Some(ref contact) = contact_for_tx {
                        pay_links::store_invoice_contact(
                            &tx,
                            &store_id,
                            &new_invoice.id,
                            contact,
                            tx_now,
                        )?;
                    }
                }
                tx.commit()?;
                Ok(InsertOutcome::Created(default_label))
            })
            .await;

        match res {
            Ok(InsertOutcome::Created(label)) => {
                created_label = Some(label);
                break;
            }
            Ok(InsertOutcome::Disabled) => {
                return Ok(html_no_store_response(
                    StatusCode::NOT_FOUND,
                    pay_links::render_notice_html(
                        None,
                        None,
                        "Payment pages are not enabled",
                        "This server is not accepting payments through public pay pages right now.",
                        None,
                        None,
                        is_test,
                    ),
                ));
            }
            Ok(InsertOutcome::GlobalPaused) => {
                let html = pay_links::render_link_html_with_opts(
                    &s.name,
                    brand["logo"].as_str(),
                    &link,
                    pay_links::RenderLinkOpts {
                        is_test_mode: is_test,
                        paused: true,
                        error_msg: None,
                        pow: None,
                        now: Some(now_unix()),
                        storefront_href: None,
                        ..Default::default()
                    },
                );
                return Ok(html_no_store_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    html,
                ));
            }
            Ok(InsertOutcome::Deleted(other_active)) => {
                let (href, lbl) = if other_active {
                    (Some("/pay"), Some("Browse available items"))
                } else {
                    (None, None)
                };
                return Ok(html_no_store_response(
                    StatusCode::NOT_FOUND,
                    pay_links::render_notice_html(
                        Some(&s.name),
                        brand["logo"].as_str(),
                        "Payment page not found",
                        "We couldn't find that payment page. It may have been removed or the link may have a typo.",
                        href,
                        lbl,
                        is_test,
                    ),
                ));
            }
            Ok(InsertOutcome::Paused(title, other_active)) => {
                let (href, lbl) = if other_active {
                    (Some("/pay"), Some("Browse available items"))
                } else {
                    (None, None)
                };
                return Ok(html_no_store_response(
                    StatusCode::NOT_FOUND,
                    pay_links::render_notice_html(
                        Some(&s.name),
                        brand["logo"].as_str(),
                        &format!("{title} is paused"),
                        "This payment page is paused right now. Please check back later.",
                        href,
                        lbl,
                        is_test,
                    ),
                ));
            }
            Ok(InsertOutcome::PriceChanged(fresh)) => {
                return Ok(render_err_for(
                    &fresh,
                    StatusCode::CONFLICT,
                    Some(
                        "The price updated while you were checking out — please review the new amount below.",
                    ),
                ));
            }
            Ok(InsertOutcome::ContactRequired(fresh)) => {
                return Ok(render_err_for(
                    &fresh,
                    StatusCode::BAD_REQUEST,
                    Some("Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle so the seller can reach you."),
                ));
            }
            Ok(InsertOutcome::QuestionsChanged(fresh, msg)) => {
                return Ok(render_err_for(&fresh, StatusCode::CONFLICT, Some(&msg)));
            }
            Ok(InsertOutcome::QuantityPolicyChanged(fresh)) => {
                let msg = if fresh.allow_quantity {
                    "This page's quantity limit changed. Please choose a quantity and try again."
                } else {
                    "This page now accepts 1 unit per checkout. Please try again."
                };
                return Ok(render_err_for(&fresh, StatusCode::CONFLICT, Some(msg)));
            }
            Ok(InsertOutcome::Unavailable(fresh, err)) => {
                return Ok(render_avail_err(&fresh, err));
            }
            Ok(InsertOutcome::AddressInUse) if attempt == 0 => continue,
            Ok(InsertOutcome::AddressInUse) => {
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The wallet could not give a new payment address just now. Please try again in a moment.",
                ));
            }
            Err(AppError::TooManyRequests(msg)) => {
                return Ok(render_err(StatusCode::TOO_MANY_REQUESTS, &msg));
            }
            Err(AppError::Conflict(_)) if attempt == 0 => continue,
            Err(AppError::Conflict(_)) => {
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The wallet could not give a new payment address just now. Please try again in a moment.",
                ));
            }
            Err(err) => {
                tracing::warn!(error = %err, "pay_links: failed to save invoice");
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Could not start this payment just now. Please try again in a moment.",
                ));
            }
        }
    }
    let Some(default_label) = created_label else {
        return Ok(render_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "The wallet could not give a new payment address just now. Please try again in a moment.",
        ));
    };

    state.pow.commit_open_invoice(
        in_flight_guard,
        &ip,
        invoice_id.clone(),
        now.saturating_add(pay_links::OPEN_SECS),
        now,
    );

    let bolt11_desc = pay_links::bolt11_description_for_label(&default_label);
    let _ = issue_lightning(
        &state,
        &invoice_id,
        charge.amount_sats,
        &bolt11_desc,
        pay_links::OPEN_SECS,
    )
    .await;
    drop(_slot);

    let inv_id_for_branta = invoice_id.clone();
    let store_id_for_branta = s.id.clone();
    if let Ok(Some((ark, bolt11, exp))) = state
        .db
        .call(move |conn| {
            let inv = invoice::get(conn, &store_id_for_branta, &inv_id_for_branta)?;
            let ln = invoice::get_lightning_invoice(conn, &inv_id_for_branta)?;
            Ok(inv.map(|i| (i.ark_address, ln, i.expires_at)))
        })
        .await
    {
        crate::branta::enqueue_initial_best_effort(
            &state.db,
            invoice_id.clone(),
            "pay_page",
            charge.amount_sats,
            Some(ark),
            bolt11,
            pay_links::OPEN_SECS,
            exp,
        )
        .await;
    }

    Ok(Redirect::to(&format!("/i/{invoice_id}")).into_response())
}

fn parse_cart_spec_lenient(raw: &str) -> (Vec<pay_links::CartItemInput>, bool) {
    if let Ok(parsed) = pay_links::parse_cart_spec(raw) {
        return (parsed, false);
    }
    let mut out: Vec<pay_links::CartItemInput> = Vec::new();
    let mut idx_by_slug: HashMap<String, usize> = HashMap::new();
    let mut total_units: u32 = 0;
    let mut skipped = false;

    for part in raw.trim().split(',').take(64) {
        let seg = part.trim();
        if seg.is_empty() {
            continue;
        }
        let (raw_slug, raw_qty) = match seg.split_once(':') {
            Some((s, q)) => (s.trim(), q.trim()),
            None => (seg, "1"),
        };
        let Ok(slug) = pay_links::validate_slug(raw_slug) else {
            skipped = true;
            continue;
        };
        let Some(qty) = raw_qty
            .parse::<u32>()
            .ok()
            .filter(|q| (1..=pay_links::MAX_QUANTITY_HARD_CAP).contains(q))
        else {
            skipped = true;
            continue;
        };
        let avail = pay_links::MAX_CART_TOTAL_UNITS.saturating_sub(total_units);
        if avail == 0 {
            skipped = true;
            continue;
        }
        let add = qty.min(avail);
        if add < qty {
            skipped = true;
        }
        if let Some(&pos) = idx_by_slug.get(&slug) {
            let next = out[pos]
                .quantity
                .saturating_add(add)
                .min(pay_links::MAX_QUANTITY_HARD_CAP);
            let actual_add = next.saturating_sub(out[pos].quantity);
            if actual_add < add {
                skipped = true;
            }
            out[pos].quantity = next;
            total_units = total_units.saturating_add(actual_add);
        } else if out.len() < pay_links::MAX_CART_ITEMS {
            idx_by_slug.insert(slug.clone(), out.len());
            out.push(pay_links::CartItemInput {
                slug,
                quantity: add,
            });
            total_units = total_units.saturating_add(add);
        } else {
            skipped = true;
        }
    }
    (out, skipped)
}

struct EvaluatedCart {
    review_items: Vec<pay_links::CartReviewItem>,
    notices: Vec<String>,
    strict_error: Option<(StatusCode, String)>,
    open_scope_count: i64,
}

fn evaluate_cart_inputs(
    conn: &rusqlite::Connection,
    store_id: &str,
    inputs: &[pay_links::CartItemInput],
    now: i64,
    server_max_sats: i64,
) -> Result<EvaluatedCart, AppError> {
    let mut review_items: Vec<pay_links::CartReviewItem> = Vec::with_capacity(inputs.len());
    let mut notices: Vec<String> = Vec::new();
    let mut strict_error: Option<(StatusCode, String)> = None;
    let mut cart_currency: Option<String> = None;
    let mut running_units: u32 = 0;

    let all_slugs: Vec<String> = inputs.iter().map(|i| i.slug.clone()).collect();
    let links_by_slug = pay_links::get_by_slugs(conn, store_id, &all_slugs)?;

    for inp in inputs {
        let Some(link) = links_by_slug.get(&inp.slug).cloned() else {
            notices.push(format!(
                "An item in your cart ({}) is no longer available and was removed.",
                inp.slug
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::CONFLICT,
                    "One or more items in your cart are no longer available. Review your updated cart below."
                        .to_string(),
                )
            });
            continue;
        };
        if !link.active {
            notices.push(format!(
                "{} is paused right now and was removed from your cart.",
                link.title
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::CONFLICT,
                    "Your cart changed while you were checking out — review the updated items below."
                        .to_string(),
                )
            });
            continue;
        }
        if !link.show_in_directory {
            notices.push(format!(
                "{} must be paid on its own page and was removed from your cart.",
                link.title
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("{} must be paid on its own page.", link.title),
                )
            });
            continue;
        }
        let Some(ref fixed) = link.fixed_amount else {
            notices.push(format!(
                "{} does not have a fixed price — please pay for it on its own page.",
                link.title
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::BAD_REQUEST,
                    format!(
                        "{} does not have a fixed price and must be paid on its own page.",
                        link.title
                    ),
                )
            });
            continue;
        };
        match pay_links::availability(&link, now) {
            pay_links::LinkAvailability::Closed => {
                notices.push(format!(
                    "{} is closed and was removed from your cart.",
                    link.title
                ));
                strict_error.get_or_insert_with(|| {
                    (
                        StatusCode::CONFLICT,
                        "Your cart changed while you were checking out — review the updated items below."
                            .to_string(),
                    )
                });
                continue;
            }
            pay_links::LinkAvailability::Scheduled { opens_at } => {
                notices.push(format!(
                    "{} opens on {} and was removed from your cart.",
                    link.title,
                    pay_links::format_utc_timestamp(opens_at)
                ));
                strict_error.get_or_insert_with(|| {
                    (
                        StatusCode::CONFLICT,
                        "Your cart changed while you were checking out — review the updated items below."
                            .to_string(),
                    )
                });
                continue;
            }
            pay_links::LinkAvailability::SoldOut => {
                notices.push(format!(
                    "{} is sold out and was removed from your cart.",
                    link.title
                ));
                strict_error.get_or_insert_with(|| {
                    (
                        StatusCode::CONFLICT,
                        "Your cart changed while you were checking out — review the updated items below."
                            .to_string(),
                    )
                });
                continue;
            }
            pay_links::LinkAvailability::Available { remaining } => {
                if let Some(cur) = cart_currency
                    .as_deref()
                    .filter(|c| !c.eq_ignore_ascii_case(&link.currency))
                {
                    notices.push(format!(
                        "{} is priced in {} and cannot be combined with {} items. Pay for it separately.",
                        link.title, link.currency, cur
                    ));
                    strict_error.get_or_insert_with(|| {
                        (
                            StatusCode::BAD_REQUEST,
                            "All items in a cart must use the same currency. Please pay for items in other currencies separately."
                                .to_string(),
                        )
                    });
                    continue;
                }
                let max_qty =
                    pay_links::effective_cart_max_quantity(&link, now, Some(server_max_sats));
                if max_qty == 0 {
                    notices.push(format!(
                        "{} is currently unavailable and was removed from your cart.",
                        link.title
                    ));
                    strict_error.get_or_insert_with(|| {
                        (
                            StatusCode::CONFLICT,
                            "Your cart changed while you were checking out — review the updated items below."
                                .to_string(),
                        )
                    });
                    continue;
                }
                let budget = pay_links::MAX_CART_TOTAL_UNITS.saturating_sub(running_units);
                if budget == 0 {
                    notices.push(format!(
                        "Cart is limited to {} total units; {} was removed.",
                        pay_links::MAX_CART_TOTAL_UNITS,
                        link.title
                    ));
                    strict_error.get_or_insert_with(|| {
                        (
                            StatusCode::BAD_REQUEST,
                            format!(
                                "Cart is limited to {} total units per checkout.",
                                pay_links::MAX_CART_TOTAL_UNITS
                            ),
                        )
                    });
                    continue;
                }
                let eff_cap = max_qty.min(budget);
                let final_qty = inp.quantity.clamp(1, eff_cap);
                if final_qty < inp.quantity {
                    let stock_clamped =
                        link.allow_quantity && remaining.is_some_and(|r| i64::from(final_qty) == r);
                    if !link.allow_quantity {
                        notices.push(format!(
                            "{} is limited to 1 per order (adjusted to 1).",
                            link.title
                        ));
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                format!("{} is limited to 1 per order.", link.title),
                            )
                        });
                    } else if stock_clamped {
                        let rem = remaining.unwrap_or(i64::from(final_qty));
                        notices.push(if rem == 1 {
                            format!(
                                "Quantity for {} was adjusted to 1 (only 1 left).",
                                link.title
                            )
                        } else {
                            format!(
                                "Quantity for {} was adjusted to {final_qty} (only {rem} left).",
                                link.title
                            )
                        });
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::CONFLICT,
                                format!(
                                    "Only {rem} left in stock for {}. Review your updated cart below.",
                                    link.title
                                ),
                            )
                        });
                    } else if budget < max_qty {
                        notices.push(format!(
                            "Quantity for {} was adjusted to {final_qty} (cart is limited to {} total units).",
                            link.title,
                            pay_links::MAX_CART_TOTAL_UNITS
                        ));
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                format!(
                                    "Cart is limited to {} total units per checkout.",
                                    pay_links::MAX_CART_TOTAL_UNITS
                                ),
                            )
                        });
                    } else {
                        notices.push(format!(
                            "Quantity for {} was adjusted to {final_qty}.",
                            link.title
                        ));
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                format!(
                                    "{} allows a quantity between 1 and {max_qty}.",
                                    link.title
                                ),
                            )
                        });
                    }
                }
                let (clean_str, _) =
                    pay_links::validate_amount_for_currency(fixed, &link.currency)?;
                let unit_minor = pay_links::amount_to_minor_units(&link.currency, &clean_str)?;
                let line_minor = unit_minor.saturating_mul(i128::from(final_qty));
                let unit_display = pay_links::format_minor_display(&link.currency, unit_minor);
                let line_total_display =
                    pay_links::format_minor_display(&link.currency, line_minor);
                let shipping_minor = pay_links::shipping_minor_for_link(&link)?;
                let shipping_display = if shipping_minor > 0 {
                    Some(pay_links::format_minor_display(
                        &link.currency,
                        shipping_minor,
                    ))
                } else {
                    None
                };
                cart_currency.get_or_insert_with(|| link.currency.clone());
                running_units = running_units.saturating_add(final_qty);
                review_items.push(pay_links::CartReviewItem {
                    link,
                    quantity: final_qty,
                    max_quantity: max_qty,
                    unit_display,
                    line_total_display,
                    unit_minor: i64::try_from(unit_minor).unwrap_or(i64::MAX),
                    shipping_minor: i64::try_from(shipping_minor).unwrap_or(i64::MAX),
                    shipping_display,
                });
            }
        }
    }

    let open_scope_count = match review_items.len() {
        0 => 0,
        1 => pay_links::count_open_invoices_for_link(conn, &review_items[0].link.id, now)?,
        _ => pay_links::count_open_cart_invoices(conn, now)?,
    };

    Ok(EvaluatedCart {
        review_items,
        notices,
        strict_error,
        open_scope_count,
    })
}

/// `GET /pay/cart` — stateless SSR review & checkout page for a multi-item storefront cart.
/// Reads `?i=slug1:2,slug2:1` (or lets `pay-cart.js` hydrate from `sessionStorage`).
pub async fn public_cart_get(
    State(state): State<AppState>,
    Query(query): Query<CartQuery>,
    headers: HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    let now = now_unix();
    let raw_spec = query.i.unwrap_or_default();
    let had_query_items = !raw_spec.trim().is_empty();
    let (parsed_inputs, skipped_invalid) = parse_cart_spec_lenient(&raw_spec);
    let max_sats = state.config.max_invoice_sats;

    let (enabled, store_opt, brand, paused, open_count, eval) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    serde_json::Value::Null,
                    false,
                    0,
                    EvaluatedCart {
                        review_items: Vec::new(),
                        notices: Vec::new(),
                        strict_error: None,
                        open_scope_count: 0,
                    },
                ));
            }
            let Some(s) = store::first(conn)? else {
                return Ok((
                    true,
                    None,
                    serde_json::Value::Null,
                    false,
                    0,
                    EvaluatedCart {
                        review_items: Vec::new(),
                        notices: Vec::new(),
                        strict_error: None,
                        open_scope_count: 0,
                    },
                ));
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let open_count = pay_links::count_open_invoices(conn, now)?;
            let mut eval = evaluate_cart_inputs(conn, &s.id, &parsed_inputs, now, max_sats)?;
            if skipped_invalid {
                eval.notices.insert(
                    0,
                    "Some items in that cart link were invalid and were skipped.".into(),
                );
            }
            Ok((true, Some(s), brand, paused, open_count, eval))
        })
        .await?;

    if !enabled {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not enabled",
                "This server is not accepting payments through public pay pages right now.",
                None,
                None,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not ready yet",
                "Please check back shortly.",
                None,
                None,
                is_test,
            ),
        ));
    };

    let challenge = if !paused
        && !eval.review_items.is_empty()
        && !is_plain_http_lan(&state.config, &headers, &ip)
    {
        state
            .pow
            .difficulty_for_link(&ip, open_count, eval.open_scope_count, now)
            .map(|bits| crate::pow::issue_for_client("cart", &ip, now, bits))
    } else {
        None
    };

    let html = pay_links::render_cart_html(
        &s.name,
        brand["logo"].as_str(),
        &eval.review_items,
        &eval.notices,
        pay_links::RenderCartOpts {
            is_test_mode: is_test,
            paused,
            error_msg: None,
            pow: challenge.as_ref(),
            had_query_items,
            ..Default::default()
        },
    );
    Ok(html_no_store_response(StatusCode::OK, html))
}

/// `POST /pay/cart` — validate all cart items in Rust, create one combined
/// single-use Bitcoin invoice with immutable line items, and redirect (`303 See Other`)
/// to `/i/{invoice_id}`.
pub async fn public_cart_submit(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let form = parse_cart_submit_pairs(pairs);
    let is_test = state.config.mode == "test";
    if is_cross_site_post(&headers, &state.config.public_base_url) {
        return Ok(cross_site_forbidden_response("/pay/cart", is_test));
    }
    let now = now_unix();
    let max_sats = state.config.max_invoice_sats;
    let candidate_ip_open = state.pow.candidate_open_invoice_ids(&ip, now);
    let candidate_ip_open_db = candidate_ip_open.clone();

    let strict_parsed = pay_links::parse_cart_spec(&form.items);
    let (lenient_inputs, _) = match &strict_parsed {
        Ok(items) => (items.clone(), false),
        Err(_) => parse_cart_spec_lenient(&form.items),
    };
    let inputs_for_db = lenient_inputs.clone();

    let (enabled, store_opt, brand, paused, open_count, eval, still_open_for_ip, oldest_open_exp) =
        state
            .db
            .call(move |conn| {
                let enabled = pay_links::is_enabled(conn)?;
                if !enabled {
                    return Ok((
                        false,
                        None,
                        serde_json::Value::Null,
                        false,
                        0,
                        EvaluatedCart {
                            review_items: Vec::new(),
                            notices: Vec::new(),
                            strict_error: None,
                            open_scope_count: 0,
                        },
                        Vec::new(),
                        None,
                    ));
                }
                let Some(s) = store::first(conn)? else {
                    return Ok((
                        true,
                        None,
                        serde_json::Value::Null,
                        false,
                        0,
                        EvaluatedCart {
                            review_items: Vec::new(),
                            notices: Vec::new(),
                            strict_error: None,
                            open_scope_count: 0,
                        },
                        Vec::new(),
                        None,
                    ));
                };
                let brand = crate::brand::view(conn)?;
                let paused = crate::shopkey::is_paused(conn)?;
                let open_count = pay_links::count_open_invoices(conn, now)?;
                let eval = evaluate_cart_inputs(conn, &s.id, &inputs_for_db, now, max_sats)?;
                let still_open_for_ip =
                    pay_links::filter_still_open_invoice_ids(conn, &candidate_ip_open_db, now)?;
                let oldest_open_exp =
                    if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP {
                        pay_links::oldest_open_invoice_expires_at(conn, &still_open_for_ip, now)?
                    } else {
                        None
                    };
                Ok((
                    true,
                    Some(s),
                    brand,
                    paused,
                    open_count,
                    eval,
                    still_open_for_ip,
                    oldest_open_exp,
                ))
            })
            .await?;
    if enabled && store_opt.is_some() {
        state
            .pow
            .reconcile_open_invoice_ids(&ip, &candidate_ip_open, &still_open_for_ip, now);
    }

    if !enabled {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not enabled",
                "This server is not accepting payments through public pay pages right now.",
                None,
                None,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment pages are not ready yet",
                "Please check back shortly.",
                None,
                None,
                is_test,
            ),
        ));
    };

    let plain_lan = is_plain_http_lan(&state.config, &headers, &ip);

    let render_cart_err_opts = |items: &[pay_links::CartReviewItem],
                                notices: &[String],
                                status: StatusCode,
                                msg: Option<&str>,
                                override_paused: bool,
                                open_scope: i64,
                                open_limit_hit: bool| {
        let eval_now = now_unix();
        let eff_paused = paused || override_paused;
        let challenge = if !eff_paused && !items.is_empty() && !plain_lan {
            state
                .pow
                .difficulty_for_link(&ip, open_count, open_scope, eval_now)
                .map(|bits| crate::pow::issue_for_client("cart", &ip, eval_now, bits))
        } else {
            None
        };
        let html = pay_links::render_cart_html(
            &s.name,
            brand["logo"].as_str(),
            items,
            notices,
            pay_links::RenderCartOpts {
                is_test_mode: is_test,
                paused: eff_paused,
                error_msg: msg,
                pow: challenge.as_ref(),
                contact_email: form.contact_email.as_deref(),
                contact_handle: form.contact_handle.as_deref(),
                note: form.note.as_deref(),
                answers: Some(&form.answers),
                had_query_items: true,
                open_limit_hit,
            },
        );
        let mut resp = html_no_store_response(status, html);
        if status == StatusCode::TOO_MANY_REQUESTS {
            resp.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                HeaderValue::from_static("60"),
            );
        }
        resp
    };
    let render_cart_err_with_scope = |items: &[pay_links::CartReviewItem],
                                      notices: &[String],
                                      status: StatusCode,
                                      msg: Option<&str>,
                                      override_paused: bool,
                                      open_scope: i64| {
        render_cart_err_opts(
            items,
            notices,
            status,
            msg,
            override_paused,
            open_scope,
            false,
        )
    };
    let render_cart_err = |items: &[pay_links::CartReviewItem],
                           notices: &[String],
                           status: StatusCode,
                           msg: Option<&str>,
                           override_paused: bool| {
        render_cart_err_with_scope(
            items,
            notices,
            status,
            msg,
            override_paused,
            eval.open_scope_count,
        )
    };

    if paused {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::SERVICE_UNAVAILABLE,
            None,
            true,
        ));
    }

    let parsed_inputs = match strict_parsed {
        Ok(items) => items,
        Err(AppError::BadRequest(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::BAD_REQUEST,
                Some(&msg),
                false,
            ));
        }
        Err(e) => return Err(e),
    };
    if parsed_inputs.is_empty() {
        return Ok(render_cart_err(
            &[],
            &[],
            StatusCode::BAD_REQUEST,
            Some("Your cart is empty."),
            false,
        ));
    }
    if eval.review_items.is_empty() {
        let status = eval
            .strict_error
            .as_ref()
            .map(|(st, _)| *st)
            .unwrap_or(StatusCode::CONFLICT);
        return Ok(render_cart_err(
            &[],
            &eval.notices,
            status,
            Some("The items in your cart are no longer available."),
            false,
        ));
    }
    if let Some((status, msg)) = &eval.strict_error {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            *status,
            Some(msg),
            false,
        ));
    }
    if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP {
        let msg = open_limit_message(oldest_open_exp, now);
        return Ok(render_cart_err_opts(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some(&msg),
            false,
            eval.open_scope_count,
            true,
        ));
    }
    if open_count >= pay_links::MAX_OPEN_INVOICES {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some("Too many open payments right now. Please try again in a few minutes."),
            false,
        ));
    }
    if eval.review_items.len() > 1 {
        if eval.open_scope_count >= pay_links::MAX_OPEN_CART_INVOICES {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::TOO_MANY_REQUESTS,
                Some("Too many open cart checkouts right now. Please try again in a few minutes."),
                false,
            ));
        }
    } else if eval.open_scope_count >= pay_links::MAX_OPEN_INVOICES_PER_LINK {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some("This payment page has too many open payments right now. Please try again in a few minutes."),
            false,
        ));
    }

    let any_require_contact = eval.review_items.iter().any(|it| it.link.require_contact);
    let buyer_contact = match pay_links::validate_buyer_contact(
        any_require_contact,
        form.contact_email.as_deref(),
        form.contact_handle.as_deref(),
    ) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::BAD_REQUEST,
                Some(&msg),
                false,
            ));
        }
        Err(e) => return Err(e),
    };
    for it in &eval.review_items {
        if let Some(submitted_ver) = form.q_vers.get(&it.link.slug) {
            let expected_ver = pay_links::questions_fingerprint(&it.link.custom_questions);
            if submitted_ver.trim() != expected_ver {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::CONFLICT,
                    Some(&format!(
                        "The checkout questions for {} were updated — please review and answer them below.",
                        it.link.title
                    )),
                    false,
                ));
            }
        }
        if let Err(err) = pay_links::validate_question_answers(&it.link, &form.answers, true) {
            match err {
                AppError::BadRequest(msg) => {
                    return Ok(render_cart_err(
                        &eval.review_items,
                        &eval.notices,
                        StatusCode::BAD_REQUEST,
                        Some(&msg),
                        false,
                    ));
                }
                other => return Err(other),
            }
        }
    }

    let cart_currency = eval.review_items[0].link.currency.clone();
    let quote = if cart_currency == "SATS" {
        None
    } else {
        match state.rates.quote(&cart_currency) {
            Ok(q) => Some(q),
            Err(_) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("Bitcoin price is temporarily unavailable. Please try again in a minute."),
                    false,
                ));
            }
        }
    };

    let charge_pairs: Vec<(&PayLink, u32)> = eval
        .review_items
        .iter()
        .map(|it| (&it.link, it.quantity))
        .collect();
    let charge = match pay_links::resolve_cart_charge(&charge_pairs, quote.as_ref(), max_sats) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::BAD_REQUEST,
                Some(&msg),
                false,
            ));
        }
        Err(AppError::Unavailable(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::SERVICE_UNAVAILABLE,
                Some(&msg),
                false,
            ));
        }
        Err(e) => return Err(e),
    };

    // Acquire a creation slot BEFORE consuming the single-use PoW nonce so a
    // busy-server 503 never wastes a legitimate buyer's solved challenge.
    let _slot = match tokio::time::timeout(
        Duration::from_millis(500),
        CREATE_SLOTS.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(slot)) => slot,
        _ => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::SERVICE_UNAVAILABLE,
                Some("The payment server is busy right now. Please try again in a moment."),
                false,
            ));
        }
    };

    // Atomically claim an in-flight per-IP slot AND evaluate+increment the
    // attempt counter so concurrent cart bursts from one IP cannot race past
    // `MAX_OPEN_INVOICES_PER_IP` or `IP_ATTEMPTS_BEFORE_POW`.
    let Some((in_flight_guard, required_bits)) = state.pow.try_claim_create_turn(
        &ip,
        still_open_for_ip.len(),
        pay_links::MAX_OPEN_INVOICES_PER_IP,
        open_count,
        eval.open_scope_count,
        now,
    ) else {
        let msg = open_limit_message(oldest_open_exp, now);
        return Ok(render_cart_err_opts(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some(&msg),
            false,
            eval.open_scope_count,
            true,
        ));
    };

    if !plain_lan {
        if let Some(req_bits) = required_bits {
            let outcome = match (form.pow_challenge.as_deref(), form.pow_nonce.as_deref()) {
                (Some(challenge), Some(nonce)) => crate::pow::verify_outcome_for_client(
                    "cart", &ip, challenge, nonce, now, req_bits,
                ),
                _ => crate::pow::VerifyOutcome::Invalid,
            };
            match outcome {
                crate::pow::VerifyOutcome::Valid => {}
                crate::pow::VerifyOutcome::Expired => {
                    return Ok(render_cart_err(
                        &eval.review_items,
                        &eval.notices,
                        StatusCode::BAD_REQUEST,
                        Some("The quick anti-spam check expired while this page was open. Please wait a moment for the fresh check below and try again."),
                        false,
                    ));
                }
                crate::pow::VerifyOutcome::Invalid => {
                    return Ok(render_cart_err(
                        &eval.review_items,
                        &eval.notices,
                        StatusCode::BAD_REQUEST,
                        Some("Please wait a moment for the quick anti-spam check below to finish, then try again."),
                        false,
                    ));
                }
            }
        }
    }

    // Charge the global Pay Page creation quota ONLY after valid cart, contact,
    // availability, and PoW checks succeed so unauthenticated junk cannot burn it.
    if !state.pow.allow_global_create() {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some("Too many payment attempts right now. Please wait a moment and try again."),
            false,
        ));
    }

    let invoice_id = new_id("inv");
    let est_price_meta: Option<serde_json::Value> = if charge.fiat_currency.is_none() {
        state.rates.quote("USD").ok().map(|q| {
            serde_json::json!({
                "currency": "USD",
                "rate": format!("{:.2}", q.fiat_per_btc),
                "source": q.source,
                "at": q.quoted_at,
            })
        })
    } else {
        None
    };

    let fresh_address = || {
        let wallet = state.wallet.clone();
        let id = invoice_id.clone();
        async move {
            tokio::task::spawn_blocking(move || wallet.receive_addresses(&id))
                .await
                .map_err(|e| AppError::Internal(format!("wallet task failed: {e}")))?
                .map_err(|e| AppError::Internal(format!("wallet unavailable: {e}")))
        }
    };

    #[derive(Clone)]
    struct ExpectedCartItem {
        link_id: String,
        fixed_amount: String,
        shipping_amount: Option<String>,
        currency: String,
        quantity: u32,
        custom_questions: Vec<pay_links::CustomQuestion>,
    }

    // Snapshot expected per-item pricing, shipping, quantity, and questions
    // so the atomic SQLite transaction aborts with 409 if any item's price,
    // flat shipping, questions, availability, or policy changed between quote
    // and insert (TOCTOU guard).
    let expected_specs: Vec<ExpectedCartItem> = eval
        .review_items
        .iter()
        .map(|it| ExpectedCartItem {
            link_id: it.link.id.clone(),
            fixed_amount: it.link.fixed_amount.clone().unwrap_or_default(),
            shipping_amount: it.link.shipping_amount.clone(),
            currency: it.link.currency.clone(),
            quantity: it.quantity,
            custom_questions: it.link.custom_questions.clone(),
        })
        .collect();

    enum CartInsertOutcome {
        Created(String),
        AddressInUse,
        Disabled,
        GlobalPaused,
        ContactRequired(Vec<pay_links::CartReviewItem>, Vec<String>, i64),
        PriceChanged(Vec<pay_links::CartReviewItem>, Vec<String>, i64),
        CartChanged(String, Vec<pay_links::CartReviewItem>, Vec<String>, i64),
    }

    let mut created_label: Option<String> = None;
    let public_base_trimmed = state
        .config
        .public_base_url
        .trim_end_matches('/')
        .to_string();

    for attempt in 0..2 {
        let addresses = match fresh_address().await {
            Ok(a) => a,
            Err(err) => {
                tracing::warn!(error = %err, "pay_links cart: wallet unavailable while creating invoice");
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("The wallet is temporarily unavailable. Please try again in a moment."),
                    false,
                ));
            }
        };
        let mut new_invoice = NewInvoice {
            id: invoice_id.clone(),
            store_id: s.id.clone(),
            order_id: None,
            amount_sats: charge.amount_sats,
            fiat_currency: charge.fiat_currency.clone(),
            fiat_amount: charge.fiat_amount.clone(),
            rate: charge.rate.clone(),
            rate_source: charge.rate_source.clone(),
            rate_locked_at: charge.rate_locked_at,
            ark_address: addresses.ark_address,
            // Stamped from `tx_now` inside the insert transaction right before commit.
            expires_at: 0,
            confs_required: 1,
            metadata_json: "{}".to_string(),
        };
        let store_id = s.id.clone();
        let raw_note_for_tx = form.note.clone();
        let raw_answers_for_tx = form.answers.clone();
        let contact_for_tx = buyer_contact.clone();
        let est_price_for_tx = est_price_meta.clone();
        let public_base_for_tx = public_base_trimmed.clone();
        let expected_for_tx = expected_specs.clone();
        let parsed_for_tx = parsed_inputs.clone();
        let stored_template = charge.items.clone();
        let shipping_amount_for_tx = charge.shipping_amount.clone();

        let res = state
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let tx_now = now_unix();
                if !pay_links::is_enabled(&tx)? {
                    return Ok(CartInsertOutcome::Disabled);
                }
                if crate::shopkey::is_paused(&tx)? {
                    return Ok(CartInsertOutcome::GlobalPaused);
                }

                let mut fresh_links: Vec<(PayLink, u32)> = Vec::with_capacity(expected_for_tx.len());
                let mut fresh_answers: Vec<pay_links::QuestionAnswer> = Vec::new();
                let mut any_fresh_contact = false;
                let mut any_fresh_note = false;
                let mut any_fresh_store = expected_for_tx.len() > 1;

                for exp in &expected_for_tx {
                    let Some(fresh) = pay_links::get_by_id(&tx, &store_id, &exp.link_id)? else {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            "One or more items in your cart are no longer available. Review your updated cart below."
                                .to_string(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    };
                    if !fresh.active || !fresh.show_in_directory {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            "Your cart changed while you were checking out — review the updated items below."
                                .to_string(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    if fresh.fixed_amount.as_deref() != Some(exp.fixed_amount.as_str())
                        || fresh.shipping_amount != exp.shipping_amount
                        || !fresh.currency.eq_ignore_ascii_case(&exp.currency)
                    {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::PriceChanged(
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    let qty_allowed = exp.quantity == 1
                        || (fresh.allow_quantity
                            && exp.quantity
                                <= fresh
                                    .max_quantity
                                    .clamp(1, pay_links::MAX_QUANTITY_HARD_CAP));
                    if !qty_allowed {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            "Quantity limits changed while you were checking out — review your updated cart below."
                                .to_string(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    if let Err(err) = pay_links::check_availability(&fresh, exp.quantity, tx_now) {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            err.message(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    if fresh.custom_questions != exp.custom_questions {
                        let updated = evaluate_cart_inputs(
                            &tx,
                            &store_id,
                            &parsed_for_tx,
                            tx_now,
                            max_sats,
                        )?;
                        return Ok(CartInsertOutcome::CartChanged(
                            format!(
                                "The checkout questions for {} were updated while you were checking out — please review and answer them below.",
                                fresh.title
                            ),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    match pay_links::validate_question_answers(&fresh, &raw_answers_for_tx, true) {
                        Ok(mut item_answers) => fresh_answers.append(&mut item_answers),
                        Err(AppError::BadRequest(msg)) => {
                            let updated = evaluate_cart_inputs(
                                &tx,
                                &store_id,
                                &parsed_for_tx,
                                tx_now,
                                max_sats,
                            )?;
                            return Ok(CartInsertOutcome::CartChanged(
                                msg,
                                updated.review_items,
                                updated.notices,
                                updated.open_scope_count,
                            ));
                        }
                        Err(e) => return Err(e),
                    }
                    any_fresh_contact |= fresh.require_contact;
                    any_fresh_note |= fresh.allow_note;
                    any_fresh_store |= fresh.is_store_item();
                    fresh_links.push((fresh, exp.quantity));
                }

                if any_fresh_contact && contact_for_tx.is_none() {
                    let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                    return Ok(CartInsertOutcome::ContactRequired(
                        updated.review_items,
                        updated.notices,
                        updated.open_scope_count,
                    ));
                }
                if pay_links::count_open_invoices(&tx, tx_now)? >= pay_links::MAX_OPEN_INVOICES {
                    return Err(AppError::TooManyRequests(
                        "Too many open payments right now. Please try again in a few minutes."
                            .into(),
                    ));
                }
                if fresh_links.len() > 1 {
                    if pay_links::count_open_cart_invoices(&tx, tx_now)?
                        >= pay_links::MAX_OPEN_CART_INVOICES
                    {
                        return Err(AppError::TooManyRequests(
                            "Too many open cart checkouts right now. Please try again in a few minutes."
                                .into(),
                        ));
                    }
                } else if let Some((only, _)) = fresh_links.first() {
                    if pay_links::count_open_invoices_for_link(&tx, &only.id, tx_now)?
                        >= pay_links::MAX_OPEN_INVOICES_PER_LINK
                    {
                        return Err(AppError::TooManyRequests(
                            "This payment page has too many open payments right now. Please try again in a few minutes."
                                .into(),
                        ));
                    }
                }
                if invoice::ark_address_in_use(&tx, &new_invoice.ark_address)? {
                    return Ok(CartInsertOutcome::AddressInUse);
                }

                // Refresh line-item titles/slugs from freshly locked PayLinks.
                let mut stored_items = stored_template;
                for (item, (fresh, _)) in stored_items.iter_mut().zip(fresh_links.iter()) {
                    item.title = fresh.title.clone();
                    item.slug = fresh.slug.clone();
                }

                let mut metadata = serde_json::Map::new();
                metadata.insert("pay_link_cart".into(), serde_json::Value::Bool(true));

                let default_label = if fresh_links.len() == 1 {
                    let (ref only, qty) = fresh_links[0];
                    metadata.insert(
                        "pay_link_id".into(),
                        serde_json::Value::String(only.id.clone()),
                    );
                    metadata.insert(
                        "pay_link_slug".into(),
                        serde_json::Value::String(only.slug.clone()),
                    );
                    metadata.insert(
                        "pay_link_title".into(),
                        serde_json::Value::String(only.title.clone()),
                    );
                    metadata.insert(
                        "pay_link_qty".into(),
                        serde_json::Value::Number(serde_json::Number::from(qty)),
                    );
                    if qty > 1 {
                        format!("{} × {qty}", only.title)
                    } else {
                        only.title.clone()
                    }
                } else {
                    let summary = pay_links::format_cart_summary(&stored_items);
                    metadata.insert(
                        "pay_link_title".into(),
                        serde_json::Value::String(summary.clone()),
                    );
                    // Keep pay_link_qty = 1 so legacy single-item display consumers never
                    // double-multiply the already itemized summary label.
                    metadata.insert(
                        "pay_link_qty".into(),
                        serde_json::Value::Number(serde_json::Number::from(1u64)),
                    );
                    summary
                };

                if let (Some(ref ship_amt), Some((first_fresh, _))) =
                    (&shipping_amount_for_tx, fresh_links.first())
                {
                    metadata.insert(
                        "pay_link_shipping_amount".into(),
                        serde_json::Value::String(ship_amt.clone()),
                    );
                    metadata.insert(
                        "pay_link_shipping_currency".into(),
                        serde_json::Value::String(first_fresh.currency.clone()),
                    );
                }
                if !fresh_answers.is_empty() {
                    if let Ok(val) = serde_json::to_value(&fresh_answers) {
                        metadata.insert("pay_link_answers".into(), val);
                    }
                }

                if any_fresh_store {
                    metadata.insert("pay_link_track_order".into(), serde_json::Value::Bool(true));
                }
                if any_fresh_contact && contact_for_tx.is_some() {
                    metadata.insert("pay_link_had_contact".into(), serde_json::Value::Bool(true));
                }

                // Use a custom return URL only when every item in the cart shares the
                // exact same custom return URL; otherwise return cleanly to `/pay`.
                let shared_custom_return: Option<String> = fresh_links
                    .first()
                    .and_then(|(first, _)| first.return_url.as_ref())
                    .filter(|first_url| {
                        fresh_links
                            .iter()
                            .all(|(l, _)| l.return_url.as_deref() == Some(first_url.as_str()))
                    })
                    .cloned();
                let has_custom_return = shared_custom_return.is_some();
                let ret_url = shared_custom_return
                    .unwrap_or_else(|| format!("{public_base_for_tx}/pay"));
                if crate::routes::invoices::valid_return_url(&ret_url) {
                    metadata.insert("return_url".into(), serde_json::Value::String(ret_url));
                    metadata.insert(
                        "pay_link_custom_return".into(),
                        serde_json::Value::Bool(has_custom_return),
                    );
                }
                if is_test {
                    metadata.insert("test".into(), serde_json::Value::Bool(true));
                }
                if let Some(ep) = est_price_for_tx {
                    metadata.insert("est_price".into(), ep);
                }
                new_invoice.metadata_json = serde_json::Value::Object(metadata).to_string();

                let note_for_db =
                    pay_links::clean_cart_note(any_fresh_note, raw_note_for_tx.as_deref())
                        .or_else(|| Some(default_label.clone()));

                new_invoice.expires_at = tx_now + pay_links::OPEN_SECS;
                invoice::insert_with_cap(
                    &tx,
                    &new_invoice,
                    invoice::MAX_OPEN_INVOICES,
                    invoice::MAX_OPEN_INVOICES_PER_STORE,
                )?;
                pay_links::finish_new_invoice(
                    &tx,
                    &store_id,
                    &new_invoice.id,
                    note_for_db.as_deref(),
                )?;
                pay_links::store_invoice_line_items(
                    &tx,
                    &store_id,
                    &new_invoice.id,
                    &stored_items,
                )?;
                if let Some(contact) = contact_for_tx.as_ref().filter(|_| any_fresh_contact) {
                    pay_links::store_invoice_contact(
                        &tx,
                        &store_id,
                        &new_invoice.id,
                        contact,
                        tx_now,
                    )?;
                }
                tx.commit()?;
                Ok(CartInsertOutcome::Created(default_label))
            })
            .await;

        match res {
            Ok(CartInsertOutcome::Created(label)) => {
                created_label = Some(label);
                break;
            }
            Ok(CartInsertOutcome::Disabled) => {
                return Ok(html_no_store_response(
                    StatusCode::NOT_FOUND,
                    pay_links::render_notice_html(
                        None,
                        None,
                        "Payment pages are not enabled",
                        "This server is not accepting payments through public pay pages right now.",
                        None,
                        None,
                        is_test,
                    ),
                ));
            }
            Ok(CartInsertOutcome::GlobalPaused) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    None,
                    true,
                ));
            }
            Ok(CartInsertOutcome::ContactRequired(
                updated_items,
                updated_notices,
                updated_scope,
            )) => {
                return Ok(render_cart_err_with_scope(
                    &updated_items,
                    &updated_notices,
                    StatusCode::BAD_REQUEST,
                    Some("Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle so the seller can reach you."),
                    false,
                    updated_scope,
                ));
            }
            Ok(CartInsertOutcome::PriceChanged(updated_items, updated_notices, updated_scope)) => {
                return Ok(render_cart_err_with_scope(
                    &updated_items,
                    &updated_notices,
                    StatusCode::CONFLICT,
                    Some("Prices updated while you were checking out — please review the new total below."),
                    false,
                    updated_scope,
                ));
            }
            Ok(CartInsertOutcome::CartChanged(
                msg,
                updated_items,
                updated_notices,
                updated_scope,
            )) => {
                let err_msg = if updated_items.is_empty() {
                    "The items in your cart are no longer available."
                } else {
                    msg.as_str()
                };
                return Ok(render_cart_err_with_scope(
                    &updated_items,
                    &updated_notices,
                    StatusCode::CONFLICT,
                    Some(err_msg),
                    false,
                    updated_scope,
                ));
            }
            Ok(CartInsertOutcome::AddressInUse) if attempt == 0 => continue,
            Ok(CartInsertOutcome::AddressInUse) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("The wallet could not give a new payment address just now. Please try again in a moment."),
                    false,
                ));
            }
            Err(AppError::TooManyRequests(msg)) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::TOO_MANY_REQUESTS,
                    Some(&msg),
                    false,
                ));
            }
            Err(AppError::Conflict(_)) if attempt == 0 => continue,
            Err(AppError::Conflict(_)) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("The wallet could not give a new payment address just now. Please try again in a moment."),
                    false,
                ));
            }
            Err(err) => {
                tracing::warn!(error = %err, "pay_links cart: failed to save invoice");
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("Could not start this payment just now. Please try again in a moment."),
                    false,
                ));
            }
        }
    }

    let Some(default_label) = created_label else {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::SERVICE_UNAVAILABLE,
            Some("The wallet could not give a new payment address just now. Please try again in a moment."),
            false,
        ));
    };

    state.pow.commit_open_invoice(
        in_flight_guard,
        &ip,
        invoice_id.clone(),
        now.saturating_add(pay_links::OPEN_SECS),
        now,
    );

    let bolt11_desc = pay_links::bolt11_description_for_label(&default_label);
    let _ = issue_lightning(
        &state,
        &invoice_id,
        charge.amount_sats,
        &bolt11_desc,
        pay_links::OPEN_SECS,
    )
    .await;
    drop(_slot);

    let inv_id_for_branta = invoice_id.clone();
    let store_id_for_branta = s.id.clone();
    if let Ok(Some((ark, bolt11, exp))) = state
        .db
        .call(move |conn| {
            let inv = invoice::get(conn, &store_id_for_branta, &inv_id_for_branta)?;
            let ln = invoice::get_lightning_invoice(conn, &inv_id_for_branta)?;
            Ok(inv.map(|i| (i.ark_address, ln, i.expires_at)))
        })
        .await
    {
        crate::branta::enqueue_initial_best_effort(
            &state.db,
            invoice_id.clone(),
            "pay_page",
            charge.amount_sats,
            Some(ark),
            bolt11,
            pay_links::OPEN_SECS,
            exp,
        )
        .await;
    }

    Ok(Redirect::to(&format!("/i/{invoice_id}")).into_response())
}

/// `GET /api/v1/admin/pay-links` — list payment links and feature toggle state.
pub async fn admin_list(
    State(state): State<AppState>,
    auth: OwnerAuth,
) -> Result<Json<AdminListResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let (enabled, links, accent) = state
        .db
        .call(move |conn| {
            Ok((
                pay_links::is_enabled(conn)?,
                pay_links::list(conn, &store_id)?,
                crate::brand::accent(conn)?,
            ))
        })
        .await?;
    Ok(Json(AdminListResponse {
        enabled,
        public_base: state
            .config
            .public_base_url
            .trim_end_matches('/')
            .to_string(),
        links,
        accent,
    }))
}

/// `POST /api/v1/admin/pay-links/enabled` — turn public Payment Links on or off.
pub async fn admin_set_enabled(
    State(state): State<AppState>,
    _auth: OwnerAuth,
    Json(req): Json<SetEnabledRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let enabled = req.enabled;
    let img_cache = state.pay_link_image_cache.clone();
    state
        .db
        .call(move |conn| {
            pay_links::set_enabled(conn, enabled)?;
            img_cache.invalidate_all();
            Ok(())
        })
        .await?;
    Ok(Json(serde_json::json!({ "enabled": enabled })))
}

/// `POST /api/v1/admin/pay-links` — create a new payment link.
pub async fn admin_create(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Json(req): Json<CreateLinkRequest>,
) -> Result<(StatusCode, Json<PayLink>), AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let input = CreatePayLink {
        slug: req.slug,
        title: req.title,
        description: req.description,
        currency: req.currency,
        fixed_amount: req.fixed_amount,
        shipping_amount: req.shipping_amount,
        shipping_note: req.shipping_note,
        presets: req.presets,
        allow_custom: req.allow_custom,
        min_sats: req.min_sats,
        max_sats: req.max_sats,
        allow_note: req.allow_note,
        return_url: req.return_url,
        allow_quantity: req.allow_quantity,
        max_quantity: req.max_quantity,
        stock_limit: req.stock_limit,
        closes_at: req.closes_at,
        show_in_directory: req.show_in_directory,
        hide_when_sold_out: req.hide_when_sold_out,
        sort_order: req.sort_order,
        require_contact: req.require_contact,
        kind: req.kind,
        custom_questions: req.custom_questions,
        opens_at: req.opens_at,
        allow_waitlist: req.allow_waitlist,
    };
    let created = state
        .db
        .call(move |conn| pay_links::create(conn, &store_id, input, now))
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `PATCH /api/v1/admin/pay-links/{id}` — update copy, price, flat shipping,
/// custom questions, scheduled drop, waitlist, return page, quantity, stock cap /
/// restock, close date, storefront visibility, or sort order.
pub async fn admin_update(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<UpdateLinkRequest>,
) -> Result<Json<PayLink>, AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let patch = pay_links::UpdatePayLink {
        title: req.title,
        description: req.description,
        fixed_amount: req.fixed_amount,
        shipping_amount: req.shipping_amount,
        shipping_note: req.shipping_note,
        allow_note: req.allow_note,
        return_url: req.return_url,
        allow_quantity: req.allow_quantity,
        max_quantity: req.max_quantity,
        stock_limit: req.stock_limit,
        closes_at: req.closes_at,
        show_in_directory: req.show_in_directory,
        hide_when_sold_out: req.hide_when_sold_out,
        sort_order: req.sort_order,
        require_contact: req.require_contact,
        kind: req.kind,
        custom_questions: req.custom_questions,
        opens_at: req.opens_at,
        allow_waitlist: req.allow_waitlist,
    };
    let updated = state
        .db
        .call(move |conn| pay_links::update(conn, &store_id, &id, patch, now))
        .await?;
    let Some(link) = updated else {
        return Err(AppError::NotFound);
    };
    Ok(Json(link))
}

/// `GET /api/v1/admin/pay-links/orders` — list Store item Pay Page orders
/// (unprocessed first, then processed newest first) for the owner checklist.
pub async fn admin_list_orders(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Query(q): Query<OrdersQuery>,
) -> Result<Json<AdminOrdersResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let limit = q.limit.unwrap_or(200);
    let (orders, open_count) = state
        .db
        .call(move |conn| {
            let orders = pay_links::list_orders(conn, &store_id, limit)?;
            let open_count = pay_links::count_open_orders(conn, &store_id)?;
            Ok((orders, open_count))
        })
        .await?;
    Ok(Json(AdminOrdersResponse { orders, open_count }))
}

/// `GET /api/v1/admin/pay-links/orders.csv` — export Store Pay Page fulfillment
/// orders as UTF-8 CSV (including decrypted buyer contact and notes for
/// external fulfillment). Accepts `?scope=all` (default) or `?scope=open`.
pub async fn admin_export_orders_csv(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Query(q): Query<OrdersCsvQuery>,
) -> Result<Response, AppError> {
    use axum::http::header::CONTENT_DISPOSITION;

    let (open_only, scope_label, filename) = match q.scope.as_deref().map(str::trim) {
        None | Some("") | Some("all") => (
            false,
            "all",
            "attachment; filename=\"ebp-store-orders.csv\"",
        ),
        Some("open") => (
            true,
            "open",
            "attachment; filename=\"ebp-store-orders-open.csv\"",
        ),
        Some(_) => {
            return Err(AppError::BadRequest(
                "scope must be 'all' or 'open'.".into(),
            ));
        }
    };

    let store_id = auth.store.id.clone();
    let rows = state
        .db
        .call(move |conn| {
            let rows = pay_links::load_orders_csv_rows(conn, &store_id, open_only)?;
            crate::audit::record(
                conn,
                &store_id,
                "pay_link.orders_csv_exported",
                Some(scope_label),
            )?;
            Ok(rows)
        })
        .await?;
    let store_id_for_render = auth.store.id.clone();
    let csv = tokio::task::spawn_blocking(move || {
        pay_links::render_orders_csv(&store_id_for_render, &rows)
    })
    .await
    .map_err(|e| AppError::Internal(format!("orders CSV export task failed: {e}")))?;

    Ok((
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8"),
            (CONTENT_DISPOSITION, filename),
            (CACHE_CONTROL, "no-store"),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        csv,
    )
        .into_response())
}

/// `POST /api/v1/admin/pay-links/orders/{id}/handle` — mark a Store item order
/// processed (or reopen it), optionally clearing the buyer's stored contact.
pub async fn admin_handle_order(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<HandleOrderRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let handled = req.handled;
    let clear_contact = req.clear_contact;
    if clear_contact && !handled {
        return Err(AppError::BadRequest(
            "Mark the order as processed before clearing buyer contact, or clear the contact directly."
                .into(),
        ));
    }
    let (contact_cleared, open_count) = state
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            if !pay_links::set_order_handled(&tx, &store_id, &id, handled, now)? {
                return Err(AppError::NotFound);
            }
            let action = if handled {
                "pay_link.order_handled"
            } else {
                "pay_link.order_reopened"
            };
            crate::audit::record(&tx, &store_id, action, Some(&id))?;
            let mut cleared = false;
            if clear_contact {
                cleared = pay_links::clear_invoice_contact(&tx, &store_id, &id)?;
                if cleared {
                    crate::audit::record(&tx, &store_id, "invoice.contact_cleared", Some(&id))?;
                }
            }
            let open_count = pay_links::count_open_orders(&tx, &store_id)?;
            tx.commit()?;
            Ok((cleared, open_count))
        })
        .await?;
    Ok(Json(serde_json::json!({
        "handled": handled,
        "contact_cleared": contact_cleared,
        "open_count": open_count,
    })))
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
    let cache_control = if cached.matches_version(q.v.as_deref()) {
        ADMIN_IMMUTABLE_IMAGE_CACHE
    } else {
        ADMIN_FALLBACK_IMAGE_CACHE
    };
    let corp = HeaderName::from_static("cross-origin-resource-policy");
    let etag_str = cached.etag.to_str().unwrap_or("");
    if if_none_match(&headers, etag_str) {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
                (ETAG, cached.etag),
                (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
                (corp, HeaderValue::from_static("same-origin")),
            ],
        )
            .into_response());
    }
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static(cached.content_type)),
            (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
            (ETAG, cached.etag),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
            (corp, HeaderValue::from_static("same-origin")),
        ],
        cached.bytes,
    )
        .into_response())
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

/// `GET /api/v1/admin/pay-links/{id}/waitlist` — list decrypted waitlist signups
/// for one Pay Page (owner only).
pub async fn admin_list_waitlist(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<AdminWaitlistResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let entries = state
        .db
        .call(move |conn| {
            if pay_links::get_by_id(conn, &store_id, &id)?.is_none() {
                return Err(AppError::NotFound);
            }
            pay_links::list_waitlist_entries(conn, &store_id, &id)
        })
        .await?;
    let count = entries.len();
    Ok(Json(AdminWaitlistResponse { entries, count }))
}

/// `GET /api/v1/admin/pay-links/{id}/waitlist.csv` — export decrypted waitlist
/// contacts as UTF-8 CSV (owner only, audited, `Cache-Control: no-store`).
pub async fn admin_export_waitlist_csv(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    use axum::http::header::CONTENT_DISPOSITION;

    let store_id = auth.store.id.clone();
    let (slug, entries) = state
        .db
        .call(move |conn| {
            let Some(link) = pay_links::get_by_id(conn, &store_id, &id)? else {
                return Err(AppError::NotFound);
            };
            let entries = pay_links::list_waitlist_entries(conn, &store_id, &id)?;
            crate::audit::record(
                conn,
                &store_id,
                "pay_link.waitlist_csv_exported",
                Some(&link.slug),
            )?;
            Ok((link.slug, entries))
        })
        .await?;
    let csv = pay_links::render_waitlist_csv(&entries);
    let safe_slug: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let disp = format!(
        "attachment; filename=\"ebp-waitlist-{}.csv\"",
        if safe_slug.is_empty() {
            "item"
        } else {
            &safe_slug
        }
    );
    Ok((
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                CONTENT_DISPOSITION,
                HeaderValue::from_str(&disp).unwrap_or_else(|_| {
                    HeaderValue::from_static("attachment; filename=\"ebp-waitlist.csv\"")
                }),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        ],
        csv,
    )
        .into_response())
}

/// `DELETE /api/v1/admin/pay-links/{id}/waitlist` — clear all waitlist signups
/// for one Pay Page after notifying interested buyers (owner only, audited).
pub async fn admin_clear_waitlist(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let removed = state
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            let Some(link) = pay_links::get_by_id(&tx, &store_id, &id)? else {
                return Err(AppError::NotFound);
            };
            let removed = pay_links::clear_waitlist(&tx, &store_id, &id)?;
            crate::audit::record(
                &tx,
                &store_id,
                "pay_link.waitlist_cleared",
                Some(&link.slug),
            )?;
            tx.commit()?;
            Ok(removed)
        })
        .await?;
    Ok(Json(serde_json::json!({ "removed": removed })))
}

/// `POST /api/v1/admin/pay-links/{id}/toggle` — pause or resume one payment link.
pub async fn admin_toggle(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<ToggleRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let active = req.active;
    let img_cache = state.pay_link_image_cache.clone();
    let found = state
        .db
        .call(move |conn| {
            let ok = pay_links::set_active(conn, &store_id, &id, active, now)?;
            if ok {
                img_cache.invalidate_all();
            }
            Ok(ok)
        })
        .await?;
    if !found {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "active": active })))
}

/// `DELETE /api/v1/admin/pay-links/{id}` — delete a payment link (paid history stays).
pub async fn admin_delete(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let store_id = auth.store.id.clone();
    let img_cache = state.pay_link_image_cache.clone();
    let found = state
        .db
        .call(move |conn| {
            let ok = pay_links::delete(conn, &store_id, &id)?;
            if ok {
                img_cache.invalidate_all();
            }
            Ok(ok)
        })
        .await?;
    if !found {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod cross_site_tests {
    use super::is_cross_site_post;
    use axum::http::{header, HeaderMap, HeaderValue};

    #[test]
    fn rejects_non_same_origin_sec_fetch_site_and_bad_origins() {
        let base = "https://pay.example.com";

        for bad_sfs in ["cross-site", "same-site", "none", ""] {
            let mut h = HeaderMap::new();
            h.insert("sec-fetch-site", HeaderValue::from_str(bad_sfs).unwrap());
            assert!(
                is_cross_site_post(&h, base),
                "Sec-Fetch-Site: {bad_sfs:?} must be refused"
            );
        }

        for bad_origin in [
            "null",
            "not-a-url",
            "https://evil.example",
            "http://pay.example.com",
            "https://pay.example.com:8443",
            "https://sub.pay.example.com",
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
            h.insert(header::ORIGIN, HeaderValue::from_str(bad_origin).unwrap());
            assert!(
                is_cross_site_post(&h, base),
                "Origin: {bad_origin:?} must be refused"
            );
        }

        let mut ok = HeaderMap::new();
        ok.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        ok.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
        ok.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://pay.example.com"),
        );
        assert!(!is_cross_site_post(&ok, base));

        // Browsers send Origin: null + Sec-Fetch-Site: same-origin on HTML
        // form POSTs when Referrer-Policy: no-referrer is active (e.g. privacy
        // extensions or cached pages). Same-origin Sec-Fetch-Site vouches for
        // it, while cross-site + Origin: null is still rejected.
        let mut ok_null_same_origin = HeaderMap::new();
        ok_null_same_origin.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        ok_null_same_origin.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
        ok_null_same_origin.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!is_cross_site_post(&ok_null_same_origin, base));

        let mut bad_null_cross_site = HeaderMap::new();
        bad_null_cross_site.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        bad_null_cross_site.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
        bad_null_cross_site.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(is_cross_site_post(&bad_null_cross_site, base));

        // Loopback dev/test servers work over http with matching Host/Origin.
        let mut local = HeaderMap::new();
        local.insert(header::HOST, HeaderValue::from_static("localhost:3000"));
        local.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:3000"),
        );
        assert!(!is_cross_site_post(&local, "http://localhost:3000"));
    }

    #[test]
    fn fuzz_is_cross_site_post() {
        use crate::fuzz::{cases, Rng};

        let sfs_seeds: &[&[u8]] = &[
            b"same-origin",
            b"cross-site",
            b"same-site",
            b"none",
            b"SAME-ORIGIN",
            b"",
        ];
        let origin_seeds: &[&[u8]] = &[
            b"https://pay.example.com",
            b"http://pay.example.com",
            b"https://evil.example",
            b"https://pay.example.com:8443",
            b"null",
            b"javascript:alert(1)",
            b"ftp://pay.example.com",
            b"http://localhost:3000",
        ];
        let host_seeds: &[&[u8]] = &[
            b"pay.example.com",
            b"pay.example.com:443",
            b"evil.example",
            b"pay.example.com@evil.example",
            b"pay.example.com/evil",
            b"localhost:3000",
        ];
        let bases = [
            "https://pay.example.com",
            "http://localhost:3000",
            "not-a-url",
        ];

        for case in 0..cases(600) {
            let mut rng = Rng::for_case(0xC055_517E, case);
            let base = bases[rng.below(bases.len() as u64) as usize];

            let mut h = HeaderMap::new();
            let sfs_bytes = if rng.below(3) == 0 {
                None
            } else if rng.below(2) == 0 {
                let seed = sfs_seeds[rng.below(sfs_seeds.len() as u64) as usize];
                Some(rng.mutate(seed))
            } else {
                Some(rng.bytes(32))
            };
            if let Some(ref b) = sfs_bytes {
                if let Ok(v) = HeaderValue::from_bytes(b) {
                    h.insert("sec-fetch-site", v);
                }
            }
            if rng.below(3) != 0 {
                let ob = if rng.below(2) == 0 {
                    let seed = origin_seeds[rng.below(origin_seeds.len() as u64) as usize];
                    rng.mutate(seed)
                } else {
                    rng.bytes(64)
                };
                if let Ok(v) = HeaderValue::from_bytes(&ob) {
                    h.insert(header::ORIGIN, v);
                }
            }
            if rng.below(3) != 0 {
                let hb = if rng.below(2) == 0 {
                    let seed = host_seeds[rng.below(host_seeds.len() as u64) as usize];
                    rng.mutate(seed)
                } else {
                    rng.bytes(48)
                };
                if let Ok(v) = HeaderValue::from_bytes(&hb) {
                    h.insert(header::HOST, v);
                }
            }

            // Must never panic on arbitrary headers.
            let blocked = is_cross_site_post(&h, base);

            // Invariant 1: any present non-same-origin Sec-Fetch-Site MUST block.
            if let Some(v) = h.get("sec-fetch-site") {
                let is_same = v
                    .to_str()
                    .ok()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("same-origin"));
                if !is_same {
                    assert!(
                        blocked,
                        "case {case}: bad Sec-Fetch-Site {v:?} was not blocked"
                    );
                }
            }

            // Invariant 2: Origin: null without Sec-Fetch-Site: same-origin MUST block.
            if let Some(orig) = h.get(header::ORIGIN) {
                if orig
                    .to_str()
                    .ok()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("null"))
                {
                    let has_sfs_same = h.get("sec-fetch-site").is_some_and(|v| {
                        v.to_str()
                            .ok()
                            .is_some_and(|s| s.trim().eq_ignore_ascii_case("same-origin"))
                    });
                    if !has_sfs_same {
                        assert!(
                            blocked,
                            "case {case}: Origin: null without same-origin SFS was not blocked"
                        );
                    }
                }
            }

            // Invariant 3: HTTP downgrade against an HTTPS public_base_url MUST block
            // even if Host matches the Origin.
            let mut downgrade = HeaderMap::new();
            downgrade.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
            downgrade.insert(
                header::ORIGIN,
                HeaderValue::from_static("http://pay.example.com"),
            );
            assert!(
                is_cross_site_post(&downgrade, "https://pay.example.com"),
                "case {case}: HTTP downgrade must be blocked"
            );
        }
    }

    #[test]
    fn plain_http_lan_pow_bypass_covers_lan_hosts_and_blocks_public_spoof() {
        let lan_cfg = crate::config::Config {
            public_base_url: "http://localhost:8080".into(),
            ..Default::default()
        };
        for (host, ip) in [
            ("192.168.1.50:8080", "192.168.1.10"),
            ("[fd00::1]:8080", "fd00:1:2:3::/64"),
            ("pay.local:8080", "192.168.1.10"),
            ("pay.lan:8080", "10.0.0.5"),
            ("ebp.home.arpa:8080", "192.168.1.10"),
            ("bitcoin.internal:8080", "192.168.1.10"),
            ("shopbox:8080", "192.168.1.10"),
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
            assert!(
                super::is_plain_http_lan(&lan_cfg, &h, ip),
                "expected LAN bypass for host={host}, ip={ip}"
            );
        }

        // Loopback still runs PoW so local tests exercise the full flow.
        let mut lo = HeaderMap::new();
        lo.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
        assert!(!super::is_plain_http_lan(&lan_cfg, &lo, "127.0.0.1"));

        // Spoofing Host: 192.168.1.5 against a public-hostname server must NOT skip PoW.
        let pub_cfg = crate::config::Config {
            public_base_url: "http://pay.example.com".into(),
            ..Default::default()
        };
        let mut spoof = HeaderMap::new();
        spoof.insert(header::HOST, HeaderValue::from_static("192.168.1.5"));
        assert!(!super::is_plain_http_lan(&pub_cfg, &spoof, "172.17.0.1"));

        // Public IPv6 literals must NEVER be misclassified as LAN hostnames.
        let pub_v6_cfg = crate::config::Config {
            public_base_url: "http://[2001:db8::1]:8080".into(),
            ..Default::default()
        };
        assert!(!super::is_plain_http_lan(&pub_v6_cfg, &spoof, "172.17.0.1"));
        for bad_host in [
            "[2606:4700:4700::1111]:8080",
            "2606:4700:4700::1111",
            "3232235777",
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_str(bad_host).unwrap());
            assert!(
                !super::is_plain_http_lan(&lan_cfg, &h, "192.168.1.10"),
                "public IPv6 / decimal IPv4 host={bad_host} must not skip PoW"
            );
        }

        // Proxy headers or trust_proxy_headers must disable plain-HTTP LAN bypass.
        let proxy_cfg = crate::config::Config {
            public_base_url: "http://localhost:8080".into(),
            trust_proxy_headers: true,
            ..Default::default()
        };
        assert!(!super::is_plain_http_lan(
            &proxy_cfg,
            &spoof,
            "192.168.1.10"
        ));
        for hdr in [
            "x-forwarded-for",
            "x-forwarded-host",
            "x-real-ip",
            "forwarded",
            "x-forwarded-proto",
        ] {
            let mut h = spoof.clone();
            h.insert(
                axum::http::header::HeaderName::from_static(hdr),
                HeaderValue::from_static("pay.example.com"),
            );
            assert!(
                !super::is_plain_http_lan(&lan_cfg, &h, "192.168.1.10"),
                "proxy header {hdr} must disable plain-HTTP LAN bypass"
            );
        }

        let https_cfg = crate::config::Config {
            public_base_url: "https://localhost:8080".into(),
            ..Default::default()
        };
        assert!(!super::is_plain_http_lan(
            &https_cfg,
            &spoof,
            "192.168.1.10"
        ));
    }

    #[test]
    fn lan_ip_and_hostname_helpers_enforce_exact_private_ranges() {
        for priv_ip in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "169.254.1.1",
            "fc00::1",
            "fd00::1",
            "fdff::1",
            "fe80::1",
            "fe81::1",
            "febf::1",
            "[fe80::1]/64",
        ] {
            assert!(
                super::is_private_lan_ip(priv_ip),
                "{priv_ip} should be private LAN IP"
            );
        }
        for pub_ip in [
            "172.15.255.255",
            "172.32.0.1",
            "127.0.0.1",
            "8.8.8.8",
            "fbff::1",
            "fe00::1",
            "fec0::1",
            "2001:db8::1",
            "::1",
            "not-an-ip",
        ] {
            assert!(
                !super::is_private_lan_ip(pub_ip),
                "{pub_ip} must not be private LAN IP"
            );
        }

        for ok_host in [
            "my-shop.local",
            "my-box",
            "pay-1.lan",
            "fe80::1",
            "[fc00::1]",
        ] {
            assert!(
                super::is_lan_hostname(ok_host),
                "{ok_host} should be LAN hostname"
            );
        }
        for bad_host in [
            "",
            "localhost",
            "127.0.0.1",
            "[::1]",
            "pay.example.com",
            "my_box",
            "shop/1",
        ] {
            assert!(
                !super::is_lan_hostname(bad_host),
                "{bad_host} must not be LAN hostname"
            );
        }
    }

    #[test]
    fn create_link_request_defaults_currency_to_sats_and_allow_custom_to_true() {
        let req: super::CreateLinkRequest =
            serde_json::from_str(r#"{"slug":"coffee","title":"Coffee"}"#).unwrap();
        assert_eq!(req.currency, "SATS");
        assert!(req.allow_custom);
        assert!(!req.allow_quantity);
        assert_eq!(req.max_quantity, None);
        assert_eq!(req.stock_limit, None);
        assert_eq!(req.closes_at, None);
        assert!(req.show_in_directory);
        assert!(!req.hide_when_sold_out);
        assert_eq!(req.sort_order, 0);
        assert!(!req.require_contact);
        assert_eq!(req.kind, crate::pay_links::KIND_SIMPLE);
        assert_eq!(req.shipping_amount, None);
        assert_eq!(req.shipping_note, None);
        assert!(req.custom_questions.is_empty());
        assert_eq!(req.opens_at, None);
        assert!(!req.allow_waitlist);
    }

    #[test]
    fn update_link_request_distinguishes_omitted_from_explicit_null() {
        let omitted: super::UpdateLinkRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.fixed_amount, None);
        assert_eq!(omitted.stock_limit, None);
        assert_eq!(omitted.opens_at, None);
        assert_eq!(omitted.closes_at, None);
        assert_eq!(omitted.return_url, None);
        assert_eq!(omitted.require_contact, None);
        assert_eq!(omitted.kind, None);
        assert_eq!(omitted.shipping_amount, None);
        assert_eq!(omitted.shipping_note, None);
        assert_eq!(omitted.custom_questions, None);
        assert_eq!(omitted.allow_waitlist, None);

        let cleared: super::UpdateLinkRequest = serde_json::from_str(
            r#"{"stock_limit":null,"opens_at":null,"closes_at":null,"return_url":null,"shipping_amount":null,"shipping_note":null}"#,
        )
        .unwrap();
        assert_eq!(cleared.stock_limit, Some(None));
        assert_eq!(cleared.opens_at, Some(None));
        assert_eq!(cleared.closes_at, Some(None));
        assert_eq!(cleared.return_url, Some(None));
        assert_eq!(cleared.shipping_amount, Some(None));
        assert_eq!(cleared.shipping_note, Some(None));

        let set: super::UpdateLinkRequest = serde_json::from_str(
            r#"{"fixed_amount":"19.50","stock_limit":25,"opens_at":1790000000,"closes_at":1800000000,"return_url":"https://example.com/ok","sort_order":-5,"require_contact":true,"kind":"store","shipping_amount":"5.00","shipping_note":"US 48 states only","allow_waitlist":true,"custom_questions":[{"label":"Size","kind":"select","required":true,"options":["S","M","L"]}]}"#,
        )
        .unwrap();
        assert_eq!(set.fixed_amount.as_deref(), Some("19.50"));
        assert_eq!(set.stock_limit, Some(Some(25)));
        assert_eq!(set.opens_at, Some(Some(1_790_000_000)));
        assert_eq!(set.closes_at, Some(Some(1_800_000_000)));
        assert_eq!(
            set.return_url,
            Some(Some("https://example.com/ok".to_string()))
        );
        assert_eq!(set.sort_order, Some(-5));
        assert_eq!(set.require_contact, Some(true));
        assert_eq!(set.kind.as_deref(), Some("store"));
        assert_eq!(set.shipping_amount, Some(Some("5.00".to_string())));
        assert_eq!(
            set.shipping_note,
            Some(Some("US 48 states only".to_string()))
        );
        assert_eq!(set.allow_waitlist, Some(true));
        assert_eq!(set.custom_questions.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn pay_link_image_cache_generation_and_budget_bounds() {
        use std::collections::HashSet;
        use std::sync::Arc;

        assert_eq!(super::MAX_CACHED_IMAGE_BYTES, 8_388_608);

        let cache = super::PayLinkImageCache::new();
        let gen0 = match cache.lookup("coffee", 0) {
            super::ImageCacheLookup::Miss(g) => g,
            _ => panic!("cold cache must miss"),
        };
        let img = Arc::new(super::CachedPayLinkImage::new(
            "image/png",
            vec![0x89, b'P', b'N', b'G'],
        ));
        let mut slots = HashSet::new();
        slots.insert(("coffee".to_string(), 0u8));
        slots.insert(("coffee".to_string(), 1u8));
        cache.populate_if_unchanged(
            gen0,
            slots.clone(),
            Some((("coffee".to_string(), 0u8), img.clone())),
        );

        assert!(matches!(
            cache.lookup("coffee", 0),
            super::ImageCacheLookup::Hit(_)
        ));
        // Slot 1 is known active but not yet loaded -> Miss, not NotFound.
        assert!(matches!(
            cache.lookup("coffee", 1),
            super::ImageCacheLookup::Miss(g) if g == gen0
        ));
        // Slot 2 or unknown slug -> NotFound without touching SQLite.
        assert!(matches!(
            cache.lookup("coffee", 2),
            super::ImageCacheLookup::NotFound
        ));
        assert!(matches!(
            cache.lookup("unknown-slug", 0),
            super::ImageCacheLookup::NotFound
        ));

        // Invalidating bumps generation so stale cold reads cannot repopulate either enabled or disabled.
        cache.invalidate_all();
        let gen1 = match cache.lookup("coffee", 0) {
            super::ImageCacheLookup::Miss(g) => g,
            _ => panic!("invalidated cache must miss"),
        };
        assert_ne!(gen0, gen1);

        cache.populate_if_unchanged(gen0, slots, Some((("coffee".to_string(), 0u8), img)));
        assert!(matches!(
            cache.lookup("coffee", 0),
            super::ImageCacheLookup::Miss(g) if g == gen1
        ));

        cache.populate_disabled_if_unchanged(gen0);
        assert!(matches!(
            cache.lookup("coffee", 0),
            super::ImageCacheLookup::Miss(g) if g == gen1
        ));

        cache.populate_disabled_if_unchanged(gen1);
        assert!(matches!(
            cache.lookup("coffee", 0),
            super::ImageCacheLookup::NotFound
        ));
    }

    #[tokio::test]
    async fn evaluate_cart_inputs_budget_boundaries() {
        use crate::pay_links::{self, CartItemInput, CreatePayLink, KIND_STORE};

        let db = crate::db::Db::open(":memory:").unwrap();
        db.call(|conn| {
            let now = 1_764_000_000;
            let (s, _, _) = crate::store::create(conn, "Budget Shop", None)?;
            for (slug, title, max_q) in [
                ("bulk-a", "Bulk A", 50u32),
                ("bulk-b", "Bulk B", 50u32),
                ("cap-five", "Cap Five", 5u32),
                ("cap-ten", "Cap Ten", 10u32),
            ] {
                pay_links::create(
                    conn,
                    &s.id,
                    CreatePayLink {
                        slug: slug.into(),
                        title: title.into(),
                        currency: "USD".into(),
                        fixed_amount: Some("1.00".into()),
                        allow_custom: false,
                        allow_quantity: true,
                        max_quantity: Some(max_q),
                        kind: KIND_STORE.into(),
                        ..Default::default()
                    },
                    now,
                )?;
            }

            // 1. budget (5) < max_qty (10) -> clamped by cart total budget.
            let eval_lt = super::evaluate_cart_inputs(
                conn,
                &s.id,
                &[
                    CartItemInput {
                        slug: "bulk-a".into(),
                        quantity: 50,
                    },
                    CartItemInput {
                        slug: "bulk-b".into(),
                        quantity: 45,
                    },
                    CartItemInput {
                        slug: "cap-ten".into(),
                        quantity: 10,
                    },
                ],
                now,
                10_000_000,
            )?;
            assert_eq!(eval_lt.review_items.len(), 3);
            assert_eq!(eval_lt.review_items[2].quantity, 5);
            assert!(eval_lt.notices.iter().any(|n| n.contains(
                "Quantity for Cap Ten was adjusted to 5 (cart is limited to 100 total units)."
            )));

            // 2. budget (5) == max_qty (5) -> clamped by item max_quantity, NOT cart total budget.
            let eval_eq = super::evaluate_cart_inputs(
                conn,
                &s.id,
                &[
                    CartItemInput {
                        slug: "bulk-a".into(),
                        quantity: 50,
                    },
                    CartItemInput {
                        slug: "bulk-b".into(),
                        quantity: 45,
                    },
                    CartItemInput {
                        slug: "cap-five".into(),
                        quantity: 10,
                    },
                ],
                now,
                10_000_000,
            )?;
            assert_eq!(eval_eq.review_items.len(), 3);
            assert_eq!(eval_eq.review_items[2].quantity, 5);
            assert!(eval_eq
                .notices
                .iter()
                .any(|n| n == "Quantity for Cap Five was adjusted to 5."));
            assert!(!eval_eq
                .notices
                .iter()
                .any(|n| n.contains("100 total units")));

            // 3. budget == 0 -> third item removed with budget-exhausted notice.
            let eval_zero = super::evaluate_cart_inputs(
                conn,
                &s.id,
                &[
                    CartItemInput {
                        slug: "bulk-a".into(),
                        quantity: 50,
                    },
                    CartItemInput {
                        slug: "bulk-b".into(),
                        quantity: 50,
                    },
                    CartItemInput {
                        slug: "cap-five".into(),
                        quantity: 1,
                    },
                ],
                now,
                10_000_000,
            )?;
            assert_eq!(eval_zero.review_items.len(), 2);
            assert!(eval_zero
                .notices
                .iter()
                .any(|n| n.contains("Cap Five was removed")));
            Ok(())
        })
        .await
        .unwrap();
    }
}
