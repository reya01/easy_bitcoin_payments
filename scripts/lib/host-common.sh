# shellcheck shell=bash
# Shared host-side helpers sourced by Easy Bitcoin Payments shell scripts
# (start.sh, update.sh, update-helper.sh, address-helper.sh, install-update-helper.sh).
#
# Always sourced at top level before `main "$@"` so bash parses every function
# into memory before `update.sh` checks out a new release tag. Root-privileged
# scripts verify ownership/permissions of this file and scripts/lib before sourcing.

# Verify updates/ and updates/status/ are real directories (not symlinks), and
# when running as root are root-owned and not group/world-writable.
# Usage: verify_updates_dirs <label> <dir...>
verify_updates_dirs() {
  local label="$1" p uid mode
  shift
  for p in "$@"; do
    [ ! -L "$p" ] || { echo "$label: refusing symlink $p" >&2; return 1; }
    [ -d "$p" ] || { echo "$label: $p is not a directory" >&2; return 1; }
    if [ "$(id -u)" = 0 ]; then
      uid="$(stat -c %u "$p" 2>/dev/null || echo 1)"
      [ "$uid" = 0 ] || { echo "$label: $p must be root-owned" >&2; return 1; }
      mode="$(stat -c %a "$p" 2>/dev/null || echo 777)"
      (( (8#$mode & 8#022) == 0 )) || { echo "$label: $p must not be group/world-writable" >&2; return 1; }
    fi
  done
  return 0
}

# When running as root, verify the install folder, scripts, scripts/lib,
# deploy/systemd, individual shell/systemd files, and optionally .git are not
# owned by the container uid (10001), symlinked, mixed-owner, or world-writable
# (and not group-writable when root-owned). Pass --require-root in root-privileged
# systemd helpers/updaters to additionally require uid 0 ownership and no group
# write (M3); set EBP_ALLOW_NONROOT_OWNER=1 only for explicit local dev testing.
# Usage: verify_root_dir <label> <base> [--with-git] [--require-root]
verify_root_dir() {
  EBP_ROOT_DIR_UID=0
  [ "$(id -u)" = 0 ] || return 0
  local label="$1" base="$2"
  shift 2
  local with_git="" require_root="" arg
  for arg in "$@"; do
    case "$arg" in
      --with-git) with_git=1 ;;
      --require-root) require_root=1 ;;
    esac
  done
  local real_base ebp_uid="${EBP_CONTAINER_UID:-10001}" p uid base_uid="" mode
  real_base="$(cd -P "$base" && pwd -P)"
  local paths=("$real_base" "$real_base/scripts" "$real_base/scripts/lib")
  if [ -e "$real_base/deploy/systemd" ]; then
    paths+=("$real_base/deploy/systemd")
  fi
  if [ -n "$with_git" ]; then
    paths+=("$real_base/.git")
  fi
  for p in \
    "$real_base/Cargo.toml" \
    "$real_base/docker-compose.yml" \
    "$real_base/Dockerfile" \
    "$real_base/scripts"/*.sh \
    "$real_base/scripts/lib"/*.sh \
    "$real_base/deploy/systemd"/*; do
    [ -e "$p" ] || [ -L "$p" ] || continue
    paths+=("$p")
  done
  for p in "${paths[@]}"; do
    [ -e "$p" ] || [ -L "$p" ] || continue
    [ ! -L "$p" ] || { echo "$label: refusing symlink $p" >&2; return 1; }
    if [ "$p" = "$real_base" ] || [ "$p" = "$real_base/scripts" ] || [ "$p" = "$real_base/scripts/lib" ] || [ "$p" = "$real_base/deploy/systemd" ]; then
      [ -d "$p" ] || { echo "$label: $p is not a directory" >&2; return 1; }
    fi
    uid="$(stat -c %u "$p" 2>/dev/null || echo "$ebp_uid")"
    [ "$uid" != "$ebp_uid" ] || { echo "$label: refusing container-owned $p" >&2; return 1; }
    if [ -n "$require_root" ] && [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] && [ "$uid" != 0 ]; then
      echo "$label: refusing non-root-owned $p (uid $uid); run 'sudo chown -R root:root $real_base'" >&2
      return 1
    fi
    if [ -z "$base_uid" ]; then
      base_uid="$uid"
    elif [ "$uid" != "$base_uid" ] && [ "$uid" != 0 ]; then
      echo "$label: refusing mixed-owner $p" >&2
      return 1
    fi
    mode="$(stat -c %a "$p" 2>/dev/null || echo 777)"
    if [ -n "$require_root" ] || [ "$uid" = 0 ]; then
      (( (8#$mode & 8#022) == 0 )) || { echo "$label: $p must not be group/world-writable" >&2; return 1; }
    else
      (( (8#$mode & 8#002) == 0 )) || { echo "$label: $p must not be world-writable" >&2; return 1; }
    fi
  done
  # shellcheck disable=SC2034
  EBP_ROOT_DIR_UID="${base_uid:-0}"
  return 0
}

# Write or replace KEY=VALUE in .env atomically (0600 temp file, symlink-safe; M5).
host_set_env() {
  local key="${1:-}" val="${2:-}"
  if [[ ! "$key" =~ ^[A-Z0-9_]+$ ]]; then
    echo "error: invalid .env key '$key'" >&2
    return 1
  fi
  if [ -L .env ]; then
    echo "error: .env is a symlink; refusing to modify it" >&2
    return 1
  fi
  local tmp rc=0
  tmp="$(umask 077 && mktemp .env.XXXXXX)" || return 1
  if [ -f .env ]; then
    grep -v "^${key}=" .env > "$tmp" || rc=$?
    if [ "$rc" -gt 1 ]; then
      rm -f "$tmp"
      return 1
    fi
    chmod --reference=.env "$tmp" 2>/dev/null || chmod 0600 "$tmp" || { rm -f "$tmp"; return 1; }
  else
    chmod 0600 "$tmp" || { rm -f "$tmp"; return 1; }
  fi
  if ! printf '%s=%s\n' "$key" "$val" >> "$tmp" || ! mv -f -T "$tmp" .env; then
    rm -f "$tmp"
    return 1
  fi
}

# Remove KEY from .env atomically (0600 temp file, symlink-safe; M5).
host_unset_env() {
  local key="${1:-}"
  if [[ ! "$key" =~ ^[A-Z0-9_]+$ ]]; then
    echo "error: invalid .env key '$key'" >&2
    return 1
  fi
  if [ -L .env ]; then
    echo "error: .env is a symlink; refusing to modify it" >&2
    return 1
  fi
  [ -f .env ] || return 0
  local tmp rc=0
  tmp="$(umask 077 && mktemp .env.XXXXXX)" || return 1
  grep -v "^${key}=" .env > "$tmp" || rc=$?
  if [ "$rc" -gt 1 ]; then
    rm -f "$tmp"
    return 1
  fi
  chmod --reference=.env "$tmp" 2>/dev/null || chmod 0600 "$tmp" || { rm -f "$tmp"; return 1; }
  if ! mv -f -T "$tmp" .env; then
    rm -f "$tmp"
    return 1
  fi
}

set_env() {
  host_set_env "$@"
}

# Write a file by temp-and-rename, so a symlink at the target is replaced, not followed.
write_json() {
  local target="$1" body="$2" tmp
  tmp="$(mktemp "$(dirname "$target")/.tmp.XXXXXX")" || return 1
  if ! printf '%s\n' "$body" > "$tmp" || ! chmod 0644 "$tmp" || ! mv -f -T "$tmp" "$target"; then
    rm -f "$tmp"
    return 1
  fi
}

# Pick the compiled host-helper Rust binary when present, trusted, and passing self-test.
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
