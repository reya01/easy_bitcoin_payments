#!/usr/bin/env bash
# Install (or remove) the EBP update helper, so updates can be started from the
# admin page's Home tab. Run once, as root, from the EBP folder:
#
#   sudo ./scripts/install-update-helper.sh             # install or refresh
#   sudo ./scripts/install-update-helper.sh --uninstall # remove it again
#
# What it does:
#   * makes updates/inbox (EBP may write a request there) and updates/status
#     (only root writes there; EBP reads it), see scripts/update-helper.sh;
#   * installs small systemd units that run the helpers when a request appears:
#     the update helper, and the address helper (moving to your own domain,
#     docs/OWN_DOMAIN.md), which works the same way;
#   * runs the helper once so the admin page can see it is installed.
# It never updates anything by itself. Updates still happen only when the owner
# presses Update on the Home tab, twice, after seeing the signature result.
set -euo pipefail

_script_dir="$(cd -P "$(dirname "$0")" && pwd -P)"
_base_dir="$(cd -P "$_script_dir/.." && pwd -P)"
_host_lib_dir="$_script_dir/lib"
_host_lib="$_host_lib_dir/host-common.sh"
if [ "$(id -u)" = 0 ]; then
  _ebp_uid="${EBP_CONTAINER_UID:-10001}"
  _base_uid=""
  for _p in "$_base_dir" "$_script_dir" "$_host_lib_dir" "$_host_lib"; do
    [ ! -L "$_p" ] || { echo "Refusing symlink $_p" >&2; exit 1; }
    if [ "$_p" = "$_host_lib" ]; then
      [ -f "$_p" ] || { echo "$_p is not a regular file" >&2; exit 1; }
    else
      [ -d "$_p" ] || { echo "$_p is not a directory" >&2; exit 1; }
    fi
    _uid="$(stat -c %u "$_p" 2>/dev/null || echo "$_ebp_uid")"
    [ "$_uid" != "$_ebp_uid" ] || { echo "Refusing container-owned $_p" >&2; exit 1; }
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] && [ "$_uid" != 0 ]; then
      echo "Refusing non-root-owned $_p (uid $_uid); run 'sudo chown -R root:root $_base_dir'" >&2; exit 1
    fi
    if [ -z "$_base_uid" ]; then
      _base_uid="$_uid"
    elif [ "$_uid" != "$_base_uid" ] && [ "$_uid" != 0 ]; then
      echo "Refusing mixed-owner $_p" >&2; exit 1
    fi
    _mode="$(stat -c %a "$_p" 2>/dev/null || echo 777)"
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] || [ "$_uid" = 0 ]; then
      (( (8#$_mode & 8#022) == 0 )) || { echo "$_p must not be group/world-writable" >&2; exit 1; }
    else
      (( (8#$_mode & 8#002) == 0 )) || { echo "$_p must not be world-writable" >&2; exit 1; }
    fi
  done
  unset _ebp_uid _base_uid _p _uid _mode
fi
# shellcheck source=scripts/lib/host-common.sh
source "$_host_lib"
unset _script_dir _base_dir _host_lib_dir _host_lib

main() {
  cd "$(dirname "$0")/.."
  local dir; dir="$(pwd)"
  local units="${EBP_SYSTEMD_DIR:-/etc/systemd/system}"
  local ebp_uid="${EBP_CONTAINER_UID:-10001}"

  [ "$(id -u)" = 0 ] || { echo "Run this as root (for example: sudo $0)." >&2; exit 1; }
  case "$dir" in *[!A-Za-z0-9/._-]*) echo "The EBP folder path has unusual characters: $dir" >&2; exit 1 ;; esac

  # Root helpers execute scripts and git from $dir. Refuse container-owned
  # (uid 10001), symlinked scripts/.git, mixed-owner, world-writable, or
  # group-writable root-owned directories while staying compatible with
  # existing non-root installs (M9).
  local real_dir
  real_dir="$(cd -P "$dir" && pwd -P)"
  verify_root_dir "install-update-helper" "$dir" --with-git --require-root || exit 1
  if [ "${EBP_ROOT_DIR_UID:-0}" != 0 ] && [ "${1:-}" != "--refresh" ] && [ "${1:-}" != "--uninstall" ]; then
    echo "Note: $real_dir is owned by uid $EBP_ROOT_DIR_UID; for strongest host isolation, keep it owned by root:root." >&2
  fi

  if [ "${1:-}" = "--uninstall" ]; then
    systemctl disable --now ebp-update-helper.path ebp-address-helper.path 2>/dev/null || true
    rm -f "$units/ebp-update-helper.path" "$units/ebp-update-helper.service" \
      "$units/ebp-address-helper.path" "$units/ebp-address-helper.service" \
      "$dir/updates/status/helper.json" "$dir/updates/status/address-helper.json"
    rm -rf "$dir/updates/bin"
    systemctl daemon-reload 2>/dev/null || true
    echo "The update helper was removed. Update from the Console with ./scripts/update.sh instead."
    exit 0
  fi

  local refresh=0
  if [ "${1:-}" = "--refresh" ]; then
    refresh=1
  fi

  command -v python3 >/dev/null || { echo "python3 is needed (it is on Ubuntu by default)." >&2; exit 1; }
  command -v flock >/dev/null || { echo "flock is needed (package util-linux)." >&2; exit 1; }

  install -d -m 0755 -o root -g root "$dir/updates" "$dir/updates/status" "$dir/updates/bin"
  install -d -m 0770 -o "$ebp_uid" -g "$ebp_uid" "$dir/updates/inbox"

  # Anchor the downgrade floor to host-owned state before enabling the helper
  # (covers fresh `main` checkouts with no exact git tag; M2).
  local ver_file="$dir/updates/status/installed-version"
  if [ ! -f "$ver_file" ] && [ ! -L "$ver_file" ]; then
    local seed_ver=""
    seed_ver="$(git -c safe.directory="$real_dir" describe --tags --exact-match HEAD 2>/dev/null | sed 's/^v//' || true)"
    if [ -z "$seed_ver" ] && [ -f "$real_dir/Cargo.toml" ] && [ ! -L "$real_dir/Cargo.toml" ]; then
      seed_ver="$(sed -n 's/^version *= *"\([^"]*\)"/\1/p' "$real_dir/Cargo.toml" | head -n 1 || true)"
    fi
    if printf '%s' "$seed_ver" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'; then
      local vtmp=""
      vtmp="$(mktemp "$dir/updates/status/.ver.XXXXXX")"
      printf '%s\n' "$seed_ver" > "$vtmp"
      chmod 0644 "$vtmp"
      mv -f -T "$vtmp" "$ver_file"
    fi
  fi

  # Refresh the compiled Rust host helper from the verified Docker image layer
  # (self-tested before atomic install; safe no-op if Docker hasn't started yet).
  if [ -x ./scripts/extract-host-helper.sh ]; then
    ./scripts/extract-host-helper.sh "$dir" || true
  fi

  for u in ebp-update-helper.path ebp-update-helper.service ebp-address-helper.path ebp-address-helper.service; do
    sed "s#/opt/ebp#$dir#g" "deploy/systemd/$u" > "$units/$u.new"
    chmod 0644 "$units/$u.new"
    mv -f "$units/$u.new" "$units/$u"
  done
  systemctl daemon-reload
  systemctl enable --now ebp-update-helper.path ebp-address-helper.path >/dev/null

  # Run once so the admin page can see the helpers are installed.
  # Under --refresh (called from start.sh or update-helper.sh during an update),
  # update-helper.sh already holds the shared lock ($dir/updates/status/.lock),
  # so skip invoking either helper and announce address-helper.json directly (M10).
  if [ "$refresh" = 0 ]; then
    ./scripts/update-helper.sh || true
    ./scripts/address-helper.sh || true
  else
    write_json "$dir/updates/status/address-helper.json" "{\"helper_version\":1,\"at\":$(date +%s)}"
  fi

  if [ "$refresh" = 0 ]; then
    echo "The update helper is installed. From now on you can update from the admin"
    echo "page: Home tab, Update card. You decide twice and see the signature first."
    echo "To remove it: sudo $0 --uninstall"
  fi
}

main "$@"
