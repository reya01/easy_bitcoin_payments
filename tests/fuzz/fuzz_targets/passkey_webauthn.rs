//! WebAuthn / Passkey binary parser (CBOR, COSE, authenticatorData, base64url,
//! and relying-party URL derivation): never panic on arbitrary bytes, never read
//! past the end of a CBOR buffer, and never accept bare IP or non-localhost HTTP RPs.
#![no_main]
use easy_bitcoin_payments::passkey::{
    b64url_decode, b64url_encode, check_cbor_bytes, rp_from_base_url, verify_assertion,
    verify_registration, Rp, StoredPasskey,
};
use libfuzzer_sys::fuzz_target;

const CHALLENGE: &[u8] = b"0123456789abcdef0123456789abcdef";

fuzz_target!(|data: &[u8]| {
    if let Some(used) = check_cbor_bytes(data) {
        assert!(used >= 1 && used <= data.len());
    }

    if let Ok(s) = std::str::from_utf8(data) {
        if let Some(decoded) = b64url_decode(s) {
            let reencoded = b64url_encode(&decoded);
            assert_eq!(b64url_decode(&reencoded), Some(decoded));
        }

        if let Ok(rp) = rp_from_base_url(s) {
            assert!(!rp.id.is_empty());
            assert!(rp.id.parse::<std::net::IpAddr>().is_err());
            if rp.origin.starts_with("http://") {
                assert!(rp.id == "localhost" || rp.id.ends_with(".localhost"));
            } else {
                assert!(rp.origin.starts_with("https://"));
            }
        }
    }

    let rp = Rp {
        id: "pay.example.com".to_string(),
        origin: "https://pay.example.com".to_string(),
    };
    let n = data.len() / 3;
    let p1 = b64url_encode(&data[..n]);
    let p2 = b64url_encode(&data[n..2 * n]);
    let p3 = b64url_encode(&data[2 * n..]);
    let _ = verify_registration(&rp, CHALLENGE, false, &p1, &p2, &p3);

    // A random signature against a fixed dummy P-256 uncompressed key must never verify.
    let stored = StoredPasskey {
        id: 1,
        credential_id: "cred1".to_string(),
        public_key: vec![0x04; 65],
        sign_count: 0,
        name: "fuzz".to_string(),
        backup_eligible: false,
        backed_up: false,
        created_at: 0,
        last_used_at: None,
    };
    assert!(verify_assertion(&rp, CHALLENGE, false, &stored, &p1, &p2, &p3).is_err());
});
