#!/usr/bin/env python3
"""Scan staged diffs, PR diffs, or tracked repository files for secrets and PII.

Usage:
  python3 scripts/check_secrets_pii.py             # scan all tracked files in the repo
  python3 scripts/check_secrets_pii.py --staged    # mandatory pre-commit check on staged files/diff
  python3 scripts/check_secrets_pii.py --diff REF  # scan files/added lines in git diff REF...HEAD

Never prints matched secret values — only file path, line number, and rule name.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Iterable, List, Optional, Tuple

BASE58_CHARS = frozenset("123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz")
BECH32_CHARS = frozenset("qpzry9x8gf2tvdw0s3jn54khce6mua7l")

PEM_MARKERS = tuple(
    "-----" + f"BEGIN {kind}-----"
    for kind in (
        "PRIVATE KEY",
        "RSA PRIVATE KEY",
        "EC PRIVATE KEY",
        "OPENSSH PRIVATE KEY",
        "PGP PRIVATE KEY BLOCK",
    )
)

EBP_SECRET_ENV_RE = re.compile(
    r"\b(EBP_BARKD_TOKEN|EBP_KEY_ENCRYPTION_KEY|EBP_ADMIN_TOKEN|EBP_BRANTA_HMAC_SECRET|EBP_SETUP_TOKEN)"
    r"\s*=\s*['\"]?([A-Za-z0-9_/+=-]{16,})"
)

PROVIDER_TOKEN_PATTERNS: Tuple[Tuple[str, re.Pattern[str]], ...] = (
    ("GitHub personal/OAuth token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b")),
    ("GitHub fine-grained PAT", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b")),
    ("DigitalOcean API token", re.compile(r"\bdo[po]_v1_[0-9a-fA-F]{32,}\b")),
    ("AWS access key ID", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    (
        "Nostr private key (nsec)",
        re.compile(r"\bnsec1[qpzry9x8gf2tvdw0s3jn54khce6mua7l]{58}\b"),
    ),
    (
        "Nostr Wallet Connect URI with secret",
        re.compile(r"nostr\+walletconnect://[^\s\"']*[?&]secret=[0-9a-fA-F]{32,}"),
    ),
    (
        "Bitcoin extended private key (xprv/tprv)",
        re.compile(r"\b[xyzt]prv[1-9A-HJ-NP-Za-km-z]{90,}\b"),
    ),
)

BRANTA_KEY_RE = re.compile(r"\bbranta_(?:live|staging)_([A-Za-z0-9_-]{8,})\b")

SESSION_URL_RE = re.compile(
    r"(?:https?://(?:claude\.ai/chat|chatgpt\.com/c|gemini\.google\.com/app)/[^\s\"']+)"
    r"|(?:^[ \t]*Claude-Session:[ \t]+\S+)"
)

EMAIL_RE = re.compile(r"(?<![A-Za-z0-9._%+-])([A-Za-z0-9._%+-]+@([A-Za-z0-9.-]+\.[A-Za-z]{2,}))")

CONSUMER_EMAIL_DOMAINS = frozenset(
    {
        "gmail.com",
        "googlemail.com",
        "proton.me",
        "protonmail.com",
        "pm.me",
        "icloud.com",
        "me.com",
        "yahoo.com",
        "outlook.com",
        "hotmail.com",
        "live.com",
        "msn.com",
        "fastmail.com",
        "hey.com",
        "tuta.io",
        "tutanota.com",
        "aol.com",
    }
)

SAFE_PLACEHOLDER_EMAIL_DOMAINS = frozenset(
    {
        "example.com",
        "example.org",
        "example.net",
        "localhost",
        "users.noreply.github.com",
        "second.tech",
    }
)

SAFE_PLACEHOLDER_EMAIL_SUFFIXES = (
    ".example",
    ".example.com",
    ".example.org",
    ".example.net",
    ".test",
    ".invalid",
    ".localhost",
)

PLACEHOLDER_WORDS = ("example", "placeholder", "changeme", "dummy", "fake", "sample", "your_")
BRANTA_TEST_WORDS = ("demo", "test", "secret", "example", "fake", "dummy", "placeholder", "sample")

# Self-test files that intentionally construct synthetic violations dynamically.
SKIP_CONTENT_FILES = frozenset(
    {
        "tests/repo_safety.rs",
        "scripts/test_check_secrets_pii.py",
    }
)

SKIP_EXTENSIONS = frozenset(
    {
        ".png",
        ".jpg",
        ".jpeg",
        ".webp",
        ".gif",
        ".ico",
        ".woff",
        ".woff2",
        ".ttf",
        ".zip",
        ".gz",
        ".tar",
        ".wasm",
        ".pdf",
        ".svg",
    }
)


def _norm_rel(rel_path: str) -> str:
    norm = rel_path.replace("\\", "/")
    while norm.startswith("./"):
        norm = norm[2:]
    return norm


def is_forbidden_path(rel_path: str) -> Optional[str]:
    norm = _norm_rel(rel_path)
    base = os.path.basename(norm)
    lower = base.lower()

    if lower == ".env" or (lower.startswith(".env.") and lower != ".env.example"):
        return "environment/secret file (.env*)"
    if lower in ("ebp.key", "nwc.json", "id_rsa", "id_ed25519", "id_ecdsa"):
        return f"private key or runtime secret file ({base})"
    if lower.endswith((".ebpbackup", ".sqlite3", ".sqlite3-wal", ".sqlite3-shm")):
        return f"runtime database or backup file ({base})"
    if lower.endswith((".pem", ".p12", ".pfx", ".key")):
        return f"private key/certificate material ({base})"
    return None


def looks_like_wif_key(tok: str) -> bool:
    if not tok:
        return False
    first = tok[0]
    if first == "5":
        if len(tok) != 51 or tok[1] not in ("H", "J", "K"):
            return False
    elif first == "9":
        if len(tok) != 51:
            return False
    elif first in ("K", "L", "c"):
        if len(tok) != 52:
            return False
    else:
        return False
    if not all(ch in BASE58_CHARS for ch in tok):
        return False
    return (
        any(ch.isdigit() for ch in tok)
        and any("A" <= ch <= "Z" for ch in tok)
        and any("a" <= ch <= "z" for ch in tok)
    )


def is_placeholder_value(val: str) -> bool:
    low = val.lower()
    if any(w in low for w in PLACEHOLDER_WORDS):
        return True
    # Repeated single character (e.g. "aaaaaaaaaaaaaaaa" or "0000000000000000")
    if len(set(low)) <= 2:
        return True
    return False


def is_safe_placeholder_email(domain: str) -> bool:
    d = domain.lower().strip(".")
    if d in SAFE_PLACEHOLDER_EMAIL_DOMAINS:
        return True
    return any(d.endswith(suf) for suf in SAFE_PLACEHOLDER_EMAIL_SUFFIXES)


def scan_line(
    rel_path: str,
    lineno: int,
    line: str,
    *,
    strict_emails: bool,
) -> List[str]:
    hits: List[str] = []
    norm = _norm_rel(rel_path)
    if norm in SKIP_CONTENT_FILES:
        return hits

    for marker in PEM_MARKERS:
        if marker in line:
            hits.append(f"{norm}:{lineno}: private key marker ({marker})")

    for match in EBP_SECRET_ENV_RE.finditer(line):
        var_name, val = match.group(1), match.group(2)
        if not is_placeholder_value(val):
            hits.append(f"{norm}:{lineno}: literal {var_name} secret value")

    for label, pat in PROVIDER_TOKEN_PATTERNS:
        if pat.search(line):
            hits.append(f"{norm}:{lineno}: possible {label}")

    for match in BRANTA_KEY_RE.finditer(line):
        suffix = match.group(1).lower()
        if not any(w in suffix for w in BRANTA_TEST_WORDS) and len(set(suffix)) > 3:
            hits.append(f"{norm}:{lineno}: possible live/staging Branta API key")

    if SESSION_URL_RE.search(line):
        hits.append(f"{norm}:{lineno}: AI chat session link or trailer")

    if norm != "Cargo.lock":
        for tok in re.split(r"[^A-Za-z0-9]+", line):
            if len(tok) in (51, 52) and looks_like_wif_key(tok):
                hits.append(f"{norm}:{lineno}: possible Bitcoin WIF private key")

    for match in EMAIL_RE.finditer(line):
        domain = match.group(2).lower()
        if domain in CONSUMER_EMAIL_DOMAINS:
            hits.append(f"{norm}:{lineno}: personal email address (PII)")
        elif strict_emails and not is_safe_placeholder_email(domain):
            # Ignore obvious doc placeholders like root@YOUR.SERVER.IP
            if not domain.upper().startswith("YOUR.") and "server.ip" not in domain:
                hits.append(
                    f"{norm}:{lineno}: non-placeholder email domain '{domain}' (use example.com/example.org for dummies)"
                )

    return hits


def scan_text(rel_path: str, text: str, *, strict_emails: bool) -> List[str]:
    hits: List[str] = []
    for idx, line in enumerate(text.splitlines(), start=1):
        hits.extend(scan_line(rel_path, idx, line, strict_emails=strict_emails))
    return hits


HUNK_HEADER_RE = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")


def parse_unified_diff_added_lines(
    diff_text: str,
    header_files: Optional[set] = None,
) -> Iterable[Tuple[str, int, str]]:
    """Strict state-machine unified-diff parser.

    Tracks per-hunk remaining old/new line counts so added file content starting
    with ``++ `` (rendered as ``+++ `` in the diff), ``diff --git ``, or ``@@ ``
    can never be mistaken for diff file/hunk headers.
    """
    current_file: Optional[str] = None
    in_header = False
    saw_minus_header = False
    old_rem = 0
    new_rem = 0
    new_lineno = 0

    for raw in diff_text.splitlines():
        # While inside a hunk body, NEVER interpret lines as file or hunk headers.
        if old_rem > 0 or new_rem > 0:
            if raw.startswith("+"):
                if current_file is not None:
                    yield (current_file, new_lineno, raw[1:])
                new_lineno += 1
                new_rem -= 1
            elif raw.startswith("-"):
                old_rem -= 1
            elif raw.startswith(" "):
                new_lineno += 1
                old_rem -= 1
                new_rem -= 1
            elif raw.startswith("\\"):
                # "\ No newline at end of file" consumes zero lines.
                pass
            continue

        if raw.startswith("diff --git "):
            in_header = True
            saw_minus_header = False
            current_file = None
            continue

        if in_header:
            if raw.startswith("--- "):
                saw_minus_header = True
                continue
            if saw_minus_header and raw.startswith("+++ "):
                target = raw[4:]
                if target == "/dev/null":
                    current_file = None
                elif target.startswith("b/"):
                    current_file = target[2:]
                else:
                    current_file = target
                if current_file is not None and header_files is not None:
                    header_files.add(current_file)
                in_header = False
                saw_minus_header = False
                continue
            # Ignore extended header lines (index, mode, rename, Binary files, etc.)
            continue

        m = HUNK_HEADER_RE.match(raw)
        if m:
            old_rem = int(m.group(2)) if m.group(2) is not None else 1
            new_lineno = int(m.group(3))
            new_rem = int(m.group(4)) if m.group(4) is not None else 1
            continue


def git_output(args: List[str], root: Path) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=root,
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout


def git_bytes(args: List[str], root: Path) -> bytes:
    proc = subprocess.run(
        ["git", *args],
        cwd=root,
        capture_output=True,
        check=True,
    )
    return proc.stdout


def git_paths_z(args: List[str], root: Path) -> List[str]:
    """Return exact, unquoted repository-relative paths via NUL-delimited git output."""
    raw = git_bytes(["-c", "core.quotePath=false", *args, "-z"], root)
    if not raw:
        return []
    return [chunk.decode("utf-8", errors="surrogateescape") for chunk in raw.split(b"\x00") if chunk]


DETERMINISTIC_DIFF_PREFIX = [
    "-c",
    "core.quotePath=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.noprefix=false",
    "diff",
    "--no-ext-diff",
    "--src-prefix=a/",
    "--dst-prefix=b/",
]


def scan_raw_blob(rel: str, raw: bytes, strict_emails: bool) -> List[str]:
    cleaned = raw.replace(b"\x00", b"\n")
    text = cleaned.decode("utf-8", errors="replace")
    return scan_text(rel, text, strict_emails=strict_emails)


def check_staged(root: Path) -> List[str]:
    hits: List[str] = []
    names = git_paths_z(["diff", "--cached", "--name-only", "--diff-filter=ACMR"], root)
    for rel in names:
        reason = is_forbidden_path(rel)
        if reason:
            hits.append(f"{rel}: forbidden {reason} staged for commit")
    diff_text = git_output([*DETERMINISTIC_DIFF_PREFIX, "--cached", "-U0", "--no-color"], root)
    header_files: set = set()
    for rel, lineno, line in parse_unified_diff_added_lines(diff_text, header_files=header_files):
        if Path(rel).suffix.lower() in SKIP_EXTENSIONS:
            continue
        hits.extend(scan_line(rel, lineno, line, strict_emails=True))
    # Also scan staged blobs that produced no text diff headers (e.g. NUL bytes
    # or `.gitattributes` `-diff` files) unless their extension is a known binary asset.
    for rel in names:
        if rel in header_files or Path(rel).suffix.lower() in SKIP_EXTENSIONS:
            continue
        try:
            raw = git_bytes(["show", f":{rel}"], root)
        except subprocess.CalledProcessError:
            continue
        hits.extend(scan_raw_blob(rel, raw, strict_emails=True))
    return hits


def check_diff(root: Path, base_ref: str) -> List[str]:
    hits: List[str] = []
    names = git_paths_z(
        ["diff", "--name-only", "--diff-filter=ACMR", f"{base_ref}...HEAD"], root
    )
    for rel in names:
        reason = is_forbidden_path(rel)
        if reason:
            hits.append(f"{rel}: forbidden {reason} in diff")
    diff_text = git_output(
        [*DETERMINISTIC_DIFF_PREFIX, "-U0", "--no-color", f"{base_ref}...HEAD"], root
    )
    header_files: set = set()
    for rel, lineno, line in parse_unified_diff_added_lines(diff_text, header_files=header_files):
        if Path(rel).suffix.lower() in SKIP_EXTENSIONS:
            continue
        hits.extend(scan_line(rel, lineno, line, strict_emails=True))
    for rel in names:
        if rel in header_files or Path(rel).suffix.lower() in SKIP_EXTENSIONS:
            continue
        try:
            raw = git_bytes(["show", f"HEAD:{rel}"], root)
        except subprocess.CalledProcessError:
            continue
        hits.extend(scan_raw_blob(rel, raw, strict_emails=True))
    return hits


def check_all_tracked(root: Path) -> List[str]:
    hits: List[str] = []
    names = git_paths_z(["ls-files"], root)
    for rel in names:
        reason = is_forbidden_path(rel)
        if reason:
            hits.append(f"{rel}: forbidden {reason} tracked in repository")
            continue
        if Path(rel).suffix.lower() in SKIP_EXTENSIONS:
            continue
        full = root / rel
        if not full.is_file() or full.is_symlink():
            continue
        try:
            raw = full.read_bytes()
        except OSError:
            continue
        hits.extend(scan_raw_blob(rel, raw, strict_emails=False))
    return hits


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Check repo or staged diff for secrets and PII.")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--staged",
        action="store_true",
        help="Scan staged files and added diff lines (for pre-commit checks).",
    )
    mode.add_argument(
        "--diff",
        metavar="BASE_REF",
        help="Scan files and added diff lines in git diff BASE_REF...HEAD.",
    )
    args = parser.parse_args(argv)

    root = Path(git_output(["rev-parse", "--show-toplevel"], Path.cwd()).strip())
    if args.staged:
        hits = check_staged(root)
        scope = "staged changes"
    elif args.diff:
        hits = check_diff(root, args.diff)
        scope = f"diff {args.diff}...HEAD"
    else:
        hits = check_all_tracked(root)
        scope = "tracked repository files"

    if hits:
        print(f"FAIL: potential secret(s) or PII detected in {scope}:", file=sys.stderr)
        for h in hits:
            print(f"  - {h}", file=sys.stderr)
        return 1

    print(f"OK: no secrets or PII detected in {scope}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
