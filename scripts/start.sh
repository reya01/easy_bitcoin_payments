#!/usr/bin/env bash
# Start (or restart) the Easy Bitcoin Payments stack and print the one-time
# SETUP CODE in this script's own final message, so a beginner never has to
# dig through logs. Run it from the folder that holds docker-compose.yml:
#
#   ./scripts/start.sh
#
# Automatic https (a padlock address customers can use), one word:
#
#   ./scripts/start.sh --https                 # free address made from your server's IP
#   ./scripts/start.sh --domain pay.myshop.com # your own domain name
#
# With --domain, the free sslip.io address keeps working next to your domain as
# a backup (docs/OWN_DOMAIN.md), so a DNS mistake never locks you out.
#
# Your server must be reachable from the internet on ports 80 and 443.
# The choice is remembered (in a file called .env), so later runs of plain
# ./scripts/start.sh keep https on.
#
# Any other arguments are passed to `docker compose up -d`.
#
# To move to a new release, use ./scripts/update.sh (it checks the release's
# signature first; see docs/UPGRADING.md). This script never updates by itself.
set -euo pipefail

_script_dir="$(cd -P "$(dirname "$0")" && pwd -P)"
_base_dir="$(cd -P "$_script_dir/.." && pwd -P)"
_host_lib_dir="$_script_dir/lib"
_host_lib="$_host_lib_dir/host-common.sh"
if [ "$(id -u)" = 0 ]; then
  _ebp_uid="${EBP_CONTAINER_UID:-10001}"
  _base_uid=""
  for _p in "$_base_dir" "$_script_dir" "$_host_lib_dir" "$_host_lib"; do
    [ ! -L "$_p" ] || { echo "start: refusing symlink $_p" >&2; exit 1; }
    if [ "$_p" = "$_host_lib" ]; then
      [ -f "$_p" ] || { echo "start: $_p is not a regular file" >&2; exit 1; }
    else
      [ -d "$_p" ] || { echo "start: $_p is not a directory" >&2; exit 1; }
    fi
    _uid="$(stat -c %u "$_p" 2>/dev/null || echo "$_ebp_uid")"
    [ "$_uid" != "$_ebp_uid" ] || { echo "start: refusing container-owned $_p" >&2; exit 1; }
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] && [ "$_uid" != 0 ]; then
      echo "start: refusing non-root-owned $_p (uid $_uid); run 'sudo chown -R root:root $_base_dir'" >&2; exit 1
    fi
    if [ -z "$_base_uid" ]; then
      _base_uid="$_uid"
    elif [ "$_uid" != "$_base_uid" ] && [ "$_uid" != 0 ]; then
      echo "start: refusing mixed-owner $_p" >&2; exit 1
    fi
    _mode="$(stat -c %a "$_p" 2>/dev/null || echo 777)"
    if [ "${EBP_ALLOW_NONROOT_OWNER:-0}" != 1 ] || [ "$_uid" = 0 ]; then
      (( (8#$_mode & 8#022) == 0 )) || { echo "start: $_p must not be group/world-writable" >&2; exit 1; }
    else
      (( (8#$_mode & 8#002) == 0 )) || { echo "start: $_p must not be world-writable" >&2; exit 1; }
    fi
  done
  unset _ebp_uid _base_uid _p _uid _mode
fi
# shellcheck source=scripts/lib/host-common.sh
source "$_host_lib"
cd "$(dirname "$0")/.."
unset _script_dir _base_dir _host_lib_dir _host_lib
verify_root_dir "start" "$PWD" --require-root || exit 1

# Test hook only: extra curl flags for the https wait (CI uses -k because a
# local test certificate is not publicly trusted). Empty for everyone else.
read -r -a curl_extra <<< "${EBP_CURL_OPTS:-}"

want_https=""
domain=""
passthru=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --https) want_https=1 ;;
    --domain)
      shift
      domain="${1:-}"
      if [ -z "$domain" ]; then
        echo "error: --domain needs a name, e.g. --domain pay.myshop.com" >&2
        exit 1
      fi
      # Only a plain single-line host name: it ends up in .env and Caddy's config.
      # (localhost is allowed for tests on your own computer.)
      if [ "$domain" != localhost ] && {
        [[ "$domain" == *$'\n'* || "$domain" == *$'\r'* ]] \
          || [ "${#domain}" -gt 253 ] \
          || [[ ! "$domain" =~ ^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]{0,61}[a-z0-9]$ ]]
      }; then
        echo "error: '$domain' is not a domain name like pay.myshop.com (small letters, digits, dots and dashes)" >&2
        exit 1
      fi
      want_https=1
      ;;
    *) passthru+=("$1") ;;
  esac
  shift
done

if [ -n "$want_https" ]; then
  ip="$(curl -fsS -m 10 https://api.ipify.org 2>/dev/null || curl -fsS -m 10 https://ifconfig.me 2>/dev/null || true)"
  sslip=""
  if [[ "$ip" != *$'\n'* && "$ip" != *$'\r'* && "$ip" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    # sslip.io turns 203-0-113-7.sslip.io into 203.0.113.7: a free name with
    # a real certificate, no domain purchase and no DNS settings needed.
    sslip="$(printf '%s' "$ip" | tr . -).sslip.io"
  fi
  if [ -z "$domain" ]; then
    if [ -z "$sslip" ]; then
      echo "Could not work out this server's public address." >&2
      echo "Use your own domain instead:  ./scripts/start.sh --domain pay.myshop.com" >&2
      exit 1
    fi
    domain="$sslip"
  fi
  # Your own domain: keep the free sslip.io address working next to it, as a backup.
  names="$domain" aliases=""
  if [ -n "$sslip" ] && [ "$sslip" != "$domain" ] && [ "$domain" != localhost ]; then
    names="$domain, $sslip"
    aliases="https://$sslip"
  fi
  set_env EBP_DOMAIN "$domain"
  set_env EBP_SITE_NAMES "$names"
  set_env EBP_PUBLIC_BASE_URL "https://$domain"
  set_env EBP_PUBLIC_ALIASES "$aliases"
  set_env EBP_TRUST_PROXY_HEADERS true
  set_env COMPOSE_PROFILES https
  export EBP_DOMAIN="$domain" EBP_SITE_NAMES="$names" EBP_PUBLIC_BASE_URL="https://$domain" \
    EBP_PUBLIC_ALIASES="$aliases" EBP_TRUST_PROXY_HEADERS=true COMPOSE_PROFILES=https
  echo "==> https is ON for https://$domain"
  if [ -n "$aliases" ]; then
    echo "    backup address (keeps working): https://$sslip"
  fi
  echo "    (your server must accept visitors on ports 80 and 443)"
fi

# Signed prebuilt image. ./scripts/update.sh checks a release's signature and
# then stores its exact address (ghcr.io/...@sha256:...) as EBP_IMAGE in .env;
# docker compose reads .env too, so we look there as well as in the shell.
# With an image chosen we ONLY download it: never a quiet switch to a build on
# this server, because a failed download should be seen, not hidden.
if [ -z "${EBP_IMAGE:-}" ] && [ -f .env ]; then
  EBP_IMAGE="$(grep '^EBP_IMAGE=' .env | tail -n 1 | cut -d= -f2- || true)"
  export EBP_IMAGE
fi
build_from_source=1
if [ -n "${EBP_IMAGE:-}" ]; then
  if docker compose pull ebp; then
    build_from_source=0
  else
    echo >&2
    echo "Could not download the signed server image:" >&2
    echo "  $EBP_IMAGE" >&2
    echo "Check the server's internet connection and run this again. Nothing was changed." >&2
    echo "To build it yourself from the source files instead (slower):" >&2
    echo "  ./scripts/update.sh --from-source VERSION" >&2
    exit 1
  fi
elif [ "${EBP_REQUIRE_PREBUILT:-}" = 1 ]; then
  echo "No signed image is set, and a signed image was required. Nothing was changed." >&2
  exit 1
fi

# Building from source: always build first. `docker compose up -d` alone reuses an
# image that already exists, so after `git pull` an update would silently keep
# running the OLD program. The build is cached, so it is quick when nothing changed.
if [ "$build_from_source" = 1 ]; then
  echo "==> building the server from the files in this folder (the first time, or after an update, this can take several minutes)"
  docker compose build ebp
fi

docker compose up -d ${passthru[@]+"${passthru[@]}"}

# Keep browser-driven helpers (update + own-domain address switching) up to date
# automatically on systemd servers that use them, so updating from Home unlocks
# new browser helpers with zero Console/CLI steps.
if [ "$(id -u)" = 0 ] && command -v systemctl >/dev/null 2>&1 \
  && [ -f "${EBP_SYSTEMD_DIR:-/etc/systemd/system}/ebp-update-helper.path" ] \
  && [ -x ./scripts/install-update-helper.sh ]; then
  ./scripts/install-update-helper.sh --refresh >/dev/null 2>&1 || true
fi

echo "==> waiting for the server to start (up to 2 minutes)"
healthy=""
code=""
for _ in $(seq 1 60); do
  if docker compose exec -T ebp curl -fsS -m 3 http://127.0.0.1:8080/api/v1/health >/dev/null 2>&1; then
    healthy=1
    break
  fi
  sleep 2
done
if [ -z "$healthy" ]; then
  echo >&2
  echo "The payment server did not become healthy within 2 minutes." >&2
  echo "Check what went wrong with:  docker compose logs ebp" >&2
  exit 1
fi
for _ in 1 2 3 4 5 6; do
  logs="$(docker compose logs --no-color ebp 2>/dev/null || true)"
  code="$(printf '%s\n' "$logs" | grep -o 'SETUP CODE: *[A-Z0-9-]*' | tail -n 1 | sed 's/SETUP CODE: *//' || true)"
  [ -n "$code" ] && break
  if [[ "$logs" == *"Easy Bitcoin Payments listening"* && "$logs" != *"one-time setup code"* ]]; then
    break
  fi
  sleep 1
done

base="${EBP_PUBLIC_BASE_URL:-http://localhost:8080}"
if [ "${COMPOSE_PROFILES:-}" = "https" ] || grep -q '^COMPOSE_PROFILES=https' .env 2>/dev/null; then
  if [ -f .env ]; then
    env_base="$(grep '^EBP_PUBLIC_BASE_URL=' .env | tail -n 1 | cut -d= -f2- || true)"
    [ -n "$env_base" ] && base="$env_base"
  fi
  echo "==> waiting for the https padlock (the first time can take a minute)"
  https_ok=""
  for _ in $(seq 1 45); do
    if curl -fsS ${curl_extra[@]+"${curl_extra[@]}"} -m 5 -o /dev/null "$base/api/v1/health" 2>/dev/null; then
      https_ok=1
      break
    fi
    sleep 4
  done
  if [ -z "$https_ok" ]; then
    echo
    echo "  The padlock address is not answering yet. Usual causes:"
    echo "  - ports 80 and 443 are closed in your hosting provider's firewall"
    echo "  - (own domain only) the domain does not point at this server yet"
    echo "  Fix that, then run this script again. Nothing is lost."
  fi
fi
echo
echo "=================================================="
if [ -n "$code" ]; then
  echo "  The server is running."
  echo
  echo "  1. Open this page in your browser:"
  echo "       ${base}/setup"
  echo
  echo "  2. When it asks for your SETUP CODE, type:"
  echo
  echo "       ${code}"
  echo
  echo "  (Capitals, dashes and spaces do not matter. The code"
  echo "   changes if the server restarts before setup is done."
  echo "   Run this script again to see the new one.)"
else
  echo "  No setup code yet."
  echo "  - If this is the FIRST start, the server may still be starting."
  echo "    Wait a minute and run this script again."
  echo "  - If you already finished setup, there is no code any more:"
  echo "    sign in at ${base}/admin with your admin password."
  echo "  - Still stuck?  docker compose logs ebp"
fi
echo "=================================================="
