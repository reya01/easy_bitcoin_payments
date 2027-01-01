//! Repository safety invariants enforced directly by `cargo test` in pure Rust.
//!
//! Brings the repo's safety guards (SQL parameter binding, pinned `barkd`
//! OpenAPI field contract, container image digest pinning, Render blueprint
//! wallet-disk rules, and committed private-key / token scanning) into the
//! standard Rust test suite with zero extra dependencies.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_files_with_ext(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    items.sort();
    for path in items {
        if path.is_dir() {
            collect_files_with_ext(&path, ext, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(path);
        }
    }
}

// ---------------------------------------------------------------------------
// 1. SQL parameter-binding safety (mirrors scripts/check_sql_safety.py)
// ---------------------------------------------------------------------------

const SQL_WORDS: &[&str] = &[
    "SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP", "PRAGMA", "ATTACH", "WHERE",
    "ORDER BY", "LIMIT", "FROM",
];

const SQL_ALLOWED: &[(&str, &str)] = &[
    ("src/invoice.rs", "let mut stmt = conn.prepare(&format!("),
    (
        "src/invoice.rs",
        "&format!(\"SELECT {ONCHAIN_HOLD_SQL} FROM invoices WHERE id = ?2\"),",
    ),
    (
        "src/backup.rs",
        "conn.query_row(&format!(\"SELECT COUNT(*) FROM {table}\"), [], |r| r.get(0))",
    ),
    (
        "src/backup.rs",
        ".query_row(&format!(\"SELECT count(*) FROM {table}\"), [], |r| r.get(0))",
    ),
    (
        "src/webhook_outbox.rs",
        "&format!(\"SELECT COUNT(*) FROM webhook_deliveries WHERE {where_sql}\"),",
    ),
];

fn find_builder_end(s: &str) -> Option<usize> {
    for needle in ["format!(", "push_str(", "concat!("] {
        if let Some(pos) = s.find(needle) {
            return Some(pos + needle.len());
        }
    }
    None
}

fn extract_first_string_literal(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let start = bytes.iter().position(|&b| b == b'"')? + 1;
    let mut out = String::new();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                out.push('\\');
                out.push(bytes[i + 1] as char);
                i += 2;
            }
            b'"' => return Some(out),
            b => {
                out.push(b as char);
                i += 1;
            }
        }
    }
    None
}

fn strip_param_number_placeholders(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'?' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(close) = s[i + 2..].find('}') {
                out.push_str("?N");
                i = i + 2 + close + 1;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn contains_sql_word(s: &str) -> bool {
    let bytes = s.as_bytes();
    for &word in SQL_WORDS {
        let mut offset = 0;
        while let Some(pos) = s[offset..].find(word) {
            let abs = offset + pos;
            let end = abs + word.len();
            let left_ok =
                abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
            let right_ok =
                end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
            if left_ok && right_ok {
                return true;
            }
            offset = abs + 1;
        }
    }
    false
}

fn has_format_placeholder(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                i += 2;
                continue;
            }
            if let Some(rel_close) = s[i + 1..].find('}') {
                let inner = &s[i + 1..i + 1 + rel_close];
                if inner.is_empty() {
                    return true;
                }
                let head = inner.split(':').next().unwrap_or(inner);
                if let Some(first) = head.bytes().next() {
                    if (first.is_ascii_alphabetic() || first == b'_')
                        && head.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

#[test]
fn sql_queries_use_bound_parameters() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_files_with_ext(&root.join("src"), "rs", &mut files);
    assert!(!files.is_empty(), "expected Rust source files under src/");

    let mut bad = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (i, &line) in lines.iter().enumerate() {
            if find_builder_end(line).is_none() {
                continue;
            }
            let mut stmt = Vec::new();
            for &l in lines.iter().skip(i).take(8) {
                stmt.push(l);
                if l.trim_end().ends_with(';') {
                    break;
                }
            }
            let joined = stmt.join(" ");
            let Some(start) = find_builder_end(&joined) else {
                continue;
            };
            let Some(lit) = extract_first_string_literal(&joined[start..]) else {
                continue;
            };
            let cleaned = strip_param_number_placeholders(&lit);
            if contains_sql_word(&cleaned) && has_format_placeholder(&cleaned) {
                let trimmed = line.trim();
                let allowed = SQL_ALLOWED.iter().any(|&(f, l)| rel == f && trimmed == l);
                if !allowed {
                    bad.push(format!("{rel}:{}: {trimmed}", i + 1));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "SQL text built with format!/push_str instead of bound parameters:\n{}",
        bad.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 2. Field-level barkd OpenAPI contract (mirrors scripts/check_barkd_contract.py)
// ---------------------------------------------------------------------------

fn resolve_schema<'a>(
    mut node: &'a Value,
    schemas: &'a serde_json::Map<String, Value>,
) -> &'a Value {
    while let Some(ref_str) = node.get("$ref").and_then(Value::as_str) {
        let name = ref_str.rsplit('/').next().unwrap_or(ref_str);
        match schemas.get(name) {
            Some(target) => node = target,
            None => break,
        }
    }
    node
}

fn schema_variants<'a>(
    node: &'a Value,
    schemas: &'a serde_json::Map<String, Value>,
    depth: usize,
) -> Vec<&'a Value> {
    let resolved = resolve_schema(node, schemas);
    if !resolved.is_object() || depth > 8 {
        return Vec::new();
    }
    let mut out = vec![resolved];
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(arr) = resolved.get(key).and_then(Value::as_array) {
            for sub in arr {
                out.extend(schema_variants(sub, schemas, depth + 1));
            }
        }
    }
    out
}

fn schema_props<'a>(
    node: &'a Value,
    schemas: &'a serde_json::Map<String, Value>,
) -> (BTreeMap<String, &'a Value>, BTreeSet<String>) {
    let mut merged = BTreeMap::new();
    let mut required = BTreeSet::new();
    for v in schema_variants(node, schemas, 0) {
        if let Some(props) = v.get("properties").and_then(Value::as_object) {
            for (k, val) in props {
                merged.insert(k.clone(), val);
            }
        }
        if let Some(req) = v.get("required").and_then(Value::as_array) {
            for r in req.iter().filter_map(Value::as_str) {
                required.insert(r.to_string());
            }
        }
    }
    (merged, required)
}

fn schema_has_path(node: &Value, dotted: &str, schemas: &serde_json::Map<String, Value>) -> bool {
    let (head, rest) = match dotted.split_once('.') {
        Some((h, r)) => (h, Some(r)),
        None => (dotted, None),
    };
    for v in schema_variants(node, schemas, 0) {
        if v.get("type").and_then(Value::as_str) == Some("array") || v.get("items").is_some() {
            if let Some(items) = v.get("items") {
                if schema_has_path(items, dotted, schemas) {
                    return true;
                }
            }
        }
    }
    let (props, _) = schema_props(node, schemas);
    let Some(child) = props.get(head) else {
        return false;
    };
    match rest {
        Some(r) => schema_has_path(child, r, schemas),
        None => true,
    }
}

fn json_schema_of(content: Option<&Value>) -> Option<&Value> {
    content?.get("application/json")?.get("schema")
}

#[test]
fn barkd_contract_matches_pinned_openapi() {
    let root = repo_root();
    let spec: Value =
        serde_json::from_str(&fs::read_to_string(root.join("docs/barkd-openapi.json")).unwrap())
            .unwrap();
    let table: Value =
        serde_json::from_str(&fs::read_to_string(root.join("docs/barkd-contract.json")).unwrap())
            .unwrap();
    let schemas = spec
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(Value::as_object)
        .expect("OpenAPI spec must have components.schemas");

    let mut errors = Vec::new();
    let mut checked = 0usize;
    let endpoints = table
        .get("endpoints")
        .and_then(Value::as_array)
        .expect("barkd-contract.json must have endpoints array");

    for e in endpoints {
        let method_orig = e["method"].as_str().unwrap();
        let path_orig = e["path"].as_str().unwrap();
        let method = method_orig.to_ascii_lowercase();
        let full_path = format!("/api/v1{path_orig}");
        let label = format!("{method_orig} {path_orig}");

        let Some(op) = spec["paths"].get(&full_path).and_then(|p| p.get(&method)) else {
            errors.push(format!("{label}: not in the pinned spec"));
            continue;
        };
        checked += 1;
        if op.get("deprecated").and_then(Value::as_bool) == Some(true) {
            errors.push(format!("{label}: DEPRECATED in the pinned spec"));
        }

        if let Some(sends_arr) = e.get("sends").and_then(Value::as_array) {
            let sends: BTreeSet<String> = sends_arr
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect();
            let body = json_schema_of(op.get("requestBody").and_then(|rb| rb.get("content")));
            let (sp, req) = match body {
                Some(b) => schema_props(b, schemas),
                None => (BTreeMap::new(), BTreeSet::new()),
            };
            for f in &sends {
                if !sp.contains_key(f) {
                    errors.push(format!(
                        "{label}: we send '{f}' but the request schema has no such field"
                    ));
                }
            }
            for f in req.difference(&sends) {
                errors.push(format!("{label}: spec REQUIRES '{f}' but we never send it"));
            }
            if body.is_none() && !sends.is_empty() {
                errors.push(format!("{label}: we send a body but the spec defines none"));
            }
        }

        let mut qspec = BTreeMap::new();
        if let Some(params) = op.get("parameters").and_then(Value::as_array) {
            for p in params {
                let p = resolve_schema(p, schemas);
                if p.get("in").and_then(Value::as_str) == Some("query") {
                    if let Some(name) = p.get("name").and_then(Value::as_str) {
                        qspec.insert(name.to_string(), p);
                    }
                }
            }
        }
        let queries: BTreeSet<String> = e
            .get("query")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        for q in &queries {
            if !qspec.contains_key(q) {
                errors.push(format!("{label}: query '{q}' is not a spec parameter"));
            }
        }
        for (name, p) in &qspec {
            if p.get("required").and_then(Value::as_bool) == Some(true) && !queries.contains(name) {
                errors.push(format!(
                    "{label}: spec REQUIRES query '{name}' but we never send it"
                ));
            }
        }

        let resp = json_schema_of(
            op.get("responses")
                .and_then(|r| r.get("200"))
                .and_then(|r| r.get("content")),
        );
        if let Some(reads) = e.get("reads").and_then(Value::as_array) {
            for f in reads.iter().filter_map(Value::as_str) {
                if resp.is_none_or(|r| !schema_has_path(r, f, schemas)) {
                    errors.push(format!(
                        "{label}: we read '{f}' but the 200 response schema has no such field"
                    ));
                }
            }
        }
    }

    assert!(checked > 0, "expected at least one barkd endpoint checked");
    assert!(
        errors.is_empty(),
        "barkd contract mismatches:\n{}",
        errors.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 3. Container image digest pinning (mirrors scripts/check_image_pins.py)
// ---------------------------------------------------------------------------

fn is_pinned(image_ref: &str) -> bool {
    image_ref.contains("@sha256:")
}

fn is_public_image_token(tok: &str) -> bool {
    let clean = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
    let Some((repo, _tag)) = clean.split_once(':') else {
        return false;
    };
    let repo = repo
        .strip_prefix("docker.io/")
        .or_else(|| repo.strip_prefix("ghcr.io/"))
        .or_else(|| repo.strip_prefix("quay.io/"))
        .unwrap_or(repo);
    let repo = repo.strip_prefix("library/").unwrap_or(repo);
    matches!(
        repo,
        "ubuntu" | "debian" | "alpine" | "busybox" | "caddy" | "rust" | "python" | "node"
    ) || repo.starts_with("secondark/")
}

#[test]
fn all_container_images_are_pinned_by_digest() {
    let root = repo_root();
    let mut bad = Vec::new();

    // 1. Dockerfile and docker/*Dockerfile
    let mut dockerfiles = vec![root.join("Dockerfile")];
    if let Ok(entries) = fs::read_dir(root.join("docker")) {
        let mut extra: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("Dockerfile"))
            })
            .collect();
        extra.sort();
        dockerfiles.extend(extra);
    }

    for path in dockerfiles {
        let rel = path.strip_prefix(&root).unwrap().to_string_lossy();
        let mut stages = BTreeSet::new();
        for (idx, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens
                .first()
                .is_none_or(|t| !t.eq_ignore_ascii_case("FROM"))
            {
                continue;
            }
            let mut pos = 1;
            if tokens
                .get(pos)
                .is_some_and(|t| t.starts_with("--platform="))
            {
                pos += 1;
            }
            let Some(&image_ref) = tokens.get(pos) else {
                continue;
            };
            if !stages.contains(&image_ref.to_ascii_lowercase())
                && image_ref != "scratch"
                && !is_pinned(image_ref)
            {
                bad.push(format!("{rel}:{}: {image_ref}", idx + 1));
            }
            if tokens
                .get(pos + 1)
                .is_some_and(|t| t.eq_ignore_ascii_case("AS"))
            {
                if let Some(&alias) = tokens.get(pos + 2) {
                    stages.insert(alias.to_ascii_lowercase());
                }
            }
        }
    }

    // 2. docker-compose.yml
    for (idx, line) in fs::read_to_string(root.join("docker-compose.yml"))
        .unwrap()
        .lines()
        .enumerate()
    {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("image:") {
            if let Some(image_ref) = rest.split_whitespace().next() {
                if !image_ref.starts_with("${") && !is_pinned(image_ref) {
                    bad.push(format!("docker-compose.yml:{}: {image_ref}", idx + 1));
                }
            }
        }
    }

    // 3. Public images pulled in .github/workflows/*.yml
    let mut workflows = Vec::new();
    collect_files_with_ext(&root.join(".github/workflows"), "yml", &mut workflows);
    for path in workflows {
        let rel = path.strip_prefix(&root).unwrap().to_string_lossy();
        for (idx, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
            let has_docker_cmd = line.contains("docker run")
                || line.contains("docker pull")
                || line.contains("docker create");
            if !has_docker_cmd {
                continue;
            }
            for tok in line.split_whitespace() {
                if is_public_image_token(tok) && !is_pinned(tok) {
                    bad.push(format!("{rel}:{}: {tok}", idx + 1));
                }
            }
        }
    }

    assert!(
        bad.is_empty(),
        "Container images not pinned by @sha256 digest:\n{}",
        bad.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 4. Render blueprint wallet-disk & digest guards (mirrors check_render_blueprints.py)
// ---------------------------------------------------------------------------

fn parse_simple_yaml_kv(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim().trim_start_matches("- ").trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if val.is_empty() {
                if indent >= 4 {
                    section = key.to_string();
                } else {
                    section.clear();
                }
            } else if indent >= 6 && !section.is_empty() {
                out.insert(format!("{section}.{key}"), val.to_string());
            } else {
                section.clear();
                out.insert(key.to_string(), val.to_string());
            }
        }
    }
    out
}

fn check_render_blueprint(path: &Path, image_variant: bool) -> Vec<String> {
    let kv = parse_simple_yaml_kv(&fs::read_to_string(path).unwrap());
    let mut errs = Vec::new();
    match kv.get("plan").map(String::as_str) {
        None | Some("free") => errs
            .push("plan must be a paid plan (free plan has no disk and erases the wallet)".into()),
        _ => {}
    }
    if kv.get("autoDeploy").map(String::as_str) != Some("false") {
        errs.push("autoDeploy must be false".into());
    }
    if kv.get("disk.mountPath").map(String::as_str) != Some("/data")
        || kv
            .get("disk.sizeGB")
            .and_then(|s| s.parse::<u64>().ok())
            .is_none_or(|n| n == 0)
    {
        errs.push("a persistent disk must be mounted at /data with positive sizeGB".into());
    }
    if kv.get("healthCheckPath").map(String::as_str) != Some("/api/v1/health") {
        errs.push("healthCheckPath must be /api/v1/health".into());
    }
    if image_variant {
        if kv.get("runtime").map(String::as_str) != Some("image") {
            errs.push("the image template must use runtime: image".into());
        }
        let url = kv.get("image.url").map(String::as_str).unwrap_or("");
        if url != "IMAGE_DIGEST_FROM_RELEASE_NOTES" && !url.contains("@sha256:") {
            errs.push("image.url must be the placeholder or an @sha256 digest".into());
        }
    } else if kv.get("runtime").map(String::as_str) != Some("docker") {
        errs.push("render.yaml must use runtime: docker".into());
    }
    errs
}

#[test]
fn render_blueprints_protect_wallet_disk_and_digests() {
    let root = repo_root();
    for (rel, is_image) in [
        ("render.yaml", false),
        ("deploy/render-image.yaml.template", true),
    ] {
        let errs = check_render_blueprint(&root.join(rel), is_image);
        assert!(
            errs.is_empty(),
            "{rel} blueprint safety check failed:\n{}",
            errs.join("\n")
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Committed private-key / live-token scanner (replaces scripts/secret_scan.py)
// ---------------------------------------------------------------------------

fn walk_repo_text_files(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if matches!(name, ".git" | "target" | "node_modules" | "__pycache__") {
                continue;
            }
        }
        if path.is_dir() {
            walk_repo_text_files(&path, root, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel == "tests/repo_safety.rs" || rel == "scripts/test_check_secrets_pii.py" {
                continue;
            }
            out.push(path);
        }
    }
}

fn looks_like_wif_key(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    let valid_len = match bytes.first().copied() {
        Some(b'5') => {
            bytes.len() == 51 && matches!(bytes.get(1).copied(), Some(b'H' | b'J' | b'K'))
        }
        Some(b'9') => bytes.len() == 51,
        Some(b'K' | b'L' | b'c') => bytes.len() == 52,
        _ => false,
    };
    if !valid_len {
        return false;
    }
    let is_base58 = |b: u8| matches!(b, b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z');
    if !bytes.iter().all(|&b| is_base58(b)) {
        return false;
    }
    let has_digit = bytes.iter().any(|b| b.is_ascii_digit());
    let has_upper = bytes.iter().any(|b| b.is_ascii_uppercase());
    let has_lower = bytes.iter().any(|b| b.is_ascii_lowercase());
    has_digit && has_upper && has_lower
}

fn looks_like_nostr_nsec(tok: &str) -> bool {
    let Some(rest) = tok.strip_prefix("nsec1") else {
        return false;
    };
    rest.len() == 58
        && rest
            .bytes()
            .all(|b| b"qpzry9x8gf2tvdw0s3jn54khce6mua7l".contains(&b))
}

fn looks_like_extended_privkey(tok: &str) -> bool {
    let Some(rest) = tok
        .strip_prefix("xprv")
        .or_else(|| tok.strip_prefix("yprv"))
        .or_else(|| tok.strip_prefix("zprv"))
        .or_else(|| tok.strip_prefix("tprv"))
    else {
        return false;
    };
    let is_base58 = |b: u8| matches!(b, b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z');
    rest.len() >= 90 && rest.bytes().all(is_base58)
}

fn looks_like_provider_token(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("github_pat_") {
        return rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
        if let Some(rest) = tok.strip_prefix(prefix) {
            return rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric());
        }
    }
    for prefix in ["dop_v1_", "doo_v1_"] {
        if let Some(rest) = tok.strip_prefix(prefix) {
            return rest.len() >= 32 && rest.bytes().all(|b| b.is_ascii_hexdigit());
        }
    }
    if let Some(rest) = tok.strip_prefix("AKIA") {
        return rest.len() == 16
            && rest
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    }
    false
}

fn has_nwc_secret_uri(line: &str) -> bool {
    let Some(pos) = line.find("nostr+walletconnect://") else {
        return false;
    };
    let uri = line[pos..]
        .split(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .next()
        .unwrap_or("");
    for needle in ["?secret=", "&secret="] {
        if let Some(sp) = uri.find(needle) {
            let val: String = uri[sp + needle.len()..]
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            if val.len() >= 32 {
                return true;
            }
        }
    }
    false
}

fn contains_consumer_email_pii(line: &str) -> bool {
    const DOMAINS: &[&str] = &[
        "@gmail.com",
        "@googlemail.com",
        "@proton.me",
        "@protonmail.com",
        "@pm.me",
        "@icloud.com",
        "@me.com",
        "@yahoo.com",
        "@outlook.com",
        "@hotmail.com",
        "@live.com",
        "@msn.com",
        "@fastmail.com",
        "@hey.com",
        "@tuta.io",
        "@tutanota.com",
        "@aol.com",
    ];
    let lower = line.to_ascii_lowercase();
    for dom in DOMAINS {
        let mut offset = 0;
        while let Some(pos) = lower[offset..].find(dom) {
            let abs = offset + pos;
            let after = abs + dom.len();
            let before_ok = abs > 0 && lower.as_bytes()[abs - 1].is_ascii_alphanumeric();
            let after_ok = after == lower.len()
                || !(lower.as_bytes()[after].is_ascii_alphanumeric()
                    || lower.as_bytes()[after] == b'.'
                    || lower.as_bytes()[after] == b'-');
            if before_ok && after_ok {
                return true;
            }
            offset = abs + 1;
        }
    }
    false
}

#[test]
fn no_live_private_keys_or_tokens_committed() {
    let root = repo_root();
    let mut files = Vec::new();
    walk_repo_text_files(&root, &root, &mut files);

    let pem_markers = [
        "-----BEGIN PRIVATE KEY-----",
        "-----BEGIN RSA PRIVATE KEY-----",
        "-----BEGIN EC PRIVATE KEY-----",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        "-----BEGIN PGP PRIVATE KEY BLOCK-----",
    ];
    let env_secret_vars = [
        "EBP_BARKD_TOKEN=",
        "EBP_KEY_ENCRYPTION_KEY=",
        "EBP_ADMIN_TOKEN=",
        "EBP_BRANTA_HMAC_SECRET=",
        "EBP_SETUP_TOKEN=",
    ];
    let mut hits = Vec::new();

    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for (idx, line) in text.lines().enumerate() {
            for marker in pem_markers {
                if line.contains(marker) {
                    hits.push(format!("{rel}:{}: private key marker ({marker})", idx + 1));
                }
            }
            for var_eq in env_secret_vars {
                if let Some(pos) = line.find(var_eq) {
                    let after = &line[pos + var_eq.len()..];
                    let token_part: String = after
                        .trim_start_matches(['\'', '"'])
                        .chars()
                        .take_while(|c| {
                            c.is_ascii_alphanumeric() || matches!(*c, '_' | '-' | '/' | '+' | '=')
                        })
                        .collect();
                    let low = token_part.to_ascii_lowercase();
                    let is_placeholder = low.contains("example")
                        || low.contains("placeholder")
                        || low.contains("changeme")
                        || low.contains("your_");
                    if token_part.len() >= 16 && !is_placeholder {
                        let name = var_eq.trim_end_matches('=');
                        hits.push(format!("{rel}:{}: literal {name} value committed", idx + 1));
                    }
                }
            }
            if has_nwc_secret_uri(line) {
                hits.push(format!(
                    "{rel}:{}: Nostr Wallet Connect URI with secret committed",
                    idx + 1
                ));
            }
            if contains_consumer_email_pii(line) {
                hits.push(format!(
                    "{rel}:{}: personal email address (PII) committed",
                    idx + 1
                ));
            }
            if rel != "Cargo.lock" {
                for tok in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                    if looks_like_provider_token(tok) {
                        hits.push(format!(
                            "{rel}:{}: possible provider API token committed",
                            idx + 1
                        ));
                    }
                }
                for tok in line.split(|c: char| !c.is_ascii_alphanumeric()) {
                    if looks_like_wif_key(tok) {
                        hits.push(format!(
                            "{rel}:{}: possible Bitcoin WIF private key committed",
                            idx + 1
                        ));
                    } else if looks_like_nostr_nsec(tok) {
                        hits.push(format!(
                            "{rel}:{}: possible Nostr nsec private key committed",
                            idx + 1
                        ));
                    } else if looks_like_extended_privkey(tok) {
                        hits.push(format!(
                            "{rel}:{}: possible Bitcoin extended private key committed",
                            idx + 1
                        ));
                    }
                }
            }
        }
    }

    assert!(
        hits.is_empty(),
        "Potential committed secret(s) or PII detected:\n{}",
        hits.join("\n")
    );
}

#[test]
fn repo_safety_guards_detect_synthetic_violations() {
    // Construct synthetic WIF-shaped Base58 strings dynamically so no literal
    // key-like token appears in source.
    let body49 = "p28f7K9mQ3nR5tV8wX2yZ4aB6cD7eF9gH1jK2mN3pQ4rS5tU6";
    assert_eq!(body49.len(), 49);
    let wif_uncomp = format!("5H{body49}");
    let wif_comp = format!("Kw{body49}A");
    let wif_testnet = format!("cV{body49}9");
    assert!(looks_like_wif_key(&wif_uncomp), "5H uncompressed WIF");
    assert!(looks_like_wif_key(&wif_comp), "K compressed WIF");
    assert!(looks_like_wif_key(&wif_testnet), "c testnet WIF");
    // Non-Base58 characters (0, O, I, l), wrong lengths, and all-lowercase hex must not trigger.
    assert!(!looks_like_wif_key(&format!("5H0{}", &body49[1..])));
    assert!(!looks_like_wif_key(&format!("K{}", "a".repeat(51))));
    assert!(!looks_like_wif_key("short_token"));

    // Synthetic Nostr nsec, extended private key, provider tokens, NWC URI, and consumer email PII.
    let nsec = format!("nsec1{}2tvdw0s3", "qpzry9x8gf".repeat(5));
    assert!(looks_like_nostr_nsec(&nsec));
    assert!(!looks_like_nostr_nsec("npub1short"));
    let xprv = format!("xprv{}", "9s21ZrQH143K".repeat(9));
    assert!(looks_like_extended_privkey(&xprv));
    assert!(looks_like_provider_token(&format!(
        "ghp_{}",
        "Ab12Cd34Ef".repeat(3)
    )));
    assert!(looks_like_provider_token(&format!(
        "dop_v1_{}",
        "a1b2c3d4".repeat(8)
    )));
    assert!(has_nwc_secret_uri(&format!(
        "nostr+walletconnect://{}?relay=wss://r.example&secret={}",
        "a".repeat(64),
        "f".repeat(64)
    )));
    assert!(!has_nwc_secret_uri("nostr+walletconnect:// URI docs"));
    assert!(contains_consumer_email_pii(&format!(
        "email: alice{}gmail.com",
        "@"
    )));
    assert!(!contains_consumer_email_pii("email: buyer@example.com"));

    // SQL interpolation guard flags dynamic format placeholders while allowing clean parameter numbers.
    let bad_sql = "SELECT * FROM invoices WHERE id = '{}'";
    assert!(contains_sql_word(bad_sql) && has_format_placeholder(bad_sql));
    let safe_sql = "SELECT * FROM invoices WHERE id = ?1 AND status = ?2";
    assert!(contains_sql_word(safe_sql));
    assert!(!has_format_placeholder(&strip_param_number_placeholders(
        safe_sql
    )));

    // Container image pin helper requires @sha256:<64 hex>.
    assert!(is_pinned(&format!(
        "rust:1-bookworm@sha256:{}",
        "a".repeat(64)
    )));
    assert!(!is_pinned("rust:1-bookworm"));
}

#[test]
fn caddyfile_overwrites_client_x_forwarded_for() {
    let caddyfile = fs::read_to_string(repo_root().join("docker/Caddyfile")).unwrap();
    let proxy_blocks = caddyfile.matches("reverse_proxy ebp:8080").count();
    let xff_pins = caddyfile
        .matches("header_up X-Forwarded-For {remote_host}")
        .count();
    assert!(
        proxy_blocks >= 2,
        "expected reverse_proxy ebp:8080 blocks in docker/Caddyfile, found {proxy_blocks}"
    );
    assert_eq!(
        xff_pins, proxy_blocks,
        "every `reverse_proxy ebp:8080` in docker/Caddyfile must explicitly set \
         `header_up X-Forwarded-For {{remote_host}}` so client-supplied XFF lines are overwritten"
    );
    assert!(
        caddyfile.contains("@pay_link_images path /api/v1/admin/pay-links/*/image"),
        "docker/Caddyfile must allow Pay Page photo uploads up to 250 KiB (above the 64 KiB default cap)"
    );
    let not_uploads_line = caddyfile
        .lines()
        .find(|l| l.contains("@not_uploads"))
        .expect("missing @not_uploads matcher in docker/Caddyfile");
    assert!(
        not_uploads_line.contains("/api/v1/admin/pay-links/*/image"),
        "docker/Caddyfile @not_uploads must exclude /api/v1/admin/pay-links/*/image"
    );
}

#[test]
fn one_gb_vps_ram_guardrails_are_preserved() {
    // 1. Default docker-compose.yml stays lean (ebp + caddy only, bounded Caddy
    //    GC/memory, log rotation for 25 GB disks, and no cpus > 1 on ebp).
    let compose = fs::read_to_string(repo_root().join("docker-compose.yml")).unwrap();
    let mut in_services = false;
    let mut services: Vec<String> = Vec::new();
    let mut current_service = String::new();
    let mut ebp_cpus_over_one = false;
    for line in compose.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            in_services = trimmed == "services:";
            current_service.clear();
            continue;
        }
        if in_services
            && line.starts_with("  ")
            && !line.starts_with("   ")
            && trimmed.ends_with(':')
        {
            current_service = trimmed.trim_end_matches(':').to_string();
            services.push(current_service.clone());
            continue;
        }
        if in_services && current_service == "ebp" && trimmed.starts_with("cpus:") {
            let val = trimmed
                .trim_start_matches("cpus:")
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if val.parse::<f64>().is_ok_and(|n| n > 1.0) {
                ebp_cpus_over_one = true;
            }
        }
    }
    assert_eq!(
        services,
        vec!["ebp", "caddy"],
        "default docker-compose.yml must only run `ebp` and `caddy` to stay within the 1 GB RAM beginner VPS budget"
    );
    assert!(
        !ebp_cpus_over_one,
        "docker-compose.yml must not set `cpus` > 1 on `ebp` (rejected on 1-vCPU droplets)"
    );
    assert!(
        compose.contains("GOMEMLIMIT: \"128MiB\""),
        "docker-compose.yml must keep GOMEMLIMIT: \"128MiB\" on caddy for 1 GB RAM VPSs"
    );
    assert!(
        compose.contains("mem_limit: 256m"),
        "docker-compose.yml must keep mem_limit: 256m on caddy"
    );
    assert!(
        compose.matches("driver: json-file").count() >= 2
            && compose.matches("max-size:").count() >= 2
            && compose.matches("max-file:").count() >= 2,
        "docker-compose.yml must keep json-file log rotation (max-size + max-file) on both ebp and caddy"
    );

    // 2. Cloud-init creates 2 GB swap early in bootcmd (before package_upgrade).
    let cloud_init = fs::read_to_string(repo_root().join("deploy/cloud-init.yaml")).unwrap();
    let bootcmd_pos = cloud_init
        .find("bootcmd:")
        .expect("deploy/cloud-init.yaml must define bootcmd: for early 1 GB VPS swap");
    let swap_pos = cloud_init
        .find("/swapfile")
        .expect("deploy/cloud-init.yaml must create /swapfile for 1 GB VPSs");
    let upgrade_pos = cloud_init
        .find("package_upgrade:")
        .expect("deploy/cloud-init.yaml missing package_upgrade:");
    assert!(
        bootcmd_pos < swap_pos && swap_pos < upgrade_pos,
        "deploy/cloud-init.yaml must create /swapfile inside bootcmd: before package_upgrade:"
    );

    // 3. SQLite keeps bounded 4 MiB page cache and mmap disabled on both live
    //    connections and backup/restore connections.
    for rel in ["src/db.rs", "src/backup.rs"] {
        let src = fs::read_to_string(repo_root().join(rel)).unwrap();
        assert!(
            src.contains("PRAGMA cache_size = -4000;"),
            "{rel} must preserve PRAGMA cache_size = -4000; for 1 GB RAM VPSs"
        );
        assert!(
            src.contains("PRAGMA mmap_size = 0;"),
            "{rel} must preserve PRAGMA mmap_size = 0; for 1 GB RAM VPSs"
        );
    }

    // 4. Pay Page image cache remains explicitly byte-bounded (<= 8 MiB).
    let pay_links_images =
        fs::read_to_string(repo_root().join("src/routes/pay_links/images.rs")).unwrap();
    assert!(
        pay_links_images.contains("const MAX_CACHED_IMAGE_BYTES: usize = 8 * 1024 * 1024;"),
        "src/routes/pay_links/images.rs must keep PayLinkImageCache capped at <= 8 MiB"
    );
}
