//! Self-hosted, progressive proof-of-work for public Pay Page invoice creation.
//!
//! Normal visitors use the existing zero-JS form and rate limits. When the
//! shared open-invoice pool is under pressure, or one client has already made
//! several creation attempts, the GET page includes a signed challenge and a
//! small browser WebCrypto SHA-256 solver. The server verifies the returned
//! nonce with one SHA-256 hash; challenges are single-use and short-lived.

use std::cmp::Reverse;
use std::collections::hash_map::RandomState;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, OnceLock};

use ring::hmac;
use sha2::{Digest, Sha256};

/// Leading zero bits required from the browser solver under normal load (~16k
/// SHA-256 hashes on average, ~300–400 ms in batched browser WebCrypto on a phone).
pub const DIFFICULTY_BITS: u32 = 14;
/// Escalated difficulty under moderate pool pressure (~65k hashes, ~1–1.5 s on a phone).
pub const MEDIUM_PRESSURE_DIFFICULTY_BITS: u32 = 16;
/// Escalated difficulty under heavy pool pressure (~262k hashes, ~4–6 s on a phone):
/// raises automated bot cost 16x without locking out real buyers on phones.
pub const HIGH_PRESSURE_DIFFICULTY_BITS: u32 = 18;
/// Give real buyers plenty of time (10 min) to read an item description, copy a
/// Nostr npub from White Noise, and write a note before submitting.
const CHALLENGE_LIFETIME_SECS: i64 = 600;
const CHALLENGE_FUTURE_SLACK_SECS: i64 = 780;
/// Bounded live-replay table (~2.5 MiB worst case, safe on a 1 GB VPS) covering
/// 50,000 single-use PoW solves within any 10-minute lifetime window.
const MAX_USED_CHALLENGES: usize = 50_000;

/// Start asking for PoW once this many public Pay Page invoices are open
/// (30% of `pay_links::MAX_OPEN_INVOICES`).
pub const OPEN_INVOICE_THRESHOLD: i64 = 30;
/// Escalate to [`MEDIUM_PRESSURE_DIFFICULTY_BITS`] at 50% global open pool.
pub const OPEN_INVOICE_MEDIUM_THRESHOLD: i64 = 50;
/// Escalate to [`HIGH_PRESSURE_DIFFICULTY_BITS`] at 75% global open pool.
pub const OPEN_INVOICE_HIGH_THRESHOLD: i64 = 75;
/// Also start asking for PoW on a single link once this many invoices are open
/// on that link (30% of `pay_links::MAX_OPEN_INVOICES_PER_LINK`), so a targeted
/// flood on one link cannot fill its cap before global PoW activates.
pub const PER_LINK_OPEN_THRESHOLD: i64 = 6;
/// Escalate per-link difficulty at 50% / 75% of the per-link open pool.
pub const PER_LINK_MEDIUM_THRESHOLD: i64 = 10;
pub const PER_LINK_HIGH_THRESHOLD: i64 = 15;
/// One IP gets this many free creation attempts per window before PoW is shown.
pub const IP_ATTEMPTS_BEFORE_POW: u32 = 3;
const IP_ATTEMPTS_MEDIUM_POW: u32 = 6;
const IP_ATTEMPTS_HIGH_POW: u32 = 9;
const ATTEMPT_WINDOW_SECS: i64 = 900;
const MAX_TRACKED_CLIENTS: usize = 10_000;
/// Minimum seconds between full-map expiration sweeps so a flood of unique IPs
/// cannot turn every request into an O(N) scan.
const PRUNE_INTERVAL_SECS: i64 = 10;
/// Keyed-hash overflow shards used once `MAX_TRACKED_CLIENTS` live clients are
/// active at once, strictly bounding memory without collapsing every visitor
/// into a single bucket.
const OVERFLOW_SHARDS: usize = 1_024;

fn overflow_shard_key(state: &RandomState, ip: &str) -> String {
    let shard = (state.hash_one(ip) as usize) % OVERFLOW_SHARDS;
    format!("overflow:{shard}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowChallenge {
    pub token: String,
    pub difficulty: u32,
}

fn hmac_key() -> &'static hmac::Key {
    static KEY: OnceLock<hmac::Key> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut raw = [0u8; 32];
        crate::util::fill_random(&mut raw);
        hmac::Key::new(hmac::HMAC_SHA256, &raw)
    })
}

fn build_hmac_msg(slug: &str, client_ip: &str, payload_hex: &str) -> Vec<u8> {
    let extra = if client_ip.is_empty() {
        0
    } else {
        1 + client_ip.len()
    };
    let mut msg = Vec::with_capacity(slug.len() + extra + 1 + payload_hex.len());
    msg.extend_from_slice(slug.as_bytes());
    if !client_ip.is_empty() {
        msg.push(0);
        msg.extend_from_slice(client_ip.as_bytes());
    }
    msg.push(b':');
    msg.extend_from_slice(payload_hex.as_bytes());
    msg
}

fn sign_bound(slug: &str, client_ip: &str, payload_hex: &str) -> String {
    let msg = build_hmac_msg(slug, client_ip, payload_hex);
    let tag = hmac::sign(hmac_key(), &msg);
    hex::encode(tag.as_ref())
}

fn issue_bound_at(slug: &str, client_ip: &str, now: i64, difficulty: u32) -> PowChallenge {
    let expiry = now.saturating_add(CHALLENGE_LIFETIME_SECS).max(0) as u64;
    let mut payload = Vec::with_capacity(24);
    payload.extend_from_slice(&expiry.to_be_bytes());
    payload.extend_from_slice(&(difficulty as u16).to_be_bytes());
    let mut random = [0u8; 14];
    crate::util::fill_random(&mut random);
    payload.extend_from_slice(&random);
    let payload_hex = hex::encode(&payload);
    let signature = sign_bound(slug, client_ip, &payload_hex);
    PowChallenge {
        token: format!("{payload_hex}.{signature}"),
        difficulty,
    }
}

fn issue_at(slug: &str, now: i64, difficulty: u32) -> PowChallenge {
    issue_bound_at(slug, "", now, difficulty)
}

/// Issue a fresh signed challenge for this payment link at the base difficulty.
pub fn issue(slug: &str, now: i64) -> PowChallenge {
    issue_at(slug, now, DIFFICULTY_BITS)
}

/// Issue a fresh signed challenge for this payment link at an adaptive
/// difficulty (clamped to `[DIFFICULTY_BITS, HIGH_PRESSURE_DIFFICULTY_BITS]`).
pub fn issue_with_difficulty(slug: &str, now: i64, difficulty: u32) -> PowChallenge {
    issue_at(
        slug,
        now,
        difficulty.clamp(DIFFICULTY_BITS, HIGH_PRESSURE_DIFFICULTY_BITS),
    )
}

/// Issue a fresh signed challenge bound to both `slug` and the normalized
/// `client_ip` so pre-fetched challenges cannot be replayed from other IPs.
pub fn issue_for_client(slug: &str, client_ip: &str, now: i64, difficulty: u32) -> PowChallenge {
    issue_bound_at(
        slug,
        client_ip,
        now,
        difficulty.clamp(DIFFICULTY_BITS, HIGH_PRESSURE_DIFFICULTY_BITS),
    )
}

#[derive(Default)]
struct UsedChallenges {
    set: HashSet<[u8; 24]>,
    by_expiry: BinaryHeap<Reverse<(u64, [u8; 24])>>,
}

impl UsedChallenges {
    /// Pop genuinely expired entries in O(log n) amortized per inserted challenge
    /// (zero full-map O(n) scans at capacity).
    fn evict_expired(&mut self, now_u64: u64) {
        while let Some(&Reverse((exp, key))) = self.by_expiry.peek() {
            if exp > now_u64 {
                break;
            }
            self.by_expiry.pop();
            self.set.remove(&key);
        }
    }

    fn record(&mut self, payload: [u8; 24], expiry: u64, now_u64: u64) -> bool {
        self.evict_expired(now_u64);
        if self.set.contains(&payload) {
            return false;
        }
        // Strict single-use: every entry remaining in `set` after `evict_expired`
        // is still live (`exp > now_u64`), so refuse rather than evicting live
        // entries and allowing replay within the challenge lifetime.
        if self.set.len() >= MAX_USED_CHALLENGES {
            return false;
        }
        self.set.insert(payload);
        self.by_expiry.push(Reverse((expiry, payload)));
        true
    }
}

fn used_challenges() -> &'static Mutex<UsedChallenges> {
    static USED: OnceLock<Mutex<UsedChallenges>> = OnceLock::new();
    USED.get_or_init(|| Mutex::new(UsedChallenges::default()))
}

/// Detailed outcome of verifying a Pay Page proof-of-work submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyOutcome {
    Valid,
    Expired,
    Invalid,
}

/// Check a submitted challenge + nonce and consume the challenge once.
pub fn verify(slug: &str, token: &str, nonce: &str, now: i64) -> bool {
    verify_outcome(slug, token, nonce, now) == VerifyOutcome::Valid
}

/// Like [`verify`], distinguishing an expired challenge from an invalid or
/// incomplete submission so the UI can show accurate recovery guidance.
pub fn verify_outcome(slug: &str, token: &str, nonce: &str, now: i64) -> VerifyOutcome {
    verify_outcome_bound(slug, "", token, nonce, now, 1)
}

/// Like [`verify_outcome`], binding the challenge HMAC to `client_ip` and
/// enforcing a difficulty floor (`max(DIFFICULTY_BITS, required_difficulty - 2)`)
/// so bots cannot harvest 14-bit challenges before 18-bit escalation hits while
/// still granting real buyers a 1-tier grace band when pool pressure rises.
pub fn verify_outcome_for_client(
    slug: &str,
    client_ip: &str,
    token: &str,
    nonce: &str,
    now: i64,
    required_difficulty: u32,
) -> VerifyOutcome {
    let min_difficulty = required_difficulty.saturating_sub(2).max(DIFFICULTY_BITS);
    verify_outcome_bound(slug, client_ip, token, nonce, now, min_difficulty)
}

fn verify_outcome_bound(
    slug: &str,
    client_ip: &str,
    token: &str,
    nonce: &str,
    now: i64,
    min_difficulty: u32,
) -> VerifyOutcome {
    let Some((payload_hex, signature_hex)) = token.split_once('.') else {
        return VerifyOutcome::Invalid;
    };
    if payload_hex.len() > 128 || signature_hex.len() != 64 {
        return VerifyOutcome::Invalid;
    }
    if nonce.is_empty() || nonce.len() > 20 || !nonce.bytes().all(|b| b.is_ascii_digit()) {
        return VerifyOutcome::Invalid;
    }
    let Ok(payload_vec) = hex::decode(payload_hex) else {
        return VerifyOutcome::Invalid;
    };
    let Ok(payload): Result<[u8; 24], _> = payload_vec.try_into() else {
        return VerifyOutcome::Invalid;
    };
    let Ok(signature) = hex::decode(signature_hex) else {
        return VerifyOutcome::Invalid;
    };
    let msg = build_hmac_msg(slug, client_ip, payload_hex);
    if hmac::verify(hmac_key(), &msg, &signature).is_err() {
        return VerifyOutcome::Invalid;
    }
    let expiry = u64::from_be_bytes(payload[..8].try_into().unwrap());
    let now_u64 = now.max(0) as u64;
    if expiry <= now_u64 {
        return VerifyOutcome::Expired;
    }
    if expiry > now_u64.saturating_add(CHALLENGE_FUTURE_SLACK_SECS as u64) {
        return VerifyOutcome::Invalid;
    }
    let difficulty = u32::from(u16::from_be_bytes(payload[8..10].try_into().unwrap()));
    if difficulty == 0 || difficulty > 32 || difficulty < min_difficulty {
        return VerifyOutcome::Invalid;
    }
    let mut input = Vec::with_capacity(token.len() + 1 + nonce.len());
    input.extend_from_slice(token.as_bytes());
    input.push(b':');
    input.extend_from_slice(nonce.as_bytes());
    let digest = Sha256::digest(&input);
    if !leading_zero_bits_ok(&digest, difficulty) {
        return VerifyOutcome::Invalid;
    }

    let mut used = used_challenges().lock().unwrap_or_else(|e| e.into_inner());
    if !used.record(payload, expiry, now_u64) {
        return VerifyOutcome::Invalid;
    }
    VerifyOutcome::Valid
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

#[derive(Default)]
struct AttemptState {
    map: HashMap<String, (i64, u32)>,
    last_prune: Option<i64>,
}

#[derive(Default)]
struct OpenByIpState {
    map: HashMap<String, Vec<(String, i64)>>,
    in_flight: HashMap<String, usize>,
    last_prune: Option<i64>,
}

/// Waitlist PoW thresholds (30% / 50% / 75% of per-link 500 and global 5,000 caps).
const WAITLIST_LINK_LOW_THRESHOLD: i64 = 150;
const WAITLIST_LINK_MEDIUM_THRESHOLD: i64 = 250;
const WAITLIST_LINK_HIGH_THRESHOLD: i64 = 375;
const WAITLIST_TOTAL_LOW_THRESHOLD: i64 = 1_500;
const WAITLIST_TOTAL_MEDIUM_THRESHOLD: i64 = 2_500;
const WAITLIST_TOTAL_HIGH_THRESHOLD: i64 = 3_750;

/// RAII reservation of one in-flight Pay Page invoice creation for a client IP
/// bucket, ensuring concurrent bursts from one IP cannot race past
/// `MAX_OPEN_INVOICES_PER_IP`.
pub struct InFlightIpGuard {
    state: Arc<Mutex<OpenByIpState>>,
    key: String,
    released: bool,
}

impl Drop for InFlightIpGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = guard.in_flight.get_mut(&self.key) {
            if *count <= 1 {
                guard.in_flight.remove(&self.key);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Per-server attempt counter, post-PoW global create/waitlist limiters, and
/// per-IP open-invoice & in-flight tracker for public Pay Pages.
#[derive(Clone)]
pub struct PowTracker {
    hash_state: Arc<RandomState>,
    attempts: Arc<Mutex<AttemptState>>,
    global_create: Arc<crate::ratelimit::SmoothLimiter>,
    global_waitlist: Arc<crate::ratelimit::SmoothLimiter>,
    open_by_ip: Arc<Mutex<OpenByIpState>>,
}

impl Default for PowTracker {
    fn default() -> Self {
        Self {
            hash_state: Arc::new(RandomState::new()),
            attempts: Arc::new(Mutex::new(AttemptState::default())),
            global_create: Arc::new(crate::ratelimit::SmoothLimiter::new_global(
                crate::pay_links::CREATE_GLOBAL_PER_MINUTE,
            )),
            global_waitlist: Arc::new(crate::ratelimit::SmoothLimiter::new_global(
                crate::pay_links::WAITLIST_GLOBAL_PER_MINUTE,
            )),
            open_by_ip: Arc::new(Mutex::new(OpenByIpState::default())),
        }
    }
}

impl PowTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Global Pay Page invoice-creation quota (`CREATE_GLOBAL_PER_MINUTE`),
    /// enforced inside `POST /pay/{slug}` and `POST /pay/cart` ONLY after valid
    /// active slug/cart resolution and PoW verification so unauthenticated junk
    /// or failed-PoW probes cannot starve legitimate buyers.
    pub fn allow_global_create(&self) -> bool {
        self.global_create.allow("global")
    }

    /// Global Pay Page waitlist-signup quota (`WAITLIST_GLOBAL_PER_MINUTE`),
    /// enforced inside `POST /pay/{slug}/waitlist` ONLY after valid slug,
    /// availability, contact, and PoW checks succeed.
    pub fn allow_global_waitlist(&self) -> bool {
        self.global_waitlist.allow("global")
    }

    fn open_bucket_key(&self, state: &OpenByIpState, ip: &str) -> String {
        if state.map.contains_key(ip)
            || state.in_flight.contains_key(ip)
            || state.map.len().max(state.in_flight.len()) < MAX_TRACKED_CLIENTS
        {
            ip.to_string()
        } else {
            overflow_shard_key(&self.hash_state, ip)
        }
    }

    fn insert_open_invoice_locked(
        &self,
        state: &mut OpenByIpState,
        ip: &str,
        invoice_id: String,
        expires_at: i64,
        now: i64,
    ) {
        if state.map.len() >= MAX_TRACKED_CLIENTS
            && state
                .last_prune
                .is_none_or(|prev| now < prev || now.saturating_sub(prev) >= PRUNE_INTERVAL_SECS)
        {
            state.last_prune = Some(now);
            state.map.retain(|_, entries| {
                entries.retain(|(_, exp)| *exp > now);
                !entries.is_empty()
            });
        }
        let key = self.open_bucket_key(state, ip);
        let entries = state.map.entry(key).or_default();
        entries.retain(|(_, exp)| *exp > now);
        if !entries.iter().any(|(id, _)| id == &invoice_id) {
            // Keep vector strictly bounded even in an overflow shard.
            let cap = crate::pay_links::MAX_OPEN_INVOICES_PER_IP.saturating_mul(2);
            if entries.len() >= cap {
                entries.remove(0);
            }
            entries.push((invoice_id, expires_at));
        }
    }

    /// Candidate unexpired Pay Page invoice IDs tracked for `ip` in memory.
    pub fn candidate_open_invoice_ids(&self, ip: &str, now: i64) -> Vec<String> {
        let mut state = self.open_by_ip.lock().unwrap_or_else(|e| e.into_inner());
        let key = if state.map.contains_key(ip) {
            ip.to_string()
        } else if state.map.len() >= MAX_TRACKED_CLIENTS {
            overflow_shard_key(&self.hash_state, ip)
        } else {
            return Vec::new();
        };
        if let Some(entries) = state.map.get_mut(&key) {
            entries.retain(|(_, exp)| *exp > now);
            let out: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
            if entries.is_empty() {
                state.map.remove(&key);
            }
            out
        } else {
            Vec::new()
        }
    }

    /// Reconcile `ip`'s tracked open invoice IDs using the `checked_candidates`
    /// snapshot that SQLite verified, removing ONLY expired IDs or checked IDs
    /// that SQLite confirmed are no longer open — so an overlapping request's
    /// newly created invoice is never wiped.
    pub fn reconcile_open_invoice_ids(
        &self,
        ip: &str,
        checked_candidates: &[String],
        still_open: &[String],
        now: i64,
    ) {
        if checked_candidates.is_empty() {
            return;
        }
        let mut state = self.open_by_ip.lock().unwrap_or_else(|e| e.into_inner());
        let key = if state.map.contains_key(ip) {
            ip.to_string()
        } else if state.map.len() >= MAX_TRACKED_CLIENTS {
            overflow_shard_key(&self.hash_state, ip)
        } else {
            return;
        };
        if let Some(entries) = state.map.get_mut(&key) {
            entries.retain(|(id, exp)| {
                *exp > now
                    && (!checked_candidates.iter().any(|c| c == id)
                        || still_open.iter().any(|s| s == id))
            });
            if entries.is_empty() {
                state.map.remove(&key);
            }
        }
    }

    /// Legacy helper kept for existing unit tests; reconciles every currently
    /// tracked ID for `ip` against `still_open`.
    pub fn retain_open_invoice_ids(&self, ip: &str, still_open: &[String], now: i64) {
        let checked = self.candidate_open_invoice_ids(ip, now);
        self.reconcile_open_invoice_ids(ip, &checked, still_open, now);
    }

    /// Record a newly created open Pay Page invoice for `ip`.
    pub fn record_open_invoice(&self, ip: &str, invoice_id: String, expires_at: i64, now: i64) {
        let mut state = self.open_by_ip.lock().unwrap_or_else(|e| e.into_inner());
        self.insert_open_invoice_locked(&mut state, ip, invoice_id, expires_at, now);
    }

    /// Atomically promote an in-flight reservation into a tracked open invoice
    /// under the same mutex so there is neither a double-count window nor a
    /// gap between releasing `in_flight` and recording the new `invoice_id`.
    pub fn commit_open_invoice(
        &self,
        mut guard: InFlightIpGuard,
        ip: &str,
        invoice_id: String,
        expires_at: i64,
        now: i64,
    ) {
        let mut state = self.open_by_ip.lock().unwrap_or_else(|e| e.into_inner());
        self.insert_open_invoice_locked(&mut state, ip, invoice_id, expires_at, now);
        if let Some(count) = state.in_flight.get_mut(&guard.key) {
            if *count <= 1 {
                state.in_flight.remove(&guard.key);
            } else {
                *count -= 1;
            }
        }
        guard.released = true;
    }

    /// Atomically reserve an in-flight open-invoice slot for `ip` (rejecting
    /// with `None` if `max(confirmed_open, live_tracked_open) + in_flight >= max_open`)
    /// AND evaluate then increment the per-IP attempt counter so concurrent
    /// bursts from one IP cannot race past `MAX_OPEN_INVOICES_PER_IP` or
    /// `IP_ATTEMPTS_BEFORE_POW`.
    pub fn try_claim_create_turn(
        &self,
        ip: &str,
        confirmed_open: usize,
        max_open: usize,
        open_invoices: i64,
        open_for_link: i64,
        now: i64,
    ) -> Option<(InFlightIpGuard, Option<u32>)> {
        let guard = {
            let mut state = self.open_by_ip.lock().unwrap_or_else(|e| e.into_inner());
            let key = self.open_bucket_key(&state, ip);
            let tracked_open = if let Some(entries) = state.map.get_mut(&key) {
                entries.retain(|(_, exp)| *exp > now);
                let len = entries.len();
                if len == 0 {
                    state.map.remove(&key);
                }
                len
            } else {
                0
            };
            let current = state.in_flight.get(&key).copied().unwrap_or(0);
            if confirmed_open.max(tracked_open).saturating_add(current) >= max_open {
                return None;
            }
            state.in_flight.insert(key.clone(), current + 1);
            InFlightIpGuard {
                state: Arc::clone(&self.open_by_ip),
                key,
                released: false,
            }
        };
        let required_bits =
            self.check_and_note_attempt_for_link(ip, open_invoices, open_for_link, now);
        Some((guard, required_bits))
    }

    fn recent_attempts_locked(&self, state: &AttemptState, ip: &str, now: i64) -> u32 {
        if let Some((start, count)) = state.map.get(ip) {
            return if now.saturating_sub(*start) < ATTEMPT_WINDOW_SECS {
                *count
            } else {
                0
            };
        }
        if state.map.len() >= MAX_TRACKED_CLIENTS {
            let shard = overflow_shard_key(&self.hash_state, ip);
            if let Some((start, count)) = state.map.get(&shard) {
                return if now.saturating_sub(*start) < ATTEMPT_WINDOW_SECS {
                    *count
                } else {
                    0
                };
            }
        }
        0
    }

    fn bump_attempt_locked(&self, state: &mut AttemptState, ip: &str, now: i64) {
        if state.map.len() >= MAX_TRACKED_CLIENTS
            && state
                .last_prune
                .is_none_or(|prev| now < prev || now.saturating_sub(prev) >= PRUNE_INTERVAL_SECS)
        {
            state.last_prune = Some(now);
            state
                .map
                .retain(|_, (start, _)| now.saturating_sub(*start) < ATTEMPT_WINDOW_SECS);
        }
        if let Some(entry) = state.map.get_mut(ip) {
            if now.saturating_sub(entry.0) >= ATTEMPT_WINDOW_SECS {
                *entry = (now, 0);
            }
            entry.1 = entry.1.saturating_add(1);
            return;
        }
        let bucket = if state.map.len() >= MAX_TRACKED_CLIENTS {
            overflow_shard_key(&self.hash_state, ip)
        } else {
            ip.to_string()
        };
        let entry = state.map.entry(bucket).or_insert((now, 0));
        if now.saturating_sub(entry.0) >= ATTEMPT_WINDOW_SECS {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
    }

    fn recent_attempts(&self, ip: &str, now: i64) -> u32 {
        let state = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        self.recent_attempts_locked(&state, ip, now)
    }

    /// Count one Pay Page POST attempt for this client.
    pub fn note_attempt(&self, ip: &str, now: i64) {
        let mut state = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        self.bump_attempt_locked(&mut state, ip, now);
    }

    fn difficulty_from_counts(
        attempts: u32,
        open_invoices: i64,
        open_for_link: i64,
    ) -> Option<u32> {
        if open_invoices >= OPEN_INVOICE_HIGH_THRESHOLD
            || open_for_link >= PER_LINK_HIGH_THRESHOLD
            || attempts >= IP_ATTEMPTS_HIGH_POW
        {
            Some(HIGH_PRESSURE_DIFFICULTY_BITS)
        } else if open_invoices >= OPEN_INVOICE_MEDIUM_THRESHOLD
            || open_for_link >= PER_LINK_MEDIUM_THRESHOLD
            || attempts >= IP_ATTEMPTS_MEDIUM_POW
        {
            Some(MEDIUM_PRESSURE_DIFFICULTY_BITS)
        } else if open_invoices >= OPEN_INVOICE_THRESHOLD
            || open_for_link >= PER_LINK_OPEN_THRESHOLD
            || attempts >= IP_ATTEMPTS_BEFORE_POW
        {
            Some(DIFFICULTY_BITS)
        } else {
            None
        }
    }

    fn difficulty_from_waitlist(
        attempts: u32,
        link_waitlist: i64,
        total_waitlist: i64,
    ) -> Option<u32> {
        if link_waitlist >= WAITLIST_LINK_HIGH_THRESHOLD
            || total_waitlist >= WAITLIST_TOTAL_HIGH_THRESHOLD
            || attempts >= IP_ATTEMPTS_HIGH_POW
        {
            Some(HIGH_PRESSURE_DIFFICULTY_BITS)
        } else if link_waitlist >= WAITLIST_LINK_MEDIUM_THRESHOLD
            || total_waitlist >= WAITLIST_TOTAL_MEDIUM_THRESHOLD
            || attempts >= IP_ATTEMPTS_MEDIUM_POW
        {
            Some(MEDIUM_PRESSURE_DIFFICULTY_BITS)
        } else if link_waitlist >= WAITLIST_LINK_LOW_THRESHOLD
            || total_waitlist >= WAITLIST_TOTAL_LOW_THRESHOLD
            || attempts >= IP_ATTEMPTS_BEFORE_POW
        {
            Some(DIFFICULTY_BITS)
        } else {
            None
        }
    }

    fn check_and_note_attempt_for_link(
        &self,
        ip: &str,
        open_invoices: i64,
        open_for_link: i64,
        now: i64,
    ) -> Option<u32> {
        let mut state = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        let attempts = self.recent_attempts_locked(&state, ip, now);
        let diff = Self::difficulty_from_counts(attempts, open_invoices, open_for_link);
        self.bump_attempt_locked(&mut state, ip, now);
        diff
    }

    /// Atomically evaluate waitlist PoW difficulty and increment the client's
    /// attempt counter so concurrent bursts cannot skip waitlist PoW.
    pub fn check_and_note_waitlist_attempt(
        &self,
        ip: &str,
        link_waitlist: i64,
        total_waitlist: i64,
        now: i64,
    ) -> Option<u32> {
        let mut state = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        let attempts = self.recent_attempts_locked(&state, ip, now);
        let diff = Self::difficulty_from_waitlist(attempts, link_waitlist, total_waitlist);
        self.bump_attempt_locked(&mut state, ip, now);
        diff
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
        self.difficulty_for_link(ip, open_invoices, open_for_link, now)
            .is_some()
    }

    /// Adaptive PoW difficulty (`None` = no PoW needed; `Some(14 | 16 | 18)`
    /// escalating with global pool, per-link pool, or per-IP attempt pressure).
    pub fn difficulty_for_link(
        &self,
        ip: &str,
        open_invoices: i64,
        open_for_link: i64,
        now: i64,
    ) -> Option<u32> {
        let attempts = self.recent_attempts(ip, now);
        Self::difficulty_from_counts(attempts, open_invoices, open_for_link)
    }

    /// Adaptive PoW difficulty for waitlist signups, driven by per-link and
    /// global waitlist saturation rather than open invoice counts (which are
    /// normally zero on scheduled drops and sold-out items).
    pub fn difficulty_for_waitlist(
        &self,
        ip: &str,
        link_waitlist: i64,
        total_waitlist: i64,
        now: i64,
    ) -> Option<u32> {
        let attempts = self.recent_attempts(ip, now);
        Self::difficulty_from_waitlist(attempts, link_waitlist, total_waitlist)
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
        assert!(!verify(
            "coffee",
            &other.token,
            &nonce2,
            now + CHALLENGE_LIFETIME_SECS + 1
        ));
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

    #[test]
    fn flood_of_20k_unique_ips_stays_bounded_fast_and_preserves_pow_policy() {
        let tracker = PowTracker::new();
        let now = 1_700_000_000i64;

        // An existing visitor keeps its own dedicated slot even during a flood.
        tracker.note_attempt("early_visitor", now);
        assert!(!tracker.needs_challenge("early_visitor", 0, now));

        let started = std::time::Instant::now();
        for i in 0..20_000 {
            tracker.note_attempt(&format!("198.51.{}.{}", (i / 256) % 256, i % 256), now);
        }
        let elapsed = started.elapsed();

        let table_len = tracker.attempts.lock().unwrap().map.len();
        assert!(
            table_len <= MAX_TRACKED_CLIENTS + OVERFLOW_SHARDS,
            "PowTracker table grew past hard cap: {table_len}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "20k unique flood IPs should complete in amortized O(1), took {elapsed:?}"
        );

        // Existing visitor is still tracked accurately and triggers PoW at threshold.
        assert!(!tracker.needs_challenge("early_visitor", 0, now));
        for _ in 1..IP_ATTEMPTS_BEFORE_POW {
            tracker.note_attempt("early_visitor", now);
        }
        assert!(tracker.needs_challenge("early_visitor", 0, now));

        // Once the attempt window passes, a single prune sweep clears expired flood entries.
        tracker.note_attempt("after_window", now + ATTEMPT_WINDOW_SECS);
        assert_eq!(tracker.attempts.lock().unwrap().map.len(), 1);

        // Overflow sharding isolates one overflowing attacker from fresh visitors.
        let sharded = PowTracker::new();
        for i in 0..MAX_TRACKED_CLIENTS {
            sharded.note_attempt(&format!("seed_{i}"), now);
        }
        for _ in 0..IP_ATTEMPTS_BEFORE_POW {
            sharded.note_attempt("overflow_attacker", now);
        }
        assert!(sharded.needs_challenge("overflow_attacker", 0, now));
        let unchallenged = (0..32)
            .filter(|i| !sharded.needs_challenge(&format!("fresh_visitor_{i}"), 0, now))
            .count();
        assert!(
            unchallenged >= 28,
            "expected almost all fresh visitors to avoid the attacker's overflow shard, got {unchallenged}/32"
        );
    }

    #[test]
    fn verify_enforces_nonce_timestamp_and_difficulty_boundaries() {
        fn solve_with(ch: &PowChallenge, mut make_nonce: impl FnMut(u64) -> String) -> String {
            for i in 0u64.. {
                let nonce = make_nonce(i);
                let input = format!("{}:{nonce}", ch.token);
                if leading_zero_bits_ok(&Sha256::digest(input.as_bytes()), ch.difficulty) {
                    return nonce;
                }
            }
            unreachable!()
        }

        let now = 1_700_000_000i64;

        // Exact 20-digit nonce is accepted.
        let ch20 = issue_at("coffee", now, 4);
        let nonce20 = solve_with(&ch20, |i| {
            format!("{:020}", 10_000_000_000_000_000_000u128 + u128::from(i))
        });
        assert_eq!(nonce20.len(), 20);
        assert!(verify("coffee", &ch20.token, &nonce20, now));

        // 21-digit numeric nonce is refused even with valid PoW digest.
        let ch21 = issue_at("coffee", now, 4);
        let nonce21 = solve_with(&ch21, |i| {
            format!("{:021}", 100_000_000_000_000_000_000u128 + u128::from(i))
        });
        assert_eq!(nonce21.len(), 21);
        assert!(!verify("coffee", &ch21.token, &nonce21, now));

        // Non-digit short nonce is refused even with valid PoW digest.
        let ch_alpha = issue_at("coffee", now, 4);
        let nonce_alpha = solve_with(&ch_alpha, |i| format!("a{i}"));
        assert!(!verify("coffee", &ch_alpha.token, &nonce_alpha, now));

        // Empty nonce is refused even when `token:` itself satisfies the leading-zero check.
        let ch_empty = loop {
            let candidate = issue_at("coffee", now, 1);
            let input = format!("{}:", candidate.token);
            if leading_zero_bits_ok(&Sha256::digest(input.as_bytes()), 1) {
                break candidate;
            }
        };
        assert!(!verify("coffee", &ch_empty.token, "", now));

        // Exact expiry and future-slack boundaries.
        let ch_exp = issue_at("coffee", now, 4);
        let nonce_exp = solve(&ch_exp, 0);
        let expiry = now + CHALLENGE_LIFETIME_SECS;
        assert!(!verify("coffee", &ch_exp.token, &nonce_exp, expiry));
        assert!(!verify(
            "coffee",
            &ch_exp.token,
            &nonce_exp,
            expiry - CHALLENGE_FUTURE_SLACK_SECS - 1
        ));
        assert!(!verify(
            "coffee",
            &ch_exp.token,
            &nonce_exp,
            expiry - CHALLENGE_FUTURE_SLACK_SECS - 2
        ));
        assert!(verify(
            "coffee",
            &ch_exp.token,
            &nonce_exp,
            expiry - CHALLENGE_FUTURE_SLACK_SECS
        ));

        let ch_last_sec = issue_at("coffee", now, 4);
        let nonce_last_sec = solve(&ch_last_sec, 0);
        assert!(verify(
            "coffee",
            &ch_last_sec.token,
            &nonce_last_sec,
            expiry - 1
        ));

        // Difficulty 0 (trivial hash) and > 32 are rejected.
        let ch_zero = issue_at("coffee", now, 0);
        assert!(!verify("coffee", &ch_zero.token, "0", now));
        let ch_over = issue_at("coffee", now, 33);
        assert!(!verify("coffee", &ch_over.token, "0", now));

        // verify_outcome distinguishes Expired from Invalid and Valid.
        let ch_out = issue_at("coffee", now, 4);
        let nonce_out = solve(&ch_out, 0);
        assert_eq!(
            verify_outcome(
                "coffee",
                &ch_out.token,
                &nonce_out,
                now + CHALLENGE_LIFETIME_SECS
            ),
            VerifyOutcome::Expired
        );
        assert_eq!(
            verify_outcome("coffee", &ch_out.token, "bad", now),
            VerifyOutcome::Invalid
        );
        assert_eq!(
            verify_outcome("coffee", &ch_out.token, &nonce_out, now + 1),
            VerifyOutcome::Valid
        );
    }

    #[test]
    fn adaptive_difficulty_and_per_ip_open_tracking() {
        let now = 50_000;
        let tracker = PowTracker::new();
        assert_eq!(tracker.difficulty_for_link("ip1", 0, 0, now), None);
        assert_eq!(
            tracker.difficulty_for_link("ip1", OPEN_INVOICE_THRESHOLD, 0, now),
            Some(DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_link("ip1", OPEN_INVOICE_MEDIUM_THRESHOLD, 0, now),
            Some(MEDIUM_PRESSURE_DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_link("ip1", OPEN_INVOICE_HIGH_THRESHOLD, 0, now),
            Some(HIGH_PRESSURE_DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_link("ip1", 0, PER_LINK_MEDIUM_THRESHOLD, now),
            Some(MEDIUM_PRESSURE_DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_link("ip1", 0, PER_LINK_HIGH_THRESHOLD, now),
            Some(HIGH_PRESSURE_DIFFICULTY_BITS)
        );

        let clamped = issue_with_difficulty("coffee", now, 30);
        assert_eq!(clamped.difficulty, HIGH_PRESSURE_DIFFICULTY_BITS);

        tracker.record_open_invoice("ip1", "inv_1".into(), now + 900, now);
        tracker.record_open_invoice("ip1", "inv_2".into(), now + 900, now);
        assert_eq!(
            tracker.candidate_open_invoice_ids("ip1", now),
            vec!["inv_1", "inv_2"]
        );
        tracker.retain_open_invoice_ids("ip1", &["inv_2".into()], now);
        assert_eq!(
            tracker.candidate_open_invoice_ids("ip1", now),
            vec!["inv_2"]
        );
        assert!(tracker
            .candidate_open_invoice_ids("ip1", now + 901)
            .is_empty());
    }

    #[test]
    fn ip_bound_pow_rejects_cross_ip_replay_and_low_difficulty_hoarding() {
        let now = 80_000;
        let ch14 = issue_for_client("coffee", "203.0.113.10", now, DIFFICULTY_BITS);
        let nonce14 = solve(&ch14, 0);
        // Wrong IP cannot verify a challenge issued to another IP.
        assert_eq!(
            verify_outcome_for_client(
                "coffee",
                "203.0.113.11",
                &ch14.token,
                &nonce14,
                now + 1,
                DIFFICULTY_BITS,
            ),
            VerifyOutcome::Invalid
        );
        // A 14-bit challenge is rejected when required difficulty escalated to 18 bits
        // (floor is 18 - 2 = 16 bits).
        assert_eq!(
            verify_outcome_for_client(
                "coffee",
                "203.0.113.10",
                &ch14.token,
                &nonce14,
                now + 1,
                HIGH_PRESSURE_DIFFICULTY_BITS,
            ),
            VerifyOutcome::Invalid
        );
        // Same 14-bit challenge still passes under 16-bit medium escalation (1-tier grace)
        // and from the matching IP.
        assert_eq!(
            verify_outcome_for_client(
                "coffee",
                "203.0.113.10",
                &ch14.token,
                &nonce14,
                now + 1,
                MEDIUM_PRESSURE_DIFFICULTY_BITS,
            ),
            VerifyOutcome::Valid
        );
        // Single-use still enforced after success.
        assert_eq!(
            verify_outcome_for_client(
                "coffee",
                "203.0.113.10",
                &ch14.token,
                &nonce14,
                now + 2,
                DIFFICULTY_BITS,
            ),
            VerifyOutcome::Invalid
        );
    }

    #[test]
    fn reconcile_preserves_concurrent_new_invoices_and_inflight_caps_burst() {
        let now = 90_000;
        let tracker = PowTracker::new();
        tracker.record_open_invoice("ip1", "inv_old".into(), now + 900, now);
        // Overlapping request snapshotted only `inv_old` before another request created `inv_new`.
        let snapshot = vec!["inv_old".to_string()];
        tracker.record_open_invoice("ip1", "inv_new".into(), now + 900, now);
        // SQLite confirms `inv_old` is closed -> reconcile removes ONLY `inv_old`, preserving `inv_new`.
        tracker.reconcile_open_invoice_ids("ip1", &snapshot, &[], now);
        assert_eq!(
            tracker.candidate_open_invoice_ids("ip1", now),
            vec!["inv_new"]
        );

        // With 1 live invoice already tracked (`inv_new`) and max_open = 3, only 2 more
        // concurrent claims can proceed; a 3rd concurrent claim is rejected with None.
        let (g1, d1) = tracker
            .try_claim_create_turn("ip1", 1, 3, 0, 0, now)
            .expect("2nd slot");
        assert_eq!(d1, None);
        let (g2, d2) = tracker
            .try_claim_create_turn("ip1", 1, 3, 0, 0, now)
            .expect("3rd slot");
        assert_eq!(d2, None);
        assert!(
            tracker
                .try_claim_create_turn("ip1", 1, 3, 0, 0, now)
                .is_none(),
            "4th concurrent turn must be rejected before wallet/DB creation"
        );
        // Promoting g1 atomically moves it from in_flight to tracked open without
        // opening a gap for an overlapping request with stale confirmed_open = 0.
        tracker.commit_open_invoice(g1, "ip1", "inv_2".into(), now + 900, now);
        assert!(
            tracker
                .try_claim_create_turn("ip1", 0, 3, 0, 0, now)
                .is_none(),
            "tracked_open (2) + remaining in_flight (1) == 3 must still block stale burst"
        );
        // Dropping g2 without committing (failed request) frees one slot.
        drop(g2);
        let (_g3, d3) = tracker
            .try_claim_create_turn("ip1", 2, 3, 0, 0, now)
            .expect("freed slot");
        assert_eq!(d3, None);
    }

    #[test]
    fn waitlist_pow_scales_with_waitlist_counts_and_global_quota_caps() {
        let now = 100_000;
        let tracker = PowTracker::new();
        assert_eq!(tracker.difficulty_for_waitlist("ip_w", 0, 0, now), None);
        assert_eq!(
            tracker.difficulty_for_waitlist("ip_w", WAITLIST_LINK_LOW_THRESHOLD, 0, now),
            Some(DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_waitlist("ip_w", WAITLIST_LINK_MEDIUM_THRESHOLD, 0, now),
            Some(MEDIUM_PRESSURE_DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_waitlist("ip_w", WAITLIST_LINK_HIGH_THRESHOLD, 0, now),
            Some(HIGH_PRESSURE_DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_waitlist("ip_w", 0, WAITLIST_TOTAL_LOW_THRESHOLD, now),
            Some(DIFFICULTY_BITS)
        );
        assert_eq!(
            tracker.difficulty_for_waitlist("ip_w", 0, WAITLIST_TOTAL_HIGH_THRESHOLD, now),
            Some(HIGH_PRESSURE_DIFFICULTY_BITS)
        );
        // After IP_ATTEMPTS_BEFORE_POW attempts, waitlist requires PoW even at 0 rows.
        for _ in 0..IP_ATTEMPTS_BEFORE_POW {
            assert_eq!(
                tracker.check_and_note_waitlist_attempt("ip_w2", 0, 0, now),
                None
            );
        }
        assert_eq!(
            tracker.check_and_note_waitlist_attempt("ip_w2", 0, 0, now),
            Some(DIFFICULTY_BITS)
        );
        // Global waitlist quota admits up to WAITLIST_GLOBAL_PER_MINUTE and rejects beyond.
        for _ in 0..crate::pay_links::WAITLIST_GLOBAL_PER_MINUTE {
            assert!(tracker.allow_global_waitlist());
        }
        assert!(!tracker.allow_global_waitlist());
    }

    #[test]
    fn used_challenges_evicts_expired_in_expiry_order_and_preserves_strict_single_use_at_capacity()
    {
        let mut store = UsedChallenges::default();
        let now = 1_700_000_000u64;
        let soon_exp = now + 10;
        let later_exp = now + 600;
        for i in 0..MAX_USED_CHALLENGES {
            let mut key = [0u8; 24];
            key[..8].copy_from_slice(&(i as u64).to_be_bytes());
            let exp = if i < 100 { soon_exp } else { later_exp };
            assert!(store.record(key, exp, now));
        }
        assert_eq!(store.set.len(), MAX_USED_CHALLENGES);

        // At capacity with all entries still live: strict single-use refuses both
        // replays of existing live entries AND new entries (no live-entry eviction).
        let mut live_key = [0u8; 24];
        live_key[..8].copy_from_slice(&(100u64).to_be_bytes());
        assert!(
            !store.record(live_key, later_exp, now),
            "live entry must never be replayed"
        );
        let mut fresh = [0xffu8; 24];
        fresh[0] = 0x42;
        assert!(
            !store.record(fresh, later_exp, now),
            "at live capacity, table must refuse rather than evicting unexpired entries"
        );
        assert_eq!(store.set.len(), MAX_USED_CHALLENGES);

        // Once the first 100 entries expire, the min-expiry heap pops only them
        // in O(log n), freeing slots for fresh challenges while keeping live keys blocked.
        assert!(
            store.record(fresh, later_exp, soon_exp),
            "fresh challenge succeeds once expired entries pop from min-expiry heap"
        );
        assert!(
            !store.record(fresh, later_exp, soon_exp),
            "immediate replay of newly admitted challenge must be rejected"
        );
        assert!(
            !store.record(live_key, later_exp, soon_exp),
            "still-live entry from the later cohort must remain protected against replay"
        );
        assert_eq!(store.set.len(), MAX_USED_CHALLENGES - 100 + 1);
    }
}
