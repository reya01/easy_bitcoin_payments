//! Runs the non-symbolic unit tests of the Kani ledger database model
//! (`tests/proofs/kani_ledger_model.rs`) during standard `cargo test`.
//! Symbolic verification over all possible inputs runs in `.github/workflows/kani.yml`.

#![allow(unexpected_cfgs)]

#[path = "proofs/kani_ledger_model.rs"]
mod kani_ledger_model;

#[test]
fn kani_model_constants_match_production_invoice_constants() {
    assert_eq!(
        kani_ledger_model::LATE_PAYMENT_GRACE_SECS,
        easy_bitcoin_payments::invoice::LATE_PAYMENT_GRACE_SECS
    );
    assert_eq!(
        kani_ledger_model::TOPUP_WINDOW_SECS,
        easy_bitcoin_payments::invoice::TOPUP_WINDOW_SECS
    );
}
