//! Payout address endpoints (see `crate::payout`).
//!
//! * `GET  /api/v1/payout`         — current / pending address (signed in).
//! * `POST /admin/payout`          — change it (session + CSRF + admin password).
//! * `POST /admin/payout/min`      — change the smallest amount that is sent on
//!   (one for Ark, one for on-chain; each has a hard floor; same protection).
//! * `POST /admin/payout/cancel`   — cancel a pending change (session + CSRF).
//! * `POST /admin/sweep`           — move the whole till to the payout address now
//!   (session + CSRF; it can only ever pay the saved payout address).

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::routes::admin_session::{require_password_and_second_step, require_session};
use crate::routes::AppState;

fn view(
    s: &crate::payout::Status,
    pool: &crate::payout_pool::PoolStatus,
    config: &crate::config::Config,
) -> Value {
    use crate::payout::Rail;
    let delay_secs = config.payout_delay_secs();
    let rail = s.active.as_deref().map(Rail::of);
    let kind = rail.map(|r| match r {
        Rail::Ark => "ark",
        Rail::Onchain => "onchain",
    });
    let (min_override, floor) = match rail {
        Some(Rail::Onchain) => (s.onchain_min_override, Rail::Onchain.floor()),
        _ => (s.ark_min_override, Rail::Ark.floor()),
    };
    json!({
        "address": s.active,
        "kind": kind,
        "sweep_min_sats": min_override.unwrap_or(floor),
        "sweep_min_floor_sats": floor,
        "sweep_min_is_custom": min_override.is_some(),
        "ark_min_floor_sats": Rail::Ark.floor(),
        "onchain_min_floor_sats": Rail::Onchain.floor(),
        "exit_opted_in": s.exit_opted_in,
        "exit_min_sats": crate::emergency_exit::MIN_EXIT_SATS,
        "small_coin_sats": crate::wallet::settlement::SMALL_COIN_SATS,
        "onchain_max_fee_sat_vb": config.onchain_sweep_max_fee_sat_vb,
        "pending_address": s.pending,
        "pending_effective_at": s.effective_at,
        "set_by_server_config": s.from_server_config,
        "change_delay_hours": delay_secs / 3600,
        "live": config.mode == "live",
        "pool": pool,
        "display": {
            "kind_label": kind.map(crate::display::payout_kind_label),
            "min_why": crate::display::payout_min_why(matches!(rail, Some(Rail::Onchain)), floor),
        },
    })
}

pub async fn get(State(state): State<AppState>, _auth: OwnerAuth) -> Result<Json<Value>, AppError> {
    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let (s, pool) = state
        .db
        .call(move |c| {
            let s = crate::payout::status(c, cfg.as_deref(), &mode)?;
            let pool = crate::payout_pool::status(c, &mode)?;
            Ok((s, pool))
        })
        .await?;
    Ok(Json(view(&s, &pool, &state.config)))
}

#[derive(Deserialize)]
pub struct ChangeRequest {
    pub address: String,
    #[serde(default)]
    pub admin_password: String,
    /// Authenticator code (or passkey approval), needed only when two-step sign-in is on.
    #[serde(default)]
    pub code: Option<String>,
}

pub async fn change(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ChangeRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    // Validate first so a typo never costs a slow password check.
    let address = crate::payout::validate(&req.address, &state.config.mode)?;
    // An Ark address made for a different Ark server is refused here as well
    // as at send time. Only a definite mismatch refuses; if the wallet cannot
    // be asked right now, the send-time check still guards it.
    if crate::config::is_ark_destination(&address) {
        if let Ok(client) = crate::wallet::barkd::BarkdClient::shared_from_app_config(&state.config)
        {
            if let Ok(Some(key)) = client.ark_server_pubkey().await {
                if crate::payout::ark_address_on_server(&address, &key) == Some(false) {
                    return Err(AppError::BadRequest(format!(
                        "That Ark address belongs to a different Ark server than this wallet uses, so money sent there might never arrive. {}",
                        crate::payout::ark_server_advice(&state.config.mode)
                    )));
                }
            }
        }
    }

    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;

    let delay = state.config.payout_delay_secs();
    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let (change, s, pool) = state
        .db
        .call(move |c| {
            let ch = crate::payout::request_change(c, &address, delay, cfg.as_deref(), &mode)?;
            let s = crate::payout::status(c, cfg.as_deref(), &mode)?;
            let pool = crate::payout_pool::status(c, &mode)?;
            Ok((ch, s, pool))
        })
        .await?;
    let mut v = view(&s, &pool, &state.config);
    v["applied_now"] = json!(matches!(change, crate::payout::Change::Now));
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct MinRequest {
    /// Which kind of payout address the number is for: `ark` or `onchain`.
    pub kind: String,
    /// The smallest amount that is sent on, in sats (at least that kind's
    /// floor). Absent or null = go back to the default (the floor).
    #[serde(default)]
    pub min_sats: Option<i64>,
    #[serde(default)]
    pub admin_password: String,
    /// Authenticator code (or passkey approval), needed only when two-step sign-in is on.
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/payout/min` — change the smallest amount that is sent on to the
/// payout address (when it is reached, the whole balance goes). Each kind of
/// address has a hard floor (Ark 1,500 sats, on-chain 50,000); under it the
/// answer says why, before the (slow) password check. Needs the admin password
/// and, when on, the second step. Takes effect right away: it cannot send
/// money anywhere new.
pub async fn change_min(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MinRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let rail = crate::payout::Rail::parse(&req.kind)
        .ok_or_else(|| AppError::BadRequest("kind must be \"ark\" or \"onchain\"".into()))?;
    if let Some(v) = req.min_sats {
        crate::payout::check_min(rail, v)?;
    }
    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;

    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let min = req.min_sats;
    let (s, pool) = state
        .db
        .call(move |c| {
            match min {
                Some(v) => crate::payout::set_min(c, rail, v)?,
                None => crate::payout::clear_min(c, rail)?,
            }
            let s = crate::payout::status(c, cfg.as_deref(), &mode)?;
            let pool = crate::payout_pool::status(c, &mode)?;
            Ok((s, pool))
        })
        .await?;
    Ok(Json(view(&s, &pool, &state.config)))
}

pub async fn cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let (s, pool) = state
        .db
        .call(move |c| {
            crate::payout::cancel(c)?;
            let s = crate::payout::status(c, cfg.as_deref(), &mode)?;
            let pool = crate::payout_pool::status(c, &mode)?;
            Ok((s, pool))
        })
        .await?;
    Ok(Json(view(&s, &pool, &state.config)))
}

#[derive(Deserialize)]
pub struct PoolUploadRequest {
    pub csv: String,
    #[serde(default)]
    pub admin_password: String,
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/payout/pool/upload` — upload a CSV of pre-generated on-chain
/// Bitcoin addresses for sweeps. Protected by session + CSRF + admin password
/// + 2FA/passkey + the same safety delay as changing the single payout address.
pub async fn upload_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PoolUploadRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let from_cfg = state
        .config
        .settlement_destination
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if from_cfg {
        return Err(AppError::Conflict(
            "Your payout address is set in the server's own configuration (EBP_SETTLEMENT_DESTINATION) and cannot be overridden by an uploaded list.".into(),
        ));
    }
    // Validate the entire CSV before spending CPU on the slow password check.
    let parsed = crate::payout_pool::parse_csv_addresses(&req.csv, &state.config.mode)?;

    // Require a saved fallback on-chain payout address first; otherwise
    // automatic sweeps would skip the pool and silently leave funds in the till.
    let cfg_check = state.config.settlement_destination.clone();
    let mode_check = state.config.mode.clone();
    let has_onchain_fallback = state
        .db
        .call(move |c| {
            let eff = crate::payout::effective(c, cfg_check.as_deref(), &mode_check)?;
            Ok(eff
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|s| crate::payout::Rail::of(s) == crate::payout::Rail::Onchain))
        })
        .await?;
    if !has_onchain_fallback {
        return Err(AppError::BadRequest(
            "Save an on-chain Bitcoin payout address above first before uploading an address list. Your saved address is used as a fallback once the list runs out.".into(),
        ));
    }

    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;

    let delay = state.config.payout_delay_secs();
    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let uploaded = parsed.addresses.len();
    let duplicates_skipped = parsed.duplicates_skipped;
    let addresses = parsed.addresses;
    let (stage, s, pool) = state
        .db
        .call(move |c| {
            let stage = crate::payout_pool::stage_upload(c, &addresses, delay, from_cfg, &mode)?;
            let s = crate::payout::status(c, cfg.as_deref(), &mode)?;
            let pool = crate::payout_pool::status(c, &mode)?;
            Ok((stage, s, pool))
        })
        .await?;
    let mut v = view(&s, &pool, &state.config);
    v["uploaded"] = json!(uploaded);
    v["duplicates_skipped"] = json!(duplicates_skipped);
    v["applied_now"] = json!(matches!(stage, crate::payout_pool::StageResult::Now));
    Ok(Json(v))
}

/// `POST /admin/payout/pool/cancel` — cancel a pending CSV upload before its
/// safety delay elapses.
pub async fn cancel_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let (s, pool) = state
        .db
        .call(move |c| {
            crate::payout_pool::cancel_pending(c)?;
            let s = crate::payout::status(c, cfg.as_deref(), &mode)?;
            let pool = crate::payout_pool::status(c, &mode)?;
            Ok((s, pool))
        })
        .await?;
    Ok(Json(view(&s, &pool, &state.config)))
}

#[derive(Deserialize)]
pub struct PoolClearRequest {
    #[serde(default)]
    pub admin_password: String,
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/payout/pool/clear` — remove the active/pending address list
/// and go back to sweeping to the single saved payout address.
pub async fn clear_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PoolClearRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;

    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let (s, pool) = state
        .db
        .call(move |c| {
            crate::payout_pool::clear_all(c)?;
            let s = crate::payout::status(c, cfg.as_deref(), &mode)?;
            let pool = crate::payout_pool::status(c, &mode)?;
            Ok((s, pool))
        })
        .await?;
    Ok(Json(view(&s, &pool, &state.config)))
}

/// `POST /admin/sweep` — the merchant asks for the whole till to be sent to
/// the saved payout address right now (ignores the till cap and the on-chain
/// fee limit). It cannot redirect money: the destination is always the saved
/// payout address.
pub async fn sweep_now(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let has_destination = state
        .db
        .call(move |c| crate::payout::effective(c, cfg.as_deref(), &mode))
        .await?
        .is_some_and(|d| !d.trim().is_empty());
    if !has_destination {
        return Err(AppError::BadRequest(
            "add a payout address first; there is nowhere to send the money yet".into(),
        ));
    }
    let client = crate::wallet::barkd::BarkdClient::shared_from_app_config(&state.config)
        .map_err(AppError::from)?;
    let engine = crate::wallet::settlement::SettlementEngine::new(
        (*client).clone(),
        state.db.clone(),
        state.config.clone(),
    );
    let report = engine.sweep_now().await?;
    crate::routes::admin::invalidate_wallet_status_cache();
    let held_pairs: Vec<(&str, i64)> = report.held_back.iter().map(|h| (h.kind, h.sats)).collect();
    let message = crate::display::sweep_message(
        report.swept_sats.unwrap_or(0),
        &held_pairs,
        report.sweep_refused.as_deref(),
    );
    Ok(Json(json!({
        "swept_sats": report.swept_sats,
        "note": report.sweep_refused,
        "message": message,
        // What could not be part of this send, and why (see HeldBack).
        "held_back": report
            .held_back
            .iter()
            .map(|h| json!({ "kind": h.kind, "sats": h.sats }))
            .collect::<Vec<_>>(),
    })))
}

/// Body of `POST /admin/transfer-outcome`.
#[derive(Deserialize)]
pub struct TransferOutcome {
    /// `arrived` or `not_arrived`.
    pub outcome: String,
}

/// `POST /admin/transfer-outcome` — the owner says how an interrupted transfer
/// ended, after checking their payout wallet. `not_arrived` lets sending resume.
/// It cannot send anything or change where money goes.
pub async fn transfer_outcome(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<TransferOutcome>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let arrived = match body.outcome.as_str() {
        "arrived" => true,
        "not_arrived" => false,
        _ => {
            return Err(AppError::BadRequest(
                "outcome must be arrived or not_arrived".into(),
            ))
        }
    };
    // Serialize against SettlementEngine::cycle so an unclear transfer cannot
    // change between checking wallet history and recording the owner's answer.
    let _cycle = crate::wallet::settlement::lock_cycle().await;
    // "It did not arrive" lets the transfer be sent again, so it is checked
    // against the wallet's own history first: if the history shows it, saying it
    // did not arrive would send the money twice. If the history cannot be read
    // the answer is refused too ("try again in a minute"), never guessed.
    let expected_id = if !arrived {
        let client = crate::wallet::barkd::BarkdClient::shared_from_app_config(&state.config)
            .map_err(AppError::from)?;
        let checked = crate::wallet::settlement::unsettled_shows_in_history_with_id(
            &client, &state.db,
        )
        .await
        .map_err(|_| {
            AppError::BadRequest(
                "The server could not read the wallet's history just now, so it cannot check your answer. Nothing was changed and nothing is sent. Try again in a minute.".into(),
            )
        })?;
        match checked {
            Some((_, true)) => {
                return Err(AppError::BadRequest(
                    "The wallet's history shows this transfer going out (it may still be on its way). Saying it did not arrive could send the money twice. Check your payout wallet again; if it is really not there, wait a few minutes and try again.".into(),
                ));
            }
            Some((id, false)) => Some(id),
            None => None,
        }
    } else {
        None
    };
    let found = state
        .db
        .call(move |c| {
            let unclear = crate::wallet::settlement::unsettled_send_older_than(c, 120)?;
            let target_id = expected_id.as_deref();
            let found = match target_id {
                Some(id) => crate::wallet::settlement::resolve_unsettled_by_id(c, id, arrived)?,
                None => crate::wallet::settlement::resolve_unsettled(c, arrived)?,
            };
            if found {
                let what = unclear
                    .map(|u| format!("{} {} sats ({})", u.kind, u.amount_sats, u.id))
                    .unwrap_or_default();
                crate::routes::twofa::audit(
                    c,
                    "transfer.outcome",
                    &format!(
                        "owner: {} - {what}",
                        if arrived { "arrived" } else { "not arrived" }
                    ),
                );
            }
            Ok(found)
        })
        .await?;
    if !found {
        return Err(AppError::BadRequest(
            "there is no unclear transfer to settle".into(),
        ));
    }
    Ok(Json(json!({ "ok": true })))
}
