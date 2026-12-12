#!/usr/bin/env bash
# Extract the compiled `ebp` binary from the verified/running `ebp` Docker image
# onto the host at updates/bin/ebp so the host helpers (address-helper.sh and
# update-helper.sh) run compiled Rust instead of Bash/Python.
#
# Safety invariants:
# - Copies from an unstarted container created directly from the image layer
#   (`docker create "$img"`), never from a running container's writable overlay.
# - Stages into an exclusive temp directory, verifies regular file (not symlink),
#   sets root:root 0755 (when running as root), and runs `host-helper self-test`
#   on this host's libc BEFORE atomically replacing updates/bin/ebp (`mv -f -T`,
#   which also prevents ETXTBSY if an older copy is running and never follows a
#   symlink at the target).
# - Always removes the temporary container and staging directory.
# - Any failure exits 0 cleanly without breaking install or upgrade; the host
#   helpers automatically keep using their built-in fallback.
set -euo pipefail

TMP_CID=""
TMP_DIR=""

cleanup() {
  [ -n "$TMP_CID" ] && docker rm -f "$TMP_CID" >/dev/null 2>&1 || true
  [ -n "$TMP_DIR" ] && rm -rf "$TMP_DIR" || true
}
trap cleanup EXIT

main() {
  local dir="${1:-}"
  if [ -z "$dir" ]; then
    dir="$(cd "$(dirname "$0")/.." && pwd)"
  fi
  local bindir="$dir/updates/bin"
  local target="$bindir/ebp"

  command -v docker >/dev/null 2>&1 || return 0

  local cid="" img=""
  cid="$(cd "$dir" && docker compose ps -q ebp 2>/dev/null | head -n 1 || true)"
  [ -n "$cid" ] || return 0
  img="$(docker inspect --format '{{.Image}}' "$cid" 2>/dev/null || true)"
  [ -n "$img" ] || return 0

  if [ "$(id -u)" = 0 ]; then
    install -d -m 0755 -o root -g root "$bindir" 2>/dev/null || return 0
  else
    mkdir -p "$bindir" 2>/dev/null || return 0
    chmod 0755 "$bindir" 2>/dev/null || return 0
  fi

  TMP_CID="$(docker create "$img" 2>/dev/null || true)"
  [ -n "$TMP_CID" ] || return 0
  TMP_DIR="$(mktemp -d "$bindir/.extract.XXXXXX" 2>/dev/null || true)"
  [ -n "$TMP_DIR" ] || return 0

  if docker cp "$TMP_CID:/usr/local/bin/ebp" "$TMP_DIR/ebp" >/dev/null 2>&1 \
    && [ -f "$TMP_DIR/ebp" ] && [ ! -L "$TMP_DIR/ebp" ]; then
    if [ "$(id -u)" = 0 ]; then
      chown root:root "$TMP_DIR/ebp" 2>/dev/null || return 0
    fi
    chmod 0755 "$TMP_DIR/ebp" 2>/dev/null || return 0
    if [ "$("$TMP_DIR/ebp" host-helper self-test 2>/dev/null || true)" = "ok" ]; then
      mv -f -T "$TMP_DIR/ebp" "$target" 2>/dev/null || return 0
    else
      # New image's binary is incompatible with this host's libc or lacks
      # host-helper support; drop any stale older copy so the current fallback runs.
      rm -f "$target" 2>/dev/null || return 0
    fi
  fi
}

main "$@"
exit 0
