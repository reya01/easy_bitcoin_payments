//! Settings → "Emergency: withdraw without the Ark server" (archived mainnet
//! plan, PR G). Every action needs a signed-in session, the admin password AND a
//! two-step code (two-step sign-in must be on), and is audit-logged. Nothing
//! here runs on a timer: an exit only ever starts from the owner's button.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::emergency_exit as ee;
use crate::error::AppError;
use crate::routes::admin_session::{require_password_and_second_step, require_session};
use crate::routes::AppState;
use crate::wallet::barkd::{vtxo_expiry_unix, BarkdClient};

/// Settings key: the claim address chosen when the exit was started.
use crate::emergency_exit::EXIT_DESTINATION_KEY;

fn client(state: &AppState) -> Result<std::sync::Arc<BarkdClient>, AppError> {
    BarkdClient::shared_from_app_config(&state.config).map_err(AppError::from)
}

/// The real-money lock, judged by the mode and by the wallet's own network.
/// With `strict` (before anything moves money) an unreadable network also
/// refuses: the lock must not open because a request failed.
async fn switched_off(state: &AppState, c: &BarkdClient, strict: bool) -> Option<&'static str> {
    if ee::ENABLED_ON_MAINNET {
        return None;
    }
    let net = c.ark_network().await.ok().flatten();
    if strict && net.is_none() {
        return Some(
            "Could not confirm which network the wallet is on right now; try again in a minute.",
        );
    }
    ee::not_enabled_reason(&state.config.mode, net.as_deref())
}

fn audit(conn: &rusqlite::Connection, action: &str, detail: &str) {
    if let Ok(Some(store)) = crate::store::first(conn) {
        let _ = crate::audit::record(conn, &store.id, action, Some(detail));
    }
}

fn short(addr: &str) -> String {
    let chars: Vec<char> = addr.chars().collect();
    if chars.len() <= 16 {
        return addr.to_string();
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 6..].iter().collect();
    format!("{head}…{tail}")
}

/// The payout address, if it is an on-chain one (a natural claim address).
async fn onchain_payout(state: &AppState) -> Option<String> {
    let cfg = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let db_mode = mode.clone();
    state
        .db
        .call(move |c| crate::payout::effective(c, cfg.as_deref(), &db_mode))
        .await
        .ok()
        .flatten()
        .filter(|a| ee::check_destination(a, &mode).is_ok())
}

/// Signed in, two-step sign-in on, and either a passkey-first approval or the admin password + code.
async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    password: String,
    code: Option<String>,
) -> Result<(), AppError> {
    require_session(state, headers).await?;
    if !state.db.call(|c| crate::totp::is_enabled(c)).await? {
        return Err(AppError::BadRequest(
            "Turn on two-step sign-in in Settings first: an emergency withdrawal needs your admin password and a code from your authenticator app.".into(),
        ));
    }
    require_password_and_second_step(state, headers, password, code).await
}

/// Best-effort wall-clock cap for `POST /admin/exit/status` barkd RPCs.
/// Every wallet figure on this page is best effort (it matters most when
/// things are broken), so a hung daemon answers cleanly within a few seconds
/// instead of stalling into the 60s request timeout.
const EXIT_STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

async fn timed_exit_rpc<T, F>(
    timeout: std::time::Duration,
    fut: F,
) -> Result<T, crate::wallet::WalletError>
where
    F: std::future::Future<Output = Result<T, crate::wallet::WalletError>>,
{
    tokio::time::timeout(timeout, fut)
        .await
        .unwrap_or_else(|_| {
            Err(crate::wallet::WalletError::Unavailable(format!(
                "barkd request timed out after {timeout:?}"
            )))
        })
}

struct ExitWalletSnapshot {
    ark_sats: Option<i64>,
    onchain: Option<Value>,
    fee_answer: Result<Value, crate::wallet::WalletError>,
    connected: Option<bool>,
    live: Vec<ee::LiveExit>,
    live_error: bool,
    deadline: Option<i64>,
    ark_network: Option<String>,
}

/// Fetch all best-effort wallet figures for `POST /admin/exit/status` in
/// parallel, deduplicating `/wallet/ark-info` (used for both `vtxo_exit_delta`
/// and `network`) and capping every RPC to `timeout`.
async fn fetch_exit_wallet_status(
    c: &BarkdClient,
    claim_to: Option<&str>,
    timeout: std::time::Duration,
) -> ExitWalletSnapshot {
    // A deposit only shows once the wallet has looked at the chain again, so
    // `onchain_balance_raw` stays ordered after `onchain_sync`, while the pair
    // runs concurrently with every other RPC. Cap `onchain_sync` to half the
    // budget so a slow Esplora sync still leaves time to read the balance.
    let onchain_fut = async {
        let started = std::time::Instant::now();
        let sync_cap = timeout / 2;
        let _ = tokio::time::timeout(sync_cap, c.onchain_sync()).await;
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return None;
        }
        tokio::time::timeout(remaining, c.onchain_balance_raw())
            .await
            .ok()
            .and_then(Result::ok)
    };

    let (balances, onchain, fee_answer, connected, live_raw, vtxos, tip, ark_info) = tokio::join!(
        timed_exit_rpc(timeout, c.balances()),
        onchain_fut,
        timed_exit_rpc(timeout, c.exit_fee(claim_to)),
        timed_exit_rpc(timeout, c.connected()),
        timed_exit_rpc(timeout, c.exits_live()),
        timed_exit_rpc(timeout, c.vtxos()),
        timed_exit_rpc(timeout, c.bitcoin_tip()),
        timed_exit_rpc(timeout, c.ark_info_raw()),
    );

    let ark_sats = balances.ok().map(|b| b.offchain_sats);
    let connected = connected.ok().and_then(|x| x.connected);
    let (live, live_error) = match live_raw {
        Ok(v) => match ee::parse_live(&v) {
            Ok(parsed) => (parsed, false),
            Err(err) => {
                tracing::warn!(error = %err, "exit status: unreadable exits_live payload from barkd");
                (Vec::new(), true)
            }
        },
        Err(_) => (Vec::new(), true),
    };
    let vtxos = vtxos.ok();
    let tip = tip.ok();
    let ark_info = ark_info.ok();
    let delta = ark_info
        .as_ref()
        .and_then(crate::wallet::barkd::parse_exit_delta_blocks);
    let ark_network = ark_info
        .as_ref()
        .and_then(crate::wallet::barkd::parse_ark_network);
    let expiries: Vec<i64> = vtxos
        .iter()
        .flat_map(|s| s.spendable.iter().chain(s.pending.iter()))
        .filter_map(|v| vtxo_expiry_unix(v, tip.as_ref()))
        .collect();
    let deadline = ee::start_deadline(&expiries, delta);

    ExitWalletSnapshot {
        ark_sats,
        onchain,
        fee_answer,
        connected,
        live,
        live_error,
        deadline,
        ark_network,
    }
}

/// Remove persisted emergency-withdrawal markers once `barkd` confirms no live
/// exits remain, and refresh the cached wallet status so Home clears the
/// in-progress banner immediately.
async fn clear_exit_markers(state: &AppState) -> Result<(), AppError> {
    state
        .db
        .call(|conn| {
            conn.execute(
                "DELETE FROM settings WHERE key IN (?1, ?2, ?3)",
                rusqlite::params![
                    ee::EXIT_STARTED_AT_KEY,
                    ee::EXIT_CLAIMABLE_KEY,
                    EXIT_DESTINATION_KEY
                ],
            )?;
            Ok(())
        })
        .await?;
    crate::routes::admin::invalidate_wallet_status_cache();
    Ok(())
}

/// True while a recorded emergency withdrawal is still running (or cannot be
/// proven finished). Mirrors `settlement::exit_pause`: when `EXIT_STARTED_AT_KEY`
/// is older than 120 seconds and `barkd` confirms zero live exits remain, clear
/// the finished markers immediately so Settings/Exit never stays stuck when
/// automatic sweeps are disabled.
async fn exit_is_still_running(
    state: &AppState,
    barkd: Option<&BarkdClient>,
) -> Result<bool, AppError> {
    let raw = state
        .db
        .call(|conn| crate::settings::get(conn, ee::EXIT_STARTED_AT_KEY))
        .await?;
    let Some(raw) = raw else {
        return Ok(false);
    };
    let Ok(started) = raw.parse::<i64>() else {
        return Ok(true);
    };
    if crate::util::now_unix() - started <= 120 {
        return Ok(true);
    }
    let Some(c) = barkd else {
        return Ok(true);
    };
    match c.exits_live().await {
        Ok(v) if ee::parse_live(&v).is_ok_and(|l| l.is_empty()) => {
            clear_exit_markers(state).await?;
            Ok(false)
        }
        Ok(_) | Err(_) => Ok(true),
    }
}

/// `POST /admin/exit/status` — everything the page shows before (and while)
/// an emergency withdrawal runs. Every wallet figure is best effort, because
/// this page matters most when things are broken; if a recorded exit is older
/// than 120 seconds and `barkd` confirms zero live exits remain, this also
/// clears the finished markers.
pub async fn status(
    State(state): State<AppState>,
    _session: crate::routes::admin_session::AdminSession,
) -> Result<Json<Value>, AppError> {
    let c = client(&state)?;
    let cfg_dest = state.config.settlement_destination.clone();
    let mode = state.config.mode.clone();
    let (two_step_on, mut started_at, mut destination, opted_in, payout, preparing_since) = state
        .db
        .call(move |conn| {
            let payout = crate::payout::effective(conn, cfg_dest.as_deref(), &mode)
                .ok()
                .flatten()
                .filter(|a| ee::check_destination(a, &mode).is_ok());
            let preparing_since = crate::settings::get(conn, ee::EXIT_PREPARE_AT_KEY)
                .ok()
                .flatten()
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|t| crate::util::now_unix() - t < ee::PREPARE_SHOWN_SECS);
            Ok((
                crate::totp::is_enabled(conn)?,
                crate::settings::get(conn, ee::EXIT_STARTED_AT_KEY)?
                    .and_then(|v| v.parse::<i64>().ok()),
                crate::settings::get(conn, EXIT_DESTINATION_KEY)?,
                ee::opted_in(conn)?,
                payout,
                preparing_since,
            ))
        })
        .await?;
    let fee_to = destination.clone().or_else(|| payout.clone());

    let snap = fetch_exit_wallet_status(&c, fee_to.as_deref(), EXIT_STATUS_TIMEOUT).await;
    let ark_sats = snap.ark_sats;
    let confirmed = snap.onchain.as_ref().and_then(ee::confirmed_onchain_sats);
    let pending = snap
        .onchain
        .as_ref()
        .map(ee::pending_onchain_sats)
        .unwrap_or(0);
    let fee_error = snap.fee_answer.as_ref().err().map(|e| e.to_string());
    let fee = snap.fee_answer.ok().as_ref().and_then(ee::parse_fee);
    let unpriceable = fee.is_none() && fee_error.as_deref().is_some_and(ee::fee_cannot_be_priced);
    let connected = snap.connected;
    let live = snap.live;
    let live_err = snap.live_error;
    let deadline = snap.deadline;
    if started_at.is_some_and(|t| crate::util::now_unix() - t > 120) && !live_err && live.is_empty()
    {
        clear_exit_markers(&state).await?;
        started_at = None;
        destination = None;
    }
    let claim_to = destination.or(payout);
    let off = if ee::ENABLED_ON_MAINNET {
        None
    } else {
        ee::not_enabled_reason(&state.config.mode, snap.ark_network.as_deref())
    };
    let reserve_target = ee::reserve_target(fee.as_ref());
    let refusal = match (off, ark_sats) {
        (Some(off), _) => Some(off.to_string()),
        (None, Some(a)) => ee::refusal_explained(a, fee.as_ref(), fee_error.as_deref()),
        (None, None) => {
            Some("Could not read the balance on the server right now; try again later.".into())
        }
    };
    let live_view: Vec<Value> = live
        .iter()
        .map(|e| json!({ "vtxo_id": e.vtxo_id, "state": e.state, "words": ee::state_words(&e.state) }))
        .collect();
    Ok(Json(json!({
        "min_exit_sats": ee::MIN_EXIT_SATS,
        "ark_sats": ark_sats,
        "fee": fee,
        "onchain_confirmed_sats": confirmed,
        "onchain_pending_sats": pending,
        "fundable": fee.as_ref().and_then(|f| f.fundable),
        "deposit_needed_sats": fee.zip(confirmed).map(|(f, c)| ee::deposit_still_needed(&f, c)),
        "deadline": deadline,
        "asp_connected": connected,
        "two_step_on": two_step_on,
        "allowed": refusal.is_none(),
        "refusal": refusal,
        "unpriceable": unpriceable,
        "switched_off": off.is_some(),
        "opted_in": opted_in,
        "reserve_floor_sats": ee::RESERVE_FLOOR_SATS,
        "reserve_short_sats": confirmed.map(ee::reserve_short_sats),
        "reserve_min_sats": ee::RESERVE_MIN_SATS,
        "reserve_target_sats": reserve_target,
        "reserve_high_sats": ee::reserve_high(reserve_target),
        "preparing_since": preparing_since,
        "in_progress_since": started_at,
        "live": live_view,
        "live_error": live_err,
        "claimable": ee::any_claimable(&live),
        "destination": claim_to,
    })))
}

/// `POST /admin/exit/prepare` — ask the wallet to refresh its coins so an
/// emergency withdrawal can be priced. The page calls this by itself when
/// the fee cannot be worked out because of coins received over Lightning
/// (drill: a refresh turns them into standard coins and the price appears).
/// Not an exit: no coin leaves the wallet, and a refresh costs at most a few
/// hundred sats. Behind the same real-money lock as the exit itself, only
/// when the problem is really there, and at most once an hour.
pub async fn prepare(
    State(state): State<AppState>,
    _session: crate::routes::admin_session::AdminSession,
) -> Result<Json<Value>, AppError> {
    let c = client(&state)?;
    if let Some(off) = switched_off(&state, &c, true).await {
        return Err(AppError::BadRequest(off.to_string()));
    }
    if exit_is_still_running(&state, Some(&c)).await? {
        return Ok(Json(
            json!({ "started": false, "why": "an emergency withdrawal is already running" }),
        ));
    }
    let answer = c.exit_fee(None).await;
    let unpriceable = answer
        .as_ref()
        .err()
        .is_some_and(|e| ee::fee_cannot_be_priced(&e.to_string()));
    if !unpriceable {
        return Ok(Json(json!({ "started": false, "why": "not needed" })));
    }
    let now = crate::util::now_unix();
    let last = state
        .db
        .call(|conn| crate::settings::get(conn, ee::EXIT_PREPARE_AT_KEY))
        .await?
        .and_then(|v| v.parse::<i64>().ok());
    if let Some(wait) = ee::prepare_wait_secs(last, now) {
        return Ok(Json(
            json!({ "started": false, "why": "already asked recently", "retry_in_secs": wait }),
        ));
    }
    // Record first: a failed attempt must not be retried every minute.
    state
        .db
        .call(move |conn| {
            crate::settings::set(conn, ee::EXIT_PREPARE_AT_KEY, &now.to_string())?;
            audit(
                conn,
                "exit.prepare",
                "refresh asked for so the exit fee can be worked out",
            );
            Ok(())
        })
        .await?;
    c.refresh_all().await.map_err(AppError::from)?;
    crate::routes::admin::invalidate_wallet_status_cache();
    Ok(Json(json!({ "started": true })))
}

/// `POST /admin/exit/deposit-address` — the server's own on-chain address,
/// where the owner sends the money that pays the exit fees.
pub async fn deposit_address(
    State(state): State<AppState>,
    _session: crate::routes::admin_session::AdminSession,
) -> Result<Json<Value>, AppError> {
    let address = client(&state)?.onchain_address().await?;
    // Remembered, so money that arrives here is shown as fee money under
    // Alerts instead of money from an unknown place.
    let remembered = address.clone();
    state
        .db
        .call(move |conn| crate::invoice::remember_own_address(conn, &remembered, "exit_fees"))
        .await?;
    Ok(Json(json!({ "address": address })))
}

#[derive(Deserialize)]
pub struct ExitRequest {
    #[serde(default)]
    pub admin_password: String,
    #[serde(default)]
    pub code: Option<String>,
    /// Claim address (on-chain). For start, claim and the leftover button.
    #[serde(default)]
    pub destination: Option<String>,
    /// The tick-box: "I understand this is for emergencies ...".
    #[serde(default)]
    pub understood: bool,
}

/// Where a claim or the left-over money goes: the address chosen when the
/// withdrawal was started always wins, so a later request cannot redirect
/// it. Only when none was saved (a withdrawal this server did not start, or
/// fee money deposited for one that never started) is the typed address
/// used, and the owner's phone is told.
fn settled_destination(
    req: &ExitRequest,
    saved: Option<String>,
    mode: &str,
) -> Result<(String, bool), AppError> {
    match saved.filter(|s| !s.trim().is_empty()) {
        Some(saved) => ee::check_destination(&saved, mode)
            .map(|d| (d, false))
            .map_err(AppError::BadRequest),
        None => destination_from(req, None, mode).map(|d| (d, true)),
    }
}

/// Where the left-over fee money goes: the address saved at the start of a
/// withdrawal that is still on record, otherwise the address typed now.
fn leftover_destination(
    req: &ExitRequest,
    saved: Option<String>,
    started: bool,
    mode: &str,
) -> Result<String, AppError> {
    settled_destination(req, saved.filter(|_| started), mode).map(|(d, _)| d)
}

fn destination_from(
    req: &ExitRequest,
    fallback: Option<String>,
    mode: &str,
) -> Result<String, AppError> {
    let raw = req
        .destination
        .clone()
        .filter(|d| !d.trim().is_empty())
        .or(fallback)
        .ok_or_else(|| {
            AppError::BadRequest(
                "Enter the Bitcoin address (on-chain) the money should go to.".into(),
            )
        })?;
    ee::check_destination(&raw, mode).map_err(AppError::BadRequest)
}

/// `POST /admin/exit/start` — start the emergency withdrawal of every coin.
/// Refused unless it is worth it (fresh fee estimate, checked here, not only
/// in the page) and the confirmed on-chain balance already covers the fees.
pub async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExitRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    // Fast refusal by mode; the wallet's own network is checked again after
    // sign-in, before the wallet is asked to move anything.
    if let Some(off) = ee::not_enabled_reason(&state.config.mode, None) {
        return Err(AppError::BadRequest(off.into()));
    }
    if !req.understood {
        return Err(AppError::BadRequest(
            "Tick the box to confirm you understand this is for emergencies, costs network fees and takes at least a day.".into(),
        ));
    }
    let payout = onchain_payout(&state).await;
    let destination = destination_from(&req, payout, &state.config.mode)?;
    authorize(&state, &headers, req.admin_password, req.code).await?;
    let c = client(&state)?;
    if let Some(off) = switched_off(&state, &c, true).await {
        return Err(AppError::BadRequest(off.into()));
    }
    // Serialize against automatic sweeps and concurrent starts before reading
    // balances, syncing on-chain, or recording the exit destination.
    let _cycle = crate::wallet::settlement::lock_cycle().await;
    if exit_is_still_running(&state, Some(&c)).await? {
        return Err(AppError::BadRequest(
            "An emergency withdrawal is already in progress.".into(),
        ));
    }

    let ark_sats = c.balances().await?.offchain_sats;
    let fee_answer = c.exit_fee(Some(&destination)).await;
    let fee_error = fee_answer.as_ref().err().map(|e| e.to_string());
    let fee = fee_answer.ok().as_ref().and_then(ee::parse_fee);
    if let Some(why) = ee::refusal_explained(ark_sats, fee.as_ref(), fee_error.as_deref()) {
        return Err(AppError::BadRequest(why));
    }
    let Some(fee) = fee else {
        return Err(AppError::BadRequest(
            "Could not estimate the fees right now; try again later.".into(),
        ));
    };
    let _ = c.onchain_sync().await;
    let confirmed = c
        .onchain_balance_raw()
        .await
        .ok()
        .as_ref()
        .and_then(ee::confirmed_onchain_sats)
        .unwrap_or(0);
    let need = ee::deposit_still_needed(&fee, confirmed);
    if need > 0 {
        return Err(AppError::BadRequest(format!(
            "The network fees are paid from the server's own on-chain balance, which needs {need} more confirmed sats. Send them to the deposit address shown on this page, wait for 1 confirmation, then try again."
        )));
    }

    if let Some(why) = ee::start_blocker(&fee) {
        return Err(AppError::BadRequest(why));
    }

    // Save where the money goes BEFORE asking the wallet: if the start goes
    // through but its answer is lost, claiming still uses this address.
    let dest_saved = destination.clone();
    state
        .db
        .call(move |conn| crate::settings::set(conn, EXIT_DESTINATION_KEY, &dest_saved))
        .await?;
    if let Err(err) = c.start_exit_all().await {
        if crate::wallet::settlement::send_outcome_unknown(&err) {
            // Outcome ambiguous (timeout / 502 / 504): mark started so sweeps
            // stay paused until exit_pause reconciles against live exits.
            let now = crate::util::now_unix();
            let _ = state
                .db
                .call(move |conn| {
                    crate::settings::set(conn, ee::EXIT_STARTED_AT_KEY, &now.to_string())
                })
                .await;
            crate::routes::admin::invalidate_wallet_status_cache();
        } else {
            // Clear refusal: remove the saved destination so it is never left
            // orphaned and cannot override a later adopted exit.
            let _ = state
                .db
                .call(|conn| crate::settings::delete(conn, EXIT_DESTINATION_KEY))
                .await;
        }
        return Err(err.into());
    }
    let now = crate::util::now_unix();
    let detail = format!(
        "emergency withdrawal started: {ark_sats} sats, about {} sats in network fees, to {}",
        fee.total_sat,
        short(&destination)
    );
    state
        .db
        .call(move |conn| {
            crate::settings::set(conn, ee::EXIT_STARTED_AT_KEY, &now.to_string())?;
            crate::settings::set(conn, EXIT_DESTINATION_KEY, &destination)?;
            audit(conn, "exit.started", &detail);
            record_exit_movement(conn, "exit_start", ark_sats, &destination, &detail)?;
            let _ = crate::alerts::queue_notice(conn, "exit_started");
            Ok(())
        })
        .await?;
    crate::routes::admin::invalidate_wallet_status_cache();
    Ok(Json(json!({
        "started": true,
        "message": "Started. The server now sends the exit transactions by itself over the next hours. Leave the server on, and download a fresh backup now: the backup carries the withdrawal, the 12 words do not.",
    })))
}

/// Write an emergency-withdrawal money movement to the transfers list
/// (`settlements`), which is kept for good: the security log is trimmed after
/// a year, and a year later the owner must still see where the coins went.
/// `amount_sats` is 0 when the wallet does not say (claiming, or sending
/// everything): the page then says to check the wallet. Found by review
/// (26 November 2026).
pub(crate) fn record_exit_movement(
    conn: &rusqlite::Connection,
    kind: &str,
    amount_sats: i64,
    destination: &str,
    detail: &str,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, 'broadcast', ?5, ?6)",
        rusqlite::params![
            crate::util::new_id("stl"),
            kind,
            amount_sats.max(0),
            destination,
            detail,
            crate::util::now_unix()
        ],
    )?;
    Ok(())
}

/// `POST /admin/exit/cancel` — stop the exits barkd still allows stopping.
pub async fn cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExitRequest>,
) -> Result<Json<Value>, AppError> {
    authorize(&state, &headers, req.admin_password, req.code).await?;
    let c = client(&state)?;
    let live =
        ee::parse_live(&c.exits_live().await?).map_err(crate::wallet::WalletError::Unavailable)?;
    let (mut stopped, mut refused) = (0usize, 0usize);
    for e in live
        .iter()
        .filter(|e| !matches!(e.state.as_str(), "claimable" | "claim-in-progress"))
    {
        match c.cancel_exit(&e.vtxo_id).await {
            Ok(_) => stopped += 1,
            Err(err) => {
                tracing::warn!(error = %err, "could not stop one exit");
                refused += 1;
            }
        }
    }
    let still = c
        .exits_live()
        .await
        .ok()
        .and_then(|v| ee::parse_live(&v).ok())
        .map(|l| l.len());
    let over = still == Some(0);
    state
        .db
        .call(move |conn| {
            if over {
                conn.execute(
                    "DELETE FROM settings WHERE key IN (?1, ?2, ?3)",
                    rusqlite::params![
                        ee::EXIT_STARTED_AT_KEY,
                        ee::EXIT_CLAIMABLE_KEY,
                        EXIT_DESTINATION_KEY
                    ],
                )?;
            }
            audit(
                conn,
                "exit.stopped",
                &format!("emergency withdrawal stopped for {stopped} coin(s); {refused} could not be stopped"),
            );
            Ok(())
        })
        .await?;
    if stopped > 0 {
        crate::routes::admin::invalidate_wallet_status_cache();
    }
    let message = if refused == 0 {
        format!("Stopped for {stopped} coin(s). Those coins are back to normal.")
    } else {
        format!("Stopped for {stopped} coin(s). {refused} could not be stopped any more (their last transaction is already out); they will finish and can be claimed.")
    };
    Ok(Json(
        json!({ "stopped": stopped, "not_stopped": refused, "message": message }),
    ))
}

/// `POST /admin/exit/claim` — the last step: send every claimable output to
/// the address. Never automatic.
pub async fn claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExitRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    let saved = state
        .db
        .call(|c| crate::settings::get(c, EXIT_DESTINATION_KEY))
        .await?;
    let (destination, typed_now) = settled_destination(&req, saved, &state.config.mode)?;
    authorize(&state, &headers, req.admin_password, req.code).await?;
    let c = client(&state)?;
    let live =
        ee::parse_live(&c.exits_live().await?).map_err(crate::wallet::WalletError::Unavailable)?;
    if !ee::any_claimable(&live) {
        return Err(AppError::BadRequest(
            "Nothing is ready to claim yet. The page says when it is.".into(),
        ));
    }
    let answer = c.claim_exits(&destination).await?;
    let txid = answer
        .get("txid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let detail = format!(
        "emergency withdrawal claimed to {}{}; the amount is what arrives after network fees",
        short(&destination),
        if txid.is_empty() {
            String::new()
        } else {
            format!(", transaction {txid}")
        }
    );
    state
        .db
        .call(move |conn| {
            conn.execute(
                "DELETE FROM settings WHERE key = ?1",
                rusqlite::params![ee::EXIT_CLAIMABLE_KEY],
            )?;
            audit(conn, "exit.claimed", &detail);
            record_exit_movement(conn, "exit_claim", 0, &destination, &detail)?;
            let _ = crate::alerts::queue_notice(
                conn,
                if typed_now {
                    "exit_claimed_new_address"
                } else {
                    "exit_claimed"
                },
            );
            Ok(())
        })
        .await?;
    crate::routes::admin::invalidate_wallet_status_cache();
    Ok(Json(json!({
        "claimed": true,
        "message": "Sent. It arrives at your address once the transaction confirms. If any fee money is left on the server, send it back with the button below.",
    })))
}

#[derive(Deserialize)]
pub struct OptInRequest {
    /// true = turn the emergency withdrawal on; false = turn it off.
    pub on: bool,
    #[serde(default)]
    pub admin_password: String,
    /// Authenticator code (or passkey approval), when two-step sign-in is on.
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/exit/optin` — turn the emergency withdrawal on or off. It is
/// off until the owner turns it on. Turning it on needs what an emergency
/// withdrawal itself needs (two-step sign-in on, the admin password, a code).
/// While it is on the server keeps at least [`ee::RESERVE_FLOOR_SATS`] of
/// regular Bitcoin for the fees and never sends it out. Turning it off needs
/// the password and, when two-step sign-in is on, a code; it frees the fee
/// money to be taken back. Refused while a withdrawal runs: that
/// money is in use. Starting, stopping and claiming a withdrawal never depend
/// on this switch, so an emergency is never blocked by it.
pub async fn set_opt_in(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OptInRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    if req.on {
        if let Some(off) = ee::not_enabled_reason(&state.config.mode, None) {
            return Err(AppError::BadRequest(off.into()));
        }
        authorize(&state, &headers, req.admin_password, req.code).await?;
    } else {
        require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;
        let c = client(&state).ok();
        if exit_is_still_running(&state, c.as_deref()).await? {
            return Err(AppError::BadRequest(
                "An emergency withdrawal is in progress. Wait until it has finished before turning this off: it is using the fee money.".into(),
            ));
        }
    }
    let on = req.on;
    state
        .db
        .call(move |conn| {
            ee::set_opted_in(conn, on)?;
            if on {
                audit(conn, "exit.turned_on", "emergency withdrawal turned on");
            } else {
                audit(conn, "exit.turned_off", "emergency withdrawal turned off");
            }
            Ok(())
        })
        .await?;
    let message = if on {
        "Turned on. The server now keeps at least 5,000 sats of regular Bitcoin for the fees and never sends that part out. Add it below."
    } else {
        "Turned off. Everything is sent on to your payout address as usual, and you can take the fee money back with the button below."
    };
    Ok(Json(json!({ "opted_in": on, "message": message })))
}

/// `POST /admin/exit/leftover` — send the fee money back. Refused while an exit
/// is still running (it may need that money). While the emergency withdrawal is
/// turned on, only what is above the 5,000-sat floor goes (after the fee).
pub async fn leftover(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExitRequest>,
) -> Result<Json<Value>, AppError> {
    require_session(&state, &headers).await?;
    // Fast refusal by mode; the wallet's own network is checked again after
    // sign-in, before the wallet is asked to move anything.
    if let Some(off) = ee::not_enabled_reason(&state.config.mode, None) {
        return Err(AppError::BadRequest(off.into()));
    }
    // While the emergency withdrawal is turned on (and none has started), at
    // least 5,000 sats of this money stays as its fee reserve (see below).
    let (opted_in, started) = state
        .db
        .call(|c| {
            Ok((
                ee::opted_in(c)?,
                crate::settings::get(c, ee::EXIT_STARTED_AT_KEY)?.is_some(),
            ))
        })
        .await?;
    // The address saved when a withdrawal was started binds only while that
    // withdrawal is still on record. Otherwise the address typed now is used,
    // never a stale one from an earlier, stopped withdrawal.
    let saved = state
        .db
        .call(|c| crate::settings::get(c, EXIT_DESTINATION_KEY))
        .await?;
    let destination = leftover_destination(&req, saved, started, &state.config.mode)?;
    authorize(&state, &headers, req.admin_password, req.code).await?;
    let c = client(&state)?;
    if let Some(off) = switched_off(&state, &c, true).await {
        return Err(AppError::BadRequest(off.into()));
    }
    let live =
        ee::parse_live(&c.exits_live().await?).map_err(crate::wallet::WalletError::Unavailable)?;
    if live.iter().any(|e| e.state != "claim-in-progress") {
        return Err(AppError::BadRequest(
            "Wait until the emergency withdrawal has finished: it may still need this money for fees.".into(),
        ));
    }
    let plan = if opted_in && !started {
        let _ = c.onchain_sync().await;
        let confirmed = c
            .onchain_balance_raw()
            .await
            .ok()
            .as_ref()
            .and_then(ee::confirmed_onchain_sats)
            .unwrap_or(0);
        // The wallet sends at a rate aimed at the next few blocks: estimate with the fast rate.
        let rate = c.onchain_fee_rates().await.map_err(|_| {
            AppError::BadRequest(
                "Could not read the network fee right now, so nothing was sent. Try again in a few minutes.".into(),
            )
        })?;
        ee::leftover_plan(true, false, confirmed, rate.fast_sat_per_vb)
            .map_err(AppError::BadRequest)?
    } else {
        ee::Leftover::Everything
    };
    let answer = match plan {
        ee::Leftover::Everything => c.onchain_drain(&destination).await?,
        ee::Leftover::Amount(sats) => c.onchain_send(&destination, sats).await?,
    };
    let txid = answer
        .get("txid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let tx = if txid.is_empty() {
        String::new()
    } else {
        format!(", transaction {txid}")
    };
    let detail = match plan {
        ee::Leftover::Everything => {
            format!("left-over on-chain money sent to {}{tx}", short(&destination))
        }
        ee::Leftover::Amount(sats) => format!(
            "{sats} sats of on-chain money sent to {}{tx} (5,000 kept for the emergency withdrawal)",
            short(&destination)
        ),
    };
    let amount = match plan {
        ee::Leftover::Everything => 0,
        ee::Leftover::Amount(sats) => sats,
    };
    state
        .db
        .call(move |conn| {
            audit(conn, "exit.leftover_sent", &detail);
            record_exit_movement(conn, "exit_leftover", amount, &destination, &detail)?;
            let _ = crate::alerts::queue_notice(conn, "exit_leftover_sent");
            Ok(())
        })
        .await?;
    crate::routes::admin::invalidate_wallet_status_cache();
    let message = match plan {
        ee::Leftover::Everything => "Sent the left-over on-chain money to your address.".to_string(),
        ee::Leftover::Amount(sats) => format!(
            "Sent {} sats to your address. At least {} sats stays on the server for the emergency withdrawal's fees.",
            crate::payout::commas(sats),
            crate::payout::commas(ee::RESERVE_FLOOR_SATS)
        ),
    };
    Ok(Json(json!({
        "sent": true,
        "txid": txid,
        "message": message,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    const TYPED: &str = "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7";

    fn typed() -> ExitRequest {
        ExitRequest {
            admin_password: String::new(),
            code: None,
            destination: Some(TYPED.into()),
            understood: false,
        }
    }

    #[test]
    fn leftover_money_never_goes_to_a_stale_address() {
        // A withdrawal was stopped earlier: its address is still saved, but
        // the address typed now is the one used.
        let d = leftover_destination(&typed(), Some(OLD.into()), false, "test").unwrap();
        assert_eq!(d, TYPED);
        // While a withdrawal is on record, its own address binds.
        let d = leftover_destination(&typed(), Some(OLD.into()), true, "test").unwrap();
        assert_eq!(d, OLD);
    }

    #[tokio::test]
    async fn emergency_withdrawal_movements_are_kept_with_the_transfers() {
        let db = crate::db::Db::open(":memory:").unwrap();
        db.call(|conn| {
            record_exit_movement(conn, "exit_start", 40_000, OLD, "started")?;
            record_exit_movement(conn, "exit_claim", 0, OLD, "claimed, transaction abc")?;
            record_exit_movement(conn, "exit_leftover", -5, OLD, "sent back")?;
            let rows: Vec<(String, i64, String, String)> = conn
                .prepare(
                    "SELECT kind, amount_sats, destination, status FROM settlements ORDER BY rowid",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<_, _>>()?;
            assert_eq!(
                rows,
                vec![
                    ("exit_start".into(), 40_000, OLD.into(), "broadcast".into()),
                    ("exit_claim".into(), 0, OLD.into(), "broadcast".into()),
                    ("exit_leftover".into(), 0, OLD.into(), "broadcast".into()),
                ]
            );
            // They are not counted as transfers to the payout wallet, and never
            // look like an unclear send.
            assert!(crate::wallet::settlement::unsettled_send(conn)?.is_none());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn exit_wallet_status_runs_concurrently_and_deduplicates_ark_info() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let ark_info_hits = Arc::new(AtomicUsize::new(0));
        let sync_finished = Arc::new(AtomicBool::new(false));
        let balance_saw_sync = Arc::new(AtomicBool::new(false));

        let cur = Arc::clone(&in_flight);
        let peak = Arc::clone(&max_in_flight);
        let ark_hits = Arc::clone(&ark_info_hits);
        let sync_done = Arc::clone(&sync_finished);
        let saw_sync = Arc::clone(&balance_saw_sync);

        let (base, _) = crate::wallet::barkd::mock::spawn(move |req| {
            let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(120));
            let resp = match req.route() {
                "/api/v1/onchain/sync" => {
                    sync_done.store(true, Ordering::SeqCst);
                    (200, "{}".to_string())
                }
                "/api/v1/onchain/balance" => {
                    if sync_done.load(Ordering::SeqCst) {
                        saw_sync.store(true, Ordering::SeqCst);
                    }
                    (
                        200,
                        r#"{"trusted_spendable_sat":10000,"confirmed_sat":10000,"total_sat":10000}"#
                            .to_string(),
                    )
                }
                "/api/v1/wallet/balance" => (200, r#"{"spendable_sat":25000}"#.to_string()),
                "/api/v1/exits/fee" => (
                    200,
                    r#"{"exit_fee_sat":1500,"claim_fee_sat":500,"total_sat":2000,"fundable":true}"#
                        .to_string(),
                ),
                "/api/v1/wallet/connected" => (200, r#"{"connected":true}"#.to_string()),
                "/api/v1/exits/status/live" => (200, "[]".to_string()),
                "/api/v1/wallet/vtxos" => (
                    200,
                    r#"[{"id":"v1","amount_sat":25000,"expiry_height":900500,"state":{"type":"spendable"}}]"#
                        .to_string(),
                ),
                "/api/v1/bitcoin/tip" => (200, r#"{"tip_height":900000}"#.to_string()),
                "/api/v1/wallet/ark-info" => {
                    ark_hits.fetch_add(1, Ordering::SeqCst);
                    (
                        200,
                        r#"{"network":"signet","vtxo_exit_delta":12}"#.to_string(),
                    )
                }
                _ => (404, "{}".to_string()),
            };
            cur.fetch_sub(1, Ordering::SeqCst);
            resp
        });

        let c = BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(base, "t")).unwrap();
        let t0 = Instant::now();
        let snap = fetch_exit_wallet_status(&c, Some(TYPED), Duration::from_secs(5)).await;
        let elapsed = t0.elapsed();

        assert_eq!(
            ark_info_hits.load(Ordering::SeqCst),
            1,
            "/wallet/ark-info must be fetched once, not twice"
        );
        assert!(
            balance_saw_sync.load(Ordering::SeqCst),
            "onchain_balance_raw must run after onchain_sync"
        );
        assert!(
            max_in_flight.load(Ordering::SeqCst) >= 4,
            "independent RPCs must run concurrently, peak={}",
            max_in_flight.load(Ordering::SeqCst)
        );
        assert!(
            elapsed < Duration::from_millis(850),
            "concurrent exit::status should finish near 2 RTTs (<850ms), took {elapsed:?}"
        );
        assert_eq!(snap.ark_sats, Some(25_000));
        assert_eq!(snap.connected, Some(true));
        assert_eq!(snap.ark_network.as_deref(), Some("signet"));
        assert!(!snap.live_error);
        assert!(snap.deadline.is_some());
        assert_eq!(
            snap.onchain.as_ref().and_then(ee::confirmed_onchain_sats),
            Some(10_000)
        );
    }

    #[tokio::test]
    async fn exit_wallet_status_returns_best_effort_cleanly_when_barkd_hangs() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 512];
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                    }
                });
            }
        });

        let c = BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(
            format!("http://{addr}/api/v1"),
            "t",
        ))
        .unwrap();
        let t0 = Instant::now();
        let snap = fetch_exit_wallet_status(&c, None, Duration::from_millis(200)).await;
        let elapsed = t0.elapsed();

        assert!(
            elapsed < Duration::from_millis(800),
            "hung barkd must return within bounded timeout, took {elapsed:?}"
        );
        assert!(snap.ark_sats.is_none());
        assert!(snap.onchain.is_none());
        assert!(snap.connected.is_none());
        assert!(snap.live.is_empty());
        assert!(snap.live_error);
        assert!(snap.deadline.is_none());
        assert!(snap.fee_answer.is_err());
    }

    #[tokio::test]
    async fn stale_finished_exit_markers_clear_once_barkd_confirms_empty_and_stay_fail_closed_otherwise(
    ) {
        use std::sync::atomic::{AtomicU8, Ordering};
        use std::sync::Arc;

        // 0 = empty live exits, 1 = one live exit, 2 = HTTP 500 error
        let mode = Arc::new(AtomicU8::new(0));
        let srv_mode = Arc::clone(&mode);
        let (base, _) = crate::wallet::barkd::mock::spawn(move |req| match req.route() {
            "/api/v1/exits/status/live" => match srv_mode.load(Ordering::SeqCst) {
                0 => (200, "[]".to_string()),
                1 => (
                    200,
                    r#"[{"vtxo_id":"v1","state":{"type":"awaiting-delta"}}]"#.to_string(),
                ),
                _ => (500, "internal error".to_string()),
            },
            "/api/v1/wallet/balance" => (200, r#"{"spendable_sat":25000}"#.to_string()),
            "/api/v1/onchain/sync" => (200, "{}".to_string()),
            "/api/v1/onchain/balance" => (
                200,
                r#"{"trusted_spendable_sat":10000,"confirmed_sat":10000,"total_sat":10000}"#
                    .to_string(),
            ),
            "/api/v1/exits/fee" => (
                200,
                r#"{"exit_fee_sat":1500,"claim_fee_sat":500,"total_sat":2000,"fundable":true}"#
                    .to_string(),
            ),
            "/api/v1/wallet/connected" => (200, r#"{"connected":true}"#.to_string()),
            "/api/v1/wallet/vtxos" => (200, "[]".to_string()),
            "/api/v1/bitcoin/tip" => (200, r#"{"tip_height":900000}"#.to_string()),
            "/api/v1/wallet/ark-info" => (
                200,
                r#"{"network":"signet","vtxo_exit_delta":12}"#.to_string(),
            ),
            _ => (404, "{}".to_string()),
        });

        let cfg = crate::config::Config {
            barkd_url: base.clone(),
            barkd_token: Some("t".to_string()),
            ..crate::config::Config::default()
        };
        let state = AppState {
            db: crate::db::Db::open(":memory:").unwrap(),
            config: Arc::new(cfg),
            rates: Arc::new(crate::rates::RateService::new()),
            wallet: Arc::new(crate::wallet::StubWallet::new()),
            webhooks: Arc::new(crate::webhook::WebhookEmitter::new(5)),
            pow: crate::pow::PowTracker::new(),
            logo_cache: crate::routes::brand::LogoCache::new(),
            pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache::new(),
        };
        let barkd = BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(base, "t")).unwrap();
        let now = crate::util::now_unix();

        let seed_markers = |state: &AppState, started_at: i64| {
            let db = state.db.clone();
            async move {
                db.call(move |conn| {
                    crate::settings::set(conn, ee::EXIT_STARTED_AT_KEY, &started_at.to_string())?;
                    crate::settings::set(conn, ee::EXIT_CLAIMABLE_KEY, "true")?;
                    crate::settings::set(conn, EXIT_DESTINATION_KEY, OLD)?;
                    Ok(())
                })
                .await
                .unwrap();
            }
        };
        let read_markers = |state: &AppState| {
            let db = state.db.clone();
            async move {
                db.call(|conn| {
                    Ok((
                        crate::settings::get(conn, ee::EXIT_STARTED_AT_KEY)?,
                        crate::settings::get(conn, ee::EXIT_CLAIMABLE_KEY)?,
                        crate::settings::get(conn, EXIT_DESTINATION_KEY)?,
                    ))
                })
                .await
                .unwrap()
            }
        };

        // 1. Inside 120s startup grace window: stays running even if live is empty.
        seed_markers(&state, now - 30).await;
        mode.store(0, Ordering::SeqCst);
        assert!(exit_is_still_running(&state, Some(&barkd)).await.unwrap());
        assert!(read_markers(&state).await.0.is_some());

        // 2. Older than 120s, but barkd errors: stays fail-closed.
        seed_markers(&state, now - 300).await;
        mode.store(2, Ordering::SeqCst);
        assert!(exit_is_still_running(&state, Some(&barkd)).await.unwrap());
        assert!(read_markers(&state).await.0.is_some());

        // 3. Older than 120s, barkd reports a live exit: stays running.
        mode.store(1, Ordering::SeqCst);
        assert!(exit_is_still_running(&state, Some(&barkd)).await.unwrap());
        assert!(read_markers(&state).await.0.is_some());

        // 4. Older than 120s, no barkd client available: stays fail-closed.
        assert!(exit_is_still_running(&state, None).await.unwrap());
        assert!(read_markers(&state).await.0.is_some());

        // 5. Older than 120s, barkd confirms zero live exits: clears all 3 markers.
        mode.store(0, Ordering::SeqCst);
        assert!(!exit_is_still_running(&state, Some(&barkd)).await.unwrap());
        assert_eq!(read_markers(&state).await, (None, None, None));

        // 6. POST /admin/exit/status also clears stale finished markers and omits
        // in_progress_since / stale destination in its response.
        seed_markers(&state, now - 300).await;
        let Json(body) = status(
            State(state.clone()),
            crate::routes::admin_session::AdminSession {
                token: String::new(),
            },
        )
        .await
        .unwrap();
        assert!(body["in_progress_since"].is_null());
        assert!(body["destination"].is_null());
        assert_eq!(read_markers(&state).await, (None, None, None));
    }
}
