//! Moving from the free sslip.io address to the owner's own domain
//! (`docs/OWN_DOMAIN.md`). In testing, behind a Settings switch.
//!
//! The move never swaps one name for another in a single step:
//! 1. **check**: the new name must already reach this very server (a one-time
//!    token fetched over plain http through the new name);
//! 2. **serve**: the web server serves the new name next to the current one and
//!    gets its certificate; checked over https with the token again;
//! 3. **make main**: new links use the new name; the old one stays as a backup
//!    (passkeys made there keep working there);
//! 4. **watch**: for 14 days the new name is checked several times a day;
//! 5. **retire**: 30 days after step 3, if every check passed and the shop is
//!    calling the new name, the sslip.io backup is given up (warned 3 days
//!    ahead; the owner can postpone). A failed check keeps the backup.
//!
//! "Go back" makes the backup the main address again at any time.
//!
//! Changes to the web server are made by the address helper
//! (`scripts/address-helper.sh`, root, no network port), which takes a strict
//! request from `/updates/inbox/address-request.json`. Every name is checked
//! here and again by the helper. All decisions are made here, in Rust.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AppError;
use crate::settings;
use crate::util::now_unix;

/// Settings key: the Settings switch (off by default while in testing).
pub const ENABLED_KEY: &str = "own_domain_enabled";
/// Settings key: the move's state (JSON, [`MoveState`]).
pub const STATE_KEY: &str = "own_domain_state";
/// Settings key: the host name the shop last called with its key.
pub const SHOP_HOST_KEY: &str = "own_domain_shop_host";

/// Days of checks before the move counts as working.
pub const WATCH_DAYS: i64 = 14;
/// Days after the switch when the sslip.io backup is given up (if all is well).
pub const RETIRE_DAYS: i64 = 30;
/// How many days ahead the owner is warned before the backup is given up.
pub const RETIRE_WARN_DAYS: i64 = 3;
/// How long "keep it a little longer" postpones giving up the backup.
pub const POSTPONE_DAYS: i64 = 7;
/// How long a check token is valid.
pub const TOKEN_SECS: i64 = 30 * 60;
/// Seconds between watch checks.
pub const WATCH_EVERY_SECS: i64 = 6 * 3600;
const DAY: i64 = 86_400;

pub const NOT_A_NAME: &str =
    "That is not a domain name like pay.myshop.com. Use small letters, digits, dots and dashes.";

/// Where a move stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Nothing started (or a move was abandoned).
    #[default]
    Idle,
    /// The new name reaches this server; nothing changed yet.
    Checked,
    /// Asked the helper to serve the new name next to the current one.
    ServeRequested,
    /// Both names are served; the new one has a working certificate.
    Serving,
    /// Asked the helper to make the new name the main address.
    MainRequested,
    /// The new name is the main address; the backup still works. Watching.
    Main,
    /// Asked the helper to give up the backup.
    RetireRequested,
    /// Done: only the new name is served.
    Retired,
    /// Asked the helper to make the backup the main address again.
    BackRequested,
}

/// The move, saved under [`STATE_KEY`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveState {
    pub step: Step,
    /// The owner's own name being moved to.
    pub name: Option<String>,
    /// The address that was the main one before the move (the backup).
    pub backup: Option<String>,
    /// One-time token for the checks (the `/.well-known/ebp-check/` page).
    pub token: Option<String>,
    /// Separate random body returned by `/.well-known/ebp-check/{token}` so an
    /// external reflection oracle echoing the URL token can never pass as this server.
    #[serde(default)]
    pub token_proof: Option<String>,
    pub token_expires: i64,
    /// When the new name became the main address.
    pub switched_at: Option<i64>,
    pub last_check_at: Option<i64>,
    pub last_ok_at: Option<i64>,
    /// Failed watch checks since the switch (any failure keeps the backup).
    pub failures: u32,
    /// Plain-words reason of the last failed check.
    pub last_problem: Option<String>,
    /// The owner asked to keep the backup until this time.
    pub keep_backup_until: Option<i64>,
    /// The helper request id we are waiting for.
    pub request_id: Option<String>,
    /// Phone notices already sent for this move (so each goes once).
    #[serde(default)]
    pub told: Vec<String>,
}

pub fn is_enabled(conn: &Connection) -> Result<bool, AppError> {
    Ok(settings::get(conn, ENABLED_KEY)?.as_deref() == Some("1"))
}

pub fn load(conn: &Connection) -> Result<MoveState, AppError> {
    Ok(settings::get(conn, STATE_KEY)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

pub fn save(conn: &Connection, st: &MoveState) -> Result<(), AppError> {
    let json = serde_json::to_string(st).map_err(|e| AppError::Internal(e.to_string()))?;
    settings::set(conn, STATE_KEY, &json)
}

/// A plain host name the owner may move to: lower case, dots between labels,
/// no IP address, at most 253 characters, not a free sslip.io-style name.
/// Returns the cleaned name (trimmed, lower case, no trailing dot or scheme).
pub fn clean_name(raw: &str) -> Result<String, AppError> {
    let mut s = raw.trim().to_ascii_lowercase();
    for p in ["https://", "http://"] {
        if let Some(r) = s.strip_prefix(p) {
            s = r.to_string();
        }
    }
    let s = s.trim_end_matches('/').trim_end_matches('.').to_string();
    let bad = || AppError::BadRequest(NOT_A_NAME.into());
    if s.is_empty() || s.len() > 253 || s.parse::<IpAddr>().is_ok() {
        return Err(bad());
    }
    let labels: Vec<&str> = s.split('.').collect();
    if labels.len() < 2 {
        return Err(bad());
    }
    for l in &labels {
        let ok = !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !ok {
            return Err(bad());
        }
    }
    let tld = labels[labels.len() - 1];
    if !tld.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err(bad());
    }
    if is_free_ip_name(&s) {
        return Err(AppError::BadRequest(
            "That is a free address made from an IP. Use a domain you own, like pay.myshop.com."
                .into(),
        ));
    }
    Ok(s)
}

/// sslip.io / nip.io style names, which are made from an IP address.
pub fn is_free_ip_name(host: &str) -> bool {
    ["sslip.io", "nip.io"]
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// The IPv4 address an sslip.io or nip.io name stands for (`203-0-113-7.sslip.io`).
pub fn sslip_ip(host: &str) -> Option<IpAddr> {
    let first = host
        .strip_suffix(".sslip.io")
        .or_else(|| host.strip_suffix(".nip.io"))?;
    let first = first.rsplit('.').next()?;
    first
        .replace('-', ".")
        .parse::<std::net::Ipv4Addr>()
        .ok()
        .map(IpAddr::V4)
}

/// The host part of a full address (`https://pay.example.com/x` → `pay.example.com`).
pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next()?.split(':').next()?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Cloudflare's published proxy address ranges (cloudflare.com/ips). A name
/// that resolves into one of them has the orange cloud (proxy) turned on.
const CLOUDFLARE_V4: &[(u32, u8)] = &[
    (0xAD_F5_30_00, 20), // 173.245.48.0/20
    (0x67_15_F4_00, 22), // 103.21.244.0/22
    (0x67_16_C8_00, 22), // 103.22.200.0/22
    (0x67_1F_04_00, 22), // 103.31.4.0/22
    (0x8D_65_40_00, 18), // 141.101.64.0/18
    (0x6C_A2_C0_00, 18), // 108.162.192.0/18
    (0xBE_5D_F0_00, 20), // 190.93.240.0/20
    (0xBC_72_60_00, 20), // 188.114.96.0/20
    (0xC5_EA_F0_00, 22), // 197.234.240.0/22
    (0xC6_29_80_00, 17), // 198.41.128.0/17
    (0xA2_9E_00_00, 15), // 162.158.0.0/15
    (0x68_10_00_00, 13), // 104.16.0.0/13
    (0x68_18_00_00, 14), // 104.24.0.0/14
    (0xAC_40_00_00, 13), // 172.64.0.0/13
    (0x83_00_48_00, 22), // 131.0.72.0/22
];
const CLOUDFLARE_V6: &[(u128, u8)] = &[
    (0x2400_cb00 << 96, 32),
    (0x2606_4700 << 96, 32),
    (0x2803_f800 << 96, 32),
    (0x2405_b500 << 96, 32),
    (0x2405_8100 << 96, 32),
    (0x2a06_98c0 << 96, 29),
    (0x2c0f_f248 << 96, 32),
];

pub fn is_cloudflare_proxy(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let n = u32::from(v4);
            CLOUDFLARE_V4
                .iter()
                .any(|(net, len)| n >> (32 - len) == net >> (32 - len))
        }
        IpAddr::V6(v6) => {
            let n = u128::from(v6);
            CLOUDFLARE_V6
                .iter()
                .any(|(net, len)| n >> (128 - len) == net >> (128 - len))
        }
    }
}

/// What the check found, in plain words for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Finding {
    /// The name reaches this server: ready for the next step.
    Ready,
    /// The name does not exist yet (or the record is not visible yet).
    NotThereYet,
    /// The name goes through Cloudflare's proxy (orange cloud).
    CloudflareProxy,
    /// The name points at other addresses.
    Elsewhere { found: Vec<String> },
    /// The IPv4 record is right, but an IPv6 record points elsewhere.
    Ipv6Elsewhere { found: Vec<String> },
    /// The name points here but the check page did not answer (ports, firewall).
    NoAnswer,
    /// https on the new name does not work yet (certificate not ready or refused).
    NoCertificate,
}

impl Finding {
    pub fn words(&self) -> String {
        match self {
            Finding::Ready => "Ready: this name reaches your server.".into(),
            Finding::NotThereYet => "This name is not there yet. New records can take a few minutes (a new Cloudflare domain up to 24 hours). Check again later.".into(),
            Finding::CloudflareProxy => "This name goes through Cloudflare's proxy. In Cloudflare, open the record and turn the orange cloud off (Proxy status: DNS only), then check again.".into(),
            Finding::Elsewhere { found } => format!("This name points at {}, not at this server. Change the A record's address to this server's IP, then check again.", found.join(", ")),
            Finding::Ipv6Elsewhere { found } => format!("The A record is right, but an IPv6 (AAAA) record points at {}. Delete that AAAA record, then check again.", found.join(", ")),
            Finding::NoAnswer => "This name points here, but your server did not answer through it. Make sure ports 80 and 443 are open, then check again.".into(),
            Finding::NoCertificate => "Your server is getting the padlock certificate for this name. This usually takes under a minute. If it keeps failing, check that the domain has no CAA record that blocks Let's Encrypt.".into(),
        }
    }
}

fn format_found_ips(ips: &[IpAddr]) -> Vec<String> {
    let mut out = Vec::new();
    for ip in ips {
        let label = if crate::webhook::ip_is_private(*ip) {
            "a private network address".to_string()
        } else {
            ip.to_string()
        };
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

/// Classify a failed reachability check from what DNS said.
pub fn classify(resolved: &[IpAddr], expected: Option<IpAddr>) -> Finding {
    if resolved.is_empty() {
        return Finding::NotThereYet;
    }
    if resolved.iter().any(|ip| is_cloudflare_proxy(*ip)) {
        return Finding::CloudflareProxy;
    }
    if let Some(exp) = expected {
        let v4_ok = resolved
            .iter()
            .filter(|ip| ip.is_ipv4())
            .all(|ip| *ip == exp)
            && resolved.contains(&exp);
        if v4_ok {
            let v6_ips: Vec<IpAddr> = resolved.iter().copied().filter(|ip| ip.is_ipv6()).collect();
            if !v6_ips.is_empty() {
                return Finding::Ipv6Elsewhere {
                    found: format_found_ips(&v6_ips),
                };
            }
            return Finding::NoAnswer;
        }
        return Finding::Elsewhere {
            found: format_found_ips(resolved),
        };
    }
    if resolved.iter().any(|ip| crate::webhook::ip_is_private(*ip)) {
        return Finding::Elsewhere {
            found: format_found_ips(resolved),
        };
    }
    Finding::NoAnswer
}

/// Look a name up with the server's own resolver (no outside DNS service).
pub async fn resolve(name: &str) -> Vec<IpAddr> {
    match tokio::time::timeout(Duration::from_secs(8), tokio::net::lookup_host((name, 80))).await {
        Ok(Ok(addrs)) => {
            let mut v: Vec<IpAddr> = addrs.map(|a| a.ip()).collect();
            v.sort();
            v.dedup();
            v
        }
        _ => Vec::new(),
    }
}

fn client_for_name_pinned(
    name: &str,
    pinned: Option<std::net::SocketAddr>,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none());
    if let Some(addr) = pinned {
        // Pin the outbound connection directly to the already-validated IP so
        // reqwest performs zero second DNS lookups (no DNS-rebinding TOCTOU).
        let host = name.split(':').next().unwrap_or(name);
        builder = builder.no_proxy().resolve(host, addr);
    } else {
        // Domain names (the only host form accepted in production) connect only to
        // public IPs at connect time so DNS rebinding cannot reach loopback, LAN,
        // or cloud metadata endpoints (L7). Direct `ip:port` literals are only used
        // by localhost unit tests.
        let is_local_test_addr = cfg!(test) && name.parse::<std::net::SocketAddr>().is_ok();
        if !is_local_test_addr {
            builder = builder
                .no_proxy()
                .dns_resolver(std::sync::Arc::new(crate::webhook::PublicOnlyResolver));
        }
    }
    builder.build()
}

fn target_socket_addr(scheme: &str, name: &str, ip: IpAddr) -> std::net::SocketAddr {
    let default_port: u16 = if scheme == "https" { 443 } else { 80 };
    let port = match name.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => p.parse::<u16>().unwrap_or(default_port),
        _ => default_port,
    };
    std::net::SocketAddr::new(ip, port)
}

const MAX_TOKEN_BODY_BYTES: usize = 256;

/// Does `scheme://name/.well-known/ebp-check/<token>` answer with `expected_body`
/// when connecting strictly to `pinned_ip` (when supplied)?
/// Over https this also proves the certificate is valid for `name` (SNI + cert check).
/// Using a separate `expected_body` (`token_proof`) ensures a reflection oracle
/// that merely echoes the URL token can never spoof this server.
pub async fn token_answers_with_proof_pinned(
    scheme: &str,
    name: &str,
    token: &str,
    expected_body: &str,
    pinned_ip: Option<IpAddr>,
) -> bool {
    let pinned = pinned_ip.map(|ip| target_socket_addr(scheme, name, ip));
    let Ok(client) = client_for_name_pinned(name, pinned) else {
        return false;
    };
    let url = format!("{scheme}://{name}/.well-known/ebp-check/{token}");
    let Ok(mut r) = client.get(&url).send().await else {
        return false;
    };
    if !r.status().is_success() {
        return false;
    }
    if r.content_length()
        .is_some_and(|len| len > MAX_TOKEN_BODY_BYTES as u64)
    {
        return false;
    }
    let mut buf = Vec::with_capacity(64);
    while let Ok(Some(chunk)) = r.chunk().await {
        if buf.len().saturating_add(chunk.len()) > MAX_TOKEN_BODY_BYTES {
            return false;
        }
        buf.extend_from_slice(&chunk);
    }
    std::str::from_utf8(&buf)
        .map(|t| {
            let trimmed = t.trim();
            trimmed.len() == expected_body.len() && crate::auth::ct_eq(trimmed, expected_body)
        })
        .unwrap_or(false)
}

/// Does `scheme://name/.well-known/ebp-check/<token>` answer with `expected_body`?
/// Production DNS-validated callers use [`precheck_with_proof`] and
/// [`https_reaches_this_server`], which pin the probe to the validated server IP.
pub async fn token_answers_with_proof(
    scheme: &str,
    name: &str,
    token: &str,
    expected_body: &str,
) -> bool {
    token_answers_with_proof_pinned(scheme, name, token, expected_body, None).await
}

/// Does `scheme://name/.well-known/ebp-check/<token>` answer with the token?
/// Kept for low-level unit tests; production callers use [`token_answers_with_proof_pinned`].
pub async fn token_answers(scheme: &str, name: &str, token: &str) -> bool {
    token_answers_with_proof(scheme, name, token, token).await
}

/// Check DNS records for `name` against `expected` IP, failing closed whenever
/// `expected` is unknown (`None`) or records are missing, proxied via Cloudflare,
/// private, or pointing elsewhere.
fn dns_precheck(resolved: &[IpAddr], expected: Option<IpAddr>) -> Option<Finding> {
    if resolved.is_empty() {
        return Some(Finding::NotThereYet);
    }
    if resolved.iter().any(|ip| is_cloudflare_proxy(*ip)) {
        return Some(Finding::CloudflareProxy);
    }
    if resolved
        .iter()
        .any(|ip| crate::webhook::ip_is_private(*ip) && expected != Some(*ip))
    {
        return Some(classify(resolved, expected));
    }
    let Some(exp) = expected else {
        // Without a known server IP anchor, refuse to probe or trust an arbitrary
        // public host that could relay the check request back to this server.
        return Some(classify(resolved, None));
    };
    if let f @ (Finding::Elsewhere { .. } | Finding::Ipv6Elsewhere { .. }) =
        classify(resolved, Some(exp))
    {
        return Some(f);
    }
    None
}

/// The whole pre-check: does `name` resolve strictly to this server's `expected` IP
/// AND return our secret `expected_body` over plain http pinned to that exact IP?
pub async fn precheck_with_proof(
    name: &str,
    token: &str,
    expected_body: &str,
    expected: Option<IpAddr>,
) -> Finding {
    let resolved = resolve(name).await;
    if let Some(bad) = dns_precheck(&resolved, expected) {
        return bad;
    }
    let Some(exp) = expected else {
        return classify(&resolved, None);
    };
    if token_answers_with_proof_pinned("http", name, token, expected_body, Some(exp)).await {
        return Finding::Ready;
    }
    classify(&resolved, expected)
}

/// Compatibility wrapper used by existing unit tests.
pub async fn precheck(name: &str, token: &str, expected: Option<IpAddr>) -> Finding {
    precheck_with_proof(name, token, token, expected).await
}

/// Verify over HTTPS (pinned directly to `expected` IP) that `name` still resolves
/// strictly to this server's IP and answers with our secret `expected_body` proof.
pub async fn https_reaches_this_server(
    name: &str,
    token: &str,
    expected_body: &str,
    expected: Option<IpAddr>,
) -> bool {
    let resolved = resolve(name).await;
    if dns_precheck(&resolved, expected).is_some() {
        return false;
    }
    let Some(exp) = expected else {
        return false;
    };
    token_answers_with_proof_pinned("https", name, token, expected_body, Some(exp)).await
}

/// Is the check token right and still valid? (Constant-time compare via `ring`.)
pub fn token_matches(st: &MoveState, given: &str, now: i64) -> bool {
    match &st.token {
        Some(t) if now <= st.token_expires && t.len() == given.len() => {
            crate::auth::ct_eq(t, given)
        }
        _ => false,
    }
}

/// Return the secret response proof for `given` when the check token matches
/// and is unexpired (falling back to the token only for legacy in-flight state
/// written before `token_proof` existed).
pub fn token_proof_for<'a>(st: &'a MoveState, given: &str, now: i64) -> Option<&'a str> {
    if !token_matches(st, given, now) {
        return None;
    }
    st.token_proof.as_deref().or(st.token.as_deref())
}

pub fn new_token(st: &mut MoveState, now: i64) -> String {
    let t = crate::util::random_hex(16);
    let proof = crate::util::random_hex(16);
    st.token = Some(t.clone());
    st.token_proof = Some(proof);
    st.token_expires = now + TOKEN_SECS;
    t
}

// ---- The address helper -------------------------------------------------------

fn updates_dir() -> PathBuf {
    PathBuf::from(std::env::var("EBP_UPDATES_DIR").unwrap_or_else(|_| "/updates".into()))
}

/// Is the address helper installed? (It writes `status/address-helper.json`.)
pub fn helper_installed() -> bool {
    helper_installed_in(&updates_dir())
}

fn helper_installed_in(dir: &Path) -> bool {
    dir.join("status").join("address-helper.json").is_file()
}

/// What the web server should serve: the main name first, then the others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Serve {
    pub main: String,
    pub others: Vec<String>,
}

/// Ask the helper to serve exactly these names (written to a temporary file,
/// then renamed, so the helper never sees half a request). Returns the id.
pub fn request_serve(serve: &Serve) -> Result<String, AppError> {
    request_serve_in(&updates_dir(), serve)
}

fn request_serve_in(dir: &Path, serve: &Serve) -> Result<String, AppError> {
    if serve.others.len() > 2 {
        return Err(AppError::BadRequest(
            "Too many backup addresses configured (at most 2). Remove extra aliases before moving."
                .into(),
        ));
    }
    for n in std::iter::once(&serve.main).chain(serve.others.iter()) {
        // The backup sslip.io / nip.io name is allowed here; anything else must be clean.
        if !is_free_ip_name(n) {
            clean_name(n)?;
        } else if sslip_ip(n).is_none() {
            return Err(AppError::BadRequest(NOT_A_NAME.into()));
        }
    }
    let id = crate::util::random_hex(16);
    let body = serde_json::json!({
        "action": "address",
        "main": serve.main,
        "others": serve.others,
        "id": id,
    });
    let inbox = dir.join("inbox");
    let tmp = inbox.join(format!(".address-{id}.tmp"));
    std::fs::write(&tmp, body.to_string()).map_err(|e| AppError::Internal(e.to_string()))?;
    std::fs::rename(&tmp, inbox.join("address-request.json"))
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(id)
}

/// The helper's answer to a request: `Some(true)` done, `Some(false)` failed,
/// `None` not answered yet.
pub fn helper_result(id: &str) -> Option<bool> {
    helper_result_in(&updates_dir(), id)
}

fn helper_result_in(dir: &Path, id: &str) -> Option<bool> {
    let raw = std::fs::read_to_string(dir.join("status").join("address-status.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let got_id = v.get("id").and_then(Value::as_str);
    if got_id != Some(id) {
        // Older host helpers wrote `{"state":"failed","code":"bad_request","id":""}`
        // with an empty id; treat that as failure so a pending request cannot deadlock.
        if got_id == Some("")
            && v.get("state").and_then(Value::as_str) == Some("failed")
            && v.get("code").and_then(Value::as_str) == Some("bad_request")
        {
            return Some(false);
        }
        return None;
    }
    match v.get("state").and_then(Value::as_str) {
        Some("done") => Some(true),
        Some("failed") => Some(false),
        _ => None,
    }
}

// ---- Deciding the next step --------------------------------------------------

/// The server's current addresses, from its settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    pub main: Option<String>,
    pub backups: Vec<String>,
}

impl Current {
    pub fn from_config(c: &crate::config::Config) -> Self {
        Current {
            main: host_of(&c.public_base_url),
            backups: c.public_aliases.iter().filter_map(|a| host_of(a)).collect(),
        }
    }
    pub fn serves(&self, name: &str) -> bool {
        self.main.as_deref() == Some(name) || self.backups.iter().any(|b| b == name)
    }
}

/// Compute the DNS A-record `Name` (host/subdomain part) a domain registrar or
/// Cloudflare expects for `fqdn`. Returns `"@"` for an apex domain (`myshop.com`
/// or `myshop.co.uk`), and preserves multi-level subdomains (`pay.eu.myshop.com`
/// -> `"pay.eu"`).
pub fn dns_record_name(fqdn: &str) -> String {
    const TWO_LABEL_SUFFIXES: &[&str] = &[
        "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "net.uk", "com.au", "net.au", "org.au",
        "co.nz", "co.jp", "ne.jp", "or.jp", "com.br", "com.mx", "co.za", "co.in", "com.sg",
        "com.hk", "co.kr", "com.tw", "com.tr", "com.ar", "co.il", "com.pl", "com.ua", "com.cn",
        "co.id", "com.my", "com.ph", "com.vn", "com.co", "com.pe", "com.ng", "co.ke",
    ];
    let labels: Vec<&str> = fqdn
        .trim()
        .trim_end_matches('.')
        .split('.')
        .filter(|l| !l.is_empty())
        .collect();
    let zone_labels = if labels.len() >= 2 {
        let suffix = format!(
            "{}.{}",
            labels[labels.len() - 2].to_ascii_lowercase(),
            labels[labels.len() - 1].to_ascii_lowercase()
        );
        if TWO_LABEL_SUFFIXES.contains(&suffix.as_str()) {
            3
        } else {
            2
        }
    } else {
        2
    };
    if labels.len() <= zone_labels {
        "@".to_string()
    } else {
        labels[..labels.len() - zone_labels].join(".")
    }
}

/// After a restart, see whether a change we asked the helper for has happened,
/// and move the state on. Pure: easy to test.
pub fn reconcile(st: &mut MoveState, cur: &Current, now: i64) {
    let Some(name) = st.name.clone() else { return };
    match st.step {
        Step::ServeRequested if cur.serves(&name) => {
            st.step = Step::Serving;
            st.request_id = None;
            st.last_problem = None;
        }
        Step::MainRequested if cur.main.as_deref() == Some(name.as_str()) => {
            st.step = Step::Main;
            st.switched_at = Some(now);
            st.failures = 0;
            st.last_problem = None;
            st.request_id = None;
            st.told.clear();
        }
        Step::RetireRequested
            if cur.backups.is_empty() && cur.main.as_deref() == Some(name.as_str()) =>
        {
            st.step = Step::Retired;
            st.request_id = None;
            st.last_problem = None;
        }
        Step::BackRequested if cur.main.as_deref() != Some(name.as_str()) => {
            st.step = Step::Serving;
            st.switched_at = None;
            st.request_id = None;
            st.last_problem = None;
        }
        _ => {}
    }
}

/// If the host address helper reported failure (`Some(false)`) for the active
/// `request_id`, unwind the pending `*Requested` step back to its prior stable
/// step and record a plain-English `last_problem` so the move never deadlocks.
pub fn reconcile_helper(st: &mut MoveState, helper_ok: Option<bool>) {
    if helper_ok != Some(false) {
        return;
    }
    let prior = match st.step {
        Step::ServeRequested => Step::Checked,
        Step::MainRequested => Step::Serving,
        Step::RetireRequested => Step::Main,
        Step::BackRequested => Step::Main,
        _ => return,
    };
    st.step = prior;
    st.request_id = None;
    st.last_problem = Some(
        "The server could not apply that address change. Nothing was changed; please try again or check the server logs."
            .into(),
    );
}

/// What the watch should do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchAction {
    Nothing,
    /// Check the main name now.
    Check,
    /// Tell the owner the backup will be given up in a few days.
    WarnRetire,
    /// Give up the backup.
    Retire,
}

/// Decide the watch's next action. Pure: easy to test.
pub fn next_watch_action(st: &MoveState, shop_host: Option<&str>, now: i64) -> WatchAction {
    if st.step != Step::Main {
        return WatchAction::Nothing;
    }
    let Some(switched) = st.switched_at else {
        return WatchAction::Nothing;
    };
    let due_check = st.last_check_at.is_none_or(|t| now - t >= WATCH_EVERY_SECS);
    let base_retire_at = switched + RETIRE_DAYS * DAY;
    let effective_retire_at = st
        .keep_backup_until
        .map(|k| k.max(base_retire_at))
        .unwrap_or(base_retire_at);
    let all_good = st.failures == 0 && st.last_ok_at.is_some();
    let shop_moved = match (shop_host, st.name.as_deref()) {
        (Some(h), Some(n)) => h == n,
        (None, _) => true, // no shop connected: nothing calls the old name
        _ => false,
    };
    if all_good && shop_moved && now >= effective_retire_at && !due_check {
        return WatchAction::Retire;
    }
    if all_good
        && shop_moved
        && now >= effective_retire_at - RETIRE_WARN_DAYS * DAY
        && !st.told.iter().any(|t| t == "own_address_backup_soon")
        && !due_check
    {
        return WatchAction::WarnRetire;
    }
    if due_check {
        return WatchAction::Check;
    }
    WatchAction::Nothing
}

/// Record one watch check's outcome.
pub fn record_check(st: &mut MoveState, ok: bool, problem: Option<String>, now: i64) {
    st.last_check_at = Some(now);
    if ok {
        st.last_ok_at = Some(now);
    } else {
        st.failures = st.failures.saturating_add(1);
        st.last_problem = problem;
    }
}

/// The days left in the watch, and until the backup is given up (for Home).
pub fn days_left(st: &MoveState, now: i64) -> Option<(i64, i64)> {
    let s = st.switched_at?;
    let watch = (s + WATCH_DAYS * DAY - now).max(0).div_euclid(DAY);
    let retire_at = st
        .keep_backup_until
        .map(|k| k.max(s + RETIRE_DAYS * DAY))
        .unwrap_or(s + RETIRE_DAYS * DAY);
    Some((watch, (retire_at - now).max(0).div_euclid(DAY)))
}

/// Remember which host name the shop calls with its key (for "the shop has
/// moved"). Writes only when it changes.
pub fn note_shop_host(conn: &Connection, host: &str) -> Result<(), AppError> {
    let h = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    if h.is_empty() || h.len() > 253 {
        return Ok(());
    }
    if settings::get(conn, SHOP_HOST_KEY)?.as_deref() != Some(h.as_str()) {
        settings::set(conn, SHOP_HOST_KEY, &h)?;
    }
    Ok(())
}

// ---- The watch --------------------------------------------------------------

/// Atomically re-check fresh DB state under the SQLite connection lock before
/// telling the host helper to retire the backup address. Returns `Ok(true)` if
/// retirement was dispatched and saved, or `Ok(false)` if a concurrent
/// `keep_backup` postponement or step change made retirement no longer due.
fn try_retire_if_still_due(
    conn: &Connection,
    expected_step: Step,
    now: i64,
    dir: &Path,
) -> Result<bool, AppError> {
    if !helper_installed_in(dir) {
        return Ok(false);
    }
    let mut latest = load(conn)?;
    if latest.step != expected_step {
        return Ok(false);
    }
    let shop_now = settings::get(conn, SHOP_HOST_KEY)?;
    if next_watch_action(&latest, shop_now.as_deref(), now) != WatchAction::Retire {
        return Ok(false);
    }
    let Some(name) = latest.name.clone() else {
        return Ok(false);
    };
    let id = request_serve_in(
        dir,
        &Serve {
            main: name,
            others: vec![],
        },
    )?;
    latest.step = Step::RetireRequested;
    latest.request_id = Some(id);
    save(conn, &latest)?;
    crate::alerts::queue_notice(conn, "own_address_backup_retired")?;
    Ok(true)
}

/// One watch round: confirm requested changes, check the main name, warn, and
/// give up the backup when it is time. Runs every few minutes; does real work
/// only when [`next_watch_action`] says so.
pub async fn watch_once(db: &crate::db::Db, cur: &Current) -> Result<(), AppError> {
    let now = now_unix();
    let cur2 = cur.clone();
    let expected_ip = cur
        .main
        .iter()
        .chain(cur.backups.iter())
        .find_map(|h| sslip_ip(h));
    let (loaded_step, mut st, shop) = db
        .call(move |c| {
            let mut st = load(c)?;
            let loaded = st.step;
            reconcile(&mut st, &cur2, now);
            let helper_ok = st.request_id.as_deref().and_then(helper_result);
            reconcile_helper(&mut st, helper_ok);
            Ok((loaded, st, settings::get(c, SHOP_HOST_KEY)?))
        })
        .await?;
    let expected_step = loaded_step;
    let mut newly_told: Vec<String> = Vec::new();
    match next_watch_action(&st, shop.as_deref(), now) {
        WatchAction::Nothing => {}
        WatchAction::Check => {
            let name = st.name.clone().unwrap_or_default();
            let token = new_token(&mut st, now);
            let proof = st.token_proof.clone().unwrap_or_else(|| token.clone());
            let token_expires = st.token_expires;
            let token_save = token.clone();
            let proof_save = proof.clone();
            db.call(move |c| {
                let mut latest = load(c)?;
                if latest.step == expected_step {
                    latest.token = Some(token_save);
                    latest.token_proof = Some(proof_save);
                    latest.token_expires = token_expires;
                    save(c, &latest)?;
                }
                Ok(())
            })
            .await?;
            let ok = https_reaches_this_server(&name, &token, &proof, expected_ip).await;
            let problem = (!ok).then(|| {
                format!("https://{name} did not answer as this server with a valid certificate")
            });
            record_check(&mut st, ok, problem, now_unix());
            if !ok && !st.told.iter().any(|t| t == "own_address_problem") {
                newly_told.push("own_address_problem".into());
                db.call(|c| crate::alerts::queue_notice(c, "own_address_problem"))
                    .await?;
            }
        }
        WatchAction::WarnRetire => {
            newly_told.push("own_address_backup_soon".into());
            db.call(|c| crate::alerts::queue_notice(c, "own_address_backup_soon"))
                .await?;
        }
        WatchAction::Retire => {
            let retire_now = now_unix();
            let dir = updates_dir();
            let _ = db
                .call(move |c| try_retire_if_still_due(c, expected_step, retire_now, &dir))
                .await?;
            return Ok(());
        }
    }
    db.call(move |c| {
        // Only save when nobody changed the move meanwhile (the owner may have
        // pressed Go back while this round was checking). Merge into freshly
        // loaded state so a concurrent `keep_backup` update is never clobbered.
        let mut latest = load(c)?;
        if latest.step == expected_step {
            let keep_until = latest.keep_backup_until.max(st.keep_backup_until);
            let backup_postponed = latest.keep_backup_until != st.keep_backup_until
                && !latest.told.iter().any(|t| t == "own_address_backup_soon");
            let existing_told = latest.told;
            latest = st;
            latest.keep_backup_until = keep_until;
            latest.told = existing_told;
            for tag in newly_told {
                if backup_postponed && tag == "own_address_backup_soon" {
                    continue;
                }
                if !latest.told.iter().any(|t| t == &tag) {
                    latest.told.push(tag);
                }
            }
            save(c, &latest)?;
        }
        Ok(())
    })
    .await
}

/// The watch loop, started with the server.
pub async fn run(db: crate::db::Db, cur: Current) {
    loop {
        let enabled = db.call(|c| is_enabled(c)).await.unwrap_or(false);
        if enabled {
            if let Err(e) = watch_once(&db, &cur).await {
                tracing::warn!(error = %e, "own-domain watch round failed");
            }
        }
        tokio::time::sleep(Duration::from_secs(600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_domain_names_are_accepted() {
        assert_eq!(
            clean_name(" HTTPS://Pay.MyShop.com/ ").unwrap(),
            "pay.myshop.com"
        );
        assert_eq!(clean_name("pay.myshop.com.").unwrap(), "pay.myshop.com");
        for bad in [
            "",
            "nodot",
            "203.0.113.7",
            "pay..myshop.com",
            "-pay.myshop.com",
            "pay-.myshop.com",
            "pay.myshop.com;rm -rf",
            "pay myshop.com",
            "pay.myshop.123",
            "pay.my_shop.com",
            "203-0-113-7.sslip.io",
            "x.nip.io",
        ] {
            assert!(clean_name(bad).is_err(), "{bad:?} accepted");
        }
        assert!(
            clean_name(&format!("{}.com", "a".repeat(64))).is_err(),
            "label too long"
        );
    }

    #[test]
    fn sslip_names_give_their_ip() {
        assert_eq!(
            sslip_ip("203-0-113-7.sslip.io"),
            Some("203.0.113.7".parse().unwrap())
        );
        assert_eq!(sslip_ip("pay.myshop.com"), None);
        assert_eq!(sslip_ip("nonsense.sslip.io"), None);
        assert_eq!(
            host_of("https://Pay.Example.com:443/x"),
            Some("pay.example.com".into())
        );
    }

    #[test]
    fn cloudflare_proxy_addresses_are_recognised() {
        for ip in [
            "104.16.1.1",
            "172.67.200.9",
            "162.159.1.1",
            "2606:4700::6810:1",
        ] {
            assert!(is_cloudflare_proxy(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["203.0.113.7", "8.8.8.8", "104.32.0.1", "2001:db8::1"] {
            assert!(!is_cloudflare_proxy(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn a_failed_check_is_explained() {
        let here: IpAddr = "203.0.113.7".parse().unwrap();
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(classify(&[], Some(here)), Finding::NotThereYet);
        assert_eq!(
            classify(&[ip("104.16.1.1")], Some(here)),
            Finding::CloudflareProxy
        );
        assert_eq!(
            classify(&[ip("198.51.100.4")], Some(here)),
            Finding::Elsewhere {
                found: vec!["198.51.100.4".into()]
            }
        );
        assert_eq!(
            classify(&[here, ip("2001:db8::1")], Some(here)),
            Finding::Ipv6Elsewhere {
                found: vec!["2001:db8::1".into()]
            }
        );
        assert_eq!(classify(&[here], Some(here)), Finding::NoAnswer);
        assert_eq!(
            classify(&[ip("198.51.100.4")], None),
            Finding::NoAnswer,
            "without an expected IP we cannot say more"
        );
        assert_eq!(
            classify(&[ip("169.254.169.254"), ip("10.0.0.1")], Some(here)),
            Finding::Elsewhere {
                found: vec!["a private network address".into()]
            }
        );
        assert_eq!(
            classify(&[ip("127.0.0.1")], None),
            Finding::Elsewhere {
                found: vec!["a private network address".into()]
            }
        );
        assert_eq!(
            classify(&[here, ip("::1")], Some(here)),
            Finding::Ipv6Elsewhere {
                found: vec!["a private network address".into()]
            }
        );
    }

    #[test]
    fn the_token_is_single_purpose_and_expires() {
        let mut st = MoveState::default();
        let t = new_token(&mut st, 1000);
        assert!(token_matches(&st, &t, 1000));
        assert!(token_matches(&st, &t, 1000 + TOKEN_SECS));
        assert!(!token_matches(&st, &t, 1001 + TOKEN_SECS), "expired");
        assert!(!token_matches(&st, "nope", 1000));
        assert!(
            !token_matches(&MoveState::default(), "", 1000),
            "no token, nothing matches"
        );
    }

    fn cur(main: &str, backups: &[&str]) -> Current {
        Current {
            main: Some(main.into()),
            backups: backups.iter().map(|b| b.to_string()).collect(),
        }
    }

    #[test]
    fn a_requested_change_is_confirmed_by_the_server_settings_after_restart() {
        let mut st = MoveState {
            step: Step::ServeRequested,
            name: Some("pay.myshop.com".into()),
            ..Default::default()
        };
        reconcile(&mut st, &cur("1-2-3-4.sslip.io", &[]), 10);
        assert_eq!(st.step, Step::ServeRequested, "not served yet");
        reconcile(&mut st, &cur("1-2-3-4.sslip.io", &["pay.myshop.com"]), 10);
        assert_eq!(st.step, Step::Serving);
        st.step = Step::MainRequested;
        reconcile(&mut st, &cur("pay.myshop.com", &["1-2-3-4.sslip.io"]), 20);
        assert_eq!((st.step, st.switched_at), (Step::Main, Some(20)));
        st.step = Step::BackRequested;
        reconcile(&mut st, &cur("1-2-3-4.sslip.io", &["pay.myshop.com"]), 30);
        assert_eq!((st.step, st.switched_at), (Step::Serving, None));
        st.step = Step::RetireRequested;
        reconcile(&mut st, &cur("pay.myshop.com", &[]), 40);
        assert_eq!(st.step, Step::Retired);
    }

    #[test]
    fn the_backup_is_given_up_only_after_30_good_days_with_the_shop_moved() {
        let name = "pay.myshop.com";
        let base = MoveState {
            step: Step::Main,
            name: Some(name.into()),
            switched_at: Some(0),
            last_check_at: Some(30 * DAY - 60),
            last_ok_at: Some(30 * DAY - 60),
            ..Default::default()
        };
        let at = |d: i64| d * DAY;
        assert_eq!(
            next_watch_action(&base, Some(name), at(30)),
            WatchAction::Retire
        );
        assert_eq!(
            next_watch_action(&base, None, at(30)),
            WatchAction::Retire,
            "no shop connected"
        );
        assert_eq!(
            next_watch_action(&base, Some("1-2-3-4.sslip.io"), at(30)),
            WatchAction::Nothing,
            "the shop still calls the backup: keep it"
        );
        let failed = MoveState {
            failures: 1,
            ..base.clone()
        };
        assert_eq!(
            next_watch_action(&failed, Some(name), at(30)),
            WatchAction::Nothing,
            "a failure keeps the backup"
        );
        let kept = MoveState {
            keep_backup_until: Some(at(31)),
            ..base.clone()
        };
        assert_eq!(
            next_watch_action(&kept, Some(name), at(30)),
            WatchAction::WarnRetire,
            "postponed within 3 days still sends the 3-day reminder when not yet warned"
        );
        let kept_warned = MoveState {
            told: vec!["own_address_backup_soon".into()],
            ..kept.clone()
        };
        assert_eq!(
            next_watch_action(&kept_warned, Some(name), at(30)),
            WatchAction::Nothing,
            "postponed and already warned"
        );
        let kept_far = MoveState {
            keep_backup_until: Some(at(35)),
            ..base.clone()
        };
        assert_eq!(
            next_watch_action(&kept_far, Some(name), at(30)),
            WatchAction::Nothing,
            "postponed more than 3 days ahead"
        );
        let early = MoveState {
            last_check_at: Some(at(27)),
            last_ok_at: Some(at(27)),
            ..base.clone()
        };
        assert_eq!(
            next_watch_action(&early, Some(name), at(27) + 60),
            WatchAction::WarnRetire,
            "3 days ahead"
        );
        let warned = MoveState {
            told: vec!["own_address_backup_soon".into()],
            ..early.clone()
        };
        assert_eq!(
            next_watch_action(&warned, Some(name), at(27) + 60),
            WatchAction::Nothing,
            "warned once"
        );
        let stale = MoveState {
            last_check_at: Some(at(29)),
            ..base.clone()
        };
        assert_eq!(
            next_watch_action(&stale, Some(name), at(30)),
            WatchAction::Check,
            "check first, then decide"
        );
        let idle = MoveState {
            step: Step::Serving,
            ..base.clone()
        };
        assert_eq!(
            next_watch_action(&idle, Some(name), at(30)),
            WatchAction::Nothing
        );
        assert_eq!(days_left(&base, at(3)), Some((11, 27)));
    }

    // ---- Boundaries and branches the mutation run found untested ------------------

    fn scratch_dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("ebp-own-domain-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(d.join("inbox")).unwrap();
        std::fs::create_dir_all(d.join("status")).unwrap();
        d
    }

    #[test]
    fn the_documented_times_are_what_the_code_uses() {
        // docs/OWN_DOMAIN.md: a check link works for 30 minutes; the watch checks four times a day.
        assert_eq!(TOKEN_SECS, 30 * 60);
        assert_eq!(TOKEN_SECS, 1_800);
        assert_eq!(WATCH_EVERY_SECS, 6 * 3_600);
        assert_eq!(WATCH_EVERY_SECS, 21_600);
    }

    #[test]
    fn name_length_and_label_count_limits_are_exact() {
        let name = |last: usize| {
            format!(
                "{}.{}.{}.{}",
                "a".repeat(63),
                "b".repeat(63),
                "c".repeat(63),
                "d".repeat(last)
            )
        };
        assert_eq!(name(61).len(), 253);
        assert!(clean_name(&name(61)).is_ok(), "253 characters is allowed");
        assert_eq!(name(62).len(), 254);
        assert!(clean_name(&name(62)).is_err(), "254 characters is too long");
        assert_eq!(clean_name("myshop.com").unwrap(), "myshop.com");
    }

    #[test]
    fn every_cloudflare_range_is_recognised_and_nothing_near_zero_is() {
        for ip in [
            "2400:cb00::1",
            "2606:4700::1",
            "2803:f800::1",
            "2405:b500::1",
            "2405:8100::1",
            "2a06:98c0::1",
            "2a06:98c7:ffff::1",
            "2c0f:f248::1",
        ] {
            assert!(is_cloudflare_proxy(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["::1", "::", "2a06:98c8::1", "2400:cb01::1", "0.0.0.1"] {
            assert!(!is_cloudflare_proxy(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn every_finding_explains_itself_in_plain_words() {
        assert!(Finding::Ready.words().starts_with("Ready"));
        assert!(Finding::NotThereYet.words().contains("not there yet"));
        assert!(Finding::CloudflareProxy.words().contains("orange cloud"));
        let elsewhere = Finding::Elsewhere {
            found: vec!["1.2.3.4".into(), "5.6.7.8".into()],
        };
        assert!(elsewhere.words().contains("1.2.3.4, 5.6.7.8"));
        let v6 = Finding::Ipv6Elsewhere {
            found: vec!["2001:db8::1".into()],
        };
        assert!(v6.words().contains("AAAA") && v6.words().contains("2001:db8::1"));
        assert!(Finding::NoAnswer.words().contains("ports 80 and 443"));
        assert!(Finding::NoCertificate.words().contains("padlock"));
    }

    #[test]
    fn a_name_with_only_an_ipv6_record_is_pointing_elsewhere() {
        let here: IpAddr = "203.0.113.7".parse().unwrap();
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(
            classify(&[v6], Some(here)),
            Finding::Elsewhere {
                found: vec!["2001:db8::1".into()]
            }
        );
    }

    #[tokio::test]
    async fn a_name_is_looked_up_with_the_servers_own_resolver() {
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(resolve("127.0.0.1").await, vec![ip]);
    }

    #[test]
    fn a_token_with_swapped_letters_does_not_match() {
        let st = MoveState {
            token: Some("ab".into()),
            token_expires: 100,
            ..Default::default()
        };
        assert!(token_matches(&st, "ab", 50));
        assert!(!token_matches(&st, "ba", 50), "same letters, wrong order");
        assert!(!token_matches(&st, "abc", 50), "wrong length");
    }

    /// A tiny local web server: each connection gets the next canned reply.
    fn canned_server(replies: impl FnOnce(u16) -> Vec<String>) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let replies = replies(port);
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(reply.as_bytes());
            }
        });
        port
    }

    fn http_reply(status: &str, extra: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn the_check_page_counts_only_when_it_answers_ok_with_the_token() {
        let ask = |port: u16| async move {
            token_answers("http", &format!("127.0.0.1:{port}"), "tok123").await
        };
        let ok = canned_server(|_| vec![http_reply("200 OK", "", "tok123")]);
        assert!(ask(ok).await, "the token comes back");
        let padded = canned_server(|_| vec![http_reply("200 OK", "", "  tok123\n")]);
        assert!(
            ask(padded).await,
            "spaces and a new line around it are fine"
        );
        let wrong = canned_server(|_| vec![http_reply("200 OK", "", "other")]);
        assert!(!ask(wrong).await, "a different answer is not this server");
        let missing = canned_server(|_| vec![http_reply("404 Not Found", "", "tok123")]);
        assert!(!ask(missing).await, "an error page never counts");
        let redirect = canned_server(|port| {
            vec![
                http_reply(
                    "302 Found",
                    &format!("Location: http://127.0.0.1:{port}/elsewhere\r\n"),
                    "",
                ),
                http_reply("200 OK", "", "tok123"),
            ]
        });
        assert!(
            !ask(redirect).await,
            "a redirect is not followed: only this very address counts"
        );
    }

    #[test]
    fn the_helper_is_found_by_its_status_file() {
        let dir = scratch_dir();
        assert!(!helper_installed_in(&dir));
        std::fs::write(dir.join("status").join("address-helper.json"), "{}").unwrap();
        assert!(helper_installed_in(&dir));
        assert!(!helper_installed_in(&dir.join("nowhere")));
    }

    #[test]
    fn a_request_for_the_helper_is_written_whole_and_checked_first() {
        let dir = scratch_dir();
        let id = request_serve_in(
            &dir,
            &Serve {
                main: "pay.myshop.com".into(),
                others: vec!["203-0-113-7.sslip.io".into()],
            },
        )
        .expect("a clean name next to the sslip.io backup is fine");
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("inbox").join("address-request.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(written["action"], "address");
        assert_eq!(written["main"], "pay.myshop.com");
        assert_eq!(written["others"][0], "203-0-113-7.sslip.io");
        assert_eq!(written["id"], id.as_str());
        let leftovers: Vec<_> = std::fs::read_dir(dir.join("inbox"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["address-request.json"], "no temporary file");

        let refused = |main: &str, others: &[&str]| {
            let dir = scratch_dir();
            let r = request_serve_in(
                &dir,
                &Serve {
                    main: main.into(),
                    others: others.iter().map(|o| o.to_string()).collect(),
                },
            );
            (
                r.is_err(),
                dir.join("inbox").join("address-request.json").exists(),
            )
        };
        assert_eq!(refused("not a name", &[]), (true, false));
        assert_eq!(
            refused("pay.myshop.com", &["nonsense.sslip.io"]),
            (true, false)
        );
        assert_eq!(refused("pay.myshop.com", &["x; rm -rf"]), (true, false));
    }

    #[test]
    fn the_helpers_answer_is_read_only_for_our_own_request() {
        let dir = scratch_dir();
        let status = dir.join("status").join("address-status.json");
        assert_eq!(helper_result_in(&dir, "abc"), None, "no answer file yet");
        std::fs::write(&status, r#"{"id":"abc","state":"done"}"#).unwrap();
        assert_eq!(helper_result_in(&dir, "abc"), Some(true));
        assert_eq!(
            helper_result_in(&dir, "other"),
            None,
            "someone else's answer"
        );
        std::fs::write(&status, r#"{"id":"abc","state":"failed"}"#).unwrap();
        assert_eq!(helper_result_in(&dir, "abc"), Some(false));
        std::fs::write(&status, r#"{"id":"abc","state":"running"}"#).unwrap();
        assert_eq!(helper_result_in(&dir, "abc"), None);
        std::fs::write(&status, "not json").unwrap();
        assert_eq!(helper_result_in(&dir, "abc"), None);
    }

    #[test]
    fn a_change_is_confirmed_only_by_the_matching_server_settings() {
        let state = |step| MoveState {
            step,
            name: Some("pay.myshop.com".into()),
            ..Default::default()
        };
        let after = |step, current: Current| {
            let mut st = state(step);
            reconcile(&mut st, &current, 10);
            st.step
        };
        // Making it the main address: not until the main address is the new name.
        assert_eq!(
            after(
                Step::MainRequested,
                cur("1-2-3-4.sslip.io", &["pay.myshop.com"])
            ),
            Step::MainRequested
        );
        // Giving up the backup: needs no backups left AND the new name as main.
        assert_eq!(
            after(
                Step::RetireRequested,
                cur("pay.myshop.com", &["1-2-3-4.sslip.io"])
            ),
            Step::RetireRequested,
            "a backup is still served"
        );
        assert_eq!(
            after(Step::RetireRequested, cur("1-2-3-4.sslip.io", &[])),
            Step::RetireRequested,
            "no backups, but the new name is not the main one"
        );
        // Going back: not until the new name stops being the main address.
        assert_eq!(
            after(
                Step::BackRequested,
                cur("pay.myshop.com", &["1-2-3-4.sslip.io"])
            ),
            Step::BackRequested
        );
    }

    #[test]
    fn the_keep_the_backup_deadline_is_exclusive_and_the_countdown_follows_it() {
        let name = "pay.myshop.com";
        let at = |d: i64| d * DAY;
        let base = MoveState {
            step: Step::Main,
            name: Some(name.into()),
            switched_at: Some(0),
            last_check_at: Some(at(30) - 60),
            last_ok_at: Some(at(30) - 60),
            ..Default::default()
        };
        let until = MoveState {
            keep_backup_until: Some(at(30)),
            told: vec!["own_address_backup_soon".into()],
            ..base.clone()
        };
        assert_eq!(
            next_watch_action(&until, Some(name), at(30)),
            WatchAction::Retire,
            "at the very end of the postponement it is no longer kept"
        );
        assert_eq!(
            next_watch_action(&until, Some(name), at(30) - 1),
            WatchAction::Nothing
        );
        // Days left until the backup goes: the later of the 30 days and the postponement.
        let later = MoveState {
            keep_backup_until: Some(at(40)),
            ..base.clone()
        };
        assert_eq!(days_left(&later, at(3)), Some((11, 37)));
        let sooner = MoveState {
            keep_backup_until: Some(at(10)),
            ..base.clone()
        };
        assert_eq!(days_left(&sooner, at(3)), Some((11, 27)));
        assert_eq!(days_left(&base, at(20)), Some((0, 10)), "never below zero");
        assert_eq!(days_left(&MoveState::default(), 5), None);
    }

    async fn stored_shop_host(db: &crate::db::Db) -> Option<String> {
        db.call(|c| settings::get(c, SHOP_HOST_KEY)).await.unwrap()
    }

    #[tokio::test]
    async fn the_shop_host_is_remembered_only_when_it_is_a_real_host() {
        let db = crate::db::Db::open(":memory:").unwrap();
        db.call(|c| note_shop_host(c, "")).await.unwrap();
        db.call(|c| note_shop_host(c, ":443")).await.unwrap();
        assert_eq!(stored_shop_host(&db).await, None, "no host, nothing saved");
        db.call(|c| note_shop_host(c, "Pay.Shop.com:443"))
            .await
            .unwrap();
        assert_eq!(stored_shop_host(&db).await.as_deref(), Some("pay.shop.com"));
        let too_long = "a".repeat(254);
        db.call(move |c| note_shop_host(c, &too_long))
            .await
            .unwrap();
        assert_eq!(
            stored_shop_host(&db).await.as_deref(),
            Some("pay.shop.com"),
            "254 characters cannot be a host"
        );
        let longest = "a".repeat(253);
        let expect = longest.clone();
        db.call(move |c| note_shop_host(c, &longest)).await.unwrap();
        assert_eq!(stored_shop_host(&db).await, Some(expect));
    }

    #[tokio::test]
    async fn a_failed_watch_check_is_recorded_and_the_owner_is_told_only_once() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let now = now_unix();
        // Nothing listens on this address, so the check fails at once.
        let name = "127.0.0.1:1";
        let st = MoveState {
            step: Step::Main,
            name: Some(name.into()),
            switched_at: Some(now - DAY),
            ..Default::default()
        };
        db.call(move |c| save(c, &st)).await.unwrap();
        let cur = Current {
            main: Some(name.into()),
            backups: vec![],
        };
        let notices = |db: crate::db::Db| async move {
            db.call(|c| settings::get(c, "alert_notices"))
                .await
                .unwrap()
                .unwrap_or_default()
        };

        watch_once(&db, &cur).await.unwrap();
        let st = db.call(|c| load(c)).await.unwrap();
        assert_eq!(st.failures, 1, "the failed check was saved");
        assert!(st.last_check_at.is_some());
        assert_eq!(st.last_ok_at, None);
        assert!(
            st.last_problem
                .as_deref()
                .unwrap_or("")
                .contains("did not answer"),
            "the reason is written down: {:?}",
            st.last_problem
        );
        assert_eq!(st.told, vec!["own_address_problem"]);
        assert_eq!(notices(db.clone()).await, "own_address_problem");

        // Later, the next check is due and fails again: counted, but not announced again.
        let mut again = st.clone();
        again.last_check_at = Some(now - WATCH_EVERY_SECS - 10);
        db.call(move |c| save(c, &again)).await.unwrap();
        db.call(|c| settings::set(c, "alert_notices", ""))
            .await
            .unwrap();
        watch_once(&db, &cur).await.unwrap();
        let st = db.call(|c| load(c)).await.unwrap();
        assert_eq!(st.failures, 2);
        assert_eq!(st.told, vec!["own_address_problem"], "told once");
        assert_eq!(notices(db.clone()).await, "", "no second phone notice");
    }

    #[test]
    fn reconcile_helper_unwinds_every_pending_step_on_failure() {
        for (pending, expected) in [
            (Step::ServeRequested, Step::Checked),
            (Step::MainRequested, Step::Serving),
            (Step::RetireRequested, Step::Main),
            (Step::BackRequested, Step::Main),
        ] {
            let mut st = MoveState {
                step: pending,
                name: Some("pay.myshop.com".into()),
                request_id: Some("0123456789abcdef".into()),
                ..Default::default()
            };
            // Still in flight or succeeded: untouched.
            reconcile_helper(&mut st, None);
            assert_eq!(st.step, pending);
            reconcile_helper(&mut st, Some(true));
            assert_eq!(st.step, pending);

            // Failed helper result unwinds the pending step and sets a plain-English message.
            reconcile_helper(&mut st, Some(false));
            assert_eq!(
                st.step, expected,
                "{pending:?} should unwind to {expected:?}"
            );
            assert_eq!(st.request_id, None);
            assert!(st.last_problem.is_some());
        }

        // Stable steps are unaffected even if Some(false) is passed.
        let mut stable = MoveState {
            step: Step::Main,
            name: Some("pay.myshop.com".into()),
            ..Default::default()
        };
        reconcile_helper(&mut stable, Some(false));
        assert_eq!(stable.step, Step::Main);
        assert_eq!(stable.last_problem, None);
    }

    #[test]
    fn dns_record_name_handles_apex_subdomains_and_two_label_suffixes() {
        assert_eq!(dns_record_name("pay.myshop.com"), "pay");
        assert_eq!(dns_record_name("myshop.com"), "@");
        assert_eq!(dns_record_name("pay.eu.myshop.com"), "pay.eu");
        assert_eq!(dns_record_name("myshop.co.uk"), "@");
        assert_eq!(dns_record_name("pay.myshop.co.uk"), "pay");
        assert_eq!(dns_record_name("eu.pay.myshop.co.uk"), "eu.pay");
        assert_eq!(dns_record_name("myshop.com.au."), "@");
    }

    #[test]
    fn fuzz_own_domain_clean_name_and_helpers() {
        use crate::fuzz::{cases, Rng};

        let seeds: &[&[u8]] = &[
            b"pay.myshop.com",
            b"https://Pay.MyShop.COM/path?a=1",
            b"myshop.co.uk.",
            b"203-0-113-7.sslip.io",
            b"1.2.3.4.nip.io",
            b"-bad.example.com",
            b"bad-.example.com",
            b"a..b.com",
            b"localhost",
            b"127.0.0.1",
            b"pay.myshop.com:443",
            b"pay.myshop.com\nEBP_MODE=test",
        ];

        for case in 0..cases(600) {
            let mut rng = Rng::for_case(0x0D0A_A11E, case);
            let raw = if rng.below(2) == 0 {
                let seed = seeds[rng.below(seeds.len() as u64) as usize];
                rng.mutate(seed)
            } else {
                rng.bytes(120)
            };
            let s = String::from_utf8_lossy(&raw);

            // Helper functions must never panic on arbitrary input.
            let _ = host_of(&s);
            let _ = sslip_ip(&s);
            let _ = dns_record_name(&s);

            if let Ok(domain) = clean_name(&s) {
                assert!(
                    !domain.is_empty() && domain.len() <= 253,
                    "case {case}: bad domain len: {domain}"
                );
                assert!(
                    !is_free_ip_name(&domain),
                    "case {case}: free IP name accepted: {domain}"
                );
                let labels: Vec<&str> = domain.split('.').collect();
                assert!(
                    labels.len() >= 2,
                    "case {case}: fewer than 2 labels: {domain}"
                );
                for label in &labels {
                    assert!(
                        !label.is_empty()
                            && label.len() <= 63
                            && !label.starts_with('-')
                            && !label.ends_with('-')
                            && label
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                        "case {case}: invalid label {label:?} in {domain}"
                    );
                }
                assert!(
                    labels
                        .last()
                        .unwrap()
                        .starts_with(|c: char| c.is_ascii_lowercase()),
                    "case {case}: TLD must start with ascii letter: {domain}"
                );
                // Idempotent: cleaning a cleaned domain returns the exact same domain.
                assert_eq!(
                    clean_name(&domain).unwrap(),
                    domain,
                    "case {case}: clean_name not idempotent on {domain}"
                );
            }
        }
    }

    #[tokio::test]
    async fn token_answers_enforces_byte_caps_and_public_resolver_and_precheck_classifies_private_ip(
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let token = path.strip_prefix("/.well-known/ebp-check/").unwrap_or("");
                    let padded = |total: usize| {
                        format!("{token}{}", " ".repeat(total.saturating_sub(token.len())))
                    };
                    let resp = match token {
                        "cl256" => {
                            let body = padded(MAX_TOKEN_BODY_BYTES);
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        "cl257" => {
                            let body = padded(MAX_TOKEN_BODY_BYTES + 1);
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        "cl258" => {
                            let body = padded(MAX_TOKEN_BODY_BYTES + 2);
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        "ch256" => {
                            let body = padded(MAX_TOKEN_BODY_BYTES);
                            format!(
                                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                                body.len()
                            )
                        }
                        "ch257" => {
                            let body = padded(MAX_TOKEN_BODY_BYTES + 1);
                            format!(
                                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                                body.len()
                            )
                        }
                        "ch258" => {
                            let body = padded(MAX_TOKEN_BODY_BYTES + 2);
                            format!(
                                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                                body.len()
                            )
                        }
                        other => format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{other}",
                            other.len()
                        ),
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let host = addr.to_string();
        // Exact Content-Length cap: 256 passes, 257 and 258 fail.
        assert!(token_answers("http", &host, "cl256").await);
        assert!(!token_answers("http", &host, "cl257").await);
        assert!(!token_answers("http", &host, "cl258").await);

        // Exact streaming chunk cap (no Content-Length): 256 passes, 257 and 258 fail.
        assert!(token_answers("http", &host, "ch256").await);
        assert!(!token_answers("http", &host, "ch257").await);
        assert!(!token_answers("http", &host, "ch258").await);

        // Domain hostnames (even `localhost:<port>`) always use PublicOnlyResolver and must fail.
        let localhost_host = format!("localhost:{}", addr.port());
        assert!(!token_answers("http", &localhost_host, "cl256").await);

        // precheck classifies a resolved private IP that differs from expected as Elsewhere.
        let expected = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 7));
        let finding = precheck("127.0.0.1", "cl256", Some(expected)).await;
        assert_eq!(
            finding,
            Finding::Elsewhere {
                found: vec!["a private network address".to_string()]
            }
        );

        // Reflection oracle (echoing URL token instead of separate secret proof)
        // must never pass token_answers_with_proof or precheck_with_proof.
        assert!(
            !token_answers_with_proof("http", &host, "cl256", "different_secret_proof").await,
            "echoing the URL token must fail non-echo proof verification"
        );
        // dns_precheck must reject public Elsewhere IPs (no fallback to Ready).
        let other_pub = IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 99));
        assert_eq!(
            dns_precheck(&[other_pub], Some(expected)),
            Some(Finding::Elsewhere {
                found: vec!["198.51.100.99".to_string()]
            })
        );
        // dns_precheck must fail closed when expected IP is unknown (None).
        assert_eq!(dns_precheck(&[other_pub], None), Some(Finding::NoAnswer));
        assert_ne!(
            precheck_with_proof("127.0.0.1", "cl256", "cl256", None).await,
            Finding::Ready,
            "unknown expected server IP must never report Ready"
        );
        assert!(
            !https_reaches_this_server("127.0.0.1", "cl256", "cl256", None).await,
            "unknown expected server IP must fail closed on HTTPS reachability check"
        );
    }

    #[tokio::test]
    async fn pinned_probe_connects_only_to_validated_ip_without_second_dns_lookup() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_host = format!("rebind-test.invalid:{}", addr.port());
        let expected_host_srv = expected_host.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let want_host = expected_host_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let host_ok = req.lines().any(|l| {
                        l.to_ascii_lowercase()
                            .starts_with(&format!("host: {}", want_host.to_ascii_lowercase()))
                    });
                    let resp = if host_ok {
                        "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nsecret-proof"
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        // `rebind-test.invalid` does not resolve in DNS at all; pinning to 127.0.0.1
        // proves reqwest connects directly to the validated IP with the original Host header
        // and performs zero second DNS lookup.
        let pinned_loopback = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        assert!(
            token_answers_with_proof_pinned(
                "http",
                &expected_host,
                "tok999",
                "secret-proof",
                Some(pinned_loopback),
            )
            .await
        );
        // Without IP pinning, the unresolvable name fails.
        assert!(
            !token_answers_with_proof_pinned(
                "http",
                &expected_host,
                "tok999",
                "secret-proof",
                None,
            )
            .await
        );
    }

    #[tokio::test]
    async fn watch_once_persists_main_requested_to_main_transition_and_first_check() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let name = "127.0.0.1:1";
        let st = MoveState {
            step: Step::MainRequested,
            name: Some(name.into()),
            backup: Some("203-0-113-7.sslip.io".into()),
            request_id: Some("req-main-1".into()),
            ..Default::default()
        };
        db.call(move |c| save(c, &st)).await.unwrap();
        // Server restarted with the new name now active as main.
        let cur = Current {
            main: Some(name.into()),
            backups: vec!["203-0-113-7.sslip.io".into()],
        };
        watch_once(&db, &cur).await.unwrap();
        let after = db.call(|c| load(c)).await.unwrap();
        assert_eq!(
            after.step,
            Step::Main,
            "watch_once must persist MainRequested -> Main transition"
        );
        assert!(after.switched_at.is_some(), "switched_at must be saved");
        assert_eq!(after.request_id, None, "request_id must be cleared");
        assert!(after.last_check_at.is_some(), "first check must be saved");
        assert_eq!(after.failures, 1);
    }

    #[tokio::test]
    async fn retire_rechecks_keep_backup_until_atomically_before_dispatching_helper_request() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let dir = std::env::temp_dir().join(format!(
            "ebp-own-domain-retire-{}",
            crate::util::random_hex(8)
        ));
        std::fs::create_dir_all(dir.join("inbox")).unwrap();
        std::fs::create_dir_all(dir.join("status")).unwrap();
        std::fs::write(dir.join("status/address-helper.json"), "{}").unwrap();

        let now = now_unix();
        let due_state = MoveState {
            step: Step::Main,
            name: Some("pay.myshop.com".into()),
            backup: Some("203-0-113-7.sslip.io".into()),
            switched_at: Some(now - (RETIRE_DAYS + 2) * DAY),
            last_check_at: Some(now - 60),
            last_ok_at: Some(now - 60),
            failures: 0,
            // Simulate a concurrent keep_backup extension written right before Retire runs.
            keep_backup_until: Some(now + 14 * DAY),
            ..Default::default()
        };
        db.call(move |c| save(c, &due_state)).await.unwrap();

        let d1 = dir.clone();
        let retired = db
            .call(move |c| try_retire_if_still_due(c, Step::Main, now, &d1))
            .await
            .unwrap();
        assert!(
            !retired,
            "concurrent keep_backup extension must stop WatchAction::Retire before request_serve"
        );
        assert!(
            !dir.join("inbox/address-request.json").exists(),
            "helper request must not be written when backup was postponed"
        );
        let st = db.call(|c| load(c)).await.unwrap();
        assert_eq!(st.step, Step::Main);
        let notices = db
            .call(|c| settings::get(c, "alert_notices"))
            .await
            .unwrap()
            .unwrap_or_default();
        assert!(notices.is_empty(), "no retired notice when postponed");

        // Once the postponement has elapsed (or is unset), retirement proceeds atomically.
        db.call(move |c| {
            let mut s = load(c)?;
            s.keep_backup_until = None;
            save(c, &s)
        })
        .await
        .unwrap();
        let d2 = dir.clone();
        let retired_now = db
            .call(move |c| try_retire_if_still_due(c, Step::Main, now, &d2))
            .await
            .unwrap();
        assert!(retired_now);
        assert!(dir.join("inbox/address-request.json").exists());
        let st2 = db.call(|c| load(c)).await.unwrap();
        assert_eq!(st2.step, Step::RetireRequested);
        assert!(st2.request_id.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
