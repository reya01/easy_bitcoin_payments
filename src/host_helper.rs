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
use std::io::{ErrorKind, Read, Write};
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
    if meta.len() > max_bytes as u64 {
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
    if !fmeta.is_file() || fmeta.len() > max_bytes as u64 {
        return Err("request must be a small regular file".into());
    }
    let cap = usize::try_from(fmeta.len())
        .unwrap_or(max_bytes)
        .min(max_bytes);
    let mut buf = Vec::with_capacity(cap + 1);
    Read::by_ref(&mut file)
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
        if p.is_empty()
            || p.split('.')
                .any(|seg| seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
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

/// Write arbitrary bytes to `target` via an exclusive temporary file and
/// atomic rename (so a symlink at `target` is replaced rather than followed).
fn write_file_atomic(target: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".tmp.{}", random_hex(8)));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("create temp failed: {e}"))?;
    if let Err(e) = file.write_all(bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp failed: {e}"));
    }
    drop(file);
    #[cfg(unix)]
    {
        if let Err(e) = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("chmod temp failed: {e}"));
        }
    }
    fs::rename(&tmp, target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename temp failed: {e}")
    })
}

/// Write a JSON status file atomically (temp file + mode 0644 + rename so any
/// symlink at `target` is replaced rather than followed).
pub fn write_json_atomic(target: &Path, json_line: &str) -> Result<(), String> {
    if target.parent().is_none() {
        return Err("target path has no parent directory".to_string());
    }
    let mut content = json_line.to_string();
    if !content.ends_with('\n') {
        content.push('\n');
    }
    write_file_atomic(target, content.as_bytes(), 0o644)
}

/// Write raw `.env` bytes atomically with an initial `0600` mode at file
/// creation (zero world-readable window for secrets), optionally restoring
/// pre-existing permissions before rename.
fn write_env_bytes_atomic(
    env_path: &Path,
    bytes: &[u8],
    preserve_mode: Option<fs::Permissions>,
) -> Result<(), String> {
    let parent = env_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".env.{}", random_hex(8)));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("create temp env failed: {e}"))?;
    if let Err(e) = file.write_all(bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp env failed: {e}"));
    }
    drop(file);
    if let Some(perms) = preserve_mode {
        let _ = fs::set_permissions(&tmp, perms);
    }
    fs::rename(&tmp, env_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename temp env failed: {e}")
    })
}

/// Atomically set or replace multiple `KEY=VALUE` lines in a `.env` file in one
/// write/rename cycle. Preserves non-UTF-8 lines verbatim, never silently wipes
/// `.env` on read errors other than `NotFound`, and creates temp files `0600`.
pub fn set_env_keys(env_path: &Path, pairs: &[(&str, &str)]) -> Result<(), String> {
    for &(key, value) in pairs {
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
    }

    if fs::symlink_metadata(env_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(".env is a symlink; refusing to modify it".into());
    }
    let existing = match fs::read(env_path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("read env failed: {e}")),
    };
    let existing_mode = fs::metadata(env_path).ok().map(|m| m.permissions());

    let prefixes: Vec<Vec<u8>> = pairs
        .iter()
        .map(|&(k, _)| {
            let mut p = Vec::with_capacity(k.len() + 1);
            p.extend_from_slice(k.as_bytes());
            p.push(b'=');
            p
        })
        .collect();

    let extra: usize = pairs.iter().map(|&(k, v)| k.len() + v.len() + 2).sum();
    let mut out = Vec::with_capacity(existing.len() + extra);
    if !existing.is_empty() {
        let trimmed = existing.strip_suffix(b"\n").unwrap_or(&existing);
        for line in trimmed.split(|&b| b == b'\n') {
            if !prefixes.iter().any(|p| line.starts_with(p)) {
                out.extend_from_slice(line);
                out.push(b'\n');
            }
        }
    }
    for &(key, value) in pairs {
        out.extend_from_slice(key.as_bytes());
        out.push(b'=');
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }

    write_env_bytes_atomic(env_path, &out, existing_mode)
}

/// Atomically set or replace one `KEY=VALUE` in a `.env` file.
pub fn set_env_key(env_path: &Path, key: &str, value: &str) -> Result<(), String> {
    set_env_keys(env_path, &[(key, value)])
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

fn verify_helper_dir(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("address helper: cannot stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!(
            "address helper: {} must be a real directory (not a symlink)",
            path.display()
        ));
    }
    Ok(())
}

fn extract_valid_id(bytes: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let id = v.get("id").and_then(serde_json::Value::as_str)?;
    is_valid_id(id).then(|| id.to_string())
}

/// Run the full own-domain address helper cycle in pure Rust.
pub fn run_address_helper(root_dir: &Path, updates_dir: Option<&Path>) -> Result<(), String> {
    run_address_helper_with_docker(root_dir, updates_dir, "docker")
}

fn run_address_helper_with_docker(
    root_dir: &Path,
    updates_dir: Option<&Path>,
    docker_bin: &str,
) -> Result<(), String> {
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
    verify_helper_dir(&dir)?;
    verify_helper_dir(&outdir)?;

    let helper_json = serde_json::to_string(&AddressHelperStamp {
        helper_version: ADDRESS_HELPER_VERSION,
        at: now_unix(),
    })
    .map_err(|e| format!("serialize helper stamp failed: {e}"))?;
    write_json_atomic(&outdir.join("address-helper.json"), &helper_json)?;

    let req_path = inbox.join("address-request.json");
    let Ok(req_meta) = fs::symlink_metadata(&req_path) else {
        return Ok(());
    };

    let raw_bytes = read_regular_no_symlink(&req_path, MAX_ADDRESS_REQ_BYTES);
    let parsed = raw_bytes
        .as_deref()
        .map_err(Clone::clone)
        .and_then(parse_address_request_bytes);
    let fallback_id = raw_bytes
        .as_deref()
        .ok()
        .and_then(extract_valid_id)
        .unwrap_or_default();
    // `symlink_metadata().file_type().is_dir()` is false for symlinks to directories,
    // so symlinks are always unlinked safely while real directories are cleared so
    // systemd `PathExists=` cannot spin forever on a planted directory.
    if req_meta.file_type().is_dir() {
        let _ = fs::remove_dir_all(&req_path);
    } else {
        let _ = fs::remove_file(&req_path);
    }

    let status_file = outdir.join("address-status.json");
    let req = match parsed {
        Ok(r) => r,
        Err(_) => {
            let body = serialize_status("failed", "bad_request", &fallback_id, now_unix());
            write_json_atomic(&status_file, &body)?;
            return Ok(());
        }
    };

    let working = serialize_status("working", "ok", &req.id, now_unix());
    write_json_atomic(&status_file, &working)?;

    let env_path = root_dir.join(".env");
    let log_path = outdir.join("address-last-run.log");

    if fs::symlink_metadata(&env_path).is_ok_and(|m| m.file_type().is_symlink()) {
        let msg = "refusing to modify symlink .env\n";
        let _ = write_file_atomic(&log_path, msg.as_bytes(), 0o644);
        let fail = serialize_status("failed", "restart_failed", &req.id, now_unix());
        let _ = write_json_atomic(&status_file, &fail);
        return Err(".env is a symlink; refusing to modify it".into());
    }

    // Snapshot `.env` before editing so a failed compose restart restores the
    // previous working config instead of leaving `.env` diverged from Caddy/EBP.
    let prev_env = match fs::read(&env_path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            let msg = format!("failed to read .env before update: {e}\n");
            let _ = write_file_atomic(&log_path, msg.as_bytes(), 0o644);
            let fail = serialize_status("failed", "restart_failed", &req.id, now_unix());
            let _ = write_json_atomic(&status_file, &fail);
            return Err(format!("read env failed: {e}"));
        }
    };
    let prev_mode = fs::metadata(&env_path).ok().map(|m| m.permissions());

    let public_base = format!("https://{}", req.main);
    if let Err(e) = set_env_keys(
        &env_path,
        &[
            ("EBP_DOMAIN", req.main.as_str()),
            ("EBP_SITE_NAMES", req.site_names.as_str()),
            ("EBP_PUBLIC_BASE_URL", public_base.as_str()),
            ("EBP_PUBLIC_ALIASES", req.aliases.as_str()),
        ],
    ) {
        let msg = format!("failed to update .env: {e}\n");
        let _ = write_file_atomic(&log_path, msg.as_bytes(), 0o644);
        let fail = serialize_status("failed", "restart_failed", &req.id, now_unix());
        let _ = write_json_atomic(&status_file, &fail);
        return Err(e);
    }

    let output = Command::new(docker_bin)
        .args(["compose", "up", "-d", "--no-deps", "caddy", "ebp"])
        .current_dir(root_dir)
        .output();

    let ok = match output {
        Ok(out) => {
            let mut combined = out.stdout;
            combined.extend_from_slice(&out.stderr);
            let _ = write_file_atomic(&log_path, &combined, 0o644);
            out.status.success()
        }
        Err(e) => {
            let msg = format!("failed to run docker compose: {e}\n");
            let _ = write_file_atomic(&log_path, msg.as_bytes(), 0o644);
            false
        }
    };

    if !ok {
        match prev_env {
            Some(bytes) => {
                let _ = write_env_bytes_atomic(&env_path, &bytes, prev_mode);
            }
            None => {
                let _ = fs::remove_file(&env_path);
            }
        }
        // Re-converge containers back to the restored `.env` so a partial failure
        // cannot leave Caddy and EBP on mismatched domain settings.
        let _ = Command::new(docker_bin)
            .args(["compose", "up", "-d", "--no-deps", "caddy", "ebp"])
            .current_dir(root_dir)
            .output();
    }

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

        // Version boundaries: empty, 2 parts, 4 parts, empty pre, empty dot segments, 64 vs 65 chars
        assert!(!is_valid_version(""));
        assert!(!is_valid_version("0.3"));
        assert!(!is_valid_version("0.3.6.1"));
        assert!(!is_valid_version("0.3.6-"));
        assert!(!is_valid_version("0.3.6-.."));
        assert!(!is_valid_version("0.3.6-."));
        assert!(!is_valid_version("0.3.6-.rc1"));
        assert!(!is_valid_version("0.3.6-rc1."));
        assert!(!is_valid_version("0.3.6-rc1..2"));
        assert!(is_valid_version("0.3.6-rc4"));
        assert!(is_valid_version("0.3.6-rc.4"));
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
    fn set_env_keys_preserves_non_utf8_sets_0600_and_never_wipes_on_error() {
        let dir = temp_dir("env-hard");
        let env_p = dir.join(".env");

        // New .env is created 0600 with batched keys.
        set_env_keys(&env_p, &[("A", "1"), ("B", "2")]).unwrap();
        #[cfg(unix)]
        {
            let mode = fs::metadata(&env_p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Non-UTF-8 bytes in unrelated lines are preserved verbatim.
        let raw = b"KEEP=\xff\xfe\nEBP_DOMAIN=old.example\n";
        fs::write(&env_p, raw).unwrap();
        set_env_keys(&env_p, &[("EBP_DOMAIN", "new.example")]).unwrap();
        let after = fs::read(&env_p).unwrap();
        assert!(after.starts_with(b"KEEP=\xff\xfe\n"));
        assert!(after.ends_with(b"EBP_DOMAIN=new.example\n"));

        // Non-NotFound read errors (e.g. a directory at .env) fail cleanly instead of wiping.
        let bad_env = dir.join("env_dir");
        fs::create_dir(&bad_env).unwrap();
        assert!(set_env_keys(&bad_env, &[("A", "1")]).is_err());
        assert!(bad_env.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn address_helper_removes_directory_request_and_rolls_back_env_on_compose_failure() {
        let dir = temp_dir("addr-roll");
        let inbox = dir.join("updates/inbox");
        let status = dir.join("updates/status");
        fs::create_dir_all(&inbox).unwrap();
        fs::create_dir_all(&status).unwrap();

        let env_p = dir.join(".env");
        let orig_env = "EBP_DOMAIN=old.example.com\nEBP_PUBLIC_BASE_URL=https://old.example.com\n";
        fs::write(&env_p, orig_env).unwrap();

        // 1. A directory planted at address-request.json is removed cleanly and reported bad_request.
        let req_p = inbox.join("address-request.json");
        fs::create_dir(&req_p).unwrap();
        run_address_helper_with_docker(&dir, None, "/nonexistent-docker-bin").unwrap();
        assert!(!req_p.exists());
        let st1 = fs::read_to_string(status.join("address-status.json")).unwrap();
        assert!(st1.contains("\"code\":\"bad_request\""), "{st1}");

        // 2. When docker compose fails, .env is rolled back to orig_env and a symlink at
        //    address-last-run.log is replaced atomically without touching its target.
        let victim = dir.join("victim");
        fs::write(&victim, "untouched").unwrap();
        let log_p = status.join("address-last-run.log");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&victim, &log_p).unwrap();

        fs::write(
            &req_p,
            r#"{"action":"address","id":"0123456789abcdef0123","main":"pay.myshop.com","others":[]}"#,
        )
        .unwrap();
        run_address_helper_with_docker(&dir, None, "/nonexistent-docker-bin").unwrap();
        assert_eq!(fs::read_to_string(&env_p).unwrap(), orig_env);
        assert_eq!(fs::read_to_string(&victim).unwrap(), "untouched");
        let st2 = fs::read_to_string(status.join("address-status.json")).unwrap();
        assert!(
            st2.contains("\"state\":\"failed\",\"code\":\"restart_failed\""),
            "{st2}"
        );

        let _ = fs::remove_dir_all(&dir);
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

    #[test]
    fn read_regular_no_symlink_enforces_exact_size_and_file_type_checks() {
        let dir = temp_dir("read-reg");
        let max_bytes = 16usize;

        // Exact max_bytes regular file succeeds.
        let exact_p = dir.join("exact.txt");
        let payload = vec![b'x'; max_bytes];
        fs::write(&exact_p, &payload).unwrap();
        assert_eq!(
            read_regular_no_symlink(&exact_p, max_bytes).unwrap(),
            payload
        );

        // max_bytes + 1 and max_bytes + 2 fail with the pre-open size check.
        for extra in [1usize, 2] {
            let over_p = dir.join(format!("over_{extra}.txt"));
            fs::write(&over_p, vec![b'x'; max_bytes + extra]).unwrap();
            let err = read_regular_no_symlink(&over_p, max_bytes).unwrap_err();
            assert!(err.contains("too large"), "extra={extra}: {err}");
        }

        // Directory is rejected at the symlink/regular-file check.
        let sub_dir = dir.join("subdir");
        fs::create_dir(&sub_dir).unwrap();
        let dir_err = read_regular_no_symlink(&sub_dir, max_bytes).unwrap_err();
        assert!(dir_err.contains("regular file"), "{dir_err}");

        // Symlink to a valid regular file is rejected.
        #[cfg(unix)]
        {
            let link_p = dir.join("link.txt");
            std::os::unix::fs::symlink(&exact_p, &link_p).unwrap();
            let link_err = read_regular_no_symlink(&link_p, max_bytes).unwrap_err();
            assert!(link_err.contains("not a symlink"), "{link_err}");
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
