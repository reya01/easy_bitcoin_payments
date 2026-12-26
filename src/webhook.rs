use std::sync::Arc;
use std::time::Duration;

use hmac::digest::KeyInit;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Default tolerance for the `t=` timestamp in a signature header.
pub const DEFAULT_TOLERANCE_SECS: i64 = 300;

/// Build the `X-EBP-Signature` header value:
/// `t=<unix>, v1=<hex HMAC_SHA256(secret, "<t>.<body>")>`
pub fn sign_payload(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(body);
    let signature = hex::encode(mac.finalize().into_bytes());
    format!("t={timestamp},v1={signature}")
}

/// Verify a signature header against a body.
///
/// Rejects malformed headers, signatures that do not match, and timestamps
/// outside `tolerance_secs` of `now` (replay protection).
pub fn verify_signature(
    secret: &str,
    header: &str,
    body: &[u8],
    now: i64,
    tolerance_secs: i64,
) -> bool {
    let mut timestamp: Option<i64> = None;
    let mut signature: Option<&str> = None;

    for part in header.split(',') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("t=") {
            timestamp = value.parse::<i64>().ok();
        } else if let Some(value) = part.strip_prefix("v1=") {
            signature = Some(value);
        }
    }

    let (Some(timestamp), Some(signature)) = (timestamp, signature) else {
        return false;
    };

    // Checked: a timestamp near i64::MIN or MAX is refused, never overflowed.
    match now.checked_sub(timestamp).and_then(i64::checked_abs) {
        Some(age) if age <= tolerance_secs => {}
        _ => return false,
    }

    let expected = sign_payload(secret, timestamp, body);
    let expected_signature = expected
        .split_once("v1=")
        .map(|(_, value)| value)
        .unwrap_or_default();

    crate::auth::ct_eq(expected_signature, signature)
}

/// Addresses a webhook must never be sent to: loopback, private, link-local,
/// unspecified, carrier-grade NAT, benchmarking/protocol ranges, cloud
/// metadata, and IPv6 forms that embed an IPv4 address (mapped `::ffff:`,
/// compatible, NAT64 `64:ff9b::/96`, 6to4 `2002::/16`), which are checked as the IPv4 they
/// carry, plus Teredo `2001::/32` and the old site-local `fec0::/10`.
pub(crate) fn ip_is_private(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || o[0] == 0 // 0.0.0.0/8
                || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 CGNAT (incl. 100.100.100.200)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24
                || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15
                || o[0] >= 224 // multicast and reserved
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return ip_is_private(std::net::IpAddr::V4(v4));
            }
            let seg = v6.segments();
            if seg[..6] == [0, 0, 0, 0, 0, 0] && !v6.is_unspecified() && !v6.is_loopback() {
                // IPv4-compatible ::a.b.c.d
                let v4 = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                );
                return ip_is_private(std::net::IpAddr::V4(v4));
            }
            if seg[..6] == [0, 0, 0, 0, 0xffff, 0] {
                // IPv4-translated (SIIT, RFC 2765) ::ffff:0:a.b.c.d
                let v4 = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                );
                return ip_is_private(std::net::IpAddr::V4(v4));
            }
            if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0] {
                // NAT64 64:ff9b::/96 carries an IPv4 address.
                let v4 = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                );
                return ip_is_private(std::net::IpAddr::V4(v4));
            }
            if seg[0] == 0x2002 {
                // 6to4 2002::/16 carries an IPv4 address in the next 32 bits.
                let v4 = std::net::Ipv4Addr::new(
                    (seg[1] >> 8) as u8,
                    seg[1] as u8,
                    (seg[2] >> 8) as u8,
                    seg[2] as u8,
                );
                return ip_is_private(std::net::IpAddr::V4(v4));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg[0] == 0x64 && seg[1] == 0xff9b && seg[2] == 1) // local NAT64 64:ff9b:1::/48 (RFC 8215)
                || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0) // discard-only 100::/64 (RFC 6666)
                || (seg[0] == 0x2001 && seg[1] == 0) // Teredo 2001::/32 (tunnel; hides an IPv4 address)
                || (seg[0] & 0xffc0) == 0xfec0 // site-local fec0::/10 (old private range)
                || (seg[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (seg[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || (seg[0] & 0xff00) == 0xff00 // multicast
        }
    }
}

/// Validate a merchant-supplied webhook URL (SSRF guard, beta hardening).
///
/// Rejects non-http(s) schemes, embedded credentials, and hosts that are
/// loopback / private / link-local IP literals or `localhost`-style names,
/// unless `allow_private` is true (local development, and the test suite's
/// loopback mock). This is only the textual first line of defence (it gives
/// the owner a plain message when saving): a public name that points at a
/// private address, or changes its answer later (DNS rebinding), is stopped
/// when connecting, by [`PublicOnlyResolver`] in [`WebhookEmitter`].
pub fn validate_webhook_url(raw: &str, allow_private: bool) -> Result<(), String> {
    let url = reqwest::Url::parse(raw).map_err(|e| {
        format!(
            "that is not a web address we can use ({e}). It should look like https://myshop.com/…"
        )
    })?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "the address must start with https:// or http:// (it starts with {other}://). Use https:// where you can."
            ))
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the address must not contain a username or password".to_string());
    }
    // A trailing dot is the same host ("localhost." == "localhost").
    let host = url
        .host_str()
        .ok_or("the address has no website name in it")?
        .to_lowercase()
        .trim_end_matches('.')
        .to_string();
    if allow_private {
        return Ok(());
    }
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".internal") {
        return Err("that address only works on your own computer or network, so this server cannot reach it. Use your shop's public https:// address.".to_string());
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        if ip_is_private(ip) {
            return Err("that address only works on your own computer or network, so this server cannot reach it. Use your shop's public https:// address.".to_string());
        }
    }
    Ok(())
}

/// Stricter URL check for opt-in custom webhook endpoints: requires `https://`
/// whenever `allow_private` is off so signed payment notices and buyer notes
/// never travel in plaintext.
pub fn validate_custom_webhook_url(raw: &str, allow_private: bool) -> Result<(), String> {
    validate_webhook_url(raw, allow_private)?;
    if !allow_private {
        let url = reqwest::Url::parse(raw).map_err(|e| format!("invalid webhook URL ({e})"))?;
        if url.scheme() != "https" {
            return Err("custom webhook addresses must start with https:// so payment notices stay encrypted in transit.".to_string());
        }
    }
    Ok(())
}

/// Keep only the addresses a webhook may be sent to (see [`ip_is_private`]).
fn public_addresses_only(addrs: Vec<std::net::SocketAddr>) -> Vec<std::net::SocketAddr> {
    addrs
        .into_iter()
        .filter(|a| !ip_is_private(a.ip()))
        .collect()
}

/// Looks a website name up and hands the connection ONLY its public
/// addresses. The textual check in [`validate_webhook_url`] cannot know what a
/// name will point to later; a name that points at this server's own network
/// (the wallet, the cloud's metadata address) would pass it, and so would a
/// name that changes its answer after the check ("DNS rebinding"). Checking
/// here, at the moment of connecting, uses the very address that is then
/// connected to, so there is no gap to slip through. Addresses written as
/// numbers in the URL never reach this resolver; the textual check covers them.
pub(crate) struct PublicOnlyResolver;

/// What the owner is told when a website name points at a private or local address.
const PRIVATE_NAME_REFUSED: &str =
    "that website name points at a private or local address, so nothing was sent";

/// A plain reason for a failed connection. `reqwest` keeps the real cause (a refused name, a
/// closed port, a timeout) in the error's chain of causes and prints only "error sending
/// request" on top; this walks the chain so the delivery log says what actually happened.
pub(crate) fn transport_reason(e: reqwest::Error) -> String {
    use std::error::Error as _;
    let mut causes = Vec::new();
    let mut cur = e.source();
    while let Some(c) = cur {
        causes.push(c.to_string());
        cur = c.source();
    }
    if causes.iter().any(|c| c.contains(PRIVATE_NAME_REFUSED)) {
        return PRIVATE_NAME_REFUSED.to_string();
    }
    if e.is_timeout() {
        return "the address took too long to answer".to_string();
    }
    if causes.is_empty() {
        return e.without_url().to_string();
    }
    format!("could not connect: {}", causes.join(": "))
}

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let found: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            let public = public_addresses_only(found);
            if public.is_empty() {
                let refused: Box<dyn std::error::Error + Send + Sync> = Box::new(
                    std::io::Error::new(std::io::ErrorKind::PermissionDenied, PRIVATE_NAME_REFUSED),
                );
                return Err(refused);
            }
            let addrs: reqwest::dns::Addrs = Box::new(public.into_iter());
            Ok(addrs)
        })
    }
}

/// Whether private/loopback webhook targets are allowed
/// (`EBP_WEBHOOK_ALLOW_PRIVATE=1`; local development only).
pub fn allow_private_from_env() -> bool {
    allow_private_value(std::env::var("EBP_WEBHOOK_ALLOW_PRIVATE").ok().as_deref())
}

/// The reading rule for `EBP_WEBHOOK_ALLOW_PRIVATE`: only `1`, `true` or `yes`
/// (any case, spaces ignored) turn the guard off; anything else, or nothing, keeps it on.
fn allow_private_value(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

#[derive(Debug, thiserror::Error)]
pub enum WebhookError {
    #[error("webhook request failed: {0}")]
    Transport(String),
    #[error("webhook endpoint returned HTTP {0}")]
    Status(u16),
    #[error("webhook endpoint returned HTTP {status} (Retry-After {retry_after_secs}s)")]
    RetryAfter { status: u16, retry_after_secs: i64 },
    /// The address answered "OK", but with an ordinary web page, so nothing
    /// that understands payment notices is listening there. Without this check
    /// a wrong address (for example a shop's home page) would show as
    /// "delivered" while no notice was ever handled.
    #[error("that address answered with a web page, not a payment-notice receiver; check the address is exactly the one your shop shows")]
    WebPage,
    #[error("that webhook address answered with an HTML web page instead of a webhook receiver; double-check the endpoint URL")]
    CustomWebPage,
}

/// Parse a numeric `Retry-After` header (seconds), clamped to `1..=43_200`.
fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<i64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&secs| secs > 0)
        .map(|secs| secs.clamp(1, 43_200))
}

fn looks_like_html_document(body: &[u8]) -> bool {
    let prefix = String::from_utf8_lossy(&body[..body.len().min(4096)]).to_ascii_lowercase();
    let trimmed = prefix.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<!doctype html")
        || trimmed.starts_with("<html")
        || prefix.contains("<html")
}

/// Cap for draining successful (`2xx`) webhook response bodies so HTTP/1.1
/// keep-alive connections return cleanly to `reqwest`'s pool without ever
/// allocating unbounded memory or lingering on a huge/hostile response body.
const MAX_DRAIN_BODY_BYTES: usize = 8 * 1024;
/// Maximum time spent draining a `2xx` response body for keep-alive reuse so a
/// slow-body receiver drops connection reuse promptly instead of pinning a
/// webhook dispatcher worker slot for the full client timeout.
const MAX_DRAIN_DURATION: Duration = Duration::from_millis(100);

/// Drain up to [`MAX_DRAIN_BODY_BYTES`] of a successful response body within
/// [`MAX_DRAIN_DURATION`] so HTTP/1.1 keep-alive connections return cleanly to
/// `reqwest`'s pool.
///
/// Drops immediately when `Content-Length` already exceeds the cap, discards
/// each chunk without buffering, and ignores drain I/O errors or drain
/// timeouts because the receiver already acknowledged delivery with a `2xx`.
async fn drain_for_keepalive(response: &mut reqwest::Response, already_read: usize) {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_DRAIN_BODY_BYTES as u64)
    {
        return;
    }
    let _ = tokio::time::timeout(MAX_DRAIN_DURATION, async {
        let mut drained = already_read;
        while drained <= MAX_DRAIN_BODY_BYTES {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    drained = drained.saturating_add(chunk.len().max(1));
                }
                Ok(None) | Err(_) => break,
            }
        }
    })
    .await;
}

/// Delivers signed webhook events to a store.
///
/// The emitter performs a single delivery attempt with a timeout. Retries
/// with backoff (1m / 5m / 30m / 2h / 12h), the delivery log, and one-tap
/// re-send are future work and require the `webhook_deliveries` table.
#[derive(Clone)]
pub struct WebhookEmitter {
    client: reqwest::Client,
}

impl WebhookEmitter {
    pub fn new(timeout_secs: u64) -> Self {
        let mut builder =
            reqwest::Client::builder().timeout(Duration::from_secs(timeout_secs.max(1)));
        // A name must resolve to public addresses only, at connection time
        // (unless the owner turned on EBP_WEBHOOK_ALLOW_PRIVATE for a shop on
        // their own network).
        if !allow_private_from_env() {
            // An environment proxy would look the name up itself and skip this
            // check, so it is not used while the check is on.
            builder = builder
                .no_proxy()
                .dns_resolver(Arc::new(PublicOnlyResolver));
        }
        let client = builder
            // SECURITY (beta hardening): never follow redirects. A merchant
            // URL that 302s to an internal address (cloud metadata,
            // barkd on 127.0.0.1) would otherwise bypass URL validation.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("ebp/", env!("CARGO_PKG_VERSION")))
            .build()
            // Builder::build only fails on TLS-backend init (system-wide
            // breakage). A fallback WITHOUT a timeout would let one hung
            // merchant endpoint stall emit() forever — panic loudly at
            // startup instead.
            .expect("reqwest client TLS backend unavailable");
        Self { client }
    }

    pub async fn emit(
        &self,
        url: &str,
        secret: &str,
        event: &str,
        idempotency_key: &str,
        payload: &serde_json::Value,
    ) -> Result<(), WebhookError> {
        self.emit_inner(url, secret, event, idempotency_key, payload, false)
            .await
    }

    /// Deliver to a custom webhook endpoint. Accepts simple `200 text/html`
    /// acknowledgements (e.g. PHP `echo "OK"` or Express `res.send("ok")`)
    /// unless the response body actually looks like an HTML document.
    pub async fn emit_custom(
        &self,
        url: &str,
        secret: &str,
        event: &str,
        idempotency_key: &str,
        payload: &serde_json::Value,
    ) -> Result<(), WebhookError> {
        self.emit_inner(url, secret, event, idempotency_key, payload, true)
            .await
    }

    async fn emit_inner(
        &self,
        url: &str,
        secret: &str,
        event: &str,
        idempotency_key: &str,
        payload: &serde_json::Value,
        custom: bool,
    ) -> Result<(), WebhookError> {
        let body = serde_json::to_vec(payload)
            .map_err(|e| WebhookError::Transport(format!("could not serialize payload: {e}")))?;
        let timestamp = crate::util::now_unix();
        let signature = sign_payload(secret, timestamp, &body);

        let mut response = self
            .client
            .post(url)
            .header("content-type", "application/json")
            .header("x-ebp-event", event)
            .header("x-ebp-idempotency-key", idempotency_key)
            .header("x-ebp-signature", signature)
            .body(body)
            .send()
            .await
            .map_err(|e| WebhookError::Transport(transport_reason(e)))?;

        let status = response.status();
        if status.is_success() {
            let is_html_ct = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_ascii_lowercase().starts_with("text/html"))
                .unwrap_or(false);
            if is_html_ct {
                if !custom {
                    return Err(WebhookError::WebPage);
                }
                let mut sample = Vec::with_capacity(512);
                let mut total_read = 0usize;
                let mut eof = false;
                while sample.len() < 4096 {
                    match response.chunk().await {
                        Ok(Some(chunk)) => {
                            total_read = total_read.saturating_add(chunk.len());
                            let take = (4096 - sample.len()).min(chunk.len());
                            sample.extend_from_slice(&chunk[..take]);
                        }
                        Ok(None) => {
                            eof = true;
                            break;
                        }
                        Err(e) => return Err(WebhookError::Transport(transport_reason(e))),
                    }
                }
                if looks_like_html_document(&sample) {
                    return Err(WebhookError::CustomWebPage);
                }
                if !eof {
                    drain_for_keepalive(&mut response, total_read).await;
                }
            } else {
                drain_for_keepalive(&mut response, 0).await;
            }
            Ok(())
        } else {
            let code = status.as_u16();
            if matches!(code, 429 | 503) {
                if let Some(retry_after_secs) = parse_retry_after_secs(response.headers()) {
                    return Err(WebhookError::RetryAfter {
                        status: code,
                        retry_after_secs,
                    });
                }
            }
            Err(WebhookError::Status(code))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "whsec_test_secret";

    #[test]
    fn ssrf_guard_blocks_embedded_and_unusual_private_addresses() {
        for bad in [
            "http://127.0.0.1/",
            "http://localhost./",
            "http://LOCALHOST/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[::127.0.0.1]/",
            "http://[64:ff9b::7f00:1]/",
            "http://0.0.0.0/",
            "http://0.1.2.3/",
            "http://100.100.100.200/",
            "http://100.64.0.1/",
            "http://192.0.0.1/",
            "http://198.18.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/",
            "http://[fd00::1]/",
            "http://[ff02::1]/",
            "http://224.0.0.1/",
            "http://[2002:7f00:1::1]/",
            "http://[2001:0:4136:e378:8000:63bf:3fff:fdd2]/",
            "http://[fec0::1]/",
        ] {
            assert!(
                validate_webhook_url(bad, false).is_err(),
                "should block {bad}"
            );
        }
        for good in [
            "https://shop.example.com/hook",
            "https://203.0.113.9/hook",
            "https://[2001:db8::1]/hook",
            "http://100.63.0.1/",
            "http://198.20.0.1/",
            "https://[2002:cb00:7109::1]/hook",
        ] {
            assert!(
                validate_webhook_url(good, false).is_ok(),
                "should allow {good}"
            );
        }
    }

    #[test]
    fn every_private_range_is_blocked_on_its_own_and_its_neighbours_are_not() {
        let private = |s: &str| ip_is_private(s.parse().unwrap());
        for blocked in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "0.9.9.9",
            "100.64.0.1",
            "100.127.255.255",
            "192.0.0.9",
            "198.18.0.1",
            "198.19.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "febf::1",
            "fec0::1",
            "fc00::1",
            "fdff::1",
            "ff02::1",
            "::ffff:10.0.0.1",
            "::a00:1",
            "64:ff9b::a00:1",
            "2002:a00:1::1",
            "2001:0:1::1",
        ] {
            assert!(private(blocked), "{blocked} must count as private");
        }
        for open in [
            "8.8.8.8",
            "8.0.0.8",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "192.0.1.0",
            "192.1.0.1",
            "192.167.0.1",
            "198.17.255.255",
            "198.20.0.1",
            "223.255.255.254",
            "2001:db8::1",
            "2001:1::1",
            "fe7f::1",
            "fbff::1",
            "::ffff:8.8.8.8",
            "::808:808",
            "::c000:101",
            "64:ff9b::808:808",
            "64:ff9b::c000:101",
            "64:1::2",
            "2002:808:808::1",
            "2002:c000:100::1",
        ] {
            assert!(!private(open), "{open} is a public address");
        }
    }

    #[test]
    fn web_addresses_with_a_username_or_a_password_are_refused() {
        for bad in [
            "https://user:secret@shop.example.com/hook",
            "https://user@shop.example.com/hook",
            "https://:secret@shop.example.com/hook",
        ] {
            let err = validate_webhook_url(bad, false).unwrap_err();
            assert!(err.contains("username or password"), "{bad}: {err}");
        }
    }

    #[test]
    fn local_style_names_are_refused_even_when_they_are_not_just_localhost() {
        for bad in [
            "http://metadata.google.internal/",
            "http://anything.internal/hook",
            "http://shop.localhost/hook",
            "http://printer.internal./",
        ] {
            let err = validate_webhook_url(bad, false).unwrap_err();
            assert!(
                err.contains("only works on your own computer"),
                "{bad}: {err}"
            );
        }
        assert!(validate_webhook_url("https://internal.example.com/", false).is_ok());
        assert!(validate_webhook_url("https://localhost.example.com/", false).is_ok());
    }

    #[test]
    fn the_allow_private_switch_reads_only_yes_like_values() {
        for on in ["1", "true", "TRUE", " yes ", "Yes"] {
            assert!(allow_private_value(Some(on)), "{on:?} turns the guard off");
        }
        for off in ["", "0", "false", "no", "2", "on"] {
            assert!(
                !allow_private_value(Some(off)),
                "{off:?} keeps the guard on"
            );
        }
        assert!(!allow_private_value(None), "not set keeps the guard on");
    }

    #[test]
    fn only_public_addresses_are_kept_when_a_name_is_resolved() {
        let addr = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
        let kept = public_addresses_only(vec![
            addr("127.0.0.1:0"),
            addr("10.1.2.3:0"),
            addr("[::1]:0"),
            addr("169.254.169.254:0"),
            addr("203.0.113.9:0"),
            addr("[2001:db8::1]:0"),
        ]);
        assert_eq!(kept, vec![addr("203.0.113.9:0"), addr("[2001:db8::1]:0")]);
        assert!(public_addresses_only(vec![addr("192.168.0.9:0")]).is_empty());
    }

    #[tokio::test]
    async fn a_name_that_points_at_this_machine_is_never_connected_to() {
        // "localhost" passes no public check: nothing may connect, even though
        // a listener is right there.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let emitter = WebhookEmitter::new(2);
        let result = emitter
            .emit(
                &format!("http://localhost:{port}/hook"),
                SECRET,
                "invoice.paid",
                "key-1",
                &serde_json::json!({"event": "invoice.paid"}),
            )
            .await;
        assert!(
            matches!(result, Err(WebhookError::Transport(_))),
            "{result:?}"
        );
        // The delivery log must say why, in plain words, not just "request failed".
        let shown = result.unwrap_err().to_string();
        assert!(
            shown.contains("points at a private or local address"),
            "the refusal reason must reach the log: {shown}"
        );
        assert!(
            matches!(
                listener.accept(),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
            ),
            "no connection may reach the local listener"
        );
    }

    #[test]
    fn fuzz_only_the_true_signature_over_the_exact_body_is_accepted() {
        let now = 1_700_000_000;
        let body = b"{\"event\":\"invoice.paid\",\"invoice_id\":\"inv_1\"}".to_vec();
        let header = sign_payload(SECRET, now, &body);
        let (_, sig) = header.split_once("v1=").unwrap();
        for case in 0..crate::fuzz::cases(5_000) {
            let mut rng = crate::fuzz::Rng::for_case(0x51C, case);
            // A changed header: if it is accepted, it must still carry the true
            // signature and a timestamp within the tolerance.
            let bad = String::from_utf8_lossy(&rng.mutate(header.as_bytes())).to_string();
            if verify_signature(SECRET, &bad, &body, now, 300) {
                let mut t = None;
                let mut v = None;
                for part in bad.split(',') {
                    let part = part.trim();
                    if let Some(x) = part.strip_prefix("t=") {
                        t = x.parse::<i64>().ok();
                    } else if let Some(x) = part.strip_prefix("v1=") {
                        v = Some(x.to_string());
                    }
                }
                assert_eq!(v.as_deref(), Some(sig), "case {case}: accepted {bad:?}");
                assert!(
                    t.is_some_and(|t| (now - t).abs() <= 300),
                    "case {case}: {bad:?}"
                );
            }
            // Any change to the body is refused.
            let changed = rng.mutate(&body);
            if changed != body {
                assert!(
                    !verify_signature(SECRET, &header, &changed, now, 300),
                    "case {case}: a changed body was accepted"
                );
            }
            // Random headers never crash and never pass.
            let junk = String::from_utf8_lossy(&rng.bytes(120)).to_string();
            assert!(!verify_signature(SECRET, &junk, &body, now, 300) || junk.contains(sig));
        }
    }

    #[test]
    fn signature_has_expected_shape() {
        let header = sign_payload(SECRET, 1_700_000_000, b"{\"a\":1}");
        assert!(header.starts_with("t=1700000000,v1="));
        let (_, sig) = header.split_once("v1=").unwrap();
        assert_eq!(sig.len(), 64);
    }

    #[test]
    fn signature_is_deterministic() {
        let a = sign_payload(SECRET, 1_700_000_000, b"body");
        let b = sign_payload(SECRET, 1_700_000_000, b"body");
        assert_eq!(a, b);
    }

    #[test]
    fn verify_accepts_fresh_valid_signature() {
        let now = 1_700_000_000;
        let body = b"{\"event\":\"invoice.paid\"}";
        let header = sign_payload(SECRET, now, body);
        assert!(verify_signature(SECRET, &header, body, now, 300));
        assert!(verify_signature(SECRET, &header, body, now + 299, 300));
    }

    #[test]
    fn verify_rejects_tampered_body() {
        let now = 1_700_000_000;
        let header = sign_payload(SECRET, now, b"original");
        assert!(!verify_signature(SECRET, &header, b"tampered", now, 300));
    }

    #[test]
    fn verify_rejects_wrong_secret() {
        let now = 1_700_000_000;
        let body = b"payload";
        let header = sign_payload(SECRET, now, body);
        assert!(!verify_signature("whsec_other", &header, body, now, 300));
    }

    #[test]
    fn verify_rejects_stale_timestamp() {
        let now = 1_700_000_000;
        let body = b"payload";
        let header = sign_payload(SECRET, now, body);
        assert!(!verify_signature(SECRET, &header, body, now + 301, 300));
        assert!(!verify_signature(SECRET, &header, body, now - 301, 300));
    }

    #[test]
    fn url_validation_blocks_internal_targets() {
        assert!(validate_webhook_url("https://shop.example.com/hook", false).is_ok());
        assert!(validate_custom_webhook_url("https://hooks.example.com/ebp", false).is_ok());
        assert!(validate_custom_webhook_url("http://hooks.example.com/ebp", false).is_err());
        assert!(validate_custom_webhook_url("http://127.0.0.1:9999/hook", true).is_ok());
        assert!(!looks_like_html_document(b"OK"));
        assert!(looks_like_html_document(
            b"<!DOCTYPE html><html><body>hi</body></html>"
        ));
        assert!(looks_like_html_document(b"  <html><body>hi</body></html>"));
        let mut padded = vec![b' '; 700];
        padded.extend_from_slice(b"<html><body>late tag</body></html>");
        assert!(
            looks_like_html_document(&padded),
            "HTML document after >512-byte preamble must be detected within 4 KiB sample"
        );
        assert!(looks_like_html_document(
            "\u{feff}<!doctype html><html><body>bom</body></html>".as_bytes()
        ));
        for bad in [
            "http://127.0.0.1:3000/x",
            "http://localhost/x",
            "http://10.0.0.5/x",
            "http://192.168.1.1/x",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/x",
            "ftp://example.com/x",
            "https://user:pw@example.com/x",
            "not a url",
        ] {
            assert!(
                validate_webhook_url(bad, false).is_err(),
                "{bad} must be rejected"
            );
        }
        assert!(validate_webhook_url("http://127.0.0.1:9/x", true).is_ok());
        // The message a shop owner sees is plain, not jargon.
        for bad in ["http://localhost/x", "http://192.168.1.1/x"] {
            let msg = validate_webhook_url(bad, false).unwrap_err();
            assert!(msg.contains("your own computer or network"), "{msg}");
            assert!(msg.contains("public https:// address"), "{msg}");
        }
    }

    #[test]
    fn verify_rejects_malformed_headers() {
        let now = 1_700_000_000;
        assert!(!verify_signature(SECRET, "", b"x", now, 300));
        assert!(!verify_signature(SECRET, "v1=abc", b"x", now, 300));
        assert!(!verify_signature(
            SECRET,
            "t=notanumber,v1=abc",
            b"x",
            now,
            300
        ));
        assert!(!verify_signature(SECRET, "t=1700000000", b"x", now, 300));
        // Extreme timestamps are refused without overflowing.
        for t in [i64::MIN, i64::MIN + 1, i64::MAX] {
            let header = sign_payload(SECRET, t, b"x");
            assert!(!verify_signature(SECRET, &header, b"x", now, 300));
        }
    }

    fn read_http_request(stream: &mut std::net::TcpStream, buf: &mut Vec<u8>) -> bool {
        use std::io::Read as _;
        let mut tmp = [0u8; 4096];
        let hdr_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            match stream.read(&mut tmp) {
                Ok(0) | Err(_) => return false,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..hdr_end]);
        let content_len = head
            .lines()
            .skip(1)
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") {
                    v.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let total = hdr_end + 4 + content_len;
        while buf.len() < total {
            match stream.read(&mut tmp) {
                Ok(0) | Err(_) => return false,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        }
        buf.drain(..total);
        true
    }

    #[tokio::test]
    async fn keep_alive_reuses_one_tcp_connection_for_short_2xx_webhook_responses() {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let accepts_srv = Arc::clone(&accepts);
        let requests_srv = Arc::clone(&requests);

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let reqs = Arc::clone(&requests_srv);
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let body = b"{\"ok\":true}";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        body.len()
                    );
                    while read_http_request(&mut stream, &mut buf) {
                        reqs.fetch_add(1, Ordering::SeqCst);
                        if stream.write_all(resp.as_bytes()).is_err()
                            || stream.write_all(body).is_err()
                            || stream.flush().is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });

        let emitter = WebhookEmitter::new(5);
        let url = format!("http://{addr}/hook");
        let payload = serde_json::json!({"event": "invoice.paid"});
        for i in 0..5 {
            emitter
                .emit(&url, SECRET, "invoice.paid", &format!("ka-{i}"), &payload)
                .await
                .unwrap();
        }
        assert_eq!(requests.load(Ordering::SeqCst), 5);
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "draining short 200 OK JSON bodies must return the socket to reqwest's keep-alive pool"
        );
    }

    #[tokio::test]
    async fn keep_alive_drain_is_bounded_for_huge_2xx_responses() {
        use std::io::Write as _;

        // Case 1: huge declared Content-Length (1 MiB) where the peer never sends
        // the full body — emit must return Ok immediately without waiting or buffering.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_cl = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                if read_http_request(&mut stream, &mut buf) {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1048576\r\n\r\n{\"ok\":true}",
                    );
                    let _ = stream.flush();
                    // Hold the socket open briefly to prove the client does not wait for 1 MiB.
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        });

        let emitter = WebhookEmitter::new(5);
        let started = std::time::Instant::now();
        emitter
            .emit(
                &format!("http://{addr_cl}/huge-cl"),
                SECRET,
                "invoice.paid",
                "huge-cl-1",
                &serde_json::json!({"event": "invoice.paid"}),
            )
            .await
            .expect("200 OK with huge Content-Length must succeed without waiting");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "must not linger trying to drain a 1 MiB response body"
        );

        // Case 2: chunked response streaming > MAX_DRAIN_BODY_BYTES stops draining
        // once the 8 KiB cap is exceeded.
        let listener2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_chunked = listener2.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener2.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                if read_http_request(&mut stream, &mut buf) {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n",
                    );
                    let chunk_data = vec![b'x'; 4096];
                    let chunk_hdr = format!("{:x}\r\n", chunk_data.len());
                    for _ in 0..8 {
                        if stream.write_all(chunk_hdr.as_bytes()).is_err()
                            || stream.write_all(&chunk_data).is_err()
                            || stream.write_all(b"\r\n").is_err()
                            || stream.flush().is_err()
                        {
                            break;
                        }
                    }
                    // Do not send the terminating 0-chunk immediately: client must have
                    // stopped draining after MAX_DRAIN_BODY_BYTES anyway.
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        });

        let started = std::time::Instant::now();
        emitter
            .emit(
                &format!("http://{addr_chunked}/huge-chunked"),
                SECRET,
                "invoice.paid",
                "huge-chunked-1",
                &serde_json::json!({"event": "invoice.paid"}),
            )
            .await
            .expect("200 OK with huge chunked body must succeed after bounded drain");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "must stop draining chunked stream once cap is exceeded"
        );
    }

    #[tokio::test]
    async fn custom_text_html_small_ack_reuses_connection_and_html_doc_is_rejected() {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_srv = Arc::clone(&accepts);

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let body = b"OK";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        body.len()
                    );
                    while read_http_request(&mut stream, &mut buf) {
                        if stream.write_all(resp.as_bytes()).is_err()
                            || stream.write_all(body).is_err()
                            || stream.flush().is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });

        let emitter = WebhookEmitter::new(5);
        let url = format!("http://{addr}/custom-ok");
        let payload = serde_json::json!({"event": "pay_link.paid"});
        for i in 0..3 {
            emitter
                .emit_custom(&url, SECRET, "pay_link.paid", &format!("c-{i}"), &payload)
                .await
                .unwrap();
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 1);

        // Full HTML document still rejected with CustomWebPage.
        let html_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let html_addr = html_listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = html_listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                if read_http_request(&mut stream, &mut buf) {
                    let body = b"<!DOCTYPE html><html><body>Homepage</body></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body);
                    let _ = stream.flush();
                }
            }
        });
        let err = emitter
            .emit_custom(
                &format!("http://{html_addr}/page"),
                SECRET,
                "pay_link.paid",
                "c-html",
                &payload,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, WebhookError::CustomWebPage), "got: {err}");
    }
}
