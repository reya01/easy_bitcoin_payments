//! Public payment-rail details for an invoice (`GET /i/{id}/rails`).
//!
//! Kept as a backwards-compatible public JSON endpoint (the built-in checkout
//! page now reads its rail details from `/i/{id}` and `/i/{id}/json`).
//! Everything here is public, like the checkout itself: no secrets, no PII.

use axum::extract::{Path, State};
use axum::Json;
use serde::Serialize;

use crate::error::AppError;
use crate::invoice;
use crate::routes::AppState;

#[derive(Debug, Serialize)]
pub struct LightningRail {
    /// BOLT11 invoice from the ASP's Lightning gateway, when one exists.
    pub bolt11: String,
    /// Gateway fee estimate in sats, fetched at invoice creation. `null`
    /// when the fee could not be determined — shown as "unknown", never
    /// guessed.
    pub fee_estimate_sat: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct RailsResponse {
    /// True when this server runs in test mode (signet), matching `/i/{id}`
    /// and `/i/{id}/json`.
    pub test_mode: bool,
    /// Lightning rail details, or `null` when no LN invoice exists for
    /// this invoice (LN receive off, or the gateway was unavailable).
    pub lightning: Option<LightningRail>,
}

pub async fn rails(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<
    (
        [(axum::http::header::HeaderName, axum::http::HeaderValue); 1],
        Json<RailsResponse>,
    ),
    AppError,
> {
    let id_for_lookup = id.clone();
    let now = crate::util::now_unix();
    let (invoice, bolt11) = state
        .db
        .call(move |conn| {
            let Some((inv, _store_name)) = invoice::get_public(conn, &id_for_lookup)? else {
                return Ok(None);
            };
            let inv = invoice::with_display_expiry(inv, now);
            // Only expose an unexpired Lightning invoice while the invoice is still
            // actively pending (matching `checkout::invoice_json` and `qr_svg`).
            let bolt11 = if inv.status == crate::models::InvoiceStatus::Pending {
                invoice::get_lightning_invoice(conn, &inv.id)?.filter(|b| {
                    crate::manual_invoice::bolt11_expires_at(b).is_none_or(|exp| exp > now)
                })
            } else {
                None
            };
            Ok(Some((inv, bolt11)))
        })
        .await?
        .ok_or(AppError::NotFound)?;

    let metadata: serde_json::Value = serde_json::from_str(&invoice.metadata_json)
        .unwrap_or_else(|_| serde_json::Value::Object(Default::default()));

    let test_mode = state.config.mode == "test";

    let lightning = bolt11.map(|bolt11| LightningRail {
        bolt11,
        fee_estimate_sat: metadata
            .get("lightning_fee_estimate_sat")
            .and_then(|value| value.as_i64()),
    });

    Ok((
        [(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("private, no-store"),
        )],
        Json(RailsResponse {
            test_mode,
            lightning,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db::Db;
    use crate::invoice::{self, NewInvoice};
    use crate::rates::RateService;
    use crate::store;
    use crate::util::now_unix;
    use crate::wallet::StubWallet;
    use crate::webhook::WebhookEmitter;
    use std::sync::Arc;

    #[tokio::test]
    async fn rails_omits_lightning_invoice_after_cancel_or_expiry() {
        let db = Db::open(":memory:").unwrap();
        let (store_id, inv_cancel, inv_expired, inv_open) = db
            .call(|c| {
                let (s, _, _) = store::create(c, "Shop", None)?;
                let now = now_unix();
                for (id, exp) in [
                    ("inv_open", now + 900),
                    ("inv_cancel", now + 900),
                    ("inv_expired", now - 60),
                ] {
                    invoice::insert(
                        c,
                        &NewInvoice {
                            id: id.into(),
                            store_id: s.id.clone(),
                            order_id: None,
                            amount_sats: 1_000,
                            fiat_currency: None,
                            fiat_amount: None,
                            rate: None,
                            rate_source: None,
                            rate_locked_at: None,
                            ark_address: format!("tark1q{id}"),
                            expires_at: exp,
                            confs_required: 1,
                            metadata_json: "{}".into(),
                        },
                    )?;
                    invoice::set_lightning_invoice(c, id, &format!("lntbs1{id}"), None)?;
                }
                invoice::cancel(c, &s.id, "inv_cancel")?;
                Ok((
                    s.id,
                    "inv_cancel".to_string(),
                    "inv_expired".to_string(),
                    "inv_open".to_string(),
                ))
            })
            .await
            .unwrap();
        let _ = store_id;
        let state = AppState {
            db,
            config: Arc::new(Config::default()),
            rates: Arc::new(RateService::new()),
            wallet: Arc::new(StubWallet),
            webhooks: Arc::new(WebhookEmitter::new(5)),
            pow: crate::pow::PowTracker::new(),
            logo_cache: crate::routes::brand::LogoCache::new(),
            pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache::new(),
        };

        let (open_hdrs, Json(open_res)) =
            rails(State(state.clone()), Path(inv_open)).await.unwrap();
        assert_eq!(open_hdrs[0].1, "private, no-store");
        assert!(open_res.lightning.is_some());

        let (_, Json(cancel_res)) = rails(State(state.clone()), Path(inv_cancel)).await.unwrap();
        assert!(
            cancel_res.lightning.is_none(),
            "cancelled invoice must not return a payable BOLT11"
        );

        let (_, Json(exp_res)) = rails(State(state), Path(inv_expired)).await.unwrap();
        assert!(
            exp_res.lightning.is_none(),
            "expired invoice must not return a payable BOLT11"
        );
    }
}
