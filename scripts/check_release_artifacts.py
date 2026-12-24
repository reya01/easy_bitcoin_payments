#!/usr/bin/env python3
"""Hygiene checks for a staged EBP release directory (`dist/`).

The release workflow calls this after building the download, packaging the
WooCommerce plugin and writing SHA256SUMS. It checks the things an ordinary
smoke test can miss:

  * SHA256SUMS covers exactly the three release files and every hash matches;
  * the musl download contains only the `ebp` program, is static x86-64 ELF
    (no loader, no needed shared libraries), and the build record names the
    same binary/commit;
  * the WooCommerce plugin zip contains exactly the plugin files from the
    repository (no tests, .git, .env, secrets or stray files) and its three
    version strings match Cargo.toml (or --expected-version).

Usage:
  scripts/check_release_artifacts.py --dist dist [--expected-commit SHA]
                                    [--expected-version VERSION]
                                    [--source-plugin DIR]
"""
from __future__ import annotations

import argparse
import hashlib
import io
import re
import struct
import sys
import tarfile
import zipfile
from pathlib import Path

TARGET = "x86_64-unknown-linux-musl"
TARBALL = f"ebp-{TARGET}.tar.gz"
BUILD_INFO = f"ebp-{TARGET}.build-info.txt"
PLUGIN_ZIP = "ebp-bitcoin-woocommerce.zip"
PLUGIN_ROOT = "ebp-bitcoin"

REQUIRED_PLUGIN_FILES = {
    "ebp-bitcoin.php",
    "readme.txt",
    "uninstall.php",
    "assets/blocks.js",
    "includes/class-ebp-blocks.php",
    "includes/class-ebp-client.php",
    "includes/class-ebp-core.php",
    "includes/class-ebp-gateway.php",
    "includes/class-ebp-watch.php",
    "languages/README.txt",
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def check_sha256sums(dist: Path, errors: list[str]) -> None:
    sums_path = dist / "SHA256SUMS"
    if not sums_path.is_file():
        errors.append("missing SHA256SUMS")
        return
    expected = {TARBALL, BUILD_INFO, PLUGIN_ZIP}
    seen: dict[str, str] = {}
    for lineno, raw in enumerate(sums_path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line:
            continue
        m = re.match(r"^([0-9a-f]{64})\s+\*?(.+)$", line)
        if not m:
            errors.append(f"SHA256SUMS:{lineno}: malformed line {raw!r}")
            continue
        digest, name = m.group(1), m.group(2).strip()
        if name in seen:
            errors.append(f"SHA256SUMS:{lineno}: duplicate entry for {name}")
        seen[name] = digest
        p = dist / name
        if not p.is_file():
            errors.append(f"SHA256SUMS:{lineno}: file not found: {name}")
        elif sha256_file(p) != digest:
            errors.append(f"SHA256SUMS:{lineno}: hash mismatch for {name}")
    for name in sorted(expected - seen.keys()):
        errors.append(f"SHA256SUMS: missing {name}")
    for name in sorted(seen.keys() - expected):
        errors.append(f"SHA256SUMS: unexpected file {name}")


def check_elf_static_x86_64(data: bytes, label: str, errors: list[str]) -> None:
    if len(data) < 64 or data[:4] != b"\x7fELF":
        errors.append(f"{label}: not an ELF binary")
        return
    if data[4] != 2 or data[5] != 1:
        errors.append(f"{label}: not 64-bit little-endian ELF")
        return
    e_type, e_machine = struct.unpack_from("<HH", data, 16)
    if e_machine != 62:  # EM_X86_64
        errors.append(f"{label}: ELF machine is {e_machine}, expected x86-64 (62)")
        return
    if e_type not in (2, 3):  # ET_EXEC or static PIE (ET_DYN)
        errors.append(f"{label}: unexpected ELF type {e_type}")
        return
    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 54)
    if e_phnum == 0 or e_phentsize < 56 or e_phoff + e_phentsize * e_phnum > len(data):
        errors.append(f"{label}: missing or invalid program headers")
        return
    for i in range(e_phnum):
        off = e_phoff + i * e_phentsize
        p_type = struct.unpack_from("<I", data, off)[0]
        p_offset = struct.unpack_from("<Q", data, off + 8)[0]
        p_filesz = struct.unpack_from("<Q", data, off + 32)[0]
        if p_type == 3:  # PT_INTERP: dynamically linked executable
            errors.append(f"{label}: has PT_INTERP (dynamic loader); expected a static binary")
            return
        if p_type == 2:  # PT_DYNAMIC: only allowed if it has no DT_NEEDED entries
            if p_offset + p_filesz > len(data):
                errors.append(f"{label}: invalid PT_DYNAMIC segment")
                return
            for pos in range(p_offset, p_offset + p_filesz, 16):
                if pos + 16 > p_offset + p_filesz:
                    break
                tag = struct.unpack_from("<q", data, pos)[0]
                if tag == 1:  # DT_NEEDED
                    errors.append(f"{label}: links a shared library (DT_NEEDED)")
                    return
                if tag == 0:  # DT_NULL
                    break


def check_tarball(dist: Path, expected_commit: str | None, errors: list[str]) -> str | None:
    path = dist / TARBALL
    if not path.is_file():
        errors.append(f"missing {TARBALL}")
        return None
    try:
        with tarfile.open(path, "r:gz") as tf:
            members = tf.getmembers()
            if len(members) != 1:
                errors.append(f"{TARBALL}: expected exactly 1 file, found {len(members)}: {[m.name for m in members]}")
                return None
            member = members[0]
            name = member.name[2:] if member.name.startswith("./") else member.name
            if name != "ebp":
                errors.append(f"{TARBALL}: unexpected member {member.name!r}, expected 'ebp'")
                return None
            if not member.isfile() or member.issym() or member.islnk():
                errors.append(f"{TARBALL}: 'ebp' must be a regular file (not link/dir/device)")
                return None
            if member.name.startswith("/") or ".." in Path(name).parts:
                errors.append(f"{TARBALL}: unsafe path {member.name!r}")
                return None
            mode = member.mode & 0o777
            if mode != 0o755:
                errors.append(f"{TARBALL}: 'ebp' mode is {oct(mode)}, expected 0o755")
            f = tf.extractfile(member)
            if f is None:
                errors.append(f"{TARBALL}: could not read 'ebp'")
                return None
            data = f.read()
    except (tarfile.TarError, OSError) as e:
        errors.append(f"{TARBALL}: cannot read archive: {e}")
        return None
    if len(data) < 200_000:
        errors.append(f"{TARBALL}: 'ebp' is suspiciously small ({len(data)} bytes)")
    check_elf_static_x86_64(data, TARBALL, errors)
    digest = sha256_bytes(data)

    info_path = dist / BUILD_INFO
    if not info_path.is_file():
        errors.append(f"missing {BUILD_INFO}")
        return digest
    info: dict[str, str] = {}
    for raw in info_path.read_text(encoding="utf-8", errors="replace").splitlines():
        if ":" in raw:
            k, v = raw.split(":", 1)
            info[k.strip()] = v.strip()
    commit = info.get("commit", "")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        errors.append(f"{BUILD_INFO}: missing/invalid commit: {commit!r}")
    elif expected_commit and commit != expected_commit:
        errors.append(f"{BUILD_INFO}: commit {commit} != expected {expected_commit}")
    if info.get("binary") != digest:
        errors.append(
            f"{BUILD_INFO}: binary hash {info.get('binary')!r} != extracted ebp {digest}"
        )
    if not info.get("epoch", "").isdigit():
        errors.append(f"{BUILD_INFO}: missing/invalid epoch: {info.get('epoch')!r}")
    for key in ("rustc", "cargo", "gcc", "musl", "image"):
        if not info.get(key):
            errors.append(f"{BUILD_INFO}: missing {key}")
    return digest


def plugin_version_strings(php: bytes, readme: bytes) -> dict[str, str]:
    php_text = php.decode("utf-8", errors="replace")
    readme_text = readme.decode("utf-8", errors="replace")
    header = re.search(r"^\s*\*\s*Version:\s*(\S+)", php_text, re.M)
    const = re.search(
        r"define\(\s*'EBP_BITCOIN_VERSION',\s*'([^']+)'\s*\)", php_text
    )
    stable = re.search(r"^Stable tag:\s*(\S+)", readme_text, re.M)
    return {
        "header": header.group(1) if header else "",
        "constant": const.group(1) if const else "",
        "readme": stable.group(1) if stable else "",
    }


def check_plugin_zip(
    dist: Path,
    source_plugin: Path | None,
    expected_version: str,
    errors: list[str],
) -> None:
    path = dist / PLUGIN_ZIP
    if not path.is_file():
        errors.append(f"missing {PLUGIN_ZIP}")
        return
    try:
        with zipfile.ZipFile(path) as zf:
            bad = zf.testzip()
            if bad:
                errors.append(f"{PLUGIN_ZIP}: corrupt entry {bad}")
                return
            files: dict[str, bytes] = {}
            for info in zf.infolist():
                name = info.filename
                if name.endswith("/"):
                    continue
                if name.startswith("/") or "\\" in name or ".." in Path(name).parts:
                    errors.append(f"{PLUGIN_ZIP}: unsafe path {name!r}")
                    continue
                if not name.startswith(PLUGIN_ROOT + "/"):
                    errors.append(f"{PLUGIN_ZIP}: entry outside {PLUGIN_ROOT}/: {name!r}")
                    continue
                rel = name[len(PLUGIN_ROOT) + 1 :]
                if rel in files:
                    errors.append(f"{PLUGIN_ZIP}: duplicate entry {rel!r}")
                files[rel] = zf.read(info)
    except (zipfile.BadZipFile, OSError) as e:
        errors.append(f"{PLUGIN_ZIP}: cannot read archive: {e}")
        return

    for rel in sorted(REQUIRED_PLUGIN_FILES - files.keys()):
        errors.append(f"{PLUGIN_ZIP}: missing required file {rel}")

    allowed_exts = {".php", ".js", ".css", ".txt", ".json", ".pot", ".po", ".mo", ".png", ".svg"}
    for rel in sorted(files.keys()):
        parts = Path(rel).parts
        if any(p.startswith(".") for p in parts):
            errors.append(f"{PLUGIN_ZIP}: hidden/dotfile not allowed: {rel}")
            continue
        ext = Path(rel).suffix.lower()
        if ext not in allowed_exts:
            errors.append(f"{PLUGIN_ZIP}: disallowed file type in plugin zip: {rel}")

    if source_plugin and source_plugin.is_dir():
        source: dict[str, bytes] = {}
        for f in sorted(source_plugin.rglob("*")):
            if not f.is_file():
                continue
            rel = f.relative_to(source_plugin).as_posix()
            source[rel] = f.read_bytes()
        for rel in sorted(source.keys() - files.keys()):
            errors.append(f"{PLUGIN_ZIP}: missing source file {rel}")
        for rel in sorted(files.keys() - source.keys()):
            errors.append(f"{PLUGIN_ZIP}: extra file not in source: {rel}")
        for rel in sorted(source.keys() & files.keys()):
            if source[rel] != files[rel]:
                errors.append(f"{PLUGIN_ZIP}: {rel} differs from source")

    php = files.get("ebp-bitcoin.php", b"")
    readme = files.get("readme.txt", b"")
    versions = plugin_version_strings(php, readme)
    for where, found in versions.items():
        if found != expected_version:
            errors.append(
                f"{PLUGIN_ZIP}: plugin {where} version {found!r} != expected {expected_version!r}"
            )


def cargo_version(repo: Path) -> str:
    text = (repo / "Cargo.toml").read_text(encoding="utf-8")
    m = re.search(r'(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"', text)
    return m.group(1) if m else ""


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--dist", default="dist", help="staged release directory")
    ap.add_argument("--expected-commit", default=None, help="expected git commit in build-info")
    ap.add_argument("--expected-version", default=None, help="expected plugin/version")
    ap.add_argument(
        "--source-plugin",
        default=None,
        help="plugin source dir to compare against (default: integrations/woocommerce/ebp-bitcoin)",
    )
    args = ap.parse_args()

    repo = Path(__file__).resolve().parent.parent
    dist = Path(args.dist)
    errors: list[str] = []
    if not dist.is_dir():
        print(f"ERROR: dist directory not found: {dist}", file=sys.stderr)
        return 1
    expected_version = args.expected_version or cargo_version(repo)
    source_plugin = (
        Path(args.source_plugin)
        if args.source_plugin
        else repo / "integrations/woocommerce/ebp-bitcoin"
    )

    check_sha256sums(dist, errors)
    digest = check_tarball(dist, args.expected_commit, errors)
    if not expected_version:
        errors.append("could not determine expected version (Cargo.toml or --expected-version)")
    else:
        check_plugin_zip(dist, source_plugin, expected_version, errors)

    if errors:
        print("Release artifact hygiene failed:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    print(
        "OK: release artifacts pass hygiene checks "
        f"(static x86-64 ebp {digest[:12]}…, plugin {expected_version}, SHA256SUMS complete)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
