//! Machine-checked bounded database-model proofs for coin attribution, Lightning
//! fee-margin crediting, and sat conservation (v0.5 roadmap item: "prove that a
//! coin is counted once and only to its own invoice").
//!
//! Run by the Kani model checker (`.github/workflows/kani.yml`):
//!
//!     kani tests/proofs/kani_ledger_model.rs
//!
//! Also exercised in normal `cargo test` via `tests/ledger_model_proofs.rs`
//! (which also asserts that model constants stay equal to `src/invoice.rs`).
//!
//! Scope & boundaries (stated explicitly):
//! - Bounded fixed-size model (`MAX_INVOICES = 2`, `MAX_LEDGER_ROWS = 6`, up to
//!   3-coin symbolic sequences, single address key per invoice) using
//!   `src/credit_rule.rs` directly so Kani verifies every symbolic path without
//!   unbounded heap loops.
//! - Models `invoices` (`ark_address_in_use`, positive due amounts, status
//!   transitions, expiry, cancellation, 15-minute `MIN(detected_at)` top-up
//!   window, and `lightning_fee_estimate_sat`), `payments` (`amount_sats`
//!   credited + `received_sats` actual), and `unmatched_payments` (with the
//!   cross-table `already_credited` guard and explicit `TableFull` refusal on
//!   capacity overflow instead of silent drops).
//! - Mirrors `watcher::credited_amount` (Lightning fee-margin snapping),
//!   on-chain rail rejection, late-payment grace (`LATE_PAYMENT_GRACE_SECS`),
//!   and 3-hour late full-payment revival (`LATE_FULL_PAYMENT_SECS`).
//! - Full SQLite partial-UNIQUE schema (`UNIQUE(invoice_id, txid)` on `payments`
//!   and global guards on `vtxo_id` / `unmatched_payments`), multi-address lookup
//!   (`ln_invoice_history.bolt11`, legacy `onchain_address`), and live watcher
//!   integration are verified separately by Rust integration, property
//!   (`src/money_properties.rs`), and whole-server simulator
//!   (`src/watcher/simulation.rs`) tests.

#[path = "../../src/credit_rule.rs"]
mod credit_rule;

use credit_rule::{
    admit, apply, late_full_payment_ok, Admit, Applied, Status, LATE_FULL_PAYMENT_SECS,
};

/// Matches `invoice::TOPUP_WINDOW_SECS` (15 minutes; pinned by `tests/ledger_model_proofs.rs`).
pub const TOPUP_WINDOW_SECS: i64 = 15 * 60;
/// Matches `invoice::LATE_PAYMENT_GRACE_SECS` (120 seconds; pinned by `tests/ledger_model_proofs.rs`).
pub const LATE_PAYMENT_GRACE_SECS: i64 = 120;
/// Matches `invoice::MAX_INVOICE_SATS` (21M BTC in sats).
pub const MAX_INVOICE_SATS: i64 = 2_100_000_000_000_000;

/// Fixed small table bounds for exhaustive symbolic verification in Kani.
pub const MAX_INVOICES: usize = 2;
pub const MAX_LEDGER_ROWS: usize = 6;

/// Mirrors `watcher::credited_amount`: a Lightning payment within the quoted
/// receive fee plus `max(invoice_amount / 100, 10)` sats pays the invoice
/// exactly; anything further off (and all non-Lightning payments) counts the
/// exact received amount.
pub fn credited_amount(
    coin_amount: i64,
    coin_lightning: bool,
    invoice_amount: i64,
    quoted_fee: i64,
) -> i64 {
    if !coin_lightning || coin_amount <= 0 || invoice_amount <= 0 {
        return coin_amount;
    }
    let fee = if quoted_fee > 0 { quoted_fee } else { 0 };
    let pct = invoice_amount / 100;
    let margin = fee.saturating_add(if pct > 10 { pct } else { 10 });
    let min_downside = (invoice_amount / 2) + (invoice_amount % 2);
    if coin_amount >= min_downside && coin_amount.abs_diff(invoice_amount) <= (margin as u64) {
        invoice_amount
    } else {
        coin_amount
    }
}

/// Non-zero means present (`Some(...)`); `0` represents `None` / blank after `clean_dedupe_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoinKey {
    pub vtxo_id: u8,
    pub txid: u8,
}

impl CoinKey {
    pub fn has_id(self) -> bool {
        self.vtxo_id != 0 || self.txid != 0
    }

    /// Models coin identity collision across `payments` and `unmatched_payments`
    /// (on Ark/Lightning every coin carries a distinct `vtxo_id` or payment hash
    /// `txid`; note that SQLite's `payments` table scopes `txid` to
    /// `UNIQUE(invoice_id, txid)` for legacy multi-output compatibility while
    /// `vtxo_id` and `unmatched_payments` are globally unique).
    pub fn collides_with(self, other: Self) -> bool {
        (self.vtxo_id != 0 && self.vtxo_id == other.vtxo_id)
            || (self.txid != 0 && self.txid == other.txid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvoiceRow {
    pub id: u8,
    pub address: u8,
    pub amount_sats: i64,
    pub paid_sats: i64,
    pub status: Status,
    pub expires_at: i64,
    pub first_paid_at: Option<i64>,
    pub lightning_fee_estimate_sat: i64,
}

impl InvoiceRow {
    pub fn pending(id: u8, address: u8, amount_sats: i64, expires_at: i64) -> Self {
        Self::pending_with_ln_fee(id, address, amount_sats, expires_at, 0)
    }

    pub fn pending_with_ln_fee(
        id: u8,
        address: u8,
        amount_sats: i64,
        expires_at: i64,
        lightning_fee_estimate_sat: i64,
    ) -> Self {
        Self {
            id,
            address,
            amount_sats,
            paid_sats: 0,
            status: Status::Pending,
            expires_at,
            first_paid_at: None,
            lightning_fee_estimate_sat,
        }
    }

    pub fn topup_window_closed(&self, detected_at: i64) -> bool {
        match self.first_paid_at {
            Some(first) => detected_at > first.saturating_add(TOPUP_WINDOW_SECS),
            None => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaymentRow {
    pub invoice_id: u8,
    pub address: u8,
    /// Credited amount counted toward `invoices.paid_sats` (`payments.amount_sats`).
    pub amount_sats: i64,
    /// Actual wallet sats received (`payments.received_sats`), which may differ
    /// from `amount_sats` by at most the Lightning fee margin.
    pub received_sats: i64,
    pub key: CoinKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnmatchedRow {
    pub invoice_id: Option<u8>,
    pub address: u8,
    pub amount_sats: i64,
    pub key: CoinKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncomingCoin {
    pub address: u8,
    pub amount_sats: i64,
    pub onchain: bool,
    pub lightning: bool,
    pub key: CoinKey,
    pub detected_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleOutcome {
    /// Refused because coin had no dedupe id or non-positive amount.
    IgnoredInvalid,
    /// Coin was already present in `payments` (idempotent replay).
    DuplicatePayment,
    /// Coin was credited to `invoice_id`.
    Credited { invoice_id: u8 },
    /// Coin could not be credited and was recorded in `unmatched_payments`.
    ParkedUnmatched,
    /// Coin was already present in `unmatched_payments` (or already in `payments`).
    DuplicateUnmatched,
    /// Model table reached `MAX_LEDGER_ROWS`; refused without mutating state.
    TableFull,
}

/// Bounded in-memory model of EBP's payment ledger tables (`invoices`, `payments`,
/// `unmatched_payments`). Uses fixed arrays (no heap allocation) so Kani verifies
/// every path symbolically without unwinding loops over dynamic `Vec`s.
#[derive(Debug, Clone, Copy)]
pub struct LedgerModel {
    pub invoices: [Option<InvoiceRow>; MAX_INVOICES],
    pub payments: [Option<PaymentRow>; MAX_LEDGER_ROWS],
    pub payments_len: usize,
    pub unmatched: [Option<UnmatchedRow>; MAX_LEDGER_ROWS],
    pub unmatched_len: usize,
}

impl Default for LedgerModel {
    fn default() -> Self {
        Self::new()
    }
}

impl LedgerModel {
    pub fn new() -> Self {
        Self {
            invoices: [None; MAX_INVOICES],
            payments: [None; MAX_LEDGER_ROWS],
            payments_len: 0,
            unmatched: [None; MAX_LEDGER_ROWS],
            unmatched_len: 0,
        }
    }

    /// Mirrors `invoice::insert` + `invoice::ark_address_in_use`:
    /// refuses zero/negative/oversized amounts and refuses reusing an address held
    /// by any open (`Pending | Underpaid`) invoice.
    pub fn insert_invoice(&mut self, inv: InvoiceRow) -> bool {
        if inv.amount_sats <= 0 || inv.amount_sats > MAX_INVOICE_SATS {
            return false;
        }
        let mut i = 0;
        while i < MAX_INVOICES {
            if let Some(existing) = self.invoices[i] {
                if existing.id == inv.id {
                    return false;
                }
                if existing.address == inv.address && existing.status.is_open() {
                    return false;
                }
            }
            i += 1;
        }
        let mut slot = 0;
        while slot < MAX_INVOICES {
            if self.invoices[slot].is_none() {
                self.invoices[slot] = Some(inv);
                return true;
            }
            slot += 1;
        }
        false
    }

    /// Mirrors `invoice::expire_due`: flips open invoices whose deadline passed to `Expired`.
    pub fn expire_due(&mut self, now: i64) {
        let mut i = 0;
        while i < MAX_INVOICES {
            if let Some(ref mut inv) = self.invoices[i] {
                if inv.status.is_open() && inv.expires_at <= now {
                    inv.status = Status::Expired;
                }
            }
            i += 1;
        }
    }

    /// Mirrors `invoice::cancel`: cancels a `Pending` invoice (never `Underpaid`/`Paid`/`Overpaid`).
    pub fn cancel_invoice(&mut self, id: u8) -> bool {
        let mut i = 0;
        while i < MAX_INVOICES {
            if let Some(ref mut inv) = self.invoices[i] {
                if inv.id == id && inv.status == Status::Pending {
                    inv.status = Status::Cancelled;
                    return true;
                }
            }
            i += 1;
        }
        false
    }

    /// Global check across `payments` (`src/invoice.rs:608-611` cross-table guard
    /// used by `record_unmatched` so an already-credited coin is never also parked).
    pub fn already_in_payments(&self, key: CoinKey) -> bool {
        let mut i = 0;
        while i < self.payments_len {
            if let Some(row) = self.payments[i] {
                if row.key.collides_with(key) {
                    return true;
                }
            }
            i += 1;
        }
        false
    }

    /// Per-table dedupe check matching SQLite `payments` partial UNIQUE indexes:
    /// `vtxo_id` is globally unique, while `txid` is unique per `(invoice_id, txid)`
    /// (`migrations/0002_payments_txid_guard.sql`) so multi-output transactions
    /// can credit multiple invoices.
    pub fn already_in_payments_for_invoice(&self, invoice_id: u8, key: CoinKey) -> bool {
        let mut i = 0;
        while i < self.payments_len {
            if let Some(row) = self.payments[i] {
                if (key.vtxo_id != 0 && row.key.vtxo_id == key.vtxo_id)
                    || (key.txid != 0 && row.invoice_id == invoice_id && row.key.txid == key.txid)
                {
                    return true;
                }
            }
            i += 1;
        }
        false
    }

    pub fn already_in_unmatched(&self, key: CoinKey) -> bool {
        let mut i = 0;
        while i < self.unmatched_len {
            if let Some(row) = self.unmatched[i] {
                if row.key.collides_with(key) {
                    return true;
                }
            }
            i += 1;
        }
        false
    }

    /// Mirrors `invoice::find_creditable_by_address`:
    /// open (`Pending | Underpaid`) wins over `Expired` within `LATE_FULL_PAYMENT_SECS`.
    fn find_creditable_index(&self, address: u8, detected_at: i64) -> Option<usize> {
        let mut expired_match = None;
        let mut i = 0;
        while i < MAX_INVOICES {
            if let Some(inv) = self.invoices[i] {
                if inv.address == address {
                    if inv.status.is_open() {
                        return Some(i);
                    }
                    if inv.status == Status::Expired
                        && detected_at <= inv.expires_at.saturating_add(LATE_FULL_PAYMENT_SECS)
                    {
                        expired_match = Some(i);
                    }
                }
            }
            i += 1;
        }
        expired_match
    }

    fn find_any_invoice_id_by_address(&self, address: u8) -> Option<u8> {
        let mut i = 0;
        while i < MAX_INVOICES {
            if let Some(inv) = self.invoices[i] {
                if inv.address == address {
                    return Some(inv.id);
                }
            }
            i += 1;
        }
        None
    }

    /// Mirrors `invoice::record_unmatched`: refuses idless or negative-sat
    /// events, while allowing keyed 0-sat entries to park under Alerts.
    fn record_unmatched(&mut self, coin: IncomingCoin) -> HandleOutcome {
        if !coin.key.has_id() || coin.amount_sats < 0 {
            return HandleOutcome::IgnoredInvalid;
        }
        // Cross-table guard (`src/invoice.rs`): a coin already credited in `payments`
        // must NEVER also be recorded in `unmatched_payments` on a history replay.
        if self.already_in_payments(coin.key) {
            return HandleOutcome::DuplicateUnmatched;
        }
        if self.already_in_unmatched(coin.key) {
            return HandleOutcome::DuplicateUnmatched;
        }
        if self.unmatched_len >= MAX_LEDGER_ROWS {
            return HandleOutcome::TableFull;
        }
        let invoice_id = self.find_any_invoice_id_by_address(coin.address);
        self.unmatched[self.unmatched_len] = Some(UnmatchedRow {
            invoice_id,
            address: coin.address,
            amount_sats: coin.amount_sats,
            key: coin.key,
        });
        self.unmatched_len += 1;
        HandleOutcome::ParkedUnmatched
    }

    /// Mirrors `watcher::PollingWatcher::handle_payment` + `invoice::record_payment`
    /// + `invoice::record_unmatched`.
    pub fn handle_payment(&mut self, coin: IncomingCoin) -> HandleOutcome {
        if !coin.key.has_id() || coin.amount_sats < 0 {
            return HandleOutcome::IgnoredInvalid;
        }
        // Keyed 0-sat events are refused by `record_payment` and parked by the
        // watcher under Alerts (`could_not_be_recorded`) so nothing is skipped.
        if coin.amount_sats == 0 {
            return self.record_unmatched(coin);
        }
        // EBP takes no on-chain payments: always parked in unmatched_payments.
        if coin.onchain {
            return self.record_unmatched(coin);
        }

        let Some(idx) = self.find_creditable_index(coin.address, coin.detected_at) else {
            return self.record_unmatched(coin);
        };
        let inv = self.invoices[idx].expect("index returned from find_creditable_index");
        let credit_sats = credited_amount(
            coin.amount_sats,
            coin.lightning,
            inv.amount_sats,
            inv.lightning_fee_estimate_sat,
        );

        // R6 late-payment check (`src/watcher.rs`): past deadline + grace requires
        // `late_full_payment_ok` even if `expire_due` has not run yet.
        if coin.detected_at > inv.expires_at.saturating_add(LATE_PAYMENT_GRACE_SECS)
            && !late_full_payment_ok(
                inv.expires_at,
                inv.paid_sats,
                inv.amount_sats,
                coin.onchain,
                credit_sats,
                coin.detected_at,
            )
        {
            return self.record_unmatched(coin);
        }

        // Top-up window check (`src/watcher.rs`): once first partial payment arrived,
        // no further payment may credit after `TOPUP_WINDOW_SECS`.
        if inv.topup_window_closed(coin.detected_at) {
            return self.record_unmatched(coin);
        }

        // Core credit admission rule (`src/credit_rule.rs`).
        if admit(
            inv.status,
            inv.amount_sats,
            inv.paid_sats,
            inv.expires_at,
            coin.onchain,
            credit_sats,
            coin.detected_at,
        ) == Admit::No
        {
            return self.record_unmatched(coin);
        }

        // Cross-table guard (`src/invoice.rs`): a coin already recorded in
        // `unmatched_payments` (e.g., an on-chain or late top-up) must NEVER
        // also be credited to an invoice on a later tick.
        if self.already_in_unmatched(coin.key) {
            return HandleOutcome::DuplicateUnmatched;
        }

        // Dedupe check (`payments` partial UNIQUE indexes: global `vtxo_id`,
        // per-invoice `(invoice_id, txid)`).
        if self.already_in_payments_for_invoice(inv.id, coin.key) {
            return HandleOutcome::DuplicatePayment;
        }

        // Apply arithmetic & status transition (`src/credit_rule.rs`).
        match apply(inv.status, inv.paid_sats, inv.amount_sats, credit_sats) {
            Applied::Done { paid_total, next } => {
                if self.payments_len >= MAX_LEDGER_ROWS {
                    return HandleOutcome::TableFull;
                }
                self.payments[self.payments_len] = Some(PaymentRow {
                    invoice_id: inv.id,
                    address: coin.address,
                    amount_sats: credit_sats,
                    received_sats: coin.amount_sats,
                    key: coin.key,
                });
                self.payments_len += 1;
                let updated = self.invoices[idx].as_mut().expect("invoice exists");
                updated.paid_sats = paid_total;
                updated.status = next;
                updated.first_paid_at = Some(match updated.first_paid_at {
                    Some(prev) => prev.min(coin.detected_at),
                    None => coin.detected_at,
                });
                HandleOutcome::Credited { invoice_id: inv.id }
            }
            Applied::Overflow | Applied::Illegal(_) => self.record_unmatched(coin),
        }
    }

    pub fn total_invoice_paid_sats(&self) -> i128 {
        let mut sum: i128 = 0;
        let mut i = 0;
        while i < MAX_INVOICES {
            if let Some(inv) = self.invoices[i] {
                sum += inv.paid_sats as i128;
            }
            i += 1;
        }
        sum
    }

    pub fn total_payments_table_sats(&self) -> i128 {
        let mut sum: i128 = 0;
        let mut i = 0;
        while i < self.payments_len {
            if let Some(row) = self.payments[i] {
                sum += row.amount_sats as i128;
            }
            i += 1;
        }
        sum
    }

    pub fn total_payments_received_sats(&self) -> i128 {
        let mut sum: i128 = 0;
        let mut i = 0;
        while i < self.payments_len {
            if let Some(row) = self.payments[i] {
                sum += row.received_sats as i128;
            }
            i += 1;
        }
        sum
    }

    pub fn total_unmatched_sats(&self) -> i128 {
        let mut sum: i128 = 0;
        let mut i = 0;
        while i < self.unmatched_len {
            if let Some(row) = self.unmatched[i] {
                sum += row.amount_sats as i128;
            }
            i += 1;
        }
        sum
    }

    pub fn paid_sats_for(&self, id: u8) -> i64 {
        let mut i = 0;
        while i < MAX_INVOICES {
            if let Some(inv) = self.invoices[i] {
                if inv.id == id {
                    return inv.paid_sats;
                }
            }
            i += 1;
        }
        0
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn any_coin_key() -> CoinKey {
        CoinKey {
            vtxo_id: kani::any(),
            txid: kani::any(),
        }
    }

    fn any_valid_coin() -> IncomingCoin {
        let coin = IncomingCoin {
            address: kani::any(),
            amount_sats: kani::any(),
            onchain: kani::any(),
            lightning: kani::any(),
            key: any_coin_key(),
            detected_at: kani::any(),
        };
        kani::assume(coin.key.has_id());
        kani::assume(coin.amount_sats > 0 && coin.amount_sats <= MAX_INVOICE_SATS);
        kani::assume(!(coin.onchain && coin.lightning));
        coin
    }

    fn two_distinct_invoices() -> LedgerModel {
        let mut db = LedgerModel::new();
        let due_a: i64 = kani::any();
        let due_b: i64 = kani::any();
        let exp_a: i64 = kani::any();
        let exp_b: i64 = kani::any();
        let addr_a: u8 = kani::any();
        let addr_b: u8 = kani::any();
        let fee_a: i64 = kani::any();
        let fee_b: i64 = kani::any();
        kani::assume(due_a > 0 && due_a <= MAX_INVOICE_SATS);
        kani::assume(due_b > 0 && due_b <= MAX_INVOICE_SATS);
        kani::assume(addr_a != addr_b);
        kani::assume((0..=1_000_000).contains(&fee_a));
        kani::assume((0..=1_000_000).contains(&fee_b));
        assert!(db.insert_invoice(InvoiceRow::pending_with_ln_fee(
            1, addr_a, due_a, exp_a, fee_a
        )));
        assert!(db.insert_invoice(InvoiceRow::pending_with_ln_fee(
            2, addr_b, due_b, exp_b, fee_b
        )));
        db
    }

    /// Proof 1: Replaying the same coin (same `vtxo_id` globally, or same `txid`
    /// to the same address/invoice), even after invoice settlement, expiry, or
    /// cancellation, never counts it twice and never writes a duplicate row into
    /// `payments` or `unmatched_payments`.
    #[kani::proof]
    fn a_coin_is_never_counted_twice_across_payments_or_unmatched() {
        let mut db = two_distinct_invoices();
        let first = any_valid_coin();
        let _ = db.handle_payment(first);

        // Optional lifecycle step between ticks (expiry or cancel).
        let expire_now: i64 = kani::any();
        if kani::any::<bool>() {
            db.expire_due(expire_now);
        }
        if kani::any::<bool>() {
            let _ = db.cancel_invoice(1);
        }

        let paid_before = db.total_invoice_paid_sats();
        let pay_rows_before = db.payments_len;
        let unm_before = db.total_unmatched_sats();
        let unm_rows_before = db.unmatched_len;

        // Replay the same coin (sharing non-zero vtxo_id globally, or non-zero txid
        // on the same address/invoice), even with different timestamp or rail.
        let replay = any_valid_coin();
        kani::assume(replay.key.collides_with(first.key));
        kani::assume(
            replay.address == first.address
                || (replay.key.vtxo_id != 0 && replay.key.vtxo_id == first.key.vtxo_id),
        );
        let outcome = db.handle_payment(replay);

        assert!(matches!(
            outcome,
            HandleOutcome::DuplicatePayment | HandleOutcome::DuplicateUnmatched
        ));
        assert!(db.total_invoice_paid_sats() == paid_before);
        assert!(db.payments_len == pay_rows_before);
        assert!(db.total_unmatched_sats() == unm_before);
        assert!(db.unmatched_len == unm_rows_before);
    }

    /// Proof 2: A coin sent to any address never changes the `paid_sats` or status
    /// of an invoice that owns a different address.
    #[kani::proof]
    fn a_coin_only_ever_credits_the_invoice_owning_its_address() {
        let mut db = two_distinct_invoices();
        let addr_a = db.invoices[0].unwrap().address;
        let addr_b = db.invoices[1].unwrap().address;

        let coin = any_valid_coin();
        let before_a = db.invoices[0].unwrap();
        let before_b = db.invoices[1].unwrap();

        let outcome = db.handle_payment(coin);
        let after_a = db.invoices[0].unwrap();
        let after_b = db.invoices[1].unwrap();

        if coin.address != addr_a {
            assert!(after_a.paid_sats == before_a.paid_sats);
            assert!(after_a.status == before_a.status);
            assert!(outcome != HandleOutcome::Credited { invoice_id: 1 });
        }
        if coin.address != addr_b {
            assert!(after_b.paid_sats == before_b.paid_sats);
            assert!(after_b.status == before_b.status);
            assert!(outcome != HandleOutcome::Credited { invoice_id: 2 });
        }
        // Every recorded payment row matches its invoice's address.
        let mut i = 0;
        while i < db.payments_len {
            let p = db.payments[i].unwrap();
            let inv = if p.invoice_id == 1 { after_a } else { after_b };
            assert!(p.address == inv.address);
            i += 1;
        }
    }

    /// Proof 3: Exact sat conservation over arbitrary 3-coin sequences with interleaved
    /// expiry/cancellation: every valid unique coin lands either in `payments` (with its
    /// exact `received_sats` preserved) or in `unmatched_payments` — zero sats are dropped
    /// or invented, and `invoices.paid_sats` always equals the sum of credited `payments.amount_sats`.
    #[kani::proof]
    fn every_valid_coin_is_conserved_on_an_invoice_or_in_unmatched() {
        let mut db = two_distinct_invoices();

        let c1 = any_valid_coin();
        let c2 = any_valid_coin();
        let c3 = any_valid_coin();
        // Three distinct coins (no colliding dedupe keys).
        kani::assume(!c1.key.collides_with(c2.key));
        kani::assume(!c1.key.collides_with(c3.key));
        kani::assume(!c2.key.collides_with(c3.key));

        let _ = db.handle_payment(c1);
        if kani::any::<bool>() {
            db.expire_due(kani::any());
        }
        if kani::any::<bool>() {
            let _ = db.cancel_invoice(1);
        }

        let _ = db.handle_payment(c2);
        if kani::any::<bool>() {
            db.expire_due(kani::any());
        }
        if kani::any::<bool>() {
            let _ = db.cancel_invoice(2);
        }

        let _ = db.handle_payment(c3);

        let expected: i128 =
            c1.amount_sats as i128 + c2.amount_sats as i128 + c3.amount_sats as i128;
        assert!(db.total_payments_table_sats() == db.total_invoice_paid_sats());
        assert!(db.total_payments_received_sats() + db.total_unmatched_sats() == expected);
        // No coin ever appears in both tables.
        let mut p = 0;
        while p < db.payments_len {
            let pr = db.payments[p].unwrap();
            let mut u = 0;
            while u < db.unmatched_len {
                let ur = db.unmatched[u].unwrap();
                assert!(!pr.key.collides_with(ur.key));
                u += 1;
            }
            p += 1;
        }
    }

    /// Proof 4: Coins without a dedupe id (`vtxo_id == 0 && txid == 0`) or with
    /// negative amounts are always refused and never mutate any table; keyed
    /// 0-sat events never credit an invoice and park once under `unmatched_payments`.
    #[kani::proof]
    fn invalid_or_idless_coins_never_mutate_ledger() {
        let mut db = two_distinct_invoices();
        let coin = IncomingCoin {
            address: kani::any(),
            amount_sats: kani::any(),
            onchain: kani::any(),
            lightning: kani::any(),
            key: any_coin_key(),
            detected_at: kani::any(),
        };
        kani::assume(!coin.key.has_id() || coin.amount_sats <= 0);

        let outcome = db.handle_payment(coin);
        assert!(db.total_invoice_paid_sats() == 0);
        assert!(db.payments_len == 0);
        if !coin.key.has_id() || coin.amount_sats < 0 {
            assert!(outcome == HandleOutcome::IgnoredInvalid);
            assert!(db.unmatched_len == 0);
        } else {
            assert!(outcome == HandleOutcome::ParkedUnmatched);
            assert!(db.unmatched_len == 1);
            assert!(db.total_unmatched_sats() == 0);
        }
    }

    /// Proof 5: On-chain coins, coins arriving at a cancelled invoice, and late
    /// partial coins on an expired invoice never credit any invoice and always park
    /// once in `unmatched_payments`.
    #[kani::proof]
    fn onchain_cancelled_and_late_partial_coins_never_credit_and_park_once() {
        let mut db = two_distinct_invoices();
        let inv_a = db.invoices[0].unwrap();
        let inv_b = db.invoices[1].unwrap();

        // Case A: on-chain coin to invoice A's address.
        let mut onchain_coin = any_valid_coin();
        onchain_coin.onchain = true;
        onchain_coin.lightning = false;
        onchain_coin.address = inv_a.address;
        assert!(db.handle_payment(onchain_coin) == HandleOutcome::ParkedUnmatched);
        assert!(db.paid_sats_for(1) == 0);

        // Case B: cancel invoice A, then send an instant coin to it.
        assert!(db.cancel_invoice(1));
        let mut after_cancel = any_valid_coin();
        after_cancel.onchain = false;
        after_cancel.address = inv_a.address;
        kani::assume(!after_cancel.key.collides_with(onchain_coin.key));
        assert!(db.handle_payment(after_cancel) == HandleOutcome::ParkedUnmatched);
        assert!(db.paid_sats_for(1) == 0);

        // Case C: expire invoice B, then send an instant partial coin whose credited
        // amount is strictly less than due.
        db.expire_due(inv_b.expires_at);
        let mut late_partial = any_valid_coin();
        late_partial.onchain = false;
        late_partial.address = inv_b.address;
        let credit_b = credited_amount(
            late_partial.amount_sats,
            late_partial.lightning,
            inv_b.amount_sats,
            inv_b.lightning_fee_estimate_sat,
        );
        kani::assume(credit_b < inv_b.amount_sats);
        kani::assume(!late_partial.key.collides_with(onchain_coin.key));
        kani::assume(!late_partial.key.collides_with(after_cancel.key));
        assert!(db.handle_payment(late_partial) == HandleOutcome::ParkedUnmatched);
        assert!(db.paid_sats_for(2) == 0);
        assert!(db.unmatched_len == 3);
    }

    /// Proof 6: A full instant payment (including a Lightning payment within its
    /// fee margin) within 3 hours after expiry completes an expired invoice once,
    /// preserves exact `received_sats`, and parks any second distinct coin in
    /// `unmatched_payments` (never double-counting).
    #[kani::proof]
    fn late_full_instant_payment_completes_once_and_second_coin_parks() {
        let mut db = LedgerModel::new();
        let due: i64 = kani::any();
        let exp: i64 = kani::any();
        let ln_fee: i64 = kani::any();
        kani::assume(due > 0 && due <= MAX_INVOICE_SATS);
        kani::assume(exp <= i64::MAX - LATE_FULL_PAYMENT_SECS);
        kani::assume((0..=1_000_000).contains(&ln_fee));
        assert!(db.insert_invoice(InvoiceRow::pending_with_ln_fee(1, 7, due, exp, ln_fee)));
        db.expire_due(exp);

        let mut c1 = any_valid_coin();
        c1.address = 7;
        c1.onchain = false;
        let expected_credit = credited_amount(c1.amount_sats, c1.lightning, due, ln_fee);
        kani::assume(expected_credit >= due);
        kani::assume(c1.detected_at >= exp && c1.detected_at <= exp + LATE_FULL_PAYMENT_SECS);

        assert!(db.handle_payment(c1) == HandleOutcome::Credited { invoice_id: 1 });
        let settled = db.invoices[0].unwrap();
        assert!(matches!(settled.status, Status::Paid | Status::Overpaid));
        assert!(settled.paid_sats == expected_credit);
        assert!(db.total_payments_received_sats() == c1.amount_sats as i128);

        let mut c2 = any_valid_coin();
        c2.address = 7;
        c2.onchain = false;
        kani::assume(!c2.key.collides_with(c1.key));
        assert!(db.handle_payment(c2) == HandleOutcome::ParkedUnmatched);
        assert!(db.paid_sats_for(1) == expected_credit);
        assert!(db.total_unmatched_sats() == c2.amount_sats as i128);
    }

    /// Proof 7: Lightning fee-margin crediting snaps payments within
    /// `quoted_fee + max(due / 100, 10)` to exact `due` (`Status::Paid`) while
    /// preserving actual `received_sats`, and counts payments outside that margin
    /// at their exact received amount.
    #[kani::proof]
    fn lightning_fee_margin_snaps_within_margin_and_counts_actual_outside() {
        let mut db = LedgerModel::new();
        let due: i64 = kani::any();
        let ln_fee: i64 = kani::any();
        let exp: i64 = 10_000;
        kani::assume(due > 0 && due <= MAX_INVOICE_SATS);
        kani::assume((0..=1_000_000).contains(&ln_fee));
        assert!(db.insert_invoice(InvoiceRow::pending_with_ln_fee(1, 7, due, exp, ln_fee)));

        let mut coin = any_valid_coin();
        coin.address = 7;
        coin.onchain = false;
        coin.lightning = true;
        coin.detected_at = 5_000;

        let pct = due / 100;
        let margin = ln_fee.saturating_add(if pct > 10 { pct } else { 10 }) as u64;
        let min_downside = (due / 2) + (due % 2);
        let within = coin.amount_sats >= min_downside && coin.amount_sats.abs_diff(due) <= margin;

        assert!(db.handle_payment(coin) == HandleOutcome::Credited { invoice_id: 1 });
        let inv = db.invoices[0].unwrap();
        let row = db.payments[0].unwrap();
        assert!(row.received_sats == coin.amount_sats);
        assert!(row.amount_sats == inv.paid_sats);
        if within {
            assert!(inv.paid_sats == due);
            assert!(inv.status == Status::Paid);
        } else {
            assert!(inv.paid_sats == coin.amount_sats);
            if coin.amount_sats < due {
                assert!(inv.status == Status::Underpaid);
            } else {
                assert!(inv.status == Status::Overpaid);
            }
        }
    }

    /// Proof 8: A multi-output transaction sharing one non-zero `txid` across two
    /// distinct invoices credits each owning invoice once (mirroring SQLite's
    /// per-invoice `(invoice_id, txid)` guard), conserves exact `received_sats`,
    /// and rejects any replay of either output.
    #[kani::proof]
    fn multi_output_same_txid_credits_each_owning_invoice_once() {
        let mut db = two_distinct_invoices();
        let inv_a = db.invoices[0].unwrap();
        let inv_b = db.invoices[1].unwrap();
        let shared_txid: u8 = kani::any();
        kani::assume(shared_txid != 0);

        let mut c1 = any_valid_coin();
        c1.address = inv_a.address;
        c1.onchain = false;
        c1.key = CoinKey {
            vtxo_id: 0,
            txid: shared_txid,
        };
        kani::assume(c1.detected_at <= inv_a.expires_at);

        let mut c2 = any_valid_coin();
        c2.address = inv_b.address;
        c2.onchain = false;
        c2.key = CoinKey {
            vtxo_id: 0,
            txid: shared_txid,
        };
        kani::assume(c2.detected_at <= inv_b.expires_at);

        assert!(db.handle_payment(c1) == HandleOutcome::Credited { invoice_id: 1 });
        assert!(db.handle_payment(c2) == HandleOutcome::Credited { invoice_id: 2 });
        assert!(db.payments_len == 2);
        assert!(db.unmatched_len == 0);
        assert!(db.total_payments_table_sats() == db.total_invoice_paid_sats());
        assert!(
            db.total_payments_received_sats() == c1.amount_sats as i128 + c2.amount_sats as i128
        );

        let paid_before = db.total_invoice_paid_sats();
        assert!(matches!(
            db.handle_payment(c1),
            HandleOutcome::DuplicatePayment | HandleOutcome::DuplicateUnmatched
        ));
        assert!(matches!(
            db.handle_payment(c2),
            HandleOutcome::DuplicatePayment | HandleOutcome::DuplicateUnmatched
        ));
        assert!(db.total_invoice_paid_sats() == paid_before);
        assert!(db.payments_len == 2);
        assert!(db.unmatched_len == 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coin_credited_once_and_replays_after_settlement_never_park_unmatched() {
        let mut db = LedgerModel::new();
        assert!(db.insert_invoice(InvoiceRow::pending(1, 10, 2_000, 10_000)));
        assert!(db.insert_invoice(InvoiceRow::pending(2, 20, 2_000, 10_000)));

        let coin = IncomingCoin {
            address: 10,
            amount_sats: 2_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 1,
                txid: 0,
            },
            detected_at: 9_000,
        };
        assert_eq!(
            db.handle_payment(coin),
            HandleOutcome::Credited { invoice_id: 1 }
        );
        assert_eq!(db.paid_sats_for(1), 2_000);
        assert_eq!(db.paid_sats_for(2), 0);

        // History replay on next tick after invoice 1 is already Paid:
        // find_creditable_index returns None -> record_unmatched sees already_in_payments -> no-op.
        assert_eq!(db.handle_payment(coin), HandleOutcome::DuplicateUnmatched);
        assert_eq!(db.total_invoice_paid_sats(), 2_000);
        assert_eq!(db.total_payments_received_sats(), 2_000);
        assert_eq!(db.total_unmatched_sats(), 0);
        assert_eq!(db.payments_len, 1);
        assert_eq!(db.unmatched_len, 0);
    }

    #[test]
    fn topup_window_and_conservation_across_mixed_events() {
        let mut db = LedgerModel::new();
        assert!(db.insert_invoice(InvoiceRow::pending(1, 10, 2_000, 10_000)));
        assert!(db.insert_invoice(InvoiceRow::pending(2, 20, 3_000, 10_000)));
        // Duplicate open address refused (`ark_address_in_use`).
        assert!(!db.insert_invoice(InvoiceRow::pending(3, 10, 500, 10_000)));

        // Part-pay invoice 1 at t=1000.
        let p1 = IncomingCoin {
            address: 10,
            amount_sats: 1_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 1,
                txid: 0,
            },
            detected_at: 1_000,
        };
        assert_eq!(
            db.handle_payment(p1),
            HandleOutcome::Credited { invoice_id: 1 }
        );
        assert_eq!(db.invoices[0].unwrap().status, Status::Underpaid);

        // Second part arrives 16 minutes later (past TOPUP_WINDOW_SECS): parks unmatched.
        let p2 = IncomingCoin {
            address: 10,
            amount_sats: 1_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 2,
                txid: 0,
            },
            detected_at: 1_000 + TOPUP_WINDOW_SECS + 60,
        };
        assert_eq!(db.handle_payment(p2), HandleOutcome::ParkedUnmatched);
        assert_eq!(db.paid_sats_for(1), 1_000);

        // Expire invoice 2, then pay full amount 1 hour late: revives and settles invoice 2.
        db.expire_due(10_000);
        let p3 = IncomingCoin {
            address: 20,
            amount_sats: 3_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 3,
                txid: 0,
            },
            detected_at: 13_600,
        };
        assert_eq!(
            db.handle_payment(p3),
            HandleOutcome::Credited { invoice_id: 2 }
        );
        assert_eq!(db.invoices[1].unwrap().status, Status::Paid);

        // Unknown address parks unmatched.
        let p4 = IncomingCoin {
            address: 99,
            amount_sats: 555,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 0,
                txid: 4,
            },
            detected_at: 14_000,
        };
        assert_eq!(db.handle_payment(p4), HandleOutcome::ParkedUnmatched);

        // Exact conservation: 1000 + 1000 + 3000 + 555 == 5555.
        assert_eq!(db.total_invoice_paid_sats(), 4_000);
        assert_eq!(db.total_payments_table_sats(), 4_000);
        assert_eq!(db.total_payments_received_sats(), 4_000);
        assert_eq!(db.total_unmatched_sats(), 1_555);
        assert_eq!(
            db.total_payments_received_sats() + db.total_unmatched_sats(),
            5_555
        );
    }

    #[test]
    fn lightning_fee_margin_and_table_capacity_guards() {
        let mut db = LedgerModel::new();
        assert!(db.insert_invoice(InvoiceRow::pending_with_ln_fee(1, 10, 100_000, 10_000, 500)));
        assert!(db.insert_invoice(InvoiceRow::pending_with_ln_fee(2, 20, 100_000, 10_000, 500)));

        // Within quoted fee (500) + 1% (1000) = 1500 margin: credits 100,000 Paid,
        // records received_sats = 100,500.
        let ln_ok = IncomingCoin {
            address: 10,
            amount_sats: 100_500,
            onchain: false,
            lightning: true,
            key: CoinKey {
                vtxo_id: 0,
                txid: 1,
            },
            detected_at: 5_000,
        };
        assert_eq!(
            db.handle_payment(ln_ok),
            HandleOutcome::Credited { invoice_id: 1 }
        );
        assert_eq!(db.invoices[0].unwrap().status, Status::Paid);
        assert_eq!(db.paid_sats_for(1), 100_000);
        assert_eq!(db.payments[0].unwrap().received_sats, 100_500);

        // Outside margin (+5,000 > 1,500): counts actual received amount as Overpaid.
        let ln_far = IncomingCoin {
            address: 20,
            amount_sats: 105_000,
            onchain: false,
            lightning: true,
            key: CoinKey {
                vtxo_id: 0,
                txid: 2,
            },
            detected_at: 5_000,
        };
        assert_eq!(
            db.handle_payment(ln_far),
            HandleOutcome::Credited { invoice_id: 2 }
        );
        assert_eq!(db.invoices[1].unwrap().status, Status::Overpaid);
        assert_eq!(db.paid_sats_for(2), 105_000);
        assert_eq!(db.total_payments_received_sats(), 205_500);

        // Filling unmatched_payments past MAX_LEDGER_ROWS returns TableFull without mutating state.
        for i in 1..=(MAX_LEDGER_ROWS as u8) {
            let c = IncomingCoin {
                address: 99,
                amount_sats: 100,
                onchain: false,
                lightning: false,
                key: CoinKey {
                    vtxo_id: 100 + i,
                    txid: 0,
                },
                detected_at: 6_000,
            };
            assert_eq!(db.handle_payment(c), HandleOutcome::ParkedUnmatched);
        }
        let overflow = IncomingCoin {
            address: 99,
            amount_sats: 100,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 200,
                txid: 0,
            },
            detected_at: 6_000,
        };
        assert_eq!(db.handle_payment(overflow), HandleOutcome::TableFull);
        assert_eq!(db.unmatched_len, MAX_LEDGER_ROWS);
    }

    #[test]
    fn multi_output_same_txid_and_zero_vs_negative_amounts() {
        let mut db = LedgerModel::new();
        assert!(db.insert_invoice(InvoiceRow::pending(1, 10, 2_000, 10_000)));
        assert!(db.insert_invoice(InvoiceRow::pending(2, 20, 3_000, 10_000)));

        let out_a = IncomingCoin {
            address: 10,
            amount_sats: 2_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 0,
                txid: 42,
            },
            detected_at: 5_000,
        };
        let out_b = IncomingCoin {
            address: 20,
            amount_sats: 3_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 0,
                txid: 42,
            },
            detected_at: 5_000,
        };
        assert_eq!(
            db.handle_payment(out_a),
            HandleOutcome::Credited { invoice_id: 1 }
        );
        assert_eq!(
            db.handle_payment(out_b),
            HandleOutcome::Credited { invoice_id: 2 }
        );
        assert_eq!(db.paid_sats_for(1), 2_000);
        assert_eq!(db.paid_sats_for(2), 3_000);
        assert!(matches!(
            db.handle_payment(out_a),
            HandleOutcome::DuplicatePayment | HandleOutcome::DuplicateUnmatched
        ));
        assert!(matches!(
            db.handle_payment(out_b),
            HandleOutcome::DuplicatePayment | HandleOutcome::DuplicateUnmatched
        ));

        // Keyed 0-sat event parks in unmatched_payments (never credits); negative is ignored.
        let zero_sat = IncomingCoin {
            address: 10,
            amount_sats: 0,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 77,
                txid: 0,
            },
            detected_at: 5_100,
        };
        assert_eq!(db.handle_payment(zero_sat), HandleOutcome::ParkedUnmatched);
        assert_eq!(db.unmatched_len, 1);
        assert_eq!(db.total_unmatched_sats(), 0);
        assert_eq!(
            db.handle_payment(zero_sat),
            HandleOutcome::DuplicateUnmatched
        );

        let negative = IncomingCoin {
            address: 10,
            amount_sats: -5,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 78,
                txid: 0,
            },
            detected_at: 5_100,
        };
        assert_eq!(db.handle_payment(negative), HandleOutcome::IgnoredInvalid);
        assert_eq!(db.unmatched_len, 1);
    }

    #[test]
    fn idless_and_onchain_coins_behave_safely() {
        let mut db = LedgerModel::new();
        assert!(db.insert_invoice(InvoiceRow::pending(1, 10, 2_000, 10_000)));

        let idless = IncomingCoin {
            address: 10,
            amount_sats: 2_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 0,
                txid: 0,
            },
            detected_at: 5_000,
        };
        assert_eq!(db.handle_payment(idless), HandleOutcome::IgnoredInvalid);

        let onchain = IncomingCoin {
            address: 10,
            amount_sats: 2_000,
            onchain: true,
            lightning: false,
            key: CoinKey {
                vtxo_id: 0,
                txid: 7,
            },
            detected_at: 5_000,
        };
        assert_eq!(db.handle_payment(onchain), HandleOutcome::ParkedUnmatched);
        assert_eq!(db.paid_sats_for(1), 0);
        assert_eq!(db.total_unmatched_sats(), 2_000);

        // Cancelling a pending invoice succeeds; any later instant coin parks unmatched.
        assert!(db.cancel_invoice(1));
        assert!(!db.cancel_invoice(1));
        let after_cancel = IncomingCoin {
            address: 10,
            amount_sats: 2_000,
            onchain: false,
            lightning: false,
            key: CoinKey {
                vtxo_id: 9,
                txid: 0,
            },
            detected_at: 5_100,
        };
        assert_eq!(
            db.handle_payment(after_cancel),
            HandleOutcome::ParkedUnmatched
        );
        assert_eq!(db.paid_sats_for(1), 0);
        assert_eq!(db.total_unmatched_sats(), 4_000);
    }
}
