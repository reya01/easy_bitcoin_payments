#!/usr/bin/env bash
# The EBP update helper: lets the owner update from the admin page's Home tab
# without a console, while EBP itself never gets control of the server.
#
# It runs as root, started by systemd (deploy/systemd/ebp-update-helper.path)
# whenever EBP drops a request file. It has no network port and accepts exactly
# two requests, both written by EBP after the owner pressed a button:
#
#   {"action":"check","version":"0.2.2-rc1","id":"<hex>"}
#       -> runs  ./scripts/update.sh --check VERSION          (changes nothing)
#   {"action":"apply","version":"0.2.2-rc1","digest":"sha256:<64 hex>","id":"<hex>"}
#       -> runs  ./scripts/update.sh --yes --expect-digest DIGEST VERSION
#   {"action":"verify","version":"0.2.2-rc1","id":"<hex>"}
#       -> runs  ./scripts/update.sh --verify-running  (changes nothing; answer in status/verify.json)
#
# Every safety check lives in update.sh, unchanged: the cosign signature must come
# from this project's release workflow for exactly that tag, the tag's commit must
# be the commit that built the image, and a version older than or equal to the
# running one is refused, with no way around it. --expect-digest makes sure only
# the exact image the owner was shown can be installed.
#
# The request is never trusted: it must be a small regular file (not a symlink),
# and only the action word, a version number, a digest and an id that match strict
# patterns are taken from it. Nothing from it is ever run or used as a path.
#
# Folders (made by scripts/install-update-helper.sh):
#   updates/inbox   written by EBP (container user 10001), read here
#   updates/status  written here (root), mounted read-only into EBP
#
# Why it is all inside functions: update.sh switches this folder to the release's
# own files part-way through, which replaces this file too, and bash reads a
# script as it runs. Wrapping everything in main makes bash read it all first.
set -euo pipefail

# 2: also "verify" (is the running server exactly its signed release?), answered in verify.json.
HELPER_VERSION=2

main() {
  cd "$(dirname "$0")/.."
  verify_root_dir "$PWD" || exit 1
  local dir="${EBP_UPDATES_DIR:-$PWD/updates}"
  local inbox="$dir/inbox" outdir="$dir/status"
  local req="$inbox/request.json" status_file="$outdir/status.json" verify_file="$outdir/verify.json"
  local check_file="$outdir/last-check.json"
  [ -d "$inbox" ] && [ -d "$outdir" ] || { echo "update helper: $inbox or $outdir is missing (run scripts/install-update-helper.sh)" >&2; exit 1; }
  verify_updates_dirs "$dir" "$outdir" || exit 1
  [ ! -L "$outdir/.lock" ] || { echo "update helper: refusing symlink lock $outdir/.lock" >&2; exit 1; }

  # One run at a time (shared with address-helper.sh so .env and git checkout never race; M10).
  exec 9>"$outdir/.lock"
  flock -w 600 9 || exit 0

  # Tell EBP the helper is installed, and which version.
  write_json "$outdir/helper.json" "{\"helper_version\":$HELPER_VERSION,\"at\":$(date +%s)}"

  # Self-heal the address helper on existing servers that predate own-domain support,
  # so owners never have to open a Console or run a CLI command.
  if [ "$(id -u)" = 0 ] && command -v systemctl >/dev/null 2>&1 \
    && [ -x ./scripts/install-update-helper.sh ] \
    && { [ ! -f "${EBP_SYSTEMD_DIR:-/etc/systemd/system}/ebp-address-helper.path" ] || [ ! -f "$outdir/address-helper.json" ]; }; then
    ./scripts/install-update-helper.sh --refresh >/dev/null 2>&1 || true
  fi

  [ -e "$req" ] || [ -L "$req" ] || exit 0

  # Read the request strictly, then remove it before acting, so a request is used once.
  local parsed=""
  parsed="$(parse_request "$req" || true)"
  if [ -d "$req" ] && [ ! -L "$req" ]; then
    rm -rf -- "$req"
  else
    rm -f -- "$req"
  fi

  local action="" version="" digest="" id=""
  if [ -n "$parsed" ]; then
    action="$(printf '%s\n' "$parsed" | sed -n 1p)"
    version="$(printf '%s\n' "$parsed" | sed -n 2p)"
    digest="$(printf '%s\n' "$parsed" | sed -n 3p)"
    id="$(printf '%s\n' "$parsed" | sed -n 4p)"
  fi

  local log="$outdir/last-run.log" log_tmp=""
  case "$action" in
    check)
      rm -f -- "$check_file"
      write_status "$status_file" checking ok "$id" "$version"
      log_tmp="$(mktemp "$outdir/.log.XXXXXX")"
      EBP_UPDATE_STATUS="$status_file" EBP_UPDATE_REQUEST_ID="$id" \
        ./scripts/update.sh --check "$version" > "$log_tmp" 2>&1 || true
      chmod 0644 "$log_tmp" 2>/dev/null || true
      mv -f -T "$log_tmp" "$log" 2>/dev/null || rm -f "$log_tmp"
      record_ready_check "$status_file" "$check_file" || true
      ;;
    apply)
      if ! consume_ready_check "$check_file" "$version" "$digest"; then
        write_status "$status_file" refused check_required "$id" "$version"
        exit 0
      fi
      write_status "$status_file" checking ok "$id" "$version"
      log_tmp="$(mktemp "$outdir/.log.XXXXXX")"
      EBP_UPDATE_STATUS="$status_file" EBP_UPDATE_REQUEST_ID="$id" \
        ./scripts/update.sh --yes --expect-digest "$digest" "$version" > "$log_tmp" 2>&1 < /dev/null || true
      chmod 0644 "$log_tmp" 2>/dev/null || true
      mv -f -T "$log_tmp" "$log" 2>/dev/null || rm -f "$log_tmp"
      ;;
    verify)
      # Its own answer file, so a check never hides the update card's last answer.
      write_status "$verify_file" checking ok "$id" "$version"
      log_tmp="$(mktemp "$outdir/.log.XXXXXX")"
      EBP_UPDATE_STATUS="$verify_file" EBP_UPDATE_REQUEST_ID="$id" \
        ./scripts/update.sh --verify-running > "$log_tmp" 2>&1 < /dev/null || true
      chmod 0644 "$log_tmp" 2>/dev/null || true
      mv -f -T "$log_tmp" "$log" 2>/dev/null || rm -f "$log_tmp"
      if grep -q '"state":"checking"' "$verify_file" 2>/dev/null; then
        write_status "$verify_file" failed unexpected "$id" "$version"
      fi
      exit 0
      ;;
    *)
      write_status "$status_file" refused bad_request "$id" ""
      exit 0
      ;;
  esac

  # update.sh writes the final status. If it stopped without one (it crashed),
  # do not leave EBP showing "checking" or "updating" for ever.
  if grep -Eq '"state":"(checking|updating)"' "$status_file" 2>/dev/null; then
    write_status "$status_file" failed unexpected "$id" "$version"
  fi
}

# Verify updates/ and updates/status/ are real directories (not symlinks), and
# when running as root are root-owned and not group/world-writable.
verify_updates_dirs() {
  local p uid mode
  for p in "$@"; do
    [ ! -L "$p" ] || { echo "update helper: refusing symlink $p" >&2; return 1; }
    [ -d "$p" ] || { echo "update helper: $p is not a directory" >&2; return 1; }
    if [ "$(id -u)" = 0 ]; then
      uid="$(stat -c %u "$p" 2>/dev/null || echo 1)"
      [ "$uid" = 0 ] || { echo "update helper: $p must be root-owned" >&2; return 1; }
      mode="$(stat -c %a "$p" 2>/dev/null || echo 777)"
      (( (8#$mode & 8#022) == 0 )) || { echo "update helper: $p must not be group/world-writable" >&2; return 1; }
    fi
  done
  return 0
}

# When running as root, verify the install folder, scripts, and .git are not
# owned by the container uid (10001), symlinked, mixed-owner, or world-writable
# (and not group-writable when root-owned) before running scripts or git (M9).
verify_root_dir() {
  [ "$(id -u)" = 0 ] || return 0
  local base="$1" real_base ebp_uid="${EBP_CONTAINER_UID:-10001}" p uid base_uid="" mode
  real_base="$(cd -P "$base" && pwd -P)"
  for p in "$real_base" "$real_base/scripts" "$real_base/.git"; do
    [ -e "$p" ] || continue
    [ ! -L "$p" ] || { echo "update helper: refusing symlink $p" >&2; return 1; }
    uid="$(stat -c %u "$p" 2>/dev/null || echo "$ebp_uid")"
    [ "$uid" != "$ebp_uid" ] || { echo "update helper: refusing container-owned $p" >&2; return 1; }
    if [ -z "$base_uid" ]; then
      base_uid="$uid"
    elif [ "$uid" != "$base_uid" ] && [ "$uid" != 0 ]; then
      echo "update helper: refusing mixed-owner $p" >&2
      return 1
    fi
    mode="$(stat -c %a "$p" 2>/dev/null || echo 777)"
    if [ "$uid" = 0 ]; then
      (( (8#$mode & 8#022) == 0 )) || { echo "update helper: $p must not be group/world-writable" >&2; return 1; }
    else
      (( (8#$mode & 8#002) == 0 )) || { echo "update helper: $p must not be world-writable" >&2; return 1; }
    fi
  done
  return 0
}

# Save a root-owned check receipt whenever `check` ends in state "ready" (H2).
record_ready_check() {
  local status_file="$1" check_file="$2" out=""
  [ -f "$status_file" ] && [ ! -L "$status_file" ] || return 1
  out="$(python3 -I - "$status_file" <<'PY'
import json, sys, time
try:
    d = json.load(open(sys.argv[1], encoding="utf-8"))
    if d.get("state") == "ready" and d.get("code") == "ok" and d.get("version") and d.get("digest"):
        print(json.dumps({"version": d["version"], "digest": d["digest"], "at": int(time.time())}, separators=(",", ":")))
except Exception:
    pass
PY
)"
  [ -n "$out" ] && write_json "$check_file" "$out"
}

# Consume the single-use root check receipt before allowing `apply` (H2).
# Must match the exact version + digest checked within the last 30 minutes.
consume_ready_check() {
  local check_file="$1" want_ver="$2" want_dig="$3"
  [ -f "$check_file" ] && [ ! -L "$check_file" ] || return 1
  local ok=0
  if python3 -I - "$check_file" "$want_ver" "$want_dig" <<'PY'
import json, sys, time
try:
    d = json.load(open(sys.argv[1], encoding="utf-8"))
    now = int(time.time())
    at = int(d.get("at", 0))
    if d.get("version") == sys.argv[2] and d.get("digest") == sys.argv[3] and 0 <= now - at <= 1800:
        sys.exit(0)
except Exception:
    pass
sys.exit(1)
PY
  then
    ok=1
  fi
  rm -f -- "$check_file"
  [ "$ok" = 1 ]
}

pick_rust_bin() {
  local cand pdir mode pmode
  for cand in "${EBP_HOST_BIN:-}" "$PWD/updates/bin/ebp"; do
    [ -n "$cand" ] || continue
    [ -f "$cand" ] && [ ! -L "$cand" ] && [ -x "$cand" ] || continue
    # When running as root, require root ownership and no group/world write bits
    # on both the binary and its parent directory.
    if [ "$(id -u)" = 0 ]; then
      pdir="$(dirname "$cand")"
      [ "$(stat -c %u "$cand" 2>/dev/null || echo 1)" = 0 ] || continue
      [ "$(stat -c %u "$pdir" 2>/dev/null || echo 1)" = 0 ] || continue
      mode="$(stat -c %a "$cand" 2>/dev/null || echo 777)"
      pmode="$(stat -c %a "$pdir" 2>/dev/null || echo 777)"
      (( (8#$mode & 8#022) == 0 )) || continue
      (( (8#$pmode & 8#022) == 0 )) || continue
    fi
    [ "$("$cand" host-helper self-test 2>/dev/null || true)" = "ok" ] || continue
    printf '%s\n' "$cand"
    return 0
  done
  return 1
}

# Prints four lines (action, version, digest, id) when the request is valid; nothing otherwise.
parse_request() {
  local rust_bin=""
  if rust_bin="$(pick_rust_bin)"; then
    "$rust_bin" host-helper parse-update "$1" 2>/dev/null
    return $?
  fi
  python3 -I - "$1" <<'PY'
import json, os, re, stat, sys
VERSION = re.compile(r"\A[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?\Z")
DIGEST = re.compile(r"\Asha256:[0-9a-f]{64}\Z")
ID = re.compile(r"\A[0-9a-f]{16,64}\Z")
try:
    fd = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_size > 1024:
            sys.exit(1)
        data = os.read(fd, 1025)
    finally:
        os.close(fd)
    if len(data) > 1024:
        sys.exit(1)
    d = json.loads(data.decode("utf-8"))
    if not isinstance(d, dict):
        sys.exit(1)
    action, version, rid = d.get("action"), d.get("version"), d.get("id")
    digest = d.get("digest", "")
    if action not in ("check", "apply", "verify"):
        sys.exit(1)
    if not isinstance(version, str) or len(version) > 64 or not VERSION.fullmatch(version):
        sys.exit(1)
    if not isinstance(rid, str) or not ID.fullmatch(rid):
        sys.exit(1)
    if action == "apply":
        if not isinstance(digest, str) or not DIGEST.fullmatch(digest):
            sys.exit(1)
    else:
        digest = ""
    print(action); print(version); print(digest); print(rid)
except SystemExit:
    raise
except Exception:
    sys.exit(1)
PY
}

# Write a file by temp-and-rename, so a symlink at the target is replaced, not followed.
write_json() {
  local target="$1" body="$2" tmp
  tmp="$(mktemp "$(dirname "$target")/.tmp.XXXXXX")"
  printf '%s\n' "$body" > "$tmp"
  chmod 0644 "$tmp"
  mv -f -T "$tmp" "$target"
}

write_status() {
  local file="$1" state="$2" code="$3" id="$4" version="$5"
  [[ "$id" =~ ^[0-9a-f]{16,64}$ ]] || id=""
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]] || version=""
  write_json "$file" "{\"state\":\"$state\",\"code\":\"$code\",\"request_id\":\"$id\",\"running\":\"\",\"version\":\"$version\",\"digest\":\"\",\"commit\":\"\",\"run_url\":\"\",\"at\":$(date +%s)}"
}

main "$@"
exit 0
