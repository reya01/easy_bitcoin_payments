#!/usr/bin/env bash
# Update this server to a release of Easy Bitcoin Payments, after checking it.
#
# Run it yourself, from the folder that holds docker-compose.yml, when YOU
# decide to update. Nothing in EBP ever runs it for you (no timer, no
# auto-update).
#
#   ./scripts/update.sh 0.2.1-rc1              # signed image, about a minute
#   ./scripts/update.sh --check 0.2.1-rc1      # only check it, change nothing
#   ./scripts/update.sh --from-source 0.2.1-rc1  # build it yourself (slow, fully independent)
#   ./scripts/update.sh --verify-running       # is the server running exactly its signed release?
#   ./scripts/update.sh --prepare-only --allow-unknown-running-version --yes 0.2.1-rc1
#                                              # verify, checkout, store EBP_IMAGE, pull (used by vps-setup.sh)
#
# The update helper (scripts/update-helper.sh) runs this same script when the owner
# presses Update on the admin page's Home tab. It sets EBP_UPDATE_STATUS so each
# result is also written as a small status file, and passes --expect-digest so only
# the exact image the owner was shown can be installed.
#
# What it does, in order:
#   1. works out which version you run now and REFUSES to go backwards
#   2. downloads the release's image address (a "digest": the exact file)
#   3. checks the cryptographic signature with cosign: the image must have been
#      built and signed by this project's release workflow for exactly that tag
#   4. shows you the version, the digest and the result, and asks you to type yes
#   5. only then switches the server to that exact image
#
# Read this file before you run it: it is the one piece of the update that
# comes from `git` and not from the signed release (see docs/UPGRADING.md).
#
# Why it is all inside functions: the script switches the folder to the
# release's files part-way through, and bash reads a script as it runs, so the
# whole file is read before anything changes.
set -euo pipefail
export LC_ALL=C

_script_dir="$(cd -P "$(dirname "$0")" && pwd -P)"
_base_dir="$(cd -P "$_script_dir/.." && pwd -P)"
_host_lib_dir="$_script_dir/lib"
_host_lib="$_host_lib_dir/host-common.sh"
if [ "$(id -u)" = 0 ]; then
  _ebp_uid="${EBP_CONTAINER_UID:-10001}"
  _base_uid=""
  for _p in "$_base_dir" "$_script_dir" "$_host_lib_dir" "$_host_lib"; do
    [ ! -L "$_p" ] || { printf 'Stopped: refusing symlink %s\nNothing was changed.\n' "$_p" >&2; exit 1; }
    if [ "$_p" = "$_host_lib" ]; then
      [ -f "$_p" ] || { printf 'Stopped: %s is not a regular file\nNothing was changed.\n' "$_p" >&2; exit 1; }
    else
      [ -d "$_p" ] || { printf 'Stopped: %s is not a directory\nNothing was changed.\n' "$_p" >&2; exit 1; }
    fi
    _uid="$(stat -c %u "$_p" 2>/dev/null || echo "$_ebp_uid")"
    [ "$_uid" != "$_ebp_uid" ] || { printf 'Stopped: refusing container-owned %s\nNothing was changed.\n' "$_p" >&2; exit 1; }
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] && [ "$_uid" != 0 ]; then
      printf "Stopped: refusing non-root-owned %s (uid %s); run 'sudo chown -R root:root %s'\nNothing was changed.\n" "$_p" "$_uid" "$_base_dir" >&2; exit 1
    fi
    if [ -z "$_base_uid" ]; then
      _base_uid="$_uid"
    elif [ "$_uid" != "$_base_uid" ] && [ "$_uid" != 0 ]; then
      printf 'Stopped: refusing mixed-owner %s\nNothing was changed.\n' "$_p" >&2; exit 1
    fi
    _mode="$(stat -c %a "$_p" 2>/dev/null || echo 777)"
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] || [ "$_uid" = 0 ]; then
      (( (8#$_mode & 8#022) == 0 )) || { printf 'Stopped: %s must not be group/world-writable\nNothing was changed.\n' "$_p" >&2; exit 1; }
    else
      (( (8#$_mode & 8#002) == 0 )) || { printf 'Stopped: %s must not be world-writable\nNothing was changed.\n' "$_p" >&2; exit 1; }
    fi
  done
  unset _ebp_uid _base_uid _p _uid _mode
fi
# shellcheck source=scripts/lib/host-common.sh
source "$_host_lib"
unset _script_dir _base_dir _host_lib_dir _host_lib

REPO="reya01/easy_bitcoin_payments"
IMAGE_REPO="ghcr.io/${REPO}"
OIDC_ISSUER="https://token.actions.githubusercontent.com"
VERSION_RE='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$'

say() { printf '%s\n' "$*"; }

# For the update helper: when EBP_UPDATE_STATUS names a file, every outcome is also
# written there as one line of JSON (fixed state and code words, plus version numbers,
# the digest and the commit, each checked against a strict pattern first). Written to a
# temporary file and renamed, so a reader never sees half a file and a symlink at the
# target is replaced, not followed.
STATUS_FILE="${EBP_UPDATE_STATUS:-}"
REQUEST_ID="${EBP_UPDATE_REQUEST_ID:-}"
S_RUNNING=""; S_VERSION=""; S_DIGEST=""; S_COMMIT=""; S_RUN_URL=""
only() { printf '%s' "$2" | grep -Eq "$1" && printf '%s' "$2" || true; }
status() {
  [ -n "$STATUS_FILE" ] || return 0
  local state="$1" code="${2:-}" dir tmp
  dir="$(dirname "$STATUS_FILE")"
  tmp="$(mktemp "$dir/.status.XXXXXX")" || return 0
  printf '{"state":"%s","code":"%s","request_id":"%s","running":"%s","version":"%s","digest":"%s","commit":"%s","run_url":"%s","at":%s}\n' \
    "$(only '^[a-z_]+$' "$state")" "$(only '^[a-z_]+$' "$code")" "$(only '^[0-9a-f]{16,64}$' "$REQUEST_ID")" \
    "$(only "$VERSION_RE" "$S_RUNNING")" "$(only "$VERSION_RE" "$S_VERSION")" \
    "$(only '^sha256:[0-9a-f]{64}$' "$S_DIGEST")" "$(only '^[0-9a-f]{40}$' "$S_COMMIT")" \
    "$(only "^https://github\\.com/${REPO}/actions/runs/[0-9]+(/attempts/[0-9]+)?$" "$S_RUN_URL")" \
    "$(date +%s)" > "$tmp"
  chmod 0644 "$tmp"
  mv -f -T "$tmp" "$STATUS_FILE"
}
# die "message" [code]: stop, say nothing changed, and record why (code) for the helper.
die() { status refused "${2:-error}"; printf 'Stopped: %s\nNothing was changed.\n' "$1" >&2; exit 1; }

# Compare two versions like 0.2.0-rc5 and 0.2.1: prints -1, 0 or 1.
# A version with a "-something" part is OLDER than the same number without it
# (0.2.0-rc5 is older than 0.2.0), as the semver rules say.
version_cmp() {
  local a="$1" b="$2" ca cb pa pb
  ca="${a%%-*}"; cb="${b%%-*}"
  pa=""; pb=""
  case "$a" in *-*) pa="${a#*-}" ;; esac
  case "$b" in *-*) pb="${b#*-}" ;; esac
  local IFS=.
  local -a xa xb
  read -r -a xa <<< "$ca"
  read -r -a xb <<< "$cb"
  local i
  for i in 0 1 2; do
    if [ "${xa[$i]:-0}" -lt "${xb[$i]:-0}" ]; then echo -1; return; fi
    if [ "${xa[$i]:-0}" -gt "${xb[$i]:-0}" ]; then echo 1; return; fi
  done
  if [ -z "$pa" ] && [ -z "$pb" ]; then echo 0; return; fi
  if [ -z "$pa" ]; then echo 1; return; fi
  if [ -z "$pb" ]; then echo -1; return; fi
  local -a ya yb
  read -r -a ya <<< "$pa"
  read -r -a yb <<< "$pb"
  local n=${#ya[@]}
  if [ "${#yb[@]}" -gt "$n" ]; then n=${#yb[@]}; fi
  for ((i = 0; i < n; i++)); do
    local sa="${ya[$i]-}" sb="${yb[$i]-}"
    if [ -z "$sa" ]; then echo -1; return; fi
    if [ -z "$sb" ]; then echo 1; return; fi
    local na=0 nb=0
    case "$sa" in *[!0-9]*) na=1 ;; esac
    case "$sb" in *[!0-9]*) nb=1 ;; esac
    if [ "$na" = 0 ] && [ "$nb" = 0 ]; then
      if [ "$((10#$sa))" -lt "$((10#$sb))" ]; then echo -1; return; fi
      if [ "$((10#$sa))" -gt "$((10#$sb))" ]; then echo 1; return; fi
    elif [ "$na" = 0 ]; then echo -1; return      # numbers sort before words
    elif [ "$nb" = 0 ]; then echo 1; return
    else
      # Words like rc9 and rc10: compare the word, then the trailing number when
      # both suffixes are pure digits; otherwise compare lexically in C locale.
      local wa="${sa%%[0-9]*}" wb="${sb%%[0-9]*}" da="${sa#"${sa%%[0-9]*}"}" db="${sb#"${sb%%[0-9]*}"}"
      if [[ "$wa" < "$wb" ]]; then echo -1; return; fi
      if [[ "$wa" > "$wb" ]]; then echo 1; return; fi
      if [[ "$da" =~ ^[0-9]+$ && "$db" =~ ^[0-9]+$ ]]; then
        if [ "$((10#$da))" -lt "$((10#$db))" ]; then echo -1; return; fi
        if [ "$((10#$da))" -gt "$((10#$db))" ]; then echo 1; return; fi
      else
        if [[ "$sa" < "$sb" ]]; then echo -1; return; fi
        if [[ "$sa" > "$sb" ]]; then echo 1; return; fi
      fi
    fi
  done
  echo 0
}

# Run git with hooks and fsmonitor disabled, and mark this verified install
# folder as safe.directory so non-root installs work when run under sudo/root (M9).
safe_git() {
  git -c safe.directory="$PWD" -c safe.directory="$(pwd -P)" -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"
}

current_git_ref() {
  safe_git symbolic-ref -q --short HEAD 2>/dev/null \
    || safe_git rev-parse -q --verify HEAD 2>/dev/null \
    || true
}

# Write or replace KEY=VALUE in .env atomically (0600, symlink-safe; M5).
set_env() {
  [ ! -L .env ] || die ".env is a symlink; refusing to modify it" bad_env
  host_set_env "$@"
}
unset_env() {
  [ ! -L .env ] || die ".env is a symlink; refusing to modify it" bad_env
  host_unset_env "$@"
}
get_env() { [ -f .env ] && grep "^$1=" .env | tail -n 1 | cut -d= -f2- || true; }

# Record the installed version in a root-owned file inside updates/status/ (H2).
record_installed_version() {
  local ver="$1"
  local dir="${EBP_UPDATES_DIR:-$PWD/updates}/status"
  [ -d "$dir" ] || return 0
  local tmp
  tmp="$(mktemp "$dir/.ver.XXXXXX")"
  printf '%s\n' "$ver" > "$tmp"
  chmod 0644 "$tmp"
  mv -f -T "$tmp" "$dir/installed-version"
}

# The version this server runs right now, anchored to host-owned state so a
# compromised EBP container cannot spoof a low /api/v1/health version to
# trigger a downgrade (H2). When both host state and container health answer,
# return the higher version so neither can hide a newer installation.
running_version() {
  local require_host="${1:-}"
  local host_ver="" file_ver="" tag_ver="" cargo_ver="" http_ver="" body=""
  local ver_file="${EBP_UPDATES_DIR:-$PWD/updates}/status/installed-version"
  if [ -f "$ver_file" ] && [ ! -L "$ver_file" ]; then
    file_ver="$(head -n 1 "$ver_file" 2>/dev/null | tr -d '\r' || true)"
    printf '%s' "$file_ver" | grep -Eq "$VERSION_RE" || file_ver=""
  fi
  tag_ver="$(safe_git describe --tags --exact-match HEAD 2>/dev/null | sed 's/^v//' || true)"
  printf '%s' "$tag_ver" | grep -Eq "$VERSION_RE" || tag_ver=""
  if [ -f "$PWD/Cargo.toml" ] && [ ! -L "$PWD/Cargo.toml" ]; then
    cargo_ver="$(sed -n 's/^version *= *"\([^"]*\)"/\1/p' "$PWD/Cargo.toml" 2>/dev/null | head -n 1 || true)"
    printf '%s' "$cargo_ver" | grep -Eq "$VERSION_RE" || cargo_ver=""
  fi

  host_ver="$file_ver"
  for candidate in "$tag_ver" "$cargo_ver"; do
    if [ -n "$candidate" ]; then
      if [ -z "$host_ver" ] || [ "$(version_cmp "$candidate" "$host_ver")" = 1 ]; then
        host_ver="$candidate"
      fi
    fi
  done

  # In helper-mode check/apply, never fall back solely to the container-controlled
  # /api/v1/health response when no host-owned version anchor exists (M2).
  if [ "$require_host" = "--require-host-anchor" ] && [ -z "$host_ver" ]; then
    printf ''
    return 0
  fi

  body="$(docker compose exec -T ebp curl -fsS -m 5 http://127.0.0.1:8080/api/v1/health 2>/dev/null || true)"
  http_ver="$(printf '%s' "$body" | sed -n 's/.*"version" *: *"\([^"]*\)".*/\1/p' | head -n 1)"
  printf '%s' "$http_ver" | grep -Eq "$VERSION_RE" || http_ver=""

  if [ -n "$host_ver" ] && [ -n "$http_ver" ]; then
    if [ "$(version_cmp "$http_ver" "$host_ver")" = 1 ]; then
      printf '%s' "$http_ver"
    else
      printf '%s' "$host_ver"
    fi
  elif [ -n "$host_ver" ]; then
    printf '%s' "$host_ver"
  else
    printf '%s' "$http_ver"
  fi
}

# The signature checker. Only this project's pinned copy (./bin/cosign) is
# trusted first, and only while its fingerprint still matches the pin; a
# cosign found elsewhere on this computer is used only as a last resort.
pinned_cosign_ok() {
  [ -x ./bin/cosign ] && [ -x ./scripts/get-cosign.sh ] \
    && ./scripts/get-cosign.sh --verify-local >/dev/null 2>&1
}

# Check the image's signature: it must have been built and signed by this project's release
# workflow for exactly this tag and the tag's commit. Dies (with a status) if not; on success
# sets S_COMMIT and S_RUN_URL. Used for updating and for checking the running server.
verify_signature() {
  local tag="$1" ref="$2"
  local cosign=""
  if pinned_cosign_ok; then
    cosign=./bin/cosign
  else
    say "Getting the signature checker (cosign) once, checked against a pinned fingerprint..."
    if [ -x ./scripts/get-cosign.sh ] && ./scripts/get-cosign.sh >/dev/null 2>&1 && pinned_cosign_ok; then
      cosign=./bin/cosign
    elif command -v cosign >/dev/null 2>&1; then
      cosign="$(command -v cosign)"
      say "Could not get the pinned signature checker, so using the cosign already installed on this computer ($cosign)."
    else
      die "the signature checker 'cosign' could not be set up automatically (it needs internet). Install it yourself (https://docs.sigstore.dev/cosign/system_config/installation/) and run this again." no_cosign
    fi
  fi
  local identity="https://github.com/${REPO}/.github/workflows/release.yml@refs/tags/${tag}"
  # The files in this folder must come from the very commit the image was built from.
  # So the tag's commit is read first, and the signature is checked FOR that commit:
  # cosign refuses the image unless its certificate names exactly that commit. (The
  # certificate's commit is not printed by every cosign version or signature format,
  # so asking cosign to enforce it is the check that works for all of them.)
  safe_git fetch -q --tags origin 2>/dev/null || die "could not fetch the release files from GitHub" fetch_failed
  local want_sha built_sha
  want_sha="$(safe_git rev-parse -q --verify "refs/tags/${tag}^{commit}" || true)"
  [ -n "$want_sha" ] || die "the release files for $tag are not on GitHub (no such tag)" no_tag
  say "Checking the signature (this asks the public Sigstore service, so it needs internet)..."
  local out
  if ! out="$("$cosign" verify "$ref" \
        --certificate-identity "$identity" \
        --certificate-oidc-issuer "$OIDC_ISSUER" \
        --certificate-github-workflow-sha "$want_sha" 2>/dev/null)"; then
    # Say which of the two things failed: the signature itself, or the commit.
    if "$cosign" verify "$ref" \
        --certificate-identity "$identity" \
        --certificate-oidc-issuer "$OIDC_ISSUER" >/dev/null 2>&1; then
      die "the tag $tag points at a different commit than the one the image was built from. Something is wrong; do not update." commit_mismatch
    fi
    die "the signature check FAILED for $ref. This image was not signed by this project's release workflow for $tag. It was not used. If you are sure a release exists, try again in a few minutes; otherwise do not update and tell the project." signature_failed
  fi
  # Cosign accepted the image for exactly this commit. If it also prints the commit
  # (older signature format), that must agree too.
  built_sha="$want_sha"
  local printed
  printed="$(printf '%s' "$out" | sed -n 's/.*"githubWorkflowSha" *: *"\([0-9a-f]\{40\}\)".*/\1/p' | head -n 1)"
  if [ -n "$printed" ] && [ "$printed" != "$want_sha" ]; then
    die "the tag $tag points at a different commit than the one the image was built from. Something is wrong; do not update." commit_mismatch
  fi
  S_COMMIT="$built_sha"
  S_RUN_URL="$(printf '%s' "$out" | grep -Eo "https://github\.com/${REPO}/actions/runs/[0-9]+(/attempts/[0-9]+)?" | head -n 1 || true)"
}

# For the Home tab's "running the real release" line: is the image this server runs exactly
# the one this project's release workflow signed for the version it says it runs? Reads only;
# changes nothing. (It can catch a swapped or changed image. It cannot protect against someone
# who controls this whole computer, who could change this script too.)
verify_running_server() {
  local now=""
  now="$(running_version)"
  S_RUNNING="$now"
  [ -n "$now" ] || die "could not read the version this server runs now (is it running?)" no_running_version
  printf '%s' "$now" | grep -Eq "$VERSION_RE" || die "the running version does not look like a version" bad_version
  S_VERSION="$now"
  local tag="v$now"
  local ref
  ref="$(curl -fsSL -m 30 --max-filesize 2000 "https://github.com/${REPO}/releases/download/${tag}/IMAGE_DIGEST" 2>/dev/null | head -n 1 | tr -d '\r' || true)"
  [ -n "$ref" ] || die "could not download the image address for $tag (no such release, or no internet)" no_digest
  printf '%s' "$ref" | grep -Eq "^${IMAGE_REPO//./\\.}@sha256:[0-9a-f]{64}$" || die "the image address for $tag is not in the expected form" bad_digest
  S_DIGEST="${ref#*@}"
  # What is running: the image of the ebp container, by the registry address it was pulled by.
  local cid="" img="" digests=""
  cid="$(docker compose ps -q ebp 2>/dev/null | head -n 1 || true)"
  [ -n "$cid" ] || die "the payment server is not running" not_running
  img="$(docker inspect --format '{{.Image}}' "$cid" 2>/dev/null || true)"
  digests="$(docker image inspect --format '{{join .RepoDigests " "}}' "$img" 2>/dev/null || true)"
  if [ -z "$digests" ]; then
    die "this server runs an image built on this computer, not a downloaded release, so there is nothing signed to compare it with" built_locally
  fi
  case " $digests " in
    *" $ref "*) ;;
    *) die "this server does NOT run the signed image for $now. Something changed it. Pause new payments and ask for help." running_mismatch ;;
  esac
  verify_signature "$tag" "$ref"
  status verified ok
  say "This server runs exactly the image this project's release workflow signed for $now ($S_DIGEST)."
}

usage() {
  sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
}

main() {
  cd "$(dirname "$0")/.."
  verify_root_dir "update" "$PWD" --with-git --require-root || exit 1

  local check_only="" assume_yes="" from_source="" allow_unknown="" version="" expect_digest="" verify_running="" prepare_only=""
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --check) check_only=1 ;;
      --yes) assume_yes=1 ;;
      --from-source) from_source=1 ;;
      --allow-unknown-running-version) allow_unknown=1 ;;
      --verify-running) verify_running=1 ;;
      --prepare-only) prepare_only=1 ;;
      --expect-digest)
        shift
        [ "$#" -gt 0 ] || die "--expect-digest needs a value like sha256:..." bad_request
        printf '%s' "$1" | grep -Eq '^sha256:[0-9a-f]{64}$' || die "--expect-digest must look like sha256: and 64 hex characters" bad_request
        expect_digest="$1" ;;
      -h|--help) usage; exit 0 ;;
      -*) die "unknown option $1 (try --help)" bad_request ;;
      *) [ -z "$version" ] || die "give one version only" bad_request; version="${1#v}" ;;
    esac
    shift
  done

  # Run by the update helper: no escape hatches. Going backwards stays impossible even
  # when the running version cannot be read, and only the signed image is used.
  if [ -n "$STATUS_FILE" ]; then
    [ -z "$allow_unknown" ] || die "the update helper never skips the downgrade check" not_allowed
    [ -z "$from_source" ] || die "the update helper only installs the signed image" not_allowed
    [ -z "$prepare_only" ] || die "the update helper always starts the updated server" not_allowed
  fi

  if [ -n "$prepare_only" ] && { [ -n "$from_source" ] || [ -n "$verify_running" ]; }; then
    die "--prepare-only is for signed prebuilt images only" bad_request
  fi

  if [ -n "$verify_running" ]; then
    [ -z "$version" ] || die "--verify-running takes no version: it checks the version running now" bad_request
    verify_running_server
    exit 0
  fi

  if [ -z "$version" ]; then
    status refused missing_version
    say "Which version? For example:  ./scripts/update.sh 0.2.1-rc1"
    say "The versions are listed on https://github.com/${REPO}/releases"
    say "(Release candidates are never picked for you: you choose.)"
    exit 1
  fi
  printf '%s' "$version" | grep -Eq "$VERSION_RE" || die "'$version' does not look like a version (like 0.2.1 or 0.2.1-rc1)" bad_version
  local tag="v$version"
  S_VERSION="$version"

  # 1. Never go backwards.
  local now
  if [ -n "$STATUS_FILE" ]; then
    now="$(running_version --require-host-anchor)"
  else
    now="$(running_version)"
  fi
  S_RUNNING="$now"
  if [ -z "$now" ]; then
    if [ -z "$allow_unknown" ]; then
      die "could not read the version this server runs now (is it running? try ./scripts/start.sh first). To go ahead anyway, add --allow-unknown-running-version" no_running_version
    fi
    say "Warning: could not read the running version, so the downgrade check was skipped."
  else
    local cmp
    cmp="$(version_cmp "$version" "$now")"
    if [ "$cmp" = 0 ]; then
      # On a fresh clone of a release tag (or main right at a release commit),
      # HEAD already matches $tag even though EBP_IMAGE has not been configured
      # yet; --prepare-only still verifies and pulls the signed image.
      if [ -z "$prepare_only" ] || [ -n "$(get_env EBP_IMAGE)" ]; then
        status refused same_version
        say "This server already runs $now. Nothing to do."
        exit 0
      fi
    fi
    if [ "$cmp" = -1 ]; then
      die "$version is OLDER than the $now this server runs. EBP does not go backwards (an older version refuses to start on newer data). If you really need an older version, restore a backup (docs/UPGRADING.md, 'The safety net')." older
    fi
  fi

  if [ -n "$from_source" ]; then
    from_source_update "$version" "$tag" "$now" "$check_only" "$assume_yes"
    return
  fi

  # The released image is built for x86-64 computers only for now.
  case "$(uname -m)" in
    x86_64|amd64) ;;
    *) die "the signed image is only built for x86-64 computers, and this one is $(uname -m). Build it yourself instead: ./scripts/update.sh --from-source $version" arch ;;
  esac

  # 2. The exact image for this release.
  local ref
  ref="$(curl -fsSL -m 30 --max-filesize 2000 "https://github.com/${REPO}/releases/download/${tag}/IMAGE_DIGEST" 2>/dev/null | head -n 1 | tr -d '\r' || true)"
  [ -n "$ref" ] || die "could not download the image address for $tag. Does that release exist (https://github.com/${REPO}/releases/tag/${tag}), and does this server have internet?" no_digest
  printf '%s' "$ref" | grep -Eq "^${IMAGE_REPO//./\\.}@sha256:[0-9a-f]{64}$" || die "the image address for $tag is not in the expected form (${IMAGE_REPO}@sha256:...), so it was not used" bad_digest
  local digest="${ref#*@}"
  S_DIGEST="$digest"
  if [ -n "$expect_digest" ] && [ "$digest" != "$expect_digest" ]; then
    die "the image for $tag is now $digest, not the $expect_digest you were shown. Check again before updating." digest_changed
  fi

  # 3. The signature.
  verify_signature "$tag" "$ref"
  local built_sha="$S_COMMIT"

  # 4. Show everything, then ask.
  say
  say "================================================================"
  say "  Update EBP"
  say "    running now : ${now:-unknown}"
  say "    update to   : $version"
  say "    image       : $digest"
  say "    signature   : OK. Built and signed by this project's release"
  say "                  workflow for $tag (commit ${built_sha:0:12})"
  say "    release     : https://github.com/${REPO}/releases/tag/${tag}"
  say "================================================================"
  say "A signature shows who built it, not that it is bug-free. Read the release"
  say "notes first, and download a fresh backup (Settings) before you continue."
  if [ -n "$check_only" ]; then
    say
    status ready ok
    say "Check only: nothing was changed."
    exit 0
  fi
  if [ -z "$assume_yes" ]; then
    [ -t 0 ] || die "this needs a person to type yes (or add --yes)" needs_person
    printf 'Type yes to update now: '
    local answer=""
    read -r answer
    [ "$answer" = "yes" ] || die "you did not type yes" not_confirmed
  fi
  status updating ok

  # 5. Switch. The folder's files move to the release's own files first.
  local prev_ref previous
  prev_ref="$(current_git_ref)"
  previous="$(get_env EBP_IMAGE)"
  [ ! -L .env ] || die ".env is a symlink; refusing to modify it" bad_env
  safe_git -c advice.detachedHead=false checkout -q "$tag" || die "could not switch this folder to the release files (do you have local changes? run: git status)" checkout_failed
  if ! set_env EBP_IMAGE "$ref"; then
    if [ -n "$prev_ref" ]; then safe_git -c advice.detachedHead=false checkout -q "$prev_ref" || true; fi
    die "could not update .env (is the disk full?)" bad_env
  fi
  export EBP_IMAGE="$ref"
  if [ -n "$prepare_only" ]; then
    if ! docker compose pull ebp; then
      if [ -n "$previous" ]; then set_env EBP_IMAGE "$previous" || true; else unset_env EBP_IMAGE || true; fi
      if [ -n "$prev_ref" ]; then safe_git -c advice.detachedHead=false checkout -q "$prev_ref" || true; fi
      say "Could not download the signed server image. The previous files and image setting were put back." >&2
      exit 1
    fi
    record_installed_version "$version"
    say
    say "Prepared signed release $version ($digest). Start the server with ./scripts/start.sh (or ./scripts/start.sh --https)."
    return
  fi
  if ! EBP_REQUIRE_PREBUILT=1 ./scripts/start.sh; then
    if [ -n "$previous" ]; then set_env EBP_IMAGE "$previous" || true; else unset_env EBP_IMAGE || true; fi
    if [ -n "$prev_ref" ]; then safe_git -c advice.detachedHead=false checkout -q "$prev_ref" || true; fi
    say "The update did not finish. The previous files and image setting were put back." >&2
    say "Your data was not touched. Run ./scripts/start.sh to start the version you had." >&2
    status failed start_failed
    exit 1
  fi
  record_installed_version "$version"
  status "done" ok
  say
  say "Updated to $version. Check that the admin Home page says the wallet is connected."
  say "To go back to your previous server image if something looks wrong: restore your backup first (docs/UPGRADING.md), then ask for help."
  if [ -z "$STATUS_FILE" ] && [ ! -f /etc/systemd/system/ebp-update-helper.path ] && [ -x ./scripts/install-update-helper.sh ]; then
    say
    say "Tip: to update from the admin page's Home tab next time instead of here, run once:"
    say "  ./scripts/install-update-helper.sh"
  fi
}

# Build from the source files of a release: slower, but nothing is downloaded
# except the source and the build's own packages.
from_source_update() {
  local version="$1" tag="$2" now="$3" check_only="$4" assume_yes="$5"
  safe_git fetch -q --tags origin 2>/dev/null || die "could not fetch the release files from GitHub"
  safe_git rev-parse -q --verify "refs/tags/${tag}^{commit}" >/dev/null || die "the release files for $tag are not on GitHub (no such tag)"
  say "Build $version from source, on this server."
  say "  running now : ${now:-unknown}"
  say "  source      : $tag ($(safe_git rev-parse --short "refs/tags/${tag}^{commit}"))"
  say "This takes several minutes (10 or more on a small server). No signed image is used."
  if [ -n "$check_only" ]; then say "Check only: nothing was changed."; exit 0; fi
  if [ -z "$assume_yes" ]; then
    [ -t 0 ] || die "this needs a person to type yes (or add --yes)" needs_person
    printf 'Type yes to build and update now: '
    local answer=""
    read -r answer
    [ "$answer" = "yes" ] || die "you did not type yes" not_confirmed
  fi
  local prev_ref previous
  prev_ref="$(current_git_ref)"
  previous="$(get_env EBP_IMAGE)"
  [ ! -L .env ] || die ".env is a symlink; refusing to modify it" bad_env
  safe_git -c advice.detachedHead=false checkout -q "$tag" || die "could not switch this folder to the release files (do you have local changes? run: git status)" checkout_failed
  if ! unset_env EBP_IMAGE; then
    if [ -n "$prev_ref" ]; then safe_git -c advice.detachedHead=false checkout -q "$prev_ref" || true; fi
    die "could not update .env (is the disk full?)" bad_env
  fi
  unset EBP_IMAGE
  if ! ./scripts/start.sh; then
    if [ -n "$previous" ]; then set_env EBP_IMAGE "$previous" || true; else unset_env EBP_IMAGE || true; fi
    if [ -n "$prev_ref" ]; then safe_git -c advice.detachedHead=false checkout -q "$prev_ref" || true; fi
    say "The build/update did not finish. The previous files and image setting were put back." >&2
    say "Your data was not touched. Run ./scripts/start.sh to start the version you had." >&2
    exit 1
  fi
  record_installed_version "$version"
  say "Updated to $version (built here)."
}

main "$@"
exit 0
