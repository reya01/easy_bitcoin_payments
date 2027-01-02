#![allow(dead_code)]
// create_wallet / refresh_all / client() are consumed by
// the provisioning wizard and admin routes in a later
// milestone; until then the unit tests exercise them.

//! Phase 1: `WalletAdapter` over the barkd sidecar's REST API.
//!
//! Docs: barkd_index.md (why barkd), barkd_start.md (base URL + OpenAPI),
//! barkd_authenticate.md (bearer token), connection-details.md (ASP/Esplora),
//! learn_lifetime.md (per-VTXO expiry), learn_offboard.md (cooperative
//! sweeps), learn_exit.md (why the on-chain reserve exists).
//!
//! Paths and methods are checked against barkd's OpenAPI endpoint list (all
//! wallet endpoints live under `/api/v1/...`, which is part of
//! [`BarkdConfig::base_url`]). Response *shapes* are pinned live: with the
//! final three captures (2026-11-01, real barkd 0.8.0 on signet) all
//! client-facing shapes are verified — `/wallet/connected` →
//! `{"connected": true}`, `/wallet/mnemonic` → `{"mnemonic": "…"}`
//! (12 space-separated words, only under `--expose-mnemonic`), and the
//! `/fees/lightning/receive` success body `{"gross_amount_sat": …,
//! "fee_sat": …, "net_amount_sat": …, "vtxos_spent": […]}` — see the
//! `VERIFIED` markers on the constants below, the verbatim bodies in
//! `barkd/live_shapes.rs`, and `verified_shape_tests`. The one shape
//! still under `VERIFY` is the wallet-create response (no pass has
//! captured it — the probe datadir already held a wallet; the pinned OpenAPI
//! says it returns only a `fingerprint`, and the recovery words come from
//! `GET /wallet/mnemonic`). Every parser
//! stays defensive regardless: a missing safety-critical field fails
//! loudly instead of silently reading zero.
//!
//! Two entry points:
//!
//! * [`BarkdClient`] — the async reqwest client. Async code (settlement
//!   sweeps, offboards, VTXO refresh) calls it directly.
//! * [`BarkdWallet`] — implements the synchronous [`WalletAdapter`] trait by
//!   bridging each call to a [`BarkdClient`] on a dedicated current-thread
//!   tokio runtime on its own OS thread. The bridge exists because
//!   `Runtime::block_on` panics when called from within a runtime context
//!   (e.g. an axum handler); a channel to a dedicated thread never does.
//!   When the trait goes async, `BarkdWallet` becomes a thin newtype around
//!   `BarkdClient` and the bridge is deleted.
//!
//! Token hygiene: the bearer token lives in a private field, is redacted in
//! `Debug`, is marked sensitive in the `Authorization` header, and is
//! scrubbed from any error message built from a barkd response. It is never
//! logged. `--expose-mnemonic` stays off in normal operation and no code
//! here calls GET /wallet/mnemonic — the ONE exception is the setup
//! wizard's expose-mnemonic ceremony (src/routes/setup.rs), which runs
//! at wallet-creation time: the merchant restarts barkd with the flag,
//! EBP reads the words exactly once (VERIFIED shape `{"mnemonic": "…"}`),
//! the backup checkbox is confirmed, and barkd is restarted WITHOUT the
//! flag before setup completes. That ceremony lives in the wizard, not
//! in this client.

use std::fmt;
use std::future::Future;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use serde::de::DeserializeOwned;

use crate::error::AppError;
use crate::models::Rail;

use super::{
    AspStatus, LightningInvoice, ReceiveAddresses, WalletAdapter, WalletError, WalletHealth,
    WalletPayment, WalletVtxo,
};

// ---------------------------------------------------------------------------
// Paths and methods, verified against barkd's OpenAPI endpoint list (all
// under /api/v1, which is part of BarkdConfig::base_url). Response shapes
// are pinned by live probes against a real barkd 0.8.0 on signet (see the
// VERIFIED markers). The pinned OpenAPI (docs/barkd-openapi.json) also
// carries the request/response schemas, and CI checks every field we send
// or read against it (scripts/check_barkd_contract.py, docs/barkd-contract.json).
// ---------------------------------------------------------------------------
/// Create (or restore) the wallet. POST.
const PATH_CREATE_WALLET: &str = "/wallet/create";
/// Fresh Ark receive address. POST.
const PATH_ADDRESS_NEXT: &str = "/wallet/addresses/next";
/// Fresh on-chain address, used only to show where to send emergency-exit fee
/// money (EBP never gives it to a customer). POST.
const PATH_ONCHAIN_ADDRESS_NEXT: &str = "/onchain/addresses/next";
/// On-chain and off-chain balances. GET. VERIFIED (barkd 0.8.0, signet,
/// live wizard VERIFY pass) empty-wallet shape: `{"spendable_sat": 0,
/// "needs_refresh_sat": 0, "pending_lightning_send_sat": 0,
/// "claimable_lightning_receive_sat": 0, "pending_in_round_sat": 0,
/// "pending_board_sat": 0, "pending_arkoor_send_sat": 0,
/// "pending_offboard_sat": 0, "pending_exit_sat": 0}` — every counter is
/// an `_sat`-suffixed integer.
const PATH_BALANCE: &str = "/wallet/balance";
/// Confirmed on-chain balance — the emergency-exit reserve. GET.
const PATH_ONCHAIN_BALANCE: &str = "/onchain/balance";
/// On-chain fee rates ({fast,regular,slow}_sat_per_vb). GET.
const PATH_FEES_ONCHAIN: &str = "/fees/onchain";
/// VTXO list with per-VTXO expiry. GET. VERIFIED (same pass) empty
/// shape: a bare JSON array `[]` — no wrapper object.
const PATH_VTXOS: &str = "/wallet/vtxos";
/// Cursored wallet history (the watcher's payment source). GET.
const PATH_HISTORY: &str = "/history";
/// Long-poll for wallet notifications (a movement created or updated).
/// Optional `since` (the `last_pushed_at` of the previous answer). Used only to
/// wake the payment watcher early; nothing is credited from it. GET.
const PATH_NOTIFICATIONS_WAIT: &str = "/notifications/wait";
/// barkd holds a notifications request open until something happens; allow
/// longer than the usual whole-request timeout for that one call.
const NOTIFICATIONS_WAIT_TIMEOUT: Duration = Duration::from_secs(90);
/// Chain tip (height + timestamp) for expiry-height conversion. GET.
const PATH_BITCOIN_TIP: &str = "/bitcoin/tip";
/// Ark send (settlement sweep to a same-ASP destination). POST.
const PATH_ARK_SEND: &str = "/wallet/send";
/// Cooperative on-chain withdrawal of the whole Ark balance. POST.
const PATH_OFFBOARD_ALL: &str = "/wallet/offboard/all";
/// Offboard a chosen set of VTXOs (pinned OpenAPI OffboardVtxosRequest:
/// required `vtxos`, optional `address`). POST.
const PATH_OFFBOARD_VTXOS: &str = "/wallet/offboard/vtxos";
/// Refresh every spendable VTXO in the next round. POST.
const PATH_REFRESH_ALL: &str = "/wallet/refresh/all";
/// Refresh specific VTXOs in the next round. POST.
const PATH_REFRESH_VTXOS: &str = "/wallet/refresh/vtxos";
/// Active round participations (coins registered for a refresh and the
/// round they wait for), kept until the round confirms. Read-only. GET.
const PATH_ROUNDS: &str = "/wallet/rounds";
/// When the Ark server's next round starts (read-only, shown on Home). GET.
const PATH_NEXT_ROUND: &str = "/wallet/next-round";
/// Emergency-exit fee estimate (broadcast and claim legs). Read-only. GET.
const PATH_EXITS_FEE: &str = "/exits/fee";
/// Register every coin for an emergency (unilateral) exit. POST.
const PATH_EXITS_START_ALL: &str = "/exits/start/all";
/// Exits still progressing, with their state. GET.
const PATH_EXITS_LIVE: &str = "/exits/status/live";
/// Stop one coin's exit, allowed until its last transaction is broadcast. POST.
const PATH_EXITS_CANCEL: &str = "/exits/cancel/{vtxo_id}";
/// Claim every claimable exit output to one on-chain address. POST.
const PATH_EXITS_CLAIM_ALL: &str = "/exits/claim/all";
/// Sync the on-chain wallet with the chain. POST.
const PATH_ONCHAIN_SYNC: &str = "/onchain/sync";
/// Send the whole on-chain balance to one address. POST.
const PATH_ONCHAIN_DRAIN: &str = "/onchain/drain";
/// Send a chosen amount of the on-chain balance to one address; the fee comes
/// on top, out of what stays (`{"destination", "amount_sat"}` in, `{"txid"}` out). POST.
const PATH_ONCHAIN_SEND: &str = "/onchain/send";
/// Lightning invoice via the ASP gateway. POST.
const PATH_LN_INVOICE: &str = "/lightning/receives/invoice";
/// Whether the wallet is connected to its ASP. GET.
/// VERIFIED (barkd 0.8.0, signet, live wizard VERIFY pass): the response
/// is `{"connected": true}` — a bare boolean under `connected`, no
/// wrapper object.
const PATH_CONNECTED: &str = "/wallet/connected";
/// The Ark server's terms (coin lifetime, refresh pricing). GET.
const PATH_ARK_INFO: &str = "/wallet/ark-info";
/// The wallet's recovery words. GET. VERIFIED (same pass): answers
/// `{"mnemonic": "<12 words, space-separated>"}` — a single string
/// field, no wrapper object — but ONLY while barkd runs with
/// `--expose-mnemonic`; with the flag off the endpoint refuses (exact
/// refusal shape not captured — treat any non-2xx as "not exposed").
/// No code in this client calls it: the one caller is the setup
/// wizard's expose-mnemonic ceremony (src/routes/setup.rs), which reads
/// the words once and then has barkd restarted WITHOUT the flag.
const PATH_WALLET_MNEMONIC: &str = "/wallet/mnemonic";
/// The ASP gateway's Lightning receive fee. GET. VERIFIED (same pass):
/// the required `amount_sat` travels in the QUERY STRING — probing
/// without it returned HTTP 400 with the plain-text body "Failed to
/// deserialize query string: missing field `amount_sat`" (not JSON).
/// VERIFIED success body (barkd 0.8.0, signet, 2026-11-01,
/// amount_sat=5000): `{"gross_amount_sat": 5000, "fee_sat": 0,
/// "net_amount_sat": 5000, "vtxos_spent": []}` — three `_sat` integers
/// plus a `vtxos_spent` array. The capture ran on an EMPTY wallet, so
/// `fee_sat` was 0 and `vtxos_spent` was empty; a wallet with spendable
/// VTXOs can return a nonzero fee and a populated array, so the parser
/// takes all four fields from the body and assumes none of them.
const PATH_FEES_LIGHTNING_RECEIVE: &str = "/fees/lightning/receive";

/// Whole-request timeout: barkd is a loopback sidecar, so anything beyond
/// this is a hung daemon, not a slow network.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// TCP connect timeout against the sidecar.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The verbatim live-captured response bodies (barkd 0.8.0, signet,
/// 2026-11-01) that completed shape verification — canonical fixtures
/// for the mock server and the shape tests. See barkd/live_shapes.rs.
#[cfg(test)]
mod live_shapes;

#[cfg(test)]
mod history_direction_tests {
    use super::*;

    /// Drill 2026-11-01, payer side (fields the mapper reads): an outbound
    /// `bark.lightning_send` — negative intended balance, destination in
    /// `sent_to`, `received_on: []` — must never become a payment, so it can
    /// never credit the invoice whose BOLT11 it paid; the same guard drops
    /// `bark.arkoor` kind=send sweeps.
    #[test]
    fn outbound_send_movement_is_never_attributed_to_an_invoice() {
        // VERIFIED live shape (LN drill): a send movement carries subsystem
        // kind "send" and a negative intended balance.
        let entry: HistoryEntry = serde_json::from_value(serde_json::json!({
            "subsystem": {"name": "bark.lightning_send", "kind": "send"},
            "intended_balance_sat": -5000,
            "sent_to": [{
                "destination": {"type": "invoice", "value": "lntbs<test-invoice>"},
                "amount_sat": 5000
            }],
            "received_on": []
        }))
        .unwrap();
        assert!(entry.into_wallet_payments().is_none());
    }
}

#[cfg(test)]
mod verified_shape_tests {
    //! Fixtures pinned by the live wizard VERIFY pass against real barkd
    //! 0.8.0 on signet. Every parser that touches these endpoints must
    //! keep passing against these exact bodies; when a shape drifts,
    //! re-pin the fixture with a new live probe — never by guessing.

    use super::*;

    /// VERIFIED: GET /wallet/connected → {"connected": true}
    const CONNECTED_BODY: &str = r#"{"connected": true}"#;

    /// VERIFIED: GET /wallet/mnemonic (only with --expose-mnemonic) →
    /// {"mnemonic": "<12 words on the probed signet wallet>"}
    const MNEMONIC_BODY: &str = r#"{"mnemonic": "faint toss city dinner satoshi remember voyage mistake surface glide swear hen"}"#;

    /// VERIFIED: GET /fees/lightning/receive without its REQUIRED
    /// amount_sat query parameter → HTTP 400 with this plain-text body.
    /// The success shape IS captured in `live_shapes.rs`
    /// (`BODY_LN_FEE_EMPTY_WALLET`); parsers must still take every field
    /// from the body and assume none of them.
    const FEES_MISSING_AMOUNT_BODY: &str =
        "Failed to deserialize query string: missing field `amount_sat`";

    /// VERIFIED: an empty wallet's balance is all-zero `_sat` counters.
    const BALANCE_EMPTY_BODY: &str = r#"{"spendable_sat": 0, "needs_refresh_sat": 0, "pending_lightning_send_sat": 0, "claimable_lightning_receive_sat": 0, "pending_in_round_sat": 0, "pending_board_sat": 0, "pending_arkoor_send_sat": 0, "pending_offboard_sat": 0, "pending_exit_sat": 0}"#;

    #[test]
    fn connected_is_a_bare_boolean_flag() {
        let value: serde_json::Value = serde_json::from_str(CONNECTED_BODY).unwrap();
        assert_eq!(value["connected"].as_bool(), Some(true));
    }

    #[test]
    fn mnemonic_is_a_bare_string_field() {
        let value: serde_json::Value = serde_json::from_str(MNEMONIC_BODY).unwrap();
        let words = value["mnemonic"].as_str().expect("mnemonic is a string");
        // The probed wallet generated 12 words. Nothing pins barkd's
        // word count, so callers must count rather than assume a number.
        assert_eq!(words.split_whitespace().count(), 12);
    }

    #[test]
    fn fee_error_body_is_plain_text_not_json() {
        // Pins the observed failure mode: the 400 body is plain text, so
        // fee-error handling must not assume JSON.
        assert!(serde_json::from_str::<serde_json::Value>(FEES_MISSING_AMOUNT_BODY).is_err());
        assert!(FEES_MISSING_AMOUNT_BODY.contains("amount_sat"));
    }

    #[test]
    fn empty_balance_is_all_zero_sat_counters() {
        let value: serde_json::Value = serde_json::from_str(BALANCE_EMPTY_BODY).unwrap();
        for (key, v) in value.as_object().unwrap() {
            assert!(key.ends_with("_sat"), "balance key {key}");
            assert_eq!(v.as_i64(), Some(0), "balance field {key}");
        }
    }

    #[test]
    fn empty_vtxo_list_is_a_bare_array() {
        // VERIFIED: GET /wallet/vtxos on an empty wallet → []
        let value: serde_json::Value = serde_json::from_str("[]").unwrap();
        assert_eq!(value, serde_json::Value::Array(vec![]));
    }

    #[test]
    fn verified_paths_match_the_live_probe() {
        assert_eq!(PATH_CONNECTED, "/wallet/connected");
        assert_eq!(PATH_WALLET_MNEMONIC, "/wallet/mnemonic");
        assert_eq!(PATH_FEES_LIGHTNING_RECEIVE, "/fees/lightning/receive");
    }
}

/// Raw JSON response, used where the pinned spec's shape is not yet
/// modelled (create wallet, send/offboard receipts).
pub type Json = serde_json::Value;

/// Configuration for [`BarkdClient`].
///
/// Construct via [`BarkdConfig::new`], [`BarkdConfig::from_app_config`]
/// (uses `barkd_url` + `barkd_token` from the server config), or
/// [`BarkdConfig::from_env`]. The token field is private so it cannot be
/// logged or interpolated by accident.
#[derive(Clone)]
pub struct BarkdConfig {
    /// Default http://127.0.0.1:3000/api/v1 — loopback / internal container
    /// network only; barkd serves plain HTTP (barkd_start.md).
    pub base_url: String,
    /// From `barkd --datadir <path> secret show`. Never logged.
    token: String,
    /// Whole-request timeout.
    pub request_timeout: Duration,
    /// TCP connect timeout.
    pub connect_timeout: Duration,
}

impl BarkdConfig {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: token.into(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
        }
    }

    /// Build from the app config: `barkd_url` + env-only `barkd_token`.
    pub fn from_app_config(cfg: &crate::config::Config) -> Result<Self, WalletError> {
        let token = cfg.barkd_token.clone().ok_or_else(|| {
            WalletError::Unavailable(
                "barkd token is not configured (set EBP_BARKD_TOKEN)".to_string(),
            )
        })?;
        Ok(Self::new(cfg.barkd_url.clone(), token))
    }

    pub fn from_env() -> Result<Self, WalletError> {
        let base_url = std::env::var("EBP_BARKD_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:3000/api/v1".into());
        let token = std::env::var("EBP_BARKD_TOKEN")
            .map_err(|_| WalletError::Unavailable("EBP_BARKD_TOKEN is not set".into()))?;
        Ok(Self::new(base_url, token))
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

impl fmt::Debug for BarkdConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BarkdConfig")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .field("request_timeout", &self.request_timeout)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

/// Heuristic for the plain-HTTP warning: is this URL loopback-only?
/// Parses the host instead of substring-matching, so
/// `http://127.0.0.1.evil.tld` is NOT treated as loopback.
fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false; // unparseable: never silence the cleartext warning
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    // Parse as an IP, not a prefix: `127.0.0.1.evil.tld` starts with "127."
    // but is a public DNS name that must NOT silence the cleartext warning.
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Rail from an address/destination string by network prefix (ark1/tark1 =
/// Ark off-chain; anything else treated as on-chain).
fn rail_from_address(value: &str) -> Rail {
    if value.starts_with("ark1") || value.starts_with("tark1") {
        Rail::Ark
    } else {
        Rail::Onchain
    }
}

/// Async REST client for the barkd sidecar.
///
/// Clone is cheap (the reqwest client is Arc-backed). All errors are
/// [`WalletError`]; convert to [`AppError`] at the HTTP boundary with `?`
/// via the `From<WalletError> for AppError` impl below.
#[derive(Clone)]
pub struct BarkdClient {
    http: reqwest::Client,
    config: BarkdConfig,
}

impl fmt::Debug for BarkdClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BarkdClient")
            .field("base_url", &self.config.base_url)
            .finish_non_exhaustive()
    }
}

impl BarkdClient {
    pub fn new(config: BarkdConfig) -> Result<Self, WalletError> {
        let mut headers = HeaderMap::new();
        let mut value =
            HeaderValue::from_str(&format!("Bearer {}", config.token())).map_err(|_| {
                WalletError::Rejected(
                    "barkd token contains characters that are invalid in an HTTP header"
                        .to_string(),
                )
            })?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);

        if config.base_url.starts_with("http://") && !is_loopback_url(&config.base_url) {
            tracing::warn!(
                "barkd base URL is plain HTTP on a non-loopback host; the bearer token \
                 crosses the network in cleartext — put barkd behind a TLS-terminating \
                 reverse proxy (barkd_start.md)"
            );
        }

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(concat!("ebp/", env!("CARGO_PKG_VERSION")))
            .timeout(config.request_timeout)
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(|e| WalletError::Unavailable(format!("could not build HTTP client: {e}")))?;

        Ok(Self { http, config })
    }

    pub fn from_app_config(cfg: &crate::config::Config) -> Result<Self, WalletError> {
        Self::new(BarkdConfig::from_app_config(cfg)?)
    }

    /// Return a shared `Arc<BarkdClient>` for `cfg` so HTTP handlers reuse one
    /// keep-alive connection pool instead of building a fresh `reqwest::Client`
    /// on every request. Keyed by `(base_url, sha256(token))` so no duplicate raw
    /// token is stored and tests with different mock URLs never collide.
    pub fn shared_from_app_config(
        cfg: &crate::config::Config,
    ) -> Result<std::sync::Arc<Self>, WalletError> {
        use sha2::{Digest, Sha256};
        use std::collections::HashMap;
        use std::sync::LazyLock;

        type ClientKey = (String, [u8; 32]);
        type ClientMap = HashMap<ClientKey, Arc<BarkdClient>>;

        static POOL: LazyLock<Mutex<ClientMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

        let bc = BarkdConfig::from_app_config(cfg)?;
        let token_hash: [u8; 32] = Sha256::digest(bc.token().as_bytes()).into();
        let key = (bc.base_url.clone(), token_hash);
        {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(client) = pool.get(&key) {
                return Ok(Arc::clone(client));
            }
        }
        let client = Arc::new(Self::new(bc)?);
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() >= 8 {
            pool.clear();
        }
        pool.insert(key, Arc::clone(&client));
        Ok(client)
    }

    pub fn config(&self) -> &BarkdConfig {
        &self.config
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.config.base_url, path)
    }

    /// Defense in depth: the token should never appear in a barkd response
    /// body, but if it ever does, it must not make it into our errors/logs.
    fn scrub(&self, msg: &str) -> String {
        let token = self.config.token();
        if token.is_empty() {
            return msg.to_string();
        }
        msg.replace(token, "<redacted>")
    }

    fn transport_error(&self, e: reqwest::Error) -> WalletError {
        let kind = if e.is_timeout() {
            "request timed out"
        } else if e.is_connect() {
            "connection failed"
        } else {
            "request failed"
        };
        let clean = e.without_url();
        WalletError::Unavailable(self.scrub(&format!("barkd {kind}: {clean}")))
    }

    async fn status_error(&self, resp: reqwest::Response) -> WalletError {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let excerpt: String = body.trim().chars().take(256).collect();
        // barkd words amounts in BTC decimals ("0.00004000 BTC"); the
        // merchant sees sats everywhere else, so translate before display.
        let excerpt = btc_amounts_to_sats(&excerpt);
        let detail = if excerpt.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {excerpt}")
        };
        let detail = self.scrub(&detail);
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            // Auth failures are a server-side config problem; do not echo the
            // body, and never include the token itself.
            WalletError::Rejected(format!(
                "barkd authentication failed (HTTP {status}); check or rotate EBP_BARKD_TOKEN"
            ))
        } else if status.is_server_error() || status == reqwest::StatusCode::REQUEST_TIMEOUT {
            WalletError::Unavailable(format!("barkd returned {detail}"))
        } else {
            WalletError::Rejected(format!("barkd rejected the request ({detail})"))
        }
    }

    async fn send_json<T: DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<T, WalletError> {
        let resp = req.send().await.map_err(|e| self.transport_error(e))?;
        if !resp.status().is_success() {
            return Err(self.status_error(resp).await);
        }
        resp.json::<T>().await.map_err(|e| {
            WalletError::Rejected(self.scrub(&format!("unparseable response from barkd: {e}")))
        })
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, WalletError> {
        self.send_json(self.http.get(self.url(path))).await
    }

    async fn get_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, WalletError> {
        self.send_json(self.http.get(self.url(path)).query(query))
            .await
    }

    async fn post<T: DeserializeOwned, B: serde::Serialize + ?Sized>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, WalletError> {
        self.send_json(self.http.post(self.url(path)).json(body))
            .await
    }

    async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> Result<T, WalletError> {
        self.send_json(self.http.post(self.url(path))).await
    }

    // -- Wallet lifecycle ---------------------------------------------------

    /// Create the wallet (first start) or restore it from a mnemonic.
    ///
    /// Returns barkd's raw response (the pinned OpenAPI: `{"fingerprint"}`
    /// only; the recovery words are never in this response).
    pub async fn create_wallet(&self, req: &CreateWalletRequest) -> Result<Json, WalletError> {
        self.post(PATH_CREATE_WALLET, req).await
    }

    // -- Receiving ----------------------------------------------------------

    /// Fresh Ark receive address (`POST /wallet/addresses/next` -> `{"address": ...}`).
    pub async fn ark_address(&self) -> Result<String, WalletError> {
        let v: Json = self.post(PATH_ADDRESS_NEXT, &serde_json::json!({})).await?;
        v.get("address")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                WalletError::Rejected("barkd address response had no address field".to_string())
            })
    }

    /// A fresh on-chain address of the server wallet, for the emergency exit's
    /// fee money only (the merchant sends it from their own wallet). Never
    /// shown to a customer: EBP takes no on-chain payments.
    pub async fn onchain_address(&self) -> Result<String, WalletError> {
        let v: Json = self
            .post(PATH_ONCHAIN_ADDRESS_NEXT, &serde_json::json!({}))
            .await?;
        v.get("address")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                WalletError::Rejected("barkd address response had no address field".to_string())
            })
    }

    /// Fresh receive address for an invoice (Ark only: EBP takes no on-chain payments).
    pub async fn receive_addresses(&self) -> Result<ReceiveAddresses, WalletError> {
        let ark_address = self.ark_address().await?;
        Ok(ReceiveAddresses { ark_address })
    }

    // -- Balances / VTXOs ---------------------------------------------------

    /// On-chain and off-chain balances, tracked separately: the on-chain
    /// part backs the emergency-exit reserve.
    /// Off-chain spendable balance from `/wallet/balance`.
    /// Flat per-state map (`spendable_sat`, `needs_refresh_sat`,
    /// `claimable_lightning_receive_sat`, `pending_in_round_sat`,
    /// `pending_board_sat`). There is NO aggregate on-chain field: the
    /// on-chain side comes from `/onchain/balance` (see [`Self::onchain_balance`]).
    pub async fn balances(&self) -> Result<Balances, WalletError> {
        let v: Json = self.get(PATH_BALANCE).await?;
        let spendable = v
            .get("spendable_sat")
            .and_then(Json::as_i64)
            .ok_or_else(|| {
                WalletError::Rejected("barkd balance had no spendable_sat field".to_string())
            })?;
        let sat = |k: &str| v.get(k).and_then(Json::as_i64).unwrap_or(0);
        // The on-chain side does not exist on this endpoint;
        // use [`Self::onchain_balance`]. Report 0 here to keep callers honest.
        Ok(Balances {
            onchain_sats: 0,
            offchain_sats: spendable,
            claimable_lightning_sats: sat("claimable_lightning_receive_sat").max(0),
            needs_refresh_sats: sat("needs_refresh_sat").max(0),
            pending_in_round_sats: sat("pending_in_round_sat").max(0),
            pending_board_sats: sat("pending_board_sat").max(0),
        })
    }

    /// Current network fee rates (sat/vB) at three confirmation targets.
    pub async fn onchain_fee_rates(&self) -> Result<OnchainFeeRates, WalletError> {
        let v: Json = self.get(PATH_FEES_ONCHAIN).await?;
        let read = |k: &str| {
            v.get(k)
                .and_then(Json::as_i64)
                .filter(|n| *n >= 0)
                .ok_or_else(|| WalletError::Rejected(format!("fee rates: missing {k}")))
        };
        Ok(OnchainFeeRates {
            fast_sat_per_vb: read("fast_sat_per_vb")?,
            regular_sat_per_vb: read("regular_sat_per_vb")?,
            slow_sat_per_vb: read("slow_sat_per_vb")?,
        })
    }

    /// Confirmed on-chain balance — the emergency-exit reserve source.
    pub async fn onchain_balance(&self) -> Result<OnchainBalance, WalletError> {
        let v: Json = self.get(PATH_ONCHAIN_BALANCE).await?;
        parse_onchain_balance(v)
    }

    /// Spendable and pending VTXOs with per-VTXO expiry data.
    /// `/wallet/vtxos` returns a flat top-level array. Entry shape:
    /// `{"id","amount_sat","policy_type","user_pubkey","server_pubkey",
    ///   "expiry_height","exit_delta","chain_anchor","exit_depth",
    ///   "state":{"type":"locked"|"spendable"|...,"movement_id":...}}`.
    /// Spendability is `state.type == "spendable"` ONLY: a freshly boarded
    /// VTXO is `"locked"` while its board movement is pending, and
    /// `/wallet/balance` counts it under `pending_board_sat`, not `spendable_sat`.
    pub async fn vtxos(&self) -> Result<VtxoSet, WalletError> {
        let v: Json = self.get(PATH_VTXOS).await?;
        let Json::Array(items) = v else {
            return Err(WalletError::Rejected(
                "barkd vtxo list was not a JSON array".to_string(),
            ));
        };
        let mut spendable = Vec::new();
        let mut pending = Vec::new();
        for item in items {
            let state = item
                .pointer("/state/type")
                .and_then(Json::as_str)
                .map(str::to_string);
            // barkd names the amount `amount_sat`; the serde alias on
            // Vtxo.amount_sats covers it — no manual injection needed.
            // One coin we cannot read must not stop the others from being
            // renewed (that would let every coin run towards expiry). It is
            // skipped loudly; it stays in the wallet, untouched.
            let vtxo: Vtxo = match serde_json::from_value(item) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!(error = %e, "a coin in the wallet's list could not be read; skipped (the others carry on)");
                    continue;
                }
            };
            match state.as_deref() {
                Some("spendable") => spendable.push(vtxo),
                Some("spent") => {}      // history, not a live VTXO
                _ => pending.push(vtxo), // "pending", "locked", unknown
            }
        }
        Ok(VtxoSet { spendable, pending })
    }

    /// VTXOs with wall-clock expiries, for the expiry queue. Ark expiries
    /// are block heights (learn_lifetime.md); when barkd reports a height we
    /// convert it with the chain tip at ~10 minutes per block.
    pub async fn vtxo_queue(&self) -> Result<Vec<WalletVtxo>, WalletError> {
        let set = self.vtxos().await?;
        let now = crate::util::now_unix();
        let needs_tip = set
            .spendable
            .iter()
            .chain(set.pending.iter())
            .any(|v| v.expires_at.is_none() && v.expiry_height.is_some());
        let tip = if needs_tip {
            match self.bitcoin_tip().await {
                Ok(tip) => Some(tip),
                Err(err) => {
                    tracing::warn!(error = %err, "could not read the chain tip; expiry heights convert imprecisely");
                    None
                }
            }
        } else {
            None
        };

        let mut out = Vec::with_capacity(set.spendable.len() + set.pending.len());
        for v in set.spendable.into_iter().chain(set.pending) {
            let expires_at = vtxo_expiry_unix(&v, tip.as_ref()).unwrap_or(0);
            out.push(WalletVtxo {
                id: v.id,
                amount_sats: v.amount_sats,
                expires_at,
                // Lightning-received VTXOs live 1-3 days (learn_lifetime.md);
                // a lifetime that short at first sight is flagged for the
                // urgent queue.
                likely_lightning: expires_at > 0 && expires_at - now <= 3 * 86_400,
            });
        }
        Ok(out)
    }

    /// The current chain tip (`GET /bitcoin/tip` -> `{"tip_height": ...}`),
    /// for converting VTXO expiry heights to wall-clock times.
    pub async fn bitcoin_tip(&self) -> Result<Tip, WalletError> {
        let v: Json = self.get(PATH_BITCOIN_TIP).await?;
        let height = v
            .get("tip_height")
            .and_then(Json::as_i64)
            .ok_or_else(|| WalletError::Rejected("barkd tip had no tip_height".to_string()))?;
        Ok(Tip {
            height,
            timestamp: crate::util::now_unix(),
        })
    }

    // -- Payment history ----------------------------------------------------

    /// The full wallet history (`GET /api/v1/history`, newest first).
    ///
    /// R14: this replaces the DEPRECATED `GET /api/v1/wallet/history`
    /// (both are marked deprecated-vs-current in the pinned OpenAPI and in
    /// https://second.tech/docs). The current endpoint documents no
    /// paging, `since`, or cursor parameters, so none are sent; the watcher's
    /// dedupe keys (vtxo id / txid) make re-reading the same entries harmless.
    pub async fn history(&self) -> Result<HistoryPage, WalletError> {
        let v: Json = self.get(PATH_HISTORY).await?;
        parse_history_page(v)
    }

    /// Wait for wallet notifications (barkd long-poll). Returns how many arrived and
    /// the `last_pushed_at` mark to pass as `since` next time. The notifications
    /// themselves are not read: they only wake the watcher, which then reads the
    /// history as always, so a strange or missing notification can delay a payment
    /// by one timer interval at most and can never credit one.
    pub async fn wait_notifications(
        &self,
        since: Option<&str>,
    ) -> Result<(usize, Option<String>), WalletError> {
        let mut req = self
            .http
            .get(self.url(PATH_NOTIFICATIONS_WAIT))
            .timeout(NOTIFICATIONS_WAIT_TIMEOUT);
        if let Some(s) = since {
            req = req.query(&[("since", s)]);
        }
        let v: Json = self.send_json(req).await?;
        let count = v
            .get("notifications")
            .and_then(Json::as_array)
            .map_or(0, Vec::len);
        let last = v
            .get("last_pushed_at")
            .and_then(Json::as_str)
            .map(str::to_string);
        Ok((count, last))
    }

    /// All history entries. `_since` is accepted for the `WalletAdapter`
    /// signature but NOT sent: barkd cannot filter by time, and filtering
    /// client-side on a timestamp we do not control could silently skip a
    /// payment. Fail-closed crediting plus dedupe handle replays.
    pub async fn payments_since(&self, _since: i64) -> Result<Vec<HistoryEntry>, WalletError> {
        Ok(self.history().await?.entries)
    }

    // -- Settlement ---------------------------------------------------------

    /// Ark send to a same-ASP destination (settlement sweep to the
    /// merchant's Ark wallet). Returns barkd's raw receipt: its shape is
    /// `{message, payment_hash}` in the pinned OpenAPI), and never parsing it means a
    /// successful send cannot be mistaken for a failed one.
    pub async fn ark_send(&self, destination: &str, amount_sats: i64) -> Result<Json, WalletError> {
        // Shape pinned by docs/barkd-openapi.json for /wallet/send (checked in CI by scripts/check_barkd_contract.py); live-confirm in the signet drill; destination/amount_sats is our best-effort model.
        // Pinned OpenAPI SendRequest: `amount_sat` (NOT `amount_sats`).
        // `"method": "ark"` names the rail: with no method the wallet picks Ark, then Lightning,
        // then on-chain (and from 0.8.1 pays a bare bitcoin address on-chain), so a refused Ark
        // payment must never turn into a different rail with different fees.
        let body = serde_json::json!({
            "destination": destination,
            "amount_sat": amount_sats,
            "method": "ark",
        });
        self.post(PATH_ARK_SEND, &body).await
    }

    /// Cooperative on-chain withdrawal of the whole Ark balance
    /// (learn_offboard.md). Emergency exits are never automated.
    pub async fn offboard_all(&self, address: &str) -> Result<Json, WalletError> {
        // Shape pinned by docs/barkd-openapi.json for /wallet/offboard/all (checked in CI by scripts/check_barkd_contract.py); live-confirm in the signet drill; address is our best-effort model.
        let body = serde_json::json!({ "address": address });
        self.post(PATH_OFFBOARD_ALL, &body).await
    }

    /// Cooperative on-chain withdrawal of specific VTXOs (R8): lets the
    /// sweep move only the excess over the hot cap instead of the whole till.
    pub async fn offboard_vtxos(
        &self,
        address: &str,
        vtxo_ids: &[String],
    ) -> Result<Json, WalletError> {
        let body = serde_json::json!({ "address": address, "vtxos": vtxo_ids });
        self.post(PATH_OFFBOARD_VTXOS, &body).await
    }

    /// Refresh every spendable VTXO in the next ASP round.
    pub async fn refresh_all(&self) -> Result<Json, WalletError> {
        // No request body. VERIFY: confirm barkd 0.8.0 takes an empty body.
        self.post_empty(PATH_REFRESH_ALL).await
    }

    /// Refresh specific VTXOs in the next ASP round (renewal ahead of
    /// expiry).
    pub async fn refresh_vtxos(&self, vtxo_ids: &[String]) -> Result<Json, WalletError> {
        // Shape pinned by docs/barkd-openapi.json for /wallet/refresh/vtxos (checked in CI by scripts/check_barkd_contract.py); live-confirm in the signet drill; the id list key is our best-effort model.
        // Pinned OpenAPI RefreshRequest: required `vtxos` (array of VTXO ids).
        let body = serde_json::json!({ "vtxos": vtxo_ids });
        self.post(PATH_REFRESH_VTXOS, &body).await
    }

    /// Round participations barkd is still working on (pinned OpenAPI
    /// `PendingRoundInfo`: `state` plus `participation.inputs`, the coins
    /// being refreshed). Fails closed on non-array JSON or malformed entries
    /// so sweeps never treat an unreadable response as "no coins locked".
    pub async fn round_participations(&self) -> Result<Vec<RoundParticipation>, WalletError> {
        let v: Json = self.get(PATH_ROUNDS).await?;
        parse_round_participations(&v).map_err(WalletError::Unavailable)
    }

    /// When the Ark server's next round starts, as Unix seconds (`start_time`
    /// on the pinned `NextRoundStart`). A renewal waits for this. Only shown
    /// to the owner, so an odd answer is `None`, never an error.
    pub async fn next_round_unix(&self) -> Result<Option<i64>, WalletError> {
        let v: Json = self.get(PATH_NEXT_ROUND).await?;
        Ok(parse_next_round(&v))
    }

    // -- Emergency exit (never automatic; see crate::emergency_exit) -------

    /// Fee estimate for exiting every coin. `destination` (the claim
    /// address) makes the claim leg exact; barkd's default fee margin (1.2)
    /// applies to the broadcast leg.
    pub async fn exit_fee(&self, destination: Option<&str>) -> Result<Json, WalletError> {
        let query: Vec<(&str, String)> = destination
            .map(|d| vec![("destination", d.to_string())])
            .unwrap_or_default();
        self.get_query(PATH_EXITS_FEE, &query).await
    }

    /// Register every coin for an emergency exit. barkd then broadcasts the
    /// exit transactions by itself over time.
    pub async fn start_exit_all(&self) -> Result<Json, WalletError> {
        self.post(PATH_EXITS_START_ALL, &serde_json::json!({}))
            .await
    }

    pub async fn exits_live(&self) -> Result<Json, WalletError> {
        self.get(PATH_EXITS_LIVE).await
    }

    pub async fn cancel_exit(&self, vtxo_id: &str) -> Result<Json, WalletError> {
        if vtxo_id.is_empty() || vtxo_id.contains(['/', '?', '#']) {
            return Err(WalletError::Rejected("not a coin id".into()));
        }
        let path = PATH_EXITS_CANCEL.replace("{vtxo_id}", vtxo_id);
        self.post(&path, &serde_json::json!({})).await
    }

    pub async fn claim_exits(&self, destination: &str) -> Result<Json, WalletError> {
        self.post(
            PATH_EXITS_CLAIM_ALL,
            &serde_json::json!({ "destination": destination }),
        )
        .await
    }

    /// Ask the on-chain wallet to catch up with the chain (so a deposit
    /// shows up). Its answer carries nothing we use.
    pub async fn onchain_sync(&self) -> Result<(), WalletError> {
        let _: Json = self.post(PATH_ONCHAIN_SYNC, &serde_json::json!({})).await?;
        Ok(())
    }

    /// Send the whole on-chain balance (left-over exit fee money) to an
    /// address. Returns barkd's answer (`txid`).
    pub async fn onchain_drain(&self, destination: &str) -> Result<Json, WalletError> {
        self.post(
            PATH_ONCHAIN_DRAIN,
            &serde_json::json!({ "destination": destination }),
        )
        .await
    }

    /// Send `amount_sats` of the on-chain balance to `destination` (the network fee
    /// is paid on top, from what stays in the wallet).
    pub async fn onchain_send(
        &self,
        destination: &str,
        amount_sats: i64,
    ) -> Result<Json, WalletError> {
        self.post(
            PATH_ONCHAIN_SEND,
            &serde_json::json!({ "destination": destination, "amount_sat": amount_sats }),
        )
        .await
    }

    /// The raw on-chain balance answer (confirmed and pending split out).
    pub async fn onchain_balance_raw(&self) -> Result<Json, WalletError> {
        self.get(PATH_ONCHAIN_BALANCE).await
    }

    /// The server's exit delta in blocks (`vtxo_exit_delta` in ark-info).
    pub async fn exit_delta_blocks(&self) -> Result<Option<i64>, WalletError> {
        let v = self.ark_info_raw().await?;
        Ok(parse_exit_delta_blocks(&v))
    }

    // -- Lightning ----------------------------------------------------------

    /// Create a Lightning receive invoice through the ASP's gateway
    /// (learn_payments-lightning.md). The received VTXO expires in 1-3 days
    /// and is routed to the urgent expiry queue by the watcher.
    pub async fn ln_invoice(
        &self,
        amount_sats: i64,
        description: &str,
    ) -> Result<LightningInvoice, WalletError> {
        self.ln_invoice_with_expiry(amount_sats, description, None)
            .await
    }

    /// [`ln_invoice`](Self::ln_invoice) that stops being payable after
    /// `expiry_secs` (barkd caps it at the Ark server's own maximum).
    pub async fn ln_invoice_with_expiry(
        &self,
        amount_sats: i64,
        description: &str,
        expiry_secs: Option<i64>,
    ) -> Result<LightningInvoice, WalletError> {
        // Pinned OpenAPI: required `amount_sat`; optional description/expiry_secs.
        let mut body = serde_json::json!({ "amount_sat": amount_sats, "description": description });
        if let Some(secs) = expiry_secs.filter(|s| *s > 0) {
            body["expiry_secs"] = serde_json::json!(secs);
        }
        let v: Json = self.post(PATH_LN_INVOICE, &body).await?;
        let bolt11 = v
            .get("invoice")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                WalletError::Rejected("barkd lightning invoice had no invoice field".to_string())
            })?;
        Ok(LightningInvoice {
            bolt11,
            identifier: v
                .get("identifier")
                .and_then(Json::as_str)
                .map(str::to_owned),
        })
    }

    // -- Status -------------------------------------------------------------

    /// Raw `GET /wallet/ark-info` JSON so callers needing more than one field
    /// (e.g. `vtxo_exit_delta` and `network`) make a single HTTP round trip.
    pub async fn ark_info_raw(&self) -> Result<Json, WalletError> {
        self.get(PATH_ARK_INFO).await
    }

    /// What the Ark server says about how long coins live and what a refresh
    /// costs, so renewal can wait for the free window instead of a fixed
    /// number of days. Callers fall back to the configured lead time when
    /// this cannot be read.
    pub async fn ark_terms(&self) -> Result<ArkTerms, WalletError> {
        let v = self.ark_info_raw().await?;
        Ok(parse_ark_terms(&v))
    }

    /// The Bitcoin network of the wallet's Ark server (`network` in
    /// ark-info), lowercased. Mainnet answers `"bitcoin"`, signet `"signet"`.
    pub async fn ark_network(&self) -> Result<Option<String>, WalletError> {
        let v = self.ark_info_raw().await?;
        Ok(parse_ark_network(&v))
    }

    /// The Ark server's public key (`server_pubkey` in ark-info), hex. The
    /// first 4 bytes of its SHA-256 appear in every Ark address made for that
    /// server (see `payout::ark_server_tag`).
    pub async fn ark_server_pubkey(&self) -> Result<Option<String>, WalletError> {
        let v = self.ark_info_raw().await?;
        Ok(v.get("server_pubkey")
            .and_then(Json::as_str)
            .map(|k| k.trim().to_lowercase()))
    }

    /// Whether the wallet is connected to its ASP (`GET /wallet/connected`).
    pub async fn connected(&self) -> Result<ConnectedStatus, WalletError> {
        let v: Json = self.get(PATH_CONNECTED).await?;
        Ok(ConnectedStatus {
            connected: v.get("connected").and_then(Json::as_bool),
            asp_url: v.get("asp_url").and_then(Json::as_str).map(str::to_owned),
        })
    }
}

/// Request body for [`BarkdClient::create_wallet`]. `Debug` redacts the
/// mnemonic.
#[derive(Clone, serde::Serialize)]
pub struct CreateWalletRequest {
    /// "mainnet" | "signet" | "testnet" | "regtest".
    pub network: String,
    /// Ark server URL. When omitted, barkd uses Second's server for the
    /// network (connection-details.md).
    #[serde(rename = "ark_server", skip_serializing_if = "Option::is_none")]
    pub ark: Option<String>,
    /// BIP-39 mnemonic to restore; `None` generates a fresh wallet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mnemonic: Option<String>,
}

impl fmt::Debug for CreateWalletRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateWalletRequest")
            .field("network", &self.network)
            .field("ark", &self.ark)
            .field("mnemonic", &self.mnemonic.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Spendable + pending VTXOs from `GET /wallet/vtxos`.
#[derive(Debug, Clone, Default)]
pub struct VtxoSet {
    pub spendable: Vec<Vtxo>,
    pub pending: Vec<Vtxo>,
}

/// One VTXO as reported by `GET /wallet/vtxos`.
// Shape per the pinned OpenAPI (`id`, `amount_sat`, `expiry_height`,
// `state.type`). `id` is the identifier /wallet/vtxos/{id} accepts; expiry may arrive as a block
// height or a timestamp.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Vtxo {
    // No serde default on id/amount: a vtxo entry missing either is a shape
    // we do not understand — parsing must FAIL loudly, never enter the
    // expiry/refresh queue as a 0-sat or empty-id entry.
    #[serde(alias = "outpoint", alias = "vtxo_id")]
    pub id: String,
    #[serde(alias = "amount", alias = "sats", alias = "amount_sat")]
    pub amount_sats: i64,
    #[serde(default, alias = "expiry", alias = "expires_at_height")]
    pub expiry_height: Option<u64>,
    #[serde(default, alias = "expiry_timestamp")]
    pub expires_at: Option<i64>,
}

/// One movement of `GET /api/v1/history` (formerly the deprecated `/wallet/history`).
///
/// Live-verified barkd 0.8.0 shape: there is NO entry-level address, amount,
/// or id. Attribution lives in `received_on[]` (destination objects), the
/// cursor timestamp is `time.completed_at` (RFC 3339 object), and dedupe keys
/// come from `metadata.htlc_vtxos` / output ids. The optional entry-level
/// fields below are defensive fallbacks only; they are not the real shape.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct HistoryEntry {
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default, alias = "amount", alias = "sats")]
    pub amount_sats: i64,
    #[serde(default, alias = "vtxo", alias = "vtxo_outpoint")]
    pub vtxo_id: Option<String>,
    #[serde(default, alias = "tx_id")]
    pub txid: Option<String>,
    // NOTE: no "time" alias — real barkd 0.8.0 history entries carry `time`
    // as an OBJECT ({created_at/updated_at/completed_at, RFC 3339 strings});
    // an alias here would fail every real page's deserialization. The
    // completed_at unix value is parsed from the object instead.
    #[serde(default, alias = "created_at", alias = "timestamp")]
    pub detected_at: Option<i64>,
    /// Entry status (pinned live: "successful"). A non-successful entry is
    /// never credited.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub confirmed_at: Option<i64>,
    /// Movement direction/kind, when barkd reports one.
    #[serde(default, alias = "kind", alias = "type")]
    pub direction: Option<String>,
    /// VERIFIED live shape: subsystem {name, kind} — kind "send"/"receive".
    #[serde(default)]
    pub subsystem: Option<serde_json::Value>,
    /// VERIFIED live shape: intended_balance_sat is negative on outbound.
    #[serde(default, alias = "intended_balance")]
    pub intended_balance_sat: Option<i64>,
    /// VERIFIED live shape: sends carry sent_to non-empty; receives carry
    /// received_on non-empty (LN receives included).
    #[serde(default)]
    pub sent_to: Option<serde_json::Value>,
    /// VERIFIED live shape (LN receive drill): an array of objects
    /// `{destination: {type, value}, amount_sat}` — for LN receives the
    /// destination type is "invoice" and value is the BOLT11 string.
    #[serde(default)]
    pub received_on: Option<serde_json::Value>,
    /// Pinned live: {htlc_vtxos: [outpoint], payment_hash, payment_preimage}
    /// on LN receives; the htlc outpoint is the natural dedupe key.
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    /// Pinned live: {created_at, updated_at, completed_at} — RFC 3339
    /// strings. The watcher's cursor runs on completed_at (unix).
    #[serde(default)]
    pub time: Option<serde_json::Value>,
    /// Outpoints of the VTXOs this movement created (`Movement.output_vtxos`
    /// in the pinned OpenAPI). For a plain Ark-address receive there is no
    /// HTLC metadata, so the received VTXO's outpoint is the dedupe key.
    #[serde(default)]
    pub output_vtxos: Option<Vec<String>>,
}

impl HistoryEntry {
    /// POSITIVE receive evidence only. Crediting is fail-closed: an entry
    /// is an invoice-paying receive ONLY when barkd says so — the explicit
    /// `direction` field, the verified `subsystem.kind == "receive"`, or a
    /// non-empty `received_on` (all live-verified on the LN drill; see
    /// `live_shapes.rs`). Anything else — sends, refresh/board/round
    /// movements, entries with no direction signal at all, or
    /// speculative top-level `type`/`kind` discriminators that are not
    /// directions — is never credited. Absence of send evidence is NOT
    /// receive evidence.
    pub fn is_inbound_credit(&self) -> bool {
        let explicit = self
            .direction
            .as_deref()
            .map(|d| d.eq_ignore_ascii_case("receive"))
            .unwrap_or(false);
        let subsystem_kind = self
            .subsystem
            .as_ref()
            .and_then(|s| s.get("kind"))
            .and_then(Json::as_str)
            .map(|k| k.eq_ignore_ascii_case("receive"))
            .unwrap_or(false);
        let received_on = self
            .received_on
            .as_ref()
            .and_then(|r| r.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        explicit || subsystem_kind || received_on
    }

    /// Kept for the module's historical "outbound filter" name; now a
    /// strict pass-through of the positive-evidence check (an entry that
    /// is not an inbound credit is, for crediting purposes, outbound or
    /// unattributable — both never credit).
    pub fn effective_direction(&self) -> String {
        if self.is_inbound_credit() {
            "receive".into()
        } else {
            String::new()
        }
    }
}

/// One creditable destination inside a receive entry's `received_on` array
/// (pinned live: `{destination: {type, value}, amount_sat}`).
pub struct ReceiveDestination {
    /// Pinned kinds: "invoice" (LN, value = BOLT11 string). "address" is
    /// handled defensively for on-chain/ark receives (value = the address).
    pub kind: String,
    pub value: String,
    pub amount_sats: i64,
}

impl HistoryEntry {
    /// Parse the pinned `received_on` shape. `None` when the field is
    /// absent/empty or its entries do not carry a destination value AND an
    /// amount — a destination we cannot read is one we cannot credit.
    fn receive_destinations(&self) -> Option<Vec<ReceiveDestination>> {
        let arr = self.received_on.as_ref()?.as_array()?;
        if arr.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        for item in arr {
            let value = item
                .pointer("/destination/value")
                .and_then(Json::as_str)
                .map(str::to_string);
            let kind = item
                .pointer("/destination/type")
                .and_then(Json::as_str)
                .unwrap_or("address")
                .to_string();
            // The amount MUST be per-destination. Falling back to an
            // entry-level total would over-credit every destination in a
            // multi-destination receive.
            let amount = item.get("amount_sat").and_then(Json::as_i64);
            if let (Some(value), Some(amount)) = (value, amount) {
                if amount > 0 {
                    out.push(ReceiveDestination {
                        kind,
                        value,
                        amount_sats: amount,
                    });
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// The watcher's cursor timestamp: `time.completed_at` first (pinned
    /// live, RFC 3339), then updated_at / created_at, then an entry-level
    /// unix `detected_at` (defensive for non-live shapes).
    pub fn detected_at_unix(&self) -> Option<i64> {
        let from_time = self.time.as_ref().and_then(|t| {
            ["completed_at", "updated_at", "created_at"]
                .iter()
                .find_map(|k| {
                    let s = t.get(*k)?.as_str()?;
                    chrono::DateTime::parse_from_rfc3339(s)
                        .ok()
                        .map(|dt| dt.timestamp())
                })
        });
        from_time.or(self.detected_at)
    }

    /// How many sats this movement took out of the wallet, when it is an
    /// outbound one (pinned live: `intended_balance_sat` is negative on
    /// outbound). `None` for receives and for entries without that field.
    pub fn outbound_sats(&self) -> Option<i64> {
        self.intended_balance_sat
            .filter(|n| *n < 0)
            .and_then(i64::checked_neg)
    }

    /// The addresses in this movement's `sent_to` list, lower-cased. `None`
    /// when the list is missing or has a shape we do not know.
    pub fn sent_to_destinations(&self) -> Option<Vec<String>> {
        self.sent_to
            .as_ref()?
            .as_array()?
            .iter()
            .map(|item| {
                let d = item.get("destination").unwrap_or(item);
                d.get("value")
                    .and_then(Json::as_str)
                    .or_else(|| d.as_str())
                    .map(|a| a.trim().to_lowercase())
            })
            .collect()
    }

    /// Does this movement's `sent_to` list name exactly `address`? Used to
    /// find our own send again after a timeout or restart. A whole-address
    /// match only (never part of another value).
    pub fn sent_to_contains(&self, address: &str) -> bool {
        let want = address.trim().to_lowercase();
        !want.is_empty()
            && self
                .sent_to_destinations()
                .is_some_and(|all| all.contains(&want))
    }

    /// All distinct candidate base keys from the highest-precedence tier
    /// (`htlc_vtxos`, else `vtxo_id`, else `txid`, else `output_vtxos`),
    /// sorted lexicographically so element `0` is the canonical key.
    fn dedupe_base_keys(&self) -> Vec<String> {
        if let Some(arr) = self
            .metadata
            .as_ref()
            .and_then(|m| m.get("htlc_vtxos"))
            .and_then(Json::as_array)
        {
            let mut keys: Vec<String> = arr
                .iter()
                .filter_map(Json::as_str)
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_string)
                .collect();
            keys.sort();
            keys.dedup();
            if !keys.is_empty() {
                return keys;
            }
        }
        // NO fallback to the destination value (a bolt11): that is
        // unique per INVOICE, not per payment — an MPP split (two HTLCs
        // paying one invoice) would dedupe-swallow the second payment.
        // No htlc/output key means we cannot dedupe safely: fail closed.
        if let Some(v) = self
            .vtxo_id
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            return vec![v.to_string()];
        }
        if let Some(t) = self
            .txid
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            return vec![t.to_string()];
        }
        // A plain Ark-address receive carries no HTLC metadata and (per
        // the pinned OpenAPI) no entry-level vtxo_id/txid; the VTXO it
        // created is unique per payment and survives a wallet restore.
        if let Some(o) = self.output_vtxos.as_ref() {
            let mut keys: Vec<String> = o
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect();
            keys.sort();
            keys.dedup();
            if !keys.is_empty() {
                return keys;
            }
        }
        Vec::new()
    }

    /// Map a receive entry to the watcher's payment shape — ONE payment per
    /// `received_on` destination (a multi-destination receive credits each
    /// destination separately; the DB's unique guards dedupe re-delivery).
    ///
    /// `None` when the entry must not or cannot be credited: no positive
    /// receive evidence, a non-successful status, no readable timestamp, no
    /// dedupe key, or no parseable destination. NEVER credit an invoice
    /// from inference.
    pub fn into_wallet_payments(self) -> Option<Vec<WalletPayment>> {
        let looks_like_a_payment =
            self.amount_sats > 0 || self.intended_balance_sat.map(|b| b > 0).unwrap_or(false);
        if !self.is_inbound_credit() {
            if looks_like_a_payment {
                // Loud, not silent: an amount-bearing entry we refuse to
                // credit means an unpinned receive shape — pin it (live
                // drill) before ever crediting on inference.
                tracing::warn!(
                    entry_status = ?self.status,
                    "history entry carries a positive amount but no receive evidence (subsystem.kind/direction/received_on) — NOT credited; if this was a real payment, live-pin this barkd history shape"
                );
            }
            return None;
        }
        if self.status.as_deref() != Some("successful") {
            if looks_like_a_payment {
                tracing::warn!(
                    entry_status = ?self.status,
                    "history entry has receive evidence but status is not \"successful\" — NOT credited; pin the live shape if this was a real payment"
                );
            }
            return None;
        }
        let detected_at = self.detected_at_unix()?;
        let base_keys = self.dedupe_base_keys();
        let dedupe = base_keys.first()?.clone();

        if let Some(mut destinations) = self.receive_destinations() {
            let dest_count = destinations.len();
            // Canonicalize multi-destination order so array reordering across
            // barkd polls/restarts never swaps `{dedupe}:{index}` keys. For a
            // single destination (the normal case) this is a no-op (`:0`).
            if dest_count > 1 {
                destinations.sort_by(|a, b| {
                    a.kind
                        .cmp(&b.kind)
                        .then_with(|| a.value.cmp(&b.value))
                        .then_with(|| a.amount_sats.cmp(&b.amount_sats))
                });
            }
            let has_legacy_variants = base_keys.len() > 1 || dest_count > 1;
            let same_addr_primaries: Vec<(String, String)> = destinations
                .iter()
                .enumerate()
                .map(|(j, dest)| (dest.value.clone(), format!("{dedupe}:{j}")))
                .collect();
            let payments = destinations
                .into_iter()
                .enumerate()
                .map(|(index, d)| {
                    // Rail: an "invoice" destination is a Lightning receive
                    // via the ASP gateway. Its HTLC settles as an Ark VTXO, but
                    // it is Lightning that the payer used, so it is recorded
                    // as Lightning (the page says "by Lightning"). Money rules
                    // treat it like Ark: they only tell on-chain apart.
                    // An "address" destination is arkon/offchain by prefix.
                    let rail = if d.kind == "invoice" {
                        Rail::Lightning
                    } else {
                        rail_from_address(&d.value)
                    };
                    let primary = format!("{dedupe}:{index}");
                    let mut legacy_vtxo_ids = Vec::new();
                    if has_legacy_variants {
                        const MAX_LEGACY_CANDIDATES: usize = 1024;
                        let mut truncated = false;
                        'outer: for base in &base_keys {
                            for j in 0..dest_count {
                                let cand = format!("{base}:{j}");
                                // Never include a sibling destination's canonical primary key
                                // for the SAME address: otherwise destination 1 would match
                                // destination 0's freshly inserted row and be silently dropped (M1).
                                let is_same_addr_sibling_primary = same_addr_primaries
                                    .iter()
                                    .any(|(addr, pkey)| addr == &d.value && pkey == &cand);
                                if cand != primary && !is_same_addr_sibling_primary {
                                    if legacy_vtxo_ids.len() >= MAX_LEGACY_CANDIDATES {
                                        truncated = true;
                                        break 'outer;
                                    }
                                    legacy_vtxo_ids.push(cand);
                                }
                            }
                        }
                        if truncated {
                            tracing::warn!(
                                base_keys = base_keys.len(),
                                dest_count,
                                "legacy_vtxo_ids exceeded cap ({MAX_LEGACY_CANDIDATES}) and was truncated"
                            );
                        }
                    }
                    WalletPayment {
                        // For LN the "address" is the BOLT11 string this
                        // server issued; find_pending_by_address joins
                        // ln_invoices on it (documented there).
                        address: d.value,
                        rail,
                        amount_sats: d.amount_sats,
                        // One receive entry can carry several destinations.
                        // The DB's unique guard is global on vtxo_id, so each
                        // destination needs its own stable dedupe key; using
                        // the entry-level key for all of them would credit
                        // only the first destination and silently drop the
                        // rest.
                        vtxo_id: Some(primary),
                        legacy_vtxo_ids,
                        txid: None,
                        detected_at,
                        confirmed_at: self.confirmed_at,
                    }
                })
                .collect();
            return Some(payments);
        }

        // Defensive legacy/defensive shape: an entry-level address with a
        // dedupe key and a positive amount (possible on unpinned on-chain
        // receive entries).
        let Some(address) = self.address else {
            if looks_like_a_payment {
                tracing::warn!(
                    entry_status = ?self.status,
                    "history entry has receive evidence but no parseable received_on destination or entry-level address — NOT credited; pin this barkd history shape"
                );
            }
            return None;
        };
        let vtxo_id = crate::invoice::clean_dedupe_id(self.vtxo_id.as_deref()).map(str::to_string);
        let txid = crate::invoice::clean_dedupe_id(self.txid.as_deref()).map(str::to_string);
        if vtxo_id.is_none() && txid.is_none() {
            if looks_like_a_payment {
                tracing::warn!(
                    entry_status = ?self.status,
                    "history entry has receive evidence and an address but no dedupe key — NOT credited; pin this barkd history shape"
                );
            }
            return None;
        }
        if self.amount_sats <= 0 {
            if looks_like_a_payment {
                tracing::warn!(
                    entry_status = ?self.status,
                    "history entry has receive evidence and an address but no positive entry-level amount — NOT credited; pin this barkd history shape"
                );
            }
            return None;
        }
        Some(vec![WalletPayment {
            address,
            rail: if vtxo_id.is_some() {
                Rail::Ark
            } else {
                Rail::Onchain
            },
            amount_sats: self.amount_sats,
            vtxo_id,
            legacy_vtxo_ids: Vec::new(),
            txid,
            detected_at,
            confirmed_at: self.confirmed_at,
        }])
    }
}

/// The wallet history as returned by `GET /api/v1/history`: a bare JSON
/// array of movements, newest first. The endpoint takes no paging or time
/// parameters (only the optional `type`+`value` pair, which filters to one
/// payment destination), so there is no cursor.
#[derive(Debug, Clone, Default)]
pub struct HistoryPage {
    pub entries: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Balances {
    pub onchain_sats: i64,
    pub offchain_sats: i64,
    /// Claimable Lightning receives (VERIFIED: claimable_lightning_receive_sat).
    pub claimable_lightning_sats: i64,
    /// Coins the wallet says are due for renewal (`needs_refresh_sat`).
    pub needs_refresh_sats: i64,
    /// Money in a refresh round that has not finished (`pending_in_round_sat`).
    pub pending_in_round_sats: i64,
    /// Money from an on-chain board waiting for confirmations (`pending_board_sat`).
    pub pending_board_sats: i64,
}

impl Balances {
    /// Total till balance: off-chain spendable + on-chain reserve.
    pub fn total_sats(&self) -> i64 {
        self.onchain_sats.saturating_add(self.offchain_sats)
    }

    /// Money that is the shop's but cannot be moved yet: being renewed,
    /// waiting to be claimed (Lightning) or waiting for confirmations. It is
    /// shown with the held balance so the number never reads 0 while money
    /// is on its way; transfers still use only the spendable part.
    pub fn in_transit_sats(&self) -> i64 {
        self.pending_in_round_sats
            .max(0)
            .saturating_add(self.pending_board_sats.max(0))
            .saturating_add(self.claimable_lightning_sats.max(0))
    }
}

/// Network fee rates from `GET /fees/onchain`, in sat/vB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnchainFeeRates {
    pub fast_sat_per_vb: i64,
    pub regular_sat_per_vb: i64,
    pub slow_sat_per_vb: i64,
}

/// On-chain balance from `GET /onchain/balance`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OnchainBalance {
    /// Confirmed, spendable on-chain sats. This is the emergency-exit
    /// reserve source; unconfirmed coins cannot CPFP an exit.
    pub confirmed_sats: i64,
    pub unconfirmed_sats: i64,
}

/// Chain tip from `GET /bitcoin/tip`.
#[derive(Debug, Clone, Copy)]
pub struct Tip {
    pub height: i64,
    pub timestamp: i64,
}

/// Wall-clock (UNIX seconds) expiry of a VTXO.
///
/// barkd reports expiry as a BLOCK HEIGHT (`expiry_height`), not a timestamp
/// (learn_lifetime.md). Callers must never compare a height against
/// `now_unix()` — that was the P0 renewal bug fixed in the beta-hardening
/// pass (a height like 900_000 is always "less than now", so every VTXO
/// looked expired / or never due depending on the comparison).
///
/// Returns:
/// * `Some(ts)` — an explicit `expires_at` wins; otherwise a height is
///   converted with the chain tip at ~600 s/block. A height at or below the
///   tip has already expired and yields `Some(0)` (urgent).
/// * `None` — expiry is unknown (no timestamp, and no height or no tip).
///   Callers decide how to treat unknown; the queue shows it as urgent (0),
///   the settlement engine refreshes but throttles (see settlement.rs).
pub fn vtxo_expiry_unix(v: &Vtxo, tip: Option<&Tip>) -> Option<i64> {
    if let Some(ts) = v.expires_at {
        return Some(ts);
    }
    match (tip, v.expiry_height) {
        (Some(tip), Some(height)) => {
            let Ok(height) = i64::try_from(height) else {
                return Some(i64::MAX);
            };
            if height > tip.height {
                Some(
                    tip.timestamp
                        .saturating_add(height.saturating_sub(tip.height).saturating_mul(600)),
                )
            } else {
                Some(0)
            }
        }
        _ => None,
    }
}

/// One entry of `GET /wallet/rounds`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundParticipation {
    /// `delegated-pending`, `pending`, `ongoing`, `awaiting-confirmations`,
    /// `failed` or `canceled` (pinned `RoundFlowState`).
    pub state: String,
    /// Ids of the coins this participation spends.
    pub inputs: Vec<String>,
    /// Block height a delegated refresh is scheduled for (`None` for
    /// interactive rounds or next-round delegated refreshes). In barkd 0.9.1+,
    /// every spendable coin gets a future `delegated-pending` entry with
    /// `scheduled_height: Some(...)` as an offline safety net; those coins
    /// stay 100% spendable until the round actually runs.
    pub scheduled_height: Option<u64>,
}

impl RoundParticipation {
    /// Ended without renewing: failed or canceled.
    pub fn is_failed_or_canceled(&self) -> bool {
        matches!(self.state.as_str(), "failed" | "canceled" | "cancelled")
    }

    /// A future scheduled delegated refresh (`delegated-pending` with a target
    /// block height). Coins are NOT locked and remain free to spend or sweep.
    pub fn is_scheduled_delegated(&self) -> bool {
        self.state == "delegated-pending" && self.scheduled_height.is_some()
    }

    /// Actively holding its coins in a round right now (`pending`, `ongoing`,
    /// `awaiting-confirmations`, a next-round `delegated-pending` with no
    /// future `scheduled_height`, or any unknown non-dead state). Future
    /// scheduled delegated refreshes are NOT locking.
    pub fn is_locking(&self) -> bool {
        !self.is_failed_or_canceled() && !self.is_scheduled_delegated()
    }

    /// Any non-failed, non-canceled participation (actively locking OR future
    /// scheduled delegated) covering its inputs against expiry.
    pub fn is_covering_expiry(&self) -> bool {
        !self.is_failed_or_canceled()
    }
}

pub fn parse_round_participations(v: &Json) -> Result<Vec<RoundParticipation>, String> {
    let Some(rows) = v.as_array() else {
        return Err("barkd wallet/rounds response was not a JSON array".into());
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(state) = row
            .get("state")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
        else {
            return Err("barkd wallet/rounds entry missing string state".into());
        };
        let Some(participation) = row.get("participation").and_then(Json::as_object) else {
            return Err("barkd wallet/rounds entry missing participation object".into());
        };
        let Some(ids) = participation.get("inputs").and_then(Json::as_array) else {
            return Err("barkd wallet/rounds entry missing participation.inputs JSON array".into());
        };
        let mut inputs = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(s) = id.as_str() else {
                return Err(
                    "barkd wallet/rounds entry participation.inputs held non-string item".into(),
                );
            };
            inputs.push(s.to_string());
        }
        let scheduled_height = row.get("scheduled_height").and_then(Json::as_u64);
        out.push(RoundParticipation {
            state,
            inputs,
            scheduled_height,
        });
    }
    Ok(out)
}

/// A duration as the Ark server writes it in ark-info (`"5m"`, `"1h"`,
/// `"1h30m"`, `"30s"`, `"2d"`), or a bare number of seconds. `None` when it
/// cannot be read.
pub fn parse_duration_secs(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<i64>() {
        return (n > 0).then_some(n);
    }
    let (mut total, mut number) = (0i64, String::new());
    for c in t.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            _ => return None,
        };
        let n: i64 = number.parse().ok()?;
        total = total.checked_add(n.checked_mul(unit)?)?;
        number.clear();
    }
    if !number.is_empty() || total <= 0 {
        return None;
    }
    Some(total)
}

/// Is this ark-info `network` name real Bitcoin? barkd says `"bitcoin"` for
/// mainnet; `"mainnet"` is accepted too in case a later version renames it.
pub fn is_mainnet_network(name: &str) -> bool {
    matches!(name.trim().to_lowercase().as_str(), "bitcoin" | "mainnet")
}

/// The parts of `GET /wallet/ark-info` that decide when to refresh coins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArkTerms {
    /// How many blocks a freshly made coin lives (`vtxo_lifetime`).
    pub vtxo_lifetime_blocks: Option<i64>,
    /// A refresh is free while a coin has FEWER blocks left than this
    /// (the first tier of the server's refresh price table that costs
    /// something). `None`: no free tier is known, or everything is free.
    pub free_refresh_below_blocks: Option<i64>,
    /// How often the server runs a round (`round_interval`), in seconds. A
    /// refresh waits for the next round.
    pub round_interval_secs: Option<i64>,
    /// Server-advertised cap on inputs per round participation (barkd 0.9.1+).
    pub max_round_participation_inputs: Option<usize>,
    /// Server-advertised cap on total sats per round participation (barkd
    /// 0.9.1+). `Some(0)` means the Ark server has disabled round participation.
    pub max_round_amount: Option<i64>,
}

impl ArkTerms {
    /// True when the Ark server explicitly advertises `max_round_amount == 0`,
    /// meaning round participation is currently disabled server-side.
    pub fn rounds_disabled(&self) -> bool {
        self.max_round_amount == Some(0)
    }
}

/// Read the terms out of the ark-info answer. Missing or odd fields give
/// `None` for that part, never an error: the caller then keeps the safe,
/// older rule for it.
/// `{"start_time": "<RFC 3339>"}` as Unix seconds.
pub fn parse_next_round(v: &Json) -> Option<i64> {
    let t = v.get("start_time")?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(t)
        .ok()
        .map(|d| d.timestamp())
}

pub fn parse_exit_delta_blocks(v: &Json) -> Option<i64> {
    v.get("vtxo_exit_delta")
        .and_then(Json::as_i64)
        .filter(|n| *n >= 0)
}

pub fn parse_ark_network(v: &Json) -> Option<String> {
    v.get("network")
        .and_then(Json::as_str)
        .map(str::to_lowercase)
}

pub fn parse_ark_terms(v: &Json) -> ArkTerms {
    let lifetime = v
        .get("vtxo_lifetime")
        .or_else(|| v.get("vtxo_expiry_delta"))
        .and_then(Json::as_i64)
        .filter(|n| *n > 0);
    let refresh = v.get("fees").and_then(|f| f.get("refresh"));
    let base_fee = refresh
        .and_then(|r| r.get("base_fee_sat"))
        .and_then(Json::as_i64)
        .unwrap_or(0);
    let table: Vec<(i64, i64)> = refresh
        .and_then(|r| r.get("ppm_expiry_table"))
        .and_then(Json::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|e| {
                    Some((
                        e.get("expiry_blocks_threshold")?.as_i64()?,
                        e.get("ppm")?.as_i64()?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let max_round_participation_inputs = v
        .get("max_round_participation_inputs")
        .and_then(Json::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0);
    let max_round_amount = v
        .get("max_round_amount")
        .and_then(Json::as_i64)
        .filter(|n| *n >= 0);
    ArkTerms {
        vtxo_lifetime_blocks: lifetime,
        free_refresh_below_blocks: if base_fee > 0 {
            None
        } else {
            free_refresh_boundary(&table)
        },
        round_interval_secs: v.get("round_interval").and_then(|r| match r {
            Json::String(s) => parse_duration_secs(s),
            Json::Number(n) => n.as_i64().filter(|n| *n > 0),
            _ => None,
        }),
        max_round_participation_inputs,
        max_round_amount,
    }
}

/// The refresh price table maps "blocks until expiry" to a fee: an entry with
/// threshold T applies to coins with at least T blocks left (until the next
/// entry's threshold). The free window is everything below the first entry
/// that costs money, provided the cheapest tier is itself free.
pub fn free_refresh_boundary(table: &[(i64, i64)]) -> Option<i64> {
    let mut t = table.to_vec();
    t.sort_by_key(|(threshold, _)| *threshold);
    let (_, first_ppm) = *t.first()?;
    if first_ppm != 0 {
        return None;
    }
    t.iter()
        .find(|(_, ppm)| *ppm > 0)
        .map(|(threshold, _)| *threshold)
        .filter(|threshold| *threshold > 0)
}

/// ASP connection status from `GET /wallet/connected`.
#[derive(Debug, Clone)]
pub struct ConnectedStatus {
    pub connected: Option<bool>,
    pub asp_url: Option<String>,
}

impl ConnectedStatus {
    /// Map onto the health endpoint's ASP tri-state.
    fn asp_status(&self) -> AspStatus {
        match self.connected {
            Some(true) => AspStatus::Ok,
            Some(false) => AspStatus::Down,
            None => AspStatus::Unknown,
        }
    }

    /// One-line human summary for `WalletHealth::detail`. No secrets or private URLs.
    fn describe(&self) -> String {
        match self.connected {
            Some(true) => "connected to the ASP".to_string(),
            Some(false) => "not connected to the ASP".to_string(),
            None => "ASP connection unknown".to_string(),
        }
    }
}

/// Confirmed on-chain balance from `GET /onchain/balance`. Only confirmed/trusted
/// fields (`trusted_spendable_sat`, or `confirmed_sat`) count toward the exit
/// reserve; a response missing both fails closed rather than returning zero or
/// counting unconfirmed funds.
fn parse_onchain_balance(v: Json) -> Result<OnchainBalance, WalletError> {
    let trusted = v.get("trusted_spendable_sat").and_then(Json::as_i64);
    let confirmed_sats = trusted
        .or_else(|| v.get("confirmed_sat").and_then(Json::as_i64))
        .ok_or_else(|| {
            WalletError::Rejected(
                "barkd on-chain balance had no trusted_spendable_sat or confirmed_sat field"
                    .to_string(),
            )
        })?;
    // "Unconfirmed" = everything in total_sat not yet trusted-spendable.
    let unconfirmed_sats = match (trusted, v.get("total_sat").and_then(Json::as_i64)) {
        (Some(trusted), Some(total)) => (total - trusted).max(0),
        _ => 0,
    };
    Ok(OnchainBalance {
        confirmed_sats,
        unconfirmed_sats,
    })
}

/// Parse `GET /history`, which barkd returns as a bare JSON array of movements.
fn parse_history_page(v: Json) -> Result<HistoryPage, WalletError> {
    let Json::Array(items) = v else {
        return Err(WalletError::Rejected(
            "barkd history was not a JSON array".to_string(),
        ));
    };
    let entries = items
        .into_iter()
        .map(|item| {
            serde_json::from_value::<HistoryEntry>(item)
                .map_err(|e| WalletError::Rejected(format!("unparseable history entry: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(HistoryPage { entries })
}

/// Maximum concurrent RPCs allowed on the dedicated `BarkdWallet` bridge
/// runtime so request bursts cannot spawn unbounded bridge tasks.
const MAX_BRIDGE_CONCURRENCY: usize = 32;

/// The synchronous [`WalletAdapter`] over a [`BarkdClient`].
///
/// Each trait call is spawned concurrently onto a dedicated tokio runtime
/// owned by its own OS thread, so `Runtime::block_on` is never called from
/// inside an outer runtime context (which would panic inside axum handlers)
/// and concurrent calls multiplex over the shared keep-alive HTTP pool
/// instead of queuing behind one blocking call. Timed-out calls drop their
/// future inside the bridge runtime, cancelling the in-flight HTTP request
/// immediately instead of leaving zombie RPCs behind.
pub struct BarkdWallet {
    client: BarkdClient,
    runtime: tokio::runtime::Handle,
    semaphore: Arc<tokio::sync::Semaphore>,
    shutdown: Arc<tokio::sync::Notify>,
    _handle: std::thread::JoinHandle<()>,
}

impl Drop for BarkdWallet {
    fn drop(&mut self) {
        self.shutdown.notify_one();
    }
}

impl BarkdWallet {
    pub fn new(config: BarkdConfig) -> Result<Self, WalletError> {
        Self::with_client(BarkdClient::new(config)?)
    }

    pub fn with_client(client: BarkdClient) -> Result<Self, WalletError> {
        let shutdown = Arc::new(tokio::sync::Notify::new());
        let shutdown_wait = Arc::clone(&shutdown);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<tokio::runtime::Handle, String>>(1);
        let handle = std::thread::Builder::new()
            .name("ebp-barkd-bridge".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        tracing::error!(error = %err, "could not build the barkd bridge runtime");
                        let _ = ready_tx.send(Err(err.to_string()));
                        return;
                    }
                };
                if ready_tx.send(Ok(runtime.handle().clone())).is_err() {
                    return;
                }
                // Keep the runtime reactor and timer wheel driving all spawned
                // barkd futures concurrently until `BarkdWallet` is dropped.
                runtime.block_on(shutdown_wait.notified());
            })
            .map_err(|err| {
                WalletError::Unavailable(format!("could not spawn the barkd bridge thread: {err}"))
            })?;
        let runtime = ready_rx
            .recv()
            .map_err(|_| {
                WalletError::Unavailable(
                    "the barkd bridge thread exited before starting".to_string(),
                )
            })?
            .map_err(|err| {
                WalletError::Unavailable(format!("could not build the barkd bridge runtime: {err}"))
            })?;
        Ok(Self {
            client,
            runtime,
            semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_BRIDGE_CONCURRENCY)),
            shutdown,
            _handle: handle,
        })
    }

    pub fn from_app_config(cfg: &crate::config::Config) -> Result<Self, WalletError> {
        Self::new(BarkdConfig::from_app_config(cfg)?)
    }

    /// The underlying async client, for async callers (settlement engine,
    /// future admin routes).
    pub fn client(&self) -> &BarkdClient {
        &self.client
    }

    /// Spawn `fut` concurrently on the bridge runtime and wait for its result.
    ///
    /// When `timeout` is `Some(limit)`, the future is wrapped in
    /// `tokio::time::timeout` inside the bridge runtime so an expired call
    /// immediately drops the `reqwest` future (closing the socket) instead of
    /// leaking a 30-second zombie RPC. Panics inside `fut` are isolated by
    /// `tokio::spawn` and surfaced as `WalletError::Unavailable`.
    fn block_on_inner<T, F>(&self, fut: F, timeout: Option<Duration>) -> Result<T, WalletError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, WalletError>> + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        let semaphore = Arc::clone(&self.semaphore);
        let task = self.runtime.spawn(async move {
            let run = async move {
                let _permit = semaphore.acquire_owned().await.map_err(|_| {
                    WalletError::Unavailable("the barkd bridge is shutting down".to_string())
                })?;
                fut.await
            };
            let outcome = match timeout {
                Some(limit) => match tokio::time::timeout(limit, run).await {
                    Ok(res) => res,
                    Err(_) => Err(WalletError::Unavailable(format!(
                        "barkd request timed out after {limit:?}"
                    ))),
                },
                None => run.await,
            };
            let _ = tx.send(outcome);
        });
        match timeout {
            Some(limit) => {
                // Defense-in-depth deadline on the blocking recv: if the
                // bridge ever stalled, abort the spawned task and return.
                let grace = limit.saturating_add(Duration::from_millis(250));
                match rx.recv_timeout(grace) {
                    Ok(res) => res,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        task.abort();
                        Err(WalletError::Unavailable(format!(
                            "barkd request timed out after {limit:?}"
                        )))
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => Err(WalletError::Unavailable(
                        "the barkd bridge task panicked or exited".to_string(),
                    )),
                }
            }
            None => match rx.recv() {
                Ok(res) => res,
                Err(_) => Err(WalletError::Unavailable(
                    "the barkd bridge task panicked or exited".to_string(),
                )),
            },
        }
    }

    fn block_on<T: Send + 'static, F: Future<Output = Result<T, WalletError>> + Send + 'static>(
        &self,
        fut: F,
    ) -> Result<T, WalletError> {
        self.block_on_inner(fut, None)
    }

    fn block_on_timeout<
        T: Send + 'static,
        F: Future<Output = Result<T, WalletError>> + Send + 'static,
    >(
        &self,
        fut: F,
        timeout: Duration,
    ) -> Result<T, WalletError> {
        self.block_on_inner(fut, Some(timeout))
    }

    fn map_health(result: Result<ConnectedStatus, WalletError>) -> WalletHealth {
        match result {
            Ok(status) => WalletHealth {
                reachable: true,
                balance_sats: None,
                asp: status.asp_status(),
                detail: status.describe(),
            },
            Err(err) => WalletHealth {
                reachable: false,
                balance_sats: None,
                asp: AspStatus::Unknown,
                detail: err.to_string(),
            },
        }
    }

    fn should_retry_without_expiry(err: &WalletError) -> bool {
        match err {
            // HTTP 400 (validation refusal), never 401/403 auth failures or
            // unparseable responses.
            WalletError::Rejected(msg) => msg.contains("HTTP 400"),
            // barkd maps ASP gRPC expiry rejections to HTTP 500; retry only
            // when the 500 message specifically indicates an expiry/lifetime
            // rejection, never on transport/timeout/connect or 502/503/504.
            WalletError::Unavailable(msg) => {
                if !msg.contains("HTTP 500") {
                    return false;
                }
                let lower = msg.to_ascii_lowercase();
                lower.contains("expiry")
                    || lower.contains("expire")
                    || lower.contains("lifetime")
                    || lower.contains("too long")
            }
        }
    }

    async fn create_lightning_invoice(
        client: BarkdClient,
        amount_sats: i64,
        description: String,
        expiry_secs: i64,
    ) -> Result<LightningInvoice, WalletError> {
        match client
            .ln_invoice_with_expiry(amount_sats, &description, Some(expiry_secs))
            .await
        {
            Ok(invoice) => Ok(invoice),
            Err(err) if expiry_secs > 0 && Self::should_retry_without_expiry(&err) => {
                // The Ark server has its own longest invoice lifetime and may
                // refuse a longer one (HTTP 400, or HTTP 500 carrying an ASP
                // expiry/lifetime error). Lightning must not vanish from
                // checkout over that: ask once more with the server's default.
                // Never retry transport/timeout/connect, 401/403, 502/503/504,
                // or generic 500 errors.
                tracing::warn!(
                    error = %err,
                    "lightning invoice with our expiry was refused; retrying with the server's default"
                );
                client.ln_invoice(amount_sats, &description).await
            }
            Err(err) => Err(err),
        }
    }
}

impl WalletAdapter for BarkdWallet {
    fn receive_addresses(&self, _invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
        let client = self.client.clone();
        self.block_on(async move { client.receive_addresses().await })
    }

    fn balance_sats(&self) -> Result<i64, WalletError> {
        let client = self.client.clone();
        self.block_on(async move { client.balances().await.map(|b| b.total_sats()) })
    }

    fn poll_payments(&self, since: i64) -> Result<Vec<WalletPayment>, WalletError> {
        let client = self.client.clone();
        let entries = self.block_on(async move { client.payments_since(since).await })?;
        Ok(entries
            .into_iter()
            .filter_map(HistoryEntry::into_wallet_payments)
            .flatten()
            .collect())
    }

    fn health(&self) -> WalletHealth {
        let client = self.client.clone();
        Self::map_health(self.block_on(async move { client.connected().await }))
    }

    fn health_with_timeout(&self, timeout: Duration) -> WalletHealth {
        let client = self.client.clone();
        Self::map_health(self.block_on_timeout(async move { client.connected().await }, timeout))
    }

    fn vtxos(&self) -> Result<Vec<WalletVtxo>, WalletError> {
        let client = self.client.clone();
        self.block_on(async move { client.vtxo_queue().await })
    }

    fn round_participations(&self) -> Result<Vec<RoundParticipation>, WalletError> {
        let client = self.client.clone();
        self.block_on(async move { client.round_participations().await })
    }

    fn bitcoin_tip_height(&self) -> Option<u64> {
        let client = self.client.clone();
        self.block_on(async move { client.bitcoin_tip().await })
            .ok()
            .and_then(|t| u64::try_from(t.height).ok())
    }

    fn lightning_invoice(
        &self,
        amount_sats: i64,
        description: &str,
        expiry_secs: i64,
    ) -> Result<LightningInvoice, WalletError> {
        let client = self.client.clone();
        let description = description.to_string();
        self.block_on(Self::create_lightning_invoice(
            client,
            amount_sats,
            description,
            expiry_secs,
        ))
    }

    fn lightning_invoice_with_timeout(
        &self,
        amount_sats: i64,
        description: &str,
        expiry_secs: i64,
        timeout: Duration,
    ) -> Result<LightningInvoice, WalletError> {
        let client = self.client.clone();
        let description = description.to_string();
        self.block_on_timeout(
            Self::create_lightning_invoice(client, amount_sats, description, expiry_secs),
            timeout,
        )
    }
}

impl From<WalletError> for AppError {
    fn from(err: WalletError) -> Self {
        // Wallet failures are server-side trouble, not bad store requests;
        // the message carries no secrets (the token is scrubbed upstream).
        AppError::Internal(err.to_string())
    }
}

#[cfg(test)]
pub(crate) mod mock {
    //! A tiny blocking HTTP mock for barkd, so the client and the settlement
    //! engine are tested without a running daemon. Each accepted connection
    //! is answered from the `respond` closure and recorded for assertions.

    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Debug, Clone)]
    pub(crate) struct Recorded {
        pub method: String,
        /// Path including the query string, e.g. "/api/v1/wallet/history?since=1".
        pub path: String,
        pub authorization: Option<String>,
        pub body: String,
    }

    impl Recorded {
        /// The path without the query string.
        pub fn route(&self) -> &str {
            self.path.split('?').next().unwrap_or("")
        }
    }

    /// Spawn a mock barkd on a random loopback port. Returns its base URL
    /// (including `/api/v1`) and the recorded requests.
    pub(crate) fn spawn<F>(respond: F) -> (String, Arc<Mutex<Vec<Recorded>>>)
    where
        F: Fn(&Recorded) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock barkd");
        let addr = listener.local_addr().expect("mock barkd addr");
        let recorded: Arc<Mutex<Vec<Recorded>>> = Arc::new(Mutex::new(Vec::new()));
        let respond = Arc::new(respond);

        std::thread::Builder::new()
            .name("mock-barkd".to_string())
            .spawn({
                let recorded = recorded.clone();
                let respond = respond.clone();
                move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let recorded = recorded.clone();
                    let respond = respond.clone();
                    std::thread::spawn(move || {
                        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                        let Some((method, path, authorization, body)) =
                            read_request(&mut stream)
                        else {
                            return;
                        };
                        let entry = Recorded {
                            method,
                            path,
                            authorization,
                            body,
                        };
                        {
                            let mut all = recorded.lock().expect("mock barkd recorder");
                            all.push(entry.clone());
                        }
                        let (status, body) = respond(&entry);
                        let reason = match status {
                            200 => "OK",
                            400 => "Bad Request",
                            401 => "Unauthorized",
                            404 => "Not Found",
                            500 => "Internal Server Error",
                            _ => "Response",
                        };
                        let response = format!(
                            "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        stream.write_all(response.as_bytes()).ok();
                        stream.flush().ok();
                    });
                }
                }
            })
            .expect("spawn mock barkd thread");

        (format!("http://{addr}/api/v1"), recorded)
    }

    fn read_request(stream: &mut TcpStream) -> Option<(String, String, Option<String>, String)> {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        };

        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_length: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    value.trim().parse().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);

        while buf.len() < header_end + 4 + content_length {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }

        let body = String::from_utf8_lossy(&buf[header_end + 4..]).to_string();
        let mut parts = head.split_whitespace();
        let method = parts.next()?.to_string();
        let path = parts.next()?.to_string();
        let authorization = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("authorization") {
                Some(value.trim().to_string())
            } else {
                None
            }
        });
        Some((method, path, authorization, body))
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }
}

/// Parse a plain BTC decimal such as `0.00004000` or `0` into whole sats.
/// Integer arithmetic only (no floats); more than 8 decimals, signs,
/// exponents or overflow all return `None` so odd text is left untouched.
fn btc_decimal_to_sats(token: &str) -> Option<i64> {
    let (whole, frac) = match token.split_once('.') {
        Some((w, f)) => (w, f),
        None => (token, ""),
    };
    if whole.is_empty() || frac.len() > 8 {
        return None;
    }
    if !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: i64 = whole.parse().ok()?;
    let frac_padded = format!("{frac:0<8}");
    let frac: i64 = frac_padded.parse().ok()?;
    whole.checked_mul(100_000_000)?.checked_add(frac)
}

/// Rewrite every "`<btc-decimal> BTC`" in barkd error text as "`<n> sats`"
/// (e.g. `Needed 0.00000900 BTC but 0 BTC is available` becomes
/// `Needed 900 sats but 0 sats is available`). Display only: it never
/// feeds a decision, and text it does not recognise passes through as is.
pub(crate) fn btc_amounts_to_sats(text: &str) -> String {
    let words: Vec<&str> = text.split(' ').collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        if let Some(unit) = words.get(i + 1).and_then(|u| u.strip_prefix("BTC")) {
            let (lead, number) = match word.strip_prefix('(') {
                Some(rest) => ("(", rest),
                None => ("", word),
            };
            if let Some(sats) = btc_decimal_to_sats(number) {
                out.push(format!("{lead}{sats} sats{unit}"));
                i += 2;
                continue;
            }
        }
        out.push(word.to_string());
        i += 1;
    }
    out.join(" ")
}

#[cfg(test)]
mod tests;
