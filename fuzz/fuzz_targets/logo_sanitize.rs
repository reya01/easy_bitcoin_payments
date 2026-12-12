//! Sanitizing an uploaded PNG/JPEG/WebP logo: never panic, never exceed MAX_LOGO_BYTES,
//! and every accepted result must be idempotent under a second sanitize pass.
#![no_main]
use easy_bitcoin_payments::brand::{logo_type, sanitize_logo, MAX_LOGO_BYTES};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(cleaned) = sanitize_logo(data) {
        assert!(cleaned.len() <= MAX_LOGO_BYTES);
        assert!(logo_type(&cleaned).is_some());
        assert_eq!(sanitize_logo(&cleaned).unwrap(), cleaned);
    }
});
