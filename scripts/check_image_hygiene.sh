#!/usr/bin/env bash
# Check the built EBP image for stray application binaries, build leftovers and
# secrets. Run against a locally loaded image (the default managed image):
#
#   scripts/check_image_hygiene.sh easy-bitcoin-payments:smoke
#
# Checks:
#   * /usr/local/bin holds only `ebp` and `barkd` (both regular executable ELF files);
#   * barkd's sha256 equals the pin in Dockerfile for amd64;
#   * no /src build tree, .env, *.key, database, backup, .git or SSH key material;
#   * /data is an empty directory, and the EBP home has no files.
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: $0 IMAGE [EXPECTED_BARKD_SHA256]" >&2
  exit 2
fi
IMAGE="$1"
cd "$(dirname "$0")/.."

EXPECTED_BARKD="${2:-}"
if [ -z "$EXPECTED_BARKD" ]; then
  EXPECTED_BARKD="$(sed -nE 's/.*amd64\) BARK_ARCH=x86_64; BARK_SHA=([0-9a-f]{64}).*/\1/p' Dockerfile | head -n 1)"
fi
if [ -z "$EXPECTED_BARKD" ]; then
  echo "error: could not read the pinned amd64 barkd checksum from Dockerfile" >&2
  exit 1
fi

TMP="$(mktemp -d)"
CID=""
cleanup() {
  if [ -n "$CID" ]; then
    docker rm -f "$CID" >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

CID="$(docker create "$IMAGE")"
docker export -o "$TMP/image.tar" "$CID"
python3 - "$TMP/image.tar" "$EXPECTED_BARKD" "$IMAGE" <<'PY'
import hashlib
import os
import sys
import tarfile

tar_path, expected_barkd, image = sys.argv[1:4]
required = {
    "usr/local/bin/ebp": False,
    "usr/local/bin/barkd": False,
}
hashes = {}
sizes = {}
modes = {}
problems = []
suspicious_names = {
    ".env",
    "ebp.key",
    "ebp.sqlite3",
    "id_rsa",
    "id_ed25519",
    "authorized_keys",
}
required_other = {"usr/bin/curl": False}

with tarfile.open(tar_path, "r:*") as tf:
    for member in tf:
        name = member.name
        while name.startswith("./"):
            name = name[2:]
        name = name.lstrip("/")
        if not name:
            continue
        parts = name.split("/")
        base = parts[-1]
        if ".." in parts or name.startswith("/"):
            problems.append(f"unsafe archive path: {member.name}")
            continue

        if name == "src" or name.startswith("src/"):
            problems.append(f"build source tree left in image: {name}")
        if ".git" in parts:
            problems.append(f".git data left in image: {name}")
        if (
            base in suspicious_names
            or base.startswith(".env.")
            or base.endswith((".ebpbackup", ".key", ".sqlite3", ".tar.gz", ".tgz"))
        ):
            problems.append(f"suspicious file in image: {name}")
        if name.startswith("root/.ssh/") or name.startswith("home/ebp/.ssh/"):
            problems.append(f"SSH material in image: {name}")

        if name in required_other and member.isfile():
            required_other[name] = True
        if name == "usr/local/bin":
            continue
        if name.startswith("usr/local/bin/"):
            if name not in required:
                problems.append(f"unexpected file in /usr/local/bin: {name}")
            elif not member.isfile():
                problems.append(f"{name} must be a regular file")
        if name in required and member.isfile():
            f = tf.extractfile(member)
            if f is None:
                problems.append(f"could not read {name}")
                continue
            data = f.read()
            required[name] = True
            hashes[name] = hashlib.sha256(data).hexdigest()
            sizes[name] = len(data)
            modes[name] = member.mode & 0o777
            if data[:4] != b"\x7fELF":
                problems.append(f"{name} is not an ELF executable")
            if sizes[name] < 200_000:
                problems.append(f"{name} is suspiciously small ({sizes[name]} bytes)")
            if not (modes[name] & 0o111):
                problems.append(f"{name} is not executable (mode {oct(modes[name])})")
        if name == "data" or name.startswith("data/"):
            if member.isfile() or member.issym() or member.islnk():
                problems.append(f"unexpected file in /data: {name}")
        if name.startswith("home/ebp/") and not member.isdir():
            if base not in {".bashrc", ".profile", ".bash_logout"}:
                problems.append(f"unexpected file in EBP home: {name}")

for name in ("usr/local/bin/ebp", "usr/local/bin/barkd"):
    if not required[name]:
        problems.append(f"missing {name}")
if hashes.get("usr/local/bin/barkd") != expected_barkd:
    problems.append(
        "barkd hash does not match Dockerfile pin: "
        f"{hashes.get('usr/local/bin/barkd')} != {expected_barkd}"
    )
if not required_other["usr/bin/curl"]:
    problems.append("missing /usr/bin/curl (healthcheck needs it)")

if problems:
    print(f"Image hygiene failed for {image}:", file=sys.stderr)
    for p in problems:
        print(f"  - {p}", file=sys.stderr)
    raise SystemExit(1)
print(
    f"OK: {image} contains only the expected application binaries "
    f"(ebp {hashes['usr/local/bin/ebp'][:12]}…, barkd {hashes['usr/local/bin/barkd'][:12]}…) "
    "and no build files or secrets."
)
PY
