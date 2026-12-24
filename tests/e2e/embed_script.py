#!/usr/bin/env python3
"""Cross-origin browser test for the optional self-hosted `/assets/embed.js` script.

Runs two real local HTTP servers on distinct loopback origins (a merchant website
and an EBP server carrying the real headers from `src/routes/mod.rs` plus the
narrow `Cross-Origin-Resource-Policy: cross-origin` override on `/assets/embed.js`):

  * Another website CAN load `/assets/embed.js`, while `/assets/checkout.js` stays blocked.
  * Existing plain `<a data-ebp-pay="coffee">` links stay untouched direct links with `noopener`.
  * Declarative `<div data-ebp-pay="tips" data-ebp-label="Leave a tip">` renders an
    accessible link pointing at the EBP origin with `target="_blank" rel="noopener noreferrer"`.
  * Hostile/invalid slugs (`../admin`, `javascript:alert(1)`) are ignored completely.
  * Clicking a `data-ebp-mode="panel"` button opens an accessible dialog naming the
    verified EBP server host and a safe `noopener noreferrer` link, and closes on Escape / Cancel.

Run: python3 tests/e2e/embed_script.py
"""
import os
import socket
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from playwright.sync_api import sync_playwright
from page_assets import HEADERS, ROOT

EMBED_JS = open(os.path.join(ROOT, "assets", "embed.js"), "rb").read()
CHECKOUT_JS = open(os.path.join(ROOT, "assets", "checkout.js"), "rb").read()


def two_origins():
    try:
        t = socket.socket()
        t.bind(("127.0.0.2", 0))
        t.close()
        return "127.0.0.1", "127.0.0.2"
    except OSError:
        return "127.0.0.1", "localhost"


class MiniServer:
    def __init__(self, host, handler):
        self.handler = handler
        srv = self

        class H(BaseHTTPRequestHandler):
            def do_GET(self):
                code, ctype, body, hdrs = srv.handler(self.path.split("?")[0])
                self.send_response(code)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                for k, v in hdrs.items():
                    self.send_header(k, v)
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *a):
                pass

        self.server = ThreadingHTTPServer(("0.0.0.0", 0), H)
        self.port = self.server.server_address[1]
        self.origin = f"http://{host}:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()


results = []


def check(name, problems):
    print(("FAIL  " if problems else "PASS  ") + name + ("  -> " + "; ".join(problems) if problems else ""))
    results.append(not problems)


def main():
    ebp_host, site_host = two_origins()

    def ebp_handler(path):
        h = dict(HEADERS)
        if path == "/assets/embed.js":
            h["Cross-Origin-Resource-Policy"] = "cross-origin"
            return 200, "application/javascript; charset=utf-8", EMBED_JS, h
        if path == "/assets/checkout.js":
            return 200, "application/javascript; charset=utf-8", CHECKOUT_JS, h
        return 404, "text/plain", b"not found", h

    ebp = MiniServer(ebp_host, ebp_handler)

    host_html = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Merchant Site</title></head>
<body>
  <a id="plain" href="{ebp.origin}/pay/coffee" target="_blank" rel="noopener noreferrer" data-ebp-pay="coffee">Buy coffee</a>
  <a id="panel" href="{ebp.origin}/pay/coffee" target="_blank" rel="noopener noreferrer" data-ebp-pay="coffee" data-ebp-mode="panel" data-ebp-color="#1a7f5a">Panel coffee</a>
  <div id="decl" data-ebp-pay="tips" data-ebp-label="Leave a tip" data-ebp-color="#ff8a00"></div>
  <div id="midtone" data-ebp-pay="tips" data-ebp-label="Midtone test" data-ebp-color="#7c7c7c"></div>
  <div id="bad1" data-ebp-pay="../admin"></div>
  <div id="bad2" data-ebp-pay="javascript:alert(1)"></div>
  <script src="{ebp.origin}/assets/embed.js" defer></script>
</body></html>
""".encode("utf-8")

    site = MiniServer(site_host, lambda _p: (200, "text/html; charset=utf-8", host_html, {}))

    try:
        with sync_playwright() as pw:
            b = pw.chromium.launch()
            ctx = b.new_context(viewport={"width": 390, "height": 844})
            errors = []
            p = ctx.new_page()
            p.on("pageerror", lambda e: errors.append(str(e)))
            p.goto(site.origin + "/")
            p.wait_for_timeout(300)

            pr = []
            ver = p.evaluate("window.EbpEmbed && window.EbpEmbed.version")
            if ver != 1:
                pr.append(f"expected EbpEmbed.version === 1, got {ver!r}")
            orig = p.evaluate("window.EbpEmbed && window.EbpEmbed.origin")
            if orig != ebp.origin:
                pr.append(f"expected origin {ebp.origin!r}, got {orig!r}")
            # Verify checkout.js is still blocked cross-origin.
            blocked = p.evaluate(
                """(url) => new Promise((ok) => {
                    const s = document.createElement('script');
                    s.onload = () => ok('loaded');
                    s.onerror = () => ok('blocked');
                    s.src = url;
                    document.head.appendChild(s);
                })""",
                ebp.origin + "/assets/checkout.js",
            )
            if blocked != "blocked":
                pr.append(f"checkout.js must stay blocked cross-origin (got {blocked!r})")
            check("embed.js loads cross-origin while checkout.js stays blocked", pr + errors)

            pr = []
            plain_a = p.locator("#plain")
            if plain_a.get_attribute("href") != f"{ebp.origin}/pay/coffee":
                pr.append(f"#plain href changed unexpectedly: {plain_a.get_attribute('href')!r}")
            if plain_a.get_attribute("rel") != "noopener noreferrer":
                pr.append(f"#plain missing noopener noreferrer: {plain_a.get_attribute('rel')!r}")
            if plain_a.inner_text() != "Buy coffee":
                pr.append(f"#plain text changed unexpectedly: {plain_a.inner_text()!r}")
            decl_a = p.locator("#decl a")
            if decl_a.count() != 1:
                pr.append(f"expected 1 link inside #decl, saw {decl_a.count()}")
            else:
                if decl_a.get_attribute("href") != f"{ebp.origin}/pay/tips":
                    pr.append(f"unexpected href: {decl_a.get_attribute('href')!r}")
                if decl_a.get_attribute("rel") != "noopener noreferrer":
                    pr.append(f"expected noopener noreferrer, got {decl_a.get_attribute('rel')!r}")
                if decl_a.inner_text() != "Leave a tip":
                    pr.append(f"unexpected label: {decl_a.inner_text()!r}")
            mid_color = p.evaluate("() => { const a = document.querySelector('#midtone a'); return a ? getComputedStyle(a).color : ''; }")
            if mid_color != "rgb(29, 21, 48)":
                pr.append(f"expected #7c7c7c button to pick dark ink rgb(29, 21, 48), got {mid_color!r}")
            if p.locator("#bad1 a").count() != 0 or p.locator("#bad2 a").count() != 0:
                pr.append("invalid slugs must never render links")
            check("declarative containers render safe links, #plain stays direct, and invalid slugs are ignored", pr)

            pr = []
            p.click("#panel")
            p.wait_for_timeout(150)
            dlg = p.locator("[role='dialog']")
            if not dlg.is_visible():
                pr.append("panel dialog did not open")
            else:
                title_id = dlg.get_attribute("aria-labelledby") or ""
                if not title_id.startswith("ebp-embed-title-") or p.locator(f"#{title_id}").count() != 1:
                    pr.append(f"dialog must use a unique title id, saw {title_id!r}")
                txt = dlg.inner_text()
                if f"{ebp_host}:{ebp.port}" not in txt:
                    pr.append(f"dialog did not name verified host: {txt!r}")
                go = dlg.locator("[data-ebp-panel-go='1']")
                if go.get_attribute("href") != f"{ebp.origin}/pay/coffee":
                    pr.append(f"unexpected panel go href: {go.get_attribute('href')!r}")
                if go.get_attribute("rel") != "noopener noreferrer":
                    pr.append(f"panel go missing noopener noreferrer: {go.get_attribute('rel')!r}")
                # Tab cycling stays trapped inside the modal dialog.
                for _ in range(4):
                    p.keyboard.press("Tab")
                inside = p.evaluate("!!(document.activeElement && document.activeElement.closest('[role=\"dialog\"]'))")
                if not inside:
                    pr.append("Tab focus escaped the modal dialog")
                p.keyboard.press("Escape")
                p.wait_for_timeout(150)
                if p.locator("[role='dialog']").count() != 0:
                    pr.append("Escape did not close panel dialog")
            check("panel mode opens accessible verified-origin dialog with focus trap and closes on Escape", pr)

            # Loading embed.js a second time (e.g. merchant pasted two snippets)
            # must keep window.EbpEmbed.close() working for buttons enhanced earlier.
            pr = []
            loaded_again = p.evaluate(
                """(url) => new Promise((ok) => {
                    const s = document.createElement('script');
                    s.onload = () => ok(true);
                    s.onerror = () => ok(false);
                    s.src = url;
                    document.body.appendChild(s);
                })""",
                ebp.origin + "/assets/embed.js",
            )
            if not loaded_again:
                pr.append("second embed.js tag failed to load")
            p.click("#panel")
            p.wait_for_timeout(120)
            if p.locator("[role='dialog']").count() != 1:
                pr.append("panel did not open after duplicate embed.js include")
            p.evaluate("window.EbpEmbed.close()")
            p.wait_for_timeout(120)
            if p.locator("[role='dialog']").count() != 0:
                pr.append("window.EbpEmbed.close() failed after duplicate embed.js include")
            check("duplicate embed.js script tags keep unified modal state and close()", pr)

            b.close()
    finally:
        site.stop()
        ebp.stop()

    return all(results)


if __name__ == "__main__":
    sys.exit(0 if main() else 1)
