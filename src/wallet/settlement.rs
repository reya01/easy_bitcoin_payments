//! Settlement engine (Phase 1, Custody Level 0).
//!
//! Coin renewals are managed automatically by `barkd 0.9.1+` (scheduled
//! delegated refreshes as an offline safety net, plus automatic self-signed
//! refreshes while online). This engine's job is **sweeping** the till:
//!
//! * Once the till holds the send minimum (`payout::sweep_min`), move all free
//!   funds to the merchant's own wallet: an Ark send when the destination is on
//!   the same ASP (e.g. their Arké wallet), or a cooperative offboard when it
//!   is an on-chain address.
//! * Hold automatic sweeps back while `barkd` is actively running a locking
//!   refresh round (`pending`, `ongoing`, `awaiting-confirmations`, or a
//!   next-round delegated refresh), without ever blocking on future scheduled
//!   delegated refreshes (`delegated-pending` with a `scheduled_height`).
//! * Pause all sweeps while an emergency exit runs (`routes::exit`), and keep
//!   the quiet sub-330-sat remainder note up to date for Home.
//!
//! An automatic ON-CHAIN sweep also waits until the network fee rate is at or
//! below `onchain_sweep_max_fee_sat_vb`; the merchant can always sweep by hand.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

use crate::config::Config;
use crate::db::Db;
use crate::error::AppError;
use crate::util::{new_id, now_unix};
use crate::wallet::barkd::{vtxo_expiry_unix, BarkdClient};

/// What one settlement tick did, for logs and tests.
#[derive(Debug, Default)]
pub struct TickReport {
    pub swept_sats: Option<i64>,
    pub sweep_refused: Option<String>,
    /// Money that is the shop's but could not be part of this send, and why.
    /// "Move my money now" shows it so the owner is never left wondering why
    /// not everything moved.
    pub held_back: Vec<HeldBack>,
}

/// One part of the till that cannot be sent yet. `kind` is one of
/// `renewing` (locked in a coin renewal round), `collecting` (a Lightning
/// payment still being collected) or `confirming` (waiting for confirmations).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack {
    pub kind: &'static str,
    pub sats: i64,
}

/// What cannot be sent right now, from the coins locked in a renewal round
/// (`locked_sats`, which the wallet may still count as spendable) and the
/// wallet's own "on its way" figures. Zero amounts are left out. A renewal
/// is counted once: the larger of the two figures, because the wallet may or
/// may not already count the locked coins in its round figure.
pub(crate) fn held_back_parts(
    locked_sats: i64,
    b: &crate::wallet::barkd::Balances,
) -> Vec<HeldBack> {
    let mut out = Vec::new();
    let renewing = locked_sats.max(b.pending_in_round_sats);
    for (kind, sats) in [
        ("renewing", renewing),
        ("collecting", b.claimable_lightning_sats),
        ("confirming", b.pending_board_sats),
    ] {
        if sats > 0 {
            out.push(HeldBack { kind, sats });
        }
    }
    out
}

/// How many sats (and coins) the wallet's own round list actively locks right
/// now: spendable coins named as inputs of a locking round participation
/// (`is_locking()`). Future scheduled delegated refreshes (`delegated-pending`
/// with `scheduled_height: Some(_)`) are NOT locking and stay 100% spendable.
pub(crate) fn locked_in_rounds(
    spendable: &[crate::wallet::barkd::Vtxo],
    participations: &[crate::wallet::barkd::RoundParticipation],
) -> (i64, usize) {
    let held: std::collections::HashSet<&str> = participations
        .iter()
        .filter(|p| p.is_locking())
        .flat_map(|p| p.inputs.iter().map(String::as_str))
        .collect();
    spendable
        .iter()
        .filter(|v| held.contains(v.id.as_str()))
        .fold((0i64, 0usize), |(sats, n), v| {
            (sats.saturating_add(v.amount_sats.max(0)), n + 1)
        })
}

// The sweep minimums and the smallest Ark payment live in `payout_rule`, the file the
// Kani proofs read; these names stay so every other path keeps working.
pub use crate::payout_rule::{
    ARK_MIN_SEND_SATS, MIN_ONCHAIN_SWEEP_EXCESS_SATS, MIN_SWEEP_EXCESS_SATS,
};

/// Bark 0.9's changelog: a payment that spends a coin under "about 1,300 sats"
/// can fail with an upgrade error when the wallet is Bark 0.8.1 or older and
/// the Ark server is 0.9 (see docs/dev/archive/BARK_0_9_REVIEW.md). Shown on Settings
/// as guidance next to the send minimum; nothing is forced. The figure is from
/// the changelog and is to be confirmed by Second.
pub const SMALL_COIN_SATS: i64 = 1_300;

/// What an on-chain withdrawal is assumed to weigh when the network fee is
/// estimated (virtual bytes). Deliberately on the high side.
pub const ONCHAIN_SEND_VBYTES_ESTIMATE: i64 = 400;

/// An on-chain withdrawal is held back unless at least this many sats would be
/// left for the owner after the estimated network fee: well above Bitcoin's
/// own dust limit (546) and Bark's isolation size (330), so what arrives is a
/// normal coin.
pub const ONCHAIN_MIN_ARRIVAL_SATS: i64 = 1_000;

/// The fee rate (sat/vB) assumed for the check above when the real one cannot
/// be read. Only a button press gets here (an automatic withdrawal that cannot
/// read fees waits, as before).
pub const UNREADABLE_FEE_GUESS_SAT_VB: i64 = 50;

/// `Some(plain words)` when an on-chain withdrawal of `total` sats would leave
/// too little after the estimated network fee at `fee_sat_vb`. Nothing is sent
/// then: the money stays in the till.
pub(crate) fn onchain_arrival_problem(total: i64, fee_sat_vb: i64) -> Option<String> {
    let fee = fee_sat_vb
        .max(0)
        .saturating_mul(ONCHAIN_SEND_VBYTES_ESTIMATE);
    let arrives = total.saturating_sub(fee);
    if arrives >= ONCHAIN_MIN_ARRIVAL_SATS {
        return None;
    }
    let what = if arrives <= 0 {
        format!(
            "The network fee for an on-chain withdrawal (about {fee} sats at today's fees) is more than the {total} sats that would be sent."
        )
    } else {
        format!(
            "Only about {arrives} sats would arrive after the network fee (about {fee} sats at today's fees)."
        )
    };
    Some(format!(
        "{what} That is too little to be worth sending, so nothing was sent and your money stays in the till. It goes out once there is more, or when fees are lower."
    ))
}

/// Setting: unix time of the last send the Ark server (or barkd) refused
/// because the wallet software is too old (`"0"` or missing = no such refusal).
pub const WALLET_UPDATE_NEEDED_KEY: &str = "wallet_update_needed_at";
/// After such a refusal the automatic transfer stops asking for this long
/// (then tries once more, so it resumes by itself after an update). "Move my
/// money now" always tries.
const UPDATE_NEEDED_PAUSE_SECS: i64 = 6 * 3600;
/// Home shows the "needs an update" line for this long after the last refusal
/// (a retry that is refused again renews it), and the phone alert is repeated
/// no sooner than this.
pub const UPDATE_NEEDED_SHOW_SECS: i64 = 24 * 3600;

/// Does this error from barkd say the wallet software is too old for the Ark
/// server? Bark 0.9's changelog says an older wallet "can fail with an upgrade
/// error" when it spends a small coin (docs/dev/archive/BARK_0_9_REVIEW.md). The exact
/// text is not yet confirmed by Second, so this looks for the words that any
/// such message must carry. A wrong guess only pauses the automatic transfer
/// for a few hours and shows a line on Home; no money is ever moved by it.
pub(crate) fn is_update_needed_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    [
        "upgrade",
        "outdated",
        "too old",
        "update your wallet",
        "unsupported client version",
        "unsupported wallet version",
    ]
    .iter()
    .any(|w| m.contains(w))
}

fn update_needed_at(conn: &Connection) -> i64 {
    crate::settings::get(conn, WALLET_UPDATE_NEEDED_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
}

/// The automatic transfer should not ask again yet.
pub(crate) fn update_needed_paused(conn: &Connection, now: i64) -> bool {
    let at = update_needed_at(conn);
    at > 0 && now - at < UPDATE_NEEDED_PAUSE_SECS
}

/// Home should show the "needs an update" line.
pub fn update_needed_showing(conn: &Connection, now: i64) -> bool {
    let at = update_needed_at(conn);
    at > 0 && now - at < UPDATE_NEEDED_SHOW_SECS
}

/// Remember a refusal for old wallet software; queue ONE phone alert (not one
/// per retry).
fn mark_update_needed(conn: &Connection, now: i64) -> Result<(), AppError> {
    let before = update_needed_at(conn);
    crate::settings::set(conn, WALLET_UPDATE_NEEDED_KEY, &now.to_string())?;
    if before <= 0 || now - before >= UPDATE_NEEDED_SHOW_SECS {
        crate::alerts::queue_notice(conn, "wallet_update_needed")?;
    }
    Ok(())
}

/// The smallest amount the wallet can renew: coins being refreshed must add
/// up to at least Bitcoin's taproot dust limit (pinned OpenAPI, refresh and
/// offboard requests: "must be >= P2TR_DUST"). The owner's signet test saw a
/// 136-sat renewal refused.
pub const MIN_RENEW_SATS: i64 = 330;

/// Settings keys for coins too small to renew (Home shows one plain line).
pub const TOO_SMALL_SATS_KEY: &str = "renewal_too_small_sats";
pub const TOO_SMALL_LAPSE_AT_KEY: &str = "renewal_too_small_lapse_at";

/// Show the quiet sub-330-sat note on Home when a tiny unrenewable remainder
/// is within this many seconds of expiring (48 hours).
const TOO_SMALL_WARN_SECS: i64 = 48 * 3600;

/// Legacy settings keys left over from pre-0.3.7 hand-rolled renewal tracking;
/// cleaned up once on startup/first tick so upgraded servers carry no stale state.
const LEGACY_REQUESTED_RENEWALS_KEY: &str = "renewals_requested";
const LEGACY_RENEWAL_TRIGGER_KEY: &str = "renewal_trigger_secs";

/// Quiet note for Home when the entire spendable balance is below
/// [`MIN_RENEW_SATS`] (330 sats) and approaching expiry. Pure.
pub(crate) fn too_small_note(
    spendable: &[crate::wallet::barkd::Vtxo],
    tip: Option<&crate::wallet::barkd::Tip>,
    now: i64,
) -> Option<(i64, Option<i64>)> {
    let total: i64 = spendable
        .iter()
        .fold(0i64, |acc, v| acc.saturating_add(v.amount_sats.max(0)));
    if total <= 0 || total >= MIN_RENEW_SATS {
        return None;
    }
    let soonest = spendable
        .iter()
        .filter_map(|v| vtxo_expiry_unix(v, tip))
        .min();
    let near = soonest.is_none_or(|t| t.saturating_sub(now) <= TOO_SMALL_WARN_SECS);
    near.then_some((total, soonest))
}

/// Close out any leftover `requested`/`waiting` renewal rows and obsolete
/// settings keys written by pre-0.3.7 versions before `barkd 0.9.1` took over
/// automatic renewals, so upgraded servers never stay stuck showing a phantom
/// pending renewal on Home.
pub(crate) fn retire_legacy_requested_renewals(conn: &Connection) -> Result<(), AppError> {
    conn.execute(
        "UPDATE settlements
         SET status = 'renewed',
             detail = 'renewals are now managed automatically by the wallet'
         WHERE kind = 'renew' AND status IN ('requested', 'waiting')",
        [],
    )?;
    delete_setting(conn, LEGACY_REQUESTED_RENEWALS_KEY)?;
    delete_setting(conn, LEGACY_RENEWAL_TRIGGER_KEY)?;
    Ok(())
}

/// An emergency withdrawal is running (see `exit_pause`).
struct ExitPause {
    reason: String,
}

/// One settlement cycle at a time, whoever starts it (the timer or the
/// owner's "move my money now" button), so two cycles never send the same
/// coins at once.
static CYCLE_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Hold off every transfer (automatic or "move my money now") until the guard
/// is dropped. Used while the emergency withdrawal takes over the coins.
pub(crate) async fn lock_cycle() -> tokio::sync::MutexGuard<'static, ()> {
    CYCLE_LOCK.lock().await
}

/// Pick VTXOs (largest first) until they cover `target` sats. Returns the
/// chosen ids and their total. Offboarding is per whole VTXO, so the total
/// can exceed `target` by up to one VTXO; it is never below it unless the
/// wallet holds less than `target` spendable.
pub(crate) fn select_vtxos_covering(
    vtxos: &[crate::wallet::barkd::Vtxo],
    target: i64,
) -> (Vec<String>, i64) {
    let mut sorted: Vec<&crate::wallet::barkd::Vtxo> = vtxos
        .iter()
        .filter(|v| !v.id.is_empty() && v.amount_sats > 0)
        .collect();
    sorted.sort_by_key(|v| std::cmp::Reverse(v.amount_sats));
    let (mut ids, mut total) = (Vec::new(), 0i64);
    for v in sorted {
        if total >= target {
            break;
        }
        ids.push(v.id.clone());
        total = total.saturating_add(v.amount_sats);
    }
    (ids, total)
}

/// Settings key: the id of the unsettled transfer the phone alert was already
/// sent for, so a long wait sends one alert, not one per check.
/// A "sending" line is shown to the owner as unclear only after this long.
const SENDING_SHOWN_AFTER_SECS: i64 = 120;
const TRANSFER_UNKNOWN_ALERTED_KEY: &str = "transfer_unknown_alerted";
/// A send must be at least this much older than the history entry it is
/// matched with, in the other direction: history times can differ a little.
const HISTORY_MATCH_SLACK_SECS: i64 = 300;
/// How far above the amount a matching history entry may be (network fee).
const HISTORY_MATCH_FEE_ROOM_SATS: i64 = 10_000;
/// An on-chain send whose coins are all still in the wallet this long after
/// the attempt did not happen (a withdrawal waits for an Ark round, and the
/// wallet can list coins in a round as free for up to about an hour).
const OFFBOARD_NOT_SENT_AFTER_SECS: i64 = 7_200;

/// A send whose outcome nobody knows: the server wrote "sending" and then
/// restarted, or the request timed out before an answer came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsettledSend {
    pub id: String,
    pub kind: String,
    pub amount_sats: i64,
    pub destination: String,
    pub created_at: i64,
    pub vtxos: Vec<String>,
}

/// The oldest transfer whose outcome is unknown, if any. Sends run one at a
/// time under [`CYCLE_LOCK`], so a "sending" line found when a cycle starts
/// was left behind by a restart.
pub fn unsettled_send(conn: &Connection) -> Result<Option<UnsettledSend>, AppError> {
    unsettled_send_older_than(conn, 0)
}

/// [`unsettled_send`], but a "sending" line counts only once it is at least
/// `sending_min_age_secs` old. Home and the owner's two buttons use this, so a
/// transfer that is merely in flight right now is never shown as unclear.
pub fn unsettled_send_older_than(
    conn: &Connection,
    sending_min_age_secs: i64,
) -> Result<Option<UnsettledSend>, AppError> {
    let row = conn
        .query_row(
            "SELECT id, kind, amount_sats, destination, created_at, detail FROM settlements
             WHERE status IN ('unknown', 'sending')
               AND (status = 'unknown' OR created_at <= ?1)
             ORDER BY created_at ASC, rowid ASC LIMIT 1",
            params![now_unix() - sending_min_age_secs],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    Ok(
        row.map(|(id, kind, amount_sats, destination, created_at, detail)| {
            let vtxos = detail
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|v| v.get("vtxos").cloned())
                .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
                .unwrap_or_default();
            UnsettledSend {
                id,
                kind,
                amount_sats,
                destination,
                created_at,
                vtxos,
            }
        }),
    )
}

/// Home should show the "a transfer may or may not have gone out" line.
pub fn transfer_unknown_showing(conn: &Connection) -> bool {
    matches!(
        unsettled_send_older_than(conn, SENDING_SHOWN_AFTER_SECS),
        Ok(Some(_))
    )
}

/// The owner says how an unknown transfer ended. Returns false if there was
/// none to settle.
pub fn resolve_unsettled(conn: &Connection, arrived: bool) -> Result<bool, AppError> {
    let Some(u) = unsettled_send_older_than(conn, SENDING_SHOWN_AFTER_SECS)? else {
        return Ok(false);
    };
    resolve_unsettled_by_id(conn, &u.id, arrived)
}

/// Resolve one specific unclear transfer by ID (only while it is still
/// `unknown` or `sending`).
pub fn resolve_unsettled_by_id(
    conn: &Connection,
    id: &str,
    arrived: bool,
) -> Result<bool, AppError> {
    let (status, detail) = if arrived {
        ("broadcast", "You confirmed it arrived.")
    } else {
        (
            "failed",
            "You confirmed it did not arrive; nothing was sent.",
        )
    };
    let changed = conn.execute(
        "UPDATE settlements SET status = ?1, detail = ?2
         WHERE id = ?3 AND status IN ('unknown', 'sending')",
        params![status, detail, id],
    )?;
    Ok(changed > 0)
}

/// Before the owner's "It did not arrive" is accepted: does the wallet's own
/// history show this transfer? `Ok(None)` = there is no unclear transfer,
/// `Ok(Some(true))` = the history shows it (so "did not arrive" would be wrong
/// and the money could be sent twice), `Ok(Some(false))` = it does not show.
/// An error means the history could not be read, which is NOT the same as
/// "not shown": the caller must refuse and ask to try again.
async fn load_already_sent(db: &Db, u: &UnsettledSend) -> Result<Vec<SentTransfer>, AppError> {
    let dest = u.destination.clone();
    let id = u.id.clone();
    let since = u.created_at - HISTORY_MATCH_SLACK_SECS - 86_400;
    db.call(move |conn| {
        // Exclude rows marked `broadcast` solely by manual owner confirmation
        // ("You confirmed it arrived.") because they have no verified barkd
        // history entry and must never claim a later real send's history row.
        let mut st = conn.prepare(
            "SELECT amount_sats, created_at FROM settlements
             WHERE destination = ?1 AND id <> ?2 AND status = 'broadcast'
               AND kind IN ('sweep_ark', 'sweep_onchain') AND created_at >= ?3
               AND COALESCE(detail, '') <> 'You confirmed it arrived.'",
        )?;
        let rows = st
            .query_map(params![dest, id, since], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
}

/// Remove at most one matching history entry per already-recorded broadcast
/// transfer to the same destination. Entries are matched chronologically
/// (oldest first, closest timestamp) within a bounded window around each
/// recorded send so newest-first history ordering or an older broadcast send
/// can never greedily claim a newer real send and defeat the double-send guard.
fn unclaimed_entries<'a>(
    u: &UnsettledSend,
    entries: &'a [crate::wallet::barkd::HistoryEntry],
    already_sent: &[SentTransfer],
) -> Vec<&'a crate::wallet::barkd::HistoryEntry> {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&i| entries[i].detected_at_unix().unwrap_or(i64::MAX));

    let u_floor = u.created_at - HISTORY_MATCH_SLACK_SECS;
    let mut used = vec![false; already_sent.len()];
    let mut claimed_entry = vec![false; entries.len()];

    for idx in order {
        let e = &entries[idx];
        if !e.sent_to_contains(&u.destination)
            || !e
                .status
                .as_deref()
                .is_none_or(|s| s.eq_ignore_ascii_case("successful"))
        {
            continue;
        }
        let (Some(n), Some(t)) = (e.outbound_sats(), e.detected_at_unix()) else {
            continue;
        };
        let best = already_sent
            .iter()
            .enumerate()
            .filter(|&(i, (amount, created_at))| {
                !used[i]
                    && n >= *amount
                    && n <= amount.saturating_add(HISTORY_MATCH_FEE_ROOM_SATS)
                    && t >= created_at.saturating_sub(HISTORY_MATCH_SLACK_SECS)
                    && t <= created_at.saturating_add(HISTORY_MATCH_SLACK_SECS)
                    // An older broadcast send from before this unclear send's
                    // window must never claim an entry inside this unclear
                    // send's window.
                    && !(*created_at < u_floor && t >= u_floor)
                    // A prior broadcast send (completed before `u` began under
                    // CYCLE_LOCK) must never claim an entry at/after `u`'s
                    // start time, nor steal an entry strictly closer to `u`
                    // than to itself (e.g. when its own history row is absent).
                    && !(*created_at < u.created_at
                        && (t >= u.created_at
                            || t.abs_diff(u.created_at) < t.abs_diff(*created_at)))
            })
            .min_by_key(|&(_, (_, created_at))| t.abs_diff(*created_at))
            .map(|(i, _)| i);
        if let Some(sent_idx) = best {
            used[sent_idx] = true;
            claimed_entry[idx] = true;
        }
    }

    entries
        .iter()
        .enumerate()
        .filter(|&(i, _)| !claimed_entry[i])
        .map(|(_, e)| e)
        .collect()
}

pub async fn unsettled_shows_in_history(
    client: &BarkdClient,
    db: &Db,
) -> Result<Option<bool>, AppError> {
    Ok(unsettled_shows_in_history_with_id(client, db)
        .await?
        .map(|(_, shows)| shows))
}

/// Like [`unsettled_shows_in_history`], also returning the checked settlement's
/// `id` so the caller can bind resolution to the exact transfer that was verified.
pub async fn unsettled_shows_in_history_with_id(
    client: &BarkdClient,
    db: &Db,
) -> Result<Option<(String, bool)>, AppError> {
    let Some(u) = db
        .call(|c| unsettled_send_older_than(c, SENDING_SHOWN_AFTER_SECS))
        .await?
    else {
        return Ok(None);
    };
    let already_sent = load_already_sent(db, &u).await?;
    let page = client.history().await?;
    Ok(Some((
        u.id.clone(),
        history_may_show_send_unclaimed(&u, &page.entries, &already_sent),
    )))
}

/// Could the wallet history show this send going out, or still going out?
/// The guard for the owner's "It did not arrive", so it is generous on
/// purpose: any movement to the same destination (or an outbound one whose
/// destinations cannot be read) that is not clearly older than the attempt,
/// whatever its amount, and whatever its status except a definite end
/// without sending (`failed`, `canceled`). A `pending` send is still on its
/// way: saying it did not arrive would let it be sent again.
#[cfg(test)]
pub(crate) fn history_may_show_send(
    u: &UnsettledSend,
    entries: &[crate::wallet::barkd::HistoryEntry],
) -> bool {
    history_may_show_send_unclaimed(u, entries, &[])
}

pub(crate) fn history_may_show_send_unclaimed(
    u: &UnsettledSend,
    entries: &[crate::wallet::barkd::HistoryEntry],
    already_sent: &[SentTransfer],
) -> bool {
    unclaimed_entries(u, entries, already_sent)
        .into_iter()
        .any(|e| {
            let ended_unsent = e.status.as_deref().is_some_and(|s| {
                s.eq_ignore_ascii_case("failed") || s.eq_ignore_ascii_case("canceled")
            });
            let names_it = match e.sent_to_destinations() {
                Some(_) => e.sent_to_contains(&u.destination),
                None => e.outbound_sats().is_some(),
            };
            !ended_unsent
                && names_it
                && e.detected_at_unix()
                    .is_none_or(|t| t >= u.created_at - HISTORY_MATCH_SLACK_SECS)
        })
}

/// Plain words for the sweep note and Home while a transfer is unclear.
pub const TRANSFER_UNKNOWN_NOTE: &str = "A transfer to your payout address may or may not have gone out: it was interrupted before the server heard back. Your money is safe either way. No more transfers are made until this is cleared, so it is not sent again by mistake. Check your payout wallet, then tell the server below whether it arrived.";

/// Did this failed send possibly go through anyway? A timeout, a dropped
/// connection after the request left, an ambiguous gateway/timeout/overload
/// status (`408`/`502`/`503`/`504`), or an answer we could not read: yes.
/// A clear refusal, a connection that never opened, or a plain HTTP 500
/// error answer (decided in AGENTS.md): no.
pub(crate) fn send_outcome_unknown(err: &crate::wallet::WalletError) -> bool {
    use crate::wallet::WalletError;
    match err {
        WalletError::Unavailable(m) => {
            m.contains("timed out")
                || m.contains("request failed")
                // Request timeout or gateway/overload errors say nothing about
                // whether the send already executed behind the boundary.
                || m.contains("HTTP 408")
                || m.contains("HTTP 502")
                || m.contains("HTTP 503")
                || m.contains("HTTP 504")
        }
        WalletError::Rejected(m) => m.contains("unparseable response") || m.contains("HTTP 408"),
    }
}

/// How many wallet-history entries look like this unclear send: outbound,
/// successful (or not yet reported either way), to the same destination, for
/// about the same amount, and not older than the attempt (minus a little
/// slack) nor in the future.
pub(crate) fn count_history_matches(
    u: &UnsettledSend,
    entries: &[crate::wallet::barkd::HistoryEntry],
    now: i64,
) -> usize {
    entries
        .iter()
        .filter(|e| {
            e.status
                .as_deref()
                .is_none_or(|s| s.eq_ignore_ascii_case("successful"))
                && e.outbound_sats().is_some_and(|n| {
                    n >= u.amount_sats && n <= u.amount_sats + HISTORY_MATCH_FEE_ROOM_SATS
                })
                && e.sent_to_contains(&u.destination)
                && e.detected_at_unix().is_some_and(|t| {
                    t >= u.created_at - HISTORY_MATCH_SLACK_SECS
                        && t <= now + HISTORY_MATCH_SLACK_SECS
                })
        })
        .count()
}

/// A transfer already marked sent: (amount in sats, when it was made).
pub(crate) type SentTransfer = (i64, i64);

/// Like [`count_history_matches`], but an entry that could just as well be a
/// transfer already marked sent to the same address is not counted. Found by
/// review (26 November 2026): without this, a timed-out send that really did
/// not go could be "confirmed" by an earlier, larger transfer's history entry,
/// and the records would show money paid out that was still in the wallet.
/// Such a send stays unclear, and the owner is asked.
pub(crate) fn count_unclaimed_history_matches(
    u: &UnsettledSend,
    entries: &[crate::wallet::barkd::HistoryEntry],
    now: i64,
    already_sent: &[SentTransfer],
) -> usize {
    entries
        .iter()
        .filter(|e| count_history_matches(u, std::slice::from_ref(e), now) == 1)
        .filter(|e| {
            !already_sent.iter().any(|(amount, created_at)| {
                e.outbound_sats().is_some_and(|n| {
                    n >= *amount && n <= amount.saturating_add(HISTORY_MATCH_FEE_ROOM_SATS)
                }) && e.detected_at_unix().is_some_and(|t| {
                    t >= created_at.saturating_sub(HISTORY_MATCH_SLACK_SECS)
                        && t <= created_at.saturating_add(HISTORY_MATCH_SLACK_SECS)
                })
            })
        })
        .count()
}

/// Could any wallet-history entry be this send, whatever its status or
/// amount? Used before concluding a send did NOT happen, so it counts
/// generously: any unclaimed movement naming the destination (or with a
/// `sent_to` we cannot read) that is not clearly older than the attempt.
pub(crate) fn any_history_trace(
    u: &UnsettledSend,
    entries: &[crate::wallet::barkd::HistoryEntry],
    already_sent: &[SentTransfer],
) -> bool {
    unclaimed_entries(u, entries, already_sent)
        .into_iter()
        .any(|e| {
            let names_it = match e.sent_to_destinations() {
                Some(_) => e.sent_to_contains(&u.destination),
                // An outbound movement whose destinations we cannot read could be it.
                None => e.outbound_sats().is_some(),
            };
            names_it
                && e.detected_at_unix()
                    .is_none_or(|t| t >= u.created_at - HISTORY_MATCH_SLACK_SECS)
        })
}

/// Do the wallet's round participations prove none of these coins is still
/// waiting in a round? `None` (the list could not be read) proves nothing,
/// and neither does an active participation whose coins we cannot read.
pub(crate) fn rounds_clear_of(
    coins: &[String],
    participations: Option<&[crate::wallet::barkd::RoundParticipation]>,
) -> bool {
    participations.is_some_and(|ps| {
        !ps.iter().any(|p| {
            p.is_locking() && (p.inputs.is_empty() || p.inputs.iter().any(|i| coins.contains(i)))
        })
    })
}

pub struct SettlementEngine {
    client: BarkdClient,
    db: Db,
    config: Arc<Config>,
    /// Whether one-time cleanup of pre-0.3.7 legacy `requested`/`waiting`
    /// renewal rows has already run on this engine instance.
    legacy_renewals_retired: AtomicBool,
    /// Last refused-sweep reason recorded, so a persistent refusal writes
    /// ONE `settlements` row instead of one per tick (was unbounded growth).
    last_refusal: std::sync::Mutex<Option<String>>,
}

impl SettlementEngine {
    pub fn new(client: BarkdClient, db: Db, config: Arc<Config>) -> Self {
        Self {
            client,
            db,
            config,
            legacy_renewals_retired: AtomicBool::new(false),
            last_refusal: std::sync::Mutex::new(None),
        }
    }

    fn forget_refusal(&self) {
        *self.last_refusal.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Run forever on the configured interval.
    pub async fn run(self) {
        let mut ticker = tokio::time::interval(Duration::from_secs(
            self.config.settlement_interval_secs.max(1),
        ));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        // SUPERVISION: one spawned task per tick so a panic is logged and the
        // engine keeps running.
        let this = Arc::new(self);
        loop {
            ticker.tick().await;
            let worker = Arc::clone(&this);
            match tokio::spawn(async move { worker.tick().await }).await {
                Ok(Ok(report)) if report.swept_sats.is_some() || report.sweep_refused.is_some() => {
                    tracing::info!(
                        swept_sats = ?report.swept_sats,
                        "settlement tick acted"
                    );
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => tracing::warn!(error = %err, "settlement tick failed"),
                Err(join_err) => {
                    tracing::error!(error = %join_err, "settlement tick PANICKED; continuing")
                }
            }
        }
    }

    /// One settlement cycle.
    pub async fn tick(&self) -> Result<TickReport, AppError> {
        self.cycle(false).await
    }

    /// The merchant pressed "move my money now": one cycle that sweeps the
    /// WHOLE till to the payout address, ignoring the send minimum and the
    /// on-chain fee limit (they asked for it).
    pub async fn sweep_now(&self) -> Result<TickReport, AppError> {
        self.cycle(true).await
    }

    /// While an emergency withdrawal runs, sweeps would fight it over the
    /// same coins, so the whole cycle pauses. Also keeps the "ready to claim"
    /// flag (Home, phone alert) up to date, and notices when the withdrawal is
    /// over.
    async fn exit_pause(&self) -> Result<Option<ExitPause>, AppError> {
        use crate::emergency_exit as ee;
        let started: Option<i64> = self
            .db
            .call(|c| crate::settings::get(c, ee::EXIT_STARTED_AT_KEY))
            .await?
            .and_then(|v| v.parse().ok());
        let live = match self.client.exits_live().await {
            Ok(v) => match ee::parse_live(&v) {
                Ok(parsed) => Some(parsed),
                Err(err) => {
                    tracing::warn!(error = %err, "settlement: unreadable exit status from barkd; staying paused");
                    None
                }
            },
            Err(err) => {
                if started.is_some() {
                    tracing::warn!(error = %err, "settlement: exit status unavailable; staying paused");
                }
                None
            }
        };
        let now = now_unix();
        let claimable = live.as_deref().is_some_and(ee::any_claimable);
        // Over: started a while ago and barkd lists nothing still running.
        let over =
            started.is_some_and(|t| now - t > 120) && live.as_ref().is_some_and(Vec::is_empty);
        let known = live.is_some();
        let running = live.as_ref().is_some_and(|l| !l.is_empty());
        // barkd runs an exit nobody started from Settings (for example one
        // carried over in a restored wallet folder): adopt it, so Home shows
        // the red line while sweeps are paused.
        let adopt = running && started.is_none();
        self.db
            .call(move |c| {
                if known {
                    if claimable {
                        crate::settings::set(c, ee::EXIT_CLAIMABLE_KEY, "true")?;
                    } else {
                        delete_setting(c, ee::EXIT_CLAIMABLE_KEY)?;
                    }
                }
                if over {
                    delete_setting(c, ee::EXIT_STARTED_AT_KEY)?;
                    delete_setting(c, ee::EXIT_DESTINATION_KEY)?;
                }
                if adopt {
                    crate::settings::set(c, ee::EXIT_STARTED_AT_KEY, &now.to_string())?;
                }
                Ok(())
            })
            .await?;
        let paused = live.is_none() || (started.is_some() && !over) || running;
        Ok(paused.then(|| ExitPause {
            reason: if started.is_some() || running {
                "An emergency withdrawal is in progress, so normal transfers are paused.".to_string()
            } else {
                "Could not confirm whether an emergency withdrawal is running, so normal transfers are paused until the wallet answers.".to_string()
            },
        }))
    }

    async fn cycle(&self, manual: bool) -> Result<TickReport, AppError> {
        let _one_at_a_time = CYCLE_LOCK.lock().await;
        let mut report = TickReport::default();
        if let Some(e) = self.exit_pause().await? {
            if manual {
                report.sweep_refused = Some(e.reason);
            }
            return Ok(report);
        }

        // One-time clean upgrade from pre-0.3.7 servers: close out any
        // leftover `requested`/`waiting` renewal rows so Home never stays
        // stuck showing a phantom renewal now that `barkd 0.9.1+` handles all
        // scheduled and automatic refreshes natively.
        if !self.legacy_renewals_retired.load(Ordering::Relaxed) {
            if let Err(err) = self.db.call(|c| retire_legacy_requested_renewals(c)).await {
                tracing::warn!(error = %err, "settlement: could not retire legacy renewal rows");
            } else {
                self.legacy_renewals_retired.store(true, Ordering::Relaxed);
            }
        }

        let vtxos = self.client.vtxos().await.map_err(AppError::from)?;
        let now = now_unix();

        // Keep Home's quiet sub-330-sat remainder note up to date (coins below
        // taproot dust cannot be renewed on Ark; best-effort, never blocks sweeps).
        let needs_tip = vtxos
            .spendable
            .iter()
            .any(|v| v.expires_at.is_none() && v.expiry_height.is_some());
        let tip = if needs_tip && !vtxos.spendable.is_empty() {
            let total_spendable: i64 = vtxos
                .spendable
                .iter()
                .fold(0i64, |acc, v| acc.saturating_add(v.amount_sats.max(0)));
            if total_spendable > 0 && total_spendable < MIN_RENEW_SATS {
                self.client.bitcoin_tip().await.ok()
            } else {
                None
            }
        } else {
            None
        };
        let too_small = too_small_note(&vtxos.spendable, tip.as_ref(), now);
        if let Err(err) = self
            .db
            .call(move |conn| {
                match too_small {
                    Some((sats, lapse)) => {
                        crate::settings::set(conn, TOO_SMALL_SATS_KEY, &sats.to_string())?;
                        match lapse {
                            Some(at) => {
                                crate::settings::set(conn, TOO_SMALL_LAPSE_AT_KEY, &at.to_string())?
                            }
                            None => delete_setting(conn, TOO_SMALL_LAPSE_AT_KEY)?,
                        }
                    }
                    None => {
                        delete_setting(conn, TOO_SMALL_SATS_KEY)?;
                        delete_setting(conn, TOO_SMALL_LAPSE_AT_KEY)?;
                    }
                }
                Ok(())
            })
            .await
        {
            tracing::warn!(error = %err, "settlement: could not save the too-small note");
        }

        // Sweep: move the free balance to the merchant's own wallet. Requires
        // a configured destination; an unset/blank one means sweeping stays off.
        // When the payout address is on-chain (and not locked by server config),
        // an opt-in pre-generated CSV address list supplies the next fresh
        // address; if the list is empty or exhausted, we fall back to the single
        // saved payout address so sweeps never stall.
        let cfg_destination = self.config.settlement_destination.clone();
        let cfg_locked = cfg_destination
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let mode = self.config.mode.clone();
        let Some((destination, pool_row_id)) = self
            .db
            .call(move |conn| {
                let Some(single) =
                    crate::payout::effective(conn, cfg_destination.as_deref(), &mode)?
                        .filter(|d| !d.trim().is_empty())
                else {
                    return Ok(None);
                };
                if !cfg_locked && crate::payout::Rail::of(&single) == crate::payout::Rail::Onchain {
                    match crate::payout_pool::peek_next(conn, now_unix(), &mode) {
                        Ok(Some((row_id, pool_addr))) => {
                            if crate::payout::Rail::of(&pool_addr) == crate::payout::Rail::Onchain
                                && crate::payout::check(&pool_addr, &mode).is_ok()
                            {
                                return Ok(Some((pool_addr, Some(row_id))));
                            }
                            tracing::warn!(
                                row_id,
                                mode = %mode,
                                "settlement: active payout pool address does not match current server network; falling back to single saved payout address"
                            );
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "settlement: payout pool address could not be decrypted; falling back to single saved payout address"
                            );
                        }
                    }
                }
                Ok(Some((single, None)))
            })
            .await?
        else {
            return Ok(report);
        };

        let balances = self.client.balances().await.map_err(AppError::from)?;
        let participations = match self.client.round_participations().await {
            Ok(p) => p,
            Err(err) => {
                // Fail closed: without the round list we cannot tell whether
                // coins are locked in a renewal. Treating "unknown" as "none"
                // could try to send coins that are still in a round (and at
                // worst turn a transient read error into an unclear transfer).
                tracing::warn!(error = %err, "settlement: round list unavailable; not sending this cycle");
                report.sweep_refused = Some(
                    "Could not check whether your coins are being renewed right now, so nothing was sent. Try again in a minute.".to_string(),
                );
                return Ok(report);
            }
        };
        // Only actively locking rounds hold coins back from sweeping; future
        // scheduled delegated refreshes (`delegated-pending` with
        // `scheduled_height: Some(_)`) stay 100% spendable.
        let in_round: std::collections::HashSet<String> = participations
            .iter()
            .filter(|p| p.is_locking())
            .flat_map(|p| p.inputs.iter().cloned())
            .collect();

        // Coins locked in a renewal round are not sendable yet. The wallet may
        // still count them as spendable for a while (up to about an hour), and
        // a send that picks one fails. An automatic sweep waits until the round
        // is done (at most a couple of hours); the owner's button sends what is
        // free now.
        let locked_sats: i64 = vtxos
            .spendable
            .iter()
            .filter(|v| in_round.contains(&v.id))
            .fold(0i64, |acc, v| acc.saturating_add(v.amount_sats.max(0)));
        report.held_back = held_back_parts(locked_sats, &balances);
        if crate::payout_rule::locked_coins_hold_automatic_sweep(locked_sats, manual) {
            self.forget_refusal();
            return Ok(report);
        }
        let free_coins: Vec<crate::wallet::barkd::Vtxo> = vtxos
            .spendable
            .iter()
            .filter(|v| !in_round.contains(&v.id))
            .cloned()
            .collect();
        // A transfer whose outcome is unknown (interrupted or timed out). This is
        // checked BEFORE anything about the amount, so it is settled or alerted
        // even when the till is now empty (the send may have taken everything).
        // Try to
        // settle it from the wallet's history; if that is not clear, send nothing,
        // automatic or button, until the owner says how it ended.
        if let Some(unsettled) = self.db.call(|c| unsettled_send(c)).await? {
            let free_ids: Vec<String> = free_coins.iter().map(|v| v.id.clone()).collect();
            if !self.settle_from_history(&unsettled, &free_ids).await? {
                self.db
                    .call(|c| {
                        // Make sure a restart-left "sending" line is shown as unknown.
                        c.execute(
                            "UPDATE settlements SET status = 'unknown' WHERE status = 'sending'",
                            [],
                        )?;
                        Ok(())
                    })
                    .await?;
                self.alert_transfer_unknown().await?;
                report.sweep_refused = Some(TRANSFER_UNKNOWN_NOTE.to_string());
                return Ok(report);
            }
            // The unclear transfer is now settled. The coin list and balance above were read
            // BEFORE the wallet history, so they may still count coins that very transfer
            // spent. Sending from them could try to send money that is already gone, or
            // send the wrong amount. Stop here: the next check reads everything fresh.
            if manual {
                report.sweep_refused = Some(
                    "An earlier unclear transfer was just settled from the wallet history. Nothing else was sent in this step, so the numbers on screen are fresh: press the button again to send what is free.".to_string(),
                );
            }
            return Ok(report);
        }
        let offchain = crate::payout_rule::free_sats(balances.offchain_sats, locked_sats);
        // Nothing stays behind: everything that is free is sent.
        let excess = offchain;
        // Nothing to send (or not yet worth sending) ends any refusal being
        // remembered, so the same refusal later is recorded again instead of
        // being taken for the old one.
        if excess <= 0 {
            self.forget_refusal();
            if manual && locked_sats > 0 {
                report.sweep_refused = Some(
                    "The Ark server is renewing your coins right now, so they cannot be sent for a little while (usually under an hour). Nothing is lost: try again later, or the automatic transfer sends them once the renewal is done.".to_string(),
                );
            }
            return Ok(report);
        }
        // The Ark server refused this wallet's software as too old a little while
        // ago: do not keep asking every few minutes (the button still tries).
        if !manual
            && self
                .db
                .call(|c| Ok(update_needed_paused(c, now_unix())))
                .await?
        {
            tracing::info!("automatic transfer paused: the wallet software needs an update");
            return Ok(report);
        }
        // An automatic sweep waits until the excess is worth sending, so the
        // payout wallet receives a few bigger coins instead of many tiny ones.
        // "Move my money now" always sends whatever is there.
        // The owner's number from Settings for this kind of address (never
        // under its floor), else the floor. When it is reached, the whole free
        // balance goes in one send.
        let rail = crate::payout::Rail::of(&destination);
        let min_excess = self
            .db
            .call(move |c| crate::payout::sweep_min(c, rail))
            .await?;
        if crate::payout_rule::automatic_sweep_waits(manual, excess, min_excess) {
            self.forget_refusal();
            return Ok(report);
        }

        // Last line of defence: re-check the address at the moment of use (the
        // same checks as when it was saved: checksum, form, network). Anything
        // that fails is refused and shown on the dashboard, never sent.
        let mut refused = crate::payout::check(&destination, &self.config.mode)
            .err()
            .map(|why| format!("payout address refused: {why}"));
        // An Ark address for a different Ark server is never sent to: only a
        // definite mismatch refuses; if the server key or the address cannot
        // be read, barkd's own checks decide.
        if refused.is_none() && crate::config::is_ark_destination(&destination) {
            if let Ok(Some(key)) = self.client.ark_server_pubkey().await {
                if crate::payout::ark_address_on_server(&destination, &key) == Some(false) {
                    refused = Some(
                        format!(
                            "payout address refused: it is an Ark address on a different Ark server than this wallet uses, so nothing was sent. {} Then save the new address under Settings.",
                            crate::payout::ark_server_advice(&self.config.mode)
                        ),
                    );
                }
            }
        }
        if let Some(reason) = refused {
            tracing::error!(%reason, "sweep refused");
            report.sweep_refused = Some(reason.clone());
            if !self.remember_refusal(&reason) {
                let dest = destination.clone();
                self.db
                    .call(move |conn| {
                        record(
                            conn,
                            "sweep_refused",
                            excess,
                            &dest,
                            "failed",
                            Some(&reason),
                        )
                    })
                    .await?;
            }
            return Ok(report);
        }

        // Route Ark addresses to the Ark-send path; anything else is treated
        // as an on-chain destination.
        let ark = crate::config::is_ark_destination(&destination);
        let kind = if ark { "sweep_ark" } else { "sweep_onchain" };

        // 3. On-chain fee limit. An automatic on-chain withdrawal waits for
        //    cheap fees; Ark sweeps (almost free) and manual sweeps do not.
        //    If the fee rate cannot be read we postpone: never overpay blind.
        let mut fetched_fee_rate: Option<i64> = None;
        if !ark && !manual {
            let max = self.config.onchain_sweep_max_fee_sat_vb;
            let waiting = match self.client.onchain_fee_rates().await {
                Ok(r) if r.regular_sat_per_vb <= max => {
                    fetched_fee_rate = Some(r.regular_sat_per_vb);
                    None
                }
                Ok(_) => Some(format!(
                    "waiting for on-chain fees to drop to {max} sat/vB or less"
                )),
                Err(err) => {
                    tracing::warn!(error = %err, "could not read on-chain fee rates");
                    Some("could not read on-chain fee rates; withdrawal postponed".to_string())
                }
            };
            if let Some(reason) = waiting {
                tracing::info!(%reason, "on-chain sweep postponed");
                report.sweep_refused = Some(reason.clone());
                if !self.remember_refusal(&reason) {
                    let dest = destination.clone();
                    self.db
                        .call(move |conn| {
                            record(conn, kind, excess, &dest, "waiting", Some(&reason))
                        })
                        .await?;
                }
                return Ok(report);
            }
        }
        // (A refusal remembered from an earlier check is forgotten only once a
        // send really goes ahead, below, so a held-back send is written once.)
        let (amount, send_id, result) = if ark {
            if crate::payout_rule::ark_send_too_small(excess) {
                let reason = format!(
                    "Only {excess} sats are free, which is too small to send (the smallest payment is {ARK_MIN_SEND_SATS} sats). Nothing was sent: it stays in your till and goes out with the next payments."
                );
                return self
                    .hold_send(report, kind, excess, &destination, reason)
                    .await;
            }
            self.forget_refusal();
            let send_id = self.begin_send(kind, excess, &destination, &[]).await?;
            (
                excess,
                send_id,
                self.client.ark_send(&destination, excess).await,
            )
        } else {
            // R8: offboard only enough whole VTXOs to cover the excess
            // (largest first) via /wallet/offboard/vtxos, leaving the rest
            // as the till. Overshoot is at most one VTXO.
            let (ids, total) = select_vtxos_covering(&free_coins, excess);
            if ids.is_empty() {
                return Ok(report);
            }
            // Net-amount check: never send an amount the network fee would eat
            // (or leave as a dust coin). Held back, nothing leaves the till.
            let fee_rate = match fetched_fee_rate {
                Some(r) => r,
                None => match self.client.onchain_fee_rates().await {
                    Ok(r) => r.regular_sat_per_vb,
                    Err(_) => UNREADABLE_FEE_GUESS_SAT_VB,
                },
            };
            if let Some(reason) = onchain_arrival_problem(total, fee_rate) {
                return self
                    .hold_send(report, kind, total, &destination, reason)
                    .await;
            }
            self.forget_refusal();
            let send_id = self.begin_send(kind, total, &destination, &ids).await?;
            if let Some(row_id) = pool_row_id {
                let mut marked = false;
                let mut last_err = None;
                for _ in 0..2 {
                    let sid = send_id.clone();
                    match self
                        .db
                        .call(move |conn| {
                            crate::payout_pool::mark_used(conn, row_id, &sid, now_unix())
                        })
                        .await
                    {
                        Ok(()) => {
                            marked = true;
                            break;
                        }
                        Err(err @ AppError::Conflict(_)) => {
                            last_err = Some(err);
                            break;
                        }
                        Err(err) => {
                            last_err = Some(err);
                        }
                    }
                }
                if !marked {
                    let msg = last_err
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "unknown error".to_string());
                    tracing::error!(
                        error = %msg,
                        "settlement: could not mark pooled payout address used; aborting send before broadcast"
                    );
                    let sid = send_id.clone();
                    let detail = format!(
                        "aborted before broadcast: could not mark pooled address used ({msg})"
                    );
                    let _ = self
                        .db
                        .call(move |conn| {
                            conn.execute(
                                "UPDATE settlements SET status = 'failed', detail = ?1 WHERE id = ?2",
                                params![detail, sid],
                            )?;
                            Ok(())
                        })
                        .await;
                    return Err(AppError::Internal(
                        "could not mark pooled payout address used before sending".into(),
                    ));
                }
            }
            (
                total,
                send_id,
                self.client.offboard_vtxos(&destination, &ids).await,
            )
        };

        match result {
            Ok(receipt) => {
                let detail = serde_json::to_string(&receipt).unwrap_or_else(|_| "{}".to_string());
                self.db
                    .call(move |conn| {
                        conn.execute(
                            "UPDATE settlements SET status = 'broadcast', detail = ?1 WHERE id = ?2",
                            params![detail, send_id],
                        )?;
                        // A send went through: the software is not too old.
                        crate::settings::set(conn, WALLET_UPDATE_NEEDED_KEY, "0")
                    })
                    .await?;
                report.swept_sats = Some(amount);
                crate::routes::admin::invalidate_wallet_status_cache();
                tracing::info!(kind, amount_sats = amount, "settlement sweep sent");
            }
            Err(err) => {
                let mut reason = err.to_string();
                tracing::warn!(error = %reason, "settlement sweep failed");
                let too_old = is_update_needed_error(&reason);
                if crate::payout_rule::after_failed_send(too_old, send_outcome_unknown(&err))
                    == crate::payout_rule::Journal::Unknown
                {
                    // The request may have gone through. Do not call it failed
                    // and do not try again: write it down as unknown and stop
                    // sending until it is settled (from the wallet's history,
                    // or by the owner).
                    let note = reason.clone();
                    self.db
                        .call(move |conn| mark_unknown(conn, &send_id, &note))
                        .await?;
                    crate::routes::admin::invalidate_wallet_status_cache();
                    report.sweep_refused = Some(TRANSFER_UNKNOWN_NOTE.to_string());
                    self.alert_transfer_unknown().await?;
                    return Ok(report);
                }
                // A clear "no": nothing left the till, so the journal line goes
                // and any pooled address reserved for this send is returned to
                // the pool so transient outages do not burn fresh addresses.
                self.db
                    .call(move |conn| {
                        let tx = conn.unchecked_transaction()?;
                        if let Some(row_id) = pool_row_id {
                            crate::payout_pool::release_unused(&tx, row_id, &send_id)?;
                        }
                        tx.execute("DELETE FROM settlements WHERE id = ?1", params![send_id])?;
                        tx.commit()?;
                        Ok(())
                    })
                    .await?;
                if too_old {
                    reason = format!(
                        "Your wallet software is too old for the Ark server and needs an update. Your money is safe. ({reason})"
                    );
                }
                report.sweep_refused = Some(reason.clone());
                let dest = destination.clone();
                self.db
                    .call(move |conn| {
                        record_failure(conn, kind, amount, &dest, &reason)?;
                        if too_old {
                            mark_update_needed(conn, now_unix())?;
                        }
                        Ok(())
                    })
                    .await?;
            }
        }

        Ok(report)
    }
}

/// Mark a journal line "unknown" and keep why. The line's detail is JSON that
/// names the coins the send used (`{"vtxos": [...]}`), and the check that settles
/// an unclear on-chain send reads those coins back. So the reason goes in as one
/// more JSON field; putting it in front as plain text would make the detail
/// unreadable and the coins would be lost to that check.
fn mark_unknown(conn: &Connection, send_id: &str, note: &str) -> Result<(), AppError> {
    conn.execute(
        "UPDATE settlements SET status = 'unknown', detail = CASE
             WHEN json_valid(detail) THEN json_set(detail, '$.note', ?1)
             ELSE json_object('note', ?1, 'earlier', detail) END
         WHERE id = ?2",
        params![note, send_id],
    )?;
    Ok(())
}

impl SettlementEngine {
    /// Write the "sending" line BEFORE the irreversible call, so a crash or a
    /// timeout leaves a trace instead of nothing.
    async fn begin_send(
        &self,
        kind: &'static str,
        amount: i64,
        destination: &str,
        vtxo_ids: &[String],
    ) -> Result<String, AppError> {
        let detail = serde_json::json!({ "vtxos": vtxo_ids }).to_string();
        let dest = destination.to_string();
        self.db
            .call(move |conn| record_id(conn, kind, amount, &dest, "sending", Some(&detail)))
            .await
    }

    /// One phone alert per unknown transfer, not one per check.
    async fn alert_transfer_unknown(&self) -> Result<(), AppError> {
        self.db
            .call(|conn| {
                let Some(u) = unsettled_send(conn)? else {
                    return Ok(());
                };
                if crate::settings::get(conn, TRANSFER_UNKNOWN_ALERTED_KEY)?.as_deref()
                    != Some(u.id.as_str())
                {
                    crate::alerts::queue_notice(conn, "transfer_unknown")?;
                    crate::settings::set(conn, TRANSFER_UNKNOWN_ALERTED_KEY, &u.id)?;
                }
                Ok(())
            })
            .await
    }

    /// Try to settle an unknown transfer without bothering the owner: if the
    /// wallet's history shows exactly one matching outbound movement (same
    /// destination, about the amount, recent enough) it went out; if it was an
    /// on-chain send and every coin it named is still free in the wallet well
    /// after the attempt, it did not. Anything less clear stays unknown.
    async fn settle_from_history(
        &self,
        u: &UnsettledSend,
        free_coin_ids: &[String],
    ) -> Result<bool, AppError> {
        let Ok(page) = self.client.history().await else {
            return Ok(false);
        };
        let already_sent = load_already_sent(&self.db, u).await?;
        let matches = count_unclaimed_history_matches(u, &page.entries, now_unix(), &already_sent);
        let id = u.id.clone();
        if matches == 1 {
            self.db
                .call(move |conn| {
                    conn.execute(
                        "UPDATE settlements SET status = 'broadcast', detail = 'Confirmed from the wallet history after an interruption.' WHERE id = ?1",
                        params![id],
                    )?;
                    Ok(())
                })
                .await?;
            return Ok(true);
        }
        // "Not sent" is concluded only on positive evidence from the wallet,
        // never from time alone: every coin is still free, the wallet lists
        // none of them in a round, and its history shows no unclaimed movement
        // at all that could be this send.
        if matches == 0
            && u.kind == "sweep_onchain"
            && !u.vtxos.is_empty()
            && now_unix() - u.created_at >= OFFBOARD_NOT_SENT_AFTER_SECS
            && u.vtxos.iter().all(|v| free_coin_ids.contains(v))
            && !any_history_trace(u, &page.entries, &already_sent)
            && rounds_clear_of(
                &u.vtxos,
                self.client.round_participations().await.ok().as_deref(),
            )
        {
            self.db
                .call(move |conn| {
                    conn.execute(
                        "UPDATE settlements SET status = 'failed', detail = 'The coins are still in the wallet, so nothing was sent.' WHERE id = ?1",
                        params![id],
                    )?;
                    Ok(())
                })
                .await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Remember `reason` as the latest refusal/postponement and return `true`
    /// if the exact same reason was already recorded (so we don't spam the
    /// `settlements` table on every tick).
    fn remember_refusal(&self, reason: &str) -> bool {
        let mut last = self.last_refusal.lock().unwrap_or_else(|e| e.into_inner());
        let same = last.as_deref() == Some(reason);
        if !same {
            *last = Some(reason.to_string());
        }
        same
    }

    /// A send that is held back on purpose (too small to be worth it): shown as
    /// the sweep's plain-words note, and written once as a "waiting" line, not
    /// once per check. Nothing leaves the till.
    async fn hold_send(
        &self,
        mut report: TickReport,
        kind: &'static str,
        amount: i64,
        destination: &str,
        reason: String,
    ) -> Result<TickReport, AppError> {
        tracing::info!(%reason, kind, "sweep held back");
        report.sweep_refused = Some(reason.clone());
        if !self.remember_refusal(&reason) {
            let dest = destination.to_string();
            self.db
                .call(move |conn| record(conn, kind, amount, &dest, "waiting", Some(&reason)))
                .await?;
        }
        Ok(report)
    }
}

fn record(
    conn: &Connection,
    kind: &str,
    amount_sats: i64,
    destination: &str,
    status: &str,
    detail: Option<&str>,
) -> Result<(), AppError> {
    record_id(conn, kind, amount_sats, destination, status, detail).map(|_| ())
}

/// Record a failed sweep send.
///
/// The same failure repeating every cycle (same kind, same destination, same
/// reason, and nothing recorded for that kind since) does not add a line each
/// time. It refreshes the existing line instead: new time and current amount.
/// So the activity list does not fill up, while Home and the phone alerts, which
/// read the newest line, keep seeing the failure for as long as it lasts. A
/// different reason, or any other outcome in between (a sent sweep, a wait for
/// fees), starts a new line as before.
fn record_failure(
    conn: &Connection,
    kind: &str,
    amount_sats: i64,
    destination: &str,
    reason: &str,
) -> Result<(), AppError> {
    let latest: Option<(String, String, Option<String>, String)> = conn
        .query_row(
            "SELECT id, status, detail, destination FROM settlements
             WHERE kind = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
            params![kind],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((id, status, detail, dest)) = latest {
        if status == "failed" && detail.as_deref() == Some(reason) && dest == destination {
            conn.execute(
                "UPDATE settlements SET created_at = ?1, amount_sats = ?2 WHERE id = ?3",
                params![now_unix(), amount_sats, id],
            )?;
            return Ok(());
        }
    }
    record(conn, kind, amount_sats, destination, "failed", Some(reason))
}

/// [`record`], returning the new row's id.
fn record_id(
    conn: &Connection,
    kind: &str,
    amount_sats: i64,
    destination: &str,
    status: &str,
    detail: Option<&str>,
) -> Result<String, AppError> {
    let id = new_id("stl");
    let now = now_unix();
    // The dollar price at this moment, for the owner's bookkeeping. Blank when
    // no recent price is saved: never guessed.
    let (fiat_currency, fiat_amount, rate, rate_source) =
        match crate::rates::saved_quote(conn, "USD", now) {
            Some(q) => (
                Some(q.currency),
                Some(format!(
                    "{:.2}",
                    amount_sats as f64 / 100_000_000.0 * q.fiat_per_btc
                )),
                Some(format!("{:.2}", q.fiat_per_btc)),
                Some(q.source),
            ),
            None => (None, None, None, None),
        };
    conn.execute(
        "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at,
                                  fiat_currency, fiat_amount, rate, rate_source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id,
            kind,
            amount_sats,
            destination,
            status,
            detail,
            now,
            fiat_currency,
            fiat_amount,
            rate,
            rate_source
        ],
    )?;
    Ok(id)
}

fn delete_setting(conn: &Connection, key: &str) -> Result<(), AppError> {
    let exists: Option<i64> = conn
        .query_row("SELECT 1 FROM settings WHERE key = ?1", params![key], |r| {
            r.get(0)
        })
        .optional()?;
    if exists.is_some() {
        conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
