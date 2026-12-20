#!/usr/bin/env python3
"""Fun task celebration animations across the dashboard (mocked server).

Verifies all 7 built-in WebP mascots trigger on their matching tasks:
- Turning on Invoices -> ebp-surfer.webp zooms across with congratulations
- Turning on Pay Pages -> ebp-cool.webp zooms across with congratulations
- Sweeping funds -> register-cat.webp bounces while Bitcoin coins pour out
- Downloading a backup -> da-boy-bitcoin.webp with exhaust steam puffs
- Saving a payout address -> judge.webp with gavel impact rings
- Saving a shop name -> dad.webp with BBQ grill smoke
- Creating a test payment -> satoshi.webp struts across with Bitcoin sparkles
Also checks zero horizontal overflow at phone width, tap-to-dismiss, and
prefers-reduced-motion support.

Run: python3 tests/e2e/fun_animations.py [screenshot-dir]
"""
import json
import os
import sys
from playwright.sync_api import sync_playwright
from page_assets import HEADERS, serve_asset, watch_csp

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
HTML = open(os.path.join(ROOT, "assets", "dashboard.html")).read()
MASCOT_DIR = os.path.join(ROOT, "assets", "mascot")
ORIGIN = "http://ebp.test"
SHOTS = sys.argv[1] if len(sys.argv) > 1 else ""


def run_suite(browser, name, fn, reduced_motion=False):
    ctx = browser.new_context(
        viewport={"width": 390, "height": 844},
        reduced_motion="reduce" if reduced_motion else "no-preference",
    )
    p = ctx.new_page()
    errs = []
    state = {"inv_on": False, "pl_on": False}
    p.on("pageerror", lambda e: errs.append(str(e)))
    watch_csp(p, errs)

    def handler(route):
        req = route.request
        path = req.url[len(ORIGIN):].split("?")[0]
        if path in ("/admin", "/admin/"):
            return route.fulfill(status=200, content_type="text/html", body=HTML, headers=HEADERS)
        if serve_asset(route, path):
            return
        if path.startswith("/assets/mascot/"):
            fn_path = os.path.join(MASCOT_DIR, os.path.basename(path))
            if os.path.isfile(fn_path):
                ct = "image/webp" if fn_path.endswith(".webp") else "image/png"
                return route.fulfill(status=200, content_type=ct, body=open(fn_path, "rb").read())
            return route.fulfill(status=404, body="")
        if path == "/admin/session":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"authenticated": True, "csrf": "tok", "password_set": True, "twofa": False}))
        if path == "/api/v1/admin/status":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"checks": [], "counters": {}, "wallet": {"offchain_sats": 67690, "in_transit_sats": 0},
                 "mode": "live", "usd_per_btc": 67000, "brand": {"name": "Sunrise Roasters", "logo": None, "accent": "#ff8a00"}}))
        if path == "/api/v1/admin/invoices/settings":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"enabled": state["inv_on"]}))
        if path == "/api/v1/admin/invoices/enabled" and req.method == "POST":
            body = json.loads(req.post_data or "{}")
            state["inv_on"] = bool(body.get("enabled"))
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"enabled": state["inv_on"]}))
        if path == "/api/v1/admin/pay-links" and req.method == "GET":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"enabled": state["pl_on"], "public_base": ORIGIN, "links": []}))
        if path == "/api/v1/admin/pay-links/enabled" and req.method == "POST":
            body = json.loads(req.post_data or "{}")
            state["pl_on"] = bool(body.get("enabled"))
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"enabled": state["pl_on"]}))
        if path == "/api/v1/payout":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"address": "ark1qtestaddress1234567890", "kind": "ark", "live": True,
                 "sweep_min_sats": 1500, "sweep_min_floor_sats": 1500, "small_coin_sats": 1300, "exit_min_sats": 50000}))
        if path == "/admin/sweep" and req.method == "POST":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"swept_sats": 67690, "held_back": []}))
        if path == "/admin/backup" and req.method == "POST":
            return route.fulfill(status=200, content_type="application/octet-stream",
                                 headers={"x-ebp-wallet-included": "true"}, body=b"EBP-BACKUP-TEST")
        if path == "/admin/payout" and req.method == "POST":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"applied_now": True, "change_delay_hours": 0}))
        if path == "/admin/brand/name" and req.method == "POST":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"name": "Bitcoin Coffee Co", "logo": None, "accent": "#ff8a00"}))
        if path == "/api/v1/invoices" and req.method == "POST":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"id": "inv_tp_1", "checkout_url": ORIGIN + "/i/inv_tp_1"}))
        if path == "/api/v1/invoices":
            return route.fulfill(status=200, content_type="application/json", body="[]")
        if path == "/api/v1/admin/settlements":
            return route.fulfill(status=200, content_type="application/json", body="[]")
        if path == "/api/v1/admin/invoices":
            return route.fulfill(status=200, content_type="application/json", body="[]")
        return route.fulfill(status=200, content_type="application/json", body="{}")

    p.route(ORIGIN + "/**", handler)
    p.goto(ORIGIN + "/admin")
    p.wait_for_timeout(450)
    problems = []
    try:
        fn(p, problems)
    except Exception as e:  # noqa: BLE001
        problems.append(f"exception: {e}")
    if errs:
        problems.append(f"console/csp errors: {errs}")
    ctx.close()
    print(("PASS  " if not problems else "FAIL  ") + name + ("" if not problems else " -> " + "; ".join(problems)))
    return not problems


def check_fun(p, pr, kind, asset, want_text, selector=None, shot=None):
    p.wait_for_timeout(320)
    if not p.is_visible("#fun-stage"):
        pr.append(f"{kind}: #fun-stage not visible")
        return
    got_kind = p.get_attribute("#fun-stage", "data-fun")
    if got_kind != kind:
        pr.append(f"{kind}: expected data-fun={kind}, got {got_kind}")
    txt = p.inner_text("#fun-stage .fun-toast")
    if want_text.lower() not in txt.lower():
        pr.append(f"{kind}: expected {want_text!r} in toast, got {txt!r}")
    loaded = p.evaluate(
        """(wantPath) => {
            const imgs = [...document.querySelectorAll('#fun-stage img')];
            return imgs.length > 0 && imgs.every(i => i.complete && i.naturalWidth > 0 && new URL(i.src).pathname === wantPath);
        }""",
        f"/assets/mascot/{asset}",
    )
    if not loaded:
        pr.append(f"{kind}: mascot image /assets/mascot/{asset} did not load")
    if selector and p.locator(selector).count() == 0:
        pr.append(f"{kind}: expected animated element {selector}")
    overflow = p.evaluate("document.documentElement.scrollWidth - window.innerWidth")
    if overflow > 1:
        pr.append(f"{kind}: horizontal overflow {overflow}px at phone width")
    if shot and SHOTS:
        os.makedirs(SHOTS, exist_ok=True)
        p.screenshot(path=os.path.join(SHOTS, shot))


def main():
    ok = True
    with sync_playwright() as pw:
        b = pw.chromium.launch()

        def s_invoices_and_pay_pages(p, pr):
            p.click("#tabs button[data-v='inv']")
            p.wait_for_timeout(350)
            p.click("#inv-set button:has-text('Turn invoices on')")
            check_fun(p, pr, "surfer", "ebp-surfer.webp", "Invoices are live", "#fun-stage .fun-flyer", shot="fun_01_invoices_surfer.png")
            # Tap to dismiss works immediately
            p.click("#fun-stage .fun-toast")
            p.wait_for_timeout(120)
            if p.is_visible("#fun-stage"):
                pr.append("surfer: tapping toast did not dismiss #fun-stage")
            # Now turn on Pay Pages -> EBP Logo 2 zooms across
            p.click("#pay-links-card button:has-text('Turn Pay Pages on')")
            check_fun(p, pr, "cool", "ebp-cool.webp", "Pay Pages are live", "#fun-stage .fun-flyer", shot="fun_02_pay_pages_cool.png")

        ok &= run_suite(b, "Invoices & Pay Pages zoom EBP Logo 1 & 2 across the screen", s_invoices_and_pay_pages)

        def s_sweep_register_cat(p, pr):
            p.click("#tabs button[data-v='set']")
            p.wait_for_timeout(350)
            p.evaluate("document.getElementById('fold-send-now').open = true")
            p.click("#sweep-go")
            p.wait_for_timeout(150)
            p.click("#dlg-back button:has-text('Move it')")
            check_fun(p, pr, "cat", "register-cat.webp", "67,690 sats", "#fun-stage .fun-btc-coin", shot="fun_03_sweep_register_cat.png")
            coins = p.locator("#fun-stage .fun-btc-coin").count()
            if coins < 15:
                pr.append(f"cat: expected pouring Bitcoin coins (>=15), saw {coins}")

        ok &= run_suite(b, "Sweep celebrates with Register Cat pouring Bitcoin coins out of the drawer", s_sweep_register_cat)

        def s_backup_payout_brand_testpay(p, pr):
            # Da Boy Bitcoin on backup download
            p.click("#tabs button[data-v='set']")
            p.wait_for_timeout(350)
            p.evaluate("document.getElementById('fold-backup').open = true")
            p.fill("#bk-admin", "test-pass-123")
            p.click("#bk-go")
            check_fun(p, pr, "mech", "da-boy-bitcoin.webp", "Fortress secured", "#fun-stage .fun-puff", shot="fun_04_backup_mech.png")

            # Judge on payout address save
            p.evaluate("document.getElementById('fold-payout').open = true")
            p.fill("#po-addr", "ark1qnewpayoutaddress123456")
            p.fill("#po-pw", "test-pass-123")
            p.click("#po-go")
            check_fun(p, pr, "judge", "judge.webp", "Case closed", "#fun-stage .fun-ring", shot="fun_05_payout_judge.png")

            # Dad on shop name save
            p.evaluate("document.getElementById('fold-brand').open = true")
            p.fill("#brand-name", "Bitcoin Coffee Co")
            p.click("#brand-name-save")
            check_fun(p, pr, "dad", "dad.webp", "cookin", "#fun-stage .fun-smoke", shot="fun_06_brand_dad.png")

            # Satoshi on test payment creation
            p.click("#tabs button[data-v='orders']")
            p.wait_for_timeout(350)
            p.fill("#tp-sats", "1000")
            p.click("#tp-go")
            check_fun(p, pr, "satoshi", "satoshi.webp", "Satoshi approves", "#fun-stage .fun-flyer", shot="fun_07_testpay_satoshi.png")

        ok &= run_suite(b, "Backup (Da Boy Bitcoin), Payout (Judge), Brand (Dad), and Test Payment (Satoshi) celebrate", s_backup_payout_brand_testpay)

        def s_reduced_motion(p, pr):
            p.click("#tabs button[data-v='inv']")
            p.wait_for_timeout(350)
            p.click("#inv-set button:has-text('Turn invoices on')")
            p.wait_for_timeout(250)
            if not p.is_visible("#fun-stage .fun-toast"):
                pr.append("reduced-motion: toast should still show calmly")
            if p.is_visible("#fun-stage .fun-flyer"):
                pr.append("reduced-motion: flying emblem must be hidden")

        ok &= run_suite(b, "prefers-reduced-motion keeps toast calm and hides flyers/particles", s_reduced_motion, reduced_motion=True)

        b.close()
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
