//! Guard: every route that checks the admin password must sit inside the password
//! brake, the group marked BRAKED-GROUP-START / BRAKED-GROUP-END in src/routes/mod.rs.
//!
//! Why: the brake (a few tries a minute and an hour per client, see src/ratelimit.rs) is
//! what stops a stolen sign-in session from also guessing the admin password. It is
//! applied to a group of routes, so a new screen that checks the password is only safe
//! if it is registered inside that group. The Home tab's "Update now" was once added
//! outside it; this test makes that mistake fail the build instead.
//!
//! How: it reads the source. A handler counts as "checks the password" when its function
//! calls one of PASSWORD_CHECKS, or calls another function of the same file that does.
//! Then every `.route(...)` registered outside the marked group must not be such a handler.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

/// Calls that check the admin password itself.
const PASSWORD_CHECKS: &[&str] = &[
    "verify_login_slow(",
    "check_password(",
    "verify_login(",
    "require_password_and_second_step(",
];

/// If `bytes[i..]` starts a Rust comment, raw string literal, normal string literal,
/// or char/byte literal (like `'"'`, `b'{'`), return the byte index immediately
/// after it; otherwise return `None`.
fn skip_rust_non_code(bytes: &[u8], i: usize) -> Option<usize> {
    let len = bytes.len();
    // Line comment `//...\n`
    if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
        let mut j = i + 2;
        while j < len && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(j);
    }
    // Nested block comment `/* ... */`
    if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
        let mut j = i + 2;
        let mut depth = 1usize;
        while j + 1 < len && depth > 0 {
            if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                depth += 1;
                j += 2;
            } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        return Some(j);
    }
    // Raw string literal: `r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`
    let raw_start = if bytes[i] == b'r' {
        let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        (!prev_ident).then_some(i + 1)
    } else if (bytes[i] == b'b' || bytes[i] == b'c') && i + 1 < len && bytes[i + 1] == b'r' {
        let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        (!prev_ident).then_some(i + 2)
    } else {
        None
    };
    if let Some(mut j) = raw_start {
        let mut hashes = 0usize;
        while j < len && bytes[j] == b'#' {
            hashes += 1;
            j += 1;
        }
        if j < len && bytes[j] == b'"' {
            j += 1;
            while j < len {
                if bytes[j] == b'"' {
                    let mut h = 0usize;
                    while h < hashes && j + 1 + h < len && bytes[j + 1 + h] == b'#' {
                        h += 1;
                    }
                    if h == hashes {
                        return Some(j + 1 + hashes);
                    }
                }
                j += 1;
            }
            return Some(len);
        }
    }
    // Normal string literal `"..."`
    if bytes[i] == b'"' {
        let mut j = i + 1;
        while j < len {
            if bytes[j] == b'\\' {
                j = (j + 2).min(len);
            } else if bytes[j] == b'"' {
                return Some(j + 1);
            } else {
                j += 1;
            }
        }
        return Some(len);
    }
    // Single-quoted char/byte literal (`'"'`, `'\\'`, `'\''`, `b'{'`), NOT lifetimes (`'a`).
    if bytes[i] == b'\'' {
        if i + 2 < len && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
            return Some(i + 3);
        }
        if i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
            return Some(i + 4);
        }
    }
    None
}

/// Remove only `#[cfg(test)]`-annotated items (e.g. `#[cfg(test)] mod tests { ... }`,
/// `#[cfg(test)] mod tests;`, or `#[cfg(test)] fn helper() { ... }`) without
/// truncating production items that may appear later in the same file.
fn strip_cfg_test_items(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        if let Some(next_i) = skip_rust_non_code(bytes, i) {
            out.push_str(&src[i..next_i]);
            i = next_i;
            continue;
        }
        // Detect `#[cfg(test)]` (allowing whitespace inside the attribute).
        if bytes[i] == b'#' && i + 1 < len && bytes[i + 1] == b'[' {
            if let Some(attr_end) = src[i..].find(']') {
                let inner: String = src[i + 2..i + attr_end]
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if inner == "cfg(test)" {
                    i += attr_end + 1;
                    // Skip any stacked outer attributes and the single following item
                    // (`... { ... }` or `...;`).
                    let mut brace_depth = 0usize;
                    let mut entered_block = false;
                    while i < len {
                        if let Some(next_i) = skip_rust_non_code(bytes, i) {
                            i = next_i;
                            continue;
                        }
                        if bytes[i] == b'{' {
                            brace_depth += 1;
                            entered_block = true;
                            i += 1;
                            continue;
                        }
                        if bytes[i] == b'}' && brace_depth > 0 {
                            brace_depth -= 1;
                            i += 1;
                            if entered_block && brace_depth == 0 {
                                break;
                            }
                            continue;
                        }
                        if bytes[i] == b';' && !entered_block {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                    out.push('\n');
                    continue;
                }
            }
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// (function name, its text) for each top-level function of a file, `#[cfg(test)]` items omitted.
fn functions(src: &str) -> Vec<(String, String)> {
    let cleaned = strip_cfg_test_items(src);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in cleaned.lines() {
        let head = line
            .strip_prefix("pub(crate) ")
            .or_else(|| line.strip_prefix("pub "))
            .unwrap_or(line);
        let head = head.strip_prefix("async ").unwrap_or(head);
        if let Some(rest) = head.strip_prefix("fn ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            out.push((name, String::new()));
        }
        if let Some((_, body)) = out.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    out
}

/// Does `text` call a function called `name` (not just contain it inside a longer word)?
fn calls(text: &str, name: &str) -> bool {
    let needle = format!("{name}(");
    text.match_indices(&needle).any(|(i, _)| {
        text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// The functions of one file that check the password, directly or through another
/// function of the same file.
fn password_checkers(fns: &[(String, String)]) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = fns
        .iter()
        .filter(|(_, body)| PASSWORD_CHECKS.iter().any(|t| body.contains(t)))
        .map(|(name, _)| name.clone())
        .collect();
    loop {
        let before = set.len();
        for (name, body) in fns {
            if set.contains(name) {
                continue;
            }
            let reaches = set.iter().any(|c| calls(body, c));
            if reaches {
                set.insert(name.clone());
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

struct Route {
    path: String,
    module: String,
    handler: String,
    braked: bool,
}

/// Every `.route("/path", ...)` handler in `src/routes/mod.rs` (including
/// `get`, `post`, `put`, `patch`, `delete` and chained method handlers), and
/// whether it sits between the brake markers.
fn routes(mod_rs: &str) -> Vec<Route> {
    let start = mod_rs
        .find("BRAKED-GROUP-START")
        .expect("the BRAKED-GROUP-START marker is missing from src/routes/mod.rs");
    let end = mod_rs
        .find("BRAKED-GROUP-END")
        .expect("the BRAKED-GROUP-END marker is missing from src/routes/mod.rs");
    assert!(start < end, "the brake markers are the wrong way round");

    const VERBS: &[&str] = &["get(", "post(", "put(", "patch(", "delete("];

    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = mod_rs[at..].find(".route(") {
        let pos = at + i;
        at = pos + ".route(".len();
        let rest = &mod_rs[at..];
        // This route's own text ends where the next route starts.
        let window = &rest[..rest.find(".route(").unwrap_or(rest.len())];
        let Some(q1) = window.find('"') else { continue };
        let Some(q2) = window[q1 + 1..].find('"') else {
            continue;
        };
        let path = window[q1 + 1..q1 + 1 + q2].to_string();
        let after = &window[q1 + q2 + 2..];
        let braked = pos > start && pos < end;

        // Collect every HTTP verb handler on this route (e.g. `patch(a::b).delete(a::c)`).
        let mut verb_matches: Vec<(usize, usize)> = Vec::new();
        for verb in VERBS {
            for (idx, _) in after.match_indices(verb) {
                let preceded_by_ident = after[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_');
                if !preceded_by_ident {
                    verb_matches.push((idx, verb.len()));
                }
            }
        }
        verb_matches.sort_unstable();

        for (idx, vlen) in verb_matches {
            let call = &after[idx + vlen..];
            let Some(close) = call.find(')') else {
                continue;
            };
            let arg = call[..close].trim();
            if arg.is_empty()
                || !arg
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
            {
                continue;
            }
            let Some(sep) = arg.rfind("::") else {
                continue;
            };
            let handler = &arg[sep + 2..];
            let before = &arg[..sep];
            let module = before.rsplit("::").next().unwrap_or("");
            if module.is_empty() || handler.is_empty() {
                continue;
            }
            out.push(Route {
                path: path.clone(),
                module: module.to_string(),
                handler: handler.to_string(),
                braked,
            });
        }
    }
    out
}

fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs")
            && path.file_name().and_then(|n| n.to_str()) != Some("tests.rs")
        {
            out.push(path);
        }
    }
}

/// Collect top-level functions per route module, recursing into module
/// subdirectories (such as `src/routes/pay_links/*.rs` and `src/routes/setup/*.rs`).
fn collect_route_module_functions(
    dir: &std::path::Path,
) -> BTreeMap<String, Vec<(String, String)>> {
    let mut module_fns: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            let Some(module) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let mut subfiles = Vec::new();
            collect_rs_files(&path, &mut subfiles);
            let list = module_fns.entry(module.to_string()).or_default();
            for file in subfiles {
                let src = fs::read_to_string(&file).unwrap();
                list.extend(functions(&src));
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let module = path.file_stem().unwrap().to_string_lossy().to_string();
            let src = fs::read_to_string(&path).unwrap();
            module_fns
                .entry(module)
                .or_default()
                .extend(functions(&src));
        }
    }
    module_fns
}

#[test]
fn every_route_that_checks_the_admin_password_sits_behind_the_brake() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/routes");

    // module (file or directory name) -> its functions that check the password
    let module_fns = collect_route_module_functions(&dir);
    assert!(
        module_fns
            .get("pay_links")
            .is_some_and(|fns| fns.iter().any(|(name, _)| name == "admin_update")),
        "guard must recurse into src/routes/pay_links/*.rs submodules"
    );
    let checkers: BTreeMap<String, BTreeSet<String>> = module_fns
        .into_iter()
        .map(|(module, fns)| (module, password_checkers(&fns)))
        .collect();
    let routes = routes(&fs::read_to_string(dir.join("mod.rs")).unwrap());
    assert!(
        routes.len() > 40,
        "only {} routes were read from src/routes/mod.rs; has the way routes are written changed? Fix this test.",
        routes.len()
    );
    assert!(
        routes
            .iter()
            .any(|r| r.module == "pay_links" && r.handler == "admin_update")
            && routes
                .iter()
                .any(|r| r.module == "pay_links" && r.handler == "admin_delete"),
        "guard must parse chained PATCH and DELETE handlers in src/routes/mod.rs"
    );

    // The guard itself still sees the password checks it exists to catch.
    for (module, handler) in [
        ("admin_session", "login"),
        ("admin_session", "change_password"),
        ("backup", "download"),
        ("payout", "change"),
        ("exit", "start"),
        ("exit", "claim"),
        ("twofa", "start"),
        ("twofa", "disable"),
        ("update_helper", "apply"),
    ] {
        assert!(
            checkers
                .get(module)
                .is_some_and(|set| set.contains(handler)),
            "{module}::{handler} should be seen as checking the password; the guard is out of date"
        );
    }

    let loose: Vec<String> = routes
        .iter()
        .filter(|r| {
            checkers
                .get(&r.module)
                .is_some_and(|set| set.contains(&r.handler))
        })
        .filter(|r| !r.braked)
        .map(|r| format!("{} ({}::{})", r.path, r.module, r.handler))
        .collect();
    assert!(
        loose.is_empty(),
        "these routes check the admin password but are outside the password brake; \
         move them into the group between BRAKED-GROUP-START and BRAKED-GROUP-END in \
         src/routes/mod.rs: {loose:?}"
    );

    // Every one of those is registered inside the group (so the markers still wrap them).
    let braked: BTreeSet<&str> = routes
        .iter()
        .filter(|r| r.braked)
        .map(|r| r.path.as_str())
        .collect();
    for path in [
        "/admin/login",
        "/admin/backup",
        "/admin/payout",
        "/admin/password",
        "/admin/update/apply",
    ] {
        assert!(
            braked.contains(path),
            "{path} is not inside the brake group"
        );
    }
}

#[test]
fn the_guard_catches_a_password_route_left_outside() {
    // A pretend router file: single and chained PATCH/DELETE routes outside the markers, one inside.
    let mod_rs = r#"
        .route("/a/open", post(screens::open_one))
        .route("/a/item", axum::routing::patch(screens::patch_one).delete(screens::delete_one))
        // BRAKED-GROUP-START
        .route("/a/inside", post(screens::inside))
        // BRAKED-GROUP-END
    "#;
    let found = routes(mod_rs);
    assert_eq!(found.len(), 4);
    assert!(!found[0].braked && !found[1].braked && !found[2].braked && found[3].braked);
    assert_eq!(
        (found[0].module.as_str(), found[0].handler.as_str()),
        ("screens", "open_one")
    );
    assert_eq!(
        (found[1].module.as_str(), found[1].handler.as_str()),
        ("screens", "patch_one")
    );
    assert_eq!(
        (found[2].module.as_str(), found[2].handler.as_str()),
        ("screens", "delete_one")
    );

    // A handler that reaches the password check through a helper counts as checking it.
    let src = r#"
#[cfg(test)]
fn test_only_helper() { verify_login_slow(None, String::new()); }

#[cfg(test)]
mod early_tests {
    fn dummy() { let _ = "{ nested }"; }
}

async fn helper(p: String) { verify_login_slow(None, p).await; }
pub async fn open_one() { helper(String::new()).await; }
pub async fn inside() {}
pub async fn unrelated() { restart_helper(); }
"#;
    let set = password_checkers(&functions(src));
    assert!(
        set.contains("helper") && set.contains("open_one"),
        "production handlers after early #[cfg(test)] items must still be inspected: {set:?}"
    );
    assert!(
        !set.contains("test_only_helper") && !set.contains("dummy"),
        "#[cfg(test)] items must be excluded: {set:?}"
    );
    assert!(!set.contains("inside") && !set.contains("unrelated"));
}
