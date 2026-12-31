//! HTTP routes for opt-in public Payment Links (`/pay`, `/pay/{slug}`) and
//! their owner-authenticated admin API (`/api/v1/admin/pay-links/...`).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{
    header::{CACHE_CONTROL, REFERRER_POLICY},
    HeaderMap, HeaderValue, Method, StatusCode,
};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::error::AppError;
use crate::pay_links::{self, PayLink};
use crate::routes::manual_invoices::issue_lightning;
use crate::routes::AppState;

mod admin;
mod cart;
mod images;
mod public;
#[cfg(test)]
mod tests;

pub use admin::*;
#[cfg(test)]
use cart::evaluate_cart_inputs;
pub use cart::*;
pub use images::*;
#[cfg(test)]
use images::{ImageCacheLookup, MAX_CACHED_IMAGE_BYTES};
pub use public::*;

/// How many public Pay Page invoice creations may talk to the wallet at once.
/// Bounds blocking-pool/wallet work even if many clients arrive in one burst.
const PUBLIC_CREATE_SLOTS: usize = 4;
static CREATE_SLOTS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(PUBLIC_CREATE_SLOTS)));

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

fn push_form_answer(answers: &mut HashMap<String, String>, k: String, v: String) {
    if k.starts_with("q_") && k.len() <= 80 && answers.len() < MAX_FORM_ANSWER_FIELDS {
        let cut: String = v
            .chars()
            .take(pay_links::MAX_QUESTION_ANSWER_LEN * 2)
            .collect();
        answers.insert(k, cut);
    }
}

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
            _ => push_form_answer(&mut out.answers, k, v),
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
            _ => push_form_answer(&mut out.answers, k, v),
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

fn notice_disabled(is_test: bool, no_store: bool) -> Response {
    let html = pay_links::render_notice_html(
        None,
        None,
        "Payment pages are not enabled",
        "This server is not accepting payments through public pay pages right now.",
        None,
        None,
        is_test,
    );
    if no_store {
        html_no_store_response(StatusCode::NOT_FOUND, html)
    } else {
        html_response(StatusCode::NOT_FOUND, html)
    }
}

fn notice_not_ready(is_test: bool, no_store: bool) -> Response {
    let html = pay_links::render_notice_html(
        None,
        None,
        "Payment pages are not ready yet",
        "Please check back shortly.",
        None,
        None,
        is_test,
    );
    if no_store {
        html_no_store_response(StatusCode::NOT_FOUND, html)
    } else {
        html_response(StatusCode::NOT_FOUND, html)
    }
}

fn verify_pow_error(
    required_bits: Option<u32>,
    scope: &str,
    ip: &str,
    challenge: Option<&str>,
    nonce: Option<&str>,
    now: i64,
    expired_msg: &'static str,
) -> Option<&'static str> {
    let req_bits = required_bits?;
    let outcome = match (challenge, nonce) {
        (Some(challenge), Some(nonce)) => {
            crate::pow::verify_outcome_for_client(scope, ip, challenge, nonce, now, req_bits)
        }
        _ => crate::pow::VerifyOutcome::Invalid,
    };
    match outcome {
        crate::pow::VerifyOutcome::Valid => None,
        crate::pow::VerifyOutcome::Expired => Some(expired_msg),
        crate::pow::VerifyOutcome::Invalid => Some(
            "Please wait a moment for the quick anti-spam check below to finish, then try again.",
        ),
    }
}

enum CreateGateErr {
    Busy(&'static str),
    OpenLimit(String),
    Pow(&'static str),
    GlobalRate(&'static str),
}

#[allow(clippy::too_many_arguments)]
async fn claim_create_gate(
    state: &AppState,
    plain_lan: bool,
    scope: &str,
    ip: &str,
    confirmed_open_for_ip: usize,
    oldest_open_exp: Option<i64>,
    open_count: i64,
    open_for_scope: i64,
    challenge: Option<&str>,
    nonce: Option<&str>,
    now: i64,
) -> Result<
    (
        tokio::sync::OwnedSemaphorePermit,
        crate::pow::InFlightIpGuard,
    ),
    CreateGateErr,
> {
    // Acquire a creation slot BEFORE consuming the single-use PoW nonce so a
    // busy-server 503 never wastes a legitimate buyer's solved challenge.
    let slot = match tokio::time::timeout(
        Duration::from_millis(500),
        CREATE_SLOTS.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(slot)) => slot,
        _ => {
            return Err(CreateGateErr::Busy(
                "The payment server is busy right now. Please try again in a moment.",
            ));
        }
    };

    // Atomically claim an in-flight per-IP slot AND evaluate+increment the
    // attempt counter so concurrent bursts from one IP cannot race past
    // `MAX_OPEN_INVOICES_PER_IP` or `IP_ATTEMPTS_BEFORE_POW`.
    let Some((in_flight_guard, required_bits)) = state.pow.try_claim_create_turn(
        ip,
        confirmed_open_for_ip,
        pay_links::MAX_OPEN_INVOICES_PER_IP,
        open_count,
        open_for_scope,
        now,
    ) else {
        return Err(CreateGateErr::OpenLimit(open_limit_message(
            oldest_open_exp,
            now,
        )));
    };

    if let Some(msg) = verify_pow_error(
        required_bits.filter(|_| !plain_lan),
        scope,
        ip,
        challenge,
        nonce,
        now,
        "The quick anti-spam check expired while this page was open. Please wait a moment for the fresh check below and try again.",
    ) {
        return Err(CreateGateErr::Pow(msg));
    }

    // Charge the global Pay Page creation quota ONLY after valid slug/cart,
    // contact, availability, and PoW checks succeed so junk cannot burn it.
    if !state.pow.allow_global_create() {
        return Err(CreateGateErr::GlobalRate(
            "Too many payment attempts right now. Please wait a moment and try again.",
        ));
    }

    Ok((slot, in_flight_guard))
}

fn est_usd_price_meta(state: &AppState, is_sats_only: bool) -> Option<serde_json::Value> {
    if !is_sats_only {
        return None;
    }
    state.rates.quote("USD").ok().map(|q| {
        serde_json::json!({
            "currency": "USD",
            "rate": format!("{:.2}", q.fiat_per_btc),
            "source": q.source,
            "at": q.quoted_at,
        })
    })
}

#[allow(clippy::too_many_arguments)]
async fn finalize_pay_link_invoice(
    state: &AppState,
    ip: &str,
    invoice_id: String,
    default_label: &str,
    ark_address: String,
    expires_at: i64,
    amount_sats: i64,
    in_flight_guard: crate::pow::InFlightIpGuard,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    state.pow.commit_open_invoice(
        in_flight_guard,
        ip,
        invoice_id.clone(),
        expires_at,
        crate::util::now_unix(),
    );

    let bolt11_desc = pay_links::bolt11_description_for_label(default_label);
    let bolt11 = match issue_lightning(
        state,
        &invoice_id,
        amount_sats,
        &bolt11_desc,
        pay_links::OPEN_SECS,
    )
    .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(
                invoice_id = %invoice_id,
                error = %err,
                "could not issue Lightning invoice for pay page; falling back to Ark"
            );
            None
        }
    };
    drop(slot);

    crate::branta::enqueue_initial_best_effort(
        &state.db,
        invoice_id.clone(),
        "pay_page",
        amount_sats,
        Some(ark_address),
        bolt11,
        pay_links::OPEN_SECS,
        expires_at,
    )
    .await;

    Redirect::to(&format!("/i/{invoice_id}")).into_response()
}

fn not_found_no_store() -> Response {
    let mut resp = AppError::NotFound.into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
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

fn open_limit_message(oldest_exp: Option<i64>, now: i64) -> String {
    let wait_mins = oldest_exp
        .map(|exp| (exp.saturating_sub(now).max(60) + 59) / 60)
        .unwrap_or(15);
    let min_word = if wait_mins == 1 { "minute" } else { "minutes" };
    format!(
        "You already have several open unpaid payment requests on this connection. Finish paying one or wait about {wait_mins} {min_word} for the oldest one to expire before starting another."
    )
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
