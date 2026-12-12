//! Root-privileged host-helper JSON parsers: never panic, never accept control characters
//! or shell metacharacters, and `apply` always requires a 71-char sha256 digest.
#![no_main]
use easy_bitcoin_payments::host_helper::{parse_address_request_bytes, parse_update_request_bytes};
use libfuzzer_sys::fuzz_target;

fn has_bad_chars(s: &str) -> bool {
    s.bytes()
        .any(|b| b < 0x20 || matches!(b, b';' | b'$' | b'`' | b'|' | b'&' | b'\'' | b'"' | b'\\'))
        || s.contains("..")
}

fuzz_target!(|data: &[u8]| {
    if let Ok(req) = parse_update_request_bytes(data) {
        assert!(matches!(req.action.as_str(), "check" | "apply" | "verify"));
        assert!(!has_bad_chars(&req.version));
        assert!(!has_bad_chars(&req.id));
        assert!(!has_bad_chars(&req.digest));
        if req.action == "apply" {
            assert_eq!(req.digest.len(), 71);
            assert!(req.digest.starts_with("sha256:"));
        }
    }
    if let Ok(req) = parse_address_request_bytes(data) {
        assert!(!has_bad_chars(&req.id));
        assert!(!has_bad_chars(&req.main));
        assert!(!has_bad_chars(&req.site_names));
        assert!(!has_bad_chars(&req.aliases));
    }
});
