"""Shared by the mocked-browser tests (checkout, admin, setup).

The pages load their script and stylesheet as files (no inline code), and the
server sends a strict Content-Security-Policy. The mocked tests serve those
files from the repository and send the server's real policy, read straight from
src/routes/mod.rs so the two can never drift apart. Anything the policy blocks
shows up as a console message in the browser; watch_csp turns that into a test
failure.
"""
import os
import re
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))

_src = open(os.path.join(ROOT, "src", "routes", "mod.rs"), encoding="utf-8").read()
_m = re.search(r'"content-security-policy",\s*"((?:[^"\\]|\\.)*)"', _src, re.S)
if not _m:
    raise SystemExit("could not find the Content-Security-Policy in src/routes/mod.rs")
# A Rust string continues past a backslash-newline, dropping the leading spaces.
CSP = re.sub(r"\\\n\s*", "", _m.group(1))
if "unsafe-inline" in CSP or "script-src 'self';" not in CSP:
    raise SystemExit("unexpected Content-Security-Policy: " + CSP)

HEADERS = {"Content-Security-Policy": CSP}
# The cross-origin headers the server also sends, read from the same place, so every
# mocked-browser test runs its pages under them and a change to them is tested everywhere.
for _name in ("cross-origin-opener-policy", "cross-origin-resource-policy"):
    _h = re.search(r'"%s",\s*"([^"]+)"' % _name, _src)
    if not _h or _h.group(1) != "same-origin":
        raise SystemExit("could not find %s: same-origin in src/routes/mod.rs" % _name)
    HEADERS[_name] = _h.group(1)
_TYPES = {".js": "application/javascript", ".css": "text/css"}
_ASSET_CACHE = {}


def serve_asset(route, path):
    """Serve /assets/<name>.js or .css from the repository. True if handled."""
    path = path.split("?")[0]
    if not path.startswith("/assets/") or path.count("/") != 2:
        return False
    name = path[len("/assets/"):]
    ext = os.path.splitext(name)[1]
    if ext not in _TYPES:
        return False
    body = _ASSET_CACHE.get(name)
    if body is None:
        fn = os.path.join(ROOT, "assets", name)
        if not os.path.isfile(fn):
            return False
        with open(fn, encoding="utf-8") as fh:
            body = fh.read()
        _ASSET_CACHE[name] = body
    route.fulfill(status=200, content_type=_TYPES[ext], body=body)
    return True


def watch_csp(page, errors):
    """Record anything the Content-Security-Policy blocks as an error."""
    def on_console(msg):
        if "Content Security Policy" in msg.text:
            errors.append("blocked by the Content-Security-Policy: " + msg.text[:200])
    page.on("console", on_console)


def parse_shard(argv=None):
    """Parse optional --shard K/N (1-indexed). Returns (1, 1) when omitted."""
    args = sys.argv[1:] if argv is None else list(argv)
    if not args:
        return 1, 1
    if len(args) == 2 and args[0] == "--shard":
        parts = args[1].split("/")
        if len(parts) == 2 and parts[0].isdigit() and parts[1].isdigit():
            k, n = int(parts[0]), int(parts[1])
            if 1 <= k <= n:
                return k, n
    raise SystemExit("usage: script.py [--shard K/N] (1 <= K <= N)")

