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

_script_dir="$(cd -P "$(dirname "$0")" && pwd -P)"
_base_dir="$(cd -P "$_script_dir/.." && pwd -P)"
_host_lib_dir="$_script_dir/lib"
_host_lib="$_host_lib_dir/host-common.sh"
if [ "$(id -u)" = 0 ]; then
  _ebp_uid="${EBP_CONTAINER_UID:-10001}"
  _base_uid=""
  for _p in "$_base_dir" "$_script_dir" "$_host_lib_dir" "$_host_lib"; do
    [ ! -L "$_p" ] || { echo "address helper: refusing symlink $_p" >&2; exit 1; }
    if [ "$_p" = "$_host_lib" ]; then
      [ -f "$_p" ] || { echo "address helper: $_p is not a regular file" >&2; exit 1; }
    else
      [ -d "$_p" ] || { echo "address helper: $_p is not a directory" >&2; exit 1; }
    fi
    _uid="$(stat -c %u "$_p" 2>/dev/null || echo "$_ebp_uid")"
    [ "$_uid" != "$_ebp_uid" ] || { echo "address helper: refusing container-owned $_p" >&2; exit 1; }
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] && [ "$_uid" != 0 ]; then
      echo "address helper: refusing non-root-owned $_p (uid $_uid); run 'sudo chown -R root:root $_base_dir'" >&2; exit 1
    fi
    if [ -z "$_base_uid" ]; then
      _base_uid="$_uid"
    elif [ "$_uid" != "$_base_uid" ] && [ "$_uid" != 0 ]; then
      echo "address helper: refusing mixed-owner $_p" >&2; exit 1
    fi
    _mode="$(stat -c %a "$_p" 2>/dev/null || echo 777)"
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] || [ "$_uid" = 0 ]; then
      (( (8#$_mode & 8#022) == 0 )) || { echo "address helper: $_p must not be group/world-writable" >&2; exit 1; }
    else
      (( (8#$_mode & 8#002) == 0 )) || { echo "address helper: $_p must not be world-writable" >&2; exit 1; }
    fi
  done
  unset _ebp_uid _base_uid _p _uid _mode
fi
# shellcheck source=scripts/lib/host-common.sh
source "$_host_lib"
unset _script_dir _base_dir _host_lib_dir _host_lib

HELPER_VERSION=1

main() {
  cd "$(dirname "$0")/.."
  verify_root_dir "address helper" "$PWD" --require-root || exit 1
  local dir="${EBP_UPDATES_DIR:-$PWD/updates}"
  local inbox="$dir/inbox" outdir="$dir/status"
  local req="$inbox/address-request.json" status_file="$outdir/address-status.json"
  [ -d "$inbox" ] && [ -d "$outdir" ] || { echo "address helper: $inbox or $outdir is missing (run scripts/install-update-helper.sh)" >&2; exit 1; }
  verify_updates_dirs "address helper" "$dir" "$outdir" || exit 1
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

main "$@"
exit 0
