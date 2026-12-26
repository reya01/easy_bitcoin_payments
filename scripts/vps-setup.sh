#!/usr/bin/env bash
# One-shot setup for a fresh Ubuntu server, run by cloud-init (see
# docs/START_HERE.md and deploy/cloud-init.yaml). It:
#   1. adds a little swap so small servers stay comfortable under load
#   2. starts Docker
#   3. on a fresh x86-64 install, verifies and downloads the latest signed
#      release image with cosign (2 to 5 minutes instead of a 15-30 minute
#      source build; set EBP_BUILD_FROM_SOURCE=1 to compile from source instead)
#   4. runs ./scripts/start.sh --https (free padlock address)
#   5. copies the "open this page / type this code" box into
#      /root/EBP-START-HERE.txt AND the console login screen (/etc/issue)
#      and the after-login message (/etc/motd),
#      so a beginner sees it in the provider's web console without a terminal.
#
# Safe to run again: it only adds swap once, never changes an existing install's
# version or domain, and refreshes the box.
#
# Why everything lives inside functions: preparing a signed release checks out
# that release's git tag part-way through, and bash reads a script as it runs,
# so the whole file must be parsed into memory before anything changes.
set -euo pipefail

REPO="reya01/easy_bitcoin_payments"
VERSION_RE='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$'

resolve_release_version() {
  local tag="" url="" feed="" json=""
  if [ -n "${EBP_RELEASE_VERSION:-}" ]; then
    tag="${EBP_RELEASE_VERSION#v}"
    if printf '%s' "$tag" | grep -Eq "$VERSION_RE"; then
      printf '%s\n' "$tag"
      return 0
    fi
    echo "error: EBP_RELEASE_VERSION='$EBP_RELEASE_VERSION' does not look like a version" >&2
    return 1
  fi

  # If the user explicitly cloned a specific release tag (for example
  # `git clone --branch v0.3.9-rc1 ...` in cloud-init.yaml), honor that exact
  # tag instead of jumping to a newer release.
  if command -v git >/dev/null 2>&1; then
    tag="$(git -c safe.directory="$PWD" describe --tags --exact-match HEAD 2>/dev/null || true)"
    tag="${tag#v}"
    if [ -n "$tag" ] && printf '%s' "$tag" | grep -Eq "$VERSION_RE"; then
      printf '%s\n' "$tag"
      return 0
    fi
    tag=""
  fi

  local -a curl_cmd=(curl -fsSL --retry 3 --retry-delay 2 --connect-timeout 10 --max-time 30 --max-filesize 524288)
  url="$("${curl_cmd[@]}" -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest" 2>/dev/null || true)"
  tag="${url##*/tag/}"
  case "$tag" in
    v[0-9]*) ;;
    *)
      # While every release is a pre-release, GitHub's /releases/latest has no
      # target; fall back to the public Atom feed (no API rate limit), then API.
      feed="$("${curl_cmd[@]}" "https://github.com/${REPO}/releases.atom" 2>/dev/null || true)"
      tag="$(printf '%s' "$feed" | grep -o "/${REPO}/releases/tag/v[^\"<]*" | head -n 1 | sed 's|.*/tag/||' || true)"
      case "$tag" in
        v[0-9]*) ;;
        *)
          json="$("${curl_cmd[@]}" "https://api.github.com/repos/${REPO}/releases?per_page=1" 2>/dev/null || true)"
          tag="$(printf '%s' "$json" | grep -o '"tag_name": *"[^"]*"' | head -n 1 | sed 's/.*"\(v[^"]*\)"$/\1/' || true)"
          ;;
      esac
      ;;
  esac
  tag="${tag#v}"
  if printf '%s' "$tag" | grep -Eq "$VERSION_RE"; then
    printf '%s\n' "$tag"
    return 0
  fi
  return 1
}

prepare_prebuilt_image() {
  local log_file="$1"
  local start_cmd="$2"

  # Skip if building from source was requested, a custom start command was given
  # (e.g. CI testing the current checkout), an image is already configured, or
  # this server already exists (re-running ebp-info must not switch versions).
  if [ -n "${EBP_BUILD_FROM_SOURCE:-}" ] || [ -n "$start_cmd" ] || [ -n "${EBP_IMAGE:-}" ]; then
    return 0
  fi
  if grep -q '^EBP_IMAGE=' .env 2>/dev/null || grep -q '^EBP_DOMAIN=' .env 2>/dev/null; then
    return 0
  fi
  if command -v docker >/dev/null 2>&1 \
    && docker compose ps -a -q ebp 2>/dev/null | grep -q .; then
    return 0
  fi
  if [ ! -x ./scripts/update.sh ]; then
    return 0
  fi

  local arch
  arch="${EBP_ARCH:-$(uname -m)}"
  case "$arch" in
    x86_64|amd64) ;;
    *)
      echo "==> signed prebuilt images are x86_64-only for now (this server is $arch); building from source" | tee "$log_file"
      return 0
      ;;
  esac

  local ver=""
  if ! ver="$(resolve_release_version)"; then
    {
      echo "Could not look up the latest signed release from GitHub."
      echo "Check internet access, then run:  ebp-info"
    } | tee "$log_file" >&2
    return 1
  fi

  echo "==> installing signed release v$ver (fast prebuilt image, checked with cosign)" | tee "$log_file"
  if ! ./scripts/update.sh --prepare-only --allow-unknown-running-version --yes "$ver" 2>&1 | tee -a "$log_file"; then
    {
      echo
      echo "Could not verify or download signed release v$ver (not falling back to a source build)."
      echo "Check /var/log/ebp-vps-setup.log for why it stopped. If it was a temporary network error, run:  ebp-info"
    } | tee -a "$log_file" >&2
    return 1
  fi
  return 0
}

main() {
  local ebp_dir="${EBP_DIR:-/opt/ebp}"
  local start_cmd="${EBP_START_CMD:-}"
  local info_file="${EBP_INFO_FILE:-/root/EBP-START-HERE.txt}"
  local issue_file="${EBP_ISSUE_FILE:-/etc/issue}"
  local motd_file="${EBP_MOTD_FILE:-/etc/motd}"
  local log_file="${EBP_LOG_FILE:-/var/log/ebp-start.log}"
  local swap_file="${EBP_SWAP_FILE:-/swapfile}"
  local skip_system="${EBP_SKIP_SYSTEM:-}"

  if [ -z "$skip_system" ]; then
    if ! swapon --show | grep -q .; then
      fallocate -l 2G "$swap_file" 2>/dev/null || dd if=/dev/zero of="$swap_file" bs=1M count=2048 status=none
      chmod 600 "$swap_file"
      mkswap "$swap_file" >/dev/null
      swapon "$swap_file"
      grep -q "$swap_file" /etc/fstab || echo "$swap_file none swap sw 0 0" >> /etc/fstab
    fi
    systemctl enable --now docker
  fi

  cd "$ebp_dir"

  local prepared_ok=1
  if ! prepare_prebuilt_image "$log_file" "$start_cmd"; then
    prepared_ok=0
  fi

  # The update helper, so the owner can update from the admin page's Home tab
  # (they still decide twice and see the signature first). Installed after the
  # signed release checkout/pull so the systemd units and extracted host helper
  # match the installed release. Harmless to repeat.
  if [ -z "$skip_system" ] && [ "$prepared_ok" = 1 ]; then
    if [ -x "$ebp_dir/scripts/install-update-helper.sh" ]; then
      "$ebp_dir/scripts/install-update-helper.sh" >/dev/null 2>&1 || true
    fi
  fi

  local box=""
  if [ "$prepared_ok" = 1 ]; then
    if [ -z "$start_cmd" ]; then
      if grep -q '^EBP_DOMAIN=' .env 2>/dev/null; then
        # A web address is already saved (your own domain, or the free one made
        # on the first run): keep it. Running with --https again could replace a
        # custom domain with the free name.
        start_cmd="./scripts/start.sh"
      else
        start_cmd="./scripts/start.sh --https"
      fi
    fi
    # Overwrite $log_file (not append) so awk below reads only start.sh's
    # SETUP CODE box and never update.sh's verification summary box.
    # shellcheck disable=SC2086 # start_cmd is a command line on purpose
    $start_cmd 2>&1 | tee "$log_file" || true

    # The box printed by start.sh sits between two lines of '='.
    box="$(awk '/^=+$/ {n++; next} n==1 {print}' "$log_file" | sed 's/^  //')"
    if [ -z "$box" ]; then
      box="The server is still starting. Wait two minutes, then run:  ebp-info"
    fi
  else
    box="The signed server image could not be verified or downloaded.
Check /var/log/ebp-vps-setup.log for the reason (do not bypass a signature failure).
If it was a temporary network error, run:  ebp-info"
  fi

  {
    echo "Easy Bitcoin Payments"
    echo "---------------------"
    echo "$box"
    echo
    echo "Lost this screen? Run:  ebp-info"
  } > "$info_file"
  chmod 600 "$info_file"

  # Show it on the provider's web console login screen too.
  if [ -w "$issue_file" ] || [ ! -e "$issue_file" ]; then
    {
      echo
      cat "$info_file"
      echo
    } > "$issue_file"
  fi

  # And the message shown right after logging in (the browser Console and SSH).
  if [ -w "$motd_file" ] || [ ! -e "$motd_file" ]; then
    {
      echo
      cat "$info_file"
      echo
    } > "$motd_file"
  fi

  # `ebp-info` re-runs vps-setup.sh (harmless) so the setup code is always current.
  if [ -z "$skip_system" ]; then
    cat > /usr/local/bin/ebp-info <<INNER
#!/usr/bin/env bash
EBP_DIR="$ebp_dir" exec "$ebp_dir/scripts/vps-setup.sh"
INNER
    chmod 755 /usr/local/bin/ebp-info
  fi
  cat "$info_file"
}

main "$@"
