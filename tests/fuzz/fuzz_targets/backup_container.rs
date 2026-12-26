//! Encrypted `.ebpbackup` container framing & path-safety checks: never panic on
//! arbitrary bytes, only yield safe relative entry names inside `MAX_ENTRIES`,
//! and keep `open`/`inspect` in agreement on non-KDF header rejections.
#![no_main]
use easy_bitcoin_payments::backup::{
    decode_entries, inspect, open, valid_name, MAX_ENTRIES, MAX_TOTAL_BYTES,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(entries) = decode_entries(data) {
        assert!(entries.len() <= MAX_ENTRIES);
        let mut total = 0usize;
        for e in &entries {
            assert!(valid_name(&e.name), "unsafe name: {:?}", e.name);
            assert!(!e.name.starts_with('/'));
            assert!(!e.name.contains(".."));
            total = total.saturating_add(e.data.len());
            assert!(total <= MAX_TOTAL_BYTES);
        }
    }

    if let Ok(s) = std::str::from_utf8(data) {
        if valid_name(s) {
            assert!(!s.is_empty() && s.len() <= 200);
            assert!(!s.starts_with('/'));
            assert!(s.split('/').all(|p| !p.is_empty() && p != "." && p != ".."));
        }
    }

    // Exercise the outer container header parser without stalling libFuzzer on
    // high PBKDF2 iteration counts: reject or clamp magic-bearing headers.
    let mut header_check = data.to_vec();
    if header_check.len() >= 12 && &header_check[..8] == b"EBPBAK1\n" {
        let iters = u32::from_be_bytes(header_check[8..12].try_into().unwrap());
        if (1_000..=5_000_000).contains(&iters) {
            // Clamp to an out-of-range iteration count so we test header checks at full speed.
            header_check[8..12].copy_from_slice(&999u32.to_be_bytes());
        }
    }
    let opened = open(&header_check, "fuzz-backup-password");
    let inspected = inspect(&header_check, "fuzz-backup-password");
    assert_eq!(opened.is_ok(), inspected.is_ok());
});
