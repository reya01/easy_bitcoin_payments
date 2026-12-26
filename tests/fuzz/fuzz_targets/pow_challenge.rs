//! Proof-of-Work challenge verifier on public Pay Pages: never panic on any
//! untrusted slug, token, nonce, or timestamp, and never accept arbitrary
//! unsigned tokens or non-digit nonces.
#![no_main]
use easy_bitcoin_payments::pow;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 8 {
        return;
    }
    let now = i64::from_le_bytes(data[..8].try_into().unwrap());
    let rest = &data[8..];
    let n = rest.len() / 3;
    let slug = String::from_utf8_lossy(&rest[..n]);
    let token = String::from_utf8_lossy(&rest[n..2 * n]);
    let nonce = String::from_utf8_lossy(&rest[2 * n..]);

    // An untrusted token that was never signed by this process must never pass.
    assert!(!pow::verify(&slug, &token, &nonce, now));

    // Issuing a challenge for any slug/time must always produce `<payload>.<sig>`.
    let ch = pow::issue(&slug, now);
    let (payload, sig) = ch
        .token
        .split_once('.')
        .expect("issued token must contain '.'");
    assert_eq!(payload.len(), 48);
    assert_eq!(sig.len(), 64);
    assert_eq!(ch.difficulty, pow::DIFFICULTY_BITS);
});
