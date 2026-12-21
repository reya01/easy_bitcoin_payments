//! Pure-Rust QR SVG encoder: never panic on arbitrary UTF-8, always maintain valid
//! ISO/IEC 18004 matrix dimensions and finder patterns, and never emit script markup.
#![no_main]
use easy_bitcoin_payments::qr::{encode, svg};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(m) = encode(text) {
            assert!((1..=40).contains(&m.version));
            assert_eq!(m.size, m.version * 4 + 17);
            assert_eq!(m.modules.len(), m.size * m.size);
            assert!(m.modules[3 * m.size + 3]);
            let out = svg(text).unwrap();
            assert!(out.starts_with("<svg "));
            assert!(out.ends_with("</svg>"));
            assert!(!out.contains("<script"));
        }
    }
});
