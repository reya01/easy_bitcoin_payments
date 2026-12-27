//! "Is a newer version out?" — for the admin page's update notice.
//!
//! EBP NEVER updates itself. This only reads the project's public releases
//! page (one anonymous GET, cached for hours, nothing about the merchant is
//! sent) so the admin page can say "Update available" and how to apply it.
//! Switch it off with `EBP_UPDATE_CHECK=false`.
//!
//! It also talks to the optional update helper (`scripts/update-helper.sh`)
//! through two folders: EBP drops a request in `/updates/inbox` after the owner
//! pressed a button on the Home tab, and reads the helper's answer in
//! `/updates/status` (mounted read-only). EBP never runs the update itself.

use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/reya01/easy_bitcoin_payments";
/// The newest releases, release candidates included (every release is one today).
const RELEASES_URL: &str =
    "https://api.github.com/repos/reya01/easy_bitcoin_payments/releases?per_page=20";
const OK_TTL: Duration = Duration::from_secs(3600);
const FAIL_TTL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Latest {
    pub version: String,
    pub url: String,
    /// The release title carries `[security]`.
    pub security: bool,
    /// A release candidate.
    pub prerelease: bool,
}

type Cache = Option<(Instant, Option<Latest>)>;
static CACHE: Mutex<Cache> = Mutex::new(None);

/// `major.minor.patch` (a leading `v` and any `-prerelease`/`+build` suffix
/// are ignored); `None` if it does not look like a version.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let core = s.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let v = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(v)
}

/// A version EBP will show or ask the helper for: `1.2.3` or `1.2.3-rc1`
/// (letters, digits and dots after the dash), at most 64 characters, an
/// optional leading `v`. The same rule as `VERSION_RE` in `scripts/update.sh`.
pub fn valid_version(s: &str) -> bool {
    let v = s.strip_prefix('v').unwrap_or(s);
    if v.is_empty() || v.len() > 64 {
        return false;
    }
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let nums: Vec<&str> = core.split('.').collect();
    if nums.len() != 3
        || nums
            .iter()
            .any(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    match pre {
        None => true,
        Some(p) => {
            !p.is_empty()
                && p.split('.')
                    .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric()))
        }
    }
}

/// Compare two versions the way `version_cmp` in `scripts/update.sh` does:
/// numbers first; a version with a `-something` part is older than the same
/// numbers without it; `rc10` is newer than `rc9`. `None` if either is not a
/// valid version.
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    if !valid_version(a) || !valid_version(b) {
        return None;
    }
    let (ca, cb) = (parse_version(a)?, parse_version(b)?);
    if ca != cb {
        return Some(ca.cmp(&cb));
    }
    let pre = |v: &str| {
        let v = v.strip_prefix('v').unwrap_or(v);
        v.split_once('-').map(|(_, p)| p.to_string())
    };
    match (pre(a), pre(b)) {
        (None, None) => Some(Ordering::Equal),
        (None, Some(_)) => Some(Ordering::Greater),
        (Some(_), None) => Some(Ordering::Less),
        (Some(pa), Some(pb)) => {
            let xa: Vec<&str> = pa.split('.').collect();
            let xb: Vec<&str> = pb.split('.').collect();
            for i in 0..xa.len().max(xb.len()) {
                let (sa, sb) = match (xa.get(i), xb.get(i)) {
                    (None, _) => return Some(Ordering::Less),
                    (_, None) => return Some(Ordering::Greater),
                    (Some(sa), Some(sb)) => (*sa, *sb),
                };
                let na = sa.bytes().all(|c| c.is_ascii_digit());
                let nb = sb.bytes().all(|c| c.is_ascii_digit());
                let o = match (na, nb) {
                    (true, true) => num(sa).cmp(&num(sb)),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => {
                        let wa = sa.trim_end_matches(|c: char| c.is_ascii_digit());
                        let wb = sb.trim_end_matches(|c: char| c.is_ascii_digit());
                        let da = &sa[wa.len()..];
                        let db = &sb[wb.len()..];
                        wa.cmp(wb).then(num(da).cmp(&num(db)))
                    }
                };
                if o != Ordering::Equal {
                    return Some(o);
                }
            }
            Some(Ordering::Equal)
        }
    }
}

fn num(s: &str) -> u64 {
    s.parse().unwrap_or(0)
}

/// Is `latest` newer than `current`? A release candidate (`0.1.0-rc1`) is
/// older than the final release with the same numbers (`0.1.0`) and older
/// than a later candidate (`0.1.0-rc2`).
pub fn is_newer(latest: &str, current: &str) -> bool {
    compare_versions(latest, current) == Some(Ordering::Greater)
}

/// Only github.com release pages are ever linked from the admin page.
fn safe_release_url(url: &str) -> bool {
    url.starts_with("https://github.com/")
}

pub fn parse_release(v: &Value) -> Option<Latest> {
    if v.get("draft").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let tag = v.get("tag_name")?.as_str()?;
    if !valid_version(tag) {
        return None;
    }
    let url = v.get("html_url")?.as_str()?;
    if !safe_release_url(url) {
        return None;
    }
    let title = v.get("name").and_then(Value::as_str).unwrap_or("");
    Some(Latest {
        version: tag.trim_start_matches('v').to_string(),
        url: url.to_string(),
        security: title.to_ascii_lowercase().contains("[security]"),
        prerelease: v.get("prerelease").and_then(Value::as_bool) == Some(true),
    })
}

/// The newest release in a GitHub releases list, by version (not by date).
pub fn newest_release(list: &Value) -> Option<Latest> {
    list.as_array()?
        .iter()
        .filter_map(parse_release)
        .max_by(|a, b| compare_versions(&a.version, &b.version).unwrap_or(Ordering::Equal))
}

const MAX_RELEASES_BODY_BYTES: usize = 2 * 1024 * 1024;

async fn fetch() -> Option<Latest> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("easy-bitcoin-payments-update-check")
        .build()
        .ok()?;
    let mut resp = client
        .get(RELEASES_URL)
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_RELEASES_BODY_BYTES as u64)
    {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > MAX_RELEASES_BODY_BYTES {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&buf).ok()?;
    newest_release(&body)
}

/// The newest published release, cached.
pub async fn latest() -> Option<Latest> {
    if let Ok(g) = CACHE.lock() {
        if let Some((at, value)) = g.as_ref() {
            let ttl = if value.is_some() { OK_TTL } else { FAIL_TTL };
            if at.elapsed() < ttl {
                return value.clone();
            }
        }
    }
    let value = fetch().await;
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((Instant::now(), value.clone()));
    }
    value
}

/// Which "how to update" text the admin page should show.
pub fn host_kind() -> &'static str {
    if std::env::var("RENDER").as_deref() == Ok("true") {
        "render"
    } else {
        "docker"
    }
}

// ---------------------------------------------------------------------------
// The update helper's two folders.

/// Where the helper's folders are mounted (`EBP_UPDATES_DIR`, default `/updates`).
fn updates_dir() -> PathBuf {
    PathBuf::from(std::env::var("EBP_UPDATES_DIR").unwrap_or_else(|_| "/updates".into()))
}

/// What the helper last reported (`status/status.json`), every field checked.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct HelperStatus {
    /// checking, ready, refused, updating, done or failed
    pub state: String,
    /// Why, in one word: ok, older, same_version, signature_failed, digest_changed, ...
    pub code: String,
    pub request_id: String,
    pub running: String,
    pub version: String,
    pub digest: String,
    pub commit: String,
    pub run_url: String,
    pub at: i64,
}

fn read_small(path: &std::path::Path) -> Option<Value> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(4096).read_to_end(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn hex_of_len(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parse the helper's status, dropping any field that does not match its pattern.
pub fn parse_status(v: &Value) -> Option<HelperStatus> {
    parse_with_states(
        v,
        &["checking", "ready", "refused", "updating", "done", "failed"],
    )
}

/// Parse the helper's answer to "is the running server exactly its signed release?"
/// (`status/verify.json`): checking, verified, refused or failed.
pub fn parse_verify(v: &Value) -> Option<HelperStatus> {
    parse_with_states(v, &["checking", "verified", "refused", "failed"])
}

fn parse_with_states(v: &Value, states: &[&str]) -> Option<HelperStatus> {
    let get = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let state = get("state");
    if !states.contains(&state.as_str()) {
        return None;
    }
    let code = get("code");
    let code = if !code.is_empty()
        && code.len() <= 40
        && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        code
    } else {
        String::new()
    };
    let checked = |k: &str, ok: fn(&str) -> bool| {
        let s = get(k);
        if ok(&s) {
            s
        } else {
            String::new()
        }
    };
    let run_url = get("run_url");
    let run_ok = run_url
        .strip_prefix(&format!("{REPO_URL}/actions/runs/"))
        .is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'/' || b.is_ascii_lowercase())
        });
    Some(HelperStatus {
        state,
        code,
        request_id: checked("request_id", |s| hex_of_len(s, 16, 64)),
        running: checked("running", valid_version),
        version: checked("version", valid_version),
        digest: checked("digest", |s| {
            s.strip_prefix("sha256:")
                .is_some_and(|h| hex_of_len(h, 64, 64))
        }),
        commit: checked("commit", |s| hex_of_len(s, 40, 40)),
        run_url: if run_ok { run_url } else { String::new() },
        at: v.get("at").and_then(Value::as_i64).unwrap_or(0),
    })
}

/// The helper's own version if it is installed (it writes `status/helper.json`).
pub fn helper_installed() -> Option<i64> {
    read_small(&updates_dir().join("status").join("helper.json"))?
        .get("helper_version")
        .and_then(Value::as_i64)
}

/// The helper's last answer, if any.
pub fn helper_status() -> Option<HelperStatus> {
    parse_status(&read_small(
        &updates_dir().join("status").join("status.json"),
    )?)
}

/// The helper's last answer to the running-release check, if any.
pub fn helper_verify() -> Option<HelperStatus> {
    parse_verify(&read_small(
        &updates_dir().join("status").join("verify.json"),
    )?)
}

/// The first helper version that can check the running server (`verify`).
pub const HELPER_VERIFY_VERSION: i64 = 2;

/// Drop a request for the helper. `digest` is set only for "apply". Written to a
/// temporary file and renamed, so the helper never sees half a request.
/// Returns the request id.
pub fn write_request(action: &str, version: &str, digest: Option<&str>) -> std::io::Result<String> {
    use rand::RngCore;
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let id = hex::encode(raw);
    let mut body = serde_json::json!({ "action": action, "version": version, "id": id });
    if let Some(d) = digest {
        body["digest"] = Value::String(d.to_string());
    }
    let inbox = updates_dir().join("inbox");
    let tmp = inbox.join(format!(".request-{id}.tmp"));
    let dst = inbox.join("request.json");
    std::fs::write(&tmp, body.to_string())?;
    let link_res = std::fs::hard_link(&tmp, &dst);
    let _ = std::fs::remove_file(&tmp);
    link_res?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_running_release_check_has_its_own_states_and_checked_fields() {
        let ok = json!({"state":"verified","code":"ok","request_id":"0123456789abcdef","running":"0.3.4-rc5",
            "version":"0.3.4-rc5","digest": format!("sha256:{}", "a".repeat(64)),"commit":"b".repeat(40),"run_url":"","at":5});
        let v = parse_verify(&ok).unwrap();
        assert_eq!(v.state, "verified");
        assert_eq!(v.version, "0.3.4-rc5");
        assert!(v.digest.starts_with("sha256:"));
        assert!(
            parse_status(&ok).is_none(),
            "the update card never reads a verify answer"
        );
        assert!(
            parse_verify(&json!({"state":"done"})).is_none(),
            "nor the other way round"
        );
        let bad = parse_verify(
            &json!({"state":"refused","code":"running_mismatch","digest":"sha256:zz"}),
        )
        .unwrap();
        assert_eq!(bad.code, "running_mismatch");
        assert_eq!(bad.digest, "", "a bad field is dropped");
    }
    use serde_json::json;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        // A release candidate is older than its final release, never newer.
        assert!(is_newer("0.1.0", "0.1.0-rc1"));
        assert!(is_newer("v0.1.0", "v0.1.0-rc2"));
        assert!(!is_newer("0.1.0-rc2", "0.1.0"));
        // A later release candidate is newer, and rc10 comes after rc9.
        assert!(is_newer("0.1.0-rc2", "0.1.0-rc1"));
        assert!(is_newer("0.2.1-rc10", "0.2.1-rc9"));
        assert!(is_newer("0.2.2-rc1", "0.2.1-rc2"));
        assert!(!is_newer("0.2.1-rc1", "0.2.1-rc1"));
        assert!(!is_newer("0.2.0-rc5", "0.2.1-rc1"));
        // Build metadata and odd strings are not versions here.
        assert!(!is_newer("0.1.0", "0.1.0+build5"));
        assert!(!is_newer("0.1.0-rc1; reboot", "0.0.1"));
        assert_eq!(parse_version("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn release_parsing_is_strict() {
        let ok = json!({"tag_name":"v0.2.0","name":"v0.2.0 [Security] fixes","html_url":"https://github.com/reya01/easy_bitcoin_payments/releases/tag/v0.2.0"});
        let l = parse_release(&ok).unwrap();
        assert_eq!(l.version, "0.2.0");
        assert!(l.security);
        assert!(!l.prerelease);
        // Drafts, odd tags and foreign links are ignored; release candidates are kept.
        assert!(parse_release(
            &json!({"tag_name":"v0.2.0","draft":true,"html_url":"https://github.com/x"})
        )
        .is_none());
        let rc = parse_release(
            &json!({"tag_name":"v0.2.1-rc2","prerelease":true,"html_url":"https://github.com/x"}),
        )
        .unwrap();
        assert!(rc.prerelease);
        assert_eq!(rc.version, "0.2.1-rc2");
        assert!(
            parse_release(&json!({"tag_name":"nightly","html_url":"https://github.com/x"}))
                .is_none()
        );
        assert!(
            parse_release(&json!({"tag_name":"v0.2.0","html_url":"https://evil.example/x"}))
                .is_none()
        );
    }

    #[test]
    fn newest_release_is_chosen_by_version_not_date() {
        let list = json!([
            {"tag_name":"v0.2.1-rc1","prerelease":true,"html_url":"https://github.com/a"},
            {"tag_name":"v0.2.2-rc1","prerelease":true,"html_url":"https://github.com/b"},
            {"tag_name":"v0.2.1-rc2","prerelease":true,"html_url":"https://github.com/c"},
            {"tag_name":"v9.9.9","draft":true,"html_url":"https://github.com/d"},
            {"tag_name":"nightly","html_url":"https://github.com/e"}
        ]);
        assert_eq!(newest_release(&list).unwrap().version, "0.2.2-rc1");
    }

    #[test]
    fn helper_status_fields_are_checked() {
        let good = json!({"state":"ready","code":"ok","request_id":"0123456789abcdef","running":"0.2.1-rc2",
            "version":"0.2.2-rc1","digest":format!("sha256:{}", "a".repeat(64)),"commit":"b".repeat(40),
            "run_url":"https://github.com/reya01/easy_bitcoin_payments/actions/runs/123/attempts/1","at":5});
        let s = parse_status(&good).unwrap();
        assert_eq!(s.state, "ready");
        assert_eq!(s.version, "0.2.2-rc1");
        assert_eq!(s.commit.len(), 40);
        assert!(s.run_url.ends_with("/attempts/1"));
        // An unknown state is no status at all; bad fields are dropped, not shown.
        assert!(parse_status(&json!({"state":"pwned"})).is_none());
        let bad = json!({"state":"refused","code":"<script>","version":"1.0.0; rm","digest":"sha256:zz",
            "commit":"xyz","run_url":"https://evil.example/actions/runs/1"});
        let s = parse_status(&bad).unwrap();
        assert_eq!(
            (s.code.as_str(), s.version.as_str(), s.digest.as_str()),
            ("", "", "")
        );
        assert_eq!((s.commit.as_str(), s.run_url.as_str()), ("", ""));
    }

    #[test]
    fn versions_are_validated_like_update_sh() {
        for ok in ["0.2.1", "v0.2.1", "0.2.1-rc1", "1.0.0-rc.1"] {
            assert!(valid_version(ok), "{ok}");
        }
        for bad in [
            "",
            "0.2",
            "0.2.1.4",
            "0.2.1-",
            "0.2.1-rc 1",
            "0.2.1-rc1;x",
            "latest",
            "0.2.x",
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
    }

    #[test]
    fn fuzz_version_parsing_and_comparison_never_panic_and_order_consistently() {
        use crate::fuzz::{cases, Rng};

        let seeds = [
            "0.2.1",
            "v0.2.1-rc1",
            "1.0.0",
            "0.10.0-rc.10",
            "0.2.0+build5",
            "garbage",
            "1.2",
            "1.2.3.4",
            "999999999999999999999999.1.1",
        ];
        fn gen(rng: &mut Rng, seeds: &[&str]) -> String {
            match rng.below(4) {
                0 => seeds[rng.below(seeds.len() as u64) as usize].to_string(),
                1 => {
                    let seed = seeds[rng.below(seeds.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(seed.as_bytes())).to_string()
                }
                2 => {
                    let suffix = ["", "-rc1", "-rc.2", "-rc10", "+build5"];
                    format!(
                        "{}{}.{}.{}{}",
                        if rng.below(2) == 0 { "v" } else { "" },
                        rng.below(100),
                        rng.below(100),
                        rng.below(100),
                        suffix[rng.below(suffix.len() as u64) as usize]
                    )
                }
                _ => String::from_utf8_lossy(&rng.bytes(32)).to_string(),
            }
        }
        for case in 0..cases(3_000) {
            let mut rng = Rng::for_case(0x7E55, case);
            let a = gen(&mut rng, &seeds);
            let b = gen(&mut rng, &seeds);
            let _ = parse_version(&a);
            let _ = valid_version(&a);
            assert!(!is_newer(&a, &a), "case {case}: {a:?}");
            assert!(!is_newer(&b, &b), "case {case}: {b:?}");
            if let Some(ord) = compare_versions(&a, &b) {
                assert!(valid_version(&a) && valid_version(&b), "case {case}");
                assert_eq!(
                    compare_versions(&b, &a),
                    Some(ord.reverse()),
                    "case {case}: {a:?} vs {b:?}"
                );
                assert_eq!(is_newer(&a, &b), ord == Ordering::Greater, "case {case}");
            }
        }
        // A final release is always newer than its own release candidates.
        for case in 0..cases(500) {
            let mut rng = Rng::for_case(0x7E56, case);
            let final_v = format!("{}.{}.{}", rng.below(50), rng.below(50), rng.below(50));
            let rc = format!(
                "{final_v}-rc{}{}",
                rng.below(100),
                if rng.below(2) == 0 { "" } else { ".1" }
            );
            assert!(valid_version(&final_v) && valid_version(&rc));
            assert!(is_newer(&final_v, &rc), "case {case}: {rc}");
            assert!(!is_newer(&rc, &final_v), "case {case}: {rc}");
        }
    }

    #[test]
    fn fuzz_release_and_helper_json_parsers_never_panic_and_keep_only_safe_fields() {
        use crate::fuzz::{cases, Rng};
        use serde_json::{Map, Number, Value};

        fn hex(s: &str) -> bool {
            s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        fn check_release(l: &Latest, case: u64) {
            assert!(valid_version(&l.version), "case {case}: {:?}", l.version);
            assert!(
                l.url.starts_with("https://github.com/"),
                "case {case}: {:?}",
                l.url
            );
        }
        fn check_status(s: &HelperStatus, allowed: &[&str], case: u64) {
            assert!(allowed.contains(&s.state.as_str()), "case {case}");
            assert!(
                s.code.is_empty()
                    || (s.code.len() <= 40
                        && s.code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')),
                "case {case}: {:?}",
                s.code
            );
            assert!(
                s.request_id.is_empty()
                    || ((16..=64).contains(&s.request_id.len()) && hex(&s.request_id)),
                "case {case}: {:?}",
                s.request_id
            );
            for v in [&s.running, &s.version] {
                assert!(v.is_empty() || valid_version(v), "case {case}: {v:?}");
            }
            assert!(
                s.digest.is_empty()
                    || s.digest
                        .strip_prefix("sha256:")
                        .is_some_and(|h| h.len() == 64 && hex(h)),
                "case {case}: {:?}",
                s.digest
            );
            assert!(
                s.commit.is_empty() || (s.commit.len() == 40 && hex(&s.commit)),
                "case {case}: {:?}",
                s.commit
            );
            assert!(
                s.run_url.is_empty()
                    || s.run_url
                        .strip_prefix(&format!("{REPO_URL}/actions/runs/"))
                        .is_some_and(|rest| {
                            !rest.is_empty()
                                && rest.bytes().all(|b| {
                                    b.is_ascii_digit() || b == b'/' || b.is_ascii_lowercase()
                                })
                        }),
                "case {case}: {:?}",
                s.run_url
            );
        }
        fn random_string(rng: &mut Rng) -> String {
            match rng.below(6) {
                0 => String::new(),
                1 => "ok".into(),
                2 => "v1.2.3-rc1".into(),
                3 => "a".repeat(rng.below(80) as usize),
                4 => "0123456789abcdef".repeat(rng.below(5) as usize),
                _ => String::from_utf8_lossy(&rng.bytes(48)).to_string(),
            }
        }
        fn random_value(rng: &mut Rng, depth: u32) -> Value {
            let kind = rng.below(if depth > 0 { 8 } else { 6 });
            match kind {
                0 => Value::Null,
                1 => Value::Bool(rng.below(2) == 0),
                2 => Value::Number(match rng.below(4) {
                    0 => 0.into(),
                    1 => i64::MIN.into(),
                    2 => i64::MAX.into(),
                    _ => (rng.next() as i64).into(),
                }),
                3 => Value::Number(
                    Number::from_f64(match rng.below(3) {
                        0 => 0.0,
                        1 => -1.5,
                        _ => f64::MAX,
                    })
                    .unwrap(),
                ),
                4 => Value::String(random_string(rng)),
                5 => Value::Array(
                    (0..rng.below(3))
                        .map(|_| random_value(rng, depth.saturating_sub(1)))
                        .collect(),
                ),
                _ => {
                    let mut m = Map::new();
                    let keys = [
                        "state",
                        "code",
                        "request_id",
                        "running",
                        "version",
                        "digest",
                        "commit",
                        "run_url",
                        "tag_name",
                        "html_url",
                        "name",
                        "draft",
                        "prerelease",
                        "at",
                        "helper_version",
                    ];
                    for _ in 0..rng.below(7) {
                        let k = keys[rng.below(keys.len() as u64) as usize];
                        let v = if rng.below(3) == 0 {
                            Value::String(match k {
                                "state" => {
                                    ["checking", "ready", "verified", "refused", "done", "pwned"]
                                        [rng.below(6) as usize]
                                        .into()
                                }
                                "tag_name" => format!(
                                    "v{}.{}.{}-rc{}",
                                    rng.below(5),
                                    rng.below(5),
                                    rng.below(5),
                                    rng.below(20)
                                ),
                                "html_url" => format!("{REPO_URL}/releases/tag/v1.2.3"),
                                "run_url" => format!(
                                    "{REPO_URL}/actions/runs/{}/attempts/{}",
                                    rng.below(1000),
                                    rng.below(5)
                                ),
                                "digest" => format!("sha256:{}", "a".repeat(64)),
                                "commit" => "b".repeat(40),
                                _ => random_string(rng),
                            })
                        } else {
                            random_value(rng, depth - 1)
                        };
                        m.insert(k.into(), v);
                    }
                    Value::Object(m)
                }
            }
        }

        let status_states = ["checking", "ready", "refused", "updating", "done", "failed"];
        let verify_states = ["checking", "verified", "refused", "failed"];
        for case in 0..cases(2_000) {
            let mut rng = Rng::for_case(0x7E57, case);
            let value = random_value(&mut rng, 2);
            if let Some(l) = parse_release(&value) {
                check_release(&l, case);
            }
            if let Some(l) = newest_release(&value) {
                check_release(&l, case);
            }
            if let Some(s) = parse_status(&value) {
                check_status(&s, &status_states, case);
            }
            if let Some(s) = parse_verify(&value) {
                check_status(&s, &verify_states, case);
            }
            // Raw bytes as JSON are also harmless.
            if let Ok(v) = serde_json::from_slice::<Value>(&rng.bytes(64)) {
                let _ = parse_release(&v);
                let _ = newest_release(&v);
                let _ = parse_status(&v);
                let _ = parse_verify(&v);
            }
        }
        // Explicit URL/host boundaries stay refused.
        assert!(parse_release(&json!({
            "tag_name": "v1.2.3",
            "html_url": "https://evil.example/https://github.com/x"
        }))
        .is_none());
        assert!(parse_release(&json!({
            "tag_name": "v1.2.3",
            "html_url": "https://github.com.evil/x"
        }))
        .is_none());
    }

    #[test]
    fn host_kind_hex_of_len_and_run_url_validation_are_strict() {
        // Default non-Render environment reports docker.
        if std::env::var("RENDER").as_deref() != Ok("true") {
            assert_eq!(host_kind(), "docker");
        }

        // hex_of_len requires BOTH valid length AND lowercase hex digits.
        assert!(hex_of_len("0123456789abcdef", 16, 64));
        assert!(hex_of_len(&"f".repeat(64), 16, 64));
        assert!(!hex_of_len("0123456789abcde", 16, 64));
        assert!(!hex_of_len(&"a".repeat(65), 16, 64));
        assert!(!hex_of_len("0123456789abcdeg", 16, 64));
        assert!(!hex_of_len("0123456789ABCDEF", 16, 64));

        // parse_with_states rejects both an empty run_url tail and non-allowed tail chars.
        let empty_tail = json!({
            "state": "ready",
            "run_url": format!("{REPO_URL}/actions/runs/")
        });
        assert_eq!(parse_status(&empty_tail).unwrap().run_url, "");

        let bad_tail = json!({
            "state": "ready",
            "run_url": format!("{REPO_URL}/actions/runs/123?x=1")
        });
        assert_eq!(parse_status(&bad_tail).unwrap().run_url, "");

        let good_url = format!("{REPO_URL}/actions/runs/12345/attempts/1");
        let good = json!({
            "state": "ready",
            "run_url": good_url
        });
        assert_eq!(parse_status(&good).unwrap().run_url, good_url);
    }
}
