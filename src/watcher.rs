//! Payment watcher: polls the wallet's payment history and drives the
//! invoice state machine; keeps the VTXO expiry queue in sync with the
//! wallet's live VTXO list.
//!
//! Polling today (barkd exposes no subscription we rely on); a subscription
//! adapter can be added later behind the same `tick` contract. The loop,
//! address matching, state transitions, and webhook emission are real and
//! unit-tested — the wallet source is injected through `WalletAdapter`
//! (barkd in production, fakes in tests).
//!
//! The history cursor is persisted in the `settings` table so a restart
//! loses nothing; re-delivered payments are deduped by the payments table's
//! unique VTXO/txid guards, so at-least-once polling is safe.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::db::Db;
use crate::error::AppError;
use crate::invoice;
use crate::models::InvoiceStatus;
use crate::store;
use crate::util::{now_unix, to_rfc3339};
use crate::wallet::{WalletAdapter, WalletPayment, WalletVtxo};
use crate::webhook::WebhookEmitter;

/// UNIX time of the last watcher tick that completed without error; 0 until
/// the first one. Surfaced by `/api/v1/health` so a wedged or crash-looping
/// watcher is visible to monitoring (beta hardening).
pub static LAST_TICK_UNIX: AtomicI64 = AtomicI64::new(0);

/// Did the late payment just written for `address` belong to a manual invoice
/// or Pay Page invoice (so the owner gets the immediate late-payment notice)?
fn late_payment_is_for_manual_invoice(
    conn: &rusqlite::Connection,
    address: &str,
    amount_sats: i64,
    detected_at: i64,
) -> Result<bool, AppError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM unmatched_payments u
                         JOIN invoices i ON i.id = u.invoice_id
                        WHERE u.address = ?1 AND u.amount_sats = ?2
                          AND u.detected_at = ?3 AND i.source IN ('manual', 'pay_link'))",
        rusqlite::params![address, amount_sats, detected_at],
        |r| r.get(0),
    )?)
}

/// How long a remembered-as-handled wallet entry is trusted before the
/// watcher forgets everything and reads the whole history again. The database
/// guards are the real protection; this is only the safety net for the
/// shortcut below.
const HANDLED_FULL_PASS_SECS: i64 = 3_600;

/// Time to look at every wallet entry again (once an hour)? Skipping only
/// saves work: the database's unique checks keep every payment single either
/// way. Size bounding is handled incrementally by [`HandledCache`] so crossing
/// [`HANDLED_MAX`] never clears the whole cache on every tick.
fn full_pass_due(now: i64, last_full_pass: i64) -> bool {
    now - last_full_pass >= HANDLED_FULL_PASS_SECS
}

/// Upper bound on remembered entries (about 100 bytes each). Past it the oldest
/// remembered entries are evicted incrementally (FIFO) rather than wiping the
/// entire set.
const HANDLED_MAX: usize = 50_000;

/// Bounded, insertion-ordered cache of wallet history entries already recorded
/// in SQLite. Keeps memory capped at `max_entries` without triggering a
/// full-history re-scan every tick once a merchant's wallet exceeds
/// [`HANDLED_MAX`] payments.
struct HandledCache {
    entries: HashSet<Arc<str>>,
    order: VecDeque<Arc<str>>,
    last_full_pass: i64,
    max_entries: usize,
}

impl HandledCache {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: HashSet::new(),
            order: VecDeque::new(),
            last_full_pass: 0,
            max_entries,
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn contains(&self, key: &str) -> bool {
        self.entries.contains(key)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn insert(&mut self, key: String) {
        if self.max_entries == 0 || self.entries.contains(key.as_str()) {
            return;
        }
        while self.entries.len() >= self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                self.entries.clear();
                break;
            }
        }
        let shared: Arc<str> = Arc::from(key);
        self.entries.insert(Arc::clone(&shared));
        self.order.push_back(shared);
    }
}

/// `settings` key holding the persisted history cursor (UNIX seconds).
const HISTORY_CURSOR_KEY: &str = "watcher.history_cursor";

/// When the watcher first failed to save a payment it could see in the wallet
/// (unix seconds; empty or 0 = no trouble). Cleared by the next clean tick.
pub const SAVE_TROUBLE_KEY: &str = "payment_save_trouble_at";
/// Set once the phone alert for the current trouble has been queued, so a long
/// outage sends one alert, not one per retry.
const SAVE_TROUBLE_ALERTED_KEY: &str = "payment_save_trouble_alerted";
/// The latest failure (unix seconds), refreshed on every failure, so Home keeps
/// showing the line for as long as the trouble lasts, not 24 hours from its start.
const SAVE_TROUBLE_SEEN_KEY: &str = "payment_save_trouble_seen";
/// A short hiccup (a busy moment, a restart) is not worth a phone alert.
pub const SAVE_TROUBLE_ALERT_AFTER_SECS: i64 = 300;
/// Home stops showing the line after this long without a fresh failure, in
/// case the watcher itself stopped and can no longer clear it.
const SAVE_TROUBLE_SHOW_SECS: i64 = 86_400;

fn save_trouble_at(conn: &Connection) -> i64 {
    crate::settings::get(conn, SAVE_TROUBLE_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
}

/// A payment the wallet shows could not be saved. Remember since when, and
/// queue ONE phone alert once it has lasted [`SAVE_TROUBLE_ALERT_AFTER_SECS`].
/// The payment is not lost: the watcher tries it again every tick.
pub fn note_save_trouble(conn: &Connection, now: i64) -> Result<(), AppError> {
    let mut since = save_trouble_at(conn);
    if since <= 0 {
        since = now;
        crate::settings::set(conn, SAVE_TROUBLE_KEY, &now.to_string())?;
        crate::settings::set(conn, SAVE_TROUBLE_ALERTED_KEY, "")?;
    }
    crate::settings::set(conn, SAVE_TROUBLE_SEEN_KEY, &now.to_string())?;
    let alerted = crate::settings::get(conn, SAVE_TROUBLE_ALERTED_KEY)?
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !alerted && now - since >= SAVE_TROUBLE_ALERT_AFTER_SECS {
        crate::alerts::queue_notice(conn, "payment_not_saved")?;
        crate::settings::set(conn, SAVE_TROUBLE_ALERTED_KEY, "1")?;
    }
    Ok(())
}

/// Every payment the wallet showed was saved: the trouble is over.
pub fn clear_save_trouble(conn: &Connection) -> Result<(), AppError> {
    if save_trouble_at(conn) > 0 {
        crate::settings::set(conn, SAVE_TROUBLE_KEY, "")?;
        crate::settings::set(conn, SAVE_TROUBLE_ALERTED_KEY, "")?;
        crate::settings::set(conn, SAVE_TROUBLE_SEEN_KEY, "")?;
    }
    Ok(())
}

/// Home should show the red "a payment could not be saved yet" line.
pub fn save_trouble_showing(conn: &Connection, now: i64) -> bool {
    let at = save_trouble_at(conn);
    let seen = crate::settings::get(conn, SAVE_TROUBLE_SEEN_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(at);
    at > 0 && now - seen < SAVE_TROUBLE_SHOW_SECS
}

pub struct PollingWatcher {
    wallet: Arc<dyn WalletAdapter>,
    db: Db,
    interval: Duration,
    cursor: Mutex<i64>,
    /// Renewal lead time in seconds; each expiry-queue row's `renew_by` is
    /// its per-VTXO expiry minus this.
    renewal_lead_secs: i64,
    /// Wallet history entries the database already holds (in `payments` or
    /// `unmatched_payments`), with the time the set was last emptied. The
    /// wallet sends its whole history every tick; these are skipped instead of
    /// being looked up again. Only entries found in the database are added, so
    /// a failed write is retried on the next tick. In memory only: a restart
    /// does one full pass.
    handled: Mutex<HandledCache>,
}

/// What identifies one wallet history entry for the "already handled" set. Two
/// entries that differ in anything that could matter (address, amount, rail,
/// confirmed or not) get different keys, so a changed entry is looked at again.
/// An entry with neither a VTXO id nor a txid is never skipped.
fn handled_key(p: &WalletPayment) -> Option<String> {
    let vtxo_id = crate::invoice::clean_dedupe_id(p.vtxo_id.as_deref()).unwrap_or("");
    let txid = crate::invoice::clean_dedupe_id(p.txid.as_deref()).unwrap_or("");
    if vtxo_id.is_empty() && txid.is_empty() {
        return None;
    }
    Some(format!(
        "{}|{}|{}|{}|{}|{}",
        p.rail.as_str(),
        p.address,
        p.amount_sats,
        vtxo_id,
        txid,
        p.confirmed_at.is_some()
    ))
}

/// Multiplier applied to the safety-net poll interval while barkd's
/// notification stream is healthy, no invoice is waiting on a customer, and
/// the last tick succeeded (default 10s → 30s, cutting idle watcher CPU and
/// barkd history/vtxo traffic by ~3×).
const IDLE_HEALTHY_MULTIPLIER: u32 = 3;

/// Choose how long the watcher waits before its next safety-net tick.
///
/// Any barkd notification still wakes the watcher immediately via
/// [`crate::wake::watcher`]. As soon as an invoice is open, notifications look
/// unhealthy, or the last tick failed, the wait stays at the base `interval`.
pub(crate) fn next_poll_wait(
    base: Duration,
    notifications_healthy: bool,
    has_open_invoice: bool,
    last_tick_ok: bool,
) -> Duration {
    if notifications_healthy && !has_open_invoice && last_tick_ok {
        base.saturating_mul(IDLE_HEALTHY_MULTIPLIER)
    } else {
        base
    }
}

/// True when any invoice is waiting on a customer payment or top-up.
fn has_open_invoice(conn: &rusqlite::Connection) -> Result<bool, AppError> {
    let open: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM invoices WHERE status IN ('pending', 'underpaid'))",
        [],
        |r| r.get(0),
    )?;
    Ok(open != 0)
}

impl PollingWatcher {
    pub fn new(
        wallet: Arc<dyn WalletAdapter>,
        db: Db,
        _webhooks: Arc<WebhookEmitter>,
        interval: Duration,
        renewal_lead_secs: i64,
    ) -> Self {
        Self {
            wallet,
            db,
            interval,
            cursor: Mutex::new(0),
            renewal_lead_secs,
            handled: Mutex::new(HandledCache::new(HANDLED_MAX)),
        }
    }

    /// Run forever, polling on the configured interval (stretched 3× while idle
    /// and barkd notifications are healthy, with immediate wake-ups on any
    /// notification).
    pub async fn run(self) {
        // Resume from the persisted cursor so a restart mid-payment loses
        // nothing (re-deliveries are deduped, never double-credited).
        match self
            .db
            .call(|conn| crate::db::get_setting(conn, HISTORY_CURSOR_KEY))
            .await
        {
            Ok(Some(raw)) => match raw.parse::<i64>() {
                Ok(resume_from) => {
                    if let Ok(mut cursor) = self.cursor.lock() {
                        *cursor = resume_from;
                    }
                    tracing::info!(
                        cursor = resume_from,
                        "watcher resumed from the persisted history cursor"
                    );
                }
                Err(_) => {
                    tracing::warn!("persisted watcher cursor was not an integer; starting from 0")
                }
            },
            Ok(None) => {}
            Err(err) => tracing::warn!(error = %err, "could not load the persisted watcher cursor"),
        }

        // SUPERVISION (beta hardening): each tick runs in its own spawned
        // task, so a panic inside one tick is logged and the loop carries on
        // instead of silently ending payment detection until a restart.
        let this = Arc::new(self);
        loop {
            let worker = Arc::clone(&this);
            let last_tick_ok = match tokio::spawn(async move { worker.tick().await }).await {
                Ok(Ok(applied)) => {
                    LAST_TICK_UNIX.store(now_unix(), Ordering::Relaxed);
                    if applied > 0 {
                        tracing::info!(applied, "watcher applied payments");
                    }
                    true
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "watcher tick failed");
                    false
                }
                Err(join_err) => {
                    tracing::error!(error = %join_err, "watcher tick PANICKED; continuing");
                    false
                }
            };

            let notifications_healthy = crate::wallet::notifications::is_healthy(now_unix());
            let open_invoice = if last_tick_ok && notifications_healthy {
                // Fail safe to `true` (keep the short interval) if the check fails.
                this.db
                    .call(|conn| has_open_invoice(conn))
                    .await
                    .unwrap_or(true)
            } else {
                false
            };
            let wait = next_poll_wait(
                this.interval,
                notifications_healthy,
                open_invoice,
                last_tick_ok,
            );
            // Wait for the safety-net timer or a wake-up from the wallet (a
            // barkd notification: see `crate::wallet::notifications`),
            // whichever comes first.
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = crate::wake::watcher().notified() => {}
            }
        }
    }

    /// One poll cycle. Returns the number of payments applied to invoices.
    pub async fn tick(&self) -> Result<usize, AppError> {
        let since = *self
            .cursor
            .lock()
            .map_err(|_| AppError::Internal("watcher cursor poisoned".into()))?;

        // BETA-HARDENING: the wallet adapter is synchronous and (for barkd)
        // blocks on HTTP. Run it on the blocking pool so a slow barkd cannot
        // stall a tokio worker thread.
        let wallet = Arc::clone(&self.wallet);
        let mut payments = tokio::task::spawn_blocking(move || wallet.poll_payments(since))
            .await
            .map_err(|e| AppError::Internal(format!("wallet poll task failed: {e}")))?
            .map_err(|e| AppError::Internal(format!("wallet poll failed: {e}")))?;

        let mut applied = 0usize;
        let mut newest = since;
        // The cursor follows everything the wallet reported, skipped or not.
        for p in &payments {
            newest = newest.max(p.detected_at);
        }

        // Skip entries the database already holds. Everything is looked at
        // again once an hour, and after every restart.
        {
            let mut guard = self.handled.lock().unwrap_or_else(|e| e.into_inner());
            let now = now_unix();
            if full_pass_due(now, guard.last_full_pass) {
                guard.clear();
                guard.last_full_pass = now;
            }
            if !guard.is_empty() {
                payments.retain(|p| match handled_key(p) {
                    Some(k) => !guard.contains(&k),
                    None => true,
                });
            }
        }
        // One payment that cannot be saved must not hold up the others (a
        // persistent error on one row would otherwise stall every customer's
        // payment and every expiry). Each is handled on its own; the first
        // error is kept and returned at the end, and the cursor does not
        // advance while any payment is unsaved, so it is tried again.
        let mut first_error: Option<AppError> = None;
        let mut failed_addresses: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut candidates: Vec<HandledCandidate> = Vec::with_capacity(payments.len());
        for payment in payments {
            newest = newest.max(payment.detected_at);
            let wallet_seen_at = payment.detected_at;
            let payment_address = payment.address.clone();
            let candidate = handled_key(&payment).map(|key| HandledCandidate {
                key,
                address: payment.address.clone(),
                vtxo_id: payment.vtxo_id.clone(),
                txid: payment.txid.clone(),
                legacy_vtxo_ids: payment.legacy_vtxo_ids.clone(),
            });
            match self.handle_payment(payment).await {
                Ok(true) => {
                    applied += 1;
                    if let Some(c) = candidate {
                        candidates.push(c);
                    }
                    // handle_payment woke only this invoice's waiters and the
                    // webhook outbox (see invoice_changed_for).
                    // How long from the wallet's own timestamp to credited (for
                    // measuring checkout speed; whole seconds, wallet clock).
                    tracing::info!(
                        lag_secs = now_unix().saturating_sub(wallet_seen_at),
                        "payment credited"
                    );
                }
                Ok(false) => {
                    if let Some(c) = candidate {
                        candidates.push(c);
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "a payment could not be saved; carrying on with the others");
                    failed_addresses.insert(payment_address);
                    let now = now_unix();
                    if let Err(note_err) =
                        self.db.call(move |conn| note_save_trouble(conn, now)).await
                    {
                        tracing::warn!(error = %note_err, "could not note the payment-save trouble");
                    }
                    first_error.get_or_insert(err);
                }
            }
        }

        // Remember the entries that the database now provably holds. An entry
        // that was ignored or whose write failed is not remembered, so it is
        // looked at again next tick. Checked in one batched DB call.
        if !candidates.is_empty() {
            let held_keys = self
                .db
                .call(move |conn| recorded_keys(conn, &candidates))
                .await?;
            if !held_keys.is_empty() {
                let mut guard = self.handled.lock().unwrap_or_else(|e| e.into_inner());
                for key in held_keys {
                    guard.insert(key);
                }
            }
        }

        // Advance and persist the cursor. Persisting after applying means a
        // crash mid-tick re-delivers payments; the unique VTXO/txid guards
        // turn that into a no-op instead of a double credit.
        //
        // Advance ONLY to the newest wallet-reported timestamp — never to
        // local now(): local clock and wallet timestamps are different
        // clocks, and a capped/truncated page must never let the cursor
        // jump past entries it never saw.
        let next_cursor = newest;
        if first_error.is_none() && next_cursor > since {
            if let Ok(mut cursor) = self.cursor.lock() {
                *cursor = next_cursor;
            }
            let value = next_cursor.to_string();
            self.db
                .call(move |conn| crate::db::set_setting(conn, HISTORY_CURSOR_KEY, &value))
                .await?;
        }

        // Keep the VTXO expiry queue in sync with the wallet's live list.
        // Every VTXO carries its own expiry: board/refresh VTXOs live ~28
        // days, Lightning-received VTXOs only 1-3 days (learn_lifetime.md).
        let wallet = Arc::clone(&self.wallet);
        let vtxo_result = tokio::task::spawn_blocking(move || wallet.vtxos())
            .await
            .map_err(|e| AppError::Internal(format!("wallet vtxos task failed: {e}")))?;
        match vtxo_result {
            Ok(vtxos) => {
                let lead = self.renewal_lead_secs;
                self.db
                    .call(move |conn| upsert_vtxo_expiry(conn, &vtxos, lead))
                    .await?;
            }
            Err(err) => tracing::warn!(error = %err, "could not refresh the vtxo expiry queue"),
        }

        // Expire invoices whose rate lock has lapsed even when no checkout
        // page is open to notice, so stores receive `invoice.expired` and
        // `GET /api/v1/invoices/{id}` stops reporting `pending` for dead
        // invoices. Invoices whose payment failed to save earlier in this tick
        // are skipped so a transient DB error never prematurely expires an
        // on-time payment.
        let expired = self
            .db
            .call(move |conn| invoice::expire_due_excluding(conn, &failed_addresses))
            .await?;
        for invoice in expired {
            tracing::info!(invoice_id = %invoice.id, "invoice expired");
            if invoice.paid_sats > 0 {
                if let Err(err) = self
                    .db
                    .call(|c| crate::alerts::queue_notice(c, "part_paid_expired"))
                    .await
                {
                    tracing::warn!(error = %err, "could not queue part-paid expiry alert");
                }
            }
            self.emit_invoice_event(&invoice.store_id, &invoice, InvoiceStatus::Expired, false)
                .await;
            crate::wake::invoice_changed_for(&invoice.id);
        }

        // Fill any gap in the shop's events (idempotent: an event already
        // queued is not queued again). Two days is far inside how long
        // delivered events are kept, so nothing is ever sent twice.
        let gap_queued = self
            .db
            .call(|conn| gap_fill_recent_events(conn, 2 * 86_400, 200))
            .await?;
        if gap_queued > 0 {
            crate::wake::outbox().notify_one();
        }

        // A payment that could not be saved: the rest of this check is done,
        // and the error is reported (the cursor did not move, so it is retried).
        if let Some(err) = first_error {
            return Err(err);
        }

        // Every payment the wallet showed is now saved (or parked).
        self.db.call(|conn| clear_save_trouble(conn)).await?;

        Ok(applied)
    }

    /// Handle one payment the wallet showed. `Ok(true)` = credited to an
    /// order, `Ok(false)` = nothing to credit (parked, ignored or already
    /// held). An error means THIS payment could not be saved right now; the
    /// caller carries on with the others and tries this one again next tick.
    async fn handle_payment(&self, payment: WalletPayment) -> Result<bool, AppError> {
        // Pre-#750 upgrade safety: if an older release already recorded this
        // multi-HTLC / multi-output receive under its pre-canonical array-order
        // key for this same address, treat it as already handled (neither
        // re-credited nor falsely parked in unmatched_payments).
        if !payment.legacy_vtxo_ids.is_empty() {
            let addr = payment.address.clone();
            let legacy = payment.legacy_vtxo_ids.clone();
            let already_seen = self
                .db
                .call(move |conn| invoice::any_legacy_vtxo_recorded(conn, &addr, &legacy))
                .await?;
            if already_seen {
                return Ok(false);
            }
        }

        // EBP takes no regular (on-chain) Bitcoin payments. Money that still
        // arrives that way (for example sent to an old invoice address) is
        // never credited to an order: it is parked for the merchant to see.
        if matches!(payment.rail, crate::models::Rail::Onchain) {
            let (addr, rail) = (payment.address.clone(), payment.rail.as_str().to_string());
            let (vtxo, txid) = (payment.vtxo_id.clone(), payment.txid.clone());
            let (amount, seen) = (payment.amount_sats, payment.detected_at);
            let is_new = self
                .db
                .call(move |conn| {
                    invoice::record_unmatched(
                        conn,
                        &invoice::UnmatchedInput {
                            address: &addr,
                            rail: &rail,
                            amount_sats: amount,
                            vtxo_id: vtxo.as_deref(),
                            txid: txid.as_deref(),
                            detected_at: seen,
                            reason_override: Some("onchain_rail_disabled"),
                        },
                    )
                })
                .await?;
            if is_new {
                tracing::warn!(
                    amount_sats = payment.amount_sats,
                    "on-chain payment seen; EBP does not take on-chain payments, so it is parked in unmatched_payments"
                );
            }
            return Ok(false);
        }

        let address = payment.address.clone();
        let seen_at = payment.detected_at;
        let invoice = self
            .db
            .call(move |conn| invoice::find_creditable_by_address(conn, &address, seen_at))
            .await?;
        // R6: completed after the invoice's deadline (plus skew grace)?
        // Then it is a late payment even though `expire_due` has not
        // flipped the invoice yet; deterministic on the wallet's time.
        let mut late_reason: Option<&'static str> = None;
        // A payment that covers the whole invoice on an instant rail
        // (Ark, Lightning) still completes it for a few hours after the
        // deadline: the ASP honours Lightning invoices for 3 hours.
        let invoice = invoice.filter(|i| {
            if payment.detected_at > i.expires_at + invoice::LATE_PAYMENT_GRACE_SECS {
                let ok = invoice::late_full_payment_ok(
                    i,
                    payment.rail.as_str(),
                    credited_amount(&payment, i),
                    payment.detected_at,
                );
                if ok {
                    tracing::info!(
                        invoice_id = %i.id,
                        "full payment arrived after the deadline; completing the order"
                    );
                } else {
                    late_reason = Some("paid_after_expiry");
                }
                ok
            } else {
                true
            }
        });
        // An underpaid invoice accepts a top-up only inside the short
        // window after its first partial payment. The same holds once such an
        // invoice has expired: a late "full" payment never bypasses the window.
        // (`topup_window_closed` is false while nothing has been paid yet, so
        // checking every invoice is the same as checking only part-paid ones.)
        let invoice = match invoice {
            Some(i) => {
                let (id, seen) = (i.id.clone(), payment.detected_at);
                let closed = self
                    .db
                    .call(move |conn| invoice::topup_window_closed(conn, &id, seen))
                    .await?;
                if closed {
                    late_reason = Some("topup_window_closed");
                    None
                } else {
                    Some(i)
                }
            }
            None => None,
        };

        let Some(invoice) = invoice else {
            // BETA-HARDENING: no PENDING invoice owns this address. If it
            // belongs to an expired/closed invoice, the funds are in the
            // till and MUST be recorded (late payment) rather than
            // dropped. Money at an address of no payment request is
            // recorded too ("Money from elsewhere"), see `record_unmatched`.
            self.park(&payment, late_reason).await?;
            return Ok(false);
        };

        let store_id = invoice.store_id.clone();
        let observed = invoice::ObservedPayment {
            invoice_id: invoice.id.clone(),
            rail: payment.rail.as_str().to_string(),
            amount_sats: credited_amount(&payment, &invoice),
            received_sats: Some(payment.amount_sats),
            vtxo_id: payment.vtxo_id.clone(),
            txid: payment.txid.clone(),
            detected_at: payment.detected_at,
            confirmed_at: payment.confirmed_at,
        };

        // A determinically-rejected payment (amount <= 0, or an illegal
        // transition) can never succeed: log it and move on so the
        // cursor advances past it. Aborting the tick here would freeze
        // the cursor on the same batch forever — a silent,
        // permanent payment-processing outage on one bad entry.
        let outcome = match self
            .db
            .call(move |conn| invoice::record_payment(conn, &observed))
            .await
        {
            Ok(outcome) => outcome,
            Err(err @ AppError::BadRequest(_)) | Err(err @ AppError::Conflict(_)) => {
                // This payment can never be credited to its order. Do not
                // lose sight of it: park it under Alerts so the owner sees
                // it and can refund or fulfil by hand.
                tracing::warn!(error = %err, "payment rejected as permanently unrecordable; parking it under Alerts");
                let (addr, rail) = (payment.address.clone(), payment.rail.as_str().to_string());
                let (vtxo, txid) = (payment.vtxo_id.clone(), payment.txid.clone());
                let (amount, seen) = (payment.amount_sats, payment.detected_at);
                self.db
                    .call(move |conn| {
                        invoice::record_unmatched(
                            conn,
                            &invoice::UnmatchedInput {
                                address: &addr,
                                rail: &rail,
                                amount_sats: amount,
                                vtxo_id: vtxo.as_deref(),
                                txid: txid.as_deref(),
                                detected_at: seen,
                                reason_override: Some("could_not_be_recorded"),
                            },
                        )
                    })
                    .await?;
                return Ok(false);
            }
            Err(err) => {
                // Not a verdict on the payment: something on our side failed (a
                // busy database, a lost race). The caller notes the trouble; the
                // cursor stays put and the payment is tried again next tick.
                return Err(err);
            }
        };

        let Some((updated, status)) = outcome else {
            // Not counted. Either the database already holds this payment (a
            // repeat), or the invoice would not take it: for example a part
            // payment that reached an invoice which expired in the meantime.
            // The money is in the wallet either way, so it is written down
            // under Alerts unless it is already held somewhere. (Before, this
            // returned quietly and such a payment was never recorded.)
            let (vtxo, txid) = (payment.vtxo_id.clone(), payment.txid.clone());
            let held = self
                .db
                .call(move |conn| invoice::already_recorded(conn, vtxo.as_deref(), txid.as_deref()))
                .await?;
            if !held {
                self.park(&payment, late_reason.or(Some("paid_after_expiry")))
                    .await?;
            }
            return Ok(false);
        };

        tracing::info!(
            invoice_id = %updated.id,
            status = %status,
            amount_sats = updated.paid_sats,
            "payment applied"
        );

        self.emit_invoice_event(&store_id, &updated, status, true)
            .await;
        crate::wake::invoice_changed_for(&updated.id);
        Ok(true)
    }

    /// Write a payment that is not counted to an order down under Alerts
    /// (`unmatched_payments`), so money in the wallet is never unexplained.
    async fn park(
        &self,
        payment: &WalletPayment,
        reason: Option<&'static str>,
    ) -> Result<(), AppError> {
        let (addr, rail) = (payment.address.clone(), payment.rail.as_str().to_string());
        let (vtxo, txid) = (payment.vtxo_id.clone(), payment.txid.clone());
        let (amount, seen) = (payment.amount_sats, payment.detected_at);
        let is_new = self
            .db
            .call(move |conn| {
                let is_new = invoice::record_unmatched(
                    conn,
                    &invoice::UnmatchedInput {
                        address: &addr,
                        rail: &rail,
                        amount_sats: amount,
                        vtxo_id: vtxo.as_deref(),
                        txid: txid.as_deref(),
                        detected_at: seen,
                        reason_override: reason,
                    },
                )?;
                // Money for an invoice from the Invoices tab that arrived after it
                // stopped taking payments: one phone notice, the first time only
                // (no amount, number or name, like every alert).
                if is_new && late_payment_is_for_manual_invoice(conn, &addr, amount, seen)? {
                    crate::alerts::queue_notice(conn, "invoice_paid_late")?;
                }
                Ok(is_new)
            })
            .await?;
        if is_new {
            tracing::warn!(
                amount_sats = payment.amount_sats,
                "late/unmatched payment recorded in unmatched_payments; merchant must reconcile"
            );
        }
        Ok(())
    }

    async fn emit_invoice_event(
        &self,
        store_id: &str,
        invoice: &crate::models::Invoice,
        status: InvoiceStatus,
        // True only right after a payment was saved. The gap-filling pass over
        // recently finished invoices calls this every check; shop events are
        // de-duplicated by the outbox, but the phone notice is not, so it is
        // only queued here (it repeated every minute in 0.3.3-rc2/rc3).
        new_payment: bool,
    ) {
        let _ = new_payment;
        let store_id = store_id.to_string();
        let invoice = invoice.clone();
        if let Err(err) = self
            .db
            .call(move |conn| {
                emit_invoice_event_conn(conn, &store_id, &invoice, status);
                Ok(())
            })
            .await
        {
            tracing::warn!(error = %err, "could not acquire database lock to queue webhook event");
        }
    }
}

fn pay_link_event_name(status: InvoiceStatus) -> Option<&'static str> {
    match status {
        InvoiceStatus::Paid => Some("pay_link.paid"),
        InvoiceStatus::Overpaid => Some("pay_link.overpaid"),
        InvoiceStatus::Underpaid
        | InvoiceStatus::Expired
        | InvoiceStatus::Cancelled
        | InvoiceStatus::Pending => None,
    }
}

fn invoice_event_name(status: InvoiceStatus) -> Option<&'static str> {
    match status {
        InvoiceStatus::Paid => Some("invoice.paid"),
        InvoiceStatus::Overpaid => Some("invoice.overpaid"),
        InvoiceStatus::Underpaid => Some("invoice.underpaid"),
        InvoiceStatus::Expired => Some("invoice.expired"),
        InvoiceStatus::Cancelled | InvoiceStatus::Pending => None,
    }
}

fn pay_link_is_oversold(conn: &Connection, invoice: &crate::models::Invoice) -> bool {
    crate::pay_links::is_invoice_oversold(
        conn,
        &invoice.store_id,
        &invoice.id,
        &invoice.metadata_json,
    )
    .unwrap_or(false)
}

fn build_pay_link_payload(
    invoice: &crate::models::Invoice,
    event: &str,
    note: Option<&str>,
    oversold: bool,
    line_items: &[crate::pay_links::StoredLineItem],
) -> serde_json::Value {
    let meta = serde_json::from_str::<serde_json::Value>(&invoice.metadata_json)
        .unwrap_or(serde_json::Value::Null);
    let quantity = crate::pay_links::parse_metadata_quantity(&invoice.metadata_json);
    // `pay_link.contact` is intentionally stored as `null` in `webhook_deliveries`
    // and hydrated dynamically from encrypted `invoice_contacts` at delivery time
    // inside `webhook_outbox::deliver_one`, preserving at-rest encryption, immediate
    // `Clear contact` erasure (including on resend), and the 90-day retention cap.
    let mut pay_link_obj = serde_json::json!({
        "id": meta.get("pay_link_id").and_then(|v| v.as_str()),
        "slug": meta.get("pay_link_slug").and_then(|v| v.as_str()),
        "title": meta.get("pay_link_title").and_then(|v| v.as_str()),
        "quantity": quantity,
        "oversold": oversold,
        "contact": serde_json::Value::Null,
    });
    if !line_items.is_empty() {
        let items_json: Vec<serde_json::Value> = line_items
            .iter()
            .map(|it| {
                serde_json::json!({
                    "id": it.pay_link_id,
                    "slug": it.slug,
                    "title": it.title,
                    "currency": it.currency,
                    "unit_amount": it.unit_amount,
                    "quantity": it.quantity,
                    "line_total": it.line_total_display,
                })
            })
            .collect();
        if let Some(map) = pay_link_obj.as_object_mut() {
            map.insert("items".into(), serde_json::Value::Array(items_json));
        }
    }
    if let Some((ship_amount, ship_currency)) =
        crate::pay_links::parse_metadata_shipping_parts(&meta)
    {
        if let Some(map) = pay_link_obj.as_object_mut() {
            map.insert(
                "shipping".into(),
                serde_json::json!({
                    "amount": ship_amount,
                    "currency": ship_currency,
                }),
            );
        }
    }
    let answers = crate::pay_links::parse_metadata_answers(&meta);
    if !answers.is_empty() {
        if let Some(map) = pay_link_obj.as_object_mut() {
            if let Ok(val) = serde_json::to_value(&answers) {
                map.insert("answers".into(), val);
            }
        }
    }
    serde_json::json!({
        "event": event,
        "invoice_id": invoice.id,
        "store_id": invoice.store_id,
        "status": invoice.status.as_str(),
        "amount_sats": invoice.amount_sats,
        "paid_sats": invoice.paid_sats,
        "fiat_currency": invoice.fiat_currency,
        "fiat_amount": invoice.fiat_amount,
        "paid_at": invoice.paid_at.map(to_rfc3339),
        "pay_link": pay_link_obj,
        "note": note,
    })
}

fn build_invoice_payload(
    invoice: &crate::models::Invoice,
    event: &str,
    source: &str,
) -> serde_json::Value {
    serde_json::json!({
        "event": event,
        "invoice_id": invoice.id,
        "store_id": invoice.store_id,
        "order_id": invoice.order_id,
        "source": source,
        "status": invoice.status.as_str(),
        "amount_sats": invoice.amount_sats,
        "paid_sats": invoice.paid_sats,
        "paid_at": invoice.paid_at.map(to_rfc3339),
    })
}

fn event_timestamp_for_custom_webhooks(
    conn: &Connection,
    invoice: &crate::models::Invoice,
    status: InvoiceStatus,
) -> Result<i64, AppError> {
    let base_event_ts = match status {
        InvoiceStatus::Paid | InvoiceStatus::Overpaid => {
            invoice.paid_at.unwrap_or(invoice.created_at)
        }
        InvoiceStatus::Expired => invoice.expires_at,
        _ => invoice.created_at,
    };
    if status == InvoiceStatus::Underpaid {
        Ok(conn
            .query_row(
                "SELECT MAX(detected_at) FROM payments WHERE invoice_id = ?1",
                params![invoice.id],
                |r| r.get::<_, Option<i64>>(0),
            )?
            .unwrap_or(base_event_ts))
    } else {
        Ok(base_event_ts)
    }
}

/// Queue shop and custom webhook events for one invoice inside a single DB lock.
fn emit_invoice_event_conn(
    conn: &Connection,
    store_id: &str,
    invoice: &crate::models::Invoice,
    status: InvoiceStatus,
) {
    use rusqlite::OptionalExtension;
    let (source, note) = match conn
        .query_row(
            "SELECT source, note FROM invoices WHERE id = ?1",
            params![invoice.id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
    {
        Ok(row) => row.unwrap_or_else(|| ("shop".to_string(), None)),
        Err(err) => {
            tracing::warn!(error = %err, "could not check the invoice's source; no webhook queued");
            return;
        }
    };

    // 1. Pay Page invoices never hit the WooCommerce shop webhook (`stores.webhook_url`),
    //    but DO fire signed `pay_link.paid` / `pay_link.overpaid` events to any active
    //    custom webhook endpoints subscribed to them.
    if source == "pay_link" {
        let Some(event) = pay_link_event_name(status) else {
            return;
        };
        let oversold = pay_link_is_oversold(conn, invoice);
        let line_items =
            crate::pay_links::get_invoice_line_items(conn, &invoice.id).unwrap_or_default();
        let payload =
            build_pay_link_payload(invoice, event, note.as_deref(), oversold, &line_items);
        let event_ts = invoice.paid_at.unwrap_or(invoice.created_at);
        let res: Result<(), AppError> = (|| {
            let endpoints = crate::webhook_endpoints::matching_for_event(
                conn,
                &invoice.store_id,
                event,
                event_ts,
            )?;
            for ep_id in endpoints {
                let key = format!("{}:{}:{}:{ep_id}", invoice.id, event, invoice.paid_sats);
                crate::webhook_outbox::enqueue_for_endpoint(
                    conn,
                    &invoice.store_id,
                    &invoice.id,
                    Some(&ep_id),
                    event,
                    &key,
                    &payload,
                )?;
            }
            Ok(())
        })();
        if let Err(err) = res {
            tracing::error!(error = %err, event, "could not queue pay_link webhook event");
        }
        return;
    }

    let Some(event) = invoice_event_name(status) else {
        return;
    };
    let payload = build_invoice_payload(invoice, event, &source);

    // 2. Shop orders (`source == "shop"`) still go to the store's legacy shop webhook
    //    (`stores.webhook_url`) with the exact same idempotency key as before.
    //    Manual invoices never hit the shop webhook.
    if source == "shop" {
        let store = match store::get(conn, store_id) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(error = %err, "could not load store for webhook");
                None
            }
        };
        if let Some(store) = store {
            if store.webhook_url.is_some() && store.webhook_secret.is_some() {
                let idempotency_key = format!("{}:{}:{}", invoice.id, event, invoice.paid_sats);
                if let Err(err) = crate::webhook_outbox::enqueue(
                    conn,
                    &invoice.store_id,
                    &invoice.id,
                    event,
                    &idempotency_key,
                    &payload,
                ) {
                    tracing::error!(error = %err, event, "could not queue webhook event");
                }
            }
        }
    }

    // 3. Any custom webhook endpoints explicitly subscribed to `invoice.*`
    //    that existed when the event happened also receive it (paused ones
    //    stay pending in the outbox until resumed).
    let res: Result<(), AppError> = (|| {
        let event_ts = event_timestamp_for_custom_webhooks(conn, invoice, status)?;
        let endpoints =
            crate::webhook_endpoints::matching_for_event(conn, &invoice.store_id, event, event_ts)?;
        for ep_id in endpoints {
            let key = format!("{}:{}:{}:{ep_id}", invoice.id, event, invoice.paid_sats);
            crate::webhook_outbox::enqueue_for_endpoint(
                conn,
                &invoice.store_id,
                &invoice.id,
                Some(&ep_id),
                event,
                &key,
                &payload,
            )?;
        }
        Ok(())
    })();
    if let Err(err) = res {
        tracing::error!(error = %err, event, "could not queue custom webhook event");
    }
}

struct CachedEndpoint {
    id: String,
    store_id: String,
    events: Vec<String>,
    created_at: i64,
}

/// Fill any missing webhook outbox entries for recently finished invoices inside
/// a single DB lock, skipping invoices whose deliveries already exist without
/// issuing redundant reads, JSON serializations, or write-attempted `INSERT OR
/// IGNORE` statements.
fn gap_fill_recent_events(
    conn: &Connection,
    window_secs: i64,
    limit: i64,
) -> Result<usize, AppError> {
    let since = now_unix() - window_secs;
    let mut queued: usize = 0;

    let endpoints: Vec<CachedEndpoint> = {
        let mut stmt = conn.prepare(
            "SELECT id, store_id, events_json, created_at
             FROM webhook_endpoints
             ORDER BY created_at ASC, id ASC",
        )?;
        let out = stmt
            .query_map([], |r| {
                let raw_events: String = r.get(2)?;
                let events = serde_json::from_str::<Vec<String>>(&raw_events)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| crate::webhook_endpoints::ALLOWED_EVENTS.contains(&e.as_str()))
                    .collect();
                Ok(CachedEndpoint {
                    id: r.get(0)?,
                    store_id: r.get(1)?,
                    events,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        out
    };

    // Fast path (no custom webhook endpoints configured): push the entire
    // already-queued filter into SQLite so 200 already-finalized shop invoices
    // return 0 rows with zero writes and zero JSON work.
    if endpoints.is_empty() {
        let missing: Vec<crate::models::Invoice> = {
            let mut stmt = conn.prepare(
                "SELECT i.*
                 FROM (
                     SELECT * FROM invoices
                     WHERE status IN ('paid', 'overpaid', 'underpaid', 'expired')
                       AND created_at >= ?1
                     ORDER BY created_at DESC
                     LIMIT ?2
                 ) i
                 JOIN stores s ON s.id = i.store_id
                 WHERE i.source = 'shop'
                   AND s.webhook_url IS NOT NULL
                   AND s.webhook_secret IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM webhook_deliveries wd
                       WHERE wd.idempotency_key = i.id || ':invoice.' || i.status || ':' || i.paid_sats
                   )",
            )?;
            let out = stmt
                .query_map(params![since, limit], invoice::row_to_invoice)?
                .collect::<Result<Vec<_>, _>>()?;
            out
        };
        for inv in missing {
            let Some(event) = invoice_event_name(inv.status) else {
                continue;
            };
            let payload = build_invoice_payload(&inv, event, "shop");
            let idempotency_key = format!("{}:{}:{}", inv.id, event, inv.paid_sats);
            match crate::webhook_outbox::enqueue(
                conn,
                &inv.store_id,
                &inv.id,
                event,
                &idempotency_key,
                &payload,
            ) {
                Ok(true) => queued += 1,
                Ok(false) => {}
                Err(err) => {
                    tracing::error!(error = %err, event, "could not queue webhook event");
                }
            }
        }
        return Ok(queued);
    }

    // General path (at least one custom endpoint exists): still a single DB lock
    // with one prepared UNIQUE-index `EXISTS` check per candidate key, building
    // JSON and writing only for genuinely missing deliveries.
    let rows: Vec<(crate::models::Invoice, String, Option<String>, bool)> = {
        let mut stmt = conn.prepare(
            "SELECT i.*,
                    (s.webhook_url IS NOT NULL AND s.webhook_secret IS NOT NULL) AS has_shop_webhook
             FROM (
                 SELECT * FROM invoices
                 WHERE status IN ('paid', 'overpaid', 'underpaid', 'expired')
                   AND created_at >= ?1
                 ORDER BY created_at DESC
                 LIMIT ?2
             ) i
             JOIN stores s ON s.id = i.store_id",
        )?;
        let out = stmt
            .query_map(params![since, limit], |r| {
                Ok((
                    invoice::row_to_invoice(r)?,
                    r.get::<_, String>("source")?,
                    r.get::<_, Option<String>>("note")?,
                    r.get::<_, i64>("has_shop_webhook")? != 0,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        out
    };

    let mut has_key_stmt =
        conn.prepare("SELECT EXISTS(SELECT 1 FROM webhook_deliveries WHERE idempotency_key = ?1)")?;

    for (inv, source, note, has_shop_webhook) in rows {
        if source == "pay_link" {
            let Some(event) = pay_link_event_name(inv.status) else {
                continue;
            };
            let event_ts = inv.paid_at.unwrap_or(inv.created_at);
            let mut payload: Option<serde_json::Value> = None;
            for ep in &endpoints {
                if ep.store_id != inv.store_id
                    || ep.created_at > event_ts
                    || !ep.events.iter().any(|e| e == event)
                {
                    continue;
                }
                let key = format!("{}:{}:{}:{}", inv.id, event, inv.paid_sats, ep.id);
                let exists: bool = has_key_stmt.query_row(params![key], |r| r.get(0))?;
                if !exists {
                    let body = payload.get_or_insert_with(|| {
                        let oversold = pay_link_is_oversold(conn, &inv);
                        let line_items = crate::pay_links::get_invoice_line_items(conn, &inv.id)
                            .unwrap_or_default();
                        build_pay_link_payload(&inv, event, note.as_deref(), oversold, &line_items)
                    });
                    match crate::webhook_outbox::enqueue_for_endpoint(
                        conn,
                        &inv.store_id,
                        &inv.id,
                        Some(&ep.id),
                        event,
                        &key,
                        body,
                    ) {
                        Ok(true) => queued += 1,
                        Ok(false) => {}
                        Err(err) => {
                            tracing::error!(error = %err, event, "could not queue pay_link webhook event");
                        }
                    }
                }
            }
            continue;
        }

        let Some(event) = invoice_event_name(inv.status) else {
            continue;
        };
        let mut payload: Option<serde_json::Value> = None;

        if source == "shop" && has_shop_webhook {
            let key = format!("{}:{}:{}", inv.id, event, inv.paid_sats);
            let exists: bool = has_key_stmt.query_row(params![key], |r| r.get(0))?;
            if !exists {
                let body =
                    payload.get_or_insert_with(|| build_invoice_payload(&inv, event, &source));
                match crate::webhook_outbox::enqueue(
                    conn,
                    &inv.store_id,
                    &inv.id,
                    event,
                    &key,
                    body,
                ) {
                    Ok(true) => queued += 1,
                    Ok(false) => {}
                    Err(err) => {
                        tracing::error!(error = %err, event, "could not queue webhook event");
                    }
                }
            }
        }

        let any_matching_ep = endpoints
            .iter()
            .any(|ep| ep.store_id == inv.store_id && ep.events.iter().any(|e| e == event));
        if any_matching_ep {
            let event_ts = match event_timestamp_for_custom_webhooks(conn, &inv, inv.status) {
                Ok(ts) => ts,
                Err(err) => {
                    tracing::error!(error = %err, event, "could not compute custom webhook event timestamp");
                    continue;
                }
            };
            for ep in &endpoints {
                if ep.store_id != inv.store_id
                    || ep.created_at > event_ts
                    || !ep.events.iter().any(|e| e == event)
                {
                    continue;
                }
                let key = format!("{}:{}:{}:{}", inv.id, event, inv.paid_sats, ep.id);
                let exists: bool = has_key_stmt.query_row(params![key], |r| r.get(0))?;
                if !exists {
                    let body =
                        payload.get_or_insert_with(|| build_invoice_payload(&inv, event, &source));
                    match crate::webhook_outbox::enqueue_for_endpoint(
                        conn,
                        &inv.store_id,
                        &inv.id,
                        Some(&ep.id),
                        event,
                        &key,
                        body,
                    ) {
                        Ok(true) => queued += 1,
                        Ok(false) => {}
                        Err(err) => {
                            tracing::error!(error = %err, event, "could not queue custom webhook event");
                        }
                    }
                }
            }
        }
    }
    Ok(queued)
}

struct HandledCandidate {
    key: String,
    address: String,
    vtxo_id: Option<String>,
    txid: Option<String>,
    legacy_vtxo_ids: Vec<String>,
}

/// Return the subset of handled candidates already held in `payments` or
/// `unmatched_payments` (including pre-#750 legacy keys for the same address).
///
/// Prepared once inside a single `Db::call` and split into separate `vtxo_id`
/// and `txid` statements so SQLite uses the covering partial indexes
/// `idx_payments_vtxo` / `idx_unmatched_vtxo` instead of falling back to a full
/// `SCAN payments` on an `OR` predicate.
fn recorded_keys(
    conn: &Connection,
    candidates: &[HandledCandidate],
) -> Result<Vec<String>, AppError> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt_vtxo = conn.prepare(
        "SELECT EXISTS(SELECT 1 FROM payments WHERE vtxo_id = ?1)
             OR EXISTS(SELECT 1 FROM unmatched_payments WHERE vtxo_id = ?1)",
    )?;
    let mut stmt_txid = conn.prepare(
        "SELECT EXISTS(SELECT 1 FROM payments WHERE txid = ?1)
             OR EXISTS(SELECT 1 FROM unmatched_payments WHERE txid = ?1)",
    )?;
    let mut held_keys = Vec::new();
    for cand in candidates {
        let vtxo_clean = invoice::clean_dedupe_id(cand.vtxo_id.as_deref());
        let txid_clean = invoice::clean_dedupe_id(cand.txid.as_deref());
        if vtxo_clean.is_none() && txid_clean.is_none() && cand.legacy_vtxo_ids.is_empty() {
            continue;
        }
        let held_by_vtxo = match vtxo_clean {
            Some(v) => stmt_vtxo.query_row(params![v], |row| row.get(0))?,
            None => false,
        };
        let held_by_txid = if held_by_vtxo {
            true
        } else {
            match txid_clean {
                Some(t) => stmt_txid.query_row(params![t], |row| row.get(0))?,
                None => false,
            }
        };
        let held = if held_by_txid {
            true
        } else {
            invoice::any_legacy_vtxo_recorded(conn, &cand.address, &cand.legacy_vtxo_ids)?
        };
        if held {
            held_keys.push(cand.key.clone());
        }
    }
    Ok(held_keys)
}

/// Rebuild the expiry queue from the wallet's live VTXO list: upsert every
/// reported VTXO with its real per-VTXO expiry, and mark rows the wallet no
/// longer reports as `gone` (spent, swept, or exited).
/// How much a payment pays toward its invoice.
///
/// A Lightning invoice has a fixed amount and can only be paid in full. The
/// customer was asked for the order amount plus the Ark server's receive fee,
/// and what the wallet reports can be that sum, the order amount, or a
/// rounding sat off. So a receive for this invoice's own Lightning invoice
/// that lands within the quoted fee (plus a small margin) of the order
/// amount pays the order exactly. Anything further off is counted as what
/// actually arrived, like every other payment, so a wildly wrong amount can
/// never mark an order paid.
/// Pure crediting calculation shared with verification parity tests: a
/// Lightning payment within `quoted_fee + max(invoice_amount / 100, 10)` sats
/// of `invoice_amount` credits `invoice_amount` exactly; anything further off
/// (and all non-Lightning payments) credits `received_sats`.
pub fn credited_amount_for_sats(
    received_sats: i64,
    is_lightning: bool,
    invoice_amount_sats: i64,
    quoted_fee_sats: i64,
) -> i64 {
    if !is_lightning || received_sats <= 0 || invoice_amount_sats <= 0 {
        return received_sats;
    }
    let quoted_fee = quoted_fee_sats.max(0);
    let margin = quoted_fee.saturating_add((invoice_amount_sats / 100).max(10));
    let min_downside = (invoice_amount_sats / 2) + (invoice_amount_sats % 2);
    if received_sats >= min_downside
        && received_sats.abs_diff(invoice_amount_sats) <= (margin as u64)
    {
        invoice_amount_sats
    } else {
        received_sats
    }
}

fn credited_amount(
    payment: &crate::wallet::WalletPayment,
    invoice: &crate::models::Invoice,
) -> i64 {
    let lightning = payment
        .address
        .get(..2)
        .is_some_and(|p| p.eq_ignore_ascii_case("ln"));
    if !lightning {
        return payment.amount_sats;
    }
    let quoted_fee = serde_json::from_str::<serde_json::Value>(&invoice.metadata_json)
        .ok()
        .and_then(|m| m.get("lightning_fee_estimate_sat").and_then(|v| v.as_i64()))
        .unwrap_or(0)
        .max(0);
    let credited =
        credited_amount_for_sats(payment.amount_sats, true, invoice.amount_sats, quoted_fee);
    if credited == invoice.amount_sats {
        if payment.amount_sats != invoice.amount_sats {
            tracing::info!(
                invoice_id = %invoice.id,
                received_sats = payment.amount_sats,
                order_sats = invoice.amount_sats,
                "lightning payment within the fee margin counted as paying the order in full"
            );
        }
    } else {
        tracing::warn!(
            invoice_id = %invoice.id,
            received_sats = payment.amount_sats,
            order_sats = invoice.amount_sats,
            "lightning payment far from the order amount; counting what arrived"
        );
    }
    credited
}

fn upsert_vtxo_expiry(
    conn: &mut Connection,
    vtxos: &[WalletVtxo],
    renewal_lead_secs: i64,
) -> Result<(), AppError> {
    let now = now_unix();

    let mut stmt = conn.prepare(
        "SELECT id, amount_sats, expiry_at, renew_by, likely_lightning
         FROM vtxo_expiry
         WHERE status = 'live'",
    )?;
    let existing: HashMap<String, (i64, i64, i64, bool)> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)? != 0,
                ),
            ))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;
    drop(stmt);

    let present: HashSet<&str> = vtxos.iter().map(|v| v.id.as_str()).collect();
    let gone_ids: Vec<&str> = existing
        .keys()
        .map(String::as_str)
        .filter(|id| !present.contains(*id))
        .collect();

    let to_upsert: Vec<(&WalletVtxo, i64)> = vtxos
        .iter()
        .filter_map(|v| {
            // Unknown expiries (<= 0) get renew_by = now: the queue treats them
            // as urgent rather than guessing a lifetime.
            let renew_by = if v.expires_at > 0 {
                v.expires_at.saturating_sub(renewal_lead_secs)
            } else {
                now
            };
            let unchanged = existing.get(&v.id).is_some_and(|&(amt, exp, rb, ln)| {
                amt == v.amount_sats
                    && exp == v.expires_at
                    && ln == v.likely_lightning
                    && ((v.expires_at <= 0 && rb <= now) || rb == renew_by)
            });
            (!unchanged).then_some((v, renew_by))
        })
        .collect();

    if gone_ids.is_empty() && to_upsert.is_empty() {
        return Ok(());
    }

    let tx = conn.transaction()?;
    if !gone_ids.is_empty() {
        let mut mark_gone =
            tx.prepare("UPDATE vtxo_expiry SET status = 'gone', updated_at = ?1 WHERE id = ?2")?;
        for id in gone_ids {
            mark_gone.execute(params![now, id])?;
        }
    }
    if !to_upsert.is_empty() {
        let mut upsert = tx.prepare(
            "INSERT INTO vtxo_expiry (id, amount_sats, expiry_at, renew_by, likely_lightning, status, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'live', ?6)
             ON CONFLICT(id) DO UPDATE SET
                amount_sats = excluded.amount_sats,
                expiry_at = excluded.expiry_at,
                renew_by = excluded.renew_by,
                likely_lightning = excluded.likely_lightning,
                status = 'live',
                updated_at = excluded.updated_at
             WHERE vtxo_expiry.amount_sats != excluded.amount_sats
                OR vtxo_expiry.expiry_at != excluded.expiry_at
                OR vtxo_expiry.renew_by != excluded.renew_by
                OR vtxo_expiry.likely_lightning != excluded.likely_lightning
                OR vtxo_expiry.status != 'live'",
        )?;
        for (v, renew_by) in to_upsert {
            upsert.execute(params![
                v.id,
                v.amount_sats,
                v.expires_at,
                renew_by,
                v.likely_lightning,
                now
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod simulation;

#[cfg(test)]
mod tests;
