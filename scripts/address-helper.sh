#!/usr/bin/env bash
# The EBP address helper: lets the owner move to their own domain from the admin
# page (Settings, Your address) without a console, while EBP itself never gets
# control of the server. See docs/OWN_DOMAIN.md.
#
# It runs as root, started by systemd (deploy/systemd/ebp-address-helper.path)
# whenever EBP drops updates/inbox/address-request.json. It has no network port
# and accepts exactly one kind of request, written by EBP after the owner pressed
# a button (or, for giving up the backup, after 30 good days):
#
#   {"action":"address","main":"pay.myshop.com","others":["203-0-113-7.sslip.io"],"id":"<hex>"}
#
# It then serves exactly those names: it sets EBP_DOMAIN, EBP_SITE_NAMES,
# EBP_PUBLIC_BASE_URL and EBP_PUBLIC_ALIASES in .env and restarts the web server
# and EBP so they use them. Every check and decision is made by EBP; this helper
# only refuses anything that is not a plain host name (checked again here), at
# most three names, no duplicates. Nothing from the request is ever run or used
# as a path.
set -euo pipefail

HELPER_VERSION=1

main() {
  cd "$(dirname "$0")/.."
  verify_root_dir "$PWD" || exit 1
  local dir="${EBP_UPDATES_DIR:-$PWD/updates}"
  local inbox="$dir/inbox" outdir="$dir/status"
  local req="$inbox/address-request.json" status_file="$outdir/address-status.json"
  [ -d "$inbox" ] && [ -d "$outdir" ] || { echo "address helper: $inbox or $outdir is missing (run scripts/install-update-helper.sh)" >&2; exit 1; }
  verify_updates_dirs "$dir" "$outdir" || exit 1
  [ ! -L "$outdir/.lock" ] || { echo "address helper: refusing symlink lock $outdir/.lock" >&2; exit 1; }

  # Shared lock with update-helper.sh so .env writes and git checkouts never race (M10).
  exec 9>"$outdir/.lock"
  flock -w 600 9 || exit 0

  # Prefer the compiled Rust host-helper when available (zero Python / sed).
  local rust_bin=""
  if rust_bin="$(pick_rust_bin)"; then
    exec "$rust_bin" host-helper address "$PWD"
  fi

  write_json "$outdir/address-helper.json" "{\"helper_version\":$HELPER_VERSION,\"at\":$(date +%s)}"

  [ -e "$req" ] || [ -L "$req" ] || exit 0
  local parsed="" bad_id=""
  parsed="$(parse_request "$req" || true)"
  if [ -d "$req" ] && [ ! -L "$req" ]; then
    rm -rf -- "$req"
  else
    rm -f -- "$req"
  fi
  if [ -z "$parsed" ]; then
    write_json "$status_file" "{\"state\":\"failed\",\"code\":\"bad_request\",\"id\":\"\",\"at\":$(date +%s)}"
    exit 0
  fi
  case "$parsed" in
    BAD_ID:*)
      bad_id="${parsed#BAD_ID:}"
      write_json "$status_file" "{\"state\":\"failed\",\"code\":\"bad_request\",\"id\":\"$bad_id\",\"at\":$(date +%s)}"
      exit 0
      ;;
  esac

  local id main names aliases
  id="$(printf '%s\n' "$parsed" | sed -n 1p)"
  main="$(printf '%s\n' "$parsed" | sed -n 2p)"
  names="$(printf '%s\n' "$parsed" | sed -n 3p)"
  aliases="$(printf '%s\n' "$parsed" | sed -n 4p)"

  write_json "$status_file" "{\"state\":\"working\",\"code\":\"ok\",\"id\":\"$id\",\"at\":$(date +%s)}"

  if [ -L .env ]; then
    write_json "$status_file" "{\"state\":\"failed\",\"code\":\"restart_failed\",\"id\":\"$id\",\"at\":$(date +%s)}"
    exit 0
  fi

  # Snapshot .env before editing so a failed restart restores the previous config.
  local env_bak="" had_env=0
  if [ -f .env ]; then
    had_env=1
    env_bak="$(umask 077 && mktemp .env.bak.XXXXXX)"
    cp -p .env "$env_bak"
  fi

  if ! set_env EBP_DOMAIN "$main" \
    || ! set_env EBP_SITE_NAMES "$names" \
    || ! set_env EBP_PUBLIC_BASE_URL "https://$main" \
    || ! set_env EBP_PUBLIC_ALIASES "$aliases"; then
    if [ "$had_env" = 1 ] && [ -n "$env_bak" ]; then
      mv -f -T "$env_bak" .env || rm -f "$env_bak"
    else
      rm -f .env
    fi
    write_json "$status_file" "{\"state\":\"failed\",\"code\":\"restart_failed\",\"id\":\"$id\",\"at\":$(date +%s)}"
    exit 0
  fi

  # Recreate only what reads these settings: the web server and EBP.
  local log_tmp
  log_tmp="$(mktemp "$outdir/.log.XXXXXX")"
  if docker compose up -d --no-deps caddy ebp > "$log_tmp" 2>&1; then
    [ -n "$env_bak" ] && rm -f "$env_bak"
    chmod 0644 "$log_tmp"
    mv -f -T "$log_tmp" "$outdir/address-last-run.log"
    write_json "$status_file" "{\"state\":\"done\",\"code\":\"ok\",\"id\":\"$id\",\"at\":$(date +%s)}"
  else
    if [ "$had_env" = 1 ] && [ -n "$env_bak" ]; then
      mv -f -T "$env_bak" .env || rm -f "$env_bak"
    else
      rm -f .env
    fi
    # Re-converge containers back to the restored .env so a partial restart
    # cannot leave Caddy and EBP on mismatched configs.
    docker compose up -d --no-deps caddy ebp >> "$log_tmp" 2>&1 || true
    chmod 0644 "$log_tmp"
    mv -f -T "$log_tmp" "$outdir/address-last-run.log"
    write_json "$status_file" "{\"state\":\"failed\",\"code\":\"restart_failed\",\"id\":\"$id\",\"at\":$(date +%s)}"
  fi
}

# Verify updates/ and updates/status/ are real directories (not symlinks), and
# when running as root are root-owned and not group/world-writable.
verify_updates_dirs() {
  local p uid mode
  for p in "$@"; do
    [ ! -L "$p" ] || { echo "address helper: refusing symlink $p" >&2; return 1; }
    [ -d "$p" ] || { echo "address helper: $p is not a directory" >&2; return 1; }
    if [ "$(id -u)" = 0 ]; then
      uid="$(stat -c %u "$p" 2>/dev/null || echo 1)"
      [ "$uid" = 0 ] || { echo "address helper: $p must be root-owned" >&2; return 1; }
      mode="$(stat -c %a "$p" 2>/dev/null || echo 777)"
      (( (8#$mode & 8#022) == 0 )) || { echo "address helper: $p must not be group/world-writable" >&2; return 1; }
    fi
  done
  return 0
}

# When running as root, verify the install folder and scripts are not owned by
# the container uid (10001), symlinked, mixed-owner, or world-writable (and not
# group-writable when root-owned) before executing from them (M9).
verify_root_dir() {
  [ "$(id -u)" = 0 ] || return 0
  local base="$1" real_base ebp_uid="${EBP_CONTAINER_UID:-10001}" p uid base_uid="" mode
  real_base="$(cd -P "$base" && pwd -P)"
  for p in "$real_base" "$real_base/scripts"; do
    [ -e "$p" ] || continue
    [ ! -L "$p" ] || { echo "address helper: refusing symlink $p" >&2; return 1; }
    uid="$(stat -c %u "$p" 2>/dev/null || echo "$ebp_uid")"
    [ "$uid" != "$ebp_uid" ] || { echo "address helper: refusing container-owned $p" >&2; return 1; }
    if [ -z "$base_uid" ]; then
      base_uid="$uid"
    elif [ "$uid" != "$base_uid" ] && [ "$uid" != 0 ]; then
      echo "address helper: refusing mixed-owner $p" >&2
      return 1
    fi
    mode="$(stat -c %a "$p" 2>/dev/null || echo 777)"
    if [ "$uid" = 0 ]; then
      (( (8#$mode & 8#022) == 0 )) || { echo "address helper: $p must not be group/world-writable" >&2; return 1; }
    else
      (( (8#$mode & 8#002) == 0 )) || { echo "address helper: $p must not be world-writable" >&2; return 1; }
    fi
  done
  return 0
}

# Write or replace KEY=VALUE in .env (0600 temp file, then atomic rename).
set_env() {
  [ ! -L .env ] || return 1
  local tmp rc=0
  tmp="$(umask 077 && mktemp .env.XXXXXX)"
  if [ -f .env ]; then
    grep -v "^$1=" .env > "$tmp" || rc=$?
    if [ "$rc" -gt 1 ]; then
      rm -f "$tmp"
      return 1
    fi
    chmod --reference=.env "$tmp" 2>/dev/null || chmod 0600 "$tmp"
  else
    chmod 0600 "$tmp"
  fi
  printf '%s=%s\n' "$1" "$2" >> "$tmp"
  mv -f -T "$tmp" .env
}

# Prints four lines (id, main, site names, aliases) when the request is valid;
# "BAD_ID:<id>" when validation fails on a request with a valid hex id; nothing otherwise.
parse_request() {
  python3 -I - "$1" <<'PY'
import json, os, re, stat, sys
LABEL = r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?"
HOST = re.compile(r"\A(?:%s\.)+[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?\Z" % LABEL)
ID = re.compile(r"\A[0-9a-f]{16,64}\Z")
valid_id = ""
def bad():
    if valid_id:
        print("BAD_ID:" + valid_id)
    sys.exit(1)
try:
    fd = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_size > 2048:
            sys.exit(1)
        data = os.read(fd, 2049)
    finally:
        os.close(fd)
    if len(data) > 2048:
        sys.exit(1)
    d = json.loads(data.decode("utf-8"))
    if not isinstance(d, dict):
        sys.exit(1)
    rid = d.get("id")
    if isinstance(rid, str) and ID.fullmatch(rid):
        valid_id = rid
    if d.get("action") != "address" or not valid_id:
        bad()
    main, others = d.get("main"), d.get("others")
    if not isinstance(others, list) or len(others) > 2:
        bad()
    names = [main] + others
    for n in names:
        if not isinstance(n, str) or len(n) > 253 or not HOST.fullmatch(n):
            bad()
    if len(set(names)) != len(names):
        bad()
    print(valid_id)
    print(main)
    print(", ".join(names))
    print(",".join("https://" + n for n in others))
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

main "$@"
exit 0
