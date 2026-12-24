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

#[test]
fn credited_amount_matches_production_watcher_across_edge_cases() {
    let cases = [
        // Non-Lightning always returns exact received sats.
        (50_000, false, 50_000, 0),
        (50_500, false, 50_000, 500),
        (49_999, false, 50_000, 500),
        // Lightning within quoted_fee + max(due/100, 10) snaps to due.
        (100_000, true, 100_000, 500),
        (100_500, true, 100_000, 500),
        (101_500, true, 100_000, 500), // exact upper boundary: 500 + 1000
        (98_500, true, 100_000, 500),  // exact lower boundary
        (101_501, true, 100_000, 500), // 1 sat outside upper boundary
        (98_499, true, 100_000, 500),  // 1 sat outside lower boundary
        // Small invoice where the 10-sat floor beats due/100.
        (510, true, 500, 0),
        (511, true, 500, 0),
        (490, true, 500, 0),
        (489, true, 500, 0),
        // Negative quoted fee clamps to 0.
        (510, true, 500, -100),
        (511, true, 500, -100),
        // Large / saturation edges.
        (
            kani_ledger_model::MAX_INVOICE_SATS,
            true,
            kani_ledger_model::MAX_INVOICE_SATS,
            1_000,
        ),
        (100_000, true, 100_000, i64::MAX),
    ];
    for (received, is_ln, due, quoted_fee) in cases {
        let prod = easy_bitcoin_payments::watcher::credited_amount_for_sats(
            received, is_ln, due, quoted_fee,
        );
        let model = kani_ledger_model::credited_amount(received, is_ln, due, quoted_fee);
        assert_eq!(
            model, prod,
            "credited_amount drift for received={received} is_ln={is_ln} due={due} quoted_fee={quoted_fee}"
        );
    }
}
