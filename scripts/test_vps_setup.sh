#!/usr/bin/env bash
# Tests scripts/vps-setup.sh without touching the system: a fake start command
# prints the same box start.sh prints, and the files are written to a temp dir.
set -euo pipefail
cd "$(dirname "$0")/.."
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/ebp"

cat > "$T/fake-start.sh" <<'FAKE'
#!/usr/bin/env bash
echo "==> https is ON"
echo
echo "=================================================="
echo "  The server is running."
echo
echo "  1. Open this page in your browser:"
echo "       https://203-0-113-7.sslip.io/setup"
echo
echo "  2. When it asks for your SETUP CODE, type:"
echo
echo "       ABCD-1234"
echo "=================================================="
FAKE
chmod +x "$T/fake-start.sh"

run() {
  EBP_SKIP_SYSTEM=1 EBP_DIR="$T/ebp" EBP_START_CMD="$T/fake-start.sh" \
    EBP_INFO_FILE="$T/info.txt" EBP_ISSUE_FILE="$T/issue" EBP_MOTD_FILE="$T/motd" EBP_LOG_FILE="$T/log.txt" \
    ./scripts/vps-setup.sh >/dev/null
}
fail() { echo "FAIL  $1"; exit 1; }

run
grep -q "https://203-0-113-7.sslip.io/setup" "$T/info.txt" || fail "info file has the setup address"
grep -q "ABCD-1234" "$T/info.txt" || fail "info file has the setup code"
grep -q "ABCD-1234" "$T/issue" || fail "console login screen shows the setup code"
grep -q "ABCD-1234" "$T/motd" || fail "message after login shows the setup code"
grep -q "=====" "$T/info.txt" && fail "the box rules are not copied"
echo "PASS  setup address and code are copied to the info file and the login screen"

run
[ "$(grep -c "ABCD-1234" "$T/issue")" = 1 ] || fail "running twice must not duplicate the login screen text"
echo "PASS  safe to run twice"

cat > "$T/fake-start.sh" <<'FAKE'
#!/usr/bin/env bash
echo "docker exploded"; exit 1
FAKE
run
grep -q "ebp-info" "$T/info.txt" || fail "a failed start still leaves a helpful message"
echo "PASS  a failed start leaves a helpful message"

# Which start command is chosen: first run asks for https, later runs keep the saved address.
mkdir -p "$T/ebp2/scripts"
cat > "$T/ebp2/scripts/start.sh" <<'FAKE'
#!/usr/bin/env bash
echo "$*" > "$(dirname "$0")/../args.txt"
echo "=================================================="
echo "  ok"
echo "=================================================="
FAKE
chmod +x "$T/ebp2/scripts/start.sh"
run2() {
  EBP_SKIP_SYSTEM=1 EBP_DIR="$T/ebp2" EBP_INFO_FILE="$T/info2.txt" EBP_ISSUE_FILE="$T/issue2" \
    EBP_MOTD_FILE="$T/motd2" EBP_LOG_FILE="$T/log2.txt" ./scripts/vps-setup.sh >/dev/null
}
run2
[ "$(cat "$T/ebp2/args.txt")" = "--https" ] || fail "first run asks for https"
echo "PASS  first run asks for https"
echo "EBP_DOMAIN=pay.myshop.com" > "$T/ebp2/.env"
run2
[ -z "$(cat "$T/ebp2/args.txt")" ] || fail "a saved domain must not be replaced by --https"
echo "PASS  a saved domain is kept on later runs"

# Prebuilt signed release on fresh x86_64 installs (mocked curl + update.sh).
mkdir -p "$T/ebp3/scripts" "$T/bin3"
cat > "$T/bin3/curl" <<'FAKE'
#!/usr/bin/env bash
case "$*" in
  *releases/latest*) echo "https://github.com/reya01/easy_bitcoin_payments/releases"; exit 0 ;;
  *releases.atom*) echo '<link href="/reya01/easy_bitcoin_payments/releases/tag/v0.3.9-rc1"/>'; exit 0 ;;
esac
exit 1
FAKE
cat > "$T/ebp3/scripts/update.sh" <<'FAKE'
#!/usr/bin/env bash
echo "$*" > "$(dirname "$0")/../update.args"
[ "${FAKE_UPDATE_FAIL:-}" = 1 ] && { echo "signature check FAILED"; exit 1; }
echo "EBP_IMAGE=ghcr.io/reya01/easy_bitcoin_payments@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" > "$(dirname "$0")/../.env"
exit 0
FAKE
cat > "$T/ebp3/scripts/start.sh" <<'FAKE'
#!/usr/bin/env bash
echo "$*" > "$(dirname "$0")/../start.args"
echo "=================================================="
echo "  https://203-0-113-7.sslip.io/setup  ABCD-5678"
echo "=================================================="
FAKE
chmod +x "$T/bin3/curl" "$T/ebp3/scripts/update.sh" "$T/ebp3/scripts/start.sh"

run3() {
  PATH="$T/bin3:$PATH" EBP_SKIP_SYSTEM=1 EBP_DIR="$T/ebp3" EBP_ARCH="${FAKE_ARCH:-x86_64}" \
    EBP_INFO_FILE="$T/info3.txt" EBP_ISSUE_FILE="$T/issue3" EBP_MOTD_FILE="$T/motd3" \
    EBP_LOG_FILE="$T/log3.txt" ./scripts/vps-setup.sh >/dev/null 2>&1
}

# 1) Fresh x86_64 install resolves v0.3.9-rc1 from releases.atom, prepares signed image, then starts --https.
run3
[ "$(cat "$T/ebp3/update.args")" = "--prepare-only --allow-unknown-running-version --yes 0.3.9-rc1" ] \
  || fail "fresh x86_64 install did not prepare signed release: $(cat "$T/ebp3/update.args" 2>/dev/null || true)"
[ "$(cat "$T/ebp3/start.args")" = "--https" ] || fail "start.sh did not run with --https after prepare"
grep -q "ABCD-5678" "$T/info3.txt" || fail "info file missing setup code after prebuilt start"
echo "PASS  fresh x86_64 install prepares latest signed release before start.sh --https"

# 2) Re-running once EBP_IMAGE is in .env does NOT call update.sh again.
rm -f "$T/ebp3/update.args" "$T/ebp3/start.args"
run3
[ ! -f "$T/ebp3/update.args" ] || fail "re-run called update.sh even though EBP_IMAGE was already set"
echo "PASS  re-running with saved EBP_IMAGE skips update.sh"

# 3) Failed verification/download must NOT fall back to a source build via start.sh,
#    and must NOT nudge the user to bypass a signature failure on the login banner.
rm -f "$T/ebp3/.env" "$T/ebp3/update.args" "$T/ebp3/start.args"
FAKE_UPDATE_FAIL=1 run3
[ -f "$T/ebp3/update.args" ] || fail "update.sh was not called"
[ ! -f "$T/ebp3/start.args" ] || fail "failed signed image verification fell back to start.sh!"
grep -q "could not be verified or downloaded" "$T/info3.txt" || fail "failure info missing helpful message"
grep -q "do not bypass a signature failure" "$T/info3.txt" || fail "failure info missing signature warning"
! grep -q "EBP_BUILD_FROM_SOURCE" "$T/info3.txt" || fail "failure banner must not suggest bypassing signature check"
echo "PASS  failed signed release check stops cleanly without suggesting bypass"

# 4) Non-x86_64 (arm64) skips prebuilt image cleanly and builds from source.
rm -f "$T/ebp3/.env" "$T/ebp3/update.args" "$T/ebp3/start.args"
FAKE_ARCH=aarch64 run3
[ ! -f "$T/ebp3/update.args" ] || fail "arm64 tried to pull x86_64 signed image"
[ "$(cat "$T/ebp3/start.args")" = "--https" ] || fail "arm64 did not fall back to start.sh --https"
echo "PASS  arm64 skips x86_64 prebuilt image and falls back cleanly"

# 5) EBP_BUILD_FROM_SOURCE=1 skips prebuilt image explicitly.
rm -f "$T/ebp3/.env" "$T/ebp3/update.args" "$T/ebp3/start.args"
EBP_BUILD_FROM_SOURCE=1 run3
[ ! -f "$T/ebp3/update.args" ] || fail "EBP_BUILD_FROM_SOURCE=1 still called update.sh"
[ "$(cat "$T/ebp3/start.args")" = "--https" ] || fail "EBP_BUILD_FROM_SOURCE=1 did not run start.sh --https"
echo "PASS  EBP_BUILD_FROM_SOURCE=1 opts out cleanly"

# 6) Existing stopped ebp container (even with no .env) skips prebuilt image so
#    an existing localhost/reverse-proxy server never has its version switched.
rm -f "$T/ebp3/.env" "$T/ebp3/update.args" "$T/ebp3/start.args"
cat > "$T/bin3/docker" <<'FAKE'
#!/usr/bin/env bash
case "$*" in
  *"compose ps -a -q ebp"*) echo "deadbeef"; exit 0 ;;
esac
exit 0
FAKE
chmod +x "$T/bin3/docker"
run3
[ ! -f "$T/ebp3/update.args" ] || fail "existing ebp container should skip update.sh"
[ "$(cat "$T/ebp3/start.args")" = "--https" ] || fail "existing container run did not call start.sh"
rm -f "$T/bin3/docker"
echo "PASS  existing ebp container skips prebuilt prepare"

# 7) Cloning a specific release tag honors that exact tag instead of jumping to latest.
mkdir -p "$T/ebp4/scripts"
cp "$T/ebp3/scripts/update.sh" "$T/ebp3/scripts/start.sh" "$T/ebp4/scripts/"
(
  cd "$T/ebp4"
  git init -q
  git config user.email t@example.com
  git config user.name t
  git add -A
  git commit -q -m "pin"
  git tag v0.3.8-rc1
)
PATH="$T/bin3:$PATH" EBP_SKIP_SYSTEM=1 EBP_DIR="$T/ebp4" EBP_ARCH=x86_64 \
  EBP_INFO_FILE="$T/info4.txt" EBP_ISSUE_FILE="$T/issue4" EBP_MOTD_FILE="$T/motd4" \
  EBP_LOG_FILE="$T/log4.txt" ./scripts/vps-setup.sh >/dev/null 2>&1
[ "$(cat "$T/ebp4/update.args")" = "--prepare-only --allow-unknown-running-version --yes 0.3.8-rc1" ] \
  || fail "pinned git tag was overridden: $(cat "$T/ebp4/update.args" 2>/dev/null || true)"
echo "PASS  pinned release tag at HEAD is honored instead of jumping to latest"
