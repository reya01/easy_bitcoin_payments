//! Self-hosted, progressive proof-of-work for public Pay Page invoice creation.
//!
//! Normal visitors use the existing zero-JS form and rate limits. When the
//! shared open-invoice pool is under pressure, or one client has already made
//! several creation attempts, the GET page includes a signed challenge and a
//! small browser WebCrypto SHA-256 solver. The server verifies the returned
//! nonce with one SHA-256 hash; challenges are single-use and short-lived.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rand::RngCore;
use ring::hmac;
use sha2::{Digest, Sha256};

/// Leading zero bits required from the browser solver (~16k SHA-256 hashes on
/// average, ~300–400 ms in batched browser WebCrypto on a phone).
pub const DIFFICULTY_BITS: u32 = 14;
const CHALLENGE_LIFETIME_SECS: i64 = 120;
const CHALLENGE_FUTURE_SLACK_SECS: i64 = 300;
const MAX_USED_CHALLENGES: usize = 10_000;

/// Start asking for PoW once this many public Pay Page invoices are open
/// (30% of `pay_links::MAX_OPEN_INVOICES`).
pub const OPEN_INVOICE_THRESHOLD: i64 = 30;
/// Also start asking for PoW on a single link once this many invoices are open
/// on that link (30% of `pay_links::MAX_OPEN_INVOICES_PER_LINK`), so a targeted
/// flood on one link cannot fill its cap before global PoW activates.
pub const PER_LINK_OPEN_THRESHOLD: i64 = 6;
/// One IP gets this many free creation attempts per window before PoW is shown.
pub const IP_ATTEMPTS_BEFORE_POW: u32 = 3;
const ATTEMPT_WINDOW_SECS: i64 = 900;
const MAX_TRACKED_CLIENTS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowChallenge {
    pub token: String,
    pub difficulty: u32,
}

fn secret() -> &'static [u8; 32] {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        key
    })
}

fn sign(slug: &str, payload_hex: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret());
    let mut msg = Vec::with_capacity(slug.len() + 1 + payload_hex.len());
    msg.extend_from_slice(slug.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(payload_hex.as_bytes());
    let tag = hmac::sign(&key, &msg);
    hex::encode(tag.as_ref())
}

fn issue_at(slug: &str, now: i64, difficulty: u32) -> PowChallenge {
    let expiry = now.saturating_add(CHALLENGE_LIFETIME_SECS).max(0) as u64;
    let mut payload = Vec::with_capacity(24);
    payload.extend_from_slice(&expiry.to_be_bytes());
    payload.extend_from_slice(&(difficulty as u16).to_be_bytes());
    let mut random = [0u8; 14];
    rand::rngs::OsRng.fill_bytes(&mut random);
    payload.extend_from_slice(&random);
    let payload_hex = hex::encode(&payload);
    let signature = sign(slug, &payload_hex);
    PowChallenge {
        token: format!("{payload_hex}.{signature}"),
        difficulty,
    }
}

/// Issue a fresh signed challenge for this payment link.
pub fn issue(slug: &str, now: i64) -> PowChallenge {
    issue_at(slug, now, DIFFICULTY_BITS)
}

fn used_challenges() -> &'static Mutex<HashMap<String, u64>> {
    static USED: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    USED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Check a submitted challenge + nonce and consume the challenge once.
pub fn verify(slug: &str, token: &str, nonce: &str, now: i64) -> bool {
    let Some((payload_hex, signature_hex)) = token.split_once('.') else {
        return false;
    };
    if payload_hex.len() > 128 || signature_hex.len() != 64 {
        return false;
    }
    if nonce.is_empty() || nonce.len() > 20 || !nonce.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(payload) = hex::decode(payload_hex) else {
        return false;
    };
    if payload.len() != 24 {
        return false;
    }
    let Ok(signature) = hex::decode(signature_hex) else {
        return false;
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret());
    let mut msg = Vec::with_capacity(slug.len() + 1 + payload_hex.len());
    msg.extend_from_slice(slug.as_bytes());
    msg.push(b':');
    msg.extend_from_slice(payload_hex.as_bytes());
    if hmac::verify(&key, &msg, &signature).is_err() {
        return false;
    }
    let expiry = u64::from_be_bytes(payload[..8].try_into().unwrap());
    let now_u64 = now.max(0) as u64;
    if expiry <= now_u64 || expiry > now_u64.saturating_add(CHALLENGE_FUTURE_SLACK_SECS as u64) {
        return false;
    }
    let difficulty = u32::from(u16::from_be_bytes(payload[8..10].try_into().unwrap()));
    if difficulty == 0 || difficulty > 32 {
        return false;
    }
    let mut input = Vec::with_capacity(token.len() + 1 + nonce.len());
    input.extend_from_slice(token.as_bytes());
    input.push(b':');
    input.extend_from_slice(nonce.as_bytes());
    let digest = Sha256::digest(&input);
    if !leading_zero_bits_ok(&digest, difficulty) {
        return false;
    }

    let mut used = used_challenges().lock().unwrap_or_else(|e| e.into_inner());
    used.retain(|_, exp| *exp > now_u64);
    if used.contains_key(&payload_hex.to_string()) {
        return false;
    }
    if used.len() >= MAX_USED_CHALLENGES {
        return false;
    }
    used.insert(payload_hex.to_string(), expiry);
    true
}

fn leading_zero_bits_ok(hash: &[u8], bits: u32) -> bool {
    if bits > 256 {
        return false;
    }
    let full = (bits / 8) as usize;
    if hash[..full].iter().any(|&b| b != 0) {
        return false;
    }
    let rem = bits % 8;
    rem == 0 || (hash[full] >> (8 - rem)) == 0
}

/// Per-server attempt counter for the progressive Pay Page PoW policy.
#[derive(Clone, Default)]
pub struct PowTracker {
    attempts: Arc<Mutex<HashMap<String, (i64, u32)>>>,
}

impl PowTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn recent_attempts(&self, ip: &str, now: i64) -> u32 {
        let map = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        map.get(ip)
            .filter(|(start, _)| now.saturating_sub(*start) < ATTEMPT_WINDOW_SECS)
            .map(|(_, count)| *count)
            .unwrap_or(0)
    }

    /// Count one Pay Page POST attempt for this client.
    pub fn note_attempt(&self, ip: &str, now: i64) {
        let mut map = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > MAX_TRACKED_CLIENTS {
            map.retain(|_, (start, _)| now.saturating_sub(*start) < ATTEMPT_WINDOW_SECS);
        }
        let entry = map.entry(ip.to_string()).or_insert((now, 0));
        if now.saturating_sub(entry.0) >= ATTEMPT_WINDOW_SECS {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
    }

    /// Should this GET/POST use the proof-of-work path?
    pub fn needs_challenge(&self, ip: &str, open_invoices: i64, now: i64) -> bool {
        self.needs_challenge_for_link(ip, open_invoices, 0, now)
    }

    /// Should this GET/POST use the proof-of-work path, also considering
    /// per-link open invoice saturation?
    pub fn needs_challenge_for_link(
        &self,
        ip: &str,
        open_invoices: i64,
        open_for_link: i64,
        now: i64,
    ) -> bool {
        open_invoices >= OPEN_INVOICE_THRESHOLD
            || open_for_link >= PER_LINK_OPEN_THRESHOLD
            || self.recent_attempts(ip, now) >= IP_ATTEMPTS_BEFORE_POW
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solve(challenge: &PowChallenge, start: u32) -> String {
        let mut nonce = start;
        loop {
            let input = format!("{}:{nonce}", challenge.token);
            if leading_zero_bits_ok(&Sha256::digest(input.as_bytes()), challenge.difficulty) {
                return nonce.to_string();
            }
            nonce = nonce.wrapping_add(1);
        }
    }

    #[test]
    fn proof_is_single_use_and_bound_to_slug_and_time() {
        let now = 1_700_000_000;
        let challenge = issue_at("coffee", now, 8);
        let nonce = solve(&challenge, 0);
        assert!(verify("coffee", &challenge.token, &nonce, now));
        assert!(!verify("coffee", &challenge.token, &nonce, now), "replay");
        let other = issue_at("coffee", now, 8);
        let nonce2 = solve(&other, 0);
        assert!(!verify("tea", &other.token, &nonce2, now), "wrong slug");
        assert!(!verify("coffee", &other.token, &nonce2, now + 121));
        assert!(!verify("coffee", "bad.token", &nonce2, now));
        assert!(!verify("coffee", &other.token, "", now));
    }

    #[test]
    fn progressive_policy_and_attempt_window() {
        let now = 10_000;
        let tracker = PowTracker::new();
        assert!(!tracker.needs_challenge("a", 0, now));
        assert!(!tracker.needs_challenge("a", OPEN_INVOICE_THRESHOLD - 1, now));
        assert!(tracker.needs_challenge("a", OPEN_INVOICE_THRESHOLD, now));
        assert!(!tracker.needs_challenge_for_link("a", 0, PER_LINK_OPEN_THRESHOLD - 1, now));
        assert!(tracker.needs_challenge_for_link("a", 0, PER_LINK_OPEN_THRESHOLD, now));
        for _ in 0..IP_ATTEMPTS_BEFORE_POW {
            tracker.note_attempt("b", now);
        }
        assert!(tracker.needs_challenge("b", 0, now));
        assert!(!tracker.needs_challenge("other", 0, now));
        assert!(!tracker.needs_challenge("b", 0, now + ATTEMPT_WINDOW_SECS));
    }

    #[test]
    fn fuzz_pow_verify_never_panics_and_rejects_tampered_inputs() {
        use crate::fuzz::{cases, Rng};

        let now = 1_764_000_000i64;
        let sample = issue_at("coffee", now, 8);
        let sample_nonce = solve(&sample, 0);
        for case in 0..cases(5_000) {
            let mut rng = Rng::for_case(0x9047_0001, case);
            let slug = String::from_utf8_lossy(&rng.bytes(24)).into_owned();
            let token = if case % 3 == 0 {
                String::from_utf8_lossy(&rng.mutate(sample.token.as_bytes())).into_owned()
            } else {
                String::from_utf8_lossy(&rng.bytes(120)).into_owned()
            };
            let nonce = if case % 3 == 0 {
                sample_nonce.clone()
            } else {
                String::from_utf8_lossy(&rng.bytes(24)).into_owned()
            };
            let ts = match rng.below(5) {
                0 => i64::MIN,
                1 => i64::MAX,
                2 => 0,
                3 => -1,
                _ => now.saturating_add((rng.next() % 1_000) as i64 - 500),
            };
            let ok = verify(&slug, &token, &nonce, ts);
            // Any random or mutated token/slug combination other than the exact valid
            // sample within its lifetime must never verify.
            if slug != "coffee" || token != sample.token {
                assert!(
                    !ok,
                    "case {case}: unexpected verify accept for slug={slug:?} token={token:?}"
                );
            }
            if !nonce.bytes().all(|b| b.is_ascii_digit()) || nonce.is_empty() || nonce.len() > 20 {
                assert!(!ok, "case {case}: non-digit nonce accepted: {nonce:?}");
            }
        }
    }

    #[test]
    fn extreme_timestamps_never_overflow_issue_or_tracker() {
        for ts in [i64::MIN, -1, 0, i64::MAX - 1, i64::MAX] {
            let ch = issue("coffee", ts);
            assert!(ch.token.contains('.'));
        }
        let tracker = PowTracker::new();
        tracker.note_attempt("ip", i64::MIN);
        let _ = tracker.needs_challenge("ip", 0, i64::MAX);
        tracker.note_attempt("ip", i64::MAX);
        let _ = tracker.needs_challenge("ip", 0, i64::MIN);
    }
}
