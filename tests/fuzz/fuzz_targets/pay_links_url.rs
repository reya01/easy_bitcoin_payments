//! Payment Links return URL and slug validators: never panic, never allow non-http(s)
//! schemes, control characters, or embedded credentials in the authority.
#![no_main]
use easy_bitcoin_payments::pay_links::{validate_amount_str, validate_return_url, validate_slug};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(Some(u)) = validate_return_url(Some(s)) {
            assert!(u.starts_with("https://") || u.starts_with("http://"));
            assert!(!u.chars().any(|c| c.is_control() || c.is_whitespace()));
            let after = u
                .strip_prefix("https://")
                .or_else(|| u.strip_prefix("http://"))
                .unwrap();
            let auth = after.split(['/', '?', '#']).next().unwrap_or("");
            assert!(!auth.contains('@'));
        }
        if let Ok(slug) = validate_slug(s) {
            assert!(!slug.is_empty() && !slug.starts_with('-') && !slug.ends_with('-'));
            assert!(!slug.contains("--"));
        }
        if let Ok((_canon, v)) = validate_amount_str(s, false) {
            assert!(v.is_finite() && v > 0.0);
        }
    }
});
