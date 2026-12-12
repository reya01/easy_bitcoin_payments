#!/usr/bin/env bash
# Tests scripts/extract-host-helper.sh with a fake docker binary:
# - extracts from an unstarted image container (never from the running container)
# - verifies `host-helper self-test` before atomically installing updates/bin/ebp
# - refuses incompatible / old binaries and drops stale copies cleanly
# - replaces a symlink at updates/bin/ebp without touching the symlink target
# - always cleans up temporary containers and staging directories
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
fail() { echo "FAIL: $1" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/repo/scripts" "$work/bin" "$work/payloads"
cp "$here/scripts/extract-host-helper.sh" "$work/repo/scripts/"
chmod +x "$work/repo/scripts/extract-host-helper.sh"

# Good fake ebp binary (passes host-helper self-test)
cat > "$work/payloads/good" <<'SH'
#!/usr/bin/env bash
if [ "${1:-}" = "host-helper" ] && [ "${2:-}" = "self-test" ]; then
  echo ok
  exit 0
fi
exit 1
SH
# Old fake ebp binary (predates host-helper subcommand)
cat > "$work/payloads/old" <<'SH'
#!/usr/bin/env bash
echo "unknown command" >&2
exit 2
SH
# Broken fake ebp binary (simulates incompatible glibc / crash)
cat > "$work/payloads/broken" <<'SH'
#!/usr/bin/env bash
echo "GLIBC_2.36 not found" >&2
exit 127
SH
chmod +x "$work/payloads/"*

cat > "$work/bin/docker" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "$FAKE_LOG"
case "${1:-}" in
  compose)
    if [ "${2:-}" = "ps" ]; then
      echo "${FAKE_CID:-running_cid}"
      exit 0
    fi
    ;;
  inspect)
    echo "${FAKE_IMG:-sha256:verified_image}"
    exit 0
    ;;
  create)
    echo "tmp_cid_123"
    exit 0
    ;;
  cp)
    # Must copy from tmp_cid_123, never from running_cid!
    case "${2:-}" in
      tmp_cid_123:/usr/local/bin/ebp) ;;
      *) echo "copied from wrong source: ${2:-}" >&2; exit 1 ;;
    esac
    if [ "${FAKE_CP_FAIL:-0}" = 1 ]; then
      exit 1
    fi
    cp "$FAKE_PAYLOAD" "${3}"
    exit 0
    ;;
  rm)
    echo "removed:${*: -1}" >> "$FAKE_RM_LOG"
    exit 0
    ;;
esac
exit 0
SH
chmod +x "$work/bin/docker"

run_extract() {
  PATH="$work/bin:$PATH" \
  FAKE_LOG="$work/docker.log" \
  FAKE_RM_LOG="$work/rm.log" \
    "$work/repo/scripts/extract-host-helper.sh" "$work/repo"
}

# 1. Happy path: extracts from image, self-tests, installs 0755, cleans up tmp container & dirs.
: > "$work/docker.log"; : > "$work/rm.log"
FAKE_PAYLOAD="$work/payloads/good" run_extract
[ -f "$work/repo/updates/bin/ebp" ] || fail "binary not installed"
[ ! -L "$work/repo/updates/bin/ebp" ] || fail "installed binary is a symlink"
[ "$(stat -c %a "$work/repo/updates/bin/ebp")" = "755" ] || fail "wrong permissions"
[ "$("$work/repo/updates/bin/ebp" host-helper self-test)" = "ok" ] || fail "installed binary failed self-test"
grep -qx 'removed:tmp_cid_123' "$work/rm.log" || fail "temp container not cleaned up"
[ -z "$(find "$work/repo/updates/bin" -name '.extract.*')" ] || fail "staging dir left behind"
echo "ok  happy path extracts from image, self-tests, installs 0755, cleans up"

# 2. Failed docker cp preserves existing working binary (transient failure).
: > "$work/rm.log"
FAKE_CP_FAIL=1 FAKE_PAYLOAD="$work/payloads/good" run_extract
[ -f "$work/repo/updates/bin/ebp" ] || fail "transient cp failure removed working binary"
grep -qx 'removed:tmp_cid_123' "$work/rm.log" || fail "temp container not cleaned up on cp failure"
echo "ok  transient docker cp failure preserves existing working binary"

# 3. Incompatible binary (glibc mismatch / crash) is refused and drops stale binary.
: > "$work/rm.log"
FAKE_PAYLOAD="$work/payloads/broken" run_extract
[ ! -e "$work/repo/updates/bin/ebp" ] || fail "broken binary was installed or stale copy left"
grep -qx 'removed:tmp_cid_123' "$work/rm.log" || fail "temp container not cleaned up on self-test failure"
echo "ok  incompatible libc binary refused cleanly"

# 4. Old image without host-helper subcommand is refused cleanly.
FAKE_PAYLOAD="$work/payloads/old" run_extract
[ ! -e "$work/repo/updates/bin/ebp" ] || fail "old binary without host-helper was installed"
echo "ok  old image without host-helper subcommand refused cleanly"

# 5. Pre-existing symlink at updates/bin/ebp is replaced without modifying its target.
echo "untouched" > "$work/secret"
ln -s "$work/secret" "$work/repo/updates/bin/ebp"
FAKE_PAYLOAD="$work/payloads/good" run_extract
[ ! -L "$work/repo/updates/bin/ebp" ] || fail "symlink was not replaced"
[ "$(cat "$work/secret")" = "untouched" ] || fail "symlink target was modified!"
echo "ok  symlink at target replaced atomically without touching target"

echo "host helper extractor tests passed"
