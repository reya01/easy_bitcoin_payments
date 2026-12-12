//! Pure-Rust host helper primitives (`ebp host-helper ...`).
//!
//! Replaces the embedded Python JSON parsers and `grep`/`sed` `.env` mutations
//! in the root-privileged host helpers (`scripts/update-helper.sh` and
//! `scripts/address-helper.sh`) with strict, symlink-safe, unit-tested Rust:
//!
//! - `parse-update <file>` — strictly validates `updates/inbox/request.json`
//!   (regular file, no symlinks, <= 1024 bytes, strict version/digest/id rules).
//! - `parse-address <file>` — strictly validates `updates/inbox/address-request.json`
//!   (regular file, no symlinks, <= 2048 bytes, plain RFC hostnames, no duplicates).
//! - `set-env <env-file> <key> <value>` — atomically updates one `KEY=VALUE`
//!   line in `.env` (temp file + rename, preserves mode `0600`, rejects newlines).
//! - `address <root-dir>` — runs the complete own-domain address helper cycle
//!   in Rust (`address-helper.json`, symlink-safe request read & removal, `.env`
//!   update, direct `docker compose up -d --no-deps caddy ebp` with zero shell
//!   interpolation, and atomic `address-status.json`).

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::util::{now_unix, random_hex};

const MAX_UPDATE_REQ_BYTES: usize = 1024;
const MAX_ADDRESS_REQ_BYTES: usize = 2048;
const ADDRESS_HELPER_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRequest {
    pub action: String,
    pub version: String,
    pub digest: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressRequest {
    pub id: String,
    pub main: String,
    pub site_names: String,
    pub aliases: String,
}

#[derive(Deserialize)]
struct RawUpdateReq {
    action: String,
    version: String,
    id: String,
    #[serde(default)]
    digest: String,
}

#[derive(Deserialize)]
struct RawAddressReq {
    action: String,
    id: String,
    main: String,
    #[serde(default)]
    others: Vec<String>,
}

/// Read a small regular file without ever following a symlink.
pub fn read_regular_no_symlink(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("request must be a regular file (not a symlink)".into());
    }
    if meta.len() as usize > max_bytes {
        return Err("request file is too large".into());
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
    ))]
    {
        // Linux asm-generic/fcntl.h: O_NOFOLLOW = 0o400000 (0x20000), O_NONBLOCK = 0o4000 (0x800).
        opts.custom_flags(0o400000 | 0o4000);
    }
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        // Linux arch/{arm64,arm}/include/uapi/asm/fcntl.h:
        // O_NOFOLLOW = 0o100000 (0x8000 = 1 << 15), O_NONBLOCK = 0o4000 (0x800).
        // (0o200000 = 0x10000 is O_DIRECT on arm/arm64; 0o400000 = 0x20000 is O_LARGEFILE.)
        opts.custom_flags(0o100000 | 0o4000);
    }
    let mut file = opts.open(path).map_err(|e| format!("open failed: {e}"))?;
    let fmeta = file.metadata().map_err(|e| format!("fstat failed: {e}"))?;
    if !fmeta.is_file() || fmeta.len() as usize > max_bytes {
        return Err("request must be a small regular file".into());
    }
    let mut buf = Vec::with_capacity((fmeta.len() as usize).min(max_bytes) + 1);
    file.by_ref()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;
    if buf.len() > max_bytes {
        return Err("request exceeded maximum size".into());
    }
    Ok(buf)
}

fn is_valid_id(s: &str) -> bool {
    (16..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_digest(s: &str) -> bool {
    let Some(hex_part) = s.strip_prefix("sha256:") else {
        return false;
    };
    hex_part.len() == 64
        && hex_part
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_version(s: &str) -> bool {
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (s, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    if let Some(p) = pre {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') {
            return false;
        }
    }
    true
}

fn is_valid_hostname(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = s.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        let is_lower_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        if !is_lower_alnum(bytes[0]) || !is_lower_alnum(bytes[bytes.len() - 1]) {
            return false;
        }
        if !bytes.iter().all(|&b| is_lower_alnum(b) || b == b'-') {
            return false;
        }
    }
    // TLD must begin with a lowercase ASCII letter.
    labels
        .last()
        .and_then(|tld| tld.bytes().next())
        .is_some_and(|b| b.is_ascii_lowercase())
}

/// Strictly parse and validate an update helper request JSON buffer.
pub fn parse_update_request_bytes(data: &[u8]) -> Result<UpdateRequest, String> {
    if data.len() > MAX_UPDATE_REQ_BYTES {
        return Err("request exceeded maximum size".into());
    }
    let raw: RawUpdateReq =
        serde_json::from_slice(data).map_err(|e| format!("invalid json: {e}"))?;
    if !matches!(raw.action.as_str(), "check" | "apply" | "verify") {
        return Err("unsupported action".into());
    }
    if !is_valid_version(&raw.version) {
        return Err("invalid version".into());
    }
    if !is_valid_id(&raw.id) {
        return Err("invalid id".into());
    }
    let digest = if raw.action == "apply" {
        if !is_valid_digest(&raw.digest) {
            return Err("apply requires a valid sha256 digest".into());
        }
        raw.digest
    } else {
        String::new()
    };
    Ok(UpdateRequest {
        action: raw.action,
        version: raw.version,
        digest,
        id: raw.id,
    })
}

/// Strictly parse and validate an update helper request file.
pub fn parse_update_request_file(path: &Path) -> Result<UpdateRequest, String> {
    let data = read_regular_no_symlink(path, MAX_UPDATE_REQ_BYTES)?;
    parse_update_request_bytes(&data)
}

/// Strictly parse and validate an address helper request JSON buffer.
pub fn parse_address_request_bytes(data: &[u8]) -> Result<AddressRequest, String> {
    if data.len() > MAX_ADDRESS_REQ_BYTES {
        return Err("request exceeded maximum size".into());
    }
    let raw: RawAddressReq =
        serde_json::from_slice(data).map_err(|e| format!("invalid json: {e}"))?;
    if raw.action != "address" {
        return Err("unsupported action".into());
    }
    if !is_valid_id(&raw.id) {
        return Err("invalid id".into());
    }
    if raw.others.len() > 2 {
        return Err("too many alias hostnames".into());
    }
    let mut names = Vec::with_capacity(1 + raw.others.len());
    names.push(raw.main.as_str());
    for o in &raw.others {
        names.push(o.as_str());
    }
    let mut seen = BTreeSet::new();
    for &n in &names {
        if !is_valid_hostname(n) || !seen.insert(n) {
            return Err("invalid or duplicate hostname".into());
        }
    }
    let site_names = names.join(", ");
    let aliases = raw
        .others
        .iter()
        .map(|n| format!("https://{n}"))
        .collect::<Vec<_>>()
        .join(",");
    Ok(AddressRequest {
        id: raw.id,
        main: raw.main,
        site_names,
        aliases,
    })
}

/// Strictly parse and validate an address helper request file.
pub fn parse_address_request_file(path: &Path) -> Result<AddressRequest, String> {
    let data = read_regular_no_symlink(path, MAX_ADDRESS_REQ_BYTES)?;
    parse_address_request_bytes(&data)
}

/// Write a JSON status file atomically (temp file + mode 0644 + rename so any
/// symlink at `target` is replaced rather than followed).
pub fn write_json_atomic(target: &Path, json_line: &str) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "target path has no parent directory".to_string())?;
    let tmp = parent.join(format!(".tmp.{}", random_hex(8)));
    let mut content = json_line.to_string();
    if !content.ends_with('\n') {
        content.push('\n');
    }
    fs::write(&tmp, content.as_bytes()).map_err(|e| format!("write temp failed: {e}"))?;
    #[cfg(unix)]
    {
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))
            .map_err(|e| format!("chmod temp failed: {e}"))?;
    }
    fs::rename(&tmp, target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename temp failed: {e}")
    })
}

/// Atomically set or replace `KEY=VALUE` in a `.env` file.
pub fn set_env_key(env_path: &Path, key: &str, value: &str) -> Result<(), String> {
    if key.is_empty()
        || !key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err("invalid env key".into());
    }
    if value.bytes().any(|b| b == b'\n' || b == b'\r' || b == 0) {
        return Err("env value must not contain newlines or NUL".into());
    }

    let existing = fs::read_to_string(env_path).unwrap_or_default();
    let existing_mode = fs::metadata(env_path).ok().map(|m| m.permissions());

    let prefix = format!("{key}=");
    let mut out = String::with_capacity(existing.len() + key.len() + value.len() + 2);
    for line in existing.lines() {
        if !line.starts_with(&prefix) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str(&prefix);
    out.push_str(value);
    out.push('\n');

    let parent = env_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".env.{}", random_hex(8)));
    fs::write(&tmp, out.as_bytes()).map_err(|e| format!("write temp env failed: {e}"))?;
    if let Some(perms) = existing_mode {
        let _ = fs::set_permissions(&tmp, perms);
    } else {
        #[cfg(unix)]
        {
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
    }
    fs::rename(&tmp, env_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename temp env failed: {e}")
    })
}

#[derive(Serialize)]
struct AddressHelperStamp {
    helper_version: u32,
    at: i64,
}

#[derive(Serialize)]
struct AddressStatus<'a> {
    state: &'static str,
    code: &'static str,
    id: &'a str,
    at: i64,
}

fn serialize_status(state: &'static str, code: &'static str, id: &str, at: i64) -> String {
    serde_json::to_string(&AddressStatus {
        state,
        code,
        id,
        at,
    })
    .unwrap_or_else(|_| {
        format!("{{\"state\":\"{state}\",\"code\":\"{code}\",\"id\":\"\",\"at\":{at}}}")
    })
}

/// Run the full own-domain address helper cycle in pure Rust.
pub fn run_address_helper(root_dir: &Path, updates_dir: Option<&Path>) -> Result<(), String> {
    let dir = updates_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root_dir.join("updates"));
    let inbox = dir.join("inbox");
    let outdir = dir.join("status");
    if !inbox.is_dir() || !outdir.is_dir() {
        return Err(format!(
            "address helper: {} or {} is missing",
            inbox.display(),
            outdir.display()
        ));
    }

    let helper_json = serde_json::to_string(&AddressHelperStamp {
        helper_version: ADDRESS_HELPER_VERSION,
        at: now_unix(),
    })
    .map_err(|e| format!("serialize helper stamp failed: {e}"))?;
    write_json_atomic(&outdir.join("address-helper.json"), &helper_json)?;

    let req_path = inbox.join("address-request.json");
    if fs::symlink_metadata(&req_path).is_err() {
        return Ok(());
    }

    let parsed = parse_address_request_file(&req_path);
    let _ = fs::remove_file(&req_path);

    let status_file = outdir.join("address-status.json");
    let req = match parsed {
        Ok(r) => r,
        Err(_) => {
            let body = serialize_status("failed", "bad_request", "", now_unix());
            write_json_atomic(&status_file, &body)?;
            return Ok(());
        }
    };

    let working = serialize_status("working", "ok", &req.id, now_unix());
    write_json_atomic(&status_file, &working)?;

    let env_path = root_dir.join(".env");
    set_env_key(&env_path, "EBP_DOMAIN", &req.main)?;
    set_env_key(&env_path, "EBP_SITE_NAMES", &req.site_names)?;
    set_env_key(
        &env_path,
        "EBP_PUBLIC_BASE_URL",
        &format!("https://{}", req.main),
    )?;
    set_env_key(&env_path, "EBP_PUBLIC_ALIASES", &req.aliases)?;

    let log_path = outdir.join("address-last-run.log");
    let output = Command::new("docker")
        .args(["compose", "up", "-d", "--no-deps", "caddy", "ebp"])
        .current_dir(root_dir)
        .output();

    let ok = match output {
        Ok(out) => {
            let mut combined = out.stdout;
            combined.extend_from_slice(&out.stderr);
            let _ = fs::write(&log_path, &combined);
            #[cfg(unix)]
            {
                let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o644));
            }
            out.status.success()
        }
        Err(e) => {
            let _ = fs::write(&log_path, format!("failed to run docker compose: {e}\n"));
            false
        }
    };

    let final_body = serialize_status(
        if ok { "done" } else { "failed" },
        if ok { "ok" } else { "restart_failed" },
        &req.id,
        now_unix(),
    );
    write_json_atomic(&status_file, &final_body)
}

/// CLI entrypoint for `ebp host-helper <subcommand> ...`.
pub fn cli(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    match sub {
        "self-test" => {
            println!("ok");
            Ok(())
        }
        "parse-update" => {
            let path = args
                .get(1)
                .ok_or_else(|| "usage: ebp host-helper parse-update <FILE>".to_string())?;
            let req = parse_update_request_file(Path::new(path))?;
            println!(
                "{}\n{}\n{}\n{}",
                req.action, req.version, req.digest, req.id
            );
            Ok(())
        }
        "parse-address" => {
            let path = args
                .get(1)
                .ok_or_else(|| "usage: ebp host-helper parse-address <FILE>".to_string())?;
            let req = parse_address_request_file(Path::new(path))?;
            println!(
                "{}\n{}\n{}\n{}",
                req.id, req.main, req.site_names, req.aliases
            );
            Ok(())
        }
        "set-env" => {
            let (Some(file), Some(key), Some(val)) = (args.get(1), args.get(2), args.get(3)) else {
                return Err("usage: ebp host-helper set-env <ENV_FILE> <KEY> <VALUE>".into());
            };
            set_env_key(Path::new(file), key, val)
        }
        "address" => {
            let root = args.get(1).map(Path::new).unwrap_or_else(|| Path::new("."));
            let updates = std::env::var_os("EBP_UPDATES_DIR").map(std::path::PathBuf::from);
            run_address_helper(root, updates.as_deref())
        }
        _ => Err(
            "usage: ebp host-helper <self-test|parse-update|parse-address|set-env|address> ..."
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ebp-hh-{tag}-{}", random_hex(6)));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn update_request_validation_and_symlink_refusal() {
        let dir = temp_dir("upd");
        let id = "0123456789abcdef0123";
        let digest = format!("sha256:{}", "a".repeat(64));

        // Valid apply
        let ok_p = dir.join("ok.json");
        fs::write(
            &ok_p,
            format!(
                r#"{{"action":"apply","version":"0.3.6-rc3","digest":"{digest}","id":"{id}"}}"#
            ),
        )
        .unwrap();
        let req = parse_update_request_file(&ok_p).unwrap();
        assert_eq!(req.action, "apply");
        assert_eq!(req.version, "0.3.6-rc3");
        assert_eq!(req.digest, digest);
        assert_eq!(req.id, id);

        // Apply without digest refused
        let nod = dir.join("nodigest.json");
        fs::write(
            &nod,
            format!(r#"{{"action":"apply","version":"0.3.6-rc3","id":"{id}"}}"#),
        )
        .unwrap();
        assert!(parse_update_request_file(&nod).is_err());

        // Shell injection in version refused
        let inj = dir.join("inj.json");
        fs::write(
            &inj,
            format!(r#"{{"action":"check","version":"0.3.6; reboot","id":"{id}"}}"#),
        )
        .unwrap();
        assert!(parse_update_request_file(&inj).is_err());

        // Oversized request refused
        let big = dir.join("big.json");
        fs::write(
            &big,
            format!(
                r#"{{"action":"check","version":"0.3.6","id":"{id}","pad":"{}"}}"#,
                "x".repeat(2000)
            ),
        )
        .unwrap();
        assert!(parse_update_request_file(&big).is_err());

        // Symlink refused
        #[cfg(unix)]
        {
            let link = dir.join("sym.json");
            std::os::unix::fs::symlink(&ok_p, &link).unwrap();
            assert!(parse_update_request_file(&link).is_err());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn address_request_validation_and_duplicate_refusal() {
        let dir = temp_dir("addr");
        let id = "0123456789abcdef0123";

        let ok_p = dir.join("ok.json");
        fs::write(
            &ok_p,
            format!(
                r#"{{"action":"address","id":"{id}","main":"pay.myshop.com","others":["203-0-113-7.sslip.io"]}}"#
            ),
        )
        .unwrap();
        let req = parse_address_request_file(&ok_p).unwrap();
        assert_eq!(req.main, "pay.myshop.com");
        assert_eq!(req.site_names, "pay.myshop.com, 203-0-113-7.sslip.io");
        assert_eq!(req.aliases, "https://203-0-113-7.sslip.io");

        // Duplicate host refused
        let dup = dir.join("dup.json");
        fs::write(
            &dup,
            format!(
                r#"{{"action":"address","id":"{id}","main":"pay.myshop.com","others":["pay.myshop.com"]}}"#
            ),
        )
        .unwrap();
        assert!(parse_address_request_file(&dup).is_err());

        // Injection / uppercase / too many others refused
        for bad in [
            format!(
                r#"{{"action":"address","id":"{id}","main":"pay.myshop.com;rm -rf /","others":[]}}"#
            ),
            format!(r#"{{"action":"address","id":"{id}","main":"PAY.MYSHOP.COM","others":[]}}"#),
            format!(
                r#"{{"action":"address","id":"{id}","main":"a.com","others":["b.com","c.com","d.com"]}}"#
            ),
        ] {
            let p = dir.join("bad.json");
            fs::write(&p, bad).unwrap();
            assert!(parse_address_request_file(&p).is_err());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_env_key_updates_atomically_and_rejects_injection() {
        let dir = temp_dir("env");
        let env_p = dir.join(".env");
        fs::write(&env_p, "FOO=1\nEBP_DOMAIN=old.example\nBAR=2\n").unwrap();
        set_env_key(&env_p, "EBP_DOMAIN", "pay.example.com").unwrap();
        let content = fs::read_to_string(&env_p).unwrap();
        assert!(content.contains("FOO=1\n"));
        assert!(content.contains("BAR=2\n"));
        assert!(content.contains("EBP_DOMAIN=pay.example.com\n"));
        assert!(!content.contains("old.example"));

        assert!(set_env_key(&env_p, "bad-key", "x").is_err());
        assert!(set_env_key(&env_p, "EBP_DOMAIN", "a\nB=2").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_json_atomic_replaces_symlink_without_touching_target() {
        let dir = temp_dir("json");
        let secret = dir.join("secret");
        fs::write(&secret, "untouched").unwrap();
        let target = dir.join("status.json");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, &target).unwrap();

        write_json_atomic(&target, r#"{"ok":true}"#).unwrap();
        assert_eq!(fs::read_to_string(&secret).unwrap(), "untouched");
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"ok\":true}\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_test_and_status_json_order() {
        assert!(cli(&["self-test".to_string()]).is_ok());
        let bad = serialize_status("failed", "bad_request", "", 123);
        assert_eq!(
            bad,
            r#"{"state":"failed","code":"bad_request","id":"","at":123}"#
        );
        let done = serialize_status("done", "ok", "0123456789abcdef", 456);
        assert_eq!(
            done,
            r#"{"state":"done","code":"ok","id":"0123456789abcdef","at":456}"#
        );
    }

    #[test]
    fn validator_boundary_cases_kill_off_by_one_mutants() {
        // ID length boundaries: 15 (bad), 16 (ok), 64 (ok), 65 (bad), uppercase (bad)
        assert!(!is_valid_id(&"a".repeat(15)));
        assert!(is_valid_id(&"a".repeat(16)));
        assert!(is_valid_id(&"f".repeat(64)));
        assert!(!is_valid_id(&"a".repeat(65)));
        assert!(!is_valid_id(&"A".repeat(16)));

        // Digest boundaries: 63 (bad), 64 (ok), 65 (bad), wrong prefix (bad)
        assert!(!is_valid_digest(&format!("sha256:{}", "a".repeat(63))));
        assert!(is_valid_digest(&format!("sha256:{}", "0".repeat(64))));
        assert!(!is_valid_digest(&format!("sha256:{}", "a".repeat(65))));
        assert!(!is_valid_digest(&format!("sha512:{}", "a".repeat(64))));

        // Version boundaries: empty, 2 parts, 4 parts, empty pre, 64 vs 65 chars
        assert!(!is_valid_version(""));
        assert!(!is_valid_version("0.3"));
        assert!(!is_valid_version("0.3.6.1"));
        assert!(!is_valid_version("0.3.6-"));
        assert!(is_valid_version("0.3.6-rc4"));
        let v64 = format!("1.2.3-{}", "a".repeat(58));
        assert_eq!(v64.len(), 64);
        assert!(is_valid_version(&v64));
        assert!(!is_valid_version(&format!("{v64}b")));

        // Hostname boundaries: single label, leading/trailing hyphen, numeric TLD, 63 vs 64 label
        assert!(!is_valid_hostname("localhost"));
        assert!(!is_valid_hostname("-a.com"));
        assert!(!is_valid_hostname("a-.com"));
        assert!(!is_valid_hostname("127.0.0.1"));
        let lab63 = "a".repeat(63);
        assert!(is_valid_hostname(&format!("{lab63}.com")));
        assert!(!is_valid_hostname(&format!("{lab63}a.com")));
        let long253 = format!("{lab63}.{lab63}.{lab63}.{}.com", "b".repeat(57));
        assert_eq!(long253.len(), 253);
        assert!(is_valid_hostname(&long253));
        assert!(!is_valid_hostname(&format!("a.{long253}")));
    }

    #[test]
    fn fuzz_host_helper_parsers() {
        use crate::fuzz::{cases, Rng};

        let id = "0123456789abcdef0123";
        let digest = format!("sha256:{}", "a".repeat(64));
        let upd_seed = format!(
            r#"{{"action":"apply","version":"0.3.6-rc4","digest":"{digest}","id":"{id}"}}"#
        );
        let addr_seed = format!(
            r#"{{"action":"address","id":"{id}","main":"pay.myshop.com","others":["203-0-113-7.sslip.io"]}}"#
        );
        let forbidden = |s: &str| {
            s.bytes().any(|b| {
                b < 0x20 || matches!(b, b';' | b'$' | b'`' | b'|' | b'&' | b'\'' | b'"' | b'\\')
            }) || s.contains("..")
        };

        for case in 0..cases(600) {
            let mut rng = Rng::for_case(0x4057_0E19, case);

            let upd_bytes = if rng.below(2) == 0 {
                rng.mutate(upd_seed.as_bytes())
            } else {
                rng.bytes(1100)
            };
            if let Ok(req) = parse_update_request_bytes(&upd_bytes) {
                assert!(matches!(req.action.as_str(), "check" | "apply" | "verify"));
                assert!(!forbidden(&req.version), "case {case}: {}", req.version);
                assert!(!forbidden(&req.id), "case {case}: {}", req.id);
                assert!(!forbidden(&req.digest), "case {case}: {}", req.digest);
                if req.action == "apply" {
                    assert_eq!(req.digest.len(), 71, "case {case}");
                    assert!(req.digest.starts_with("sha256:"), "case {case}");
                } else {
                    assert!(req.digest.is_empty(), "case {case}");
                }
            }

            let addr_bytes = if rng.below(2) == 0 {
                rng.mutate(addr_seed.as_bytes())
            } else {
                rng.bytes(2100)
            };
            if let Ok(req) = parse_address_request_bytes(&addr_bytes) {
                assert!(!forbidden(&req.id), "case {case}: {}", req.id);
                assert!(!forbidden(&req.main), "case {case}: {}", req.main);
                assert!(
                    !forbidden(&req.site_names),
                    "case {case}: {}",
                    req.site_names
                );
                assert!(!forbidden(&req.aliases), "case {case}: {}", req.aliases);
                assert!(req.site_names.split(", ").count() <= 3, "case {case}");
            }
        }
    }
}
