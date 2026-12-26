//! External Bitcoin price feed JSON parsers and source-list config parser:
//! never panic on arbitrary JSON or config text, only emit finite positive rates
//! for known currencies, and require at least `MIN_SOURCES` unique sources.
#![no_main]
use easy_bitcoin_payments::rates::{parse_source_list, SourceKind, CURRENCIES, MIN_SOURCES};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) {
        for kind in SourceKind::ALL {
            let parsed = kind.parse(&value);
            for (currency, rate) in parsed {
                assert!(
                    CURRENCIES.contains(&currency.as_str()),
                    "unexpected currency {currency:?} from {kind:?}"
                );
                assert!(
                    rate.is_finite() && rate > 0.0,
                    "invalid rate {rate} from {kind:?}"
                );
            }
        }
    }

    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(kinds) = parse_source_list(s) {
            assert!(kinds.len() >= MIN_SOURCES);
            for (i, k) in kinds.iter().enumerate() {
                assert!(!kinds[i + 1..].contains(k));
            }
        }
    }
});
