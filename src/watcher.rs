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
    /// Unused since the durable outbox (webhook_outbox.rs) took over
    /// delivery; kept so `PollingWatcher::new`'s signature (used by many
    /// tests) stays stable.
    #[allow(dead_code)]
    webhooks: Arc<WebhookEmitter>,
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
        webhooks: Arc<WebhookEmitter>,
        interval: Duration,
        renewal_lead_secs: i64,
    ) -> Self {
        Self {
            wallet,
            db,
            webhooks,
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
        let mut candidates: Vec<(String, Option<String>, Option<String>)> =
            Vec::with_capacity(payments.len());
        for payment in payments {
            newest = newest.max(payment.detected_at);
            let wallet_seen_at = payment.detected_at;
            let payment_address = payment.address.clone();
            let candidate = handled_key(&payment)
                .map(|key| (key, payment.vtxo_id.clone(), payment.txid.clone()));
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
            crate::wake::invoice_changed_for(&invoice.id);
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
        }

        // Fill any gap in the shop's events (idempotent: an event already
        // queued is not queued again). Two days is far inside how long
        // delivered events are kept, so nothing is ever sent twice.
        self.db
            .call(|conn| gap_fill_recent_events(conn, 2 * 86_400, 200))
            .await?;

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
fn gap_fill_recent_events(conn: &Connection, window_secs: i64, limit: i64) -> Result<(), AppError> {
    let since = now_unix() - window_secs;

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
            if let Err(err) = crate::webhook_outbox::enqueue(
                conn,
                &inv.store_id,
                &inv.id,
                event,
                &idempotency_key,
                &payload,
            ) {
                tracing::error!(error = %err, event, "could not queue webhook event");
            }
        }
        return Ok(());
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
                    if let Err(err) = crate::webhook_outbox::enqueue_for_endpoint(
                        conn,
                        &inv.store_id,
                        &inv.id,
                        Some(&ep.id),
                        event,
                        &key,
                        body,
                    ) {
                        tracing::error!(error = %err, event, "could not queue pay_link webhook event");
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
                if let Err(err) =
                    crate::webhook_outbox::enqueue(conn, &inv.store_id, &inv.id, event, &key, body)
                {
                    tracing::error!(error = %err, event, "could not queue webhook event");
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
                    if let Err(err) = crate::webhook_outbox::enqueue_for_endpoint(
                        conn,
                        &inv.store_id,
                        &inv.id,
                        Some(&ep.id),
                        event,
                        &key,
                        body,
                    ) {
                        tracing::error!(error = %err, event, "could not queue custom webhook event");
                    }
                }
            }
        }
    }
    Ok(())
}

/// Return the subset of `(handled_key, vtxo_id, txid)` candidates already held
/// in `payments` or `unmatched_payments`.
///
/// Prepared once inside a single `Db::call` and split into separate `vtxo_id`
/// and `txid` statements so SQLite uses the covering partial indexes
/// `idx_payments_vtxo` / `idx_unmatched_vtxo` instead of falling back to a full
/// `SCAN payments` on an `OR` predicate.
fn recorded_keys(
    conn: &Connection,
    candidates: &[(String, Option<String>, Option<String>)],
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
    for (key, vtxo, txid) in candidates {
        let vtxo_clean = invoice::clean_dedupe_id(vtxo.as_deref());
        let txid_clean = invoice::clean_dedupe_id(txid.as_deref());
        if vtxo_clean.is_none() && txid_clean.is_none() {
            continue;
        }
        let held_by_vtxo = match vtxo_clean {
            Some(v) => stmt_vtxo.query_row(params![v], |row| row.get(0))?,
            None => false,
        };
        let held = if held_by_vtxo {
            true
        } else {
            match txid_clean {
                Some(t) => stmt_txid.query_row(params![t], |row| row.get(0))?,
                None => false,
            }
        };
        if held {
            held_keys.push(key.clone());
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
mod tests {
    use super::*;
    use crate::invoice::NewInvoice;
    use crate::models::Rail;
    use crate::wallet::{AspStatus, ReceiveAddresses, WalletError, WalletHealth};

    struct FakeWallet {
        payments: Vec<WalletPayment>,
        vtxos: Vec<WalletVtxo>,
    }

    impl WalletAdapter for FakeWallet {
        fn receive_addresses(&self, invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
            Ok(ReceiveAddresses {
                ark_address: format!("ark1q{invoice_id}"),
            })
        }

        fn balance_sats(&self) -> Result<i64, WalletError> {
            Ok(0)
        }

        fn poll_payments(&self, _since: i64) -> Result<Vec<WalletPayment>, WalletError> {
            Ok(self.payments.clone())
        }

        fn health(&self) -> WalletHealth {
            WalletHealth {
                reachable: true,
                balance_sats: Some(0),
                asp: AspStatus::Ok,
                detail: "fake".into(),
            }
        }

        fn vtxos(&self) -> Result<Vec<WalletVtxo>, WalletError> {
            Ok(self.vtxos.clone())
        }
    }

    async fn setup(_payments: Vec<WalletPayment>) -> (Db, String) {
        let db = Db::open(":memory:").unwrap();
        let (store, _, _) = db
            .call(|conn| store::create(conn, "Shop", None))
            .await
            .unwrap();

        let store_id = store.id.clone();
        db.call(move |conn| {
            invoice::insert(
                conn,
                &NewInvoice {
                    id: "inv_1".to_string(),
                    store_id,
                    order_id: Some("wc-1".to_string()),
                    amount_sats: 1000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qinv_1".to_string(),
                    expires_at: now_unix() + 1200,
                    confs_required: 1,
                    metadata_json: "{}".to_string(),
                },
            )
        })
        .await
        .unwrap();

        (db, store.id)
    }

    #[tokio::test]
    async fn tick_applies_matching_payment() {
        let payment = WalletPayment {
            address: "ark1qinv_1".to_string(),
            rail: Rail::Ark,
            amount_sats: 1000,
            vtxo_id: Some("vtxo_1".to_string()),
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        };
        let (db, store_id) = setup(vec![payment]).await;

        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![WalletPayment {
                    address: "ark1qinv_1".to_string(),
                    rail: Rail::Ark,
                    amount_sats: 1000,
                    vtxo_id: Some("vtxo_1".to_string()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: None,
                }],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );

        let applied = watcher.tick().await.unwrap();
        assert_eq!(applied, 1);

        let invoice = db
            .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(invoice.status, InvoiceStatus::Paid);
        assert_eq!(invoice.paid_sats, 1000);
    }

    #[tokio::test]
    async fn a_payment_to_a_replaced_lightning_invoice_still_finds_its_order() {
        // A fresh Lightning invoice replaced the first one, but the customer
        // paid the first: the Ark server can accept it a while after its
        // written end. It must count toward the same order, not go missing.
        let (db, store_id) = setup(vec![]).await;
        db.call(|c| {
            invoice::set_lightning_invoice(c, "inv_1", "lntbs10030n1pold", None)?;
            invoice::set_lightning_invoice(c, "inv_1", "lntbs10030n1pnew", None)
        })
        .await
        .unwrap();
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![WalletPayment {
                    address: "lntbs10030n1pold".to_string(),
                    rail: Rail::Ark,
                    amount_sats: 1000,
                    vtxo_id: Some("ln_old:0".to_string()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: None,
                }],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        assert_eq!(watcher.tick().await.unwrap(), 1, "credited to its order");
        let invoice = db
            .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(invoice.status, InvoiceStatus::Paid);
    }

    #[tokio::test]
    async fn a_lightning_payment_of_our_own_invoice_pays_the_order_in_full() {
        // The Ark server keeps its receive fee: 1003 asked (1000 + fee),
        // 998 arrived after rounding. The order is still paid, not underpaid.
        let (db, store_id) = setup(vec![]).await;
        db.call(|c| invoice::set_lightning_invoice(c, "inv_1", "lntbs10030n1pfake", None))
            .await
            .unwrap();
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![WalletPayment {
                    address: "lntbs10030n1pfake".to_string(),
                    rail: Rail::Ark,
                    amount_sats: 998,
                    vtxo_id: Some("ln_1:0".to_string()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: None,
                }],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        assert_eq!(watcher.tick().await.unwrap(), 1);
        let invoice = db
            .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(invoice.status, InvoiceStatus::Paid);
        assert_eq!(invoice.paid_sats, 1000);
    }

    #[tokio::test]
    async fn an_address_counts_as_in_use_only_while_its_request_can_still_be_paid() {
        let (db, store_id) = setup(vec![]).await;
        let in_use = |db: Db, a: &'static str| async move {
            db.call(move |c| invoice::ark_address_in_use(c, a))
                .await
                .unwrap()
        };
        assert!(in_use(db.clone(), "ark1qinv_1").await);
        assert!(!in_use(db.clone(), "ark1qsomething_else").await);
        db.call(move |c| invoice::cancel(c, &store_id, "inv_1"))
            .await
            .unwrap();
        assert!(
            !in_use(db.clone(), "ark1qinv_1").await,
            "cancelled: free again"
        );
    }

    fn test_invoice() -> crate::models::Invoice {
        crate::models::Invoice {
            id: "inv_t".into(),
            store_id: "store_t".into(),
            order_id: None,
            status: InvoiceStatus::Pending,
            amount_sats: 0,
            fiat_currency: None,
            fiat_amount: None,
            rate: None,
            rate_source: None,
            rate_locked_at: None,
            ark_address: String::new(),
            expires_at: 0,
            paid_at: None,
            paid_sats: 0,
            confs_required: 1,
            metadata_json: "{}".into(),
            created_at: 0,
        }
    }

    #[test]
    fn a_lightning_amount_far_from_the_order_is_counted_as_what_arrived() {
        let ln = |sats: i64| WalletPayment {
            address: "lntbs1fake".to_string(),
            rail: Rail::Ark,
            amount_sats: sats,
            vtxo_id: None,
            txid: None,
            detected_at: 0,
            confirmed_at: None,
        };
        let invoice = |meta: &str| crate::models::Invoice {
            amount_sats: 100_000,
            metadata_json: meta.to_string(),
            ..test_invoice()
        };
        let plain = invoice("{}");
        // Within 1% (no fee quoted): the order is paid exactly.
        assert_eq!(credited_amount(&ln(99_500), &plain), 100_000);
        assert_eq!(credited_amount(&ln(100_400), &plain), 100_000);
        // Far off: never rounded up to "paid".
        assert_eq!(credited_amount(&ln(1), &plain), 1);
        assert_eq!(credited_amount(&ln(50_000), &plain), 50_000);
        assert_eq!(credited_amount(&ln(150_000), &plain), 150_000);
        // A quoted fee widens the margin by that fee.
        let with_fee = invoice(r#"{"lightning_fee_estimate_sat": 2000}"#);
        assert_eq!(credited_amount(&ln(102_000), &with_fee), 100_000);
        assert_eq!(credited_amount(&ln(97_500), &with_fee), 100_000);
        assert_eq!(credited_amount(&ln(96_000), &with_fee), 96_000);
        // Zero/negative or below half of a tiny invoice must never snap up to full credit (M5).
        assert_eq!(credited_amount_for_sats(0, true, 10, 50), 0);
        assert_eq!(credited_amount_for_sats(-5, true, 10, 50), -5);
        assert_eq!(credited_amount_for_sats(1, true, 10, 50), 1);
        assert_eq!(credited_amount_for_sats(4, true, 10, 50), 4);
        assert_eq!(credited_amount_for_sats(5, true, 10, 50), 10);
        // Not Lightning: always what arrived.
        let mut ark = ln(99_999);
        ark.address = "tark1qqq".to_string();
        assert_eq!(credited_amount(&ark, &plain), 99_999);
    }

    fn onchain_payment() -> WalletPayment {
        WalletPayment {
            address: "bc1qinv_1".to_string(),
            rail: Rail::Onchain,
            amount_sats: 1000,
            vtxo_id: None,
            txid: Some("tx_onchain_1".to_string()),
            detected_at: now_unix(),
            confirmed_at: Some(now_unix()),
        }
    }

    #[tokio::test]
    async fn money_that_arrives_on_chain_is_parked_never_credited() {
        // EBP takes no on-chain payments. An old invoice may still hold the
        // on-chain address it was given earlier; money sent there must be shown
        // to the merchant, not credited.
        let (db, store_id) = setup(vec![]).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET onchain_address = 'bc1qinv_1' WHERE id = 'inv_1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![onchain_payment()],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );

        assert_eq!(watcher.tick().await.unwrap(), 0, "must not credit");

        let invoice = db
            .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(invoice.status, InvoiceStatus::Pending);

        let parked: i64 = db
            .call(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'onchain_rail_disabled'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(parked, 1);
    }

    #[tokio::test]
    async fn on_chain_money_to_an_address_no_invoice_owns_is_written_down_not_credited() {
        // For example money sent to an address of this server outside any
        // invoice: nothing is credited, and it is written down once as money
        // from elsewhere so the owner can see where it came from.
        let (db, store_id) = setup(vec![]).await;
        let mut stray = onchain_payment();
        stray.address = "bc1qsomeoneelse".to_string();
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![stray],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        assert_eq!(watcher.tick().await.unwrap(), 0);
        let invoice = db
            .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(invoice.status, InvoiceStatus::Pending);
        let parked: (i64, String) = db
            .call(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*), MAX(reason) FROM unmatched_payments WHERE invoice_id IS NULL",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(parked, (1, "unknown_address".to_string()));
    }

    #[tokio::test]
    async fn repeated_ticks_do_not_report_a_credited_payment_as_unmatched() {
        // The wallet keeps returning the same history entry on every poll.
        let (db, _) = setup(vec![]).await;
        let payment = WalletPayment {
            address: "ark1qinv_1".to_string(),
            rail: Rail::Ark,
            amount_sats: 1000,
            vtxo_id: Some("vtxo_1".to_string()),
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        };
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![payment],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        assert_eq!(watcher.tick().await.unwrap(), 1);
        assert_eq!(watcher.tick().await.unwrap(), 0);
        assert_eq!(watcher.tick().await.unwrap(), 0);

        let unmatched: i64 = db
            .call(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM unmatched_payments", [], |r| r.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(unmatched, 0, "credited payments are never 'late'");
    }

    #[tokio::test]
    async fn payment_completed_after_the_deadline_is_parked_even_if_still_pending() {
        // R6: the invoice has not been flipped to expired yet (same tick),
        // but the wallet says the payment completed long after expires_at.
        let (db, _) = setup(vec![]).await;
        let payment = WalletPayment {
            address: "ark1qinv_1".to_string(),
            rail: Rail::Ark,
            amount_sats: 1000,
            vtxo_id: Some("vtxo_late".to_string()),
            txid: None,
            detected_at: now_unix() + 30 * 86_400,
            confirmed_at: None,
        };
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![payment],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        assert_eq!(watcher.tick().await.unwrap(), 0, "must not be credited");
        let reason: String = db
            .call(|conn| {
                Ok(conn.query_row("SELECT reason FROM unmatched_payments", [], |r| r.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(reason, "paid_after_expiry");
    }

    async fn queued_notices(db: &Db) -> String {
        db.call(|c| Ok(crate::settings::get(c, "alert_notices")?.unwrap_or_default()))
            .await
            .unwrap()
    }

    async fn trouble_showing(db: &Db) -> bool {
        db.call(|c| Ok(save_trouble_showing(c, now_unix())))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_payment_that_cannot_be_saved_shows_trouble_alerts_once_and_clears_when_saved() {
        let (db, store_id) = setup(vec![]).await;
        let watcher = late_watcher(&db, vec![ark_payment("vtxo_a", 1000)]);
        // Make the invoice update change nothing, as a lost race would.
        db.call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER no_update BEFORE UPDATE ON invoices BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

        // First failure: trouble shows on Home, but no phone alert yet.
        assert!(watcher.tick().await.is_err());
        assert!(trouble_showing(&db).await);
        assert_eq!(queued_notices(&db).await, "");

        // Still failing after five minutes: exactly one phone alert.
        db.call(|c| crate::settings::set(c, SAVE_TROUBLE_KEY, &(now_unix() - 400).to_string()))
            .await
            .unwrap();
        assert!(watcher.tick().await.is_err());
        assert!(watcher.tick().await.is_err());
        assert_eq!(queued_notices(&db).await, "payment_not_saved");
        db.call(|c| crate::settings::set(c, "alert_notices", ""))
            .await
            .unwrap();
        assert!(watcher.tick().await.is_err());
        assert_eq!(queued_notices(&db).await, "", "no repeat alert");

        // The cause goes away: the payment is saved and the trouble clears.
        db.call(|conn| {
            conn.execute_batch("DROP TRIGGER no_update;")?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(watcher.tick().await.unwrap(), 1);
        assert!(!trouble_showing(&db).await);
        let invoice = db
            .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(invoice.status, InvoiceStatus::Paid);
    }

    fn extra_invoice(store_id: &str, id: &str, expires_in: i64) -> NewInvoice {
        NewInvoice {
            id: id.to_string(),
            store_id: store_id.to_string(),
            order_id: Some(format!("wc-{id}")),
            amount_sats: 1000,
            fiat_currency: None,
            fiat_amount: None,
            rate: None,
            rate_source: None,
            rate_locked_at: None,
            ark_address: format!("ark1q{id}"),
            expires_at: now_unix() + expires_in,
            confs_required: 1,
            metadata_json: "{}".to_string(),
        }
    }

    async fn status_of(db: &Db, store_id: &str, id: &str) -> InvoiceStatus {
        let (store_id, id) = (store_id.to_string(), id.to_string());
        db.call(move |conn| invoice::get(conn, &store_id, &id))
            .await
            .unwrap()
            .unwrap()
            .status
    }

    #[tokio::test]
    async fn one_payment_that_cannot_be_saved_does_not_hold_up_the_others() {
        let (db, store_id) = setup(vec![]).await;
        let sid = store_id.clone();
        db.call(move |conn| {
            invoice::insert(conn, &extra_invoice(&sid, "inv_2", 1200))?;
            invoice::insert(conn, &extra_invoice(&sid, "inv_3", -10))
        })
        .await
        .unwrap();
        let mut second = ark_payment("vtxo_b", 1000);
        second.address = "ark1qinv_2".to_string();
        let watcher = late_watcher(&db, vec![ark_payment("vtxo_a", 1000), second]);
        // Only inv_1's update fails (as a lost race would).
        db.call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER no_update_1 BEFORE UPDATE ON invoices WHEN NEW.id = 'inv_1' BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

        assert!(
            watcher.tick().await.is_err(),
            "the unsaved payment is still reported"
        );
        assert_eq!(
            status_of(&db, &store_id, "inv_2").await,
            InvoiceStatus::Paid
        );
        assert_eq!(
            status_of(&db, &store_id, "inv_1").await,
            InvoiceStatus::Pending
        );
        // Expiry still ran in the same check.
        assert_eq!(
            status_of(&db, &store_id, "inv_3").await,
            InvoiceStatus::Expired
        );
        assert!(trouble_showing(&db).await);
        // The cursor did not move past the unsaved payment.
        let cursor = db
            .call(|c| crate::db::get_setting(c, HISTORY_CURSOR_KEY))
            .await
            .unwrap();
        assert!(
            cursor.is_none(),
            "cursor stays put while a payment is unsaved"
        );

        // The cause goes away: the unsaved one is saved, the saved one is not doubled.
        db.call(|conn| {
            conn.execute_batch("DROP TRIGGER no_update_1;")?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(watcher.tick().await.unwrap(), 1);
        assert_eq!(
            status_of(&db, &store_id, "inv_1").await,
            InvoiceStatus::Paid
        );
        let paid: i64 = db
            .call(|c| {
                Ok(c.query_row(
                    "SELECT paid_sats FROM invoices WHERE id = 'inv_2'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(paid, 1000, "not credited twice");
        assert!(!trouble_showing(&db).await);
    }

    #[tokio::test]
    async fn the_unsaved_payment_line_stays_for_as_long_as_the_trouble_does() {
        let (db, _) = setup(vec![]).await;
        // The trouble began two days ago and is still happening now.
        db.call(|c| {
            crate::settings::set(c, SAVE_TROUBLE_KEY, &(now_unix() - 172_800).to_string())?;
            note_save_trouble(c, now_unix())
        })
        .await
        .unwrap();
        assert!(trouble_showing(&db).await);
        // If it stopped being refreshed (the watcher itself is gone) it expires.
        db.call(|c| {
            crate::settings::set(
                c,
                SAVE_TROUBLE_SEEN_KEY,
                &(now_unix() - 172_800).to_string(),
            )
        })
        .await
        .unwrap();
        assert!(!trouble_showing(&db).await);
    }

    #[tokio::test]
    async fn a_short_hiccup_clears_without_any_phone_alert() {
        let (db, _) = setup(vec![]).await;
        let watcher = late_watcher(&db, vec![ark_payment("vtxo_a", 1000)]);
        db.call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER no_update BEFORE UPDATE ON invoices BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(watcher.tick().await.is_err());
        db.call(|conn| {
            conn.execute_batch("DROP TRIGGER no_update;")?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(watcher.tick().await.unwrap(), 1);
        assert!(!trouble_showing(&db).await);
        assert_eq!(queued_notices(&db).await, "");
    }

    #[tokio::test]
    async fn a_payment_that_can_never_be_counted_is_parked_under_alerts_not_skipped() {
        let (db, _) = setup(vec![]).await;
        // A zero-sat entry on an open invoice's address is refused for good.
        let watcher = late_watcher(&db, vec![ark_payment("vtxo_zero", 0)]);
        assert_eq!(watcher.tick().await.unwrap(), 0);
        let reason: String = db
            .call(|conn| {
                Ok(conn.query_row("SELECT reason FROM unmatched_payments", [], |r| r.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(reason, "could_not_be_recorded");
        assert!(!trouble_showing(&db).await, "a verdict is not trouble");
    }

    /// Expire `inv_1` as if its 20-minute countdown ended `ago` seconds back.
    async fn expire_inv_1(db: &Db, ago: i64) {
        db.call(move |c| {
            c.execute(
                "UPDATE invoices SET status = 'expired', expires_at = ?1 WHERE id = 'inv_1'",
                [now_unix() - ago],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    fn late_watcher(db: &Db, payments: Vec<WalletPayment>) -> PollingWatcher {
        PollingWatcher::new(
            Arc::new(FakeWallet {
                payments,
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        )
    }

    fn ark_payment(vtxo: &str, sats: i64) -> WalletPayment {
        WalletPayment {
            address: "ark1qinv_1".to_string(),
            rail: Rail::Ark,
            amount_sats: sats,
            vtxo_id: Some(vtxo.to_string()),
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        }
    }

    async fn count(db: &Db, sql: &'static str) -> i64 {
        db.call(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    /// Fuzz: random streams of wallet history, as the watcher really sees it, across
    /// several invoices at once. Payments to each invoice (part, exact, over), money to
    /// addresses nobody issued, the same coin reported again (with the same or a
    /// different amount or address), entries in a new order on every read, and server
    /// restarts between reads. Whatever happens:
    /// - a coin is counted at most once, anywhere;
    /// - it is counted only to the invoice whose address it was sent to, and only with an
    ///   amount the wallet reported for it;
    /// - no coin is lost: each one is either counted or written down for the owner;
    /// - each invoice's received total is exactly the sum of what was counted to it, and
    ///   its status follows that total.
    #[tokio::test]
    async fn fuzz_payment_streams_are_counted_once_and_only_to_their_own_invoice() {
        // Each case runs a whole little shop, so the long run is capped.
        for case in 0..crate::fuzz::cases(60).min(5_000) {
            let mut rng = crate::fuzz::Rng::for_case(0x9E37_79B9_7F4A_7C15, case);
            let db = Db::open(":memory:").unwrap();
            let (store, _, _) = db
                .call(|conn| store::create(conn, "Shop", None))
                .await
                .unwrap();
            let n_inv = 2 + rng.below(4) as usize;
            let mut amounts = Vec::new();
            for i in 0..n_inv {
                let amount = 1_000 + rng.below(49_000) as i64;
                amounts.push(amount);
                let store_id = store.id.clone();
                db.call(move |conn| {
                    invoice::insert(
                        conn,
                        &NewInvoice {
                            id: format!("inv_{i}"),
                            store_id,
                            order_id: Some(format!("wc-{i}")),
                            amount_sats: amount,
                            fiat_currency: None,
                            fiat_amount: None,
                            rate: None,
                            rate_source: None,
                            rate_locked_at: None,
                            ark_address: format!("ark1qinv_{i}"),
                            expires_at: now_unix() + 1200,
                            confs_required: 1,
                            metadata_json: "{}".to_string(),
                        },
                    )
                })
                .await
                .unwrap();
            }
            let mut history: Vec<WalletPayment> = Vec::new();
            let mut watcher = late_watcher(&db, vec![]);
            let steps = 3 + rng.below(25);
            for step in 0..steps {
                let pick = rng.below(10);
                let entry = if pick < 5 || history.is_empty() {
                    // A payment to one of the invoices: part, exact or over.
                    let i = rng.below(n_inv as u64) as usize;
                    let sats = match rng.below(3) {
                        0 => 1 + rng.below(amounts[i] as u64) as i64,
                        1 => amounts[i],
                        _ => amounts[i] + 1 + rng.below(5_000) as i64,
                    };
                    WalletPayment {
                        address: format!("ark1qinv_{i}"),
                        rail: Rail::Ark,
                        amount_sats: sats,
                        vtxo_id: Some(format!("v{case}_{step}")),
                        txid: None,
                        detected_at: now_unix(),
                        confirmed_at: None,
                    }
                } else if pick < 7 {
                    // Money to an address no invoice has.
                    WalletPayment {
                        address: format!("ark1qstranger{}", rng.below(3)),
                        rail: Rail::Ark,
                        amount_sats: 1 + rng.below(10_000) as i64,
                        vtxo_id: Some(format!("v{case}_{step}")),
                        txid: None,
                        detected_at: now_unix(),
                        confirmed_at: None,
                    }
                } else {
                    // The same coin reported again, maybe with a changed amount or address.
                    let mut again = history[rng.below(history.len() as u64) as usize].clone();
                    if rng.below(2) == 0 {
                        again.amount_sats = 1 + rng.below(60_000) as i64;
                    }
                    if rng.below(3) == 0 {
                        again.address = format!("ark1qinv_{}", rng.below(n_inv as u64));
                    }
                    again
                };
                history.push(entry);
                // Every read may list the history in another order.
                for k in (1..history.len()).rev() {
                    history.swap(k, rng.below(k as u64 + 1) as usize);
                }
                if rng.below(4) == 0 {
                    // A restart: a new watcher on the same database.
                    watcher = late_watcher(&db, history.clone());
                } else {
                    watcher = PollingWatcher {
                        wallet: Arc::new(FakeWallet {
                            payments: history.clone(),
                            vtxos: vec![],
                        }),
                        ..watcher
                    };
                }
                let _ = watcher.tick().await;
            }

            let rows: Vec<(String, String, i64)> = db
                .call(|c| {
                    let mut st = c.prepare(
                        "SELECT p.vtxo_id, i.ark_address, p.amount_sats
                         FROM payments p JOIN invoices i ON i.id = p.invoice_id",
                    )?;
                    let v = st
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(v)
                })
                .await
                .unwrap();
            let parked: Vec<String> = db
                .call(|c| {
                    let mut st = c.prepare(
                        "SELECT vtxo_id FROM unmatched_payments WHERE vtxo_id IS NOT NULL",
                    )?;
                    let v = st
                        .query_map([], |r| r.get(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(v)
                })
                .await
                .unwrap();
            let ctx = format!("case {case} (EBP_FUZZ_CASES to repeat), history {history:?}");
            let mut counted = std::collections::HashSet::new();
            for (vtxo, addr, sats) in &rows {
                assert!(
                    counted.insert(vtxo.clone()),
                    "coin {vtxo} counted twice: {ctx}"
                );
                assert!(
                    history.iter().any(|h| h.vtxo_id.as_deref() == Some(vtxo.as_str())
                        && &h.address == addr
                        && h.amount_sats == *sats),
                    "coin {vtxo} counted to {addr} with {sats} sats, which the wallet never reported: {ctx}"
                );
                assert!(
                    !addr.contains("stranger"),
                    "a stranger's coin was counted: {ctx}"
                );
                assert!(
                    !parked.contains(vtxo),
                    "coin {vtxo} was both counted and written down as not counted: {ctx}"
                );
            }
            for h in &history {
                let v = h.vtxo_id.clone().unwrap();
                assert!(
                    counted.contains(&v) || parked.contains(&v),
                    "coin {v} was neither counted nor written down: {ctx}"
                );
            }
            for (i, amount) in amounts.iter().enumerate() {
                let id = format!("inv_{i}");
                let (paid, status): (i64, String) = db
                    .call(move |c| {
                        Ok(c.query_row(
                            "SELECT paid_sats, status FROM invoices WHERE id = ?1",
                            [&id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )?)
                    })
                    .await
                    .unwrap();
                let addr = format!("ark1qinv_{i}");
                let sum: i64 = rows.iter().filter(|r| r.1 == addr).map(|r| r.2).sum();
                assert_eq!(
                    paid, sum,
                    "invoice {i}: received total vs counted coins: {ctx}"
                );
                let want = if sum == 0 {
                    "pending"
                } else {
                    invoice::status_after_payment(sum, *amount).as_str()
                };
                assert_eq!(
                    status, want,
                    "invoice {i} status for {sum} of {amount}: {ctx}"
                );
            }
        }
    }

    #[tokio::test]
    async fn an_event_missed_earlier_is_queued_once_by_the_next_check() {
        let (db, store_id) = setup(vec![]).await;
        db.call(move |c| {
            store::set_webhook(c, &store_id, Some("https://shop.example.com/hook"), true)
                .map(|_| ())
        })
        .await
        .unwrap();
        // Expired by a page view (no event queued), as `expire_if_due` does.
        expire_inv_1(&db, 600).await;
        let watcher = late_watcher(&db, vec![]);
        watcher.tick().await.unwrap();
        watcher.tick().await.unwrap();
        let sql = "SELECT COUNT(*) FROM webhook_deliveries WHERE event = 'invoice.expired'";
        assert_eq!(count(&db, sql).await, 1, "queued once, never twice");
    }

    async fn status_and_paid(db: &Db) -> (String, i64) {
        db.call(|c| {
            Ok(c.query_row(
                "SELECT status, paid_sats FROM invoices WHERE id = 'inv_1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_part_payment_reaching_an_invoice_that_just_expired_is_written_down() {
        // Found by review (26 November 2026): a part payment seen inside the
        // 2-minute grace, or even before the deadline, on an invoice that had
        // already been flipped to expired, was refused by record_payment and
        // then dropped without a trace, every tick, forever.
        let (db, _) = setup(vec![]).await;
        expire_inv_1(&db, 30).await;
        let mut before_deadline = ark_payment("v_part_a", 300);
        before_deadline.detected_at = now_unix() - 60;
        let in_grace = ark_payment("v_part_b", 400);
        let watcher = late_watcher(&db, vec![before_deadline, in_grace]);
        assert_eq!(
            watcher.tick().await.unwrap(),
            0,
            "a part payment never revives an expired invoice"
        );
        let parked = "SELECT COUNT(*) FROM unmatched_payments WHERE invoice_id = 'inv_1' AND reason = 'paid_after_expiry'";
        assert_eq!(
            count(&db, parked).await,
            2,
            "both are written down with their invoice"
        );
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM payments").await,
            0,
            "and not counted"
        );
        // Remembered: written once, and the next check skips them.
        watcher.tick().await.unwrap();
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            2
        );
        assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 0));
    }

    /// `inv_1` (1,000 sats) got a first part payment of 400 sats 20 minutes ago.
    async fn part_paid_20_minutes_ago(db: &Db) {
        db.call(|c| {
            let first = invoice::ObservedPayment {
                invoice_id: "inv_1".into(),
                rail: "ark".into(),
                amount_sats: 400,
                received_sats: Some(400),
                vtxo_id: Some("v_first".into()),
                txid: None,
                detected_at: now_unix() - 1_200,
                confirmed_at: None,
            };
            invoice::record_payment(c, &first)?.expect("counted");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_top_up_written_down_as_too_late_is_never_also_counted_after_expiry() {
        // Found by review (26 November 2026): after the invoice expired and the
        // hourly full pass (or a restart) looked at the parked top-up again, it
        // counted as a "full late payment" too: the same money in two places.
        let (db, _) = setup(vec![]).await;
        part_paid_20_minutes_ago(&db).await;
        let mut top_up = ark_payment("v_rest", 600);
        top_up.detected_at = now_unix() - 120; // 18 minutes after the first: window closed
        let watcher = late_watcher(&db, vec![top_up]);
        assert_eq!(watcher.tick().await.unwrap(), 0);
        let parked = "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'topup_window_closed'";
        assert_eq!(count(&db, parked).await, 1);
        // The invoice expires; then everything is looked at again.
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET status = 'expired', expires_at = ?1 WHERE id = 'inv_1'",
                [now_unix() - 30],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        watcher.handled.lock().unwrap().last_full_pass = 1;
        assert_eq!(
            watcher.tick().await.unwrap(),
            0,
            "not counted on the second look"
        );
        assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 400));
        assert_eq!(count(&db, "SELECT COUNT(*) FROM payments").await, 1);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            1
        );
    }

    #[tokio::test]
    async fn a_late_top_up_first_seen_after_expiry_still_respects_the_window() {
        let (db, _) = setup(vec![]).await;
        part_paid_20_minutes_ago(&db).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET status = 'expired', expires_at = ?1 WHERE id = 'inv_1'",
                [now_unix() - 30],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let mut top_up = ark_payment("v_rest", 600);
        top_up.detected_at = now_unix() - 120;
        let watcher = late_watcher(&db, vec![top_up]);
        assert_eq!(
            watcher.tick().await.unwrap(),
            0,
            "the top-up window applies after expiry too"
        );
        let parked = "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'topup_window_closed'";
        assert_eq!(count(&db, parked).await, 1);
        assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 400));
    }

    #[tokio::test]
    async fn a_full_payment_just_after_the_deadline_still_completes_the_order() {
        // The fixes above must not stop the rule that a full payment inside
        // the late window completes an expired invoice.
        let (db, _) = setup(vec![]).await;
        expire_inv_1(&db, 30).await;
        let watcher = late_watcher(&db, vec![ark_payment("v_full", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 1);
        assert_eq!(status_and_paid(&db).await, ("paid".to_string(), 1000));
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            0
        );
    }

    // Found by mutation testing (26 November 2026): the exact lengths of the
    // late window, the top-up window and the clock-skew grace.
    #[tokio::test]
    async fn a_full_payment_two_hours_late_still_completes_the_order() {
        let (db, _) = setup(vec![]).await;
        expire_inv_1(&db, 2 * 3_600).await;
        let watcher = late_watcher(&db, vec![ark_payment("v_2h", 1000)]);
        assert_eq!(
            watcher.tick().await.unwrap(),
            1,
            "the late window is 3 hours"
        );
        assert_eq!(status_and_paid(&db).await, ("paid".to_string(), 1000));
    }

    #[tokio::test]
    async fn a_top_up_five_minutes_after_the_first_payment_is_counted() {
        let (db, _) = setup(vec![]).await;
        db.call(|c| {
            let first = invoice::ObservedPayment {
                invoice_id: "inv_1".into(),
                rail: "ark".into(),
                amount_sats: 400,
                received_sats: Some(400),
                vtxo_id: Some("v_first".into()),
                txid: None,
                detected_at: now_unix() - 300,
                confirmed_at: None,
            };
            invoice::record_payment(c, &first)?.expect("counted");
            Ok(())
        })
        .await
        .unwrap();
        let watcher = late_watcher(&db, vec![ark_payment("v_rest", 600)]);
        assert_eq!(
            watcher.tick().await.unwrap(),
            1,
            "the top-up window is 15 minutes"
        );
        assert_eq!(status_and_paid(&db).await, ("paid".to_string(), 1000));
    }

    #[tokio::test]
    async fn a_part_payment_a_minute_after_the_deadline_counts_while_the_invoice_is_open() {
        // Inside the 2-minute clock-skew grace, before the sweep marked it expired.
        let (db, _) = setup(vec![]).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET expires_at = ?1 WHERE id = 'inv_1'",
                [now_unix() - 60],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let watcher = late_watcher(&db, vec![ark_payment("v_skew", 400)]);
        assert_eq!(watcher.tick().await.unwrap(), 1, "counted on the invoice");
        // The same check then expires it (its time has run out); the 400 sats stay counted.
        assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 400));
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            0
        );
        assert_eq!(
            queued_notices(&db).await,
            "part_paid_expired",
            "expiring a part-paid invoice alerts the owner"
        );
    }

    #[tokio::test]
    async fn the_late_invoice_notice_is_not_repeated_when_everything_is_looked_at_again() {
        let (db, _) = setup(vec![]).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        expire_inv_1(&db, crate::invoice::LATE_FULL_PAYMENT_SECS + 3_600).await;
        let watcher = late_watcher(&db, vec![ark_payment("v_late2", 1000)]);
        watcher.tick().await.unwrap();
        db.call(|c| crate::settings::set(c, "alert_notices", ""))
            .await
            .unwrap();
        watcher.handled.lock().unwrap().last_full_pass = 1; // the hourly full pass
        watcher.tick().await.unwrap();
        let notices = db
            .call(|c| crate::settings::get(c, "alert_notices"))
            .await
            .unwrap()
            .unwrap_or_default();
        assert_eq!(notices, "", "one notice per payment, ever");
    }

    #[tokio::test]
    async fn a_late_payment_for_an_invoice_from_the_invoices_tab_notifies_once() {
        let (db, _store_id) = setup(vec![]).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        // Long past the late window: parked under Alerts, not counted.
        expire_inv_1(&db, crate::invoice::LATE_FULL_PAYMENT_SECS + 3_600).await;
        let watcher = late_watcher(&db, vec![ark_payment("v_late", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 0, "not counted");
        let notices = || {
            let db = db.clone();
            async move {
                db.call(|c| crate::settings::get(c, "alert_notices"))
                    .await
                    .unwrap()
                    .unwrap_or_default()
            }
        };
        assert_eq!(notices().await, "invoice_paid_late");
        let sql = "SELECT COUNT(*) FROM unmatched_payments WHERE invoice_id = 'inv_1'";
        assert_eq!(count(&db, sql).await, 1, "written down with the invoice");
        db.call(|c| crate::settings::set(c, "alert_notices", ""))
            .await
            .unwrap();
        for _ in 0..3 {
            watcher.tick().await.unwrap();
        }
        assert_eq!(notices().await, "", "never queued again");
    }

    #[tokio::test]
    async fn a_full_payment_within_the_late_window_completes_an_invoice_from_the_invoices_tab() {
        // Owner decision, 28 November 2026: up to 3 hours after the deadline a
        // payment that covers the whole amount still counts, as for shop orders.
        let (db, _store_id) = setup(vec![]).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        expire_inv_1(&db, crate::invoice::LATE_FULL_PAYMENT_SECS - 600).await;
        let watcher = late_watcher(&db, vec![ark_payment("v_inwindow", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 1, "counted");
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM invoices WHERE id = 'inv_1' AND status = 'paid'"
            )
            .await,
            1,
            "the invoice is paid"
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM unmatched_payments WHERE invoice_id = 'inv_1'"
            )
            .await,
            0,
            "nothing parked under Alerts"
        );
    }

    #[tokio::test]
    async fn a_paid_invoice_from_the_invoices_tab_notifies_the_phone_once() {
        let (db, _store_id) = setup(vec![]).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let notices = |db: Db| async move {
            db.call(|c| crate::settings::get(c, "alert_notices"))
                .await
                .unwrap()
                .unwrap_or_default()
        };
        let watcher = late_watcher(&db, vec![ark_payment("v_inv", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 1, "credited");
        assert_eq!(
            notices(db.clone()).await,
            "",
            "paid manual invoices follow the payment-activity schedule, no separate immediate notice"
        );
        let paid_count = db.call(|c| crate::alerts::paid_since(c, 0)).await.unwrap();
        assert_eq!(
            paid_count, 1,
            "paid manual invoice is counted by the unified payment-activity alert"
        );
        for _ in 0..3 {
            watcher.tick().await.unwrap();
        }
        assert_eq!(notices(db.clone()).await, "", "never queued later either");
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM webhook_deliveries").await,
            0,
            "no shop event for an invoice made by hand"
        );
    }

    async fn make_manual(db: &Db) {
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    async fn written_down(db: &Db) -> Vec<(Option<String>, i64)> {
        db.call(|c| {
            let mut st =
                c.prepare("SELECT invoice_id, amount_sats FROM unmatched_payments ORDER BY id")?;
            let rows: Vec<(Option<String>, i64)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
    }

    /// Invoice drill 5.1: an invoice from the Invoices tab paid twice before its
    /// deadline. The first payment pays it; the second is written down against the
    /// same invoice (shown there as "Paid again" and under Alerts), never added to it.
    #[tokio::test]
    async fn an_invoice_paid_twice_on_time_counts_the_first_and_writes_down_the_second() {
        let (db, store_id) = setup(vec![]).await;
        make_manual(&db).await;
        let watcher = late_watcher(
            &db,
            vec![ark_payment("v_first", 1000), ark_payment("v_second", 1000)],
        );
        assert_eq!(watcher.tick().await.unwrap(), 1, "only the first counts");
        for _ in 0..2 {
            assert_eq!(watcher.tick().await.unwrap(), 0, "and never later");
        }
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Paid);
        assert_eq!(inv.paid_sats, 1000, "never credited twice");
        assert_eq!(
            written_down(&db).await,
            vec![(Some("inv_1".to_string()), 1000)],
            "the second payment is written down once, against this invoice"
        );
    }

    /// Invoice drill 4.2: money sent to a cancelled invoice from the Invoices tab.
    /// It stays cancelled and unpaid, and the payment is written down against that
    /// invoice, so it shows there ("Paid after cancelling") and under Alerts.
    #[tokio::test]
    async fn a_payment_to_a_cancelled_invoice_is_written_down_against_it_and_not_counted() {
        let (db, store_id) = setup(vec![]).await;
        make_manual(&db).await;
        let sid = store_id.clone();
        db.call(move |c| invoice::cancel(c, &sid, "inv_1"))
            .await
            .unwrap();
        let watcher = late_watcher(&db, vec![ark_payment("v_after_cancel", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 0, "nothing counted");
        watcher.tick().await.unwrap();
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Cancelled);
        assert_eq!(inv.paid_sats, 0);
        assert_eq!(
            written_down(&db).await,
            vec![(Some("inv_1".to_string()), 1000)]
        );
    }

    /// Invoice drill 7.4: turning the Invoices tab off hides it, but an invoice that
    /// is already out still takes its payment.
    #[tokio::test]
    async fn an_invoice_still_counts_its_payment_after_the_invoices_tab_is_turned_off() {
        let (db, store_id) = setup(vec![]).await;
        make_manual(&db).await;
        db.call(|c| crate::manual_invoice::set_enabled(c, false))
            .await
            .unwrap();
        let watcher = late_watcher(&db, vec![ark_payment("v_tab_off", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 1, "counted");
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Paid);
        assert_eq!(inv.paid_sats, 1000);
        assert!(written_down(&db).await.is_empty());
    }

    #[tokio::test]
    async fn full_payment_after_expiry_completes_the_order() {
        let (db, store_id) = setup(vec![]).await;
        expire_inv_1(&db, 600).await;
        let watcher = late_watcher(&db, vec![ark_payment("v_late", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 1, "credited");
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Paid);
        assert_eq!(inv.paid_sats, 1000);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            0
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM audit_log WHERE action = 'invoice.paid_late'"
            )
            .await,
            1
        );
        // Polling the same history again changes nothing.
        assert_eq!(watcher.tick().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn part_payment_after_expiry_is_still_parked() {
        let (db, store_id) = setup(vec![]).await;
        expire_inv_1(&db, 600).await;
        let watcher = late_watcher(&db, vec![ark_payment("v_part", 400)]);
        assert_eq!(watcher.tick().await.unwrap(), 0);
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Expired);
        assert_eq!(inv.paid_sats, 0);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            1
        );
    }

    #[tokio::test]
    async fn full_payment_long_after_expiry_is_parked() {
        let (db, store_id) = setup(vec![]).await;
        expire_inv_1(&db, 4 * 3600).await; // past the 3-hour late window
        let watcher = late_watcher(&db, vec![ark_payment("v_vlate", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 0);
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Expired);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            1
        );
    }

    #[tokio::test]
    async fn second_full_payment_after_a_late_completion_is_parked_as_extra() {
        let (db, store_id) = setup(vec![]).await;
        expire_inv_1(&db, 600).await;
        let watcher = late_watcher(
            &db,
            vec![ark_payment("v_one", 1000), ark_payment("v_two", 1000)],
        );
        assert_eq!(watcher.tick().await.unwrap(), 1, "only the first counts");
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Paid);
        assert_eq!(inv.paid_sats, 1000, "never credited twice");
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            1
        );
    }

    #[tokio::test]
    async fn cancelled_invoice_is_never_revived() {
        let (db, store_id) = setup(vec![]).await;
        db.call(|c| {
            c.execute(
                "UPDATE invoices SET status = 'cancelled' WHERE id = 'inv_1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let watcher = late_watcher(&db, vec![ark_payment("v_c", 1000)]);
        assert_eq!(watcher.tick().await.unwrap(), 0);
        let inv = db
            .call(move |c| invoice::get(c, &store_id, "inv_1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inv.status, InvoiceStatus::Cancelled);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            1
        );
    }

    #[tokio::test]
    async fn tick_records_money_from_elsewhere_without_crediting() {
        let (db, _) = setup(vec![]).await;
        let db2 = db.clone();
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![WalletPayment {
                    address: "ark1qsomeone_else".to_string(),
                    rail: Rail::Ark,
                    amount_sats: 5000,
                    vtxo_id: Some("vtxo_x".to_string()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: None,
                }],
                vtxos: vec![],
            }),
            db,
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );

        assert_eq!(watcher.tick().await.unwrap(), 0, "credits nothing");
        watcher.tick().await.unwrap();
        let sql = "SELECT COUNT(*) FROM unmatched_payments
                   WHERE invoice_id IS NULL AND reason = 'unknown_address'";
        assert_eq!(count(&db2, sql).await, 1, "written down once, under Alerts");
    }

    #[tokio::test]
    async fn tick_is_idempotent_for_repeated_polls() {
        let payment = WalletPayment {
            address: "ark1qinv_1".to_string(),
            rail: Rail::Ark,
            amount_sats: 1000,
            vtxo_id: Some("vtxo_1".to_string()),
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        };
        let (db, _) = setup(vec![]).await;

        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![payment.clone()],
                vtxos: vec![],
            }),
            db,
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );

        assert_eq!(watcher.tick().await.unwrap(), 1);
        assert_eq!(watcher.tick().await.unwrap(), 0);
    }

    fn quiet_watcher(db: Db, payments: Vec<WalletPayment>) -> PollingWatcher {
        PollingWatcher::new(
            Arc::new(FakeWallet {
                payments,
                vtxos: vec![],
            }),
            db,
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        )
    }

    fn remembered(w: &PollingWatcher) -> usize {
        w.handled.lock().unwrap().len()
    }

    #[tokio::test]
    async fn an_entry_the_database_holds_is_remembered_and_then_skipped() {
        let (db, _) = setup(vec![]).await;
        let payment = WalletPayment {
            address: "ark1qinv_1".to_string(),
            rail: Rail::Ark,
            amount_sats: 1000,
            vtxo_id: Some("vtxo_1".to_string()),
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        };
        let watcher = quiet_watcher(db.clone(), vec![payment]);
        assert_eq!(remembered(&watcher), 0);
        assert_eq!(watcher.tick().await.unwrap(), 1);
        assert_eq!(remembered(&watcher), 1, "recorded, so remembered");
        assert_eq!(watcher.tick().await.unwrap(), 0);
        assert_eq!(remembered(&watcher), 1);
    }

    #[tokio::test]
    async fn an_entry_the_database_does_not_hold_is_never_remembered() {
        let (db, _) = setup(vec![]).await;
        // Money at an address of no payment request with no VTXO id or txid:
        // it cannot be written down safely (it would repeat), so it is not.
        let stranger = WalletPayment {
            address: "ark1qsomeone_else".to_string(),
            rail: Rail::Ark,
            amount_sats: 5000,
            vtxo_id: None,
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        };
        let watcher = quiet_watcher(db, vec![stranger]);
        for _ in 0..3 {
            assert_eq!(watcher.tick().await.unwrap(), 0);
        }
        assert_eq!(
            remembered(&watcher),
            0,
            "entries not in the database are looked at every time"
        );
    }

    #[tokio::test]
    async fn money_from_elsewhere_is_written_down_and_then_remembered() {
        let (db, _) = setup(vec![]).await;
        let stranger = WalletPayment {
            address: "ark1qsomeone_else".to_string(),
            rail: Rail::Ark,
            amount_sats: 5000,
            vtxo_id: Some("vtxo_x".to_string()),
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        };
        let watcher = quiet_watcher(db.clone(), vec![stranger]);
        for _ in 0..3 {
            assert_eq!(watcher.tick().await.unwrap(), 0, "never credited");
        }
        assert_eq!(
            remembered(&watcher),
            1,
            "held in the database, so skipped next time"
        );
        let sql = "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'unknown_address'";
        assert_eq!(count(&db, sql).await, 1);
    }

    #[tokio::test]
    async fn the_remembered_set_is_emptied_for_a_full_pass_after_an_hour() {
        let (db, _) = setup(vec![]).await;
        let payment = WalletPayment {
            address: "ark1qinv_1".to_string(),
            rail: Rail::Ark,
            amount_sats: 1000,
            vtxo_id: Some("vtxo_1".to_string()),
            txid: None,
            detected_at: now_unix(),
            confirmed_at: None,
        };
        let watcher = quiet_watcher(db, vec![payment]);
        watcher.tick().await.unwrap();
        assert_eq!(remembered(&watcher), 1);
        // Pretend the last full pass was long ago: the next tick forgets,
        // reads everything again (a harmless no-op) and remembers it afresh.
        watcher.handled.lock().unwrap().last_full_pass = 1;
        assert_eq!(watcher.tick().await.unwrap(), 0);
        assert_eq!(remembered(&watcher), 1);
        assert!(watcher.handled.lock().unwrap().last_full_pass > 1_000_000);
    }

    #[tokio::test]
    async fn tick_persists_the_history_cursor() {
        let (db, _) = setup(vec![]).await;
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![WalletPayment {
                    address: "ark1qinv_1".to_string(),
                    rail: Rail::Ark,
                    amount_sats: 1000,
                    vtxo_id: Some("vtxo_1".to_string()),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: None,
                }],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        watcher.tick().await.unwrap();

        let saved = db
            .call(|conn| crate::db::get_setting(conn, HISTORY_CURSOR_KEY))
            .await
            .unwrap()
            .expect("cursor persisted");
        assert_eq!(
            saved.parse::<i64>().unwrap(),
            *watcher.cursor.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn tick_builds_and_prunes_the_vtxo_expiry_queue() {
        let (db, _) = setup(vec![]).await;
        let now = now_unix();
        let v1 = WalletVtxo {
            id: "v1".into(),
            amount_sats: 50_000,
            expires_at: now + 28 * 86_400,
            likely_lightning: false,
        };
        let v2 = WalletVtxo {
            id: "v2".into(),
            amount_sats: 2_100,
            expires_at: now + 2 * 86_400,
            likely_lightning: true,
        };

        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![],
                vtxos: vec![v1.clone(), v2.clone()],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        watcher.tick().await.unwrap();

        let rows: Vec<(String, i64, i64, String)> = db
            .call(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, renew_by, likely_lightning, status FROM vtxo_expiry ORDER BY id",
                )?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);

        // The Lightning-received VTXO (1-3 day lifetime) is flagged and its
        // renew_by is already past: urgent.
        let (id, renew_by, likely_ln, status) = rows.last().unwrap().clone();
        assert_eq!(id, "v2");
        assert_eq!(likely_ln, 1);
        assert_eq!(status, "live");
        assert!(renew_by < now);
        // The 28-day VTXO renews three weeks out.
        assert!(rows[0].1 > now);

        // A VTXO the wallet no longer reports leaves the live queue.
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![],
                vtxos: vec![v2],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );
        watcher.tick().await.unwrap();
        let v1_status: String = db
            .call(|conn| {
                Ok(
                    conn.query_row("SELECT status FROM vtxo_expiry WHERE id = 'v1'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(v1_status, "gone");
    }

    #[test]
    fn idle_watcher_stretches_safety_net_only_when_notifications_are_healthy_and_idle() {
        let base = Duration::from_secs(10);
        // Only stretches 3x when notifications are healthy, no invoice is open, and last tick succeeded.
        assert_eq!(
            next_poll_wait(base, true, false, true),
            Duration::from_secs(30)
        );
        // Any open invoice, unhealthy notifications, or failed tick keeps the base interval.
        assert_eq!(next_poll_wait(base, true, true, true), base);
        assert_eq!(next_poll_wait(base, false, false, true), base);
        assert_eq!(next_poll_wait(base, true, false, false), base);
        assert_eq!(next_poll_wait(base, false, true, true), base);
        assert_eq!(next_poll_wait(base, false, false, false), base);
        assert_eq!(next_poll_wait(base, true, true, false), base);
        assert_eq!(next_poll_wait(base, false, true, false), base);
    }

    #[tokio::test]
    async fn has_open_invoice_distinguishes_open_from_finished_invoices() {
        let db = Db::open(":memory:").unwrap();
        assert!(!db.call(|c| has_open_invoice(c)).await.unwrap());

        db.call(|conn| {
            let (store, _, _) = crate::store::create(conn, "Idle Shop", None)?;
            for (id, status) in [
                ("inv_paid", "paid"),
                ("inv_over", "overpaid"),
                ("inv_exp", "expired"),
                ("inv_can", "cancelled"),
            ] {
                conn.execute(
                    "INSERT INTO invoices (id, store_id, status, amount_sats, ark_address, onchain_address, expires_at, created_at)
                     VALUES (?1, ?2, ?3, 1000, 'tark1a', 'tb1a', 100, 100)",
                    rusqlite::params![id, store.id, status],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            !db.call(|c| has_open_invoice(c)).await.unwrap(),
            "terminal invoices do not count as open"
        );

        db.call(|conn| {
            let store_id: String =
                conn.query_row("SELECT id FROM stores LIMIT 1", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, ark_address, onchain_address, expires_at, created_at)
                 VALUES ('inv_under', ?1, 'underpaid', 1000, 'tark1u', 'tb1u', 100, 100)",
                rusqlite::params![store_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            db.call(|c| has_open_invoice(c)).await.unwrap(),
            "underpaid invoices keep the short poll interval"
        );

        db.call(|conn| {
            conn.execute(
                "UPDATE invoices SET status = 'pending' WHERE id = 'inv_under'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            db.call(|c| has_open_invoice(c)).await.unwrap(),
            "pending invoices keep the short poll interval"
        );
    }

    #[test]
    fn credited_amount_for_sats_enforces_odd_half_floor_and_positive_bounds() {
        // Odd invoice amount (101 sats): min_downside = 50 + 1 = 51.
        // With a generous quoted fee margin (60 sats), 51 credits 101 while 50 must not.
        assert_eq!(credited_amount_for_sats(51, true, 101, 60), 101);
        assert_eq!(credited_amount_for_sats(50, true, 101, 60), 50);

        // Non-positive received or invoice amounts never snap to invoice_amount_sats.
        assert_eq!(credited_amount_for_sats(0, true, 10, 5), 0);
        assert_eq!(credited_amount_for_sats(-5, true, 10, 5), -5);
        assert_eq!(credited_amount_for_sats(5, true, 0, 5), 5);
        assert_eq!(credited_amount_for_sats(5, false, 10, 5), 5);
    }

    #[tokio::test]
    async fn emit_invoice_event_uses_status_specific_timestamps_for_custom_webhooks() {
        let db = Db::open(":memory:").unwrap();
        let watcher = PollingWatcher::new(
            Arc::new(FakeWallet {
                payments: vec![],
                vtxos: vec![],
            }),
            db.clone(),
            Arc::new(WebhookEmitter::new(1)),
            Duration::from_secs(1),
            604_800,
        );

        let (store_id, paid_inv, exp_inv, under_inv) = db
            .call(|conn| {
                let (store, _, _) = crate::store::create(conn, "Hook Shop", None)?;
                let events: Vec<String> = vec![
                    "invoice.paid".into(),
                    "invoice.expired".into(),
                    "invoice.underpaid".into(),
                ];
                // Endpoint created at t=1500: AFTER created_at (1000), BEFORE paid_at/expires_at/detected_at (2000).
                crate::webhook_endpoints::create(
                    conn,
                    &store.id,
                    "After Create",
                    "https://hooks.example.com/ebp",
                    Some(&events),
                    false,
                    1_500,
                )?;
                for (id, status, paid_sats, paid_at, expires_at) in [
                    ("inv_ts_paid", "paid", 1_000, Some(2_000i64), 3_000i64),
                    ("inv_ts_exp", "expired", 0, None, 2_000i64),
                    ("inv_ts_under", "underpaid", 400, None, 3_000i64),
                ] {
                    conn.execute(
                        "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address, expires_at, created_at, paid_at)
                         VALUES (?1, ?2, ?3, 1000, ?4, ?5, 'tb1x', ?6, 1000, ?7)",
                        rusqlite::params![id, store.id, status, paid_sats, format!("tark1{id}"), expires_at, paid_at],
                    )?;
                }
                conn.execute(
                    "INSERT INTO payments (id, invoice_id, amount_sats, rail, detected_at)
                     VALUES ('pay_u1', 'inv_ts_under', 400, 'ark', 2000)",
                    [],
                )?;
                Ok((
                    store.id.clone(),
                    crate::invoice::get(conn, &store.id, "inv_ts_paid")?.unwrap(),
                    crate::invoice::get(conn, &store.id, "inv_ts_exp")?.unwrap(),
                    crate::invoice::get(conn, &store.id, "inv_ts_under")?.unwrap(),
                ))
            })
            .await
            .unwrap();

        watcher
            .emit_invoice_event(&store_id, &paid_inv, InvoiceStatus::Paid, false)
            .await;
        watcher
            .emit_invoice_event(&store_id, &exp_inv, InvoiceStatus::Expired, false)
            .await;
        watcher
            .emit_invoice_event(&store_id, &under_inv, InvoiceStatus::Underpaid, false)
            .await;

        let events: Vec<String> = db
            .call(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT event FROM webhook_deliveries WHERE endpoint_id IS NOT NULL ORDER BY event ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(
            events,
            vec![
                "invoice.expired".to_string(),
                "invoice.paid".to_string(),
                "invoice.underpaid".to_string(),
            ],
            "each event must evaluate custom-endpoint eligibility at its own status timestamp, not created_at"
        );
    }

    #[test]
    fn handled_cache_evicts_oldest_without_wiping_above_limit() {
        let mut cache = HandledCache::new(4);
        cache.last_full_pass = 1_000;
        for i in 0..6 {
            cache.insert(format!("k_{i}"));
        }
        assert_eq!(cache.len(), 4, "cache size stays strictly bounded at max");
        assert!(!cache.contains("k_0"), "oldest entry evicted first");
        assert!(!cache.contains("k_1"), "second-oldest entry evicted");
        for i in 2..6 {
            assert!(
                cache.contains(&format!("k_{i}")),
                "recent entry k_{i} retained"
            );
        }
        // Re-inserting an already-present key is a no-op and does not evict anything.
        cache.insert("k_3".to_string());
        assert_eq!(cache.len(), 4);
        assert!(cache.contains("k_2"));
        // Crossing the cap must never trigger full_pass_due before HANDLED_FULL_PASS_SECS.
        assert!(!full_pass_due(
            1_000 + HANDLED_FULL_PASS_SECS - 1,
            cache.last_full_pass
        ));
        assert!(full_pass_due(
            1_000 + HANDLED_FULL_PASS_SECS,
            cache.last_full_pass
        ));
    }

    #[tokio::test]
    async fn watcher_above_handled_max_does_not_clear_entire_cache_every_tick() {
        let (db, _) = setup(vec![]).await;
        let now = now_unix();
        // Record 5 payments (3 above a tiny test cap of 2) to verify incremental FIFO
        // retention keeps recent entries cached across ticks instead of wiping everything.
        let mut payments = Vec::new();
        for i in 0..5 {
            payments.push(WalletPayment {
                address: "ark1qsomeone_else".to_string(),
                rail: Rail::Ark,
                amount_sats: 1000 + i,
                vtxo_id: Some(format!("vtxo_cap_{i}")),
                txid: None,
                detected_at: now + i,
                confirmed_at: None,
            });
        }
        let watcher = quiet_watcher(db.clone(), payments);
        watcher.handled.lock().unwrap().max_entries = 3;

        watcher.tick().await.unwrap();
        assert_eq!(remembered(&watcher), 3, "bounded at max_entries=3");
        let pass_ts = watcher.handled.lock().unwrap().last_full_pass;
        assert!(pass_ts > 0);

        // Next tick immediately after must NOT trigger a full-pass wipe.
        watcher.tick().await.unwrap();
        assert_eq!(remembered(&watcher), 3);
        assert_eq!(watcher.handled.lock().unwrap().last_full_pass, pass_ts);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
            5,
            "every payment is recorded exactly once"
        );
    }

    #[tokio::test]
    async fn recorded_keys_batches_vtxo_and_txid_lookups_across_both_tables() {
        let (db, _) = setup(vec![]).await;
        let now = now_unix();
        db.call(move |conn| {
            conn.execute(
                "INSERT INTO payments (id, invoice_id, rail, amount_sats, vtxo_id, txid, detected_at)
                 VALUES ('pay_v', 'inv_1', 'ark', 500, 'vtxo_in_payments', NULL, ?1)",
                params![now],
            )?;
            conn.execute(
                "INSERT INTO unmatched_payments
                    (id, address, invoice_id, rail, amount_sats, vtxo_id, txid, reason, detected_at, created_at)
                 VALUES ('unm_t', 'bc1q', NULL, 'onchain', 700, NULL, 'txid_in_unmatched', 'unknown_address', ?1, ?1)",
                params![now],
            )?;
            Ok(())
        })
        .await
        .unwrap();

        let held = db
            .call(|conn| {
                recorded_keys(
                    conn,
                    &[
                        (
                            "k_vtxo".to_string(),
                            Some("vtxo_in_payments".to_string()),
                            None,
                        ),
                        (
                            "k_txid".to_string(),
                            None,
                            Some("txid_in_unmatched".to_string()),
                        ),
                        (
                            "k_missing".to_string(),
                            Some("vtxo_nope".to_string()),
                            Some("txid_nope".to_string()),
                        ),
                        ("k_empty".to_string(), None, None),
                    ],
                )
            })
            .await
            .unwrap();
        assert_eq!(held, vec!["k_vtxo".to_string(), "k_txid".to_string()]);
    }

    #[tokio::test]
    async fn gap_fill_recent_events_enqueues_only_missing_shop_and_custom_deliveries() {
        let db = Db::open(":memory:").unwrap();
        let now = now_unix();
        let store_id = db
            .call(move |conn| {
                let (store, _, _) =
                    store::create(conn, "Gap Shop", Some("https://shop.example/hook"))?;
                // Two finalized shop invoices: inv_done already has its delivery, inv_missing does not.
                for (id, status, paid_sats, paid_at) in [
                    ("inv_done", "paid", 1000i64, Some(now - 60)),
                    ("inv_missing", "paid", 2000i64, Some(now - 30)),
                ] {
                    conn.execute(
                        "INSERT INTO invoices
                            (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                             expires_at, created_at, paid_at, source)
                         VALUES (?1, ?2, ?3, ?4, ?4, ?5, '', ?6, ?7, ?8, 'shop')",
                        params![id, store.id, status, paid_sats, format!("ark1{id}"), now + 600, now - 120, paid_at],
                    )?;
                }
                crate::webhook_outbox::enqueue(
                    conn,
                    &store.id,
                    "inv_done",
                    "invoice.paid",
                    "inv_done:invoice.paid:1000",
                    &serde_json::json!({"event": "invoice.paid"}),
                )?;
                // Fast path (no custom endpoints): queues only inv_missing.
                gap_fill_recent_events(conn, 2 * 86_400, 200)?;
                let shop_keys: Vec<String> = {
                    let mut st = conn.prepare(
                        "SELECT idempotency_key FROM webhook_deliveries ORDER BY idempotency_key",
                    )?;
                    let out = st
                        .query_map([], |r| r.get(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    out
                };
                assert_eq!(
                    shop_keys,
                    vec![
                        "inv_done:invoice.paid:1000".to_string(),
                        "inv_missing:invoice.paid:2000".to_string(),
                    ]
                );

                // General path (with a custom endpoint subscribed to invoice.paid + pay_link.paid):
                let events: Vec<String> = vec!["invoice.paid".into(), "pay_link.paid".into()];
                let (ep, _) = crate::webhook_endpoints::create(
                    conn,
                    &store.id,
                    "Custom",
                    "https://hooks.example.com/ebp",
                    Some(&events),
                    false,
                    now - 100,
                )?;
                conn.execute(
                    "INSERT INTO invoices
                        (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                         expires_at, created_at, paid_at, source, note)
                     VALUES ('inv_pl', ?1, 'paid', 3000, 3000, 'ark1pl', '', ?2, ?3, ?4, 'pay_link', 'hi')",
                    params![store.id, now + 600, now - 50, now - 10],
                )?;
                gap_fill_recent_events(conn, 2 * 86_400, 200)?;
                // Second pass must be a complete no-op.
                gap_fill_recent_events(conn, 2 * 86_400, 200)?;

                let custom_keys: Vec<String> = {
                    let mut st = conn.prepare(
                        "SELECT idempotency_key FROM webhook_deliveries
                         WHERE endpoint_id = ?1 ORDER BY idempotency_key",
                    )?;
                    let out = st
                        .query_map(params![ep.id], |r| r.get(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    out
                };
                assert_eq!(
                    custom_keys,
                    vec![
                        format!("inv_done:invoice.paid:1000:{}", ep.id),
                        format!("inv_missing:invoice.paid:2000:{}", ep.id),
                        format!("inv_pl:pay_link.paid:3000:{}", ep.id),
                    ]
                );
                // Pay Page invoice must never get a shop webhook delivery.
                let pl_shop: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM webhook_deliveries WHERE invoice_id = 'inv_pl' AND endpoint_id IS NULL",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(pl_shop, 0);

                // Verify additive pay_link.oversold field (false by default, true when sold_count > stock_limit).
                let pl_body_raw: String = conn.query_row(
                    "SELECT payload_json FROM webhook_deliveries WHERE invoice_id = 'inv_pl' AND endpoint_id = ?1",
                    params![ep.id],
                    |r| r.get(0),
                )?;
                let pl_body: serde_json::Value = serde_json::from_str(&pl_body_raw).unwrap();
                assert_eq!(pl_body["pay_link"]["oversold"], false);
                assert!(pl_body["pay_link"]["contact"].is_null());

                let oversold_link = crate::pay_links::create(
                    conn,
                    &store.id,
                    crate::pay_links::CreatePayLink {
                        slug: "oversold-cap".into(),
                        title: "Oversold Cap".into(),
                        currency: "SATS".into(),
                        fixed_amount: Some("3000".into()),
                        allow_custom: false,
                        stock_limit: Some(1),
                        require_contact: true,
                        ..Default::default()
                    },
                    now - 100,
                )?;
                let meta_over = format!(
                    r#"{{"pay_link_id":"{}","pay_link_slug":"oversold-cap","pay_link_title":"Oversold Cap","pay_link_qty":2}}"#,
                    oversold_link.id
                );
                assert!(crate::pay_links::record_paid_sale(
                    conn,
                    &store.id,
                    &meta_over,
                    now - 20
                )?);
                conn.execute(
                    "INSERT INTO invoices
                        (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                         expires_at, created_at, paid_at, source, metadata_json)
                     VALUES ('inv_pl_over', ?1, 'paid', 6000, 6000, 'ark1pl_over', '', ?2, ?3, ?4, 'pay_link', ?5)",
                    params![store.id, now + 600, now - 40, now - 5, meta_over],
                )?;
                crate::pay_links::store_invoice_contact(
                    conn,
                    &store.id,
                    "inv_pl_over",
                    &crate::pay_links::BuyerContact {
                        email: Some("buyer@example.com".into()),
                        handle: Some("@buyer_btc".into()),
                    },
                    now - 40,
                )?;
                gap_fill_recent_events(conn, 2 * 86_400, 200)?;
                let over_body_raw: String = conn.query_row(
                    "SELECT payload_json FROM webhook_deliveries WHERE invoice_id = 'inv_pl_over' AND endpoint_id = ?1",
                    params![ep.id],
                    |r| r.get(0),
                )?;
                assert!(
                    !over_body_raw.contains("buyer@example.com")
                        && !over_body_raw.contains("@buyer_btc"),
                    "webhook_deliveries.payload_json must never store plaintext buyer contact"
                );
                let mut over_body: serde_json::Value = serde_json::from_str(&over_body_raw).unwrap();
                assert_eq!(over_body["pay_link"]["oversold"], true);
                assert_eq!(over_body["pay_link"]["quantity"], 2);
                assert!(over_body["pay_link"]["contact"].is_null());

                // At delivery time, webhook_outbox dynamically hydrates encrypted contact.
                crate::webhook_outbox::hydrate_pay_link_contact(
                    conn,
                    &store.id,
                    "inv_pl_over",
                    "pay_link.paid",
                    &mut over_body,
                );
                assert_eq!(over_body["pay_link"]["contact"]["email"], "buyer@example.com");
                assert_eq!(over_body["pay_link"]["contact"]["handle"], "@buyer_btc");

                // Once cleared, hydration overwrites contact back to null (preventing resend leaks).
                assert!(crate::pay_links::clear_invoice_contact(conn, &store.id, "inv_pl_over")?);
                crate::webhook_outbox::hydrate_pay_link_contact(
                    conn,
                    &store.id,
                    "inv_pl_over",
                    "pay_link.paid",
                    &mut over_body,
                );
                assert!(over_body["pay_link"]["contact"].is_null());
                Ok(store.id)
            })
            .await
            .unwrap();
        assert!(!store_id.is_empty());
    }

    #[tokio::test]
    async fn upsert_vtxo_expiry_is_idempotent_and_skips_rewriting_unchanged_rows() {
        let db = Db::open(":memory:").unwrap();
        let now = now_unix();
        let v1 = WalletVtxo {
            id: "v_batch_1".into(),
            amount_sats: 10_000,
            expires_at: now + 20 * 86_400,
            likely_lightning: false,
        };
        let v2 = WalletVtxo {
            id: "v_batch_2".into(),
            amount_sats: 2_500,
            expires_at: 0, // unknown expiry -> urgent
            likely_lightning: true,
        };

        db.call(move |conn| {
            upsert_vtxo_expiry(conn, &[v1.clone(), v2.clone()], 604_800)?;
            // Stamp an older updated_at on both rows so we can prove an unchanged
            // re-sync does not rewrite them at all.
            conn.execute("UPDATE vtxo_expiry SET updated_at = 12345", [])?;

            let changes_before: i64 = conn.query_row("SELECT total_changes()", [], |r| r.get(0))?;
            upsert_vtxo_expiry(conn, &[v1.clone(), v2.clone()], 604_800)?;
            let changes_after: i64 = conn.query_row("SELECT total_changes()", [], |r| r.get(0))?;
            assert_eq!(
                changes_after, changes_before,
                "unchanged VTXOs must trigger zero SQLite row writes"
            );
            let ts: i64 =
                conn.query_row("SELECT MAX(updated_at) FROM vtxo_expiry", [], |r| r.get(0))?;
            assert_eq!(ts, 12345);

            // Removing v2 marks only v2 gone; v1 stays untouched.
            upsert_vtxo_expiry(conn, std::slice::from_ref(&v1), 604_800)?;
            let (s1, u1): (String, i64) = conn.query_row(
                "SELECT status, updated_at FROM vtxo_expiry WHERE id = 'v_batch_1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let (s2, u2): (String, i64) = conn.query_row(
                "SELECT status, updated_at FROM vtxo_expiry WHERE id = 'v_batch_2'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!((s1.as_str(), u1), ("live", 12345));
            assert_eq!(s2, "gone");
            assert!(u2 > 12345);

            // Re-appearing v2 is revived back to live.
            upsert_vtxo_expiry(conn, &[v1, v2], 604_800)?;
            let s2_revived: String = conn.query_row(
                "SELECT status FROM vtxo_expiry WHERE id = 'v_batch_2'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(s2_revived, "live");
            Ok(())
        })
        .await
        .unwrap();
    }
}
