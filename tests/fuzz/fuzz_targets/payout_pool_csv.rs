//! The on-chain sweep CSV parser must never crash on any uploaded bytes, and every address
//! it accepts must be a unique, valid on-chain Bitcoin address for the requested network.
#![no_main]
use std::collections::HashSet;

use easy_bitcoin_payments::payout::{self, Rail};
use easy_bitcoin_payments::payout_pool;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };
    for mode in ["live", "test"] {
        if let Ok(parsed) = payout_pool::parse_csv_addresses(s, mode) {
            assert!(!parsed.addresses.is_empty());
            assert!(parsed.addresses.len() <= payout_pool::MAX_POOL_ADDRESSES);
            let mut seen = HashSet::new();
            for addr in &parsed.addresses {
                assert!(seen.insert(addr.as_str()), "duplicate address: {addr}");
                assert_eq!(payout::check(addr, mode), Ok(addr.clone()));
                assert_eq!(Rail::of(addr), Rail::Onchain);
            }
        }
    }
});
