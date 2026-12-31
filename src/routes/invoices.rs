use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::auth::{OwnerAuth, StoreAuth};
use crate::error::AppError;
use crate::invoice::{self, NewInvoice};
use crate::models::{Invoice, InvoiceStatus};
use crate::rates::fiat_to_sats;
use crate::routes::AppState;
use crate::util::{new_id, now_unix, to_rfc3339};

#[derive(Debug, Deserialize)]
pub struct FiatAmount {
    pub currency: String,
    pub amount: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateInvoiceRequest {
    pub order_id: Option<String>,
    pub fiat: Option<FiatAmount>,
    pub sats: Option<i64>,
    pub expiry_minutes: Option<i64>,
    /// Where the checkout page's "back to the shop" link goes (http/https).
    pub return_url: Option<String>,
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct InvoiceResponse {
    pub id: String,
    pub status: InvoiceStatus,
    pub amount_sats: i64,
    pub paid_sats: i64,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub rate: Option<String>,
    pub rate_source: Option<String>,
    pub rate_locked_at: Option<String>,
    pub checkout_url: String,
    pub ark_address: String,
    /// BOLT11 invoice from the ASP's Lightning gateway, when one exists.
    pub lightning_invoice: Option<String>,
    /// Estimated Lightning gateway fee for this invoice, in sats, fetched
    /// from the ASP's live fee table at creation time. `null` when LN
    /// receive is off or the fee could not be determined — never guessed.
    /// The fee is the PAYER's: the customer's wallet sends amount + fee
    /// (drill 2026-11-01: 5,020 sent for a 5,000-sat invoice,
    /// `offchain_fee_sat: 20` on the payer, 0 on the payee), so the payee
    /// receives the full invoice amount — never deducted from the payout.
    pub lightning_fee_estimate_sat: Option<i64>,
    pub expires_at: String,
    pub created_at: String,
    pub paid_at: Option<String>,
    pub order_id: Option<String>,
    pub metadata: serde_json::Value,
    /// Non-capability buyer receipt reference (`RCPT-XXXXXXXX`) when a receipt
    /// has been issued for this paid invoice (additive).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_ref: Option<String>,
    /// Decrypted opt-in Pay Page buyer fulfillment contact (owner dashboard only;
    /// never populated for shop API keys).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buyer_contact: Option<crate::pay_links::BuyerContact>,
}

fn to_response(
    invoice: &Invoice,
    config: &crate::config::Config,
    lightning_invoice: Option<String>,
) -> InvoiceResponse {
    let base_url = config.public_base_url.as_str();
    let metadata = serde_json::from_str(&invoice.metadata_json)
        .unwrap_or_else(|_| serde_json::Value::Object(Default::default()));

    InvoiceResponse {
        id: invoice.id.clone(),
        status: invoice.status,
        amount_sats: invoice.amount_sats,
        paid_sats: invoice.paid_sats,
        fiat_currency: invoice.fiat_currency.clone(),
        fiat_amount: invoice.fiat_amount.clone(),
        rate: invoice.rate.clone(),
        rate_source: invoice.rate_source.clone(),
        rate_locked_at: invoice.rate_locked_at.map(to_rfc3339),
        checkout_url: format!("{}/i/{}", base_url.trim_end_matches('/'), invoice.id),
        ark_address: invoice.ark_address.clone(),
        lightning_invoice,
        lightning_fee_estimate_sat: metadata
            .get("lightning_fee_estimate_sat")
            .and_then(|value| value.as_i64()),
        expires_at: to_rfc3339(invoice.expires_at),
        created_at: to_rfc3339(invoice.created_at),
        paid_at: invoice.paid_at.map(to_rfc3339),
        order_id: invoice.order_id.clone(),
        metadata,
        receipt_ref: None,
        buyer_contact: None,
    }
}

/// Lightning receive fee table on the ASP gateway. GET.
///
/// The pinned OpenAPI documents this endpoint (required query `amount_sat`;
/// response `gross_amount_sat`, `fee_sat`, `net_amount_sat`, `vtxos_spent`),
/// and scripts/check_barkd_contract.py checks it. The response is still
/// parsed defensively (see [`parse_lightning_fee_estimate`]): an
/// unrecognised shape yields `None` (shown as "fee unknown"), never a
/// guess. This lives here rather than on `BarkdClient` so the invoice
/// route stays self-contained until the async `WalletAdapter` migration
/// (plan task 4) gives it a natural home.
const PATH_LN_RECEIVE_FEES: &str = "/fees/lightning/receive";

const MAX_ORDER_ID_LEN: usize = 128;
const MAX_METADATA_BYTES: usize = 4096;
const MAX_RETURN_URL_LEN: usize = 2048;

/// A return link must be a plain http(s) URL with a real host, no spaces,
/// control characters, backslashes, or embedded userinfo (`user@host`).
/// Checked when an invoice or payment link is created AND again when the
/// checkout page is served, so nothing else (`javascript:`, `data:`,
/// `https://legit.com\@evil.com`) can ride along.
pub fn valid_return_url(u: &str) -> bool {
    if u.len() > MAX_RETURN_URL_LEN
        || u.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return false;
    }
    let Some(after) = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = after.split(['/', '?', '#']).next().unwrap_or(after);
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(u) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host().is_some()
        && parsed.port() != Some(0)
        && parsed.username().is_empty()
        && parsed.password().is_none()
}

/// Ask barkd for the ASP gateway's Lightning receive fee for `amount_sats`.
/// Best effort: any transport or HTTP failure is logged (without secrets)
/// and yields `None` — the checkout stays usable over Ark.
/// One shared client for the fee lookup (connection reuse) with a short
/// timeout: it runs inline in invoice creation and is best effort, so a slow
/// barkd must not add more than a few seconds (R11).
fn fee_client() -> Option<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(3))
                .build()
                .ok()
        })
        .as_ref()
}

pub(crate) async fn fetch_lightning_fee_estimate(
    config: &crate::config::Config,
    amount_sats: i64,
) -> Option<i64> {
    let token = config.barkd_token.as_deref()?;

    let url = format!(
        "{}{}",
        config.barkd_url.trim_end_matches('/'),
        PATH_LN_RECEIVE_FEES
    );
    let client = fee_client()?;

    let mut header = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    header.set_sensitive(true);

    let response = client
        .get(&url)
        .query(&[("amount_sat", amount_sats.to_string())])
        .header(reqwest::header::AUTHORIZATION, header)
        .send()
        .await
        .ok()?;

    if !response.status().is_success() {
        tracing::warn!(status = %response.status(), "lightning fee table unavailable");
        return None;
    }

    match response.json::<serde_json::Value>().await {
        Ok(body) => parse_lightning_fee_estimate(&body, amount_sats),
        Err(err) => {
            tracing::warn!(error = %err, "lightning fee table was not valid JSON");
            None
        }
    }
}

/// Pull a sats fee estimate for `amount_sats` out of the fee-table JSON.
/// Recognised shapes (`fee_sat` is the documented one; the rest are tolerated until the signet drill):
/// Upper bound for a quoted Lightning receive fee (0.1 BTC). Anything larger
/// indicates a broken or hostile daemon response and falls back to Ark-only.
pub(crate) const MAX_LIGHTNING_FEE_ESTIMATE_SAT: i64 = 10_000_000;

/// Compute the Lightning invoice amount (`amount_sats + fee_sat`) with checked
/// arithmetic and an upper bound so a bogus fee can never overflow or wrap negative.
pub(crate) fn checked_lightning_amount(amount_sats: i64, fee_sat: i64) -> Option<i64> {
    if amount_sats <= 0 || !(0..=MAX_LIGHTNING_FEE_ESTIMATE_SAT).contains(&fee_sat) {
        return None;
    }
    let total = amount_sats.checked_add(fee_sat)?;
    (total <= crate::invoice::MAX_INVOICE_SATS).then_some(total)
}

///   {"fee_sat": 12} | {"fee_sats": 12} | {"fee": 12}
///   {"fees": {"receive": 12}} | {"fees": {"fee_sat": 12}}
///   {"fee_percent": 0.5}  → ceil(amount × percent / 100)
/// Anything else → `None`.
fn parse_lightning_fee_estimate(body: &serde_json::Value, amount_sats: i64) -> Option<i64> {
    fn as_sats(value: &serde_json::Value) -> Option<i64> {
        let sats = value
            .as_i64()
            .or_else(|| {
                value
                    .as_f64()
                    .filter(|f| {
                        f.is_finite() && *f >= 0.0 && *f <= MAX_LIGHTNING_FEE_ESTIMATE_SAT as f64
                    })
                    .map(|fee| fee as i64)
            })?
            .max(0);
        (sats <= MAX_LIGHTNING_FEE_ESTIMATE_SAT).then_some(sats)
    }

    for key in ["fee_sat", "fee_sats", "fee"] {
        if let Some(fee) = body.get(key).and_then(as_sats) {
            return Some(fee);
        }
    }

    if let Some(fees) = body.get("fees") {
        for key in ["receive", "fee_sat", "fee_sats"] {
            if let Some(fee) = fees.get(key).and_then(as_sats) {
                return Some(fee);
            }
        }
    }

    if let Some(percent) = body.get("fee_percent").and_then(|value| value.as_f64()) {
        if percent.is_finite() && percent >= 0.0 {
            let estimate = (amount_sats as f64 * percent / 100.0).ceil();
            if estimate.is_finite()
                && estimate >= 0.0
                && estimate <= MAX_LIGHTNING_FEE_ESTIMATE_SAT as f64
            {
                return Some(estimate as i64);
            }
        }
    }

    None
}

#[cfg(test)]
mod lightning_fee_tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn fee_estimate_parses_known_shapes() {
        let cases = [
            (r#"{"fee_sat": 12}"#, Some(12i64)),
            (r#"{"fee_sats": 12}"#, Some(12)),
            (r#"{"fee": 12}"#, Some(12)),
            (r#"{"fees": {"receive": 12}}"#, Some(12)),
            (r#"{"fees": {"fee_sat": 12}}"#, Some(12)),
            (r#"{"fee_percent": 0.5}"#, Some(250)), // 0.5% of 50_000
        ];
        for (body, expected) in cases {
            let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(
                parse_lightning_fee_estimate(&parsed, 50_000),
                expected,
                "body: {body}"
            );
        }
    }

    #[test]
    fn fuzz_fee_estimate_never_panics_and_never_returns_negative_fee() {
        use crate::fuzz::{cases, Rng};
        use serde_json::{Map, Number, Value};

        fn random_value(rng: &mut Rng, depth: u32) -> Value {
            let kind = rng.below(if depth > 0 { 8 } else { 6 });
            match kind {
                0 => Value::Null,
                1 => Value::Bool(rng.below(2) == 0),
                2 => Value::Number(match rng.below(5) {
                    0 => 0.into(),
                    1 => i64::MIN.into(),
                    2 => i64::MAX.into(),
                    3 => u64::MAX.into(),
                    _ => (rng.next() as i64).into(),
                }),
                3 => Value::Number(
                    Number::from_f64(match rng.below(5) {
                        0 => 0.0,
                        1 => -1.0,
                        2 => f64::MAX,
                        3 => f64::MIN_POSITIVE,
                        _ => (rng.next() % 10_000_000) as f64 / 100.0,
                    })
                    .unwrap(),
                ),
                4 => Value::String(match rng.below(4) {
                    0 => "fee_sat".into(),
                    1 => "fees".into(),
                    2 => "fee_percent".into(),
                    _ => String::from_utf8_lossy(&rng.bytes(8)).to_string(),
                }),
                5 => Value::Array(
                    (0..rng.below(3))
                        .map(|_| random_value(rng, depth.saturating_sub(1)))
                        .collect(),
                ),
                _ => {
                    let mut m = Map::new();
                    let keys = [
                        "fee_sat",
                        "fee_sats",
                        "fee",
                        "fees",
                        "receive",
                        "fee_percent",
                    ];
                    for _ in 0..rng.below(5) {
                        let k = keys[rng.below(keys.len() as u64) as usize];
                        m.insert(k.into(), random_value(rng, depth - 1));
                    }
                    Value::Object(m)
                }
            }
        }

        for case in 0..cases(3_000) {
            let mut rng = Rng::for_case(0xFEE, case);
            let value = random_value(&mut rng, 2);
            let amount = match rng.below(6) {
                0 => i64::MIN,
                1 => -1,
                2 => 0,
                3 => 1,
                4 => i64::MAX,
                _ => rng.next() as i64,
            };
            if let Some(fee) = parse_lightning_fee_estimate(&value, amount) {
                assert!(
                    (0..=MAX_LIGHTNING_FEE_ESTIMATE_SAT).contains(&fee),
                    "case {case}: value={value} amount={amount} fee={fee}"
                );
            }
        }
        // Explicit percent edges: invalid shapes and out-of-bounds fees leave no estimate.
        let neg = serde_json::json!({"fee_percent": 1.0});
        assert_eq!(parse_lightning_fee_estimate(&neg, -1_000), None);
        assert_eq!(parse_lightning_fee_estimate(&neg, i64::MAX), None);
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_percent": -0.0}), 1_000),
            Some(0)
        );
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_sat": -5}), 1_000),
            Some(0)
        );
    }

    #[test]
    fn fee_estimate_is_none_for_unknown_shapes() {
        for body in [
            r#"{}"#,
            r#"{"min": 1000}"#,
            r#"{"fee_percent": -1}"#,
            r#"{"fee": "cheap"}"#,
        ] {
            let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(
                parse_lightning_fee_estimate(&parsed, 50_000),
                None,
                "body: {body}"
            );
        }
    }

    #[test]
    fn fee_estimate_enforces_float_and_negative_percent_boundaries() {
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_sat": 0.0}), 50_000),
            Some(0)
        );
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_sat": 12.5}), 50_000),
            Some(12)
        );
        assert_eq!(
            parse_lightning_fee_estimate(
                &serde_json::json!({"fee_sat": MAX_LIGHTNING_FEE_ESTIMATE_SAT as f64}),
                50_000
            ),
            Some(MAX_LIGHTNING_FEE_ESTIMATE_SAT)
        );
        // Negative or above-cap floats must return None (not clamp to 0 or truncate into range).
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_sat": -1.5}), 50_000),
            None
        );
        assert_eq!(
            parse_lightning_fee_estimate(
                &serde_json::json!({"fee_sat": (MAX_LIGHTNING_FEE_ESTIMATE_SAT as f64) + 0.5}),
                50_000
            ),
            None
        );
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_sat": 1e20}), 50_000),
            None
        );
        // Negative percent must be rejected even when amount_sats is 0 or negative.
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_percent": -1.0}), 0),
            None
        );
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_percent": -1.0}), -1_000),
            None
        );
    }

    #[test]
    fn fee_estimate_is_fetched_from_mock_barkd_over_http() {
        // Mock barkd: one GET, one canned fee table, then done.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            let mut buf = [0u8; 4096];
            while !request.contains("\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            assert!(
                request.starts_with("GET /api/v1/fees/lightning/receive"),
                "unexpected request: {request}"
            );
            let body = r#"{"fee_sat": 12}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let config = crate::config::Config {
            barkd_url: format!("http://127.0.0.1:{port}/api/v1"),
            barkd_token: Some("test-token".to_string()),
            ..crate::config::Config::default()
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let fee = runtime.block_on(fetch_lightning_fee_estimate(&config, 50_000));

        assert_eq!(fee, Some(12));
        server.join().unwrap();
    }

    #[test]
    fn fee_estimate_is_none_without_a_token() {
        let config = crate::config::Config::default();
        assert!(config.barkd_token.is_none());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert_eq!(
            runtime.block_on(fetch_lightning_fee_estimate(&config, 50_000)),
            None
        );
    }
}

/// Orders (store + order id) that are being turned into a payment request
/// right now. A shop that double-clicks "Pay" or retries after a timeout sends
/// the same order twice within moments; without this both could pass the
/// "is there already one?" look-up before either had saved its invoice, and
/// the customer would get two. Single server process, so a lock in memory is
/// enough (EBP runs one process with one database connection).
static ORDERS_IN_PROGRESS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

/// Held from the look-up to the end of creating the request; releases the
/// order when dropped (also if the request fails or is cancelled).
struct OrderInProgress(String);

impl Drop for OrderInProgress {
    fn drop(&mut self) {
        if let Some(set) = ORDERS_IN_PROGRESS.get() {
            set.lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.0);
        }
    }
}

/// Wait (at most about 20 seconds) until no other request is working on this
/// same order, then claim it. Gives up with a plain "try again" instead of
/// letting two requests run side by side.
async fn claim_order(store_id: &str, order_id: &str) -> Result<OrderInProgress, AppError> {
    let key = format!("{store_id}\u{0}{order_id}");
    let set = ORDERS_IN_PROGRESS.get_or_init(Default::default);
    for _ in 0..200 {
        let claimed = set
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        if claimed {
            return Ok(OrderInProgress(key));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(AppError::Conflict(
        "This payment is still being set up. Please try again in a moment.".into(),
    ))
}

/// Best-effort Lightning invoice creation timeout during checkout.
/// A hung ASP/Lightning gateway must degrade cleanly to Ark-only `201 Created`
/// within a few seconds instead of stalling checkout into the 60s request timeout.
pub(crate) const LIGHTNING_INVOICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Best-effort Lightning invoice creation with a bounded timeout and clean
/// cancellation on async-backed adapters (plus an outer timeout guard for custom
/// synchronous adapters).
pub(crate) async fn create_lightning_invoice_bounded(
    wallet: std::sync::Arc<dyn crate::wallet::WalletAdapter>,
    amount_sats: i64,
    description: String,
    expiry_secs: i64,
    timeout: std::time::Duration,
) -> Result<crate::wallet::LightningInvoice, crate::wallet::WalletError> {
    match tokio::time::timeout(
        timeout.saturating_add(std::time::Duration::from_millis(250)),
        tokio::task::spawn_blocking(move || {
            wallet.lightning_invoice_with_timeout(amount_sats, &description, expiry_secs, timeout)
        }),
    )
    .await
    {
        Ok(Ok(res)) => res,
        Ok(Err(e)) => Err(crate::wallet::WalletError::Unavailable(format!(
            "wallet task failed: {e}"
        ))),
        Err(_) => Err(crate::wallet::WalletError::Unavailable(format!(
            "lightning invoice timed out after {timeout:?}"
        ))),
    }
}

pub async fn create(
    State(state): State<AppState>,
    auth: StoreAuth,
    Json(req): Json<CreateInvoiceRequest>,
) -> Result<(StatusCode, Json<InvoiceResponse>), AppError> {
    // The owner's "pause new payments" switch (added because of PHP2Shell, which
    // can take over a PHP shop). Payment requests already made keep working;
    // only new ones are refused.
    if state.db.call(|c| crate::shopkey::is_paused(c)).await? {
        return Err(AppError::Conflict(
            "Bitcoin payments are paused by the shop owner. Please try another way to pay.".into(),
        ));
    }
    // How fast one shop key may ask for new payment requests. A stolen key
    // then cannot flood the server (each request also asks the wallet for
    // fresh addresses).
    if !crate::ratelimit::allow_keyed(
        state.config.invoice_rate_limit_per_min,
        &auth.store.id,
        crate::util::now_unix(),
    ) {
        return Err(AppError::TooManyRequests(
            "Too many payment requests in a minute. Please try again shortly.".into(),
        ));
    }
    if req.fiat.is_some() && req.sats.is_some() {
        return Err(AppError::BadRequest(
            "provide either `fiat` or `sats`, not both".into(),
        ));
    }

    let expiry_minutes = req
        .expiry_minutes
        .unwrap_or(state.config.default_expiry_minutes);

    if expiry_minutes < 1 || expiry_minutes > state.config.max_expiry_minutes {
        return Err(AppError::BadRequest(format!(
            "expiry_minutes must be between 1 and {}",
            state.config.max_expiry_minutes
        )));
    }

    let (amount_sats, fiat_currency, fiat_amount, rate, rate_source, rate_locked_at) =
        match (&req.fiat, req.sats) {
            (Some(fiat), None) => {
                let parsed: f64 = fiat.amount.trim().parse().map_err(|_| {
                    AppError::BadRequest("fiat.amount must be a decimal string".into())
                })?;
                let quote = state.rates.quote(&fiat.currency)?;
                let sats = fiat_to_sats(parsed, quote.fiat_per_btc)?;
                (
                    sats,
                    Some(quote.currency),
                    Some(fiat.amount.trim().to_string()),
                    Some(format!("{:.2}", quote.fiat_per_btc)),
                    Some(quote.source),
                    Some(quote.quoted_at),
                )
            }
            (None, Some(sats)) => {
                if sats <= 0 {
                    return Err(AppError::BadRequest(
                        "sats must be greater than zero".into(),
                    ));
                }
                // Upper bound = the entire bitcoin money supply in sats;
                // anything above is a typo, not an invoice.
                if sats > crate::invoice::MAX_INVOICE_SATS {
                    return Err(AppError::BadRequest(
                        "sats is out of the supported range".into(),
                    ));
                }
                (sats, None, None, None, None, None)
            }
            (None, None) => {
                return Err(AppError::BadRequest(
                    "provide either `fiat` or `sats`".into(),
                ))
            }
            (Some(_), Some(_)) => unreachable!("guarded above"),
        };

    // The server's own largest payment request (EBP_MAX_INVOICE_SATS).
    if amount_sats > state.config.max_invoice_sats {
        return Err(AppError::BadRequest(format!(
            "This payment is larger than this server accepts ({} sats). The server owner can raise the limit (EBP_MAX_INVOICE_SATS).",
            state.config.max_invoice_sats
        )));
    }

    // R11: bound free-form inputs (the 64 KB body cap is the only other limit).
    if req
        .order_id
        .as_deref()
        .is_some_and(|o| o.len() > MAX_ORDER_ID_LEN)
    {
        return Err(AppError::BadRequest(format!(
            "order_id must be at most {MAX_ORDER_ID_LEN} bytes"
        )));
    }
    if req
        .return_url
        .as_deref()
        .is_some_and(|u| !valid_return_url(u))
    {
        return Err(AppError::BadRequest(
            "return_url must be an http:// or https:// address".into(),
        ));
    }
    if req
        .metadata
        .as_ref()
        .is_some_and(|m| m.to_string().len() > MAX_METADATA_BYTES)
    {
        return Err(AppError::BadRequest(format!(
            "metadata must serialize to at most {MAX_METADATA_BYTES} bytes"
        )));
    }

    // IDEMPOTENCY (beta hardening): a retry for the same `order_id` with the
    // same amount returns the existing open invoice (200 OK) instead of
    // minting a new one. "Same amount" = same fiat amount+currency for fiat
    // requests (the sats figure drifts with the rate), same sats otherwise.
    // A changed amount creates a new invoice; the old one simply expires.
    // The order is claimed for the whole creation, so a second request for the
    // same order waits here and then finds the invoice this one made.
    let _order_claim = match req.order_id.as_deref().filter(|o| !o.trim().is_empty()) {
        Some(order_id) => Some(claim_order(&auth.store.id, order_id).await?),
        None => None,
    };
    if let Some(order_id) = req.order_id.clone().filter(|o| !o.trim().is_empty()) {
        let store_id = auth.store.id.clone();
        let existing = state
            .db
            .call(move |conn| invoice::find_open_by_order_id(conn, &store_id, &order_id))
            .await?;
        if let Some(existing) = existing {
            let same_amount = match (&req.fiat, req.sats) {
                (Some(fiat), None) => {
                    existing.fiat_currency.as_deref().map(str::to_uppercase)
                        == Some(fiat.currency.trim().to_uppercase())
                        && existing.fiat_amount.as_deref() == Some(fiat.amount.trim())
                }
                _ => existing.fiat_currency.is_none() && existing.amount_sats == amount_sats,
            };
            if same_amount {
                let invoice_id = existing.id.clone();
                let lightning_invoice = state
                    .db
                    .call(move |conn| invoice::get_lightning_invoice(conn, &invoice_id))
                    .await?;
                let response = to_response(&existing, &state.config, lightning_invoice);
                return Ok((StatusCode::OK, Json(response)));
            }
        }
    }

    // Metadata carries the store's own key/value data plus internal server
    // markers (`test`, `lightning_fee_estimate_sat`, `return_url`). Reject
    // non-object metadata before touching barkd so invalid requests never mint
    // an address or query the fee table.
    let mut metadata = match req.metadata.clone() {
        None | Some(serde_json::Value::Null) => serde_json::Value::Object(serde_json::Map::new()),
        Some(obj @ serde_json::Value::Object(_)) => obj,
        Some(_) => {
            return Err(AppError::BadRequest(
                "metadata must be a JSON object".into(),
            ));
        }
    };

    let invoice_id = new_id("inv");
    let now = now_unix();

    // BARK INTEGRATION: Phase 1 derives these from the Bark wallet.
    //
    // The wallet adapter is synchronous (barkd = blocking HTTP bridge), so it
    // runs on the blocking pool, never on an async worker (beta hardening).
    let fresh_addresses = || {
        let wallet = state.wallet.clone();
        let id = invoice_id.clone();
        async move {
            tokio::task::spawn_blocking(move || wallet.receive_addresses(&id))
                .await
                .map_err(|e| AppError::Internal(format!("wallet task failed: {e}")))?
                .map_err(|e| AppError::Internal(format!("wallet unavailable: {e}")))
        }
    };

    // Lightning gateway fee (Phase 1 close-out): fetched from the ASP's
    // live fee table at invoice time when LN receive is on. Run concurrently
    // with the first Ark address derivation so LN-enabled checkouts avoid an
    // extra serial round trip. Best effort — an unavailable or unrecognised
    // fee is reported as `null`, never guessed, and never blocks checkout.
    let (lightning_fee_estimate_sat, first_addresses) = tokio::join!(
        async {
            if state.config.lightning_receive_enabled {
                fetch_lightning_fee_estimate(&state.config, amount_sats).await
            } else {
                None
            }
        },
        fresh_addresses(),
    );
    let mut first_addresses = Some(first_addresses?);

    if let Some(fields) = metadata.as_object_mut() {
        // Reserved keys are server-set: a shop must never forge `test`,
        // `lightning_fee_estimate_sat`, `return_url`, `est_price` (accounting
        // estimate), or Pay Page metadata.
        for key in [
            "test",
            "lightning_fee_estimate_sat",
            "return_url",
            "est_price",
            "pay_link_id",
            "pay_link_slug",
            "pay_link_title",
            "pay_link_qty",
            "pay_link_cart",
            "pay_link_track_order",
            "pay_link_had_contact",
            "pay_link_custom_return",
            "pay_link_shipping_amount",
            "pay_link_shipping_currency",
            "pay_link_answers",
            "customer_note",
        ] {
            fields.remove(key);
        }
        if let Some(u) = req.return_url.as_deref() {
            fields.insert("return_url".to_string(), serde_json::Value::from(u));
        }
        if state.config.mode == "test" {
            fields.insert("test".to_string(), serde_json::Value::Bool(true));
        }
    }
    let metadata_json = metadata.to_string();

    // Two open payment requests must never share an address (a payment could
    // be credited to the wrong order). Check and insert in one transaction so
    // two concurrent creations cannot claim the same address; if the wallet
    // repeats an in-use address, ask once more, then refuse.
    let mut inserted: Option<crate::models::Invoice> = None;
    for attempt in 0..2 {
        let addresses = match first_addresses.take() {
            Some(addr) => addr,
            None => fresh_addresses().await?,
        };
        let new_invoice = NewInvoice {
            id: invoice_id.clone(),
            store_id: auth.store.id.clone(),
            order_id: req.order_id.clone(),
            amount_sats,
            fiat_currency: fiat_currency.clone(),
            fiat_amount: fiat_amount.clone(),
            rate: rate.clone(),
            rate_source: rate_source.clone(),
            rate_locked_at,
            ark_address: addresses.ark_address,
            expires_at: now + expiry_minutes * 60,
            confs_required: 1,
            metadata_json: metadata_json.clone(),
        };
        let maybe = state
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                if invoice::ark_address_in_use(&tx, &new_invoice.ark_address)? {
                    return Ok(None);
                }
                let inv = invoice::insert_with_cap(
                    &tx,
                    &new_invoice,
                    invoice::MAX_OPEN_INVOICES,
                    invoice::MAX_OPEN_INVOICES_PER_STORE,
                )?;
                tx.commit()?;
                Ok(Some(inv))
            })
            .await?;
        if let Some(inv) = maybe {
            inserted = Some(inv);
            break;
        }
        if attempt == 1 {
            return Err(AppError::Unavailable(
                "The wallet could not give a new payment address just now. Please try again in a moment.".into(),
            ));
        }
        tracing::warn!("the wallet repeated a payment address that is still in use; asking again");
    }
    let mut invoice = inserted.ok_or_else(|| {
        AppError::Unavailable(
            "The wallet could not give a new payment address just now. Please try again in a moment."
                .into(),
        )
    })?;

    // Lightning receive (Phase 1): ask the wallet for an LN invoice through
    // the ASP's gateway. Best effort — when the gateway is unavailable or hung
    // the checkout degrades cleanly to Ark-only within `LIGHTNING_INVOICE_TIMEOUT`.
    // Lightning is offered only when the Ark server's receive fee is known:
    // the invoice must ask for the order amount plus that fee, or a customer
    // who pays it in full would show as paying too little.
    if state.config.lightning_receive_enabled && lightning_fee_estimate_sat.is_none() {
        tracing::warn!("lightning receive fee unknown; this checkout offers Ark only");
    }
    let checked_ln_amount = if state.config.lightning_receive_enabled {
        lightning_fee_estimate_sat.and_then(|fee| {
            let total = checked_lightning_amount(amount_sats, fee.max(0));
            if total.is_none() {
                tracing::warn!(
                    amount_sats,
                    fee,
                    "lightning receive fee out of bounds; this checkout offers Ark only"
                );
            }
            total
        })
    } else {
        None
    };
    let lightning_invoice = if let Some(ln_amount) = checked_ln_amount {
        let ln_result = create_lightning_invoice_bounded(
            state.wallet.clone(),
            ln_amount,
            format!("invoice {}", invoice.id),
            // Payable only for as long as the payment request is open.
            expiry_minutes * 60,
            LIGHTNING_INVOICE_TIMEOUT,
        )
        .await;
        match ln_result {
            Ok(ln) => {
                let bolt11 = ln.bolt11.clone();
                let identifier = ln.identifier.clone();
                let invoice_id = invoice.id.clone();
                let fee_sat = lightning_fee_estimate_sat;
                let stored = state
                    .db
                    .call(move |conn| {
                        let tx = conn.transaction()?;
                        invoice::set_lightning_invoice(
                            &tx,
                            &invoice_id,
                            &bolt11,
                            identifier.as_deref(),
                        )?;
                        if let Some(fee) = fee_sat {
                            tx.execute(
                                "UPDATE invoices
                                 SET metadata_json = json_set(metadata_json, '$.lightning_fee_estimate_sat', ?2)
                                 WHERE id = ?1 AND status = 'pending' AND json_valid(metadata_json)",
                                rusqlite::params![invoice_id, fee],
                            )?;
                        }
                        tx.commit()?;
                        Ok(())
                    })
                    .await;
                match stored {
                    Ok(()) => {
                        if let Some(fee) = lightning_fee_estimate_sat {
                            if let Some(fields) = metadata.as_object_mut() {
                                fields.insert(
                                    "lightning_fee_estimate_sat".to_string(),
                                    serde_json::Value::from(fee),
                                );
                                invoice.metadata_json = metadata.to_string();
                            }
                        }
                        Some(ln.bolt11)
                    }
                    Err(err) => {
                        // If the BOLT11 is not persisted, the watcher cannot
                        // attribute an LN payment back to this invoice. Do not
                        // show a Lightning option the server cannot credit.
                        tracing::warn!(
                            error = %err,
                            "could not persist the lightning invoice; hiding the LN rail for this invoice"
                        );
                        None
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "lightning invoice unavailable; checkout continues with Ark only"
                );
                None
            }
        }
    } else {
        None
    };

    crate::branta::enqueue_initial_best_effort(
        &state.db,
        invoice.id.clone(),
        "shop",
        invoice.amount_sats,
        Some(invoice.ark_address.clone()),
        lightning_invoice.clone(),
        expiry_minutes * 60,
        invoice.expires_at,
    )
    .await;

    let response = to_response(&invoice, &state.config, lightning_invoice);
    Ok((StatusCode::CREATED, Json(response)))
}

pub async fn get_one(
    State(state): State<AppState>,
    auth: StoreAuth,
    Path(id): Path<String>,
) -> Result<Json<InvoiceResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let shop_only = !auth.is_owner;
    let now = now_unix();
    let invoice = state
        .db
        .call(move |conn| {
            // Read-only display expiry: report `expired` past `expires_at`
            // without mutating SQLite before the watcher credits an in-grace
            // partial payment. Shop API keys only see `source = 'shop'`.
            Ok(invoice::get_scoped(conn, &store_id, &id, shop_only)?
                .map(|inv| invoice::with_display_expiry(inv, now)))
        })
        .await?
        .ok_or(AppError::NotFound)?;

    let invoice_id = invoice.id.clone();
    let store_id_for_read = auth.store.id.clone();
    let is_owner = auth.is_owner;
    let (lightning_invoice, receipt_ref, buyer_contact) = state
        .db
        .call(move |conn| {
            let ln = invoice::get_lightning_invoice(conn, &invoice_id)?;
            let rref = crate::receipts::reference_for_invoice(conn, &invoice_id)?;
            let contact = if is_owner {
                crate::pay_links::get_invoice_contact(conn, &store_id_for_read, &invoice_id)?
            } else {
                None
            };
            Ok((ln, rref, contact))
        })
        .await?;

    let mut resp = to_response(&invoice, &state.config, lightning_invoice);
    resp.receipt_ref = receipt_ref;
    resp.buyer_contact = buyer_contact;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
    pub since: Option<i64>,
    pub limit: Option<i64>,
    /// Rows to skip (newest first), for paging.
    pub offset: Option<i64>,
}

pub async fn list(
    State(state): State<AppState>,
    auth: StoreAuth,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<InvoiceResponse>>, AppError> {
    let status = match query.status.as_deref() {
        Some(raw) => Some(
            raw.parse::<InvoiceStatus>()
                .map_err(|_| AppError::BadRequest(format!("unknown status: {raw}")))?,
        ),
        None => None,
    };

    let store_id = auth.store.id.clone();
    let shop_only = !auth.is_owner;
    let since = query.since;
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);

    let (invoices, receipt_refs, contacts) = state
        .db
        .call(move |conn| {
            let list =
                invoice::list_scoped(conn, &store_id, status, since, limit, offset, shop_only)?;
            let ids: Vec<String> = list.iter().map(|i| i.id.clone()).collect();
            let refs = crate::receipts::references_for_invoices(conn, &ids)?;
            let contacts = if shop_only {
                std::collections::HashMap::new()
            } else {
                crate::pay_links::get_invoice_contacts_for_invoices(conn, &store_id, &ids)?
            };
            Ok((list, refs, contacts))
        })
        .await?;

    let config = &state.config;
    Ok(Json(
        invoices
            .iter()
            .map(|invoice| {
                let mut r = to_response(invoice, config, None);
                r.receipt_ref = receipt_refs.get(&invoice.id).cloned();
                r.buyer_contact = contacts.get(&invoice.id).cloned();
                r
            })
            .collect(),
    ))
}

/// Append one CSV cell directly to `out`, matching [`csv_cell`] byte-for-byte
/// without allocating a temporary `String`.
pub(crate) fn push_csv_cell(out: &mut String, raw: &str) {
    let formula = raw.starts_with(['=', '+', '-', '@', '\t', '\r', '\n'])
        || raw
            .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
            .starts_with(['=', '+', '-', '@', '\t', '\r', '\n']);
    let needs_quote = raw.contains([',', '"', '\n', '\r']);
    if needs_quote {
        out.push('"');
        if formula {
            out.push('\'');
        }
        if raw.contains('"') {
            for ch in raw.chars() {
                if ch == '"' {
                    out.push('"');
                }
                out.push(ch);
            }
        } else {
            out.push_str(raw);
        }
        out.push('"');
    } else {
        if formula {
            out.push('\'');
        }
        out.push_str(raw);
    }
}

/// One CSV cell. Quoted when needed, and a leading `=`, `+`, `-`, `@`, tab,
/// carriage return or newline is defused with a leading `'` so a spreadsheet
/// never runs text that came from a shop as a formula.
pub fn csv_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    push_csv_cell(&mut out, raw);
    out
}

fn build_payments_csv(
    invoices: &[Invoice],
    received: &std::collections::HashMap<String, i64>,
    labels: &std::collections::HashMap<String, (Option<String>, Option<String>)>,
) -> String {
    use std::fmt::Write as _;

    let cut = invoices.len() as i64 >= invoice::EXPORT_MAX_ROWS;
    // A byte-order mark so Excel reads the file as UTF-8.
    let mut out = String::with_capacity(192 + invoices.len().saturating_mul(160));
    out.push_str(
        "\u{feff}created_at,paid_at,invoice_id,order_id,status,amount_sats,paid_sats,received_sats,fiat_currency,fiat_amount,rate,rate_source,invoice_number,customer_name\r\n",
    );
    for inv in invoices {
        // Owner-chosen labels (empty for shop orders). Last, so the columns
        // that were already there keep their places in owners' spreadsheets.
        let (number, name) = labels
            .get(&inv.id)
            .map(|(n, c)| (n.as_deref().unwrap_or(""), c.as_deref().unwrap_or("")))
            .unwrap_or(("", ""));
        let created_at = to_rfc3339(inv.created_at);
        let paid_at = inv.paid_at.map(to_rfc3339);
        push_csv_cell(&mut out, &created_at);
        out.push(',');
        push_csv_cell(&mut out, paid_at.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, &inv.id);
        out.push(',');
        push_csv_cell(&mut out, inv.order_id.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, inv.status.as_str());
        let _ = write!(
            out,
            ",{},{},{},",
            inv.amount_sats,
            inv.paid_sats,
            received.get(&inv.id).copied().unwrap_or(0)
        );
        push_csv_cell(&mut out, inv.fiat_currency.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, inv.fiat_amount.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, inv.rate.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, inv.rate_source.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, number);
        out.push(',');
        push_csv_cell(&mut out, name);
        out.push_str("\r\n");
    }
    if cut {
        let _ = write!(
            out,
            "# Only the oldest {} payments are included.\r\n",
            invoice::EXPORT_MAX_ROWS
        );
    }
    out
}

/// `GET /api/v1/invoices.csv` — every payment, oldest first, as a CSV file
/// the owner can open in a spreadsheet. Shop API keys receive only shop-source
/// rows and never owner-only invoice numbers or customer names.
pub async fn export_csv(
    State(state): State<AppState>,
    auth: StoreAuth,
) -> Result<axum::response::Response, AppError> {
    use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
    use axum::response::IntoResponse;

    let store_id = auth.store.id.clone();
    let shop_only = !auth.is_owner;
    let (invoices, received, labels) = state
        .db
        .call(move |conn| {
            let labels = if shop_only {
                std::collections::HashMap::new()
            } else {
                crate::invoice_ident::identifiers_by_invoice(conn, &store_id)?
            };
            Ok((
                invoice::export_all_scoped(conn, &store_id, shop_only)?,
                invoice::received_by_invoice_scoped(conn, &store_id, shop_only)?,
                labels,
            ))
        })
        .await?;
    let out =
        tokio::task::spawn_blocking(move || build_payments_csv(&invoices, &received, &labels))
            .await
            .map_err(|e| AppError::Internal(format!("payments csv task failed: {e}")))?;
    Ok((
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"ebp-payments.csv\"",
            ),
            (CACHE_CONTROL, "no-store"),
        ],
        out,
    )
        .into_response())
}

pub async fn cancel(
    State(state): State<AppState>,
    auth: StoreAuth,
    Path(id): Path<String>,
) -> Result<Json<InvoiceResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let shop_only = !auth.is_owner;
    let invoice = state
        .db
        .call(move |conn| invoice::cancel_scoped(conn, &store_id, &id, shop_only))
        .await?;
    crate::wake::invoice_changed_for(&invoice.id);

    Ok(Json(to_response(&invoice, &state.config, None)))
}

/// `DELETE /api/v1/admin/invoices/{id}/contact` — owner-only immediate deletion
/// of a stored Pay Page buyer contact after fulfilling an order.
pub async fn clear_contact(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let cleared = state
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            if invoice::get_scoped(&tx, &store_id, &id, false)?.is_none() {
                return Err(AppError::NotFound);
            }
            let removed = crate::pay_links::clear_invoice_contact(&tx, &store_id, &id)?;
            if removed {
                crate::audit::record(&tx, &store_id, "invoice.contact_cleared", Some(&id))?;
            }
            tx.commit()?;
            Ok(removed)
        })
        .await?;
    Ok(Json(serde_json::json!({ "cleared": cleared })))
}

#[cfg(test)]
mod csv_tests {
    use super::csv_cell;

    #[test]
    fn cells_are_quoted_and_formulas_are_defused() {
        assert_eq!(csv_cell("paid"), "paid");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_cell("line\nbreak"), "\"line\nbreak\"");
        assert_eq!(
            csv_cell("=HYPERLINK(\"http://x\")"),
            "\"'=HYPERLINK(\"\"http://x\"\")\""
        );
        for f in ["+1", "-1", "@SUM(A1)", "\tx", "\rx", "\nx"] {
            assert!(csv_cell(f).trim_matches('"').starts_with('\''), "{f:?}");
        }
        assert_eq!(csv_cell(""), "");
    }

    #[test]
    fn lightning_fee_bounds_prevent_overflow() {
        use super::{
            checked_lightning_amount, parse_lightning_fee_estimate, MAX_LIGHTNING_FEE_ESTIMATE_SAT,
        };
        assert_eq!(checked_lightning_amount(10_000, 50), Some(10_050));
        assert_eq!(checked_lightning_amount(10_000, -1), None);
        assert_eq!(
            checked_lightning_amount(10_000, MAX_LIGHTNING_FEE_ESTIMATE_SAT + 1),
            None
        );
        assert_eq!(checked_lightning_amount(i64::MAX, 10), None);
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_sat": i64::MAX}), 10_000),
            None
        );
        assert_eq!(
            parse_lightning_fee_estimate(&serde_json::json!({"fee_sat": 250}), 10_000),
            Some(250)
        );
    }

    #[test]
    fn fuzz_csv_cell_quotes_and_defuses_every_string() {
        use crate::fuzz::{cases, Rng};

        fn unquote(out: &str) -> String {
            if out.len() >= 2 && out.starts_with('"') && out.ends_with('"') {
                out[1..out.len() - 1].replace("\"\"", "\"")
            } else {
                out.to_string()
            }
        }
        let seeds = [
            "paid",
            "a,b",
            "say \"hi\"",
            "line\nbreak",
            "=1+1",
            "+1",
            "\tx",
        ];
        for case in 0..cases(3_000) {
            let mut rng = Rng::for_case(0xC5C, case);
            let raw = match rng.below(3) {
                0 => String::from_utf8_lossy(&rng.bytes(48)).to_string(),
                1 => {
                    let seed = seeds[rng.below(seeds.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(seed.as_bytes())).to_string()
                }
                _ => {
                    let alphabet = [
                        '=', '+', '-', '@', '\'', '\t', '\r', '\n', ',', '"', 'a', '0', ' ', 'é',
                        '\u{feff}',
                    ];
                    (0..rng.below(24))
                        .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
                        .collect()
                }
            };
            let out = csv_cell(&raw);
            let is_formula = raw.starts_with(['=', '+', '-', '@', '\t', '\r', '\n'])
                || raw
                    .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                    .starts_with(['=', '+', '-', '@', '\t', '\r', '\n']);
            let expected = if is_formula {
                format!("'{raw}")
            } else {
                raw.clone()
            };
            assert_eq!(
                unquote(&out),
                expected,
                "case {case}: raw={raw:?} out={out:?}"
            );
            let needs_quotes = raw.contains([',', '"', '\n', '\r']);
            if needs_quotes {
                assert!(
                    out.starts_with('"') && out.ends_with('"') && out.len() >= 2,
                    "case {case}: raw={raw:?} out={out:?}"
                );
            } else {
                assert_eq!(out, expected, "case {case}: raw={raw:?} out={out:?}");
            }
        }
    }

    #[test]
    fn build_payments_csv_matches_columns_and_escapes_cells() {
        use super::{build_payments_csv, to_rfc3339, Invoice, InvoiceStatus};
        use std::collections::HashMap;

        let inv = Invoice {
            id: "inv-1".into(),
            store_id: "s1".into(),
            order_id: Some("=CMD".into()),
            status: InvoiceStatus::Paid,
            amount_sats: 25_000,
            fiat_currency: Some("USD".into()),
            fiat_amount: Some("16.75".into()),
            rate: Some("67000.00".into()),
            rate_source: Some("median(a,b)".into()),
            rate_locked_at: Some(1_795_000_000),
            ark_address: "ark1q1".into(),
            expires_at: 1_795_001_200,
            paid_at: Some(1_795_000_120),
            paid_sats: 25_000,
            confs_required: 1,
            metadata_json: "not even valid json".into(),
            created_at: 1_795_000_000,
        };
        let mut received = HashMap::new();
        received.insert("inv-1".to_string(), 25_010);
        let mut labels = HashMap::new();
        labels.insert(
            "inv-1".to_string(),
            (Some("INV-7".to_string()), Some("Sam, \"Plumbing\"".into())),
        );

        let csv = build_payments_csv(&[inv], &received, &labels);
        let lines: Vec<&str> = csv.split("\r\n").collect();
        assert_eq!(
            lines[0],
            "\u{feff}created_at,paid_at,invoice_id,order_id,status,amount_sats,paid_sats,received_sats,fiat_currency,fiat_amount,rate,rate_source,invoice_number,customer_name"
        );
        let expected_row = format!(
            "{},{},inv-1,'=CMD,paid,25000,25000,25010,USD,16.75,67000.00,\"median(a,b)\",INV-7,\"Sam, \"\"Plumbing\"\"\"",
            to_rfc3339(1_795_000_000),
            to_rfc3339(1_795_000_120)
        );
        assert_eq!(lines[1], expected_row);
        assert_eq!(lines[2], "");
    }

    #[test]
    fn csv_cell_defuses_leading_bom_and_whitespace_formulas() {
        assert_eq!(
            csv_cell("\u{feff}=HYPERLINK(\"https://evil\")"),
            "\"'\u{feff}=HYPERLINK(\"\"https://evil\"\")\""
        );
        assert_eq!(csv_cell(" =1+1"), "' =1+1");
        assert_eq!(csv_cell("\u{feff} +SUM(A1)"), "'\u{feff} +SUM(A1)");
        assert_eq!(csv_cell("normal text"), "normal text");
    }
}

#[cfg(test)]
mod return_url_tests {
    use super::valid_return_url;

    #[test]
    fn only_plain_http_and_https_links_pass() {
        assert!(valid_return_url(
            "https://shop.example.com/checkout/order-received/5/?key=wc_order_x"
        ));
        assert!(valid_return_url("http://localhost:8080/thanks"));
        for bad in [
            "javascript:alert(1)",
            "data:text/html,hi",
            "//evil.example.com",
            "ftp://x.example.com",
            "https://",
            "https:///path",
            "https://shop.example.com/a b",
            "https://shop.example.com/\n",
            "https://\\evil.example.com",
            "https://legit.example.com\\@evil.example.com",
            "https://legit.example.com@evil.example.com",
            "https://@evil.example.com",
            "https://:pass@evil.example.com",
            "https://#evil",
            "https://:443/",
            "https://[bad",
            "shop.example.com",
            "",
        ] {
            assert!(!valid_return_url(bad), "{bad:?} must be refused");
        }
        let long = format!("https://a.example/{}", "x".repeat(2100));
        assert!(!valid_return_url(&long));
    }
}

#[cfg(test)]
mod lightning_timeout_tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::Json;

    use super::{create, create_lightning_invoice_bounded, CreateInvoiceRequest};
    use crate::auth::StoreAuth;
    use crate::config::Config;
    use crate::db::Db;
    use crate::rates::RateService;
    use crate::routes::AppState;
    use crate::wallet::barkd::{BarkdConfig, BarkdWallet};
    use crate::wallet::{
        AspStatus, LightningInvoice, ReceiveAddresses, WalletAdapter, WalletError, WalletHealth,
        WalletPayment,
    };
    use crate::webhook::WebhookEmitter;

    struct SlowSyncWallet;

    impl WalletAdapter for SlowSyncWallet {
        fn receive_addresses(&self, _invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
            Ok(ReceiveAddresses {
                ark_address: "tark1qslow".to_string(),
            })
        }

        fn balance_sats(&self) -> Result<i64, WalletError> {
            Ok(0)
        }

        fn poll_payments(&self, _since: i64) -> Result<Vec<WalletPayment>, WalletError> {
            Ok(Vec::new())
        }

        fn health(&self) -> WalletHealth {
            WalletHealth {
                reachable: true,
                balance_sats: Some(0),
                asp: AspStatus::Ok,
                detail: "ok".to_string(),
            }
        }

        fn lightning_invoice(
            &self,
            _amount_sats: i64,
            _description: &str,
            _expiry_secs: i64,
        ) -> Result<LightningInvoice, WalletError> {
            std::thread::sleep(Duration::from_secs(2));
            Ok(LightningInvoice {
                bolt11: "lntbs1late".to_string(),
                identifier: None,
            })
        }
    }

    #[tokio::test]
    async fn bounded_lightning_invoice_times_out_against_hung_barkd_and_custom_adapter() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 1024];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                }
            }
        });

        let barkd: Arc<dyn WalletAdapter> = Arc::new(
            BarkdWallet::new(BarkdConfig::new(format!("http://{addr}/api/v1"), "t")).unwrap(),
        );
        let t0 = Instant::now();
        let err = create_lightning_invoice_bounded(
            barkd,
            5_000,
            "inv_hung".to_string(),
            900,
            Duration::from_millis(150),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, WalletError::Unavailable(_)), "got: {err:?}");
        assert!(
            t0.elapsed() < Duration::from_millis(750),
            "hung barkd LN call should time out promptly, took {:?}",
            t0.elapsed()
        );

        let custom: Arc<dyn WalletAdapter> = Arc::new(SlowSyncWallet);
        let t1 = Instant::now();
        let err2 = create_lightning_invoice_bounded(
            custom,
            5_000,
            "inv_slow".to_string(),
            900,
            Duration::from_millis(100),
        )
        .await
        .unwrap_err();
        assert!(matches!(err2, WalletError::Unavailable(_)), "got: {err2:?}");
        assert!(
            t1.elapsed() < Duration::from_millis(750),
            "slow custom adapter should be bounded by outer timeout, took {:?}",
            t1.elapsed()
        );
    }

    #[tokio::test]
    async fn checkout_degrades_to_ark_only_when_lightning_returns_unavailable() {
        let (base, recorded) = crate::wallet::barkd::mock::spawn(|req| match req.route() {
            "/api/v1/fees/lightning/receive" => (200, r#"{"fee_sat": 10}"#.to_string()),
            "/api/v1/wallet/addresses/next" => {
                (200, r#"{"address": "tark1qfallbackaddr"}"#.to_string())
            }
            "/api/v1/lightning/receives/invoice" => {
                (500, r#"{"message": "asp gateway unavailable"}"#.to_string())
            }
            _ => (404, "{}".to_string()),
        });

        let db = Db::open(":memory:").unwrap();
        let (store, _, _) = db
            .call(|conn| crate::store::create(conn, "Fallback Shop", None))
            .await
            .unwrap();
        let config = Arc::new(Config {
            barkd_url: base.clone(),
            barkd_token: Some("test-token".to_string()),
            lightning_receive_enabled: true,
            ..Config::default()
        });
        let wallet: Arc<dyn WalletAdapter> =
            Arc::new(BarkdWallet::new(BarkdConfig::new(base, "test-token")).unwrap());
        let state = AppState {
            db,
            config,
            rates: Arc::new(RateService::new()),
            wallet,
            webhooks: Arc::new(WebhookEmitter::new(5)),
            pow: crate::pow::PowTracker::new(),
            logo_cache: crate::routes::brand::LogoCache::new(),
            pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache::new(),
        };

        let (status, Json(resp)) = create(
            State(state),
            StoreAuth {
                store,
                is_owner: false,
            },
            Json(CreateInvoiceRequest {
                order_id: Some("ord-fallback".to_string()),
                fiat: None,
                sats: Some(5_000),
                expiry_minutes: Some(15),
                return_url: None,
                metadata: None,
            }),
        )
        .await
        .unwrap();

        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(resp.ark_address, "tark1qfallbackaddr");
        assert!(
            resp.lightning_invoice.is_none(),
            "unavailable LN must fall back to Ark-only"
        );
        let ln_hits = recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.route() == "/api/v1/lightning/receives/invoice")
            .count();
        assert_eq!(ln_hits, 1, "must not retry Unavailable LN errors");
    }

    struct FastArkWallet;

    impl WalletAdapter for FastArkWallet {
        fn receive_addresses(&self, invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
            Ok(ReceiveAddresses {
                ark_address: format!("tark1qfast{invoice_id}"),
            })
        }

        fn balance_sats(&self) -> Result<i64, WalletError> {
            Ok(0)
        }

        fn poll_payments(&self, _since: i64) -> Result<Vec<WalletPayment>, WalletError> {
            Ok(Vec::new())
        }

        fn health(&self) -> WalletHealth {
            WalletHealth {
                reachable: true,
                balance_sats: Some(0),
                asp: AspStatus::Ok,
                detail: "ok".to_string(),
            }
        }
    }

    #[tokio::test]
    async fn create_enforces_exact_expiry_minutes_boundaries() {
        let db = Db::open(":memory:").unwrap();
        let (store, _, _) = db
            .call(|conn| crate::store::create(conn, "Expiry Shop", None))
            .await
            .unwrap();
        let max_expiry = 60i64;
        let config = Arc::new(Config {
            max_expiry_minutes: max_expiry,
            invoice_rate_limit_per_min: 1_000,
            lightning_receive_enabled: false,
            ..Config::default()
        });
        let state = AppState {
            db,
            config,
            rates: Arc::new(RateService::new()),
            wallet: Arc::new(FastArkWallet),
            webhooks: Arc::new(WebhookEmitter::new(5)),
            pow: crate::pow::PowTracker::new(),
            logo_cache: crate::routes::brand::LogoCache::new(),
            pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache::new(),
        };

        let call = |order_id: &str, expiry_minutes: i64| {
            let st = state.clone();
            let store = store.clone();
            let order_id = order_id.to_string();
            async move {
                create(
                    State(st),
                    StoreAuth {
                        store,
                        is_owner: false,
                    },
                    Json(CreateInvoiceRequest {
                        order_id: Some(order_id),
                        fiat: None,
                        sats: Some(5_000),
                        expiry_minutes: Some(expiry_minutes),
                        return_url: None,
                        metadata: None,
                    }),
                )
                .await
            }
        };

        for (i, bad) in [-5, 0, max_expiry + 1, max_expiry + 2]
            .into_iter()
            .enumerate()
        {
            let err = call(&format!("bad-{i}"), bad).await.unwrap_err();
            assert!(
                matches!(err, crate::error::AppError::BadRequest(_)),
                "expiry_minutes={bad} should be BadRequest, got {err:?}"
            );
        }

        for (i, ok) in [1, max_expiry].into_iter().enumerate() {
            let (status, _) = call(&format!("ok-{i}"), ok).await.unwrap();
            assert_eq!(status, StatusCode::CREATED, "expiry_minutes={ok}");
        }
    }
}
