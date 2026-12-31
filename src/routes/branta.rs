//! Admin endpoints for the opt-in Branta Guardrail v2 wallet checkmark
//! (see `crate::branta`). All require a signed-in admin session + CSRF header.
//!
//! * `POST /admin/branta/status`  — current state, masked key, monthly usage
//! * `POST /admin/branta/save`    — verify & save API key (if given), enabled,
//!   Pay Pages opt-in, and monthly safety cap
//! * `POST /admin/branta/disable` — turn off (and optionally clear saved key)

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::branta as br;
use crate::error::AppError;
use crate::routes::admin_session::{require_password_and_second_step, require_session};
use crate::routes::AppState;

async fn view(state: &AppState) -> Result<Json<Value>, AppError> {
    let st = state.db.call(|c| br::status(c)).await?;
    let mut v = json!(st);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("test_mode".into(), json!(state.config.mode != "live"));
    }
    Ok(Json(v))
}

/// `POST /admin/branta/status` — POST so the CSRF header check applies.
pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    view(&state).await
}

#[derive(Deserialize)]
pub struct SaveRequest {
    #[serde(default)]
    pub enabled: bool,
    /// Optional replacement API key. Empty or omitted keeps the saved key.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Also register Pay Page invoices (off by default to prevent public abuse).
    #[serde(default)]
    pub pay_pages: bool,
    /// Monthly safety cap on billable Branta destination registrations
    /// (1..=100_000, default 500).
    #[serde(default)]
    pub monthly_cap: Option<i64>,
    /// Whether the minimum invoice amount filter is active (default true).
    /// Omitted keeps the saved/default value.
    #[serde(default)]
    pub min_sats_enabled: Option<bool>,
    /// Minimum invoice size in sats to register with Branta (default 10_000).
    /// Omitted keeps the saved/default value.
    #[serde(default)]
    pub min_sats: Option<i64>,
    /// Admin password (or omitted when approving with a passkey-only ticket).
    #[serde(default)]
    pub admin_password: String,
    /// Optional 2FA code or passkey step-up token.
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/branta/save` — verify any new API key with Branta, then save.
/// Requires admin password + second step (or passkey-only step-up).
pub async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SaveRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;

    let new_key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| zeroize::Zeroizing::new(s.to_string()));

    if let Some(ref key) = new_key {
        if key.len() > br::MAX_API_KEY_LEN {
            return Err(AppError::BadRequest("Branta API key is too long.".into()));
        }
    }

    if let Some(cap) = req.monthly_cap {
        if !(br::MIN_MONTHLY_CAP..=br::MAX_MONTHLY_CAP).contains(&cap) {
            return Err(AppError::BadRequest(
                "Monthly safety cap must be between 1 and 100,000.".into(),
            ));
        }
    }

    if let Some(min_sats) = req.min_sats {
        if !(br::MIN_THRESHOLD_SATS..=br::MAX_THRESHOLD_SATS).contains(&min_sats) {
            return Err(AppError::BadRequest(
                "Minimum payment amount must be between 1 and 2,100,000,000,000,000 sats.".into(),
            ));
        }
    }

    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;

    // Verify a newly supplied key against Branta before saving it so typos are
    // caught right away instead of failing silently in the background.
    if let Some(ref key) = new_key {
        let environment = br::environment_for_mode(&state.config.mode);
        match br::check_api_key(environment, key.as_str()).await {
            br::KeyCheck::Valid => {}
            br::KeyCheck::Invalid => {
                return Err(AppError::BadRequest(
                    "Branta did not accept that API key. Double-check the key for this server's Branta environment (staging on play-money servers, production on real-money servers) and try again.".into(),
                ));
            }
            br::KeyCheck::Unreachable(reason) => {
                return Err(AppError::Unavailable(format!(
                    "Could not verify that key with Branta right now ({reason}). Please try again in a minute."
                )));
            }
        }
    }

    let cap_opt = req.monthly_cap;
    let enabled = req.enabled;
    let pay_pages = req.pay_pages;
    let min_sats_enabled_opt = req.min_sats_enabled;
    let min_sats_opt = req.min_sats;
    state
        .db
        .call(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let cap = match cap_opt {
                Some(c) => c,
                None => br::monthly_cap(&tx)?,
            };
            let key_changed = new_key.is_some();
            br::save_settings(
                &tx,
                enabled,
                new_key.as_ref().map(|k| k.as_str()),
                pay_pages,
                cap,
            )?;
            if min_sats_enabled_opt.is_some() || min_sats_opt.is_some() {
                let next_min_enabled = match min_sats_enabled_opt {
                    Some(v) => v,
                    None => br::min_sats_enabled(&tx)?,
                };
                let next_min_sats = match min_sats_opt {
                    Some(v) => v,
                    None => br::min_sats(&tx)?,
                };
                br::save_min_sats(&tx, next_min_enabled, next_min_sats)?;
            }
            if let Ok(Some(store)) = crate::store::first(&tx) {
                let detail = format!(
                    "enabled={enabled} pay_pages={pay_pages} monthly_cap={cap} key_updated={key_changed}"
                );
                let _ = crate::audit::record(&tx, &store.id, "branta.updated", Some(&detail));
            }
            tx.commit()?;
            Ok(())
        })
        .await?;

    if enabled {
        br::wake_worker();
    }

    view(&state).await
}

#[derive(Deserialize, Default)]
pub struct DisableRequest {
    #[serde(default)]
    pub clear_key: bool,
    #[serde(default)]
    pub admin_password: String,
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/branta/disable` — turn off Branta (and optionally forget the key).
/// Requires admin password + second step (or passkey-only step-up).
pub async fn disable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DisableRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;
    let clear_key = req.clear_key;
    state
        .db
        .call(move |conn| {
            let tx = conn.unchecked_transaction()?;
            br::disable(&tx, clear_key)?;
            if let Ok(Some(store)) = crate::store::first(&tx) {
                let detail = format!("clear_key={clear_key}");
                let _ = crate::audit::record(&tx, &store.id, "branta.disabled", Some(&detail));
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
    view(&state).await
}
