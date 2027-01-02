//! Per-client rate limiting for the PUBLIC checkout routes (`/i/*`).
//!
//! Beta hardening: the checkout page and its `/json`, `/status`, `/rails`
//! endpoints are unauthenticated and some touch the wallet (`/rails`), so an
//! anonymous client could hammer barkd. This is a small in-memory fixed-window
//! limiter (no external crate): `public_rate_limit_per_min` requests per
//! client per 60 s window, 0 disables it.
//!
//! Client identity: the TCP peer address (needs
//! `into_make_service_with_connect_info`, wired in main.rs). Behind a reverse
//! proxy every request shares the proxy's address, so set
//! `trust_proxy_headers = true` ONLY when a proxy you control overwrites
//! `X-Forwarded-For`; otherwise clients could spoof it to dodge the limit.
//!
//! Limits: state is per-process and resets on restart; it is a speed bump
//! against casual abuse, not a DDoS defence.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota};

use crate::util::now_unix;

const WINDOW_SECS: i64 = 60;
/// Prune stale windows when the table grows past this many clients.
const PRUNE_ABOVE: usize = 10_000;
/// Minimum seconds between full-table expiration sweeps when above `PRUNE_ABOVE`,
/// preventing unique-IP floods from turning every request into an O(N) scan.
const PRUNE_INTERVAL_SECS: i64 = 10;
/// Number of keyed-hash overflow shards used once more than `PRUNE_ABOVE` live
/// clients are active at once. Keeps memory strictly bounded without collapsing
/// every legitimate visitor and the owner into one shared bucket.
const OVERFLOW_SHARDS: usize = 1_024;

/// The password brake: every screen that checks the admin password or a code (sign-in,
/// backup, payout address, emergency exit, two-step settings, password change, update)
/// shares these, counted per client. Only tries that fail count (a try that succeeds is
/// given back, see [`limit_failed_tries`]), so the owner doing several things in a row is
/// never held up; a guesser gets five wrong tries a minute and thirty an hour.
pub const PASSWORD_TRIES_PER_MINUTE: u32 = 5;
pub const PASSWORD_TRIES_PER_HOUR: u32 = 30;
/// The same screens, all clients together (covers a misconfigured proxy that hides
/// who is who). Requests from a signed-in owner are not counted.
pub const PASSWORD_TRIES_ALL_CLIENTS_PER_MINUTE: u32 = 20;

/// Public health-check and own-domain verification probes: cheap individually,
/// but expensive when used to keep the server busy.
pub const PROBE_PER_IP_PER_MINUTE: u32 = 60;
pub const PROBE_GLOBAL_PER_MINUTE: u32 = 120;
/// Whole setup wizard, all clients together (the per-client limit stays 60/min).
pub const SETUP_GLOBAL_PER_MINUTE: u32 = 120;
/// All public checkout/pay pages together, on top of the per-client limit.
pub const PUBLIC_CHECKOUT_GLOBAL_PER_MINUTE: u32 = 600;
/// Public static media routes (`/brand/logo`, `/pay/{slug}/image`): separate
/// from `/i/*` checkouts so storefront grids with up to 50 item photos never
/// exhaust live checkout rate limits.
pub const PUBLIC_MEDIA_PER_IP_PER_MINUTE: u32 = 600;
pub const PUBLIC_MEDIA_GLOBAL_PER_MINUTE: u32 = 3_000;
/// Public static pages (`/`, `/dashboard`, `/admin`) and embedded `/assets/*`:
/// stops un-rate-limited static asset floods from pinning Caddy compression or
/// saturating global admission slots on a 1 GB / 1 vCPU VPS.
pub const PUBLIC_ASSETS_PER_IP_PER_MINUTE: u32 = 600;
pub const PUBLIC_ASSETS_GLOBAL_PER_MINUTE: u32 = 3_000;
/// Non-braked admin and API routes: protects the single SQLite connection from
/// fake-key/fake-cookie floods while staying well above normal owner and shop-burst use.
pub const ADMIN_API_PER_IP_PER_MINUTE: u32 = 1_200;
pub const ADMIN_API_GLOBAL_PER_MINUTE: u32 = 3_600;
/// Tighter, isolated bucket for unauthenticated `/admin` and `/api/` requests
/// (and repeated forged-credential `401`s) so unauthenticated bots cannot drain
/// the authenticated owner/WooCommerce global budget.
pub const ADMIN_API_ANON_PER_IP_PER_MINUTE: u32 = 120;
pub const ADMIN_API_ANON_GLOBAL_PER_MINUTE: u32 = 600;

fn overflow_shard_key(state: &RandomState, key: &str) -> String {
    let shard = (state.hash_one(key) as usize) % OVERFLOW_SHARDS;
    format!("overflow:{shard}")
}

pub struct RateLimiter {
    /// Requests allowed per window (the name is from when every window was a minute).
    per_minute: u32,
    window_secs: i64,
    trust_proxy_headers: bool,
    /// One shared bucket for every client (a brake that does not depend on
    /// trusting any client address).
    global: bool,
    /// Direct single-slot state when `global` is true (zero HashMap/String allocations).
    global_slot: Mutex<(i64, u32)>,
    /// Per-process OS-seeded hash state so an attacker cannot predict which
    /// overflow shard a legitimate visitor or the shop owner maps to.
    hash_state: RandomState,
    last_prune: std::sync::atomic::AtomicI64,
    hits: Mutex<HashMap<String, (i64, u32)>>,
}

impl RateLimiter {
    pub fn new(per_minute: u32, trust_proxy_headers: bool) -> Self {
        Self {
            per_minute,
            window_secs: WINDOW_SECS,
            trust_proxy_headers,
            global: false,
            global_slot: Mutex::new((i64::MIN, 0)),
            hash_state: RandomState::new(),
            last_prune: std::sync::atomic::AtomicI64::new(i64::MIN),
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// `allowed` requests per client in each window of `window_secs` seconds
    /// (an hour-long window for the slow guesser the minute brake lets through).
    pub fn with_window(allowed: u32, window_secs: i64, trust_proxy_headers: bool) -> Self {
        Self {
            window_secs,
            ..Self::new(allowed, trust_proxy_headers)
        }
    }

    /// A limiter with a single shared bucket: `per_minute` requests in total,
    /// whoever sends them.
    pub fn new_global(per_minute: u32) -> Self {
        Self {
            global: true,
            ..Self::new(per_minute, false)
        }
    }

    fn maybe_prune(&self, hits: &mut HashMap<String, (i64, u32)>, now: i64) {
        if hits.len() > PRUNE_ABOVE {
            use std::sync::atomic::Ordering;
            let prev = self.last_prune.load(Ordering::Relaxed);
            let interval = self.window_secs.clamp(1, PRUNE_INTERVAL_SECS);
            if prev == i64::MIN || now < prev || now.saturating_sub(prev) >= interval {
                self.last_prune.store(now, Ordering::Relaxed);
                hits.retain(|_, (start, _)| now.saturating_sub(*start) < self.window_secs);
            }
        }
    }

    fn bump_slot(&self, entry: &mut (i64, u32), now: i64) -> (bool, i64) {
        if entry.0 == i64::MIN || now.saturating_sub(entry.0) >= self.window_secs {
            *entry = (now, 0);
        }
        if entry.1 >= self.per_minute {
            return (false, entry.0);
        }
        entry.1 += 1;
        (true, entry.0)
    }

    /// Record one request from `key` at `now`; false means "over the limit".
    pub fn allow(&self, key: &str, now: i64) -> bool {
        if self.per_minute == 0 {
            return true;
        }
        if self.global {
            let mut slot = self.global_slot.lock().unwrap_or_else(|e| e.into_inner());
            return self.bump_slot(&mut slot, now).0;
        }
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        self.maybe_prune(&mut hits, now);
        if let Some(entry) = hits.get_mut(key) {
            return self.bump_slot(entry, now).0;
        }
        // Still too many live keys (e.g. a botnet rotating many source IPs):
        // route unknown keys across `OVERFLOW_SHARDS` keyed-hash buckets rather
        // than growing the map unboundedly or collapsing everyone into one bucket.
        let bucket = if hits.len() > PRUNE_ABOVE {
            overflow_shard_key(&self.hash_state, key)
        } else {
            key.to_string()
        };
        let entry = hits.entry(bucket).or_insert((now, 0));
        self.bump_slot(entry, now).0
    }

    /// Like [`allow`](Self::allow), and also returns the actual bucket key
    /// (which may be a sharded overflow bucket when > `PRUNE_ABOVE` live keys
    /// are active) and window start, so that a request that turns out fine can
    /// be given back to the exact same bucket with [`refund`](Self::refund).
    pub(crate) fn take(&self, key: &str, now: i64) -> (bool, String, i64) {
        if self.per_minute == 0 {
            return (true, String::new(), now);
        }
        if self.global {
            let mut slot = self.global_slot.lock().unwrap_or_else(|e| e.into_inner());
            let (ok, start) = self.bump_slot(&mut slot, now);
            return (ok, String::new(), start);
        }
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        self.maybe_prune(&mut hits, now);
        if let Some(entry) = hits.get_mut(key) {
            let (ok, start) = self.bump_slot(entry, now);
            return (ok, key.to_string(), start);
        }
        let bucket = if hits.len() > PRUNE_ABOVE {
            overflow_shard_key(&self.hash_state, key)
        } else {
            key.to_string()
        };
        let entry = hits.entry(bucket.clone()).or_insert((now, 0));
        let (ok, start) = self.bump_slot(entry, now);
        (ok, bucket, start)
    }

    /// Give back one request counted in `bucket` during the window that began
    /// at `window_start`. Does nothing if that window is over.
    pub(crate) fn refund(&self, bucket: &str, window_start: i64) {
        if self.per_minute == 0 {
            return;
        }
        if self.global {
            let mut slot = self.global_slot.lock().unwrap_or_else(|e| e.into_inner());
            if slot.0 == window_start && slot.1 > 0 {
                slot.1 -= 1;
            }
            return;
        }
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = hits.get_mut(bucket) {
            if entry.0 == window_start && entry.1 > 0 {
                entry.1 -= 1;
            }
        }
    }

    /// True when `key` has already reached or exceeded its quota in the current
    /// window (read-only: does not increment the bucket).
    pub fn is_exhausted(&self, key: &str, now: i64) -> bool {
        if self.per_minute == 0 {
            return false;
        }
        if self.global {
            let slot = self.global_slot.lock().unwrap_or_else(|e| e.into_inner());
            return slot.0 != i64::MIN
                && now.saturating_sub(slot.0) < self.window_secs
                && slot.1 >= self.per_minute;
        }
        let hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        let lookup = if let Some(entry) = hits.get(key) {
            Some(entry)
        } else if hits.len() > PRUNE_ABOVE {
            let shard = overflow_shard_key(&self.hash_state, key);
            hits.get(&shard)
        } else {
            None
        };
        lookup.is_some_and(|(start, count)| {
            now.saturating_sub(*start) < self.window_secs && *count >= self.per_minute
        })
    }

    fn client_key(&self, req: &Request) -> String {
        if self.global {
            return "global".to_string();
        }
        client_ip(req.headers(), req.extensions(), self.trust_proxy_headers)
    }
}

/// Strip optional IPv6 brackets, parse as an `IpAddr`, and unwrap IPv4-mapped
/// IPv6 (`::ffff:203.0.113.9` -> `203.0.113.9`).
fn parse_unwrapped_ip(raw: &str) -> Option<std::net::IpAddr> {
    let trimmed = raw.trim();
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    bare.parse::<std::net::IpAddr>().ok().map(|ip| match ip {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(std::net::IpAddr::V4)
            .unwrap_or(std::net::IpAddr::V6(v6)),
        v4 => v4,
    })
}

/// Canonicalize an IP string without `/56` prefix truncation: strips IPv6
/// brackets and unwraps IPv4-mapped IPv6 (`::ffff:203.0.113.9` -> `203.0.113.9`)
/// while preserving full IPv6 host addresses for exact allowlist matching.
fn normalize_exact_ip(raw: &str) -> String {
    match parse_unwrapped_ip(raw) {
        Some(ip) => ip.to_string(),
        None => raw.trim().to_string(),
    }
}

/// Collapse IPv6 client addresses to their `/56` prefix (and unwrap IPv4-mapped
/// IPv6 addresses like `::ffff:203.0.113.9` to plain IPv4) so one visitor with
/// a residential or VPS IPv6 allocation cannot rotate `/64` subnets to bypass
/// per-IP rate limits or poison overflow shards.
fn normalize_ip(raw: &str) -> String {
    match parse_unwrapped_ip(raw) {
        Some(std::net::IpAddr::V4(v4)) => v4.to_string(),
        Some(std::net::IpAddr::V6(v6)) => {
            let seg = v6.segments();
            format!(
                "{:x}:{:x}:{:x}:{:x}::/56",
                seg[0],
                seg[1],
                seg[2],
                seg[3] & 0xff00
            )
        }
        None => raw.trim().to_string(),
    }
}

fn raw_client_ip(
    headers: &axum::http::HeaderMap,
    extensions: &axum::http::Extensions,
    trust_proxy_headers: bool,
) -> Option<String> {
    if trust_proxy_headers {
        // Last header LINE, then last entry in it: some proxies add their own
        // line instead of merging into the client's.
        if let Some(last) = headers
            .get_all("x-forwarded-for")
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(last.to_string());
        }
    }
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
}

/// The address a request came from, collapsed to `/56` for IPv6 rate-limiting.
/// With `trust_proxy_headers` the RIGHTMOST `X-Forwarded-For` entry is used:
/// it is the one our own proxy appended (the address it actually saw).
pub fn client_ip(
    headers: &axum::http::HeaderMap,
    extensions: &axum::http::Extensions,
    trust_proxy_headers: bool,
) -> String {
    raw_client_ip(headers, extensions, trust_proxy_headers)
        .map(|ip| normalize_ip(&ip))
        .unwrap_or_else(|| "unknown".to_string())
}

/// The exact client IP (unwrapping IPv4-mapped IPv6, without `/56` truncation),
/// used for exact IP/CIDR allowlist checks (`shopkey::ip_allowed`) so IPv6
/// shops match their configured address.
pub fn exact_client_ip(
    headers: &axum::http::HeaderMap,
    extensions: &axum::http::Extensions,
    trust_proxy_headers: bool,
) -> String {
    raw_client_ip(headers, extensions, trust_proxy_headers)
        .map(|ip| normalize_exact_ip(&ip))
        .unwrap_or_else(|| "unknown".to_string())
}

/// Request extension stamped by the braked-group middleware so per-IP password
/// brakes isolate signed-in owners (`session:<ip>`) from unauthenticated floods
/// (`anon:<ip>`) sharing a NAT or reverse-proxy IP.
#[derive(Debug, Clone, Copy)]
pub struct BrakeSession(pub bool);

enum SmoothInner {
    Direct(DefaultDirectRateLimiter),
    Keyed(DefaultKeyedRateLimiter<String>),
}

/// Smooth token-bucket/quota limiter (GCRA via `governor`) for non-refundable
/// public limits. It still allows a full burst up to the configured quota, but
/// replenishes steadily instead of letting a fixed window admit another full
/// burst at the boundary. Keys are cleaned up with throttled `retain_recent`
/// and routed to keyed overflow shards above `PRUNE_ABOVE` so memory and CPU
/// stay strictly bounded under distributed-IP floods.
pub struct SmoothLimiter {
    limiter: SmoothInner,
    hash_state: RandomState,
    last_prune: std::sync::atomic::AtomicI64,
    trust_proxy_headers: bool,
    disabled: bool,
    retry_after_secs: u64,
}

impl SmoothLimiter {
    fn build(allowed: u32, window_secs: u64, trust_proxy_headers: bool, global: bool) -> Self {
        let disabled = allowed == 0;
        let allowed = allowed.max(1);
        let window_secs = window_secs.max(1);
        let period_ns = ((window_secs as u128 * 1_000_000_000) / u128::from(allowed)).max(1);
        let period = Duration::from_nanos(period_ns.min(u64::MAX as u128) as u64);
        let quota = Quota::with_period(period)
            .expect("non-zero period")
            .allow_burst(NonZeroU32::new(allowed).expect("non-zero burst"));
        let limiter = if global {
            SmoothInner::Direct(DefaultDirectRateLimiter::direct(quota))
        } else {
            SmoothInner::Keyed(DefaultKeyedRateLimiter::keyed(quota))
        };
        Self {
            limiter,
            hash_state: RandomState::new(),
            last_prune: std::sync::atomic::AtomicI64::new(0),
            trust_proxy_headers,
            disabled,
            retry_after_secs: window_secs.div_ceil(u64::from(allowed)).max(1),
        }
    }

    pub fn new(per_minute: u32, trust_proxy_headers: bool) -> Self {
        Self::with_window(per_minute, WINDOW_SECS as u64, trust_proxy_headers)
    }

    pub fn with_window(allowed: u32, window_secs: u64, trust_proxy_headers: bool) -> Self {
        Self::build(allowed, window_secs, trust_proxy_headers, false)
    }

    pub fn new_global(per_minute: u32) -> Self {
        Self::build(per_minute, WINDOW_SECS as u64, false, true)
    }

    pub fn allow(&self, key: &str) -> bool {
        use std::sync::atomic::Ordering;
        if self.disabled {
            return true;
        }
        match &self.limiter {
            SmoothInner::Direct(direct) => direct.check().is_ok(),
            SmoothInner::Keyed(keyed) => {
                if keyed.len() > PRUNE_ABOVE {
                    let now = now_unix();
                    let prev = self.last_prune.load(Ordering::Relaxed);
                    if now.saturating_sub(prev) >= 10
                        && self
                            .last_prune
                            .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
                            .is_ok()
                    {
                        keyed.retain_recent();
                    }
                }
                let bucket = if keyed.len() > PRUNE_ABOVE {
                    overflow_shard_key(&self.hash_state, key)
                } else {
                    key.to_string()
                };
                keyed.check_key(&bucket).is_ok()
            }
        }
    }

    fn allow_request(&self, req: &Request) -> bool {
        if self.disabled {
            return true;
        }
        match &self.limiter {
            SmoothInner::Direct(direct) => direct.check().is_ok(),
            SmoothInner::Keyed(_) => {
                let key = client_ip(req.headers(), req.extensions(), self.trust_proxy_headers);
                self.allow(&key)
            }
        }
    }
}

/// True when the request explicitly asks for an HTML browser page rather than
/// JSON/API data (e.g. a shopper navigating to `/pay`, `/i/{id}`, or `/r/{token}`).
pub fn prefers_html(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let lower = accept.to_ascii_lowercase();
    lower.contains("text/html") && !lower.trim_start().starts_with("application/json")
}

/// Choose a safe same-origin recovery href for an HTML wait/rate-limit page.
fn safe_retry_href(path: &str) -> &str {
    if matches!(
        path,
        "/" | "/admin" | "/dashboard" | "/setup" | "/pay" | "/pay/cart"
    ) {
        return path;
    }
    let normalized = path.strip_suffix("/waitlist").unwrap_or(path);
    if let Some(rest) = normalized.strip_prefix("/pay/") {
        if !rest.is_empty()
            && rest.len() <= 64
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return normalized;
        }
    }
    if let Some(rest) = path.strip_prefix("/i/") {
        if !rest.is_empty()
            && rest.len() <= 64
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return path;
        }
    }
    if let Some(rest) = path.strip_prefix("/r/") {
        if !rest.is_empty()
            && rest.len() <= 96
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return path;
        }
    }
    "/pay"
}

fn extract_safe_cart_query(raw_query: &str) -> Option<String> {
    for pair in raw_query.split('&') {
        if let Some(val) = pair.strip_prefix("i=") {
            let trimmed = val.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 512
                && trimmed.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b',' || b == b':'
                })
                && crate::pay_links::parse_cart_spec(trimmed).is_ok()
            {
                return Some(format!("/pay/cart?i={trimmed}"));
            }
        }
    }
    None
}

fn safe_retry_href_for_req(req: &Request) -> String {
    let base = safe_retry_href(req.uri().path());
    if base == "/pay/cart" {
        if let Some(with_items) = req.uri().query().and_then(extract_safe_cart_query) {
            return with_items;
        }
        if let Some(with_items) = req
            .headers()
            .get(header::REFERER)
            .and_then(|v| v.to_str().ok())
            .and_then(|r| reqwest::Url::parse(r).ok())
            .filter(|u| u.path() == "/pay/cart")
            .and_then(|u| u.query().and_then(extract_safe_cart_query))
        {
            return with_items;
        }
    }
    base.to_string()
}

fn format_wait_duration(secs: u64) -> String {
    match secs {
        0 | 1 => "1 second".to_string(),
        2..=59 => format!("{secs} seconds"),
        60 => "1 minute".to_string(),
        61..=119 => format!("{secs} seconds"),
        _ => format!("{} minutes", secs.div_ceil(60)),
    }
}

fn html_wait_response_href(
    status: StatusCode,
    retry_after_secs: u64,
    title: &str,
    body: &str,
    href: &str,
    action_label: &str,
) -> Response {
    let pay_css_v = crate::routes::page_assets::pay_css_etag_hex();
    let title = crate::display::escape_html(title);
    let body = crate::display::escape_html(body);
    let href = crate::display::escape_html(href);
    let action_label = crate::display::escape_html(action_label);
    let safe_html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
         <meta name=\"color-scheme\" content=\"light dark\">\
         <meta name=\"robots\" content=\"noindex, nofollow\">\
         <title>Please wait a moment</title>\
         <link rel=\"stylesheet\" href=\"/assets/pay.css?v={pay_css_v}\"></head>\
         <body><main><article class=\"sheet\">\
         <h2 class=\"title\">{title}</h2>\
         <p class=\"desc\">{body}</p>\
         <p><a class=\"btn primary\" href=\"{href}\">{action_label}</a></p>\
         </article></main></body></html>"
    );
    (
        status,
        [
            (header::RETRY_AFTER, retry_after_secs.to_string()),
            (header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        safe_html,
    )
        .into_response()
}

/// Render a friendly self-contained HTML wait card for rate-limited (`429`) or
/// temporarily busy (`503`) browser navigations (zero inline JS, strict CSP).
pub fn html_wait_response(
    status: StatusCode,
    retry_after_secs: u64,
    title: &str,
    body: &str,
    path: &str,
    action_label: &str,
) -> Response {
    let href = safe_retry_href(path);
    html_wait_response_href(status, retry_after_secs, title, body, href, action_label)
}

/// axum middleware for [`SmoothLimiter`]: 429 + Retry-After when over quota.
/// Returns a styled HTML wait page for browser `GET` navigations and plain text
/// for JSON/API callers.
pub async fn limit_smooth(
    State(limiter): State<Arc<SmoothLimiter>>,
    req: Request,
    next: Next,
) -> Response {
    if limiter.allow_request(&req) {
        next.run(req).await
    } else if prefers_html(req.headers()) {
        let wait = limiter.retry_after_secs;
        let wait_text = format_wait_duration(wait);
        let body = format!(
            "Too many requests arrived from this connection at once. Please wait about {wait_text}, then try again."
        );
        let href = safe_retry_href_for_req(&req);
        html_wait_response_href(
            StatusCode::TOO_MANY_REQUESTS,
            wait,
            "Please wait a moment",
            &body,
            &href,
            "Try again",
        )
    } else {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, limiter.retry_after_secs.to_string())],
            "rate limit exceeded",
        )
            .into_response()
    }
}

/// Like [`limit_smooth`], returning a friendly HTML 429 page for browser form
/// submissions (e.g. `POST /pay/{slug}`) instead of raw plain text.
pub async fn limit_smooth_html(
    State(limiter): State<Arc<SmoothLimiter>>,
    req: Request,
    next: Next,
) -> Response {
    if limiter.allow_request(&req) {
        next.run(req).await
    } else {
        let wait = limiter.retry_after_secs;
        let wait_text = format_wait_duration(wait);
        let body = format!("Please wait about {wait_text}, then go back and try again.");
        let path = req.uri().path();
        let (title, action) = if path.ends_with("/waitlist") {
            ("Too many waitlist attempts", "Back to item page")
        } else if path == "/pay/cart" {
            ("Too many payment attempts", "Back to your cart")
        } else {
            ("Too many payment attempts", "Back to payment page")
        };
        let href = safe_retry_href_for_req(&req);
        html_wait_response_href(
            StatusCode::TOO_MANY_REQUESTS,
            wait,
            title,
            &body,
            &href,
            action,
        )
    }
}

/// A per-key fixed-window limit that needs no setup: `limit` uses per minute for
/// each `key` (0 = no limit). Shared by the whole process, so it can be called
/// from any handler. Used to cap how fast one shop key may create payment
/// requests (a stolen key cannot flood the server). Like the other limiters it
/// is per process and resets on restart.
pub fn allow_keyed(limit: u32, key: &str, now: i64) -> bool {
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::OnceLock;
    static HITS: OnceLock<Mutex<HashMap<String, (i64, u32)>>> = OnceLock::new();
    static HASH_STATE: OnceLock<RandomState> = OnceLock::new();
    static LAST_PRUNE: AtomicI64 = AtomicI64::new(i64::MIN);
    if limit == 0 {
        return true;
    }
    let mut hits = HITS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if hits.len() > PRUNE_ABOVE {
        let prev = LAST_PRUNE.load(Ordering::Relaxed);
        if prev == i64::MIN || now < prev || now.saturating_sub(prev) >= PRUNE_INTERVAL_SECS {
            LAST_PRUNE.store(now, Ordering::Relaxed);
            hits.retain(|_, (start, _)| now.saturating_sub(*start) < WINDOW_SECS);
        }
    }
    if let Some(entry) = hits.get_mut(key) {
        if now.saturating_sub(entry.0) >= WINDOW_SECS {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
        return entry.1 <= limit;
    }
    let bucket = if hits.len() > PRUNE_ABOVE {
        overflow_shard_key(HASH_STATE.get_or_init(RandomState::new), key)
    } else {
        key.to_string()
    };
    let entry = hits.entry(bucket).or_insert((now, 0));
    if now.saturating_sub(entry.0) >= WINDOW_SECS {
        *entry = (now, 0);
    }
    entry.1 = entry.1.saturating_add(1);
    entry.1 <= limit
}

/// axum middleware: 429 + `Retry-After` when the client is over the limit.
/// Returns a styled HTML wait page for browser navigations and plain text for
/// JSON/API callers.
pub async fn limit(State(limiter): State<Arc<RateLimiter>>, req: Request, next: Next) -> Response {
    let allowed = if limiter.global {
        limiter.allow("", now_unix())
    } else {
        let key = limiter.client_key(&req);
        limiter.allow(&key, now_unix())
    };
    if allowed {
        next.run(req).await
    } else if prefers_html(req.headers()) {
        let wait = u64::try_from(limiter.window_secs.max(1)).unwrap_or(60);
        let wait_text = format_wait_duration(wait);
        let body = format!(
            "The server is handling many requests right now. Please wait about {wait_text}, then try again."
        );
        html_wait_response(
            StatusCode::TOO_MANY_REQUESTS,
            wait,
            "Please wait a moment",
            &body,
            req.uri().path(),
            "Try again",
        )
    } else {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, limiter.window_secs.to_string())],
            "rate limit exceeded",
        )
            .into_response()
    }
}

/// Split rate-limiters for `/admin` and `/api/` traffic:
/// - Requests without a session cookie or Bearer header (plus unauthenticated
///   entry/login routes like `/admin`, `/admin/session`, `/admin/login*`) use
///   the tighter `anon_*` buckets and can never touch `cred_global`.
/// - Requests carrying a session cookie or Bearer header check `forged_per_ip`
///   and `cred_per_ip` STRICTLY BEFORE `cred_global` so one noisy IP cannot
///   drain the global pool and unauthenticated shared-NAT traffic cannot lock
///   out an authenticated owner/shop.
/// - Forged-credential responses (`401`, `404`, `405`, plus `403` for refund)
///   refund `cred_global` so forged floods across any number of IPs cannot
///   exhaust `cred_global`, and `401`/`404`/`405` charge `forged_per_ip` to cap
///   a single IP at `ADMIN_API_ANON_PER_IP_PER_MINUTE` bad attempts/min.
#[derive(Clone)]
pub struct AdminApiLimiters {
    pub cred_per_ip: Arc<RateLimiter>,
    pub cred_global: Arc<RateLimiter>,
    pub forged_per_ip: Arc<RateLimiter>,
    pub anon_per_ip: Arc<RateLimiter>,
    pub anon_global: Arc<RateLimiter>,
}

impl AdminApiLimiters {
    pub fn new(trust_proxy_headers: bool) -> Self {
        Self {
            cred_per_ip: Arc::new(RateLimiter::new(
                ADMIN_API_PER_IP_PER_MINUTE,
                trust_proxy_headers,
            )),
            cred_global: Arc::new(RateLimiter::new_global(ADMIN_API_GLOBAL_PER_MINUTE)),
            forged_per_ip: Arc::new(RateLimiter::new(
                ADMIN_API_ANON_PER_IP_PER_MINUTE,
                trust_proxy_headers,
            )),
            anon_per_ip: Arc::new(RateLimiter::new(
                ADMIN_API_ANON_PER_IP_PER_MINUTE,
                trust_proxy_headers,
            )),
            anon_global: Arc::new(RateLimiter::new_global(ADMIN_API_ANON_GLOBAL_PER_MINUTE)),
        }
    }
}

fn has_admin_or_api_credential(headers: &axum::http::HeaderMap) -> bool {
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v.len() > 7 && v[..7].eq_ignore_ascii_case("bearer "))
    {
        return true;
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|line| {
            line.split(';').any(|part| {
                let p = part.trim();
                p.strip_prefix(crate::admin_auth::COOKIE_NAME)
                    .or_else(|| p.strip_prefix(crate::admin_auth::COOKIE_NAME_SECURE))
                    .is_some_and(|rest| rest.starts_with('='))
            })
        })
}

fn is_unauth_admin_entry_path(path: &str) -> bool {
    matches!(
        path,
        "/admin"
            | "/admin/"
            | "/admin/session"
            | "/admin/login"
            | "/admin/login/passkey"
            | "/admin/login/passkey/begin"
            | "/admin/login/passkey/finish"
    )
}

fn is_top_level_admin_document_nav(
    method: &axum::http::Method,
    path: &str,
    headers: &axum::http::HeaderMap,
) -> bool {
    *method == axum::http::Method::GET
        && matches!(path, "/admin" | "/admin/")
        && headers
            .get("sec-fetch-mode")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("navigate"))
        && headers
            .get("sec-fetch-dest")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("document"))
}

fn is_cross_site_fetch(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("cross-site"))
}

/// Per-IP and global request caps for the admin and API route families.
///
/// Enforces per-IP limits strictly BEFORE global limits so one IP can never
/// drain the shared global bucket, rejects cross-site browser requests to
/// `/admin*` (except legitimate top-level `GET /admin` document navigations)
/// and `/api/*` before charging any rate-limit bucket (M7), exempts admin-entry
/// paths from the shared `anon_global` cap so multi-IP unauthenticated floods
/// cannot lock the owner out of loading `/admin` or signing in, and isolates
/// unauthenticated traffic (plus forged-credential `401`/`404`/`405` floods)
/// from the authenticated owner/shop budget.
pub async fn limit_admin_and_api(
    State(limiters): State<AdminApiLimiters>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let is_probe = path == "/api/v1/health" || path.starts_with("/.well-known/ebp-check/");
    if !is_probe && (path.starts_with("/admin") || path.starts_with("/api/")) {
        // Cross-site subresource/fetch requests to any `/admin*` or `/api/*`
        // path (e.g. a malicious webpage sending 120 `<img>` or no-cors fetches
        // to `/admin`, `/admin/x`, `/admin/session`, or `/api/v1/x` to exhaust
        // the victim's `anon_per_ip` bucket) are turned away before touching any
        // rate limiter. Legitimate top-level link clicks (`navigate` + `document`)
        // to `/admin` or `/admin/` remain allowed.
        if is_cross_site_fetch(req.headers())
            && !is_top_level_admin_document_nav(req.method(), path, req.headers())
        {
            return (
                StatusCode::FORBIDDEN,
                "cross-site requests to admin and API endpoints are not allowed",
            )
                .into_response();
        }
        let key = limiters.cred_per_ip.client_key(&req);
        let now = now_unix();
        let entry_path = is_unauth_admin_entry_path(path);
        let has_cred = !entry_path && has_admin_or_api_credential(req.headers());
        if has_cred {
            if limiters.forged_per_ip.is_exhausted(&key, now)
                || !limiters.cred_per_ip.allow(&key, now)
            {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(
                        header::RETRY_AFTER,
                        limiters.cred_per_ip.window_secs.to_string(),
                    )],
                    "rate limit exceeded",
                )
                    .into_response();
            }
            let (global_ok, global_bucket, global_start) = limiters.cred_global.take("global", now);
            if !global_ok {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(
                        header::RETRY_AFTER,
                        limiters.cred_global.window_secs.to_string(),
                    )],
                    "rate limit exceeded",
                )
                    .into_response();
            }
            let resp = next.run(req).await;
            let status = resp.status();
            if matches!(
                status,
                StatusCode::UNAUTHORIZED
                    | StatusCode::FORBIDDEN
                    | StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::REQUEST_TIMEOUT
                    | StatusCode::TOO_MANY_REQUESTS
                    | StatusCode::SERVICE_UNAVAILABLE
            ) {
                limiters.cred_global.refund(&global_bucket, global_start);
            }
            if matches!(
                status,
                StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ) {
                let _ = limiters.forged_per_ip.allow(&key, now);
            }
            return resp;
        }
        if !limiters.anon_per_ip.allow(&key, now)
            || (!entry_path && !limiters.anon_global.allow("global", now))
        {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(
                    header::RETRY_AFTER,
                    limiters.anon_per_ip.window_secs.to_string(),
                )],
                "rate limit exceeded",
            )
                .into_response();
        }
    }
    next.run(req).await
}

/// The password brake's middleware: it counts a try, and gives it back when the request
/// succeeded. A request only succeeds with the right password (and code or passkey), so a
/// guesser gets no free tries from it, while the owner doing several things in a row
/// (every action asks for the password again) is never held up by their own good tries.
/// Wrong tries, refused tries and anything else that fails stay counted.
pub async fn limit_failed_tries(
    State(limiter): State<Arc<RateLimiter>>,
    req: Request,
    next: Next,
) -> Response {
    // Only mutating requests (POST/PUT) check passwords; read-only GET/HEAD handlers
    // that share a path entry with a braked route (e.g. GET /api/v1/admin/webhook-endpoints)
    // must not consume password-brake tries.
    if matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    ) {
        return next.run(req).await;
    }
    let ip_key = limiter.client_key(&req);
    let key = match req.extensions().get::<BrakeSession>() {
        Some(BrakeSession(true)) => format!("session:{ip_key}"),
        Some(BrakeSession(false)) => format!("anon:{ip_key}"),
        None => ip_key,
    };
    let refundable = good_try_is_given_back(req.uri().path());
    let (allowed, bucket, window_start) = limiter.take(&key, now_unix());
    if !allowed {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, limiter.window_secs.to_string())],
            "rate limit exceeded",
        )
            .into_response();
    }
    let response = next.run(req).await;
    if refundable && response.status().is_success() {
        limiter.refund(&bucket, window_start);
    }
    response
}

/// The screens whose success PROVES the admin password (and the second step) was right.
/// Only these give a good try back. Every other screen behind the brake (sign-in,
/// the update check that makes the helper do network work as root, the backup check,
/// setting up the app code, finishing a passkey) keeps counting every request: a
/// success there proves nothing about a password, so it must stay limited as before.
const GOOD_TRY_GIVEN_BACK: &[&str] = &[
    "/admin/backup",
    "/admin/payout",
    "/admin/payout/min",
    "/admin/payout/pool/upload",
    "/admin/payout/pool/clear",
    "/admin/exit/optin",
    "/admin/exit/start",
    "/admin/exit/cancel",
    "/admin/exit/claim",
    "/admin/exit/leftover",
    "/admin/2fa/disable",
    "/admin/passkeys/begin",
    "/admin/passkeys/remove",
    "/admin/passkeys/disable",
    "/admin/passkeys/mode",
    "/admin/password",
    "/admin/update/apply",
    "/admin/alerts/new-topic",
    "/admin/branta/save",
    "/admin/branta/disable",
    "/api/v1/admin/webhook-endpoints",
    "/api/v1/stores/webhook",
    "/api/v1/stores/rotate-key",
];

fn good_try_is_given_back(path: &str) -> bool {
    if GOOD_TRY_GIVEN_BACK.contains(&path) {
        return true;
    }
    path.strip_prefix("/api/v1/admin/webhook-endpoints/")
        .and_then(|s| s.strip_suffix("/rotate"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_screens_that_prove_the_password_give_a_try_back() {
        assert!(good_try_is_given_back("/admin/payout/min"));
        assert!(good_try_is_given_back("/admin/payout/pool/upload"));
        assert!(good_try_is_given_back("/admin/payout/pool/clear"));
        assert!(good_try_is_given_back("/admin/passkeys/mode"));
        assert!(good_try_is_given_back("/admin/update/apply"));
        assert!(good_try_is_given_back("/admin/alerts/new-topic"));
        assert!(good_try_is_given_back("/admin/branta/save"));
        assert!(good_try_is_given_back("/admin/branta/disable"));
        assert!(good_try_is_given_back("/api/v1/admin/webhook-endpoints"));
        assert!(good_try_is_given_back("/api/v1/stores/webhook"));
        assert!(good_try_is_given_back("/api/v1/stores/rotate-key"));
        assert!(good_try_is_given_back(
            "/api/v1/admin/webhook-endpoints/whe_1/rotate"
        ));
        // Nothing here proves a password: these keep counting every request.
        for path in [
            "/admin/login",
            "/admin/login/passkey",
            "/admin/update/check",
            "/admin/backup/check",
            "/admin/2fa/start",
            "/admin/2fa/confirm",
            "/admin/passkeys/finish",
            "/admin/payout/min/",
            "/api/v1/admin/webhook-endpoints//rotate",
            "/api/v1/admin/webhook-endpoints/a/b/rotate",
            "",
        ] {
            assert!(!good_try_is_given_back(path), "{path} must not refund");
        }
    }

    #[test]
    fn a_refunded_try_does_not_count_but_a_wrong_one_does() {
        let l = RateLimiter::new(2, false);
        // Good tries are given back: any number of them in a row is fine.
        for i in 0..10 {
            let (ok, bucket, start) = l.take("a", 1000 + i);
            assert!(ok, "good try {i} must not be held up");
            l.refund(&bucket, start);
        }
        // Wrong tries stay counted: the third in the window is refused.
        assert!(l.take("a", 1020).0);
        assert!(l.take("a", 1021).0);
        assert!(!l.take("a", 1022).0, "third wrong try is refused");
        // A refused try is never given back by the caller, and a refund cannot
        // reach into a newer window.
        let (_, bucket, old_start) = l.take("a", 1023);
        assert!(l.allow("a", 1000 + WINDOW_SECS + 30), "new window");
        l.refund(&bucket, old_start);
        assert!(l.allow("a", 1000 + WINDOW_SECS + 31));
        assert!(
            !l.allow("a", 1000 + WINDOW_SECS + 32),
            "the old window's refund did not loosen the new one"
        );
    }

    #[test]
    fn an_hour_window_holds_a_slow_guesser_that_a_minute_window_lets_through() {
        let hour = RateLimiter::with_window(3, 3_600, false);
        // One try every five minutes never trips a per-minute limit, but the hour does.
        let allowed = (0..6).filter(|i| hour.allow("a", 1_000 + i * 300)).count();
        assert_eq!(allowed, 3);
        // A new hour starts clean.
        assert!(hour.allow("a", 1_000 + 3_600));
        // Another client has its own count.
        assert!(hour.allow("b", 1_000));
    }

    #[test]
    fn the_password_limits_stay_tight() {
        // Checked when the program is built: loosening a limit stops the build.
        const {
            assert!(PASSWORD_TRIES_PER_MINUTE <= 5);
            assert!(PASSWORD_TRIES_PER_HOUR <= 30);
            assert!(PASSWORD_TRIES_ALL_CLIENTS_PER_MINUTE <= 20);
            assert!(PASSWORD_TRIES_PER_HOUR > PASSWORD_TRIES_PER_MINUTE);
        }
    }

    #[test]
    fn allows_up_to_the_limit_then_blocks_until_the_window_rolls() {
        let l = RateLimiter::new(3, false);
        assert!(l.allow("a", 1000));
        assert!(l.allow("a", 1001));
        assert!(l.allow("a", 1002));
        assert!(!l.allow("a", 1003), "4th request in the window is refused");
        assert!(l.allow("b", 1003), "other clients are unaffected");
        assert!(l.allow("a", 1060), "a new window starts after 60 s");
    }

    #[test]
    fn proxy_mode_keys_on_the_rightmost_forwarded_address() {
        let l = RateLimiter::new(3, true);
        let req = axum::http::Request::builder()
            .header("x-forwarded-for", "6.6.6.6, 203.0.113.9")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            l.client_key(&req),
            "203.0.113.9",
            "client-supplied entries are ignored"
        );
        let spoofed = axum::http::Request::builder()
            .header("x-forwarded-for", "1.2.3.4, 203.0.113.9")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            l.client_key(&spoofed),
            l.client_key(&req),
            "same real client, same bucket"
        );
    }

    #[test]
    fn proxy_mode_uses_the_last_forwarded_header_line() {
        // A proxy that adds its own line instead of merging into the client's.
        let l = RateLimiter::new(3, true);
        let req = axum::http::Request::builder()
            .header("x-forwarded-for", "6.6.6.6")
            .header("x-forwarded-for", "203.0.113.9")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(l.client_key(&req), "203.0.113.9");
    }

    #[test]
    fn global_limiter_is_one_shared_bucket() {
        let l = RateLimiter::new_global(2);
        let req = axum::http::Request::builder()
            .body(axum::body::Body::empty())
            .unwrap();
        let k = l.client_key(&req);
        assert!(l.allow(&k, 1000));
        assert!(l.allow(&k, 1001));
        assert!(!l.allow(&k, 1002));
    }

    #[test]
    fn smooth_limiter_bursts_keys_and_global_quota() {
        let l = SmoothLimiter::new(2, false);
        assert!(l.allow("a"));
        assert!(l.allow("a"));
        assert!(!l.allow("a"), "third in the burst is refused");
        assert!(l.allow("b"), "another key has its own bucket");

        let g = SmoothLimiter::new_global(2);
        assert!(g.allow("a"));
        assert!(g.allow("b"));
        assert!(!g.allow("c"), "global quota ignores keys");

        let zero = SmoothLimiter::new(0, false);
        for i in 0..100 {
            assert!(zero.allow(&format!("k{i}")));
        }
        let h = SmoothLimiter::with_window(2, 3_600, false);
        assert!(h.allow("a"));
        assert!(h.allow("a"));
        assert!(!h.allow("a"));
    }

    #[test]
    fn keyed_limit_counts_each_key_separately_and_rolls_over() {
        let (a, b) = ("test-key-a", "test-key-b");
        assert!(allow_keyed(2, a, 5000));
        assert!(allow_keyed(2, a, 5001));
        assert!(!allow_keyed(2, a, 5002), "third in the minute is refused");
        assert!(allow_keyed(2, b, 5002), "another key is unaffected");
        assert!(allow_keyed(2, a, 5060), "a new minute starts fresh");
        assert!(allow_keyed(0, a, 5061), "0 means no limit");
    }

    #[test]
    fn zero_disables_the_limiter() {
        let l = RateLimiter::new(0, false);
        for i in 0..1000 {
            assert!(l.allow("a", i));
        }
    }

    #[test]
    fn ipv6_clients_share_a_slash_56_bucket() {
        let l = RateLimiter::new(2, true);
        let req_a = axum::http::Request::builder()
            .header("x-forwarded-for", "2001:db8:abcd:1201::1")
            .body(axum::body::Body::empty())
            .unwrap();
        let req_b = axum::http::Request::builder()
            .header("x-forwarded-for", "2001:db8:abcd:12fe:dead:beef:cafe:99")
            .body(axum::body::Body::empty())
            .unwrap();
        let req_other = axum::http::Request::builder()
            .header("x-forwarded-for", "2001:db8:abcd:1300::1")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(l.client_key(&req_a), "2001:db8:abcd:1200::/56");
        assert_eq!(l.client_key(&req_a), l.client_key(&req_b));
        assert_ne!(l.client_key(&req_a), l.client_key(&req_other));

        let mapped = axum::http::Request::builder()
            .header("x-forwarded-for", "::ffff:203.0.113.9")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(l.client_key(&mapped), "203.0.113.9");
    }

    #[test]
    fn is_exhausted_and_credential_detection_behave_accurately() {
        let l = RateLimiter::new(2, false);
        assert!(!l.is_exhausted("1.2.3.4", 1000));
        assert!(l.allow("1.2.3.4", 1000));
        assert!(!l.is_exhausted("1.2.3.4", 1001));
        assert!(l.allow("1.2.3.4", 1001));
        assert!(l.is_exhausted("1.2.3.4", 1002));
        assert!(!l.is_exhausted("1.2.3.4", 1060), "resets on next window");

        let mut h = axum::http::HeaderMap::new();
        assert!(!has_admin_or_api_credential(&h));
        h.insert(header::AUTHORIZATION, "Bearer ebp_test".parse().unwrap());
        assert!(has_admin_or_api_credential(&h));
        h.clear();
        h.insert(header::COOKIE, "foo=bar; ebp_session=abc".parse().unwrap());
        assert!(has_admin_or_api_credential(&h));
        h.clear();
        h.insert(header::COOKIE, "__Host-ebp_session=abc".parse().unwrap());
        assert!(has_admin_or_api_credential(&h));
        h.clear();
        h.insert(header::COOKIE, "other=123".parse().unwrap());
        assert!(!has_admin_or_api_credential(&h));
    }

    #[test]
    fn fuzz_client_ip_and_rate_limiter() {
        use crate::fuzz::{cases, Rng};
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        for case in 0..cases(500) {
            let mut rng = Rng::for_case(0x4A7E_11A7, case);

            // 1. Arbitrary X-Forwarded-For strings must never panic in normalize_ip / client_ip.
            let raw_xff = rng.bytes(80);
            let mut headers = axum::http::HeaderMap::new();
            if let Ok(v) = axum::http::HeaderValue::from_bytes(&raw_xff) {
                headers.insert("x-forwarded-for", v);
            }
            let peer = SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(198, 51, 100, (rng.below(254) + 1) as u8)),
                40000,
            );
            let mut exts = axum::http::Extensions::new();
            exts.insert(ConnectInfo(peer));

            // With trust_proxy_headers = false, X-Forwarded-For MUST always be ignored.
            assert_eq!(
                client_ip(&headers, &exts, false),
                peer.ip().to_string(),
                "case {case}: untrusted X-Forwarded-For influenced client_ip"
            );
            let _ = client_ip(&headers, &exts, true);

            // 2. Any two IPv6 hosts in the same /56 MUST share one bucket, even behind spoofed leftmost entries.
            let p0 = rng.below(0x10000) as u16;
            let p1 = rng.below(0x10000) as u16;
            let p2 = rng.below(0x10000) as u16;
            let p3_hi = (rng.below(0x100) as u16) << 8;
            let v6_a = Ipv6Addr::new(
                p0,
                p1,
                p2,
                p3_hi | (rng.below(0x100) as u16),
                rng.below(0x10000) as u16,
                rng.below(0x10000) as u16,
                rng.below(0x10000) as u16,
                rng.below(0x10000) as u16,
            );
            let v6_b = Ipv6Addr::new(
                p0,
                p1,
                p2,
                p3_hi | (rng.below(0x100) as u16),
                rng.below(0x10000) as u16,
                rng.below(0x10000) as u16,
                rng.below(0x10000) as u16,
                rng.below(0x10000) as u16,
            );
            // Skip IPv4-mapped prefix ::ffff:0:0/96 which intentionally unwraps to IPv4.
            if !(p0 == 0 && p1 == 0 && p2 == 0 && p3_hi == 0) {
                let mut ha = axum::http::HeaderMap::new();
                ha.insert(
                    "x-forwarded-for",
                    axum::http::HeaderValue::from_str(&format!("1.2.3.4, {v6_a}")).unwrap(),
                );
                let mut hb = axum::http::HeaderMap::new();
                hb.insert(
                    "x-forwarded-for",
                    axum::http::HeaderValue::from_str(&format!("9.9.9.9, [{v6_b}]")).unwrap(),
                );
                let ka = client_ip(&ha, &exts, true);
                let kb = client_ip(&hb, &exts, true);
                assert_eq!(ka, kb, "case {case}: same /56 split into {ka} vs {kb}");
                assert!(
                    ka.ends_with("::/56"),
                    "case {case}: expected /56 key, got {ka}"
                );
            }

            // 3. IPv4-mapped IPv6 MUST collapse to the exact same key as plain IPv4.
            let v4 = Ipv4Addr::new(
                (rng.below(223) + 1) as u8,
                rng.below(256) as u8,
                rng.below(256) as u8,
                rng.below(256) as u8,
            );
            let mut hm = axum::http::HeaderMap::new();
            hm.insert(
                "x-forwarded-for",
                axum::http::HeaderValue::from_str(&format!("8.8.8.8, ::ffff:{v4}")).unwrap(),
            );
            assert_eq!(
                client_ip(&hm, &exts, true),
                v4.to_string(),
                "case {case}: IPv4-mapped IPv6 did not unwrap"
            );

            // 4. RateLimiter must never allow more than `limit` hits inside one window.
            let limit = (rng.below(8) + 1) as u32;
            let rl = RateLimiter::new(limit, false);
            let mut allowed = 0u32;
            for step in 0..(limit + 5) {
                if rl.allow("k", 10_000 + i64::from(step)) {
                    allowed += 1;
                }
            }
            assert_eq!(
                allowed, limit,
                "case {case}: allowed {allowed} != limit {limit}"
            );
        }
    }

    #[test]
    fn overflow_is_sharded_and_memory_stays_bounded() {
        let l = RateLimiter::new(2, false);
        let now = 10_000;
        // Fill exactly PRUNE_ABOVE + 1 live keys so the next unknown key enters
        // overflow with zero pre-existing overflow shards.
        for i in 0..=PRUNE_ABOVE {
            assert!(l.allow(&format!("flood_{i}"), now));
        }

        // Exhaust one attacker key in overflow.
        for _ in 0..20 {
            let _ = l.allow("attacker_overflow", now);
        }
        assert!(!l.allow("attacker_overflow", now));

        // Unrelated fresh visitors hash across 1,024 shards, so exhausting one
        // attacker shard must not lock out legitimate customers or the owner.
        let allowed_victims = (0..32)
            .filter(|i| l.allow(&format!("legit_client_{i}"), now))
            .count();
        assert!(
            allowed_victims >= 28,
            "expected almost all fresh clients to pass across 1,024 overflow shards, only {allowed_victims}/32 passed"
        );

        let table_len = l.hits.lock().unwrap().len();
        assert!(
            table_len <= PRUNE_ABOVE + 1 + OVERFLOW_SHARDS,
            "table grew past strict bound: {table_len}"
        );
    }

    #[test]
    fn refund_works_for_overflow_sharded_keys() {
        let l = RateLimiter::new(1, false);
        let now = 20_000;
        for i in 0..=PRUNE_ABOVE {
            let _ = l.allow(&format!("seed_{i}"), now);
        }

        let (allowed_1, bucket_1, start_1) = l.take("owner_ip", now);
        assert!(allowed_1);
        assert!(
            bucket_1.starts_with("overflow:"),
            "expected sharded overflow bucket, got {bucket_1}"
        );

        // Refunding the returned bucket restores the slot even under overflow.
        l.refund(&bucket_1, start_1);
        let (allowed_2, bucket_2, _) = l.take("owner_ip", now + 1);
        assert_eq!(bucket_1, bucket_2);
        assert!(
            allowed_2,
            "refunded overflow slot should allow the owner's next request"
        );
    }

    #[test]
    fn flood_of_20k_unique_ips_is_amortized_o1_and_recovers_after_window() {
        let l = RateLimiter::new(5, false);
        let now = 30_000i64;

        // Pre-existing legitimate client keeps exact per-IP counting under a flood.
        assert!(l.allow("legit_shop_ip", now));

        let started = std::time::Instant::now();
        for i in 0..20_000 {
            let _ = l.allow(&format!("203.0.{}.{}", (i / 256) % 256, i % 256), now);
        }
        let elapsed = started.elapsed();

        let table_len = l.hits.lock().unwrap().len();
        assert!(
            table_len <= PRUNE_ABOVE + 1 + OVERFLOW_SHARDS,
            "RateLimiter table grew past strict bound: {table_len}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "20k unique flood IPs should complete in amortized O(1), took {elapsed:?}"
        );

        // Pre-existing client still gets its remaining 4 requests, then 6th is refused.
        for _ in 0..4 {
            assert!(l.allow("legit_shop_ip", now));
        }
        assert!(!l.allow("legit_shop_ip", now));

        // After the window expires, the next request triggers a single prune and clears the flood.
        assert!(l.allow("after_flood", now + WINDOW_SECS));
        assert_eq!(l.hits.lock().unwrap().len(), 1);
    }

    #[test]
    fn prefers_html_distinguishes_browsers_from_api_callers_and_keeps_retry_href_safe() {
        let mut h = HeaderMap::new();
        assert!(!prefers_html(&h));
        h.insert(header::ACCEPT, "application/json".parse().unwrap());
        assert!(!prefers_html(&h));
        h.insert(
            header::ACCEPT,
            "application/json, text/html;q=0.5".parse().unwrap(),
        );
        assert!(!prefers_html(&h));
        h.insert(
            header::ACCEPT,
            "text/html,application/xhtml+xml,*/*;q=0.8".parse().unwrap(),
        );
        assert!(prefers_html(&h));

        assert_eq!(safe_retry_href("/pay"), "/pay");
        assert_eq!(safe_retry_href("/pay/coffee"), "/pay/coffee");
        assert_eq!(safe_retry_href("/pay/drop-hat/waitlist"), "/pay/drop-hat");
        assert_eq!(safe_retry_href("/pay/bad/path/waitlist"), "/pay");
        assert_eq!(safe_retry_href("/pay/cart"), "/pay/cart");
        assert_eq!(safe_retry_href("/i/inv_abc123"), "/i/inv_abc123");
        assert_eq!(safe_retry_href("/r/rcpt_deadbeef"), "/r/rcpt_deadbeef");
        assert_eq!(safe_retry_href("/pay/coffee?x=1"), "/pay");
        assert_eq!(safe_retry_href("//evil.example/pay"), "/pay");
        assert_eq!(
            extract_safe_cart_query("i=coffee:2,mug:1"),
            Some("/pay/cart?i=coffee:2,mug:1".to_string())
        );
        assert_eq!(extract_safe_cart_query("i=<script>"), None);
    }

    #[test]
    fn rejected_take_does_not_poison_refund_under_burst() {
        let limiter = RateLimiter::new_global(2);
        let now = 1_700_000_000;
        let (ok1, b1, s1) = limiter.take("global", now);
        let (ok2, b2, s2) = limiter.take("global", now);
        assert!(ok1 && ok2);

        // Over-limit rejections must NOT inflate the counter past `per_minute`.
        for _ in 0..10 {
            let (ok, _, _) = limiter.take("global", now);
            assert!(!ok);
        }

        // Refunding both admitted slots must restore full capacity immediately.
        limiter.refund(&b1, s1);
        limiter.refund(&b2, s2);
        assert!(limiter.take("global", now).0);
        assert!(limiter.take("global", now).0);
        assert!(!limiter.take("global", now).0);
    }

    #[tokio::test]
    async fn wait_duration_and_html_wait_escaping() {
        assert_eq!(format_wait_duration(1), "1 second");
        assert_eq!(format_wait_duration(5), "5 seconds");
        assert_eq!(format_wait_duration(60), "1 minute");
        assert_eq!(format_wait_duration(180), "3 minutes");

        let resp = html_wait_response(
            StatusCode::TOO_MANY_REQUESTS,
            1,
            "<script>bad</script>",
            "a & b",
            "/pay/cart",
            "Go \"back\"",
        );
        let bytes = axum::body::to_bytes(resp.into_body(), 16_384)
            .await
            .unwrap();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!html.contains("<script>bad</script>"));
        assert!(html.contains("&lt;script&gt;bad&lt;/script&gt;"));
        assert!(html.contains("a &amp; b"));
        assert!(html.contains("Go &quot;back&quot;"));
    }
}
