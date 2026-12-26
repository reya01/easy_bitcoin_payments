//! Own-domain & Caddy host validators: never panic on arbitrary UTF-8, accepted
//! hostnames must be clean lowercase ASCII without whitespace, slashes, or
//! control characters, and `clean_name` must be idempotent.
#![no_main]
use easy_bitcoin_payments::own_domain::{
    clean_name, dns_record_name, host_of, is_free_ip_name, sslip_ip,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };

    if let Ok(cleaned) = clean_name(s) {
        assert!(!cleaned.is_empty());
        assert!(cleaned.is_ascii());
        assert!(!cleaned
            .chars()
            .any(|c| c.is_ascii_uppercase() || c.is_control() || c.is_whitespace()));
        assert!(!cleaned.contains('/'));
        assert!(!cleaned.starts_with('.') && !cleaned.ends_with('.'));
        assert_eq!(clean_name(&cleaned).unwrap(), cleaned);
    }

    let _ = host_of(s);
    let _ = sslip_ip(s);
    let _ = is_free_ip_name(s);
    let _ = dns_record_name(s);
});
