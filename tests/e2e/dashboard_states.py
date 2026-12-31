#!/usr/bin/env python3
"""Admin page behaviours, with the server mocked (no ebp binary needed).

Checks: the in-page confirmation on destructive buttons (and that nothing happens
until it is confirmed), the "Password changed" message, the "Forgot your password?"
link, retry buttons when a card cannot load, real links to the guides, and that
problem messages are announced.  Run: python3 tests/e2e/dashboard_states.py
"""
import json, os, sys, urllib.parse
from playwright.sync_api import sync_playwright
from page_assets import HEADERS, parse_shard, serve_asset, watch_csp

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
HTML = open(os.path.join(ROOT, "assets", "dashboard.html")).read()
ORIGIN = "http://ebp.test"
_SHARD = {"i": 0, "ran": 0, "k": 1, "n": 1}


def run_case(b, name, handler_for, checks):
    idx = _SHARD["i"]
    _SHARD["i"] = idx + 1
    if idx % _SHARD["n"] != _SHARD["k"] - 1:
        return True
    _SHARD["ran"] += 1
    ctx = b.new_context(viewport={"width": 390, "height": 844})
    p = ctx.new_page()
    errs, calls = [], []
    p.on("pageerror", lambda e: errs.append(str(e)))
    watch_csp(p, errs)
    p.add_init_script("""(function(){
      window.confirm = function () { window.__nativeConfirm = true; return false; };
      var orig = window.fetch;
      window.__inflight = 0; window.__totalFetches = 0; window.__settledAt = 0;
      window.fetch = function(){
        window.__inflight++; window.__totalFetches++; window.__settledAt = 0;
        var done = function(){
          window.__inflight = Math.max(0, window.__inflight - 1);
          if (window.__inflight === 0) window.__settledAt = Date.now();
        };
        return orig.apply(this, arguments).then(function(r){ done(); return r; }, function(e){ done(); throw e; });
      };
    })();""")
    # The test address is plain http, where browsers hide passkeys; stand in for them,
    # and answer "add" the way a cancelled prompt does.
    p.add_init_script("""
      window.PublicKeyCredential = window.PublicKeyCredential || function () {};
      if (!navigator.credentials) {
        var buf = function (n) { return new Uint8Array([n, n + 1]).buffer; };
        Object.defineProperty(navigator, "credentials", { configurable: true, value: {
          create: function () { return Promise.reject(Object.assign(new Error("test"), { name: "NotAllowedError" })); },
          get: function () {
            window.__pkGets = (window.__pkGets || 0) + 1;
            if (window.__pkCancel) return Promise.reject(Object.assign(new Error("test"), { name: "NotAllowedError" }));
            return Promise.resolve({ id: "AAAA", response: { clientDataJSON: buf(1), authenticatorData: buf(3), signature: buf(5) } });
          } } });
      }""")

    def handler(route):
        req = route.request
        path = req.url[len(ORIGIN):].split("?")[0]
        if path in ("/admin", "/admin/"):
            return route.fulfill(status=200, content_type="text/html", body=HTML, headers=HEADERS)
        if serve_asset(route, path):
            return
        try: body = req.post_data
        except Exception: body = None  # a picture is not text
        calls.append((req.method, path, body))
        out = handler_for(path, req, calls)
        if out is None:
            return route.fulfill(status=200, content_type="application/json", body="{}")
        code, body = out
        if isinstance(body, bytes):
            return route.fulfill(status=code, content_type="image/png", body=body)
        return route.fulfill(status=code, content_type="application/json", body=json.dumps(body))

    p.route(ORIGIN + "/**", handler)
    p.goto(ORIGIN + "/admin", wait_until="domcontentloaded")
    p.wait_for_function(
        "() => window.__totalFetches > 0 && window.__inflight === 0 && window.__settledAt > 0 "
        "&& (Date.now() - window.__settledAt) >= 40 "
        "&& (!document.getElementById('v-login').classList.contains('hidden') "
        "|| !document.getElementById('v-home').classList.contains('hidden'))",
        timeout=5000,
    )
    problems = []
    try:
        checks(p, problems, calls)
    except Exception as e:  # noqa: BLE001
        problems.append(f"check crashed: {e}")
    if errs:
        problems.append(f"script errors: {errs}")
    if p.evaluate("window.__nativeConfirm||false"):
        problems.append("the browser's own confirm() box was used")
    ctx.close()
    print(("FAIL  " if problems else "PASS  ") + name + ("  -> " + "; ".join(problems) if problems else ""))
    return not problems


def want(pr, what, got, text):
    if text.lower() not in (got or "").lower():
        pr.append(f"{what}: wanted '{text}', saw '{(got or '')[:100]}'")


def signed_in(path, req, calls, **over):
    if path == "/admin/session":
        return 200, {"authenticated": True, "csrf": "tok", "password_set": True}
    if path == "/api/v1/admin/status":
        return 200, {"checks": [], "counters": {}, "wallet": {}, "mode": "test", "usd_per_btc": 67000}
    return None


def count(calls, method, path):
    return len([c for c in calls if c[0] == method and c[1] == path])


def main():
    _SHARD["k"], _SHARD["n"] = parse_shard()
    ok = True
    with sync_playwright() as _pw, _pw.chromium.launch() as pw:
        def hooks_handler(path, req, calls):
            if path == "/api/v1/stores/webhook":
                return 200, {"webhook_secret": "whsec_NEW"}
            if path == "/api/v1/stores/rotate-key":
                return 200, {"api_key": "ebp_NEWKEY"}
            return signed_in(path, req, calls)

        def c_confirms(p, pr, calls):
            p.click('#tabs button[data-v="hooks"]')
            p.click("#fold-woo-shop > summary")
            p.fill("#hook-url", "https://shop.example/wc-api/ebp")
            p.fill("#hook-pw", "a good long password")
            # signing secret
            p.click("#hook-rotate")
            want(pr, "title", p.inner_text("#dlg-title"), "Make a new signing secret?")
            want(pr, "names the other website", p.inner_text("#dlg-body"), "WooCommerce site")
            if p.evaluate("document.activeElement.textContent") != "Keep current": pr.append("focus should start on the safe button")
            p.click("#dlg-back button:text-is(\"Keep current\")")
            if p.is_visible("#dlg-back"): pr.append("dialog should close")
            p.wait_for_timeout(100)
            if count(calls, "PUT", "/api/v1/stores/webhook"): pr.append("nothing may be sent before confirming")
            p.click("#hook-rotate"); p.keyboard.press("Escape")
            if p.is_visible("#dlg-back"): pr.append("Escape should cancel")
            p.click("#hook-rotate"); p.click("#dlg-back button:text-is(\"Make new secret\")"); p.wait_for_timeout(200)
            sent = [c for c in calls if c[1] == "/api/v1/stores/webhook" and c[0] == "PUT"]
            if len(sent) != 1 or "rotate_secret" not in (sent[0][2] or ""): pr.append(f"confirmed rotate should send once, saw {sent}")
            # turn off
            p.fill("#hook-pw", "a good long password")
            p.click("#hook-off")
            want(pr, "off title", p.inner_text("#dlg-title"), "Turn off payment notifications?")
            want(pr, "off says orders stay unpaid", p.inner_text("#dlg-body"), "paid orders there will stay unpaid")
            p.click("#dlg-back button:text-is(\"Keep on\")"); p.wait_for_timeout(100)
            if count(calls, "PUT", "/api/v1/stores/webhook") != 1: pr.append("Keep on must not turn anything off")
            p.click("#hook-off"); p.click("#dlg-back .btns button:last-child"); p.wait_for_timeout(200)
            if count(calls, "PUT", "/api/v1/stores/webhook") != 2: pr.append("confirmed turn-off should send")
            # API key
            p.fill("#rot-pw", "a good long password")
            p.click("#rotate")
            want(pr, "key title", p.inner_text("#dlg-title"), "Make a new API key?")
            p.click("#dlg-back button:text-is(\"Keep current\")"); p.wait_for_timeout(100)
            if count(calls, "POST", "/api/v1/stores/rotate-key"): pr.append("key must not rotate before confirming")
            p.click("#rotate"); p.click("#dlg-back button:text-is(\"Make new key\")"); p.wait_for_timeout(200)
            if count(calls, "POST", "/api/v1/stores/rotate-key") != 1: pr.append("confirmed key rotation should send once")
            want(pr, "new key shown", p.inner_text("#newkey"), "ebp_NEWKEY")
            # emergency stop and move-now (hidden panels: click through script)
            p.evaluate("document.getElementById('ex-stop').click()")
            want(pr, "stop title", p.inner_text("#dlg-title"), "Stop the emergency withdrawal?")
            p.click("#dlg-back button:text-is(\"Keep going\")"); p.wait_for_timeout(100)
            if count(calls, "POST", "/admin/exit/cancel"): pr.append("withdrawal must not stop before confirming")
            p.evaluate("document.getElementById('ex-stop').click()"); p.click("#dlg-back .btns button:last-child"); p.wait_for_timeout(200)
            if count(calls, "POST", "/admin/exit/cancel") != 1: pr.append("confirmed stop should send")
            p.evaluate("document.getElementById('sweep-go').click()")
            want(pr, "move title", p.inner_text("#dlg-title"), "Move your money now?")
            p.click("#dlg-back button:text-is(\"Not now\")"); p.wait_for_timeout(100)
            if count(calls, "POST", "/admin/sweep"): pr.append("nothing may move before confirming")
            p.evaluate("document.getElementById('sweep-go').click()"); p.click("#dlg-back button:text-is(\"Move it\")"); p.wait_for_timeout(200)
            if count(calls, "POST", "/admin/sweep") != 1: pr.append("confirmed move should send")

        def sweep_handler(body):
            def h(path, req, calls):
                if path == "/admin/sweep" and req.method == "POST":
                    return 200, body
                return signed_in(path, req, calls)
            return h

        def c_sweep(expect_all):
            def c(p, pr, calls):
                p.evaluate("document.getElementById('sweep-go').click()"); p.click("#dlg-back button:text-is(\"Move it\")"); p.wait_for_timeout(300)
                txt = p.inner_text("#sweep-msg")
                for w in expect_all: want(pr, "move message", txt, w)
            return c

        ok &= run_case(pw, "Move now: money sent, the part locked in a renewal is named with its amount and the reason",
                       sweep_handler({"swept_sats": 968, "note": None, "held_back": [{"kind": "renewing", "sats": 804}]}),
                       c_sweep(["Sent 968 sats", "Not included:", "804 sats", "renewed by the Ark server", "locked for now", "Try again in a few minutes to move the rest."]))
        ok &= run_case(pw, "Move now: nothing free, the whole till is locked, it says how much and why",
                       sweep_handler({"swept_sats": None, "note": "The Ark server is renewing your coins right now, so they cannot be sent for a little while.", "held_back": [{"kind": "renewing", "sats": 900}]}),
                       c_sweep(["Nothing could be moved right now.", "900 sats", "locked for now", "Try again in a few minutes"]))
        ok &= run_case(pw, "Move now: Lightning still being collected and an on-chain deposit waiting for confirmations are named",
                       sweep_handler({"swept_sats": 500, "note": None, "held_back": [{"kind": "collecting", "sats": 300}, {"kind": "confirming", "sats": 50}]}),
                       c_sweep(["Sent 500 sats", "300 sats", "still being collected", "50 sats", "waiting for network confirmations"]))
        ok &= run_case(pw, "Move now: nothing held back keeps the plain messages",
                       sweep_handler({"swept_sats": 1500, "note": None, "held_back": []}),
                       c_sweep(["Sent 1,500 sats", "It can take a few minutes to arrive."]))

        def resend_handler(path, req, calls):
            if path == "/api/v1/webhook-deliveries":
                return 200, [
                    {"id": "whd_f", "event": "invoice.paid", "status": "failed", "attempts": 8, "created_at": "2026-11-17T10:00:00Z"},
                    {"id": "whd_p", "event": "invoice.paid", "status": "pending", "attempts": 0, "created_at": "2026-11-17T10:01:00Z"},
                ]
            if path == "/api/v1/webhook-deliveries/whd_f/resend":
                return 200, {"queued": True}
            return signed_in(path, req, calls)

        def c_resend(p, pr, calls):
            p.click('#tabs button[data-v="hooks"]')
            p.click("#fold-deliveries > summary")
            p.wait_for_timeout(300)
            buttons = p.locator("#deliveries button:text-is('Resend')")
            if buttons.count() != 1: pr.append(f"only the failed notice should offer Resend, saw {buttons.count()}")
            buttons.first.click(); p.wait_for_timeout(300)
            if count(calls, "POST", "/api/v1/webhook-deliveries/whd_f/resend") != 1: pr.append("Resend should send once")
            want(pr, "confirmation", p.inner_text("#deliveries-msg"), "Queued")

        ok &= run_case(pw, "Resend queues a failed notification and says so", resend_handler, c_resend)

        def resend_fails(path, req, calls):
            if path == "/api/v1/webhook-deliveries":
                return 200, [{"id": "whd_f", "event": "invoice.paid", "status": "failed", "attempts": 8, "created_at": "2026-11-17T10:00:00Z"}]
            if path == "/api/v1/webhook-deliveries/whd_f/resend":
                return 500, {"error": "internal error"}
            return signed_in(path, req, calls)

        def c_resend_fails(p, pr, calls):
            p.click('#tabs button[data-v="hooks"]')
            p.click("#fold-deliveries > summary")
            p.wait_for_timeout(300)
            p.click("#deliveries button:text-is('Resend')"); p.wait_for_timeout(300)
            want(pr, "error shown", p.inner_text("#deliveries-msg"), "Could not queue it")
            if not p.is_enabled("#deliveries button:text-is('Resend')"): pr.append("the button should work again after an error")

        ok &= run_case(pw, "a failed Resend says so and can be tried again", resend_fails, c_resend_fails)

        def custom_hooks_handler(path, req, calls):
            if path == "/api/v1/admin/webhook-endpoints" and req.method == "GET":
                eps = getattr(custom_hooks_handler, "eps", [])
                return 200, {"endpoints": eps, "allowed_events": ["pay_link.paid", "pay_link.overpaid"], "max_endpoints": 5}
            if path == "/api/v1/admin/webhook-endpoints" and req.method == "POST":
                body = json.loads(req.post_data or "{}")
                ep = {"id": "whe_1", "label": body.get("label") or "Custom webhook", "url": body.get("url"), "events": body.get("events") or ["pay_link.paid"], "active": True}
                custom_hooks_handler.eps = [ep]
                return 201, {"endpoint": ep, "webhook_secret": "whsec_test_custom_once"}
            if path == "/api/v1/admin/webhook-endpoints/whe_1/test":
                return 200, {"queued": True, "delivery_id": "whd_test_1"}
            if path == "/api/v1/webhook-deliveries":
                return 200, [
                    {"id": "whd_c", "event": "pay_link.paid", "status": "delivered", "attempts": 1, "created_at": "2026-12-23T10:00:00Z", "endpoint_id": "whe_1", "endpoint_label": "Zapier", "endpoint_active": True},
                    {"id": "whd_p", "event": "pay_link.paid", "status": "pending", "attempts": 0, "created_at": "2026-12-23T09:59:00Z", "endpoint_id": "whe_paused", "endpoint_label": "Paused Hook", "endpoint_active": False},
                    {"id": "whd_d", "event": "pay_link.paid", "status": "failed", "attempts": 1, "last_error": "HTTP 404", "created_at": "2026-12-23T09:58:00Z", "endpoint_id": "whe_gone", "endpoint_label": None, "endpoint_active": None},
                ]
            if path == "/api/v1/invoices":
                rows = [{"id": "inv_rcpt1", "order_id": "ORD-9", "status": "paid", "amount_sats": 5000, "paid_sats": 5000, "created_at": "2026-12-23T10:00:00Z", "receipt_ref": "RCPT-ABCDEF12"}]
                pl_row = {
                    "id": "inv_pl_contact", "order_id": None, "status": "paid",
                    "amount_sats": 15000, "paid_sats": 15000,
                    "created_at": "2026-12-23T10:05:00Z",
                    "metadata": {"pay_link_title": "Zine Drop", "pay_link_qty": 2},
                }
                if not getattr(custom_hooks_handler, "contact_cleared", False):
                    pl_row["buyer_contact"] = {"email": "buyer@example.com", "handle": "@satoshi_btc"}
                rows.append(pl_row)
                return 200, rows
            if path == "/api/v1/admin/invoices/inv_pl_contact/contact" and req.method == "DELETE":
                custom_hooks_handler.contact_cleared = True
                return 200, {"cleared": True}
            if path == "/admin/2fa/start":
                return 200, {"secret": "JBSWY3DPEHPK3PXP", "uri": "otpauth://totp/EBP:admin?secret=JBSWY3DPEHPK3PXP&issuer=EBP"}
            if path == "/admin/2fa/confirm":
                return 200, {"enabled": True, "recovery_codes": ["AAAA-1111", "BBBB-2222"]}
            return signed_in(path, req, calls)
        custom_hooks_handler.eps = []
        custom_hooks_handler.contact_cleared = False

        def c_custom_hooks(p, pr, calls):
            p.click('#tabs button[data-v="orders"]')
            p.wait_for_timeout(250)
            ord_txt = p.inner_text("#orders")
            want(pr, "Payments row renders buyer receipt_ref", ord_txt, "RCPT-ABCDEF12")
            want(pr, "Payments row renders Pay Page title + qty", ord_txt, "Zine Drop × 2")
            want(pr, "Payments row renders buyer contact", ord_txt, "Contact: buyer@example.com · @satoshi_btc")
            if not p.locator('#orders button:text-is("Copy contact")').count():
                pr.append("Payments row with buyer contact must include Copy contact button")
            else:
                p.evaluate("window.__copied = null; Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: function (t) { window.__copied = t; return Promise.resolve(); } } })")
                p.click('#orders button:text-is("Copy contact")'); p.wait_for_timeout(150)
                want(pr, "Payments Copy contact flashes copied feedback", p.inner_text('#orders [data-copy-contact="inv_pl_contact"]'), "Copied!")
                if p.evaluate("window.__copied") != "buyer@example.com · @satoshi_btc":
                    pr.append(f"Payments Copy contact copied unexpected text: {p.evaluate('window.__copied')!r}")
            p.click('#orders button:text-is("Clear contact")'); p.wait_for_timeout(150)
            want(pr, "Clear contact shows confirmation dialog", p.inner_text("#dlg-body"), "permanently erases")
            p.click('#dlg-back button:text-is("Keep it")'); p.wait_for_timeout(150)
            if count(calls, "DELETE", "/api/v1/admin/invoices/inv_pl_contact/contact") != 0:
                pr.append("Canceling Clear contact must not call DELETE")
            p.click('#orders button:text-is("Clear contact")'); p.wait_for_timeout(150)
            p.click('#dlg-back button:text-is("Delete contact")'); p.wait_for_timeout(250)
            if count(calls, "DELETE", "/api/v1/admin/invoices/inv_pl_contact/contact") != 1:
                pr.append("Clear contact must call DELETE /api/v1/admin/invoices/{id}/contact once")
            if "buyer@example.com" in p.inner_text("#orders"):
                pr.append("buyer contact must disappear immediately after Clear contact")
            p.click('#tabs button[data-v="hooks"]')
            p.click("#fold-deliveries > summary")
            p.wait_for_timeout(300)
            dtxt = p.inner_text("#deliveries")
            want(pr, "delivery log labels custom endpoint", dtxt, "[Zapier]")
            want(pr, "paused delivery shows paused status", dtxt, "Waiting while this webhook is paused")
            want(pr, "deleted endpoint row labels deleted webhook", dtxt, "[deleted webhook]")
            if p.locator("#deliveries button:text-is('Resend')").count() != 1:
                pr.append("Resend should appear only for the active delivered row, staying hidden for paused/deleted custom rows")
            p.evaluate("var f = document.getElementById('fold-custom-hooks'); if (f) f.open = true;")
            p.wait_for_timeout(150)
            box = p.locator("#wh-ev-paylink").bounding_box()
            if not box or box["width"] < 20 or box["height"] < 20:
                pr.append(f"custom webhook checkboxes must be a comfortable touch size, saw {box}")
            label_box = p.locator("#wh-events label.chk").first.bounding_box()
            if not label_box or label_box["height"] < 44:
                pr.append(f"custom webhook option rows must be at least 44px tall, saw {label_box}")
            p.fill("#wh-label", "Zapier")
            p.fill("#wh-url", "https://hooks.example.com/ebp")
            p.fill("#wh-pw", "correct horse battery")
            p.click("#wh-add")
            p.wait_for_timeout(300)
            want(pr, "one-time secret shown", p.inner_text("#wh-secret"), "whsec_test_custom_once")
            want(pr, "saved endpoint listed", p.inner_text("#wh-list"), "Zapier")
            p.locator("#wh-list button", has_text="Test").click()
            p.wait_for_timeout(200)
            if count(calls, "POST", "/api/v1/admin/webhook-endpoints/whe_1/test") != 1:
                pr.append("Test button should POST to custom endpoint test route")
            # Switching tabs must NOT wipe newly issued 2FA recovery codes before "I saved them".
            p.click('#tabs button[data-v="set"]')
            p.wait_for_timeout(250)
            p.evaluate("var d = document.getElementById('twofa-card') && document.getElementById('twofa-card').closest('details'); if (d) d.open = true;")
            p.wait_for_timeout(100)
            p.locator("#twofa-card button", has_text="Turn on").click()
            p.wait_for_timeout(150)
            p.fill("#tf-pw", "correct horse battery")
            p.locator("#twofa-card button", has_text="Continue").click()
            p.wait_for_timeout(200)
            p.fill("#tf-code", "123456")
            p.locator("#twofa-card button", has_text="Turn on two-step sign-in").click()
            p.wait_for_timeout(250)
            want(pr, "2FA recovery codes shown after confirm", p.inner_text("#tf-codes"), "AAAA-1111")
            p.click('#tabs button[data-v="home"]')
            p.wait_for_timeout(200)
            p.click('#tabs button[data-v="set"]')
            p.wait_for_timeout(250)
            if p.locator("#tf-codes").count() != 1 or not p.locator("#tf-codes").is_visible() or "AAAA-1111" not in p.inner_text("#tf-codes"):
                pr.append("switching tabs must preserve unsaved 2FA recovery codes (#tf-codes)")

        ok &= run_case(pw, "Connect tab supports custom Pay Page webhooks, receipt_ref, and preserves 2FA recovery codes", custom_hooks_handler, c_custom_hooks)

        def upkeep_handler(path, req, calls):
            if path == "/api/v1/admin/settlements":
                if "group=upkeep" in (req.url or ""):
                    return 200, [
                        {"kind": "renew", "amount_sats": 995, "status": "failed", "detail": "the coins were not taken into a round; they will be renewed again", "destination": None, "created_at": "2026-11-17T09:27:48Z"},
                        {"kind": "renew", "amount_sats": 754, "status": "renewed", "detail": None, "destination": None, "created_at": "2026-11-15T20:06:47Z"},
                    ]
                return 200, []
            return signed_in(path, req, calls)

        def c_upkeep(p, pr, calls):
            p.wait_for_timeout(300)
            p.evaluate("document.getElementById('fold-upkeep').open = true")
            txt = p.inner_text("#upkeep")
            want(pr, "reason shown for the failed line", txt, "Why: the coins were not taken into a round")
            if txt.lower().count("why:") != 1: pr.append(f"only the failed line should say why, saw: {txt}")

        ok &= run_case(pw, "failed upkeep lines say why", upkeep_handler, c_upkeep)

        asked = []

        def acct_handler(path, req, calls):
            if path == "/api/v1/admin/exports/summary":
                return 200, {"payments": 5, "currencies": [{"code": "EUR", "payments": 3, "estimated": 2, "not_valued": 1}, {"code": "USD", "payments": 1, "estimated": 4, "not_valued": 0}], "without_price": 2}
            if path.startswith("/api/v1/admin/exports/"):
                asked.append(req.url)
                return 200, "Date,Description,Amount"
            return signed_in(path, req, calls)

        def c_acct(p, pr, calls):
            p.click('#tabs button[data-v="orders"]'); p.wait_for_timeout(300)
            p.click("#fold-acct summary"); p.wait_for_timeout(400)
            opts = p.eval_on_selector_all("#acct-cur option", "els => els.map(e => e.value)")
            if opts != ["EUR", "USD"]: pr.append(f"currencies, most used first: {opts}")
            note = p.inner_text("#acct-note")
            want(pr, "note about estimated payments", note, "2 payments were not priced in EUR")
            want(pr, "note asks the owner to check", note, "estimated value: please check")
            want(pr, "note about a payment with no price near it", note, "1 payment has no bitcoin price on record")
            p.select_option("#acct-cur", "USD")
            want(pr, "note follows the chosen currency", p.inner_text("#acct-note"), "4 payments were not priced in USD")
            if "no bitcoin price on record" in p.inner_text("#acct-note"): pr.append("USD has nothing left out, the note should not say so")
            p.select_option("#acct-cur", "EUR")
            p.select_option("#acct-dates", "intl")
            p.fill("#acct-from", "2026-11-01")
            p.click("#acct-qb"); p.wait_for_timeout(400)
            if not asked: pr.append("no file was asked for"); return
            u = asked[-1]
            for part in ("/exports/quickbooks.csv", "currency=EUR", "dates=intl", "from=2026-11-01", "tz="):
                if part not in u: pr.append(f"the request is missing {part}: {u}")
            want(pr, "download message", p.inner_text("#acct-msg"), "downloading")
            p.click("#acct-month"); p.wait_for_timeout(300)
            if "/exports/monthly.csv" not in asked[-1]: pr.append(f"monthly statement asked as {asked[-1]}")

        ok &= run_case(pw, "Payments: files for bookkeeping list the currencies, say what is left out, and ask with the chosen options", acct_handler, c_acct)

        def doctor_handler(path, req, calls):
            if path == "/api/v1/admin/doctor":
                return 200, "EASY BITCOIN PAYMENTS: DOCTOR REPORT\nVersion: 0.3.4-rc1\n"
            return signed_in(path, req, calls)

        def c_doctor(p, pr, calls):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(300)
            p.click("#fold-doctor summary"); p.wait_for_timeout(200)
            want(pr, "safe-to-share sentence", p.inner_text("#fold-doctor"), "so it is safe to share with whoever is helping you")
            want(pr, "what it leaves out", p.inner_text("#fold-doctor"), "no passwords, keys, recovery words, addresses or server name")
            if p.is_visible("#doc-text"): pr.append("the report box shows before the report is made")
            p.click("#doc-go"); p.wait_for_timeout(400)
            if not p.is_visible("#doc-text"): pr.append("the report box did not appear"); return
            want(pr, "report text", p.input_value("#doc-text"), "DOCTOR REPORT")
            if not p.is_visible("#doc-copy") or not p.is_visible("#doc-save"): pr.append("copy and download buttons missing")
            if count(calls, "POST", "/api/v1/admin/doctor"): pr.append("the report must only be read, never sent")

        ok &= run_case(pw, "Settings: get help makes the doctor report on request, shows it with copy and download, and sends nothing", doctor_handler, c_doctor)
        # Help tab: built-in searchable answer book and deterministic warning explanations.
        HELP_TOPICS = [
            {
                "id": "backup",
                "title": "Is my backup current? How do I save and check one?",
                "questions": ["Is my backup current?"],
                "keywords": ["backup", "backups"],
                "cause": "Your downloaded backup file is a snapshot from the moment you saved it.",
                "steps": [
                    {"place": "On your payment server", "text": "Open Settings → Download a backup, type your admin password and press Download encrypted backup."},
                    {"place": "On your computer", "text": "Save the .ebpbackup file somewhere that is not this server."},
                ],
                "existing_action": "On your payment server: Settings → Download a backup → Download encrypted backup.",
                "details": "The file contains your order history, settings and encryption key; two-step sign-in is not in it.",
                "related": ["own-domain"],
                "source": "EBP guide: docs/RECIPE_BACKUP.md",
            },
            {
                "id": "own-domain",
                "title": "My own domain is not working",
                "questions": ["My domain isn't working"],
                "keywords": ["domain", "cloudflare", "dns"],
                "cause": "Using your own domain only works when the domain's DNS points at this server.",
                "steps": [
                    {"place": "On your payment server", "text": "Open Settings → Use your own address."},
                    {"place": "At your domain company's website", "text": "Add an A record with DNS only, then press Check on your payment server."},
                ],
                "existing_action": "On your payment server: Settings → Use your own address → Check.",
                "details": "Cloudflare's orange proxy must be off for the padlock certificate to work.",
                "ai_prompts": [
                    {
                        "label": "Walk me click-by-click through adding my DNS A record",
                        "prompt": "My domain registrar is [Cloudflare / Namecheap]. Help me add an A record for [pay.mydomain.com] with proxy OFF.",
                    }
                ],
                "related": ["backup"],
                "source": "EBP guide: docs/OWN_DOMAIN.md",
            },
        ]
        HELP_INDEX = [{"id": t["id"], "title": t["title"]} for t in HELP_TOPICS]
        HELP_WARNINGS = [
            {"id": "backup", "kind": "home_check", "topic": "backup", "existing_action": "On your payment server: Settings → Download a backup → Download encrypted backup."},
            {"id": "own_address_problem", "kind": "phone_notice", "topic": "own-domain"},
        ]

        def help_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                return 200, {
                    "checks": [
                        {"id": "backup", "level": "warn", "title": "Your last backup is 23 days old",
                         "detail": "Payments, invoices and settings since then are not in it. Download a fresh one.",
                         "steps": ["Tap this line, or open Settings, Download a backup."],
                         "help_topic": "backup"},
                    ],
                    "counters": {}, "wallet": {}, "mode": "live", "usd_per_btc": 67000,
                }
            if path == "/api/v1/admin/help":
                from urllib.parse import urlparse, parse_qs
                qs = parse_qs(urlparse(req.url).query)
                q = (qs.get("q") or [""])[0]
                topic = (qs.get("topic") or [""])[0]
                warning = (qs.get("warning") or [""])[0]
                if warning:
                    wid = {"own_address_problem": "own-domain"}.get(warning, "")
                    topics = [t for t in HELP_TOPICS if t["id"] == wid]
                elif topic:
                    topics = [t for t in HELP_TOPICS if t["id"] == topic]
                elif not q:
                    topics = list(HELP_TOPICS)
                elif "zzzz" in q:
                    topics = []
                elif "domain" in q:
                    topics = [HELP_TOPICS[1]]
                else:
                    topics = list(HELP_TOPICS)
                return 200, {
                    "version": "0.3.7-test", "query": q, "count": len(topics), "total": len(HELP_TOPICS),
                    "topics": topics, "warnings": HELP_WARNINGS, "index": HELP_INDEX,
                }
            return signed_in(path, req, calls)

        def c_help(p, pr, calls):
            p.wait_for_timeout(500)
            ws = []
            p.on("request", lambda r: ws.append(r.url))
            # Home warning links to its deterministic explanation (help, not a new action button).
            btn = p.locator('.check button:has-text("What does this mean?")')
            if btn.count() != 1: pr.append(f"one warning explanation link expected, saw {btn.count()}"); return
            if btn.first.get_attribute("data-help-topic") != "backup":
                pr.append("the warning link carries the Rust-mapped topic id (backup)")
            before = len(calls)
            btn.first.click(); p.wait_for_timeout(450)
            if not p.is_visible("#v-help"): pr.append("What does this mean? opens the Help tab"); return
            art = p.inner_text("#help-article")
            want(pr, "answer title", art, "Is my backup current?")
            want(pr, "plain cause", art, "snapshot from the moment you saved it")
            want(pr, "step says where it happens", art, "On your payment server:")
            want(pr, "step says the device too", art, "On your computer:")
            want(pr, "existing button location named", art, "Download encrypted backup")
            want(pr, "source guide named", art, "docs/RECIPE_BACKUP.md")
            if p.locator("#help-article button:has-text('Download encrypted backup')").count():
                pr.append("the Help answer must not add another Download button; it points at the existing one")
            if p.evaluate("document.getElementById('help-more').open") or p.is_visible("#help-more p"):
                pr.append("More details starts folded")
            if p.locator("#help-ai").count():
                pr.append("topics without ai_prompts should not render #help-ai")
            p.click("#help-more summary"); p.wait_for_timeout(100)
            if not p.is_visible("#help-more p"): pr.append("More details opens to show the technical wording")
            want(pr, "details wording", p.inner_text("#help-more"), "two-step sign-in is not in it")
            # Back from a warning-opened answer loads the full answer list.
            p.click("#help-back"); p.wait_for_timeout(450)
            if not p.is_visible("#help-list"): pr.append("Back to answers shows the list")
            want(pr, "answer book versioned", p.inner_text("#help-version"), "0.3.7-test")
            want(pr, "all answers listed", p.inner_text("#help-list"), "My own domain is not working")
            # Search goes through the Rust endpoint and clicking a result opens it.
            p.fill("#help-q", "domain"); p.wait_for_timeout(450)
            hits = p.inner_text("#help-list")
            want(pr, "search result", hits, "My own domain is not working")
            if "Is my backup current" in hits: pr.append("search should narrow to the matching answer")
            p.locator("#help-list button.help-hit").first.click(); p.wait_for_timeout(250)
            art2 = p.inner_text("#help-article")
            want(pr, "matched article", art2, "Using your own domain only works")
            want(pr, "domain step place", art2, "At your domain company's website:")
            # Ask an AI helper fold starts closed, opens with secret-safety note and Copy prompt button.
            if p.evaluate("document.getElementById('help-ai').open") or p.is_visible("#help-ai pre"):
                pr.append("Ask an AI helper starts folded")
            p.click("#help-ai summary"); p.wait_for_timeout(100)
            if not p.is_visible("#help-ai pre"):
                pr.append("Ask an AI helper opens to show copy-paste prompt")
            want(pr, "AI prompt safety warning", p.inner_text("#help-ai"), "Never paste your admin password")
            want(pr, "AI prompt text", p.inner_text("#help-ai pre"), "pay.mydomain.com")
            p.locator("#help-ai button:has-text('Copy prompt')").first.click(); p.wait_for_timeout(150)
            # A related answer button opens another article through the cached index label.
            p.locator("#help-article .help-related button").first.click(); p.wait_for_timeout(250)
            want(pr, "related answer", p.inner_text("#help-article"), "Is my backup current?")
            # Unknown words produce a hard "no answer", never a guess.
            p.fill("#help-q", "zzzz"); p.wait_for_timeout(450)
            want(pr, "no answer message", p.inner_text("#help-list"), "No answer found in this built-in help")
            # Back/clear returns all answers, and no extra network destination was used.
            p.fill("#help-q", ""); p.wait_for_timeout(450)
            want(pr, "cleared search lists all", p.inner_text("#help-list"), "Is my backup current?")
            new_calls = calls[before:]
            bad_calls = [(m, path) for m, path, _ in new_calls if m != "GET" or path != "/api/v1/admin/help"]
            if bad_calls:
                pr.append(f"Help interactions must only GET the answer book, saw {bad_calls}")
            if not any(path == "/api/v1/admin/help" for _, path, _ in new_calls):
                pr.append("Help must fetch answers from the Rust endpoint")
            p.click("#tabs button[data-v='home']"); p.wait_for_timeout(250)
            p.click("#tabs button[data-v='help']"); p.wait_for_timeout(250)
            if not p.is_visible("#help-list"): pr.append("opening Help again starts on the answer list")
            outside = [u for u in ws if not u.startswith(ORIGIN)]
            if outside: pr.append(f"Help made an outside request: {outside}")
            if p.evaluate("document.documentElement.scrollWidth - window.innerWidth") > 1:
                pr.append("the Help tab scrolls sideways at phone width")

        ok &= run_case(pw, "Help: searchable answer book, folded details, warning links, no extra buttons or outside calls", help_handler, c_help)


        def sent_later_handler(path, req, calls):
            if path == "/api/v1/admin/settlements":
                if "group=upkeep" in (req.url or ""):
                    return 200, []
                return 200, [
                    {"kind": "sweep_ark", "amount_sats": 16339, "status": "broadcast", "detail": None, "destination": "ark1x", "created_at": "2026-11-24T20:36:20Z", "sent_later": False},
                    {"kind": "sweep_ark", "amount_sats": 168, "status": "waiting", "sent_later": True, "destination": "ark1x", "created_at": "2026-11-24T19:55:47Z",
                     "detail": "Only 168 sats are free, which is too small to send (the smallest payment is 330 sats)."},
                ]
            return signed_in(path, req, calls)

        def c_sent_later(p, pr, calls):
            p.wait_for_timeout(300)
            txt = p.inner_text("#sweeps")
            want(pr, "sent later pill", txt, "Sent later")
            want(pr, "plain note", txt, "went out with a later transfer")
            if "Waiting" in txt: pr.append(f"a held-back transfer that went out later must not say Waiting: {txt}")

        ok &= run_case(pw, "transfers: a held-back transfer that went out later says Sent later, not Waiting", sent_later_handler, c_sent_later)

        def five_handler(path, req, calls):
            if path == "/api/v1/admin/settlements":
                kind = "upkeep" if "group=upkeep" in (req.url or "") else "transfers"
                rows = []
                for i in range(6):
                    rows.append({"kind": "sweep_ark" if kind == "transfers" else "refresh", "amount_sats": 1001 + i, "status": "broadcast", "detail": None,
                                 "destination": "ark1x", "created_at": "2026-11-2%dT20:36:20Z" % (9 - i), "sent_later": False})
                return 200, rows
            return signed_in(path, req, calls)

        def c_five(p, pr, calls):
            p.wait_for_timeout(300)
            p.evaluate("document.getElementById('fold-upkeep').open = true")
            for box in ("#sweeps", "#upkeep"):
                txt = p.inner_text(box)
                want(pr, box + " shows the newest five", txt, "1,005")
                if "1,006" in txt: pr.append(box + " shows a sixth row on the first page: " + txt)
                want(pr, box + " offers older rows", txt, "Older")

        ok &= run_case(pw, "Home: transfers and routine upkeep show only the 5 newest, with Older for the rest", five_handler, c_five)

        # On-chain transfers: pending with a mempool.space link, waiting with its reason.
        TXID = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"
        def onchain_handler(path, req, calls):
            if path == "/api/v1/admin/settlements":
                if "group=upkeep" in (req.url or ""):
                    return 200, []
                import datetime as _d
                fresh = (_d.datetime.now(_d.timezone.utc) - _d.timedelta(minutes=20)).strftime("%Y-%m-%dT%H:%M:%SZ")
                return 200, [
                    {"kind": "sweep_onchain", "amount_sats": 50500, "status": "broadcast", "txid": TXID, "detail": "{}", "destination": "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4", "created_at": fresh},
                    {"kind": "sweep_onchain", "amount_sats": 30000, "status": "broadcast", "txid": TXID, "detail": "{}", "destination": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx", "created_at": "2026-11-10T09:27:48Z"},
                    {"kind": "sweep_onchain", "amount_sats": 52000, "status": "waiting", "txid": None, "detail": "waiting for on-chain fees to drop to 5 sat/vB or less", "destination": "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4", "created_at": "2026-11-12T09:27:48Z"},
                    {"kind": "sweep_onchain", "amount_sats": 52000, "status": "sending", "txid": None, "detail": None, "destination": "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4", "created_at": "2026-11-13T09:27:48Z"},
                ]
            return signed_in(path, req, calls)

        def c_onchain(p, pr, calls):
            p.wait_for_timeout(300)
            txt = p.inner_text("#sweeps")
            want(pr, "pending text on the fresh on-chain transfer", txt, "Sent to the Bitcoin network")
            want(pr, "link text", txt, "View this transaction on mempool.space")
            want(pr, "the older one still names the transaction", txt, "On-chain transaction:")
            want(pr, "the waiting reason", txt, "Waiting: waiting for on-chain fees to drop to 5 sat/vB or less")
            want(pr, "the sending note", txt, "Handing this transfer to the wallet")
            hrefs = p.eval_on_selector_all("#sweeps a", "els => els.map(e => [e.href, e.target, e.rel])")
            if len(hrefs) != 2: pr.append("two links expected, saw " + str(hrefs)); return
            if hrefs[0][0] != "https://mempool.space/tx/" + TXID: pr.append("real-money transfers link to the main mempool.space: " + hrefs[0][0])
            if hrefs[1][0] != "https://mempool.space/signet/tx/" + TXID: pr.append("test-network transfers link to the signet pages: " + hrefs[1][0])
            if hrefs[0][1] != "_blank" or "noopener" not in hrefs[0][2]: pr.append("the link opens in a new tab safely: " + str(hrefs[0]))
        ok &= run_case(pw, "on-chain transfers: pending line with a mempool.space link, waiting reason", onchain_handler, c_onchain)

        # The automatic transfer waits for an Ark refresh: Home says so at the top of the transfers.
        import datetime as _d2
        def wait_handler_for(payout_set, waiting, at):
            def h(path, req, calls):
                if path == "/api/v1/admin/status":
                    w = {"offchain_sats": 78109, "in_transit_sats": 0}
                    if at: w["next_round_at"] = at
                    return 200, {"checks": [], "counters": {"renewals_waiting": waiting}, "wallet": w, "mode": "live", "usd_per_btc": 67000, "payout_set": payout_set}
                if path == "/api/v1/admin/settlements":
                    return 200, []
                return signed_in(path, req, calls)
            return h
        in10 = (_d2.datetime.now(_d2.timezone.utc) + _d2.timedelta(minutes=10, seconds=30)).strftime("%Y-%m-%dT%H:%M:%SZ")
        def c_wait(p, pr, calls):
            p.wait_for_timeout(400)
            txt = p.inner_text("#sweeps")
            want(pr, "pending line", txt, "Waiting for the Ark server to refresh your coins before sending")
            want(pr, "next round time", txt, "Next round in: 1")
            if "None yet" in txt: pr.append("the pending line replaces None yet")
        ok &= run_case(pw, "transfers: a renewal in progress shows the transfer is waiting for the refresh", wait_handler_for(True, 1, in10), c_wait)
        def c_nowait(p, pr, calls):
            p.wait_for_timeout(400)
            if "Waiting for the Ark server" in p.inner_text("#sweeps"): pr.append("nothing is waiting, so the line must not show")
        # A round the wallet started by itself: no renewal is recorded here and the wallet's own
        # "in a round" figure is 0, but its round list holds coins. Home still says so.
        def wallet_round_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                w = {"offchain_sats": 39831, "in_transit_sats": 0, "in_round_sats": 37960, "in_round_coins": 20, "next_round_at": in10}
                return 200, {"checks": [], "counters": {"renewals_waiting": 0}, "wallet": w, "mode": "live", "usd_per_btc": 67000, "payout_set": True}
            if path == "/api/v1/admin/settlements":
                return 200, []
            return signed_in(path, req, calls)
        def c_wallet_round(p, pr, calls):
            p.wait_for_timeout(400)
            txt = p.inner_text("#sweeps")
            want(pr, "the coins held by the round", txt, "in 20 coins are being renewed by the Ark server")
            want(pr, "pending line", txt, "Waiting for the Ark server to refresh your coins before sending")
            want(pr, "next round time", txt, "Next round in: 1")
            bal = p.inner_text("#balance")
            want(pr, "balance note", bal, "Routine upkeep in progress")
        ok &= run_case(pw, "transfers: a round the wallet started itself is shown too", wallet_round_handler, c_wallet_round)
        def received_handler_for(counters):
            def h(path, req, calls):
                if path == "/api/v1/admin/status":
                    w = {"offchain_sats": 39831, "in_transit_sats": 0}
                    return 200, {"checks": [], "counters": counters, "wallet": w, "mode": "live", "usd_per_btc": 67000, "payout_set": True}
                if path == "/api/v1/admin/settlements":
                    return 200, []
                return signed_in(path, req, calls)
            return h
        def c_received(p, pr, calls):
            p.wait_for_timeout(400)
            if not p.is_visible("#bal-received"): pr.append("the total received shows under the balance"); return
            t = p.inner_text("#bal-received")
            want(pr, "the server's total, with dollars", t, "All-time received: 1,234,567 sats ($")
            want(pr, "how many payments", t, "64 payments")
            if p.evaluate("document.getElementById('health-details').open"): pr.append("all-green health card should start collapsed")
            if p.is_visible("#attention-sec"): pr.append("empty Needs attention section should stay hidden")
            if p.evaluate("document.getElementById('fold-upkeep').open"): pr.append("Routine upkeep should start folded")
        def c_no_received(p, pr, calls):
            p.wait_for_timeout(400)
            if p.locator("#bal-received").count(): pr.append("no total line before the first payment, or from an older server")
        ok &= run_case(pw, "Home: the balance card says how much the server has received", received_handler_for({"renewals_waiting": 0, "received_sats_total": 1234567, "payments_counted": 64}), c_received)
        PNG_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "assets", "mascot", "lifter.png")
        PNG_BYTES = open(PNG_PATH, "rb").read()
        def brand_handler():
            st = {"accent": None, "logo": None, "store_name": "Original Shop", "bodies": []}
            def view(): return {"accent": st["accent"], "logo": st["logo"], "store_name": st["store_name"]}
            def h(path, req, calls):
                if path == "/brand/logo": return (200, PNG_BYTES) if st["logo"] else (404, {})
                if path == "/admin/brand/status": return 200, view()
                if path == "/admin/brand/name":
                    nm = (json.loads(req.post_data or "{}").get("name") or "").strip()
                    if not nm: return 400, {"error": {"message": "Enter a name for your shop."}}
                    st["store_name"] = nm; return 200, view()
                if path == "/admin/brand/logo":
                    body = req.post_data_buffer or b""
                    st["bodies"].append((req.headers.get("content-type"), body[:12], len(body)))
                    is_img = (
                        body.startswith(b"\x89PNG")
                        or body.startswith(b"\xff\xd8\xff")
                        or (len(body) >= 12 and body[:4] == b"RIFF" and body[8:12] == b"WEBP")
                    )
                    if not is_img: return 400, {"error": {"message": "Use a PNG, JPEG or WebP picture."}}
                    if len(body) > 500 * 1024: return 400, {"error": {"message": "That picture is too big. Use one under 500 KB."}}
                    st["logo"] = "/brand/logo?v=1a2b3c"; return 200, view()
                if path == "/admin/brand/logo/remove": st["logo"] = None; return 200, view()
                if path == "/admin/brand/accent":
                    st["accent"] = json.loads(req.post_data or "{}").get("accent"); return 200, view()
                return signed_in(path, req, calls)
            h.st = st
            return h
        bh = brand_handler()
        def c_brand_settings(p, pr, calls):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(600)
            p.evaluate("document.getElementById('fold-brand').open = true"); p.wait_for_timeout(200)
            if not p.is_visible("#brand-logo-file"): pr.append("Settings has a row for the checkout's look"); return
            # Shop name editor: live preview + save updates dashboard header title + subtitle.
            if p.input_value("#brand-name") != "Original Shop": pr.append("Settings pre-fills current shop name")
            p.fill("#brand-name", "   "); p.click("#brand-name-save"); p.wait_for_timeout(200)
            if "Enter a name for your shop" not in p.inner_text("#brand-msg"): pr.append("blank shop name is refused client-side")
            p.fill("#brand-name", "Joe's Coffee")
            if "Joe's Coffee" not in p.inner_text("#brand-preview"): pr.append("typing shop name updates live checkout preview immediately")
            p.click("#brand-name-save"); p.wait_for_timeout(400)
            if bh.st["store_name"] != "Joe's Coffee": pr.append(f"shop name is saved: {bh.st['store_name']!r}")
            if p.inner_text("#dash-title").strip() != "Joe's Coffee" or not p.is_visible("#dash-sub"):
                pr.append("saving shop name updates dashboard header title and reveals Easy Bitcoin Payments subtitle")
            bad = os.path.join(os.path.dirname(PNG_PATH), "..", "..", "README.md")
            p.set_input_files("#brand-logo-file", os.path.abspath(bad)); p.click("#brand-logo-save"); p.wait_for_timeout(400)
            if "PNG, JPEG or WebP" not in p.inner_text("#brand-card"): pr.append("a file that is not a picture is refused, in plain words")
            p.set_input_files("#brand-logo-file", PNG_PATH); p.click("#brand-logo-save"); p.wait_for_timeout(500)
            sent = bh.st["bodies"]
            if not sent or sent[-1][0] != "application/octet-stream" or not sent[-1][1].startswith(b"\x89PNG"):
                pr.append(f"the picture itself is sent, as plain bytes: {sent}")
            if not p.is_visible("#brand-logo-preview"): pr.append("the saved logo is shown as a preview")
            if "Saved. Your logo is on the payment page" not in p.inner_text("#brand-card"): pr.append("it says the logo was saved")
            if not p.locator("#dash-logo").count() or not p.evaluate("() => document.querySelector('header .dot').classList.contains('hidden')"):
                pr.append("saving a logo shows it in the payment server header")
            logo_dims = p.evaluate("""() => ({
                dash: Math.round(document.getElementById('dash-logo').getBoundingClientRect().height),
                thumb: Math.round(document.getElementById('brand-logo-preview').getBoundingClientRect().height),
                pv: Math.round(document.querySelector('.brand-pv-logo').getBoundingClientRect().height)
            })""")
            if logo_dims["dash"] < 72 or logo_dims["thumb"] < 84 or logo_dims["pv"] < 76:
                pr.append(f"framed logos should render prominently (got {logo_dims})")
            # A picture larger than 500 KB is shrunk in the browser before upload.
            big_png = p.evaluate("""() => {
                var c = document.createElement('canvas'); c.width = 900; c.height = 900;
                var ctx = c.getContext('2d');
                var img = ctx.createImageData(900, 900);
                var x = 1234567;
                for (var i = 0; i < img.data.length; i += 4) {
                    x = (x * 1664525 + 1013904223) >>> 0;
                    img.data[i] = x & 255; img.data[i+1] = (x >> 8) & 255;
                    img.data[i+2] = (x >> 16) & 255; img.data[i+3] = 255;
                }
                ctx.putImageData(img, 0, 0);
                return c.toDataURL('image/png').split(',')[1];
            }""")
            import base64
            big_bytes = base64.b64decode(big_png)
            if len(big_bytes) <= 500 * 1024:
                pr.append(f"test fixture should be over 500 KB, got {len(big_bytes)}")
            p.set_input_files("#brand-logo-file", {"name": "huge-logo.png", "mimeType": "image/png", "buffer": big_bytes})
            p.click("#brand-logo-save"); p.wait_for_timeout(1200)
            if len(bh.st["bodies"]) < 2 or bh.st["bodies"][-1][2] > 500 * 1024:
                pr.append(f"a >500 KB picture is shrunk to <= 500 KB before upload: {bh.st['bodies']}")
            if "Saved. Your logo is on the payment page" not in p.inner_text("#brand-card"):
                pr.append("a shrunk picture saves cleanly")
            if not p.is_visible("#brand-preview"): pr.append("Settings shows a live checkout preview card")
            p.evaluate("var c=document.getElementById('brand-accent'); c.value='#f9f9f9'; c.dispatchEvent(new Event('input'))")
            if not p.is_visible("#brand-contrast-note"): pr.append("a very light colour shows a low-contrast hint")
            p.evaluate("var c=document.getElementById('brand-accent'); c.value='#7c7c7c'; c.dispatchEvent(new Event('input'))")
            if p.evaluate("() => getComputedStyle(document.getElementById('brand-preview').querySelector('.brand-pv-btn')).color") != "rgb(29, 21, 48)":
                pr.append("mid-tone #7c7c7c preview button must pick dark ink #1d1530")
            p.click("#brand-accent-save"); p.wait_for_timeout(400)
            if p.evaluate("() => getComputedStyle(document.documentElement).getPropertyValue('--on-accent').trim()") != "#1d1530":
                pr.append("mid-tone #7c7c7c accent must pick #1d1530 button text")
            p.evaluate("var c=document.getElementById('brand-accent'); c.value='#1a3f8f'; c.dispatchEvent(new Event('input'))")
            if p.is_visible("#brand-contrast-note"): pr.append("a readable colour hides the low-contrast hint")
            p.click("#brand-accent-save"); p.wait_for_timeout(400)
            if bh.st["accent"] != "#1a3f8f": pr.append(f"the colour is saved: {bh.st['accent']!r}")
            if p.evaluate("() => getComputedStyle(document.documentElement).getPropertyValue('--accent').trim()") != "#1a3f8f":
                pr.append("saving a colour updates the admin buttons immediately")
            if p.evaluate("() => getComputedStyle(document.documentElement).getPropertyValue('--on-accent').trim()") != "#ffffff":
                pr.append("dark accent colour gets white button text")
            if not p.is_visible("#brand-accent-reset"): pr.append("a saved colour can go back to the standard orange")
            p.click("#brand-accent-reset"); p.wait_for_timeout(400)
            if p.evaluate("() => getComputedStyle(document.documentElement).getPropertyValue('--accent').trim()") != "#ff8a00":
                pr.append("resetting the colour restores standard orange")
            p.click("#brand-logo-remove"); p.wait_for_timeout(400)
            if p.locator("#brand-logo-preview").count(): pr.append("Remove takes the logo away")
            if p.locator("#dash-logo").count() or p.evaluate("() => document.querySelector('header .dot').classList.contains('hidden')"):
                pr.append("removing the logo restores the header dot")
        ok &= run_case(pw, "settings: the checkout's look takes a logo picture and a colour, shrinks large ones, applies them to admin screens too, and refuses other files", bh, c_brand_settings)
        def brand_home_handler(brand_val):
            def h(path, req, calls):
                if path == "/brand/logo": return 200, PNG_BYTES
                if path == "/api/v1/admin/status":
                    return 200, {"checks": [], "counters": {"renewals_waiting": 0}, "wallet": {"offchain_sats": 0, "in_transit_sats": 0},
                                 "mode": "live", "usd_per_btc": 67000, "payout_set": True, "brand": brand_val}
                if path == "/api/v1/admin/settlements": return 200, []
                return signed_in(path, req, calls)
            return h
        def c_brand_home(p, pr, calls):
            p.wait_for_timeout(500)
            if not p.locator("#dash-logo").count(): pr.append("Home shows the saved logo in the header")
            if p.inner_text("#dash-title").strip() != "Sunrise Roasters" or not p.is_visible("#dash-sub"):
                pr.append("Home shows the shop's name in the header with Easy Bitcoin Payments subtitle")
            if p.evaluate("() => getComputedStyle(document.documentElement).getPropertyValue('--accent').trim()") != "#1a3f8f":
                pr.append("Home applies the saved button colour")
        ok &= run_case(pw, "Home: shows the shop's saved logo and button colour on load", brand_home_handler({"accent": "#1a3f8f", "logo": "/brand/logo?v=abc123", "store_name": "Sunrise Roasters"}), c_brand_home)
        def c_brand_home_bad(p, pr, calls):
            p.wait_for_timeout(500)
            if p.locator("#dash-logo").count(): pr.append("external logo URL is ignored on Home")
            if p.evaluate("() => getComputedStyle(document.documentElement).getPropertyValue('--accent').trim()") != "#ff8a00":
                pr.append("invalid colour string is ignored on Home")
        ok &= run_case(pw, "Home: ignores external logo URLs and invalid colour strings", brand_home_handler({"accent": "red;background:url(x)", "logo": "https://evil.example/logo.png"}), c_brand_home_bad)
        # Home in the owner's own currency (display only), chosen in Settings.
        CHOICES = ["USD", "EUR", "GBP", "CHF", "CAD", "AUD", "JPY"]
        PRICES = {"USD": 67000, "EUR": 61000, "GBP": 52000, "JPY": 10000000}
        def currency_handler(start_source="shop", start_code="EUR"):
            st = {"code": start_code, "source": start_source, "sent": []}
            def view():
                return {"code": st["code"], "source": st["source"], "per_btc": PRICES.get(st["code"]), "choices": CHOICES}
            def h(path, req, calls):
                if path == "/api/v1/admin/status":
                    w = {"offchain_sats": 100000, "in_transit_sats": 0}
                    return 200, {"checks": [], "counters": {"renewals_waiting": 0, "received_sats_total": 250000, "payments_counted": 3},
                                 "wallet": w, "mode": "live", "usd_per_btc": 67000, "payout_set": True, "display_currency": view()}
                if path == "/api/v1/admin/settlements":
                    return 200, []
                if path == "/admin/display-currency":
                    c = json.loads(req.post_data or "{}").get("currency"); st["sent"].append(c)
                    if c: st["code"], st["source"] = c.upper(), "chosen"
                    else: st["code"], st["source"] = start_code, start_source
                    return 200, view()
                return signed_in(path, req, calls)
            h.st = st
            return h
        ch = currency_handler()
        def c_currency(p, pr, calls):
            p.wait_for_timeout(500)
            bal = p.inner_text("#balance") if p.locator("#balance").count() else p.inner_text("body")
            want(pr, "the balance in the shop's currency", bal, "\u20ac61.00")
            if "$67.00" in bal: pr.append("no dollars once the shop's currency is known")
            want(pr, "received so far in euros", p.inner_text("#bal-received"), "250,000 sats (\u20ac152.50)")
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(500)
            want(pr, "the Settings row says what is shown", p.inner_text("#fold-currency summary"), "Showing Euro (EUR) next to sats")
            p.evaluate("document.getElementById('fold-currency').open = true"); p.wait_for_timeout(200)
            if not p.is_visible("#cur-select"): pr.append("a menu to choose the currency"); return
            opts = p.eval_on_selector_all("#cur-select option", "os => os.map(o => o.value)")
            if opts != [""] + CHOICES: pr.append(f"automatic plus the seven currencies: {opts}")
            want(pr, "automatic says why", p.inner_text("#cur-select option[value='']"), "the currency your shop's orders are priced in")
            want(pr, "honest that it is display only", p.inner_text("#cur-card"), "what customers pay, how your orders are priced and your bookkeeping files stay the same")
            p.select_option("#cur-select", "JPY"); p.wait_for_timeout(600)
            if ch.st["sent"][-1:] != ["JPY"]: pr.append(f"the choice is sent: {ch.st['sent']}")
            want(pr, "it says it saved", p.inner_text("#cur-card"), "Saved. Amounts now show in Japanese yen (JPY).")
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(500)
            want(pr, "yen without decimals", p.inner_text("#bal-received"), "250,000 sats (\u00a525,000)")
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(300)
            p.evaluate("document.getElementById('fold-currency').open = true")
            p.select_option("#cur-select", ""); p.wait_for_timeout(600)
            if ch.st["sent"][-1:] != [None]: pr.append(f"automatic is sent as null: {ch.st['sent']}")
        ok &= run_case(pw, "Home in your own currency: the shop's currency by default, changed in Settings", ch, c_currency)
        def c_no_price(p, pr, calls):
            p.wait_for_timeout(500)
            t = p.inner_text("#bal-received")
            want(pr, "sats", t, "250,000 sats")
            if "$" in t or "CHF" in t: pr.append("no price for that currency: sats only, never dollars instead")
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(400)
            p.evaluate("document.getElementById('fold-currency').open = true"); p.wait_for_timeout(200)
            want(pr, "says why", p.inner_text("#cur-card"), "no recent bitcoin price for CHF")
        ok &= run_case(pw, "Home in your own currency: no price for it means sats only, and Settings says why", currency_handler("chosen", "CHF"), c_no_price)
        def old_server(path, req, calls):
            if path == "/api/v1/admin/status":
                w = {"offchain_sats": 100000, "in_transit_sats": 0}
                return 200, {"checks": [], "counters": {"renewals_waiting": 0, "received_sats_total": 250000, "payments_counted": 3}, "wallet": w, "mode": "live", "usd_per_btc": 67000, "payout_set": True}
            if path == "/api/v1/admin/settlements":
                return 200, []
            return signed_in(path, req, calls)
        def c_old_server(p, pr, calls):
            p.wait_for_timeout(500)
            want(pr, "dollars, as before", p.inner_text("#bal-received"), "250,000 sats ($167.50)")
        ok &= run_case(pw, "Home in your own currency: an older server's answer still shows dollars", old_server, c_old_server)

        # --- Settings -> Your money -> Bitcoin price sources
        src_state = {"active": ["mempool", "blockchain", "kraken", "coinbase", "bullbitcoin"], "custom": False}
        SRC_CHOICES = [
            {"id": "mempool", "label": "mempool.space", "note": "All 7 currencies"},
            {"id": "blockchain", "label": "blockchain.info", "note": "All 7 currencies"},
            {"id": "kraken", "label": "Kraken", "note": "All 7 currencies"},
            {"id": "coinbase", "label": "Coinbase", "note": "All 7 currencies"},
            {"id": "bullbitcoin", "label": "Bull Bitcoin", "note": "USD, EUR, CAD, AUD"},
        ]
        def src_view():
            return {"active": list(src_state["active"]), "custom": src_state["custom"], "min_sources": 2, "choices": SRC_CHOICES}
        def src_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                return 200, {"checks": [], "counters": {}, "wallet": {}, "mode": "live", "usd_per_btc": 90000, "payout_set": True, "price_sources_config": src_view()}
            if path == "/admin/price-sources":
                body = json.loads(req.post_data or "{}")
                if body.get("sources") is None:
                    src_state["active"] = ["mempool", "blockchain", "kraken", "coinbase", "bullbitcoin"]
                    src_state["custom"] = False
                else:
                    src_state["active"] = list(body["sources"])
                    src_state["custom"] = True
                return 200, src_view()
            return signed_in(path, req, calls)
        def c_src(p, pr, calls):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(200)
            want(pr, "summary lists all 5", p.inner_text("#fold-sources summary"), "Using all 5 public price sources")
            p.evaluate("document.getElementById('fold-sources').open = true"); p.wait_for_timeout(200)
            want(pr, "shows Bull Bitcoin note", p.inner_text("#src-card"), "USD, EUR, CAD, AUD")
            for sid in ("blockchain", "kraken", "coinbase", "bullbitcoin"):
                p.uncheck(f'#src-card input[value="{sid}"]')
            p.wait_for_timeout(100)
            if not p.is_disabled("#src-save"): pr.append("Save should be disabled with fewer than 2 sources")
            want(pr, "explains min 2", p.inner_text("#src-msg"), "at least 2")
            p.check('#src-card input[value="bullbitcoin"]')
            p.click("#src-save"); p.wait_for_timeout(300)
            want(pr, "saved note", p.inner_text("#src-msg"), "Saved")
            want(pr, "summary updated to 2 of 5", p.inner_text("#fold-sources summary"), "Using 2 of 5 public price sources")
            p.click("#src-reset"); p.wait_for_timeout(300)
            want(pr, "reset back to 5", p.inner_text("#fold-sources summary"), "Using all 5 public price sources")
        ok &= run_case(pw, "price sources: Settings picks sources with min 2 and resets to all 5", src_handler, c_src)
        def c_milestone(p, pr, calls):
            p.wait_for_timeout(500)
            if p.is_visible("#milestone"): pr.append("the first look celebrates nothing from the past")
            if p.evaluate("localStorage.getItem('ebp-milestone-seen')") != "1000000": pr.append("the first look remembers the milestone reached")
            # As if this browser last saw the first-payment milestone, before the shop crossed a million.
            p.evaluate("localStorage.setItem('ebp-milestone-seen', '1')")
            p.reload(); p.wait_for_timeout(700)
            if not p.is_visible("#milestone"): pr.append("a new milestone is celebrated on Home"); return
            want(pr, "the milestone, in words", p.inner_text("#milestone"), "1,000,000 sats received!")
            if p.locator(".confetti i").count() < 20: pr.append("confetti falls")
            p.click("#milestone-close"); p.wait_for_timeout(200)
            if p.is_visible("#milestone"): pr.append("Nice! puts it away")
            p.reload(); p.wait_for_timeout(700)
            if p.is_visible("#milestone"): pr.append("each milestone is celebrated once")
        ok &= run_case(pw, "Home: a new milestone of money received is celebrated once, never the past", received_handler_for({"renewals_waiting": 0, "received_sats_total": 1234567, "payments_counted": 64, "milestone_sats": 1000000}), c_milestone)
        def backup_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                line = {"id": "backup", "level": "warn", "title": "Your last backup is 23 days old",
                        "detail": "Payments, invoices and settings since then are not in it. Download a fresh one.",
                        "steps": ["Tap this line, or open Settings, Download a backup.", "Type your admin password and tap Download encrypted backup.", "Keep the file somewhere that is not this server: your phone's files, your computer or cloud storage."]}
                return 200, {"checks": [line], "counters": {}, "wallet": {}, "mode": "live", "usd_per_btc": 67000}
            return signed_in(path, req, calls)
        def c_backup(p, pr, calls):
            p.wait_for_timeout(500)
            line = p.locator(".check", has_text="Your last backup is 23 days old")
            if not line.count(): pr.append("Home shows how old the last backup is"); return
            t = line.first.inner_text()
            want(pr, "what to do, in steps", t, "Download encrypted backup")
            want(pr, "the summary counts it", p.inner_text(".hsum"), "1 thing needs a look")
            line.first.click(); p.wait_for_timeout(400)
            if not p.is_visible("#v-set"): pr.append("tapping the line goes to Settings")
            if not p.evaluate("document.getElementById('fold-backup').open"): pr.append("with Download a backup open")
        ok &= run_case(pw, "Home: an old backup is a yellow line that opens Download a backup", backup_handler, c_backup)
        ok &= run_case(pw, "Home: no received line before the first payment", received_handler_for({"renewals_waiting": 0, "received_sats_total": 0, "payments_counted": 0}), c_no_received)
        ok &= run_case(pw, "Home: no received line from an older server that does not send it", received_handler_for({"renewals_waiting": 0}), c_no_received)
        ok &= run_case(pw, "transfers: no waiting line without a renewal", wait_handler_for(True, 0, None), c_nowait)
        ok &= run_case(pw, "transfers: no waiting line without a payout address", wait_handler_for(False, 1, None), c_nowait)

        # A renewal that waits for an Ark round says when the next round starts.
        import datetime, re as _re
        def round_handler_for(at):
            def h(path, req, calls):
                if path == "/api/v1/admin/status":
                    w = {"next_round_at": at} if at else {}
                    return 200, {"checks": [], "counters": {"renewals_waiting": 1}, "wallet": w, "mode": "live", "usd_per_btc": 67000}
                if path == "/api/v1/admin/settlements":
                    if "group=upkeep" in (req.url or ""):
                        return 200, [
                            {"kind": "renew", "amount_sats": 995, "status": "requested", "detail": "asked to renew 1 coins in the Ark server's next round", "destination": None, "created_at": "2026-11-21T09:27:48Z"},
                            {"kind": "renew", "amount_sats": 754, "status": "renewed", "detail": None, "destination": None, "created_at": "2026-11-15T20:06:47Z"},
                        ]
                    return 200, []
                return signed_in(path, req, calls)
            return h
        soon = (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(minutes=37, seconds=30)).strftime("%Y-%m-%dT%H:%M:%SZ")
        def c_round_soon(p, pr, calls):
            p.wait_for_timeout(400)
            p.evaluate("document.getElementById('fold-upkeep').open = true")
            txt = p.inner_text("#upkeep")
            if not _re.search(r"Next round in: (37|38) minutes", txt): pr.append("the waiting renewal should say how many minutes to the next round, saw: " + txt)
            if txt.count("Next round") != 1: pr.append("only the waiting renewal should show it, saw: " + txt)
        ok &= run_case(pw, "a renewal waiting for a round says how long until the next round", round_handler_for(soon), c_round_soon)

        late = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(minutes=2)).strftime("%Y-%m-%dT%H:%M:%SZ")
        def c_round_late(p, pr, calls):
            p.wait_for_timeout(400)
            p.evaluate("document.getElementById('fold-upkeep').open = true")
            want(pr, "a round time in the past", p.inner_text("#upkeep"), "starting any moment now")
        ok &= run_case(pw, "a round time that has just passed says any moment now", round_handler_for(late), c_round_late)

        def c_round_unknown(p, pr, calls):
            p.wait_for_timeout(400)
            p.evaluate("document.getElementById('fold-upkeep').open = true")
            if "Next round" in p.inner_text("#upkeep"): pr.append("no round time known, so nothing should be claimed")
        ok &= run_case(pw, "no round time known: the line is left out", round_handler_for(None), c_round_unknown)
        def off_handler(path, req, calls):
            if path == "/admin/session":
                return 200, {"authenticated": True, "csrf": "tok", "password_set": True, "twofa": True, "paused": False}
            if path == "/admin/2fa/status":
                return 200, {"recovery_left": 10}
            return signed_in(path, req, calls)

        def c_one_off(p, pr, calls):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(300)
            p.evaluate("var d = document.getElementById('twofa-card').closest('details'); if (d) d.open = true;"); p.wait_for_timeout(200)
            card = p.locator("#twofa-card")
            if card.get_by_role("button", name="Turn off app code", exact=True).count() != 1: pr.append("before opening: expected one Turn off app code button")
            card.get_by_role("button", name="Turn off app code", exact=True).click(); p.wait_for_timeout(200)
            names = [b.inner_text() for b in card.locator("button:visible").all()]
            offs = [n for n in names if n.lower().startswith("turn off")]
            if offs != ["Turn off app code"]: pr.append(f"after opening: expected exactly one turn-off button, saw {names}")
            card.get_by_role("button", name="Cancel").click(); p.wait_for_timeout(200)
            if card.get_by_role("button", name="Turn off app code", exact=True).count() != 1 or not card.get_by_role("button", name="Turn off app code", exact=True).is_visible(): pr.append("Cancel should bring the first button back")
            if card.locator("#tf-off-pw").count(): pr.append("Cancel should close the form")

        ok &= run_case(pw, "turning off two-step sign-in shows one Turn off button at a time", off_handler, c_one_off)

        # Home reminder to turn on two-step sign-in: stays on a real-money server after "password only".
        def nudge_handler(mode, twofa, declined):
            def h(path, req, calls):
                if path == "/admin/session":
                    return 200, {"authenticated": True, "csrf": "tok", "password_set": True, "twofa": twofa, "twofa_declined": declined, "paused": False}
                if path == "/api/v1/admin/status":
                    return 200, {"checks": [], "counters": {}, "wallet": {}, "mode": mode, "usd_per_btc": 67000}
                if path == "/admin/2fa/status":
                    return 200, {"recovery_left": 10}
                return None
            return h

        def c_nudge_live(p, pr, calls):
            if not p.is_visible("#twofa-prompt"): pr.append("the reminder should show on Home"); return
            t = p.inner_text("#twofa-prompt")
            want(pr, "title", t, "Only your password protects this server")
            want(pr, "says real money", t, "real money")
            want(pr, "mentions the 24-hour wait", t, "24 hours")
            if "skip" in t.lower(): pr.append("the reminder has no Skip button: they already chose once")
            names = [b.inner_text() for b in p.locator("#twofa-prompt button").all()]
            if names != ["Turn on two-step sign-in"]: pr.append(f"expected one button, saw {names}")
            p.get_by_role("button", name="Turn on two-step sign-in").click(); p.wait_for_timeout(300)
            if not p.is_visible("#twofa-card"): pr.append("the button should open the two-step form in Settings")
            if count(calls, "POST", "/admin/2fa/skip"): pr.append("nothing may be skipped or changed by this button")

        def c_nudge_hidden(p, pr, calls):
            if p.is_visible("#twofa-prompt"): pr.append("no reminder here: " + p.inner_text("#twofa-prompt")[:80])

        def c_nudge_first(p, pr, calls):
            if not p.is_visible("#twofa-prompt"): pr.append("the first-time offer should show"); return
            want(pr, "first-time offer", p.inner_text("#twofa-prompt"), "Add a second lock")
            if not p.get_by_role("button", name="Skip, use password only").count(): pr.append("the first-time offer keeps its Skip button")

        ok &= run_case(pw, "Home: real-money server that skipped two-step sign-in keeps a calm reminder with one button", nudge_handler("live", False, True), c_nudge_live)
        ok &= run_case(pw, "Home: a test server that skipped two-step sign-in is left alone", nudge_handler("test", False, True), c_nudge_hidden)
        ok &= run_case(pw, "Home: two-step sign-in on, no reminder even on real money", nudge_handler("live", True, False), c_nudge_hidden)
        ok &= run_case(pw, "Home: real-money first visit still shows the first-time offer with Skip", nudge_handler("live", False, False), c_nudge_first)

        ok &= run_case(pw, "destructive buttons ask in the page first, and nothing happens until confirmed", hooks_handler, c_confirms)

        # ---- passkeys (beta) in the two-step card
        KEY = {"id": 1, "name": "Bitwarden on my laptop", "synced": True, "created_at": 1700000000, "last_used_at": None}
        OPTIONS = {"challenge": "AAAA", "rp": {"id": "pay.example.com", "name": "Easy Bitcoin Payments"},
                   "user": {"id": "AAAA", "name": "Shop", "displayName": "Shop"}, "pubKeyCredParams": [{"type": "public-key", "alg": -7}],
                   "timeout": 120000, "attestation": "none", "authenticatorSelection": {"userVerification": "preferred"}, "excludeCredentials": []}

        GET_OPTIONS = {"challenge": "AAAA", "rpId": "pay.example.com", "timeout": 120000, "userVerification": "preferred",
                       "allowCredentials": [{"type": "public-key", "id": "AAAA"}]}

        def passkey_handler(keys, unavailable=None, twofa=True):
            cur = list(keys)

            def h(path, req, calls):
                if path == "/admin/session":
                    return 200, {"authenticated": True, "csrf": "tok", "password_set": True, "twofa": twofa, "paused": False, "passkeys": bool(cur)}
                if path == "/admin/2fa/status":
                    return 200, {"enabled": twofa, "recovery_left": 9, "passkeys": len(cur)}
                if path == "/admin/passkeys/status":
                    return 200, {"two_step_on": twofa, "passkeys": cur, "max": 10, "unavailable": unavailable}
                if path == "/admin/passkeys/begin":
                    return 200, {"options": OPTIONS}
                if path == "/admin/passkeys/stepup/begin":
                    return 200, {"options": GET_OPTIONS}
                if path == "/admin/passkeys/stepup/finish":
                    return 200, {"ticket": "TICKET123"}
                if path == "/admin/passkeys/disable":
                    cur.clear()
                    return 200, {"passkeys": []}
                return signed_in(path, req, calls)
            return h

        def open_settings(p):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(300)
            p.evaluate("var d = document.getElementById('twofa-card').closest('details'); if (d) d.open = true;"); p.wait_for_timeout(300)

        def c_pk_list(p, pr, calls):
            open_settings(p)
            card = p.locator("#twofa-card"); txt = card.inner_text()
            for w in ("Authenticator app code", "Passkeys (beta)", "Bitwarden on my laptop", "kept in a password manager", "not used yet",
                      "What is the difference?", "To turn the app code off, first turn off your passkeys"):
                want(pr, "card shows", txt, w)
            for b in ("Turn off app code", "Add a passkey", "Turn off passkeys", "Remove"):
                if card.get_by_role("button", name=b, exact=True).count() != 1: pr.append(f"expected one '{b}' button")
            # Remove has room: one line, under the passkey's text, not squeezed beside it.
            rm = card.get_by_role("button", name="Remove", exact=True).bounding_box()
            line = p.locator(".pkrow > span").first.bounding_box()
            if rm["height"] > 50: pr.append(f"the Remove button text wraps (height {rm['height']:.0f}px)")
            if rm["y"] < line["y"] + line["height"] - 1: pr.append("the Remove button should sit under the passkey's text")
            if rm["width"] < 60: pr.append(f"the Remove button is cramped (width {rm['width']:.0f}px)")
            card.get_by_role("button", name="Turn off passkeys", exact=True).click(); p.wait_for_timeout(200)
            if not p.is_visible("#pk-pw") or not p.is_visible("#pk-code"): pr.append("turning passkeys off asks for the password and a code")
            want(pr, "explains what stays", p.inner_text("#pk-box"), "Your app code stays on")
            card.get_by_role("button", name="Cancel", exact=True).last.click(); p.wait_for_timeout(200)
            card.get_by_role("button", name="Remove", exact=True).click(); p.wait_for_timeout(200)
            want(pr, "remove names the passkey", p.inner_text("#pk-box"), "Remove Bitwarden on my laptop?")
            if p.is_visible("#pk-name"): pr.append("removing does not ask for a name")
            card.get_by_role("button", name="Cancel", exact=True).last.click(); p.wait_for_timeout(200)
            want(pr, "list comes back", p.inner_text("#pk-box"), "Bitwarden on my laptop")

        ok &= run_case(pw, "passkeys: the list, both turn-off choices and the remove form", passkey_handler([KEY]), c_pk_list)

        def c_pk_add(p, pr, calls):
            open_settings(p)
            card = p.locator("#twofa-card")
            card.get_by_role("button", name="Add a passkey", exact=True).click(); p.wait_for_timeout(200)
            for i in ("#pk-pw", "#pk-code", "#pk-name"):
                if not p.is_visible(i): pr.append(f"the add form needs {i}")
            p.fill("#pk-pw", "a good long password"); p.fill("#pk-code", "123456"); p.fill("#pk-name", "My phone")
            card.get_by_role("button", name="Add passkey", exact=True).click(); p.wait_for_timeout(500)
            if count(calls, "POST", "/admin/passkeys/begin") != 1: pr.append("adding should ask the server to begin once")
            if count(calls, "POST", "/admin/passkeys/finish"): pr.append("a cancelled prompt must not save anything")
            want(pr, "cancelled prompt message", p.inner_text("#pk-msg"), "cancelled or timed out")
            if not card.get_by_role("button", name="Add passkey", exact=True).is_enabled(): pr.append("the button should work again after a cancelled prompt")

        ok &= run_case(pw, "passkeys: a cancelled browser prompt says so and saves nothing", passkey_handler([]), c_pk_add)

        def c_pk_none(p, pr, calls):
            open_settings(p)
            card = p.locator("#twofa-card"); txt = card.inner_text()
            want(pr, "empty state", txt, "None yet")
            if card.get_by_role("button", name="Turn off passkeys", exact=True).count(): pr.append("nothing to turn off yet")
            if card.get_by_role("button", name="Add a passkey", exact=True).count() != 1: pr.append("one Add a passkey button")
            if p.is_visible("#twofa-card .hidden"): pr.append("hidden note should stay hidden with no passkeys")

        ok &= run_case(pw, "passkeys: none yet offers only Add", passkey_handler([]), c_pk_none)

        def c_pk_unavailable(p, pr, calls):
            open_settings(p)
            txt = p.locator("#twofa-card").inner_text()
            want(pr, "reason", txt, "cannot be used on this server's address")
            want(pr, "reason detail", txt, "web address with a name")
            if p.locator("#twofa-card").get_by_role("button", name="Add a passkey").count(): pr.append("no Add button when passkeys cannot work here")

        ok &= run_case(pw, "passkeys: a server address that cannot hold them says why", passkey_handler([], unavailable="Passkeys need this server to have a web address with a name"), c_pk_unavailable)

        def c_pk_off_state(p, pr, calls):
            open_settings(p)
            txt = p.locator("#twofa-card").inner_text()
            want(pr, "tells when passkeys come", txt, "once the app code is on")
            if p.locator("#pk-box").count(): pr.append("no passkey section while the app code is off")

        ok &= run_case(pw, "passkeys: not offered until the app code is on", passkey_handler([], twofa=False), c_pk_off_state)

        def c_pk_stepup(p, pr, calls):
            open_settings(p)
            card = p.locator("#twofa-card")
            card.get_by_role("button", name="Turn off passkeys", exact=True).click(); p.wait_for_timeout(200)
            if card.get_by_role("button", name="Use a passkey instead").count() != 1: pr.append("the code box should offer a passkey")
            card.get_by_role("button", name="Use a passkey instead").click(); p.wait_for_timeout(500)
            if count(calls, "POST", "/admin/passkeys/stepup/begin") != 1 or count(calls, "POST", "/admin/passkeys/stepup/finish") != 1:
                pr.append("approving should ask the server to begin and finish once")
            fin = [c for c in calls if c[1] == "/admin/passkeys/stepup/finish"]
            if fin:
                for k in ("challenge", "client_data_json", "authenticator_data", "signature", '"id":"AAAA"'):
                    if k not in (fin[0][2] or ""): pr.append(f"finish body lacks {k}")
            want(pr, "approved note", card.inner_text(), "Passkey approved")
            if p.get_attribute("#pk-code", "type") != "password": pr.append("the ticket should be hidden as dots")
            p.fill("#pk-pw", "a good long password")
            card.get_by_role("button", name="Turn off passkeys", exact=True).last.click(); p.wait_for_timeout(400)
            sent = [c for c in calls if c[1] == "/admin/passkeys/disable"]
            if len(sent) != 1 or '"code":"pk:TICKET123"' not in (sent[0][2] or ""): pr.append(f"the action should carry the ticket as its code, saw {sent}")
            if p.locator("#pk-code").count(): pr.append("the form should be gone after turning passkeys off")
            if p.locator(".pkuse").count(): pr.append("no passkeys left, so no passkey buttons")

        ok &= run_case(pw, "passkeys: a code box offers a passkey and sends its ticket in place of a code", passkey_handler([KEY]), c_pk_stepup)

        def c_pk_typing(p, pr, calls):
            open_settings(p)
            card = p.locator("#twofa-card")
            card.get_by_role("button", name="Turn off passkeys", exact=True).click(); p.wait_for_timeout(200)
            card.get_by_role("button", name="Use a passkey instead").click(); p.wait_for_timeout(400)
            # A visible way back to an app code: always a hint, and a button once a passkey approved.
            want(pr, "hint", card.inner_text(), "Passkey not working? Type the 6-digit code from your authenticator app")
            if not card.get_by_role("button", name="Use an app code instead").is_visible(): pr.append("after approving, a 'Use an app code instead' button must show")
            card.get_by_role("button", name="Use an app code instead").click(); p.wait_for_timeout(100)
            if p.input_value("#pk-code") != "": pr.append("'Use an app code instead' must empty the box")
            if p.get_attribute("#pk-code", "type") == "password": pr.append("'Use an app code instead' gives a normal code box back")
            if p.is_visible("#twofa-card .pknote"): pr.append("the approved note goes with the approval")
            if card.get_by_role("button", name="Use an app code instead").is_visible(): pr.append("the switch button hides once it has been used")
            card.get_by_role("button", name="Use a passkey instead").click(); p.wait_for_timeout(400)
            p.click("#pk-code"); p.keyboard.type("1"); p.wait_for_timeout(100)
            if card.get_by_role("button", name="Use an app code instead").is_visible(): pr.append("typing a code hides the switch button too")
            if p.get_attribute("#pk-code", "type") == "password": pr.append("typing over an approval should show the box as a normal code box again")
            if p.is_visible("#twofa-card .pknote"): pr.append("the approved note should go when the user types a code instead")
            p.evaluate("window.__pkCancel = true")
            p.fill("#pk-code", "")
            card.get_by_role("button", name="Use a passkey instead").click(); p.wait_for_timeout(400)
            want(pr, "cancel message", card.inner_text(), "cancelled or timed out")
            if p.input_value("#pk-code") != "": pr.append("a cancelled passkey must leave the box empty")

        ok &= run_case(pw, "passkeys: typing a code replaces an approval, and a cancelled prompt leaves the box empty", passkey_handler([KEY]), c_pk_typing)

        def login_pk_handler(offer):
            def h(path, req, calls):
                if path == "/admin/session":
                    return 200, {"authenticated": False, "password_set": True}
                if path == "/admin/login":
                    return 200, {"code_required": True, "passkey": GET_OPTIONS if offer else None}
                if path == "/admin/login/passkey":
                    return 200, {"authenticated": True, "csrf": "tok"}
                return signed_in(path, req, calls)
            return h

        def c_login_pk(p, pr, calls):
            p.fill("#pw", "a good long password"); p.click("#login-btn"); p.wait_for_timeout(400)
            if not p.is_visible("#code-box"): pr.append("the code box should show")
            if not p.is_visible("#login-pk-btn"): pr.append("a passkey button should show under the code box")
            p.click("#login-pk-btn"); p.wait_for_timeout(600)
            sent = [c for c in calls if c[1] == "/admin/login/passkey"]
            if len(sent) != 1 or "client_data_json" not in (sent[0][2] or ""): pr.append(f"the passkey answer should be sent once, saw {sent}")
            if p.is_visible("#v-login"): pr.append("should be signed in")
            if p.is_visible("#login-pk-btn"): pr.append("the passkey button should be gone once signed in")

        ok &= run_case(pw, "sign-in: a passkey can stand in for the code", login_pk_handler(True), c_login_pk)

        def c_login_no_pk(p, pr, calls):
            p.fill("#pw", "a good long password"); p.click("#login-btn"); p.wait_for_timeout(400)
            if not p.is_visible("#code-box"): pr.append("the code box should show")
            if p.is_visible("#login-pk-btn"): pr.append("no passkeys, so no passkey button")

        ok &= run_case(pw, "sign-in: no passkey button when there are no passkeys", login_pk_handler(False), c_login_no_pk)

        def c_login_pk_cancel(p, pr, calls):
            p.evaluate("window.__pkCancel = true")
            p.fill("#pw", "a good long password"); p.click("#login-btn"); p.wait_for_timeout(400)
            p.click("#login-pk-btn"); p.wait_for_timeout(500)
            want(pr, "cancel text", p.inner_text("#login-err"), "cancelled or timed out")
            if count(calls, "POST", "/admin/login/passkey"): pr.append("nothing is sent when the prompt is cancelled")
            if not p.is_visible("#code-box"): pr.append("the code box should stay so a code can be typed")
            if not p.is_enabled("#login-pk-btn"): pr.append("the passkey button should work again")

        ok &= run_case(pw, "sign-in: a cancelled passkey prompt says so and lets the user type a code", login_pk_handler(True), c_login_pk_cancel)

        def pw_handler(path, req, calls):
            if path == "/admin/password":
                return 200, {}
            if path == "/admin/logout":
                return 200, {}
            return signed_in(path, req, calls)

        def c_pw(p, pr, calls):
            p.click('#tabs button[data-v="set"]')
            p.evaluate("document.querySelectorAll('#v-set details.fold').forEach(function(d){d.open=true})")
            p.fill("#pw-cur", "old"); p.fill("#pw-new", "new password that is long enough")
            p.click("#pw-save"); p.wait_for_timeout(300)
            if not p.is_visible("#v-login"): pr.append("should go back to sign-in")
            want(pr, "says it worked", p.inner_text("#login-note"), "Password changed. Sign in with your new password.")

        def c_logout(p, pr, calls):
            p.click("#logout"); p.wait_for_timeout(300)
            if p.is_visible("#login-note"): pr.append("signing out must not claim the password changed")

        ok &= run_case(pw, "password changed: the sign-in screen says so", pw_handler, c_pw)
        ok &= run_case(pw, "plain sign-out shows no password message", pw_handler, c_logout)

        def login_handler(path, req, calls):
            if path == "/admin/session":
                return 200, {"authenticated": False, "password_set": True}
            return None

        def c_forgot(p, pr, calls):
            t = p.inner_text("#v-login")
            want(pr, "forgot heading", t, "Forgot your password?")
            want(pr, "names the place", t, "payment server's Console")
            href = p.get_attribute("#forgot-link", "href") or ""
            if "IF_SOMETHING_LOOKS_WRONG.md#2-" not in href: pr.append(f"link should reach the reset guide section, saw {href}")
            if p.get_attribute("#forgot-link", "target") != "_blank" or "noopener" not in (p.get_attribute("#forgot-link", "rel") or ""): pr.append("link should open safely in a new tab")
            p.fill("#pw", "wrong"); p.click("#login-btn"); p.wait_for_timeout(300)
            if p.get_attribute("#login-err", "role") != "alert": pr.append("login error should be announced")

        ok &= run_case(pw, "sign-in screen: Forgot your password? with a real link, errors announced", login_handler, c_forgot)

        # cards that cannot load say so and retry
        state = {"n": 0}

        def retry_handler(path, req, calls):
            if path in ("/api/v1/admin/version", "/admin/reconcile/status", "/admin/alerts/status"):
                if calls.count(calls[-1]) == 1 and not state.get(path):
                    state[path] = True
                    return 500, {"error": {"message": "nope"}}
                if path == "/api/v1/admin/version":
                    return 200, {"current": "0.2.0-rc2", "update_available": False}
                if path == "/admin/reconcile/status":
                    return 200, {"paid_orders": 1, "swept_sats": 500, "due": True, "days": 7, "paid_sats": 600, "last_checked_at": None}
                return 200, {"state": "undecided"}
            return signed_in(path, req, calls)

        def c_retry(p, pr, calls):
            for sel, text in (("#update", "We couldn't check for updates."), ("#recon", "We couldn't load your weekly wallet check."), ("#phone-home", "We couldn't check your alert settings.")):
                want(pr, sel + " message", p.inner_text(sel), text)
                if not p.is_visible(sel + " button"): pr.append(sel + " needs a Try again button")
            p.click("#update button"); p.click("#recon button"); p.click("#phone-home button"); p.wait_for_timeout(400)
            if "couldn't" in p.inner_text("#update").lower(): pr.append("updates card should recover after Try again")
            want(pr, "backup card recovers", p.inner_text("#recon"), "weekly wallet check")

        ok &= run_case(pw, "cards that fail to load say so and offer Try again", retry_handler, c_retry)

        def err_handler(path, req, calls):
            if path == "/api/v1/stores/webhook":
                return 500, {}
            return signed_in(path, req, calls)

        def c_docs(p, pr, calls):
            p.click('#tabs button[data-v="hooks"]')
            p.click("#fold-woo-shop > summary")
            p.fill("#hook-url", "https://shop.example/x"); p.fill("#hook-pw", "a good long password"); p.click("#hook-save"); p.wait_for_timeout(300)
            a = p.locator("#hook-msg a")
            if a.count() != 1: pr.append("the server-problem message should contain a link to Known issues")
            else:
                if "KNOWN_ISSUES.md" not in (a.get_attribute("href") or ""): pr.append("wrong link target")
            if p.get_attribute("#hook-msg", "role") != "alert": pr.append("problem messages should be announced")

        ok &= run_case(pw, "server-problem message links to Known issues and is announced", err_handler, c_docs)

        # ---- Emergency withdrawal: fee money and why Start is grey ----
        TB = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"
        ARK = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"

        def exit_handler(mode="test", confirmed=0, pending=0, needed=894):
            def h(path, req, calls):
                if path == "/api/v1/admin/status":
                    return 200, {"checks": [], "counters": {}, "wallet": {}, "mode": mode, "usd_per_btc": 67000}
                if path == "/admin/exit/status":
                    return 200, {"min_exit_sats": 50000, "ark_sats": 500000, "fee": {"broadcast_sat": 894, "claim_sat": 28, "total_sat": 922, "txs_to_broadcast": 3},
                                 "onchain_confirmed_sats": confirmed, "onchain_pending_sats": pending, "deposit_needed_sats": needed, "deadline": 1900000000,
                                 "asp_connected": True, "two_step_on": True, "allowed": True, "refusal": None, "in_progress_since": None, "live": [],
                                 "claimable": False, "destination": None, "opted_in": True, "reserve_floor_sats": 5000}
                if path == "/admin/exit/deposit-address":
                    return 200, {"address": TB}
                return signed_in(path, req, calls)
            return h

        def open_exit(p):
            p.click('#tabs button[data-v="set"]')
            p.evaluate("document.querySelectorAll('#v-set details.fold').forEach(function(d){d.open=true})")
            p.evaluate("document.getElementById('ex-box').open = true")
            p.wait_for_timeout(700)

        def c_short(p, pr, calls):
            open_exit(p)
            want(pr, "needs line", p.inner_text("#ex-fee-rows"), "Fee money the server needs")
            want(pr, "needed amount", p.inner_text("#ex-fee-rows"), "894")
            want(pr, "what is there now", p.inner_text("#ex-fee-rows"), "On the server now (confirmed)")
            want(pr, "still to send", p.inner_text("#ex-fee-rows"), "Still to send")
            want(pr, "verdict says not enough", p.inner_text("#ex-fee-verdict"), "Not enough yet: send at least")
            want(pr, "address shows without a click", p.inner_text("#ex-addr"), TB)
            if not p.is_visible("#ex-qr img"): pr.append("the QR code for the deposit address should show")
            want(pr, "says it is not an Ark address", p.inner_text("#ex-addr-box"), "not an Ark address")
            if count(calls, "POST", "/admin/exit/deposit-address") != 1: pr.append("the address should be fetched once, not on every refresh")
            want(pr, "grey explained up front", p.inner_text("#ex-checks"), "grey until these are done (5 to go)")
            want(pr, "fee money is the first reason", p.inner_text("#ex-checks"), "send at least 894 sats")
            p.fill("#ex-dest", ARK)
            want(pr, "Ark address caught as you type", p.inner_text("#ex-dest-note"), "That is an Ark address")
            want(pr, "and listed as a reason", p.inner_text("#ex-checks"), "That is an Ark address")
            p.fill("#ex-dest", "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4")
            want(pr, "real address on play money", p.inner_text("#ex-dest-note"), "real-Bitcoin address, but this server uses play money")
            p.fill("#ex-dest", "not an address")
            want(pr, "nonsense caught", p.inner_text("#ex-dest-note"), "does not look like a Bitcoin address")
            p.fill("#ex-dest", TB)
            want(pr, "good address accepted", p.inner_text("#ex-dest-note"), "Looks like a regular Bitcoin address")
            p.fill("#ex-pw", "correct horse battery staple"); p.fill("#ex-code", "123456"); p.check("#ex-ok")
            if not p.is_disabled("#ex-start"): pr.append("Start must stay grey while the fee money is missing")
            want(pr, "one reason left, and it is the fee money", p.inner_text("#ex-checks"), "(1 to go)")
            want(pr, "reason names the amount", p.inner_text("#ex-checks"), "\u2717 Fee money: send at least 894 sats")

        ok &= run_case(pw, "emergency withdrawal: fee money amounts, deposit address, and why Start is grey", exit_handler(), c_short)

        # Slow wallet answer: the section says it is checking, then shows its rows.
        def slow_exit_handler(path, req, calls):
            if path == "/admin/exit/status":
                import time; time.sleep(1.5)
            return exit_handler()(path, req, calls)
        def c_slow_exit(p, pr, calls):
            p.click('#tabs button[data-v="set"]')
            p.evaluate("document.getElementById('ex-box').open = true")
            p.wait_for_timeout(100)
            # Settings fetched the status ahead of time (exactly one call so far, plus none on open).
            n = len([c for c in calls if c[1] == "/admin/exit/status"])
            if n < 1: pr.append("the emergency status should be asked as soon as Settings opens")
            p.wait_for_timeout(3000)
            if not p.is_hidden("#ex-loading"): pr.append("the checking line should go away once the answer arrives")
            if p.is_hidden("#ex-left-box") and p.is_hidden("#ex-start-fold"): pr.append("the rows should be listed after the answer")
        ok &= run_case(pw, "emergency section: a slow wallet answer is prefetched and shows a checking line", slow_exit_handler, c_slow_exit)

        def c_enough(p, pr, calls):
            open_exit(p)
            want(pr, "verdict says enough", p.inner_text("#ex-fee-verdict"), "Enough")
            if p.is_visible("#ex-addr-box"): pr.append("no deposit address is needed once the fee money is there")
            p.fill("#ex-dest", TB); p.fill("#ex-pw", "correct horse battery staple"); p.fill("#ex-code", "123456")
            if not p.is_disabled("#ex-start"): pr.append("Start must wait for the tick-box")
            want(pr, "tick-box is the one reason", p.inner_text("#ex-checks"), "Tick the box above the button")
            p.check("#ex-ok")
            if p.is_disabled("#ex-start"): pr.append("Start should be enabled when everything is done")
            want(pr, "ready message", p.inner_text("#ex-checks"), "Everything is ready")

        ok &= run_case(pw, "emergency withdrawal: enough fee money, Start turns on only when everything is done", exit_handler(confirmed=1200, needed=0), c_enough)

        def c_wait(p, pr, calls):
            open_exit(p)
            want(pr, "waiting row", p.inner_text("#ex-fee-rows"), "Sent, waiting for 1 confirmation")
            want(pr, "verdict says waiting, not missing", p.inner_text("#ex-fee-verdict"), "waiting for 1 confirmation")
            want(pr, "checklist says waiting", p.inner_text("#ex-checks"), "waiting for 1 confirmation")

        def fundable_handler():
            base = exit_handler(confirmed=1500, needed=0)
            def h(path, req, calls):
                if path == "/admin/exit/status":
                    code, body = base(path, req, calls)
                    body["fundable"] = False
                    return code, body
                return base(path, req, calls)
            return h

        def c_unfundable(p, pr, calls):
            open_exit(p)
            p.fill("#ex-dest", TB); p.fill("#ex-pw", "pw"); p.fill("#ex-code", "123456"); p.check("#ex-ok")
            want(pr, "says the wallet does not count it", p.inner_text("#ex-fee-verdict"), "Not usable yet")
            want(pr, "checklist says so", p.inner_text("#ex-checks"), "does not count it as usable")
            if not p.is_disabled("#ex-start"): pr.append("Start must stay grey while the wallet says it cannot fund the withdrawal")

        ok &= run_case(pw, "emergency withdrawal: the wallet's own cannot-fund warning keeps Start grey", fundable_handler(), c_unfundable)

        ok &= run_case(pw, "emergency withdrawal: money sent but not confirmed yet says so", exit_handler(confirmed=0, pending=900, needed=894), c_wait)

        def c_live(p, pr, calls):
            open_exit(p)
            p.fill("#ex-dest", TB)
            want(pr, "test address on real money", p.inner_text("#ex-dest-note"), "test-network address, but this server uses real Bitcoin")
            want(pr, "tells them what to use", p.inner_text("#ex-dest-note"), "bc1")
            p.fill("#ex-dest", "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4")
            want(pr, "real address accepted on real money", p.inner_text("#ex-dest-note"), "Looks like a regular Bitcoin address")

        ok &= run_case(pw, "emergency withdrawal: on a real-money page a test address is caught", exit_handler(mode="live"), c_live)

        def unpriceable_handler():
            base = exit_handler()
            def h(path, req, calls):
                if path == "/admin/exit/status":
                    return 200, {"min_exit_sats": 50000, "ark_sats": 500000, "fee": None, "onchain_confirmed_sats": 0, "onchain_pending_sats": 0,
                                 "deposit_needed_sats": None, "deadline": 1900000000, "asp_connected": True, "two_step_on": True, "allowed": False,
                                 "refusal": "The wallet cannot work out the fee yet for some of your coins. This page asks the server to refresh them automatically.",
                                 "unpriceable": True, "preparing_since": None, "in_progress_since": None, "live": [], "claimable": False, "destination": None, "opted_in": True, "reserve_floor_sats": 5000}
                if path == "/admin/exit/prepare":
                    return 200, {"started": True}
                return base(path, req, calls)
            return h

        def c_unpriceable(p, pr, calls):
            open_exit(p)
            p.wait_for_timeout(3500)  # the page re-reads after asking for the refresh
            want(pr, "says why the fee is missing", p.inner_text("#ex-refusal"), "cannot work out the fee yet")
            want(pr, "hover explains more", p.get_attribute("#ex-refusal", "title") or "", "Lightning")
            if count(calls, "POST", "/admin/exit/prepare") != 1: pr.append("the refresh should be asked for once by itself, not on every refresh of the page")
            if not p.is_disabled("#ex-start"): pr.append("Start must stay grey while the fee cannot be worked out")

        ok &= run_case(pw, "emergency withdrawal: unpriceable coins are refreshed automatically, with a hover explanation", unpriceable_handler(), c_unpriceable)

        def preset_handler(switched_off=False, mode="test", confirmed=0, pending=0, target=5000):
            base = exit_handler(mode=mode)
            def h(path, req, calls):
                if path == "/admin/exit/status":
                    return 200, {"min_exit_sats": 50000, "ark_sats": 5000, "fee": {"broadcast_sat": 300, "claim_sat": 50, "total_sat": 350, "txs_to_broadcast": 1},
                                 "onchain_confirmed_sats": confirmed, "onchain_pending_sats": pending, "deposit_needed_sats": 0, "deadline": 1900000000,
                                 "asp_connected": True, "two_step_on": True, "allowed": False, "refusal": "Not worth it right now.", "unpriceable": False,
                                 "switched_off": switched_off, "reserve_min_sats": 1500, "reserve_floor_sats": 5000, "reserve_target_sats": target, "reserve_high_sats": 10000, "opted_in": True, "in_progress_since": None, "live": [], "claimable": False, "destination": None}
                return base(path, req, calls)
            return h

        def c_preset(p, pr, calls):
            open_exit(p)
            want(pr, "heading", p.inner_text("#ex-deposit"), "Keep fee money on the server")
            rows = p.inner_text("#ex-fee-rows")
            want(pr, "on the server", rows, "On the server now")
            want(pr, "still to send, the recommended amount", rows, "5,000")
            want(pr, "still to send", rows, "Still to send")
            for gone in ("The server keeps at least", "Recommended", "10,000"):
                if gone in rows: pr.append("only what matters is shown, not: " + gone)
            want(pr, "asks for the amount, plainly", p.inner_text("#ex-fee-verdict"), "Please send 5,000")
            want(pr, "address shows", p.inner_text("#ex-addr"), TB)
            if p.inner_text("#ex-deposit-need").strip(): pr.append("no extra explanation paragraph")
            if not p.is_disabled("#ex-start") if p.is_visible("#ex-start") else False: pr.append("Start must stay grey")

        ok &= run_case(pw, "emergency withdrawal: while on, the server asks for 5,000 sats of fee money", preset_handler(), c_preset)

        def c_preset_done(p, pr, calls):
            open_exit(p)
            want(pr, "done", p.inner_text("#ex-fee-verdict"), "Set aside")
            if p.is_visible("#ex-addr-box"): pr.append("no address needed once it is set aside")
            if count(calls, "POST", "/admin/exit/deposit-address") != 0: pr.append("no address should be fetched when none is needed")
            # The fee-money block shows only what matters: on the server, still to send, the verdict.
            fee = p.inner_text("#ex-deposit")
            for gone in ("The server keeps at least", "Recommended", "Why?"):
                if gone in fee: pr.append("the fee-money block should not show: " + gone)
            want(pr, "on the server row", fee, "On the server now")
            want(pr, "still to send row", fee, "Still to send")
            # The row is listed from the start; at the floor there is nothing to take back.
            if not p.is_visible("#ex-left-box"): pr.append("the take-back row should be listed while it is on")
            want(pr, "nothing to take back, said plainly", p.inner_text("#ex-left-box"), "nothing above that to take back")
            if not p.is_disabled("#ex-left"): pr.append("the take-back button should be off with nothing above the floor")

        ok &= run_case(pw, "emergency withdrawal: fee money already set aside", preset_handler(confirmed=5000), c_preset_done)

        def c_preset_min(p, pr, calls):
            open_exit(p)
            want(pr, "asks only for the difference", p.inner_text("#ex-fee-verdict"), "Please send 2,000")

        ok &= run_case(pw, "emergency withdrawal: above the 5,000 floor but below the recommendation", preset_handler(confirmed=6000, target=8000), c_preset_min)

        def c_preset_below(p, pr, calls):
            open_exit(p)
            want(pr, "asks for the rest", p.inner_text("#ex-fee-verdict"), "Please send 3,000")
            want(pr, "state line warns", p.inner_text("#exo-state"), "please add")

        ok &= run_case(pw, "emergency withdrawal: below the 5,000 floor asks for the rest", preset_handler(confirmed=2000), c_preset_below)

        def c_off(p, pr, calls):
            open_exit(p)
            if p.is_visible("#ex-deposit"): pr.append("no fee-money prompt where the withdrawal is switched off")

        ok &= run_case(pw, "emergency withdrawal: switched off on real money shows no fee-money prompt", preset_handler(switched_off=True, mode="live"), c_off)

        # ---- the emergency withdrawal is opt-in; what is kept; the send minimum with its hard floors
        def pay_view(kind="ark", **over):
            d = {"address": ARK if kind == "ark" else TB, "kind": kind,
                 "sweep_min_sats": 1500 if kind == "ark" else 50000, "sweep_min_floor_sats": 1500 if kind == "ark" else 50000,
                 "sweep_min_is_custom": False, "ark_min_floor_sats": 1500, "onchain_min_floor_sats": 50000,
                 "exit_opted_in": False, "exit_min_sats": 50000, "small_coin_sats": 1300, "live": False, "set_by_server_config": False}
            d.update(over)
            return d

        def pay_handler(kind="ark", opted=False, two_step=True, confirmed=0, running=False, **over):
            base = exit_handler(confirmed=confirmed, needed=0)
            def h(path, req, calls):
                if path == "/api/v1/payout":
                    return 200, pay_view(kind, exit_opted_in=opted, **over)
                if path == "/admin/payout/min":
                    b = json.loads(req.post_data)
                    return 200, pay_view(kind, sweep_min_sats=b["min_sats"] or (1500 if kind == "ark" else 50000), sweep_min_is_custom=b["min_sats"] is not None)
                if path == "/admin/exit/optin":
                    b = json.loads(req.post_data)
                    return 200, {"opted_in": b["on"], "message": "Turned on." if b["on"] else "Turned off."}
                if path == "/admin/exit/status":
                    code, body = base(path, req, calls)
                    body["opted_in"] = opted
                    body["two_step_on"] = two_step
                    if running:
                        body["in_progress_since"] = 1900000000 - 3600
                        body["live"] = [{"vtxo_id": "abcdef0123456789", "state": "processing", "words": "sending its transactions"}]
                    return code, body
                return base(path, req, calls)
            return h

        def open_payout(p):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(300)
            p.evaluate("document.getElementById('fold-payout').open = true; document.getElementById('fold-when').open = true; document.getElementById('fold-send-now').open = true"); p.wait_for_timeout(500)

        def posted(calls, path):
            return json.loads([c for c in calls if c[1] == path][-1][2])

        def c_min_ark(p, pr, calls):
            open_payout(p)
            if not p.is_visible("#min-box"): pr.append("the send-minimum box should show")
            for w in ("at least 1,500 sats", "(the default, which is also the lowest we allow)", "sends all of the money"):
                want(pr, "now line", p.inner_text("#min-now"), w)
            want(pr, "why line", p.inner_text("#min-why"), "1,500 sats is the lowest to ensure reliability.")
            if "Why 1,500" in p.inner_text("#min-why") or "all of it at once" in p.inner_text("#min-why"): pr.append("the long explanation is gone")
            want(pr, "manual note", p.inner_text("#sweep-box"), "under 1,300 sats")
            if p.is_visible("#min-reset"): pr.append("no reset button on the default")
            # Under the floor: refused on the page with a plain reason, nothing is sent.
            # Typed and Save clicked straight away (the box loses focus on that click: nothing
            # may move the button from under it).
            p.fill("#min-pw", "pw"); p.fill("#min-new", "1000"); p.click("#min-go"); p.wait_for_timeout(400)
            for w in ("1,000 sats is lower than the smallest amount we allow", "1,500 sats", "get stuck", "Please type 1,500 sats or more"):
                want(pr, "floor refusal", p.inner_text("#min-msg"), w)
            if count(calls, "POST", "/admin/payout/min"): pr.append("nothing is sent under the floor")
            p.fill("#min-new", "1499"); p.wait_for_timeout(1000)
            want(pr, "explained while typing", p.inner_text("#min-usd"), "lower than the smallest amount we allow")
            # Exactly the floor and above save, as the Ark kind.
            p.fill("#min-new", "3000"); p.wait_for_timeout(1000)
            if p.inner_text("#min-usd"): pr.append("an allowed Ark amount must not warn")
            p.click("#min-go"); p.wait_for_timeout(500)
            b = posted(calls, "/admin/payout/min")
            if b.get("kind") != "ark" or b.get("min_sats") != 3000 or b.get("admin_password") != "pw": pr.append(f"wrong body {b}")
            want(pr, "saved", p.inner_text("#min-msg"), "Saved")

        ok &= run_case(pw, "settings: an Ark payout address sends everything at 1,500 sats or more, with a hard floor", pay_handler("ark"), c_min_ark)

        def c_min_chain(p, pr, calls):
            open_payout(p)
            want(pr, "now line", p.inner_text("#min-now"), "at least 50,000 sats")
            for w in ("recommend much more", "network fee that can be high and changes a lot", "Ark payout address is almost free"):
                want(pr, "why line", p.inner_text("#min-why"), w)
            p.fill("#min-pw", "pw"); p.fill("#min-new", "49999"); p.click("#min-go"); p.wait_for_timeout(400)
            for w in ("49,999 sats is lower than the smallest amount we allow for on-chain sends", "50,000 sats", "network fee", "Please type 50,000 sats or more", "Ark payout address"):
                want(pr, "floor refusal", p.inner_text("#min-msg"), w)
            if count(calls, "POST", "/admin/payout/min"): pr.append("nothing is sent under the floor")
            p.fill("#min-new", "60000"); p.wait_for_timeout(1000)
            want(pr, "low warning", p.inner_text("#min-usd"), "We recommend much more")
            p.click("#min-go"); p.wait_for_timeout(500)
            b = posted(calls, "/admin/payout/min")
            if b.get("kind") != "onchain" or b.get("min_sats") != 60000: pr.append(f"wrong body {b}")
            p.fill("#min-new", "500000"); p.wait_for_timeout(1000)
            if p.inner_text("#min-usd"): pr.append("a high amount must not warn")

        ok &= run_case(pw, "settings: an on-chain payout address has a hard 50,000 floor, a warning and an explanation", pay_handler("onchain"), c_min_chain)

        def c_min_custom(p, pr, calls):
            open_payout(p)
            want(pr, "custom line", p.inner_text("#min-now"), "at least 250,000 sats")
            want(pr, "custom line", p.inner_text("#min-now"), "(your setting)")
            if not p.is_visible("#min-reset"): pr.append("a reset button should show for a custom value")
            p.fill("#min-pw", "pw"); p.click("#min-reset"); p.wait_for_timeout(500)
            b = posted(calls, "/admin/payout/min")
            if b.get("min_sats") is not None or b.get("kind") != "onchain": pr.append(f"reset must send null for its kind: {b}")

        ok &= run_case(pw, "settings: a custom send minimum can be reset to the default", pay_handler("onchain", sweep_min_sats=250000, sweep_min_is_custom=True), c_min_custom)

        def c_optin_off(p, pr, calls):
            open_exit(p)
            if not p.is_visible("#ex-off-box"): pr.append("the turned-off panel should show")
            if p.is_visible("#ex-on-box"): pr.append("the turned-on panel must stay hidden")
            for sel in ("#ex-deposit", "#ex-start-box", "#ex-running", "#ex-left-box"):
                if p.is_visible(sel): pr.append(f"{sel} must stay hidden while it is off")
            if p.inner_text("#ex-facts"): pr.append("no exit figures while it is off")
            for w in ("turned off", "5,000 sats of regular Bitcoin", "always takes out everything"):
                want(pr, "off text", p.inner_text("#ex-off-box"), w)
            if p.is_visible("#exo-twostep"): pr.append("the two-step note is only for when it is off")
            p.fill("#exo-pw", "pw"); p.fill("#exo-code", "123456"); p.click("#exo-on"); p.wait_for_timeout(500)
            b = posted(calls, "/admin/exit/optin")
            if b != {"on": True, "admin_password": "pw", "code": "123456"}: pr.append(f"wrong body {b}")
            want(pr, "reply shown", p.inner_text("#exo-msg"), "Turned on")

        ok &= run_case(pw, "emergency withdrawal: it is opt-in, off until the owner turns it on", pay_handler("ark", opted=False), c_optin_off)

        def c_optin_no2fa(p, pr, calls):
            open_exit(p)
            if not p.is_visible("#exo-twostep"): pr.append("without two-step sign-in the page should say it is needed")
            want(pr, "note", p.inner_text("#exo-twostep"), "two-step sign-in")

        ok &= run_case(pw, "emergency withdrawal: without two-step sign-in the opt-in says why it cannot be used yet", pay_handler("ark", opted=False, two_step=False), c_optin_no2fa)

        def c_off_leftover(p, pr, calls):
            open_exit(p)
            if not p.is_visible("#ex-left-box"): pr.append("while it is off the fee money can be taken back")
            if not p.is_visible("#exl-dest") or not p.is_visible("#exl-pw"): pr.append("the address, password and code boxes should show for it")
            want(pr, "explained", p.inner_text("#ex-left-box"), "takes back all of the fee money")
            want(pr, "button", p.inner_text("#ex-left"), "Send leftover to my address")

        ok &= run_case(pw, "emergency withdrawal: turned off, the fee money on the server can be sent out", pay_handler("ark", opted=False, confirmed=7000), c_off_leftover)

        def c_running_while_off(p, pr, calls):
            open_exit(p)
            if not p.is_visible("#ex-running"): pr.append("a withdrawal already running always shows")
            if p.is_visible("#ex-off-box"): pr.append("no turn-on panel while one is running")

        ok &= run_case(pw, "emergency withdrawal: one that is running shows whatever the switch says", pay_handler("ark", opted=False, running=True), c_running_while_off)

        def c_optin_on(p, pr, calls):
            open_exit(p)
            open_payout(p)
            p.evaluate("document.getElementById('ex-box').open = true"); p.wait_for_timeout(700)
            if not p.is_visible("#ex-on-box"): pr.append("the turned-on panel should show")
            if p.is_visible("#ex-off-box"): pr.append("the turn-on panel must be hidden")
            want(pr, "state", p.inner_text("#exo-state"), "keeps at least 5,000 sats of regular Bitcoin")
            # 7,000 confirmed while on: what is above the 5,000 floor can be sent back.
            if not p.is_visible("#ex-left-box"): pr.append("the part above 5,000 can be sent back while on")
            want(pr, "send-back button", p.inner_text("#ex-left"), "Send back what is above 5,000 sats")
            want(pr, "send-back note", p.inner_text("#ex-left-note"), "At least 5,000 sats stays here")
            # There is no way to leave Ark money on the server for it.
            if p.query_selector("#cap-box") or p.query_selector("#cap-new"): pr.append("no amount-to-keep box any more")
            # One plain next step, and the start and turn-off sections are folded rows.
            if not p.inner_text("#ex-next").strip(): pr.append("a next-step line should show")
            if not p.is_visible("#ex-start-fold") or not p.is_visible("#ex-off-fold"): pr.append("the start and turn-off folds should show while on")
            # Turning it off asks first; confirming sends it.
            p.fill("#exoff-pw", "pw"); p.click("#exo-off-go")
            want(pr, "confirm title", p.inner_text("#dlg-title"), "Turn off the emergency withdrawal?")
            p.click("#dlg-back button:text-is(\"Keep it on\")"); p.wait_for_timeout(100)
            if count(calls, "POST", "/admin/exit/optin"): pr.append("nothing is sent before confirming")
            p.click("#exo-off-go"); p.click("#dlg-back .btns button:last-child"); p.wait_for_timeout(500)
            b = posted(calls, "/admin/exit/optin")
            if b.get("on") is not False or b.get("admin_password") != "pw": pr.append(f"wrong body {b}")

        ok &= run_case(pw, "emergency withdrawal: turned on, it keeps fee money, shows a next step, and can be turned off", pay_handler("ark", opted=True, confirmed=7000), c_optin_on)

        # --- optional first test payment on Home
        def tp_handler(paid=False, mode="live"):
            def h(path, req, calls):
                if path == "/api/v1/admin/status":
                    return 200, {"checks": [], "counters": {}, "wallet": {}, "mode": mode, "usd_per_btc": 67000}
                if path == "/api/v1/invoices":
                    return 200, ([{"id": "x", "status": "paid"}] if paid and "status=paid" in req.url else [])
                return signed_in(path, req, calls)
            return h

        def c_tp_shown(p, pr, calls):
            p.wait_for_timeout(300)
            if not p.is_visible("#test-prompt"): pr.append("the optional test-payment card should show before any payment"); return
            want(pr, "title says optional", p.inner_text("#test-prompt"), "not done yet (optional)")
            want(pr, "says 1,000 sats", p.inner_text("#test-prompt"), "1,000 sats")
            want(pr, "says Lightning", p.inner_text("#test-prompt"), "Lightning")
            want(pr, "real money explained", p.inner_text("#test-prompt"), "real money")
            p.click("#test-prompt button:text-is(\"Try a test payment\")"); p.wait_for_timeout(200)
            if not p.is_visible("#v-orders"): pr.append("Try should open the Payments tab")
            if p.input_value("#tp-sats") != "1000": pr.append("amount should be 1000")
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(300)
            p.click("#test-prompt button:text-is(\"Skip for now\")")
            if p.is_visible("#test-prompt"): pr.append("Skip should hide the card")
            p.reload(); p.wait_for_timeout(500)
            if p.is_visible("#test-prompt"): pr.append("a skipped card should stay hidden on reload")

        ok &= run_case(pw, "test payment: optional card, try and skip", tp_handler(), c_tp_shown)

        def c_tp_done(p, pr, calls):
            p.wait_for_timeout(300)
            if p.is_visible("#test-prompt"): pr.append("no test-payment card once a payment has been paid")

        ok &= run_case(pw, "test payment: hidden once a payment is paid", tp_handler(paid=True), c_tp_done)

        def c_tp_play(p, pr, calls):
            p.wait_for_timeout(300)
            want(pr, "play money wording", p.inner_text("#test-prompt"), "play money")

        ok &= run_case(pw, "test payment: play-money wording on a test server", tp_handler(mode="test"), c_tp_play)

        # --- weekly wallet check: a new server waits a week
        def recon_handler(due, last, nxt):
            def h(path, req, calls):
                if path == "/admin/reconcile/status":
                    return 200, {"paid_orders": 2, "swept_sats": 0, "due": due, "days": 7, "paid_sats": 2000, "last_checked_at": last, "next_due_at": nxt}
                return signed_in(path, req, calls)
            return h

        def c_recon_wait(p, pr, calls):
            p.wait_for_timeout(300)
            if p.is_visible("#recon"):
                pr.append("weekly wallet check must stay hidden until it is due")

        ok &= run_case(pw, "weekly wallet check: hidden until due", recon_handler(False, None, 1900000000), c_recon_wait)

        def c_recon_due(p, pr, calls):
            p.wait_for_timeout(300)
            want(pr, "due card", p.inner_text("#recon"), "Time for your weekly wallet check")
            hb = p.locator("#health").bounding_box()
            rb = p.locator("#recon").bounding_box()
            if not hb or not rb or rb["y"] < hb["y"] + hb["height"]:
                pr.append(f"weekly wallet check should sit below 'Is everything OK?' (health={hb}, recon={rb})")

        ok &= run_case(pw, "weekly wallet check: due after a week", recon_handler(True, None, 1700000000), c_recon_due)

        # --- a slow start-up session answer must not undo a Pause click
        def pause_race(path, req, calls):
            if path == "/admin/session":
                return 200, {"authenticated": True, "csrf": "x", "twofa": False, "paused": False}
            if path == "/admin/pause":
                return 200, {"paused": True}
            return signed_in(path, req, calls)

        def c_pause_race(p, pr, calls):
            # Hold the next session check (opening Settings starts one), click Pause,
            # then let the old answer in.
            p.evaluate("""() => { const real = window.fetch; window.__held = false; window.__release = null;
              window.fetch = function (u, o) {
                if (String(u).indexOf('/admin/session') >= 0 && !window.__held) {
                  window.__held = true;
                  return new Promise(function (res) { window.__release = function () { res(real.call(window, u, o)); }; });
                }
                return real.call(window, u, o);
              }; }""")
            p.click('#tabs button[data-v="set"]')
            p.evaluate("document.querySelectorAll('#v-set details.fold').forEach(function(d){d.open=true})")
            p.wait_for_function("() => window.__held === true", timeout=5000)
            p.get_by_role("button", name="Pause new payments").click()
            p.wait_for_function("() => document.getElementById('pause-card').textContent.indexOf('Paused') >= 0", timeout=5000)
            p.evaluate("window.__release && window.__release()")
            p.wait_for_timeout(600)
            if "Paused" not in p.inner_text("#pause-card"): pr.append("a late session answer must not undo the owner's Pause click")

        ok &= run_case(pw, "pause: a late start-up answer cannot undo the click", pause_race, c_pause_race)


        # --- phone alerts: "Set up" must visibly lead somewhere
        def phone_handler(fail, start="undecided"):
            state = {"s": start}
            def h(path, req, calls):
                if path == "/admin/alerts/status":
                    return 200, {"state": state["s"], "server": "https://ntfy.sh", "default_server": "https://ntfy.sh", "topic": state.get("topic", "ebp-faketopic123"), "activity": "daily", "weekly": state.get("weekly", "on")}
                if path == "/admin/alerts/weekly":
                    state["weekly"] = "on" if json.loads(req.post_data or "{}").get("on") else "off"
                    return 200, {"state": state["s"], "server": "https://ntfy.sh", "default_server": "https://ntfy.sh", "topic": state.get("topic", "ebp-faketopic123"), "activity": "daily", "weekly": state["weekly"]}
                if path == "/admin/alerts/enable":
                    if fail: return 500, {"error": {"message": "Could not reach the alerts server."}}
                    state["s"] = "on"; return 200, {"ok": True}
                if path == "/admin/alerts/disable":
                    state["s"] = "off"; return 200, {"ok": True}
                if path == "/admin/alerts/new-topic":
                    body = json.loads(req.post_data or "{}")
                    if body.get("admin_password") != "my password": return 400, {"error": {"message": "that admin password isn't right"}}
                    state["topic"] = "ebp-brandnewtopic456"; return 200, {"ok": True}
                return signed_in(path, req, calls)
            return h

        def c_phone_ok(p, pr, calls):
            p.wait_for_timeout(300)
            if not p.is_visible("#phone-home"): pr.append("the alerts question should show on Home"); return
            p.click("#phone-home button:text-is(\"Set up phone alerts\")"); p.wait_for_timeout(600)
            if not p.is_visible("#v-alerts"): pr.append("Set up should take the owner to the Alerts tab, where the steps are")
            if p.locator("#v-set #phone-set").count(): pr.append("phone alerts must not also sit in Settings")
            if not p.is_visible("#phone-set"): pr.append("the phone alerts section should be opened for the owner")
            # Pressing Set up asked for the steps, so that row is open; the other two stay closed.
            if not p.evaluate("document.getElementById('phone-main').open"): pr.append("Set up should open the phone steps row")
            if p.evaluate("document.getElementById('phone-ownserver').open") or p.evaluate("document.getElementById('phone-newtopic').open"): pr.append("Set up must not open the own-server or new-topic rows")
            if not p.is_visible("#phone-topic"): pr.append("the topic box should be on the page after Set up")
            # The topic name is a secret: dots until the owner presses Show, and the name is not on
            # the page at all while hidden (a screenshot or a shared screen must not give it away).
            def topic_text(): return p.eval_on_selector("#phone-topic", "e => e.textContent")
            if "faketopic" in topic_text() or "faketopic" in p.inner_text("#phone-set"): pr.append("the topic name must be hidden until Show is pressed")
            want(pr, "the Show button is offered", p.inner_text("#phone-topic-show"), "Show topic name")
            want(pr, "the steps say how to see the name", p.inner_text("#phone-set"), "press \"Show topic name\"")
            if "ebp-faketopic123" in p.content(): pr.append("while hidden, the topic name is nowhere in the page, not even in a link's address")
            if p.get_attribute("#phone-open-ntfy", "href") is not None: pr.append("the open in ntfy link has no address until it is pressed")
            if p.get_attribute("#phone-open-ntfy", "tabindex") != "0": pr.append("the open in ntfy link can still be reached with the keyboard")
            p.click("#phone-topic-show"); p.wait_for_timeout(150)
            want(pr, "Show reveals the topic name", p.inner_text("#phone-topic"), "ebp-faketopic123")
            want(pr, "the button now offers to hide it", p.inner_text("#phone-topic-show"), "Hide topic name")
            p.click("#phone-topic-show"); p.wait_for_timeout(150)
            if "faketopic" in topic_text(): pr.append("Hide must take the topic name off the page again")
            want(pr, "the button offers Show again", p.inner_text("#phone-topic-show"), "Show topic name")
            # Copy gives the real name even while it is hidden, and shows nothing on the screen.
            p.evaluate("window.__copied = null; Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: function (t) { window.__copied = t; return Promise.resolve(); } } })")
            p.click("#phone-topic-copy"); p.wait_for_timeout(200)
            if p.evaluate("window.__copied") != "ebp-faketopic123": pr.append(f"Copy must copy the real topic name, copied {p.evaluate('window.__copied')!r}")
            want(pr, "Copy says it copied", p.inner_text("#phone-topic-copy"), "Copied")
            if "faketopic" in topic_text(): pr.append("Copy must not reveal the topic name on the screen")
            want(pr, "steps are shown", p.inner_text("#phone-set"), "install the free")
            if p.locator("#phone-set img").count(): pr.append("no QR code in the phone-alert steps (a scanner cannot open ntfy:// links)")
            want(pr, "tap link kept", p.inner_text("#phone-set"), "open in ntfy")
            # A new topic name: a clear warning first, two deliberate steps, and nothing is sent
            # until the second one.
            p.click("#phone-newtopic > summary"); p.wait_for_timeout(200)
            want(pr, "new-topic warning", p.inner_text("#phone-newtopic"), "your phone will stop getting alerts until you subscribe it to the new name")
            want(pr, "new-topic warning says the old name goes silent", p.inner_text("#phone-newtopic"), "anyone who knew the old name hears nothing")
            if p.is_visible("#phone-newtopic-go"): pr.append("the confirm button must stay hidden until the owner asks for a new topic")
            p.click("#phone-newtopic button:text-is(\"Make a new topic name\")"); p.wait_for_timeout(200)
            if not p.is_visible("#phone-newtopic-go"): pr.append("asking for a new topic should show the confirm button")
            if any(c[1] == "/admin/alerts/new-topic" for c in calls): pr.append("nothing may be sent before the owner confirms")
            p.click("#phone-newtopic button:text-is(\"Cancel\")"); p.wait_for_timeout(200)
            if p.is_visible("#phone-newtopic-go"): pr.append("Cancel should hide the confirm button")
            if any(c[1] == "/admin/alerts/new-topic" for c in calls): pr.append("Cancel must send nothing")
            p.click("#phone-newtopic button:text-is(\"Make a new topic name\")"); p.wait_for_timeout(200)
            # Same layout as the payout address: the admin password first, then (only with two-step
            # sign-in) the code, then the buttons.
            labels = p.eval_on_selector_all("#phone-newtopic-box label", "els => els.map(e => e.textContent)")
            if not labels or labels[0] != "Admin password": pr.append(f"the admin password must come first, saw {labels}")
            if p.is_visible("#nt-code"): pr.append("no code box while two-step sign-in is off")
            if p.get_attribute("#nt-pw", "type") != "password": pr.append("the password box must hide what is typed")
            p.click("#phone-newtopic-go"); p.wait_for_timeout(500)
            want(pr, "a wrong or empty password is refused in place", p.inner_text("#phone-newtopic-msg"), "admin password isn't right")
            if p.is_disabled("#phone-newtopic-go"): pr.append("the button must work again after a refusal")
            if "faketopic" in topic_text(): pr.append("a refusal must not reveal the topic name")
            p.click("#phone-topic-show"); p.wait_for_timeout(150)
            want(pr, "the old topic is still the current one after a refusal", p.inner_text("#phone-topic"), "ebp-faketopic123")
            p.fill("#nt-pw", "my password"); p.click("#phone-newtopic-go"); p.wait_for_timeout(700)
            if not any(c[1] == "/admin/alerts/new-topic" for c in calls): pr.append("confirming should ask the server for a new topic")
            if json.loads([c for c in calls if c[1] == "/admin/alerts/new-topic"][-1][2]).get("admin_password") != "my password": pr.append("the admin password must be sent")
            # Drawing the section again hides the name again (it was shown a moment ago), the new
            # one included.
            if "faketopic" in topic_text() or "brandnewtopic" in topic_text(): pr.append("after a new topic the name must start hidden again")
            p.click("#phone-topic-show"); p.wait_for_timeout(150)
            want(pr, "new topic shown after Show", p.inner_text("#phone-topic"), "ebp-brandnewtopic456")
            if not p.is_visible("#phone-moved"): pr.append("after the change the owner must be told to subscribe to the new name")
            else: want(pr, "subscribe note", p.inner_text("#phone-moved"), "subscribe to it in the ntfy app now")
            # Opening the tab again draws the section again; the note must survive that.
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(300)
            p.click('#tabs button[data-v="alerts"]'); p.wait_for_timeout(500)
            if not p.is_visible("#phone-moved"): pr.append("the subscribe note must stay in view until a test alert is sent, even with the rows closed")
            if p.evaluate("document.getElementById('phone-main').open"): pr.append("opening the tab again must close the phone steps row again")
            if p.is_visible("#phone-topic"): pr.append("nothing inside a closed row may show")
            want(pr, "the note says how to see the new name", p.inner_text("#phone-moved"), "Show topic name")
            if "brandnewtopic" in topic_text(): pr.append("opening the tab again must hide the topic name again")

        def c_phone_fail(p, pr, calls):
            p.wait_for_timeout(300)
            p.click("#phone-home button:text-is(\"Set up phone alerts\")"); p.wait_for_timeout(500)
            if not p.is_visible("#phone-home"): pr.append("on failure the card must stay so the owner can retry")
            want(pr, "failure explained", p.inner_text("#phone-home"), "Could not reach the alerts server")
            if p.is_disabled("#phone-home button:text-is(\"Set up phone alerts\")"): pr.append("the button must work again after a failure")

        ok &= run_case(pw, "phone alerts: Set up leads to the steps on the Alerts tab", phone_handler(False), c_phone_ok)
        ok &= run_case(pw, "phone alerts: a failed Set up says so and can be retried", phone_handler(True), c_phone_fail)

        # --- phone alerts, already on: three rows, all closed until opened
        def c_phone_rows(p, pr, calls):
            p.click('#tabs button[data-v="alerts"]'); p.wait_for_timeout(600)
            rows = p.eval_on_selector_all("#phone-set > details.fold", "els => els.map(e => ({id: e.id, open: e.open, title: e.querySelector('summary .ft').textContent, sentence: e.querySelector('summary .fs').textContent}))")
            if [r["id"] for r in rows] != ["phone-main", "phone-ownserver", "phone-newtopic"]: pr.append(f"the Alerts tab should show three rows, saw {[r['id'] for r in rows]}"); return
            for r in rows:
                if r["open"]: pr.append("every row must start closed: " + r["id"])
                if not r["title"].strip(): pr.append("a row needs a title: " + r["id"])
                if not r["sentence"].strip().endswith("."): pr.append("a row needs a one-sentence summary: " + r["id"])
            if p.locator("#phone-set").evaluate("e => e.classList.contains('card')"): pr.append("the rows are the cards, the section itself must not be a card")
            for sel in ("#phone-topic", "#phone-activity", "#phone-server", "#phone-newtopic-go", "#phone-topic-show"):
                if p.is_visible(sel): pr.append("nothing inside a closed row may show: " + sel)
            # Opening one row opens only that row.
            p.click("#phone-main > summary"); p.wait_for_timeout(200)
            if not p.is_visible("#phone-topic-show"): pr.append("opening the first row should show its buttons")
            if p.is_visible("#phone-server") or p.is_visible("#phone-newtopic-go"): pr.append("opening one row must not open the others")
            p.click("#phone-main > summary"); p.wait_for_timeout(200)
            if p.is_visible("#phone-topic-show"): pr.append("pressing the row again should close it")
            # The own-server row has its own box and its own message, so a refusal is never hidden
            # inside another, closed row.
            p.click("#phone-ownserver > summary"); p.wait_for_timeout(200)
            if not p.is_visible("#phone-server"): pr.append("the own-server row should show its address box")
            if p.is_visible("#phone-server-code"): pr.append("no code box while two-step sign-in is off")
            if p.is_visible("#phone-main .card"): pr.append("the first row must stay closed")
            p.fill("#phone-server", "https://ntfy.example.com")
            p.click('#phone-ownserver button:text-is("Save server")'); p.wait_for_timeout(500)
            sent = [c for c in calls if c[1] == "/admin/alerts/enable"]
            b = json.loads(sent[-1][2] or "{}") if sent else {}
            if b.get("server") != "https://ntfy.example.com": pr.append(f"the server address must be sent, sent {b}")
            if not p.is_visible("#phone-server-msg"): pr.append("a refusal must show inside the own-server row")
            else: want(pr, "refusal text", p.inner_text("#phone-server-msg"), "Could not reach the alerts server")
            if p.is_disabled('#phone-ownserver button:text-is("Save server")'): pr.append("Save server must work again after a refusal")

        def c_weekly(p, pr, calls):
            p.click('#tabs button[data-v="alerts"]'); p.wait_for_timeout(600)
            try: p.wait_for_load_state("networkidle", timeout=5000)
            except Exception: pass
            p.evaluate("document.querySelectorAll('#v-alerts details.fold').forEach(function(d){d.open=true})"); p.wait_for_timeout(200)
            if not p.is_visible("#phone-weekly"): pr.append("the Monday summary switch is in the first row"); return
            if not p.is_checked("#phone-weekly"): pr.append("the Monday summary is on by default")
            p.click("#phone-weekly"); p.wait_for_timeout(400)
            sent = [json.loads(d or "{}") for m, path, d in calls if path == "/admin/alerts/weekly"]
            if sent != [{"on": False}]: pr.append(f"turning it off tells the server once: {sent}")
            if "No Monday summary" not in p.inner_text("#phone-set"): pr.append("it says the choice was saved")
        ok &= run_case(pw, "phone alerts: a Monday summary, on by default, can be turned off", phone_handler(False, start="on"), c_weekly)
        ok &= run_case(pw, "phone alerts: three rows, all closed until opened, each with its own boxes", phone_handler(True, "on"), c_phone_rows)

        # --- Settings: every section is one folded row: a title and one sentence
        def c_settings_folded(p, pr, calls):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(500)
            folds = p.query_selector_all("#v-set details.fold:not(#ex-box details.fold)")
            if len(folds) != 16: pr.append(f"expected 16 folded sections, saw {len(folds)}")
            for d in folds:
                name = d.get_attribute("id") or "?"
                if d.evaluate("e => e.open"): pr.append("every section must start folded: " + name)
                if not d.query_selector("summary .ft").inner_text().strip(): pr.append("a folded row needs a title: " + name)
                if not d.query_selector("summary .fs").inner_text().strip().endswith("."): pr.append("a folded row needs a one-sentence summary: " + name)
                if d.query_selector("summary .fo") or d.query_selector("summary .fc"): pr.append("no Expand/Collapse words any more, the whole row opens it: " + name)
                if d.evaluate("e => e.previousElementSibling && e.previousElementSibling.tagName === 'H2' && e.previousElementSibling.textContent !== 'Settings'"): pr.append("the title must be inside the row, not a separate heading: " + name)
                if not d.evaluate("e => getComputedStyle(e).getPropertyValue('--ic').trim().startsWith('url(')"): pr.append("every Settings row needs an icon (--ic in dashboard.css): " + name)
            if p.locator("#v-set #phone-set").count(): pr.append("phone alerts belong on the Alerts tab, not in Settings")
            if p.is_visible("#pause-card") or p.is_visible("#pw-save") or p.is_visible("#bk-go"):
                pr.append("section contents must be hidden until opened")
            row = p.evaluate("() => document.querySelector('#fold-pause > summary').getBoundingClientRect().height")
            if row > 120: pr.append(f"a folded row should be compact, it is {row}px tall")
            p.click("#fold-pause > summary"); p.wait_for_timeout(200)
            if not p.is_visible("#pause-card"): pr.append("clicking the row should show the section")
            want(pr, "the sentence stays on the row", p.inner_text("#fold-pause > summary"), "Stops customers")
            if p.is_visible("#pw-save"): pr.append("opening one section must not open the others")
            p.click("#fold-pause > summary"); p.wait_for_timeout(200)
            if p.is_visible("#pause-card"): pr.append("clicking again should hide it")
            p.click('#tabs button[data-v="alerts"]'); p.wait_for_timeout(400)
            if not p.is_visible("#phone-set"): pr.append("the Alerts tab should show the phone alerts section")

        ok &= run_case(pw, "settings: compact folded rows with one sentence each, phone alerts on the Alerts tab", signed_in, c_settings_folded)

        # Leaving Settings folds every section again.
        def c_settings_refold(p, pr, calls):
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(400)
            p.click("#fold-pause > summary"); p.wait_for_timeout(200)
            p.evaluate("document.getElementById('ex-box').open = true"); p.wait_for_timeout(200)
            if not p.evaluate("document.getElementById('fold-pause').open"): pr.append("the test needs a section open first")
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(300)
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(400)
            still = p.evaluate("Array.from(document.querySelectorAll('#v-set details')).filter(d => d.open).map(d => d.id)")
            if still: pr.append("after leaving and coming back every section should be folded, open: " + ", ".join(still))

        ok &= run_case(pw, "settings: leaving the tab and coming back folds everything", signed_in, c_settings_refold)

        # Home has a button for the transfers and upkeep file.
        def c_home_csv(p, pr, calls):
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(400)
            want(pr, "button on Home", p.inner_text("#v-home"), "Download transfers and upkeep (CSV)")
            if not p.is_visible("#tcsv-go"): pr.append("the transfers button should show on Home")
            p.click("#tcsv-go"); p.wait_for_timeout(500)
            if count(calls, "GET", "/api/v1/admin/settlements.csv") != 1: pr.append("one request for the transfers file")
            want(pr, "says it is downloading", p.inner_text("#tcsv-msg"), "downloading")
            if not p.is_enabled("#tcsv-go"): pr.append("the button works again afterwards")

        ok &= run_case(pw, "Home: a button downloads the transfers and upkeep file", signed_in, c_home_csv)

        # --- late and unmatched payments: money that arrived for an order that
        # could no longer take it must be visible, explained and markable.
        def unmatched_handler(path, req, calls, state={}):
            if path == "/api/v1/unmatched-payments":
                done = "2026-11-17T09:00:00Z" if state.get("handled") else None
                return 200, [
                    {"id": "unm_1", "invoice_id": "inv_1", "order_id": "1042", "rail": "lightning", "amount_sats": 2500,
                     "reason": "invoice_expired", "detected_at": "2026-11-16T10:00:00Z", "resolved_at": done},
                    {"id": "unm_2", "invoice_id": "inv_2", "order_id": None, "rail": "ark", "amount_sats": 700,
                     "reason": "invoice_closed", "detected_at": "2026-11-15T10:00:00Z", "resolved_at": "2026-11-16T09:00:00Z"},
                    {"id": "unm_3", "invoice_id": None, "order_id": None, "source": "none", "rail": "ark", "amount_sats": 900,
                     "reason": "unknown_address", "detected_at": "2026-11-14T10:00:00Z", "resolved_at": "2026-11-14T11:00:00Z"},
                    {"id": "unm_4", "invoice_id": None, "order_id": None, "source": "none", "rail": "onchain", "amount_sats": 6000,
                     "reason": "exit_fees", "detected_at": "2026-11-13T10:00:00Z", "resolved_at": "2026-11-13T10:00:00Z"},
                    {"id": "unm_5", "invoice_id": "inv_pl5", "order_id": None, "source": "pay_link",
                     "pay_link_title": "Limited Hat", "pay_link_qty": 2,
                     "buyer_contact": None if state.get("pl5_cleared") else {"email": "hatbuyer@example.com", "handle": "@hatfan"},
                     "rail": "ark", "amount_sats": 4200,
                     "reason": "paid_after_expiry", "detected_at": "2026-11-12T10:00:00Z", "resolved_at": "2026-11-12T11:00:00Z"},
                    {"id": "unm_6", "invoice_id": "inv_6", "order_id": "1039", "rail": "ark", "amount_sats": 1100,
                     "reason": "invoice_expired", "detected_at": "2026-11-11T10:00:00Z", "resolved_at": "2026-11-11T11:00:00Z"},
                    {"id": "unm_7", "invoice_id": "inv_7", "order_id": "1038", "rail": "ark", "amount_sats": 1200,
                     "reason": "invoice_expired", "detected_at": "2026-11-10T10:00:00Z", "resolved_at": "2026-11-10T11:00:00Z"},
                ]
            if path == "/api/v1/admin/invoices/inv_pl5/contact" and req.method == "DELETE":
                state["pl5_cleared"] = True
                return 200, {"cleared": True}
            if path == "/api/v1/unmatched-payments/unm_1/resolve":
                state["handled"] = True
                return 200, {"resolved": True}
            if path == "/api/v1/admin/status":
                n = 0 if state.get("handled") else 1
                return 200, {"checks": [], "counters": {"unmatched_payments_open": n}, "wallet": {}, "mode": "test", "usd_per_btc": 67000}
            return signed_in(path, req, calls)

        def c_unmatched(p, pr, calls):
            p.wait_for_timeout(300)
            want(pr, "Home counts the payment that needs the owner", p.inner_text("#attention"), "Payments that need you")
            if "1" not in p.inner_text("#alert-badge"): pr.append("the Alerts tab should show a badge of 1")
            p.click('#tabs button[data-v="alerts"]'); p.wait_for_timeout(400)
            text = p.inner_text("#unmatched")
            want(pr, "amount shown", text, "2,500 sats")
            want(pr, "rail shown", text, "Lightning")
            want(pr, "order shown", text, "order 1042")
            want(pr, "reason explained", text, "after the payment window closed")
            want(pr, "handled items start collapsed under Past handled payments", text, "Past handled payments (6)")
            if p.evaluate("document.getElementById('fold-handled-unmatched').open"):
                pr.append("Past handled payments fold should start closed")
            # Expand the collapsed fold to inspect past handled records and pagination (>5 rows).
            p.click("#fold-handled-unmatched > summary"); p.wait_for_timeout(200)
            expanded_text = p.inner_text("#unmatched")
            want(pr, "the other payment is shown as handled", expanded_text, "handled")
            want(pr, "money at an address of no order is named", expanded_text, "Money from elsewhere")
            want(pr, "and explained", expanded_text, "belongs to no invoice or order")
            want(pr, "the owner's own fee money is named", expanded_text, "Fee money for the emergency withdrawal")
            want(pr, "pay_link unmatched card names the Pay Page and quantity", expanded_text, "Pay Page: Limited Hat × 2")
            want(pr, "pay_link unmatched card shows 15-minute window wording", expanded_text, "15-minute payment window")
            want(pr, "pay_link unmatched card shows buyer contact", expanded_text, "Contact: hatbuyer@example.com · @hatfan")
            p.click('[data-alert-clear-contact="inv_pl5"]'); p.wait_for_timeout(150)
            p.click('#dlg-back button:text-is("Delete contact")'); p.wait_for_timeout(200)
            if p.locator('[data-alert-contact="inv_pl5"]').count():
                pr.append("Clear contact on Alerts Pay Page card must remove the contact row")
            want(pr, "handled pager shows Page 1 of 2", expanded_text, "Page 1 of 2")
            p.click('#fold-handled-unmatched .pager button:text-is("Older →")'); p.wait_for_timeout(150)
            page2_text = p.inner_text("#fold-handled-unmatched")
            want(pr, "handled pager advances to Page 2 of 2", page2_text, "Page 2 of 2")
            want(pr, "older row shown on page 2", page2_text, "order 1038")
            p.click('#fold-handled-unmatched .pager button:text-is("← Newer")'); p.wait_for_timeout(150)
            want(pr, "handled pager returns to Page 1 of 2", p.inner_text("#fold-handled-unmatched"), "Page 1 of 2")
            buttons = p.query_selector_all("#unmatched button:text-is(\"Mark as handled\")")
            if len(buttons) != 1: pr.append(f"only the open payment gets a Mark as handled button, saw {len(buttons)}")
            if count(calls, "POST", "/api/v1/unmatched-payments/unm_1/resolve"): pr.append("nothing may be marked handled before the click")
            p.click("#unmatched button:text-is(\"Mark as handled\")"); p.wait_for_timeout(500)
            if count(calls, "POST", "/api/v1/unmatched-payments/unm_1/resolve") != 1: pr.append("one click should mark it handled once")
            if p.query_selector_all("#unmatched button:text-is(\"Mark as handled\")"): pr.append("no button should be left once everything is handled")
            after_text = p.inner_text("#unmatched")
            want(pr, "quiet empty state returns once all open alerts are handled", after_text, "Nothing here — good.")
            want(pr, "all 7 handled items now live inside the collapsed fold", after_text, "Past handled payments (7)")

        ok &= run_case(pw, "late payments: counted on Home, listed and explained in Alerts, can be marked handled", unmatched_handler, c_unmatched)
        # --- the second step: a code is only ever asked for while two-step
        # sign-in is on, so nobody without it meets a box they cannot fill in.
        def second_step_handler(twofa, paused=False, alerts="on", passkeys=False):
            def h(path, req, calls):
                if path == "/admin/session":
                    return 200, {"authenticated": True, "csrf": "tok", "password_set": True, "twofa": twofa, "paused": paused, "passkeys": passkeys}
                body = json.loads(req.post_data) if req.post_data else {}
                needs_code = path in ("/admin/keylock/save", "/admin/alerts/disable", "/admin/alerts/new-topic") or (path == "/admin/pause" and not body.get("paused"))
                if twofa and needs_code and not body.get("code"):
                    return 400, {"error": {"message": "Enter the 6-digit code from your authenticator app."}}
                if path == "/admin/pause": return 200, {"paused": body.get("paused")}
                if path in ("/admin/keylock/save", "/admin/keylock/status"):
                    return 200, {"addresses": [], "last_blocked_address": None, "last_blocked_at": None}
                if path == "/admin/alerts/status":
                    return 200, {"state": alerts, "server": "https://ntfy.sh", "default_server": "https://ntfy.sh", "topic": "ebp-faketopic123", "activity": "daily"}
                if path == "/admin/alerts/disable": return 200, {"ok": True}
                if path == "/admin/alerts/new-topic": return 200, {"ok": True}
                # The Settings card reads the passkey list too, and the page keeps "passkeys are on"
                # from the last answer, so this must agree with the session above.
                if path == "/admin/passkeys/status":
                    return 200, {"two_step_on": twofa, "passkeys": [KEY] if passkeys else [], "max": 10, "unavailable": None}
                return signed_in(path, req, calls)
            return h

        def last_body(calls, path):
            return json.loads([c for c in calls if c[1] == path][-1][2] or "{}")

        def open_folds(p):
            # The Alerts rows are drawn when the server's answer arrives. On a slow machine that is
            # after the tab opens, and drawing them again would close anything opened too early.
            if p.is_visible("#v-alerts") or p.locator("#phone-set").count():
                try: p.wait_for_selector("#phone-main, #phone-set button", state="attached", timeout=10000)
                except Exception: pass
            try: p.wait_for_load_state("networkidle", timeout=5000)
            except Exception: pass
            # A late answer can draw the rows again, closed. Open them, then check a few times that
            # they stayed open before the case clicks inside them.
            js = "document.querySelectorAll('#v-set details.fold, #v-alerts details.fold, #v-hooks details.fold, #keylock-box').forEach(function(d){d.open=true})"
            closed = "[...document.querySelectorAll('#v-set details.fold, #v-alerts details.fold')].some(function(d){return d.offsetParent !== null && !d.open})"
            p.evaluate(js)
            for _ in range(6):
                p.wait_for_timeout(300)
                if not p.evaluate(closed): break
                p.evaluate(js)

        def c_resume_off(p, pr, calls):
            p.wait_for_timeout(500)
            if not p.is_visible("#paused-card"): pr.append("the paused banner should show on Home"); return
            if p.is_visible("#paused-card input"): pr.append("no code box while two-step sign-in is off")
            p.click('#paused-card button:text-is("Resume payments")'); p.wait_for_timeout(400)
            if p.is_visible("#paused-card"): pr.append("Resume must work without a code when two-step sign-in is off")

        def c_resume_on(p, pr, calls):
            p.wait_for_timeout(500)
            if not p.is_visible("#paused-card input"): pr.append("the code box should show while two-step sign-in is on"); return
            p.click('#paused-card button:text-is("Resume payments")'); p.wait_for_timeout(400)
            want(pr, "asked for the code, on Home where the button is", p.inner_text("#paused-card"), "6-digit code")
            if not p.is_visible("#paused-card"): pr.append("still paused after a refused Resume")
            if p.is_disabled('#paused-card button:text-is("Resume payments")'): pr.append("the button must work again after a refusal")
            p.fill("#paused-card input", "123456"); p.click('#paused-card button:text-is("Resume payments")'); p.wait_for_timeout(400)
            if p.is_visible("#paused-card"): pr.append("Resume should work with the code")
            if last_body(calls, "/admin/pause").get("code") != "123456": pr.append("the code must be sent with Resume")

        ok &= run_case(pw, "second step: Resume asks for no code without two-step sign-in", second_step_handler(False, paused=True), c_resume_off)
        ok &= run_case(pw, "second step: Resume asks for the code, on Home, with two-step sign-in", second_step_handler(True, paused=True), c_resume_on)

        def c_pause_free(p, pr, calls):
            p.click('#tabs button[data-v="set"]'); open_folds(p); p.wait_for_timeout(300)
            if p.is_visible("#pause-card input"): pr.append("Pause is the emergency button: it must never ask for a code")
            p.click('#pause-card button:text-is("Pause new payments")'); p.wait_for_timeout(400)
            want(pr, "paused", p.inner_text("#pause-card"), "Paused")

        ok &= run_case(pw, "second step: Pause never asks for a code, even with two-step sign-in", second_step_handler(True), c_pause_free)

        def keylock_check(twofa):
            def c(p, pr, calls):
                p.click('#tabs button[data-v="hooks"]'); open_folds(p); p.wait_for_timeout(300)
                if p.is_visible("#kl-code") != twofa: pr.append(f"the shop-address code box should be {'shown' if twofa else 'hidden'}")
                p.fill("#kl-addr", "203.0.113.7"); p.click("#kl-save"); p.wait_for_timeout(400)
                if twofa:
                    want(pr, "asked for the code", p.inner_text("#kl-msg"), "6-digit code")
                    p.fill("#kl-code", "654321"); p.click("#kl-save"); p.wait_for_timeout(400)
                    if last_body(calls, "/admin/keylock/save").get("code") != "654321": pr.append("the code must be sent with the address lock")
                want(pr, "saved", p.inner_text("#kl-msg"), "Saved")
            return c

        ok &= run_case(pw, "second step: shop-address lock saves with no code box when two-step sign-in is off", second_step_handler(False), keylock_check(False))
        ok &= run_case(pw, "second step: shop-address lock asks for the code when two-step sign-in is on", second_step_handler(True), keylock_check(True))

        def phone_check(twofa):
            def c(p, pr, calls):
                p.click('#tabs button[data-v="alerts"]'); open_folds(p); p.wait_for_timeout(500)
                if p.is_visible("#phone-code") != twofa: pr.append(f"the alerts code box should be {'shown' if twofa else 'hidden'}")
                p.click('#phone-set button:text-is("Turn phone alerts off")'); p.wait_for_timeout(400)
                if twofa:
                    want(pr, "asked for the code", p.inner_text("#phone-msg"), "6-digit code")
                    if p.is_disabled('#phone-set button:text-is("Turn phone alerts off")'): pr.append("the button must work again after a refusal")
                    p.fill("#phone-code", "111222"); p.click('#phone-set button:text-is("Turn phone alerts off")'); p.wait_for_timeout(400)
                    if last_body(calls, "/admin/alerts/disable").get("code") != "111222": pr.append("the code must be sent when turning alerts off")
                elif count(calls, "POST", "/admin/alerts/disable") != 1:
                    pr.append("turning alerts off must just work without two-step sign-in")
            return c

        ok &= run_case(pw, "second step: turning alerts off needs no code without two-step sign-in", second_step_handler(False), phone_check(False))
        ok &= run_case(pw, "second step: turning working alerts off asks for the code with two-step sign-in", second_step_handler(True), phone_check(True))

        def newtopic_check(twofa, passkeys):
            def c(p, pr, calls):
                p.click('#tabs button[data-v="alerts"]'); open_folds(p); p.wait_for_timeout(500)
                p.click('#phone-newtopic button:text-is("Make a new topic name")'); p.wait_for_timeout(300)
                # Order on screen, top to bottom: password, code box, passkey button, buttons.
                ys = {}
                for name, sel in (("password", "#nt-pw"), ("code", "#nt-code"), ("passkey", "#phone-newtopic-box .pkuse button"), ("confirm", "#phone-newtopic-go")):
                    if p.locator(sel).count() and p.is_visible(sel): ys[name] = p.evaluate("s => document.querySelector(s).getBoundingClientRect().top", sel)
                want_order = ["password"] + (["code"] if twofa else []) + (["passkey"] if twofa and passkeys else []) + ["confirm"]
                if sorted(ys, key=ys.get) != want_order: pr.append(f"on screen it should read {want_order}, it reads {sorted(ys, key=ys.get)}")
                if twofa:
                    p.fill("#nt-pw", "my password"); p.click("#phone-newtopic-go"); p.wait_for_timeout(400)
                    want(pr, "asked for the code", p.inner_text("#phone-newtopic-msg"), "6-digit code")
                    if p.is_disabled("#phone-newtopic-go"): pr.append("the button must work again after a refusal")
                    p.fill("#nt-code", "333444"); p.click("#phone-newtopic-go"); p.wait_for_timeout(500)
                    b = last_body(calls, "/admin/alerts/new-topic")
                    if b.get("code") != "333444" or b.get("admin_password") != "my password": pr.append(f"the password and the code must both be sent, sent {b}")
                    if not passkeys and p.locator("#phone-newtopic-box .pkuse").count(): pr.append("no passkey button when there are no passkeys")
            return c

        ok &= run_case(pw, "second step: a new alert topic asks for the password, then the code, then offers a passkey", second_step_handler(True, passkeys=True), newtopic_check(True, True))
        ok &= run_case(pw, "second step: a new alert topic asks for the password and no code or passkey without two-step sign-in", second_step_handler(False), newtopic_check(False, False))

        # Home: a transfer whose outcome is unclear, and a payment that could not be saved.
        def unclear_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                return 200, {"checks": [
                    {"id": "transfer_unknown", "level": "bad", "title": "A transfer may or may not have gone out", "detail": "Your money is safe either way. No more transfers are made until this is cleared."},
                    {"id": "payment_not_saved", "level": "bad", "title": "A payment could not be saved yet", "detail": "The money is safe in your wallet and the server tries again."},
                ], "counters": {}, "wallet": {}, "mode": "test", "usd_per_btc": 67000}
            if path == "/admin/transfer-outcome" and req.method == "POST":
                return 200, {"ok": True}
            return signed_in(path, req, calls)

        def c_unclear(p, pr, calls):
            home = p.inner_text("#health")
            want(pr, "unclear transfer line", home, "may or may not have gone out")
            want(pr, "unsaved payment line", home, "could not be saved yet")
            if p.locator("#health button").count() != 2:
                pr.append("only the unclear transfer gets buttons (It arrived / It did not arrive)")
            # Not confirming does nothing.
            p.click('#health button:text-is("It did not arrive")'); p.wait_for_timeout(200)
            p.click('#dlg-back button:text-is("Not yet")'); p.wait_for_timeout(200)
            if count(calls, "POST", "/admin/transfer-outcome") != 0:
                pr.append("nothing may be sent to the server until the answer is confirmed")
            p.click('#health button:text-is("It arrived")'); p.wait_for_timeout(200)
            p.click('#dlg-back button:text-is("Yes")'); p.wait_for_timeout(400)
            if count(calls, "POST", "/admin/transfer-outcome") != 1:
                pr.append("confirming must send the answer once")
            else:
                body = json.loads([c for c in calls if c[1] == "/admin/transfer-outcome"][0][2] or "{}")
                if body.get("outcome") != "arrived": pr.append(f"wrong answer sent: {body}")

        ok &= run_case(pw, "Home: an unclear transfer and an unsaved payment are plain red lines; the two buttons ask first and send the answer once",
                       unclear_handler, c_unclear)

        # Home: the WooCommerce plugin is older than the server -> a yellow line with the steps.
        def plugin_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                return 200, {"checks": [
                    {"id": "wallet", "level": "ok", "title": "Wallet is connected", "detail": ""},
                    {"id": "plugin", "level": "warn", "title": "Your WooCommerce plugin is older than your payment server",
                     "detail": "Your shop has version 0.3.3-rc6 of the plugin and this server is 0.3.4-rc1. Payments keep working.",
                     "steps": ["On your payment server (this page): download ebp-bitcoin-woocommerce.zip from https://github.com/reya01/easy_bitcoin_payments/releases and open the top release.",
                               "On your WooCommerce site: Plugins, Add New Plugin, Upload Plugin, choose that file and press Install Now.",
                               "When WordPress says the plugin is already installed, choose Replace current with uploaded."]},
                ], "counters": {}, "wallet": {}, "mode": "test", "usd_per_btc": 67000}
            return signed_in(path, req, calls)

        def c_plugin(p, pr, calls):
            home = p.inner_text("#health")
            want(pr, "plugin line", home, "older than your payment server")
            want(pr, "steps", home, "Replace current with uploaded")
            if "1 thing needs a look" not in home: pr.append("the plugin line counts as one thing to look at")
            items = p.locator("#health ol.check-steps li").count()
            if items != 3: pr.append(f"the steps must be a numbered list of 3: {items}")
            links = p.locator("#health ol.check-steps a")
            if links.count() != 1: pr.append(f"the releases address must be a link: {links.count()}")
            else:
                href = links.first.get_attribute("href")
                if href != "https://github.com/reya01/easy_bitcoin_payments/releases": pr.append(f"wrong link: {href}")
                if links.first.get_attribute("rel") != "noopener noreferrer" or links.first.get_attribute("target") != "_blank":
                    pr.append("the link must open in a new tab without the opener")
            if p.locator("#health .check-ok ol").count(): pr.append("a green line shows no steps")

        ok &= run_case(pw, "Home: an older WooCommerce plugin is a yellow line with numbered steps and a link to the releases",
                       plugin_handler, c_plugin)

        # Get Paid tab: visible by default, always labeled Get Paid, with the Pay Pages and Invoices
        # switches on that tab; starter templates, live-list-first layout, More options drawer, pause,
        # and confirm-delete.
        pl_state = {"enabled": False, "inv_enabled": False, "links": []}
        def pl_handler(path, req, calls):
            if path == "/api/v1/admin/invoices/settings":
                return 200, {"enabled": pl_state["inv_enabled"], "currencies": ["USD"], "next_number": "1", "customer_names": []}
            if path == "/api/v1/admin/invoices/enabled" and req.method == "POST":
                pl_state["inv_enabled"] = bool(json.loads(req.post_data or "{}").get("enabled"))
                return 200, {"enabled": pl_state["inv_enabled"]}
            if path == "/api/v1/admin/pay-links":
                if req.method == "POST":
                    b = json.loads(req.post_data or "{}")
                    item = {
                        "id": "pl_test1", "store_id": "st_1",
                        "slug": b["slug"], "title": b["title"], "description": b.get("description", ""),
                        "currency": b.get("currency", "USD"), "fixed_amount": b.get("fixed_amount"),
                        "presets": b.get("presets", []), "allow_custom": b.get("allow_custom", True),
                        "min_sats": 1000, "max_sats": None, "allow_note": b.get("allow_note", False),
                        "return_url": b.get("return_url"),
                        "active": True, "created_at": 1700000000, "updated_at": 1700000000,
                    }
                    pl_state["links"].append(item)
                    return 201, item
                return 200, {"enabled": pl_state["enabled"], "public_base": "https://pay.example.com", "links": pl_state["links"]}
            if path == "/api/v1/admin/pay-links/enabled" and req.method == "POST":
                pl_state["enabled"] = bool(json.loads(req.post_data or "{}").get("enabled"))
                return 200, {"enabled": pl_state["enabled"]}
            if path == "/api/v1/admin/pay-links/pl_test1/toggle" and req.method == "POST":
                act = bool(json.loads(req.post_data or "{}").get("active"))
                for l in pl_state["links"]:
                    if l["id"] == "pl_test1": l["active"] = act
                return 200, {"active": act}
            if path == "/api/v1/admin/pay-links/pl_test1" and req.method == "DELETE":
                pl_state["links"] = [l for l in pl_state["links"] if l["id"] != "pl_test1"]
                return 204, None
            return signed_in(path, req, calls)

        def c_pay_links(p, pr, calls):
            if not p.is_visible("#tab-inv"): pr.append("Get Paid tab must be visible by default while both Invoices and Pay Pages are off")
            if p.inner_text("#tab-inv").strip() != "Get Paid": pr.append(f"tab must always say Get Paid: {p.inner_text('#tab-inv')!r}")
            p.click("#tab-inv"); p.wait_for_timeout(400)
            want(pr, "Pay Pages switch is on the Get Paid tab", p.inner_text("#pay-links-card"), "Turn Pay Pages on")
            want(pr, "Invoices switch is on the Get Paid tab", p.inner_text("#inv-set"), "Turn invoices on")
            if p.is_visible("#fold-inv-links") or p.is_visible("#fold-manual-inv"): pr.append("feature content must stay hidden while both are off")
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(300)
            if p.is_visible("#inv-set") or p.is_visible("#pay-links-card"): pr.append("feature switches must not be in Settings")
            if p.query_selector("#fold-inv") or p.query_selector("#fold-pay-links"): pr.append("Settings must not keep Invoices or Pay Pages folds")
            p.click("#tab-inv"); p.wait_for_timeout(300)
            want(pr, "off by default", p.inner_text("#pay-links-card"), "Turn Pay Pages on")
            p.click('#pay-links-card button:text-is("Turn Pay Pages on")'); p.wait_for_timeout(400)
            if not p.is_visible("#tab-inv"): pr.append("Get Paid tab must stay visible once turned on")
            want(pr, "tab still says Get Paid when Pay Pages is on", p.inner_text("#tab-inv"), "Get Paid")
            if p.inner_text("#tab-inv").strip() != "Get Paid": pr.append(f"tab must say Get Paid, not an adaptive label: {p.inner_text('#tab-inv')!r}")
            p.click("#tab-inv"); p.wait_for_timeout(400)
            if p.is_visible("#fold-manual-inv"): pr.append("Invoices fold must stay hidden while Invoices is off")
            if not p.is_visible("#fold-inv-links"): pr.append("Pay Pages section must show once turned on")
            want(pr, "directory shown straight away (single-view)", p.inner_text("#inv-links-body"), "https://pay.example.com/pay")
            if p.locator('#inv-links-body button:text-is("Copy main link")').count():
                pr.append("empty Pay Pages must hide Copy main link until at least one page exists")
            want(pr, "empty state shows starter templates", p.inner_text("#pl-empty"), "Tip / Coffee")
            # Click Fixed price starter (One-page store), test auto-slug from title, then switch to Simple pay page and Tip / Coffee starter.
            p.click('#pl-empty button[data-tpl="fixed"]'); p.wait_for_timeout(200)
            if p.input_value("#pl-fixed") != "25" or p.is_visible("#pl-custom") or p.is_visible("#pl-presets-box") or p.is_visible("#pl-tpl-box"): pr.append("Fixed price template sets fixed=25 and hides quick-pick/custom/starters")
            if not p.evaluate("document.getElementById('pl-more').open"): pr.append("One-page store mode must open More options so optional visitor note is visible")
            want(pr, "create shipping hint explains no street addresses", p.inner_text("#pl-shipping-box"), "does not collect street addresses")
            p.fill("#pl-title", "Support My Podcast!")
            if p.input_value("#pl-slug") != "support-my-podcast": pr.append("typing title auto-fills slug")
            p.click('#pl-create-card [data-pl-kind="simple"]'); p.wait_for_timeout(100)
            p.click('#pl-create-card button[data-tpl="coffee"]'); p.wait_for_timeout(150)
            if p.input_value("#pl-title") != "Buy me a coffee": pr.append("Tip / Coffee template pre-fills title")
            if p.input_value("#pl-slug") != "coffee": pr.append("Tip / Coffee template pre-fills slug")
            if p.input_value("#pl-presets") != "3, 5, 10": pr.append("Tip / Coffee template pre-fills presets")
            # Switching currency updates untouched starter amounts so SATS and JPY are never dust.
            p.select_option("#pl-cur", "SATS"); p.wait_for_timeout(100)
            if p.input_value("#pl-presets") != "5000, 10000, 25000": pr.append("SATS currency should switch Tip / Coffee presets to 5000, 10000, 25000")
            p.select_option("#pl-cur", "JPY"); p.wait_for_timeout(100)
            if p.input_value("#pl-presets") != "500, 1000, 2000": pr.append("JPY currency should switch Tip / Coffee presets to 500, 1000, 2000")
            p.select_option("#pl-cur", "USD"); p.wait_for_timeout(100)
            if p.input_value("#pl-presets") != "3, 5, 10": pr.append("switching back to USD should restore 3, 5, 10")
            if p.evaluate("document.getElementById('pl-more').open"): pr.append("More options must start collapsed")
            p.click("#pl-more summary"); p.wait_for_timeout(150)
            want(pr, "return helper visible", p.inner_text("#pl-more"), "Leave blank to return them to this pay page.")
            bad_inputs = p.evaluate("""() => {
                const curW = document.getElementById('pl-cur').getBoundingClientRect().width;
                const bad = [];
                for (const [id, wantType] of [['pl-title','text'], ['pl-slug','text'], ['pl-desc','text'], ['pl-fixed','text'], ['pl-presets','text'], ['pl-return','text']]) {
                    const el = document.getElementById(id);
                    if (el.getAttribute('type') !== wantType) bad.push(id + ':type=' + el.getAttribute('type'));
                    if (Math.abs(el.getBoundingClientRect().width - curW) > 4) bad.push(id + ':width=' + Math.round(el.getBoundingClientRect().width) + '!==' + Math.round(curW));
                }
                return bad;
            }""")
            if bad_inputs: pr.append("Pay Pages inputs must be full-width styled: " + ", ".join(bad_inputs))
            p.fill("#pl-return", "https://example.org/thanks")
            p.click('#inv-links-body button:text-is("Create pay page")'); p.wait_for_timeout(400)
            want(pr, "created message stays visible", p.inner_text("#pl-msg"), "Pay page created.")
            if p.locator("#pl-create-card").count(): pr.append("creation form closes after creating a pay page")
            if not p.locator('#inv-links-body button:text-is("Copy main link")').count():
                pr.append("Copy main link must appear once at least one pay page exists")
            want(pr, "page listed", p.inner_text("#inv-links-body"), "Buy me a coffee")
            want(pr, "slug listed", p.inner_text("#inv-links-body"), "/pay/coffee")
            want(pr, "fiat presets formatted with 2 decimals", p.inner_text("#inv-links-body"), "USD · 3.00, 5.00, 10.00 + custom amount")
            want(pr, "return url listed", p.inner_text("#inv-links-body"), "Returns to https://example.org/thanks")
            if not p.locator('#pl-list-wrap a:text-is("Open")').count(): pr.append("active pay page shows Open link")
            p.click('#inv-links-body button:text-is("Pause")'); p.wait_for_timeout(400)
            want(pr, "paused pill shown", p.inner_text("#inv-links-body"), "Paused")
            if p.locator('#pl-list-wrap a:text-is("Open")').count(): pr.append("paused pay page must not show dead Open link")
            p.click('#inv-links-body button:text-is("Delete")'); p.wait_for_timeout(200)
            want(pr, "delete confirm dialog shown", p.inner_text("#dlg-back"), 'Delete "Buy me a coffee"?')
            p.click('#dlg-back button:text-is("Keep it")'); p.wait_for_timeout(200)
            want(pr, "page kept after cancel", p.inner_text("#inv-links-body"), "Buy me a coffee")
            p.click('#inv-links-body button:text-is("Delete")'); p.wait_for_timeout(200)
            p.click('#dlg-back button:text-is("Delete pay page")'); p.wait_for_timeout(400)
            if "Buy me a coffee" in p.inner_text("#inv-links-body"): pr.append("deleted pay page should disappear")
            # Now also turn Invoices on from the Get Paid tab -> both folds start collapsed.
            p.click("#tab-inv"); p.wait_for_timeout(300)
            want(pr, "Invoices switch stays on the Get Paid tab", p.inner_text("#inv-set"), "Turn invoices on")
            p.click('#inv-set button:text-is("Turn invoices on")'); p.wait_for_timeout(400)
            if p.inner_text("#tab-inv").strip() != "Get Paid": pr.append(f"tab must still say Get Paid when both are on: {p.inner_text('#tab-inv')!r}")
            want(pr, "Get Paid heading shown", p.inner_text("#inv-page-title"), "Get Paid")
            if p.evaluate("document.getElementById('fold-inv-links').open"): pr.append("Pay Pages fold must start closed when both are on")
            if p.evaluate("document.getElementById('fold-manual-inv').open"): pr.append("Invoices fold must start closed when both are on")
            want(pr, "Pay Pages can still be turned off from Get Paid tab", p.inner_text("#pay-links-card"), "Turn Pay Pages off")
            want(pr, "Invoices can still be turned off from Get Paid tab", p.inner_text("#inv-set"), "Turn invoices off")
            # Open Pay Pages fold, leave tab, come back -> auto-collapsed again.
            p.click("#fold-inv-links summary"); p.wait_for_timeout(150)
            if not p.evaluate("document.getElementById('fold-inv-links').open"): pr.append("Pay Pages fold opens on click")
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(250)
            p.click("#tab-inv"); p.wait_for_timeout(300)
            if p.evaluate("document.getElementById('fold-inv-links').open"): pr.append("Pay Pages fold must auto-collapse when leaving Get Paid tab")

        ok &= run_case(pw, "Get Paid & Pay Pages: tab on by default, switches on the tab, starter templates, live list first, pause, and confirm-delete",
                       pl_handler, c_pay_links)

        # ---- Pre-0.3.7 sad-path regression coverage ----
        login_step = {"n": 0}
        def login_err_handler(path, req, calls):
            if path == "/admin/session":
                return 200, {"authenticated": False, "password_set": True}
            if path == "/admin/login" and req.method == "POST":
                login_step["n"] += 1
                if login_step["n"] == 1:
                    return 429, {"error": {"message": "Too many sign-in attempts. Wait 5 minutes and try again."}}
                if login_step["n"] == 2:
                    return 500, {"error": {"message": "Server busy, please try again shortly."}}
                return 401, {"error": {"message": "invalid password"}}
            return None

        def c_login_errors(p, pr, calls):
            p.fill("#pw", "secret123"); p.click("#login-btn"); p.wait_for_timeout(300)
            t1 = p.inner_text("#login-err")
            want(pr, "429 preserves rate-limit reason", t1, "Too many sign-in attempts")
            if "didn't work" in t1.lower(): pr.append("429 must not falsely say password didn't work")
            p.fill("#pw", "secret123"); p.click("#login-btn"); p.wait_for_timeout(300)
            t2 = p.inner_text("#login-err")
            want(pr, "500 preserves server error", t2, "Server busy")
            if "didn't work" in t2.lower(): pr.append("500 must not falsely say password didn't work")
            p.fill("#pw", "wrong"); p.click("#login-btn"); p.wait_for_timeout(300)
            want(pr, "401 still says password didn't work", p.inner_text("#login-err"), "That password didn't work.")

        ok &= run_case(pw, "sign-in errors: 429 rate-limit and 500 preserve real message, 401 keeps friendly message",
                       login_err_handler, c_login_errors)

        sad_state = {"resolve_tries": 0, "resolved": False}
        def sad_paths_handler(path, req, calls):
            if path == "/api/v1/admin/settlements":
                return 200, []
            if path == "/admin/alerts/status":
                return 200, {"state": "off"}
            if path == "/admin/alerts/enable" and req.method == "POST":
                return 500, {"error": {"message": "Alert service temporarily unavailable."}}
            if path == "/api/v1/unmatched-payments":
                return 200, [{
                    "id": "um_1", "amount_sats": 5000, "rail": "ark", "reason": "late_after_expiry",
                    "source": "shop", "order_id": "42", "detected_at": "2026-12-16T00:00:00Z",
                    "resolved_at": "2026-12-16T01:00:00Z" if sad_state["resolved"] else None,
                }]
            if path == "/api/v1/unmatched-payments/um_1/resolve" and req.method == "POST":
                sad_state["resolve_tries"] += 1
                if sad_state["resolve_tries"] == 1:
                    return 500, {"error": {"message": "Temporary DB error."}}
                sad_state["resolved"] = True
                return 200, {"resolved": True}
            if path == "/api/v1/payout":
                return 200, {
                    "kind": "onchain",
                    "address": "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
                    "live": True,
                    "pool": {
                        "active_total": 2,
                        "active_remaining": 0,
                        "active_used": 2,
                        "exhausted": True,
                        "low": False,
                        "pending_count": 1,
                        "pending_effective_at": 1,
                        "decrypt_error": True,
                        "active_decrypt_error": False,
                        "pending_decrypt_error": True,
                    },
                }
            if path == "/api/v1/admin/status":
                return 200, {
                    "checks": [], "counters": {"unmatched_payments_open": 0 if sad_state["resolved"] else 1},
                    "wallet": {}, "mode": "test", "usd_per_btc": 67000,
                }
            return signed_in(path, req, calls)

        def c_sad_paths(p, pr, calls):
            # 1. Home: Routine upkeep empty state reassures owner about automatic barkd renewals.
            p.evaluate("document.getElementById('fold-upkeep').open = true"); p.wait_for_timeout(300)
            want(pr, "upkeep empty state explains automatic barkd renewal", p.inner_text("#upkeep"), "renews coins automatically in the background")
            # 2. No duplicate phone-home-msg DOM IDs.
            if p.evaluate("document.querySelectorAll('#phone-home-msg').length") > 1:
                pr.append("must not have duplicate #phone-home-msg IDs")
            # 3. Alerts tab: phone alerts enable failure re-enables button and shows error.
            p.click('#tabs button[data-v="alerts"]'); p.wait_for_timeout(400)
            p.click('#phone-set button:text-is("Turn phone alerts on")'); p.wait_for_timeout(350)
            want(pr, "phone enable error shown", p.inner_text("#phone-off-msg"), "Alert service temporarily unavailable")
            if p.is_disabled('#phone-set button:text-is("Turn phone alerts on")'):
                pr.append("Turn phone alerts on button must re-enable after error")
            # 4. Alerts tab: Mark as handled recovers from error, then clears #alert-badge on success.
            want(pr, "alert badge starts at 1", p.inner_text("#alert-badge"), "1")
            btn = p.locator('#unmatched button:text-is("Mark as handled")')
            btn.click(); p.wait_for_timeout(350)
            want(pr, "resolve error shown inside alert card", p.inner_text("#unmatched"), "Temporary DB error")
            if btn.is_disabled():
                pr.append("Mark as handled button must re-enable after error")
            btn.click(); p.wait_for_timeout(400)
            want(pr, "alert becomes handled", p.inner_text("#unmatched"), "handled")
            if p.is_visible("#alert-badge"):
                pr.append("alert badge must hide immediately after resolving the last open alert")
            # 5. Settings: Download a backup with empty password validates client-side without POSTing.
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(300)
            p.evaluate("document.getElementById('fold-backup').open = true"); p.wait_for_timeout(150)
            p.fill("#bk-admin", "")
            p.click("#bk-go"); p.wait_for_timeout(200)
            want(pr, "empty backup password validated client-side", p.inner_text("#bk-msg"), "Type your admin password first.")
            if count(calls, "POST", "/admin/backup") != 0:
                pr.append("empty backup password must not POST /admin/backup")
            # 6. Settings: exhausted active pool + pending-only decrypt error must not falsely say active list is still active.
            p.evaluate("document.getElementById('fold-payout').open = true"); p.wait_for_timeout(200)
            ptxt = p.inner_text("#po-pool-banner")
            want(pr, "pending-only decrypt error named", ptxt, "Your pending on-chain address list could not be read")
            want(pr, "exhausted active list accurately described", ptxt, "Your current address list is readable but used up")
            if "still active" in ptxt.lower():
                pr.append("exhausted active pool must not claim it is still active")

        ok &= run_case(pw, "sad paths: upkeep empty state, alerts & phone error recovery, live badge, empty backup password",
                       sad_paths_handler, c_sad_paths)

        # ---- Rich Pay Pages (Tier A micro-store) dashboard UI ----
        rich_pl = {
            "enabled": True,
            "links": [
                {
                    "id": "pl_oversold", "store_id": "st_1", "kind": "store",
                    "slug": "zine", "title": "Bitcoin Zine", "description": "Issue 1",
                    "currency": "USD", "fixed_amount": "15", "presets": [], "allow_custom": False,
                    "min_sats": 1000, "max_sats": None, "allow_note": False, "return_url": None,
                    "allow_quantity": True, "max_quantity": 5, "stock_limit": 3, "sold_count": 4,
                    "closes_at": None, "show_in_directory": True, "hide_when_sold_out": False,
                    "sort_order": -2, "image_version": "0123456789ab",
                    "active": True, "created_at": 1700000000, "updated_at": 1700000000,
                },
                {
                    "id": "pl_paused", "store_id": "st_1", "kind": "simple",
                    "slug": "paused-pin", "title": "Paused Pin", "description": "Limited enamel pin",
                    "currency": "USD", "fixed_amount": "10", "presets": [], "allow_custom": False,
                    "min_sats": 1000, "max_sats": None, "allow_note": False, "return_url": None,
                    "allow_quantity": False, "max_quantity": 10, "stock_limit": None, "sold_count": 3,
                    "closes_at": None, "show_in_directory": True, "hide_when_sold_out": False,
                    "sort_order": 0, "image_version": "fedcba987654",
                    "active": False, "created_at": 1700000001, "updated_at": 1700000001,
                },
            ],
            "orders": [
                {
                    "invoice_id": "inv_ord_1",
                    "pay_link_id": "pl_oversold",
                    "pay_link_slug": "zine",
                    "pay_link_title": "Bitcoin Zine",
                    "quantity": 2,
                    "status": "overpaid",
                    "amount_sats": 44776,
                    "paid_sats": 45776,
                    "fiat_currency": "USD",
                    "fiat_amount": "30.00",
                    "shipping_display": "USD 4.50",
                    "note": "Ship fast",
                    "receipt_ref": "RCPT-2026-0001",
                    "buyer_contact": {"email": "buyer@example.com", "handle": "@satoshi"},
                    "paid_at": "2026-12-27T18:00:00Z",
                    "handled_at": None,
                }
            ],
            "last_create": None,
            "last_patch": None,
            "patch_count": 0,
            "img_uploads": 0,
            "img_deletes": 0,
            "contact_clears": 0,
        }
        def rich_pl_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                oversold_n = sum(
                    1 for l in rich_pl["links"]
                    if l.get("stock_limit") is not None and (l.get("sold_count") or 0) > l["stock_limit"]
                )
                open_orders_n = sum(1 for o in rich_pl["orders"] if not o.get("handled_at"))
                return 200, {"checks": [], "counters": {"oversold_pay_links": oversold_n, "pay_link_orders_open": open_orders_n}, "wallet": {}, "mode": "test", "usd_per_btc": 67000}
            if path == "/api/v1/admin/invoices/settings":
                return 200, {"enabled": False, "currencies": ["USD"], "next_number": "1", "customer_names": []}
            if path == "/api/v1/admin/pay-links/enabled" and req.method == "POST":
                b = json.loads(req.post_data or "{}")
                rich_pl["enabled"] = bool(b.get("enabled", False))
                return 200, {"enabled": rich_pl["enabled"]}
            if path == "/api/v1/admin/pay-links/orders" and req.method == "GET":
                open_orders_n = sum(1 for o in rich_pl["orders"] if not o.get("handled_at"))
                return 200, {"orders": rich_pl["orders"], "open_count": open_orders_n}
            if path == "/api/v1/admin/pay-links/orders/inv_ord_1/handle" and req.method == "POST":
                b = json.loads(req.post_data or "{}")
                handled = bool(b.get("handled", True))
                clear_c = bool(b.get("clear_contact", False))
                o = rich_pl["orders"][0]
                o["handled_at"] = "2026-12-27T18:05:00Z" if handled else None
                cleared = False
                if clear_c and o.get("buyer_contact"):
                    o["buyer_contact"] = None
                    cleared = True
                open_orders_n = sum(1 for x in rich_pl["orders"] if not x.get("handled_at"))
                return 200, {"handled": handled, "contact_cleared": cleared, "open_count": open_orders_n}
            if path == "/api/v1/admin/invoices/inv_ord_1/contact" and req.method == "DELETE":
                rich_pl["contact_clears"] += 1
                rich_pl["orders"][0]["buyer_contact"] = None
                return 200, {"cleared": True}
            if path == "/api/v1/admin/pay-links":
                if req.method == "POST":
                    b = json.loads(req.post_data or "{}")
                    rich_pl["last_create"] = b
                    item = {
                        "id": "pl_new_mug", "store_id": "st_1",
                        "kind": b.get("kind", "simple"),
                        "slug": b["slug"], "title": b["title"], "description": b.get("description", ""),
                        "currency": b.get("currency", "USD"), "fixed_amount": b.get("fixed_amount"),
                        "shipping_amount": b.get("shipping_amount"),
                        "shipping_note": b.get("shipping_note"),
                        "presets": b.get("presets", []), "allow_custom": b.get("allow_custom", True),
                        "min_sats": 1000, "max_sats": None, "allow_note": b.get("allow_note", False),
                        "return_url": b.get("return_url"),
                        "allow_quantity": b.get("allow_quantity", False),
                        "max_quantity": b.get("max_quantity", 10),
                        "stock_limit": b.get("stock_limit"), "sold_count": 0,
                        "closes_at": b.get("closes_at"),
                        "show_in_directory": b.get("show_in_directory", True),
                        "hide_when_sold_out": b.get("hide_when_sold_out", False),
                        "sort_order": b.get("sort_order", 0),
                        "require_contact": b.get("require_contact", False),
                        "image_version": None,
                        "active": True, "created_at": 1700000010, "updated_at": 1700000010,
                    }
                    rich_pl["links"].append(item)
                    return 201, item
                return 200, {"enabled": rich_pl["enabled"], "public_base": "https://pay.example.com", "links": rich_pl["links"]}
            if path == "/api/v1/admin/pay-links/pl_oversold" and req.method == "PATCH":
                b = json.loads(req.post_data or "{}")
                rich_pl["last_patch"] = b
                rich_pl["patch_count"] += 1
                for l in rich_pl["links"]:
                    if l["id"] == "pl_oversold":
                        for k in ("kind", "title", "description", "fixed_amount", "shipping_amount", "shipping_note", "return_url", "allow_note", "allow_quantity",
                                  "max_quantity", "stock_limit", "closes_at", "show_in_directory",
                                  "hide_when_sold_out", "sort_order", "require_contact"):
                            if k in b: l[k] = b[k]
                        return 200, l
                return 404, {"error": {"message": "not found"}}
            if path.startswith("/api/v1/admin/pay-links/") and path.endswith("/image"):
                lid = path.split("/")[5]
                if req.method == "GET":
                    for l in rich_pl["links"]:
                        if l["id"] == lid and l.get("image_version"):
                            return 200, PNG_BYTES
                    return 404, {"error": {"message": "not found"}}
                if req.method == "POST":
                    rich_pl["img_uploads"] += 1
                    for l in rich_pl["links"]:
                        if l["id"] == lid:
                            l["image_version"] = f"abcdef{rich_pl['img_uploads']:06x}"
                            return 200, l
                if req.method == "DELETE":
                    rich_pl["img_deletes"] += 1
                    for l in rich_pl["links"]:
                        if l["id"] == lid:
                            l["image_version"] = None
                            return 200, l
                return 404, {"error": {"message": "not found"}}
            return signed_in(path, req, calls)

        def c_rich_pay_pages_store_ui(p, pr, calls):
            p.wait_for_timeout(300)
            # 0. Home's Needs attention card surfaces Orders to fulfill & Oversold pay pages, and #inv-badge flags Get Paid tab.
            want(pr, "Home surfaces orders to fulfill", p.inner_text("#attention"), "Orders to fulfill")
            want(pr, "Home surfaces oversold pay pages", p.inner_text("#attention"), "Oversold pay pages")
            if not p.is_visible("#inv-badge") or p.inner_text("#inv-badge").strip() != "1":
                pr.append(f"#inv-badge must show '1' for open store order, got visible={p.is_visible('#inv-badge')} text={p.inner_text('#inv-badge')!r}")
            p.click('#attention [role="button"]:has-text("Orders to fulfill")'); p.wait_for_timeout(450)
            if not p.evaluate("document.getElementById('fold-inv-links').open"):
                pr.append("clicking Home's Orders to fulfill row must keep #fold-inv-links open")
            if not p.locator('#inv-links-body button:text-is("How One-page store works")').count():
                pr.append("Pay Pages top bar must include 'How One-page store works' Help shortcut")

            # 0b. Orders to fulfill checklist renders open overpaid order with extra sats, marks processed with neutral badge & 90-day note, supports undo & confirmed Clear contact.
            want(pr, "Orders to fulfill heading rendered", p.inner_text("#pl-orders-wrap"), "Orders to fulfill (1)")
            want(pr, "order title and qty rendered", p.inner_text("#pl-open-orders"), "Bitcoin Zine × 2")
            want(pr, "overpaid order shows expected + extra sats", p.inner_text("#pl-open-orders"), "45,776 sats (expected 44,776, +1,000 sats extra)")
            want(pr, "overpaid order shows calm next-action guidance", p.inner_text("#pl-open-orders"), "Buyer sent extra — fulfill as usual, or reach out to refund the difference.")
            want(pr, "order shows included flat shipping", p.inner_text("#pl-open-orders"), "incl. USD 4.50 shipping")
            want(pr, "order buyer contact rendered", p.inner_text("#pl-open-orders"), "buyer@example.com · @satoshi")
            if not p.locator('[data-pl-order-contact="inv_ord_1"] button:text-is("Copy email")').count():
                pr.append("order card with email must show Copy email button")
            if not p.locator('[data-pl-order-contact="inv_ord_1"] a:text-is("Email buyer")[href^="mailto:buyer@example.com"]').count():
                pr.append("order card with email must show Email buyer mailto link")
            if not p.locator('[data-pl-order-contact="inv_ord_1"] button:text-is("Copy @handle")').count():
                pr.append("order card with X handle must show Copy @handle button")
            want(pr, "order note rendered", p.inner_text("#pl-open-orders"), "Note: Ship fast")
            p.click('[data-pl-handle="inv_ord_1"]'); p.wait_for_timeout(250)
            if p.is_visible("#inv-badge"):
                pr.append("#inv-badge must hide once all store orders are marked processed")
            want(pr, "processed flash notes 90-day contact retention", p.inner_text("#pl-ord-msg"), "90 days")
            want(pr, "all caught up empty state shown", p.inner_text("#pl-open-orders"), "All caught up")
            if p.evaluate("document.getElementById('fold-handled-pl-orders').open"):
                pr.append("Processed orders fold must start collapsed")
            want(pr, "processed fold summary shows count", p.inner_text("#fold-handled-pl-orders summary"), "Processed orders (1)")
            p.click("#fold-handled-pl-orders summary"); p.wait_for_timeout(150)
            want(pr, "processed overpaid order shows neutral Processed · Overpaid pill", p.inner_text("#fold-handled-pl-orders"), "Processed · Overpaid")
            if p.locator("#fold-handled-pl-orders .st.st-warn").count():
                pr.append("processed overpaid order must drop warning .st-warn pill once handled")
            p.click('[data-pl-reopen="inv_ord_1"]'); p.wait_for_timeout(250)
            if not p.is_visible("#inv-badge") or p.inner_text("#inv-badge").strip() != "1":
                pr.append("#inv-badge must return to '1' after Mark unprocessed")
            p.click('[data-pl-clear-contact="inv_ord_1"]'); p.wait_for_timeout(150)
            want(pr, "unprocessed Clear contact warns before deleting", p.inner_text("#dlg-body"), "not marked processed yet")
            p.click('#dlg-back button:text-is("Keep contact")'); p.wait_for_timeout(150)
            if rich_pl["contact_clears"] != 0:
                pr.append("canceling Clear contact dialog must not delete buyer contact")
            p.click('[data-pl-clear-contact="inv_ord_1"]'); p.wait_for_timeout(150)
            p.click('#dlg-back button:text-is("Delete contact")'); p.wait_for_timeout(250)
            if rich_pl["contact_clears"] != 1:
                pr.append("Clear contact on order must call DELETE /api/v1/admin/invoices/{id}/contact")
            if p.locator('[data-pl-order-contact="inv_ord_1"]').count():
                pr.append("buyer contact row must disappear after Clear contact")
            p.click('[data-pl-handle="inv_ord_1"]'); p.wait_for_timeout(250)

            # 1. Existing oversold store page renders One-page store pill, red .st.st-bad pill, and admin thumbnail;
            #    simple item with sold_count=3 renders "3 paid" (not "3 sold") and loads paused thumbnail cleanly.
            want(pr, "One-page store pill rendered", p.inner_text('#pl-list-wrap [data-pl-slug="zine"]'), "One-page store")
            want(pr, "oversold pill rendered", p.inner_text("#pl-list-wrap"), "Oversold (4 / 3)")
            simple_txt = p.inner_text('#pl-list-wrap [data-pl-slug="paused-pin"]')
            want(pr, "simple pay page shows '3 paid' pill", simple_txt, "3 paid")
            if "3 sold" in simple_txt or "One-page store" in simple_txt:
                pr.append(f"simple pay page should not say '3 sold' or 'One-page store': {simple_txt!r}")
            bad_bg = p.evaluate("""(() => {
                var el = document.querySelector('#pl-list-wrap .st.st-bad');
                return el ? getComputedStyle(el).backgroundColor : '';
            })()""")
            if bad_bg != "rgb(163, 29, 51)":
                pr.append(f".st.st-bad must render in red var(--bad) rgb(163, 29, 51), got {bad_bg!r}")
            if not p.locator('#pl-list-wrap img.pl-thumb[src="/api/v1/admin/pay-links/pl_oversold/image?v=0123456789ab"]').count():
                pr.append("item thumbnail must use admin image endpoint")
            paused_thumb_w = p.evaluate("""(() => {
                var img = document.querySelector('#pl-list-wrap [data-pl-slug="paused-pin"] img.pl-thumb');
                return img ? img.naturalWidth : 0;
            })()""")
            if paused_thumb_w <= 0:
                pr.append(f"paused item thumbnail must load cleanly via admin image route, got naturalWidth={paused_thumb_w}")

            # 2. Edit / Restock drawer shows immutable-fields note & live kind hint, preserves unsaved input across Remove photo / Upload photo,
            #    rejects non-image small files & invalid numbers (1e3 / 5.5), and auto-uploads chosen photo on Save changes.
            p.click('#pl-list-wrap [data-pl-slug="zine"] button:text-is("Edit / Restock")'); p.wait_for_timeout(200)
            if p.input_value('[data-pl-edit-kind="zine"]') != "store":
                pr.append("Edit / Restock must select current kind='store'")
            want(pr, "edit drawer shows immutable fields note", p.inner_text('[data-pl-edit-box="zine"]'), "cannot be changed after creation")
            want(pr, "edit drawer shipping hint notes no street addresses", p.inner_text('[data-pl-edit-box="zine"]'), "does not collect street addresses")
            want(pr, "edit drawer shows sold count hint", p.inner_text('[data-pl-edit-box="zine"]'), "Sold so far: 4")
            if p.input_value('[data-pl-edit-price="zine"]') != "15.00":
                pr.append(f"Edit / Restock must prefill current price '15.00', got {p.input_value('[data-pl-edit-price=\"zine\"]')!r}")
            p.select_option('[data-pl-edit-kind="zine"]', "simple"); p.wait_for_timeout(100)
            if p.input_value('[data-pl-edit-stock="zine"]') != "" or p.is_checked('[data-pl-edit-contact="zine"]'):
                pr.append("switching Store->Simple must auto-clear store-only fields")
            want(pr, "switching Store->Simple explains cleared store options", p.inner_text('[data-pl-edit-kind-hint="zine"]'), "were cleared for Simple mode")
            p.check('[data-pl-edit-contact="zine"]'); p.wait_for_timeout(50)
            want(pr, "re-enabling contact in Simple mode warns owner", p.inner_text('[data-pl-edit-kind-hint="zine"]'), "turning off buyer contact, shipping, stock limit, and quantity")
            p.select_option('[data-pl-edit-kind="zine"]', "store"); p.wait_for_timeout(100)
            p.fill('[data-pl-edit-title="zine"]', "Bitcoin Zine (Restocked)")
            p.fill('[data-pl-edit-price="zine"]', "19.50")
            p.fill('[data-pl-edit-shipping="zine"]', "4.50")
            p.fill('[data-pl-edit-shipping-note="zine"]', "Continental 48 US states only.")
            p.fill('[data-pl-edit-stock="zine"]', "10")
            p.check('[data-pl-edit-contact="zine"]')
            p.click('[data-pl-edit-box="zine"] button:text-is("Remove photo")'); p.wait_for_timeout(300)
            if rich_pl["img_deletes"] != 1:
                pr.append("Remove photo must call DELETE /api/v1/admin/pay-links/{id}/image")
            if p.locator('#pl-list-wrap [data-pl-slug="zine"] img.pl-thumb').count():
                pr.append("thumbnail must disappear in-place after photo removal")
            if p.input_value('[data-pl-edit-title="zine"]') != "Bitcoin Zine (Restocked)" or p.input_value('[data-pl-edit-price="zine"]') != "19.50" or p.input_value('[data-pl-edit-shipping="zine"]') != "4.50" or p.input_value('[data-pl-edit-shipping-note="zine"]') != "Continental 48 US states only." or p.input_value('[data-pl-edit-stock="zine"]') != "10":
                pr.append("Remove photo must NOT wipe unsaved edits inside the open Edit / Restock drawer")

            # Small non-image file must be rejected client-side BEFORE upload (MIME check runs before size fast-path).
            p.set_input_files('[data-pl-edit-photo="zine"]', {"name": "notes.txt", "mimeType": "text/plain", "buffer": b"hello"})
            p.click('[data-pl-edit-box="zine"] button:text-is("Upload photo")'); p.wait_for_timeout(150)
            if rich_pl["img_uploads"] != 0:
                pr.append("non-image file under 250 KB must be rejected client-side before POST .../image")
            want(pr, "MIME error shown for non-image file", p.inner_text('[data-pl-edit-msg="zine"]'), "PNG, JPEG or WebP")

            # Blank price must be rejected client-side before PATCH.
            p.fill('[data-pl-edit-price="zine"]', "   ")
            p.click('[data-pl-edit-box="zine"] button:text-is("Save changes")'); p.wait_for_timeout(150)
            if rich_pl["patch_count"] != 0:
                pr.append("blank price edit must be rejected without sending PATCH")
            want(pr, "blank price edit error shown", p.inner_text('[data-pl-edit-msg="zine"]'), "Enter a fixed price per item.")
            p.fill('[data-pl-edit-price="zine"]', "19.50")

            # Invalid numeric strings (1e3, 5.5) must be blocked client-side before PATCH.
            for bad_stock in ("1e3", "5.5"):
                p.evaluate("""(val) => {
                    var inp = document.querySelector('[data-pl-edit-stock="zine"]');
                    inp.value = val;
                }""", bad_stock)
                p.click('[data-pl-edit-box="zine"] button:text-is("Save changes")'); p.wait_for_timeout(150)
                if rich_pl["patch_count"] != 0:
                    pr.append(f"bad stock {bad_stock!r} must be rejected without sending PATCH")
                want(pr, f"error shown for bad stock {bad_stock}", p.inner_text('[data-pl-edit-msg="zine"]'), "whole number")

            # Choose a new photo and click Save changes directly (no separate Upload click): must PATCH AND upload photo!
            p.fill('[data-pl-edit-stock="zine"]', "10")
            p.set_input_files('[data-pl-edit-photo="zine"]', {"name": "zine-new.png", "mimeType": "image/png", "buffer": PNG_BYTES})
            p.click('[data-pl-edit-box="zine"] button:text-is("Save changes")'); p.wait_for_timeout(450)
            want(pr, "restocked pill clears oversold", p.inner_text("#pl-list-wrap"), "4 / 10 sold")
            want(pr, "updated price rendered on card after PATCH", p.inner_text('#pl-list-wrap [data-pl-slug="zine"]'), "USD 19.50 + USD 4.50 shipping")
            want(pr, "updated shipping note rendered on card after PATCH", p.inner_text('#pl-list-wrap [data-pl-slug="zine"]'), "Shipping note: Continental 48 US states only.")
            want(pr, "Contact required subtitle rendered after PATCH", p.inner_text('#pl-list-wrap [data-pl-slug="zine"]'), "Contact required")
            if "Oversold" in p.inner_text("#pl-list-wrap"):
                pr.append("Oversold pill must clear once restocked above sold_count")
            if not rich_pl["last_patch"] or rich_pl["last_patch"].get("fixed_amount") != "19.50" or rich_pl["last_patch"].get("shipping_amount") != "4.50" or rich_pl["last_patch"].get("shipping_note") != "Continental 48 US states only." or rich_pl["last_patch"].get("stock_limit") != 10 or not rich_pl["last_patch"].get("require_contact") or rich_pl["last_patch"].get("kind") != "store":
                pr.append(f"PATCH must send kind='store', fixed_amount='19.50', shipping_amount='4.50', shipping_note, stock_limit=10 and require_contact=True, got {rich_pl['last_patch']!r}")
            if rich_pl["img_uploads"] != 1:
                pr.append("Save changes with a chosen photo file must auto-upload it via POST .../image")
            if not p.locator('#pl-list-wrap [data-pl-slug="zine"] img.pl-thumb').count():
                pr.append("thumbnail must render after Save changes auto-uploads the chosen photo")

            # Tab-switch must close an open Edit / Restock drawer cleanly even within the 30s SWR window.
            p.click('#pl-list-wrap [data-pl-slug="zine"] button:text-is("Edit / Restock")'); p.wait_for_timeout(150)
            if not p.locator('[data-pl-edit-box="zine"]').count():
                pr.append("edit drawer should open")
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(250)
            p.click("#tab-inv"); p.wait_for_timeout(300)
            if p.locator('[data-pl-edit-box="zine"]').count():
                pr.append("leaving the Get Paid tab must clear PL.editingFor so the edit drawer closes")

            # 3. Create form: defaults to Simple pay page, shows beginner-friendly One-page store (Early testing) option,
            #    auto-opens Store options & checks quantity, buyer contact, and optional note by default when One-page store is picked,
            #    rejects past close dates, and creates One-page store with photo and flat shipping.
            p.click('#inv-links-body button:text-is("+ New pay page")'); p.wait_for_timeout(200)
            store_card_txt = p.inner_text('#pl-create-card [data-pl-kind="store"]')
            want(pr, "One-page store title visible", store_card_txt, "One-page store")
            want(pr, "One-page store Early testing badge visible", store_card_txt, "Early testing")
            want(pr, "One-page store beginner-friendly subtitle visible", store_card_txt, "Sell a product, service, or ticket on one simple page.")
            if p.get_attribute('#pl-create-card [data-pl-kind="simple"]', "aria-pressed") != "true":
                pr.append("Simple pay page must be selected by default on + New pay page")
            if p.is_checked("#pl-require-contact") or p.is_checked("#pl-note") or p.is_checked("#pl-allow-qty") or not p.is_checked("#pl-custom"):
                pr.append("Default Simple pay page must have require_contact, allow_note, allow_quantity unchecked and allow_custom checked")
            if p.is_visible("#pl-kind-note") or p.is_visible("#pl-shipping-box"):
                pr.append("Early testing store note and flat shipping box must hide while Simple pay page is selected")
            if p.evaluate("document.getElementById('pl-store-opts').open"):
                pr.append("One-page store options fold must start collapsed in Simple mode")
            # Clicking Fixed price template fills fixed price & highlights template (with aria-pressed); switching back to Simple must clear both!
            p.click('#pl-create-card button[data-tpl="fixed"]'); p.wait_for_timeout(100)
            if p.get_attribute('#pl-create-card [data-pl-kind="store"]', "aria-pressed") != "true" or not p.input_value("#pl-fixed"):
                pr.append("Fixed price template must switch to One-page store and fill #pl-fixed")
            if not p.is_checked("#pl-allow-qty") or not p.is_checked("#pl-require-contact") or not p.is_checked("#pl-note"):
                pr.append("Fixed price template must default allow_quantity, require_contact, and allow_note to checked")
            if p.get_attribute('#pl-create-card button[data-tpl="fixed"]', "aria-pressed") != "true":
                pr.append("Starter template button must set aria-pressed='true' when active")
            p.click('#pl-create-card [data-pl-kind="simple"]'); p.wait_for_timeout(100)
            if "on" in (p.get_attribute('#pl-create-card button[data-tpl="fixed"]', "class") or "").split():
                pr.append("Switching top kind picker must clear starter template .on highlight")
            if p.get_attribute('#pl-create-card button[data-tpl="fixed"]', "aria-pressed") != "false":
                pr.append("Switching top kind picker must reset starter template aria-pressed='false'")
            if p.input_value("#pl-fixed") != "" or p.is_checked("#pl-require-contact") or p.is_checked("#pl-note") or p.is_checked("#pl-allow-qty") or not p.is_checked("#pl-custom"):
                pr.append("Switching to Simple must clear untouched fixed price, uncheck store defaults, and check allow_custom")
            if p.evaluate("document.getElementById('pl-store-opts').open"):
                pr.append("Switching back to Simple with untouched store fields must collapse #pl-store-opts")
            # Now pick One-page store: #pl-store-opts auto-opens, quick-pick/custom-amount/starters hide, fixed price becomes "Price per item",
            # #pl-shipping-box shows, and Allow quantity selection, Require buyer contact, and Allow optional short note are all ON by default.
            p.click('#pl-create-card [data-pl-kind="store"]'); p.wait_for_timeout(100)
            if not p.is_checked("#pl-require-contact") or not p.is_checked("#pl-allow-qty") or not p.is_checked("#pl-note") or not p.is_visible("#pl-kind-note") or not p.is_visible("#pl-shipping-box"):
                pr.append("Picking One-page store must check require_contact, allow_quantity, and allow_note by default and show early-testing note + flat shipping")
            if p.is_disabled("#pl-allow-qty") or p.is_disabled("#pl-max-qty"):
                pr.append("One-page store mode must keep #pl-allow-qty and #pl-max-qty enabled by default")
            if p.is_visible("#pl-presets-box") or p.is_visible("#pl-custom") or p.is_visible("#pl-tpl-box"):
                pr.append("One-page store mode must hide Quick-pick buttons, custom amount checkbox, and tip/donation starters")
            if not p.evaluate("document.getElementById('pl-store-opts').open"):
                pr.append("Picking One-page store must auto-open #pl-store-opts")
            if p.inner_text('label[for="pl-fixed"]').strip() != "Price per item":
                pr.append(f"One-page store mode must relabel fixed price as 'Price per item', got {p.inner_text('label[for=\"pl-fixed\"]')!r}")
            p.fill("#pl-title", "Bitcoin Mug")
            # Blank price in One-page store mode must be refused client-side before POST.
            p.click('#inv-links-body button:text-is("Create pay page")'); p.wait_for_timeout(150)
            if rich_pl["last_create"] is not None:
                pr.append("One-page store with blank price must be rejected without POSTing")
            want(pr, "blank price error shown", p.inner_text("#pl-form-msg"), "Enter a fixed price per item.")
            p.fill("#pl-fixed", "18")
            p.fill("#pl-shipping", "6.00")
            p.fill("#pl-shipping-note", "We only ship to the continental 48 US states — email for elsewhere.")
            # Past close date must be rejected client-side before POST.
            p.fill("#pl-closes-at", "2020-01-01T12:00")
            p.click('#inv-links-body button:text-is("Create pay page")'); p.wait_for_timeout(150)
            if rich_pl["last_create"] is not None:
                pr.append("Past close date must be rejected without POSTing")
            want(pr, "past close date error shown", p.inner_text("#pl-form-msg"), "Close date is in the past")
            p.fill("#pl-closes-at", "")
            p.fill("#pl-max-qty", "4")
            p.fill("#pl-stock-limit", "25")
            p.check("#pl-hide-sold")
            p.fill("#pl-sort-order", "-5")
            p.set_input_files("#pl-photo", {"name": "mug.png", "mimeType": "image/png", "buffer": PNG_BYTES})
            p.click('#inv-links-body button:text-is("Create pay page")'); p.wait_for_timeout(450)
            if not rich_pl["last_create"]:
                pr.append("Create pay page must POST /api/v1/admin/pay-links")
            else:
                lc = rich_pl["last_create"]
                if lc.get("kind") != "store" or lc.get("shipping_amount") != "6.00" or lc.get("shipping_note") != "We only ship to the continental 48 US states — email for elsewhere." or lc.get("presets") != [] or lc.get("allow_custom") is not False or not lc.get("allow_quantity") or lc.get("max_quantity") != 4 or lc.get("stock_limit") != 25 or not lc.get("hide_when_sold_out") or lc.get("sort_order") != -5 or not lc.get("require_contact") or not lc.get("allow_note"):
                    pr.append(f"Rich store options mismatch in POST body: {lc!r}")
            if rich_pl["img_uploads"] != 2:
                pr.append("Selecting #pl-photo on create must auto-upload via POST .../image")
            want(pr, "new item shows stock pill", p.inner_text("#pl-list-wrap"), "0 / 25 sold")
            want(pr, "new item shows One-page store pill", p.inner_text('#pl-list-wrap [data-pl-slug="bitcoin-mug"]'), "One-page store")
            want(pr, "new item shows flat shipping subtitle", p.inner_text('#pl-list-wrap [data-pl-slug="bitcoin-mug"]'), "USD 18.00 + USD 6.00 shipping")
            want(pr, "new item shows shipping note", p.inner_text('#pl-list-wrap [data-pl-slug="bitcoin-mug"]'), "Shipping note: We only ship to the continental 48 US states — email for elsewhere.")
            want(pr, "new item shows Contact required subtitle", p.inner_text('#pl-list-wrap [data-pl-slug="bitcoin-mug"]'), "Contact required")
            if not p.locator('#pl-list-wrap [data-pl-slug="bitcoin-mug"] img.pl-thumb').count():
                pr.append("newly created item with photo must display thumbnail")

            # 4. Turning Pay Pages off while an open order exists must keep Orders to fulfill visible & actionable,
            #    and resolving the final order while off shows confirmation on #pl-set-msg.
            if not p.evaluate("document.getElementById('fold-handled-pl-orders').open"):
                p.click("#fold-handled-pl-orders summary"); p.wait_for_timeout(150)
            p.click('[data-pl-reopen="inv_ord_1"]'); p.wait_for_timeout(200)
            p.click('#pay-links-card button:text-is("Turn Pay Pages off")'); p.wait_for_timeout(150)
            want(pr, "Turn Pay Pages off confirmation explains open orders stay accessible", p.inner_text("#dlg-body"), "Orders to fulfill stay accessible")
            p.click('#dlg-back button:text-is("Keep on")'); p.wait_for_timeout(150)
            if not p.locator('#pay-links-card button:text-is("Turn Pay Pages off")').count():
                pr.append("canceling Turn Pay Pages off must keep Pay Pages on")
            p.click('#pay-links-card button:text-is("Turn Pay Pages off")'); p.wait_for_timeout(150)
            p.click('#dlg-back button:text-is("Turn off")'); p.wait_for_timeout(350)
            if not p.is_visible("#fold-inv-links") or not p.evaluate("document.getElementById('fold-inv-links').open"):
                pr.append("turning Pay Pages off while open orders exist must keep #fold-inv-links visible and open")
            want(pr, "off-mode banner explains orders remain actionable", p.inner_text("#pl-off-attention"), "Pay Pages are currently off")
            want(pr, "open order still rendered while Pay Pages are off", p.inner_text("#pl-open-orders"), "Bitcoin Zine × 2")
            p.click('[data-pl-handle="inv_ord_1"]'); p.wait_for_timeout(250)
            if p.is_visible("#inv-badge"):
                pr.append("marking last order processed while Pay Pages are off must clear #inv-badge")
            want(pr, "off-mode final order resolution confirms on #pl-set-msg", p.inner_text("#pl-set-msg"), "Order marked as processed")

        ok &= run_case(pw, "Rich Pay Pages store UI: default-to-simple picker, Orders to fulfill checklist (incl. off-mode), #inv-badge, red Oversold pill, Home jump, and in-place photo edits",
                       rich_pl_handler, c_rich_pay_pages_store_ui)

        # ---- Audit regressions: failed Pay Links recovery, Alerts pagination Clear contact, Edit past close, template->Store slug reset, Payments part-paid expired, off-mode Payments hint ----
        audit_state = {
            "enabled": True,
            "fail_pl": True,
            "patch_called": False,
            "cleared_contacts": [],
            "orders": [{
                "invoice_id": "inv_off_contact", "pay_link_title": "Bitcoin Hoodie", "quantity": 1,
                "status": "paid", "amount_sats": 10000, "paid_sats": 10000,
                "fiat_currency": "USD", "fiat_amount": "50.00",
                "paid_at": "2026-12-28T00:00:00Z", "handled_at": None,
                "receipt_ref": "RCPT-OFF12345",
                "buyer_contact": {"email": "offbuyer@example.com", "handle": None},
                "note": "",
            }],
            "links": [{
                "id": "pl_a1", "slug": "hoodie", "title": "Bitcoin Hoodie", "kind": "store",
                "description": "", "currency": "USD", "fixed_amount": "50.00", "presets": [],
                "allow_custom": False, "allow_note": False, "require_contact": True, "min_sats": 1000,
                "return_url": None, "active": True, "allow_quantity": False, "max_quantity": 10,
                "stock_limit": 5, "sold_count": 1, "closes_at": None, "show_in_directory": True,
                "hide_when_sold_out": False, "sort_order": 0, "image_version": None,
                "created_at": 1700000000, "updated_at": 1700000000,
            }],
        }
        def audit_reg_handler(path, req, calls):
            base = path.split("?")[0]
            m = req.method
            if base == "/api/v1/admin/pay-links/enabled" and m == "POST":
                b = json.loads(req.post_data or "{}")
                audit_state["enabled"] = bool(b.get("enabled", False))
                return 200, {"enabled": audit_state["enabled"]}
            if base == "/api/v1/admin/pay-links" and m == "GET":
                if audit_state["fail_pl"]:
                    return 500, {"error": {"message": "temporary database error"}}
                return 200, {"enabled": audit_state["enabled"], "public_base": "https://pay.test", "accent": "#ff8a00", "links": audit_state["links"]}
            if base == "/api/v1/admin/pay-links/orders" and m == "GET":
                open_n = sum(1 for o in audit_state["orders"] if not o.get("handled_at"))
                return 200, {"orders": audit_state["orders"], "open_count": open_n}
            if base == "/api/v1/admin/pay-links/orders/inv_off_contact/handle" and m == "POST":
                b = json.loads(req.post_data or "{}")
                audit_state["orders"][0]["handled_at"] = "2026-12-28T02:00:00Z" if b.get("handled") else None
                open_n = sum(1 for o in audit_state["orders"] if not o.get("handled_at"))
                return 200, {"ok": True, "open_count": open_n}
            if base.startswith("/api/v1/admin/pay-links/") and m == "PATCH":
                audit_state["patch_called"] = True
                return 200, audit_state["links"][0]
            if base == "/api/v1/invoices" and m == "GET":
                return 200, [{
                    "id": "inv_part_exp", "status": "expired", "amount_sats": 10000, "paid_sats": 4000,
                    "created_at": "2026-12-28T00:00:00Z", "metadata": {"pay_link_title": "Bitcoin Hoodie"},
                }]
            if base == "/api/v1/unmatched-payments" and m == "GET":
                rows = []
                for idx in range(6):
                    inv_ref = f"inv_uh_{idx}"
                    rows.append({
                        "id": f"uh_{idx}", "invoice_id": inv_ref, "source": "pay_link",
                        "pay_link_title": f"Hoodie #{idx}", "pay_link_qty": 1,
                        "amount_sats": 5000, "rail": "ark", "reason": "invoice_closed",
                        "detected_at": "2026-12-28T00:00:00Z",
                        "resolved_at": "2026-12-28T01:00:00Z",
                        "buyer_contact": None if inv_ref in audit_state["cleared_contacts"] else {"email": f"buyer{idx}@example.com", "handle": None},
                    })
                return 200, rows
            if base.startswith("/api/v1/admin/invoices/") and base.endswith("/contact") and m == "DELETE":
                inv_ref = base.split("/")[-2]
                audit_state["cleared_contacts"].append(inv_ref)
                return 200, {"cleared": True}
            return signed_in(path, req, calls)

        def c_rich_pay_pages_audit_regressions(p, pr, calls):
            # 1. Initial Pay Links 500 surfaces retry card cleanly (no "Off until you turn it on") and recovers.
            p.click('[data-v="inv"]'); p.wait_for_timeout(300)
            if not p.is_visible("#pl-load-err"):
                pr.append("initial Pay Links 500 must render #pl-load-err retry card")
            if "Off until you turn it on" in p.inner_text("#pay-links-card"):
                pr.append("Pay Pages settings card must not claim 'Off until you turn it on' during a load error")
            audit_state["fail_pl"] = False
            p.click('#pl-load-err button:text-is("Try again")'); p.wait_for_timeout(350)
            want(pr, "retry recovers Pay Pages list", p.inner_text("#pl-list-wrap"), "Bitcoin Hoodie")

            # 2. Edit / Restock rejects newly chosen past close date without PATCHing.
            p.click('#pl-list-wrap button:text-is("Edit / Restock")'); p.wait_for_timeout(150)
            p.fill('[data-pl-edit-closes="hoodie"]', "2020-01-01T12:00")
            p.click('[data-pl-edit-box="hoodie"] button:text-is("Save changes")'); p.wait_for_timeout(150)
            if audit_state["patch_called"]:
                pr.append("Edit / Restock must reject a newly chosen past close date without PATCHing")
            want(pr, "Edit past close date error", p.inner_text('[data-pl-edit-msg="hoodie"]'), "Close date is in the past")
            p.click('[data-pl-edit-box="hoodie"] button:text-is("Cancel")'); p.wait_for_timeout(100)

            # 3. Create form: picking Tip / Coffee template then switching to Store item clears untouched coffee slug.
            p.click('#inv-links-body button:text-is("+ New pay page")'); p.wait_for_timeout(150)
            p.click('#pl-create-card button[data-tpl="coffee"]'); p.wait_for_timeout(100)
            if p.input_value("#pl-slug") != "coffee":
                pr.append(f"Tip / Coffee template should fill slug coffee, saw {p.input_value('#pl-slug')!r}")
            p.click('#pl-create-card [data-pl-kind="store"]'); p.wait_for_timeout(100)
            if p.input_value("#pl-slug") != "" or p.input_value("#pl-title") != "":
                pr.append(f"Switching template -> Store item must clear untouched template title/slug, saw title={p.input_value('#pl-title')!r} slug={p.input_value('#pl-slug')!r}")

            # 4. Turning Pay Pages off and resolving the final order with buyer contact points to Payments tab.
            p.click('#pay-links-card button:text-is("Turn Pay Pages off")'); p.wait_for_timeout(150)
            p.click('#dlg-back button:text-is("Turn off")'); p.wait_for_timeout(300)
            p.click('[data-pl-handle="inv_off_contact"]'); p.wait_for_timeout(250)
            want(pr, "off-mode last order with contact points to Payments tab", p.inner_text("#pl-set-msg"), "on the Payments tab")

            # 5. Payments tab shows received of expected sats on expired part-paid invoice.
            p.click('[data-v="orders"]'); p.wait_for_timeout(300)
            want(pr, "Payments tab shows part-paid expired sats", p.inner_text("#orders"), "4,000 of 10,000 sats (part paid)")

            # 6. Alerts tab: Clear contact in paginated Past handled payments survives Older -> Newer.
            p.click('[data-v="alerts"]'); p.wait_for_timeout(300)
            p.click("#fold-handled-unmatched summary"); p.wait_for_timeout(150)
            p.click('[data-alert-clear-contact="inv_uh_0"]'); p.wait_for_timeout(100)
            p.click('#dlg-back button:text-is("Delete contact")'); p.wait_for_timeout(200)
            if p.locator('[data-alert-contact="inv_uh_0"]').count() != 0:
                pr.append("Clear contact in Alerts must remove contact row immediately")
            p.click('#fold-handled-unmatched button:text-is("Older →")'); p.wait_for_timeout(100)
            p.click('#fold-handled-unmatched button:text-is("← Newer")'); p.wait_for_timeout(100)
            if p.locator('[data-alert-contact="inv_uh_0"]').count() != 0:
                pr.append("Cleared contact in Alerts must NOT reappear after Older -> Newer pagination")

        ok &= run_case(pw, "Rich Pay Pages audit regressions: load retry, Edit past close, template-to-Store reset, off-mode Payments hint, Payments part-paid expired, and Alerts Clear contact pagination",
                       audit_reg_handler, c_rich_pay_pages_audit_regressions)

        # ---- Store orders: 5-per-page open-order pagination and open/all CSV export ----
        ord_csv_state = {
            "csv_urls": [],
            "orders": [
                {
                    "invoice_id": f"inv_open_{i}",
                    "pay_link_id": "pl_s1",
                    "pay_link_slug": "sticker-1",
                    "pay_link_title": "Coffee Beans × 2, Bitcoin Mug" if i == 0 else f"Sticker #{i + 1}",
                    "quantity": 1,
                    "items": (
                        [
                            {"slug": "coffee", "title": "Coffee Beans", "currency": "USD", "unit_amount": "19.99", "unit_amount_minor": 1999, "quantity": 2, "line_total_display": "USD 39.98"},
                            {"slug": "mug", "title": "Bitcoin Mug", "currency": "USD", "unit_amount": "15.01", "unit_amount_minor": 1501, "quantity": 1, "line_total_display": "USD 15.01"},
                        ]
                        if i == 0 else []
                    ),
                    "status": "paid",
                    "amount_sats": 50000,
                    "paid_sats": 50000,
                    "fiat_currency": "USD",
                    "fiat_amount": "54.99" if i == 0 else "25.00",
                    "note": f"Order note {i + 1}",
                    "receipt_ref": f"RCPT-OPEN000{i + 1}",
                    "buyer_contact": {"email": f"buyer{i + 1}@example.com"},
                    "paid_at": f"2026-12-28T19:5{i}:00Z",
                    "handled_at": None,
                }
                for i in range(7)
            ] + [
                {
                    "invoice_id": "inv_done_1",
                    "pay_link_id": "pl_s1",
                    "pay_link_slug": "sticker-1",
                    "pay_link_title": "Sticker Done",
                    "quantity": 1,
                    "status": "paid",
                    "amount_sats": 50000,
                    "paid_sats": 50000,
                    "fiat_currency": "USD",
                    "fiat_amount": "25.00",
                    "note": None,
                    "receipt_ref": "RCPT-DONE0001",
                    "buyer_contact": {"email": "done@example.com"},
                    "paid_at": "2026-12-28T18:00:00Z",
                    "handled_at": "2026-12-28T18:30:00Z",
                }
            ],
        }
        def ord_csv_handler(path, req, calls):
            base_path = path.split("?")[0]
            if base_path == "/api/v1/admin/invoices/settings":
                return 200, {"enabled": False, "currencies": ["USD"], "next_number": "1", "customer_names": []}
            if base_path == "/api/v1/admin/pay-links":
                return 200, {"enabled": True, "public_base": "https://pay.example.com", "accent": None, "links": [
                    {"id": "pl_s1", "store_id": "st_1", "kind": "store", "slug": "sticker-1", "title": "Sticker #1", "description": "", "currency": "USD", "fixed_amount": "25", "presets": [], "allow_custom": False, "min_sats": 1000, "max_sats": None, "allow_note": True, "return_url": None, "allow_quantity": False, "max_quantity": 10, "stock_limit": 10, "sold_count": 8, "closes_at": None, "show_in_directory": True, "hide_when_sold_out": False, "sort_order": 0, "require_contact": True, "image_version": None, "active": True, "created_at": 1700000000, "updated_at": 1700000000}
                ]}
            if base_path == "/api/v1/admin/pay-links/orders":
                open_n = sum(1 for o in ord_csv_state["orders"] if not o.get("handled_at"))
                return 200, {"orders": ord_csv_state["orders"], "open_count": open_n}
            if base_path == "/api/v1/admin/pay-links/orders.csv":
                ord_csv_state["csv_urls"].append(req.url[len(ORIGIN):])
                return 200, "receipt_ref,fulfillment_status\r\nRCPT-OPEN0001,open\r\n"
            return signed_in(path, req, calls)

        def c_store_orders_pagination_and_csv(p, pr, calls):
            p.wait_for_timeout(250)
            p.click("#tab-inv"); p.wait_for_timeout(350)
            want(pr, "Orders to fulfill count", p.inner_text("#pl-orders-wrap"), "Orders to fulfill (7)")
            if p.locator("#pl-open-orders .pl-ord-card").count() != 5:
                pr.append(f"Open orders page 1 must render 5 cards, got {p.locator('#pl-open-orders .pl-ord-card').count()}")
            cart_lines = p.locator("#pl-open-orders .pl-ord-items li")
            if cart_lines.count() != 2:
                pr.append(f"Multi-item cart order must render 2 .pl-ord-items lines, got {cart_lines.count()}")
            else:
                want(pr, "cart line 1 rendered", cart_lines.nth(0).inner_text(), "Coffee Beans × 2 · USD 39.98")
                want(pr, "cart line 2 rendered", cart_lines.nth(1).inner_text(), "Bitcoin Mug × 1 · USD 15.01")
            want(pr, "open pager says Page 1 of 2", p.inner_text("#pl-open-orders"), "Page 1 of 2")
            if not p.is_disabled('#pl-open-orders button:text-is("← Newer")'):
                pr.append("Open orders Page 1 must disable ← Newer")
            p.click('#pl-open-orders button:text-is("Older →")'); p.wait_for_timeout(100)
            if p.locator("#pl-open-orders .pl-ord-card").count() != 2:
                pr.append(f"Open orders page 2 must render 2 cards, got {p.locator('#pl-open-orders .pl-ord-card').count()}")
            want(pr, "open pager says Page 2 of 2", p.inner_text("#pl-open-orders"), "Page 2 of 2")
            if not p.is_disabled('#pl-open-orders button:text-is("Older →")'):
                pr.append("Open orders last page must disable Older →")
            p.click('#pl-open-orders button:text-is("← Newer")'); p.wait_for_timeout(100)
            if p.locator("#pl-open-orders .pl-ord-card").count() != 5:
                pr.append("Returning to page 1 must render 5 cards again")
            # Both open and all CSV buttons show when open & processed orders both exist.
            if not p.is_visible("#pl-ord-csv-open") or not p.is_visible("#pl-ord-csv-all"):
                pr.append("Must show both Download open orders (CSV) and Download all orders (CSV) when both open and processed orders exist")
            p.click("#pl-ord-csv-open"); p.wait_for_timeout(200)
            want(pr, "open CSV download feedback", p.inner_text("#pl-ord-csv-msg"), "Your file is downloading.")
            p.click("#pl-ord-csv-all"); p.wait_for_timeout(200)
            if "/api/v1/admin/pay-links/orders.csv?scope=open" not in ord_csv_state["csv_urls"]:
                pr.append(f"Open CSV button must fetch ?scope=open, saw {ord_csv_state['csv_urls']!r}")
            if "/api/v1/admin/pay-links/orders.csv?scope=all" not in ord_csv_state["csv_urls"]:
                pr.append(f"All CSV button must fetch ?scope=all, saw {ord_csv_state['csv_urls']!r}")
            # When only processed orders exist, show a single Download orders (CSV) button.
            for o in ord_csv_state["orders"]:
                o["handled_at"] = "2026-12-28T20:00:00Z"
            p.reload(); p.wait_for_timeout(350)
            p.click("#tab-inv"); p.wait_for_timeout(350)
            if p.locator("#pl-ord-csv-open").count() != 0:
                pr.append("When no open orders remain, #pl-ord-csv-open must not render")
            if not p.is_visible("#pl-ord-csv-all") or p.inner_text("#pl-ord-csv-all").strip() != "Download orders (CSV)":
                pr.append("When only processed orders exist, must show single 'Download orders (CSV)' button")

        ok &= run_case(pw, "Store orders: 5-per-page open-order pagination and open/all CSV export",
                       ord_csv_handler, c_store_orders_pagination_and_csv)

        # ---- Public Pay Page live quantity preview under strict CSP ----
        def run_pay_qty_csp_case(b):
            idx = _SHARD["i"]
            _SHARD["i"] = idx + 1
            if idx % _SHARD["n"] != _SHARD["k"] - 1:
                return True
            _SHARD["ran"] += 1
            ctx = b.new_context(viewport={"width": 390, "height": 844})
            p = ctx.new_page()
            errs = []
            p.on("pageerror", lambda e: errs.append(str(e)))
            watch_csp(p, errs)
            pay_html = """<!doctype html><html lang="en"><head><meta charset="utf-8">
<link rel="stylesheet" href="/assets/pay.css"></head><body><main><article class="sheet">
<form method="post" action="/pay/mug">
<div class="amt-box" data-unit="15.50" data-currency="USD"><div class="amt-lbl">Price each</div>
<div class="amt">USD 15.50</div><div class="amt-total" id="qty-total" aria-live="polite"></div></div>
<select id="quantity" name="quantity"><option value="1">1</option><option value="3">3</option></select>
<button class="btn primary" id="pay-submit-btn" type="submit">Pay USD 15.50 with Bitcoin</button>
</form></article></main><script src="/assets/pay-qty.js" defer></script></body></html>"""
            def handle(route):
                path = route.request.url[len(ORIGIN):].split("?")[0]
                if path == "/pay/mug":
                    return route.fulfill(status=200, content_type="text/html", body=pay_html, headers=HEADERS)
                if serve_asset(route, path):
                    return
                route.fulfill(status=404, body="")
            p.route(ORIGIN + "/**", handle)
            p.goto(ORIGIN + "/pay/mug")
            p.wait_for_timeout(200)
            problems = []
            if p.inner_text("#qty-total").strip() != "":
                problems.append(f"qty=1 should keep #qty-total blank, saw {p.inner_text('#qty-total')!r}")
            p.select_option("#quantity", "3"); p.wait_for_timeout(100)
            want(problems, "qty=3 live total", p.inner_text("#qty-total"), "Total for 3: USD 46.50")
            want(problems, "qty=3 submit label", p.inner_text("#pay-submit-btn"), "Pay USD 46.50 with Bitcoin")
            p.select_option("#quantity", "1"); p.wait_for_timeout(100)
            if p.inner_text("#qty-total").strip() != "":
                problems.append("returning to qty=1 should clear #qty-total")
            want(problems, "qty=1 submit label", p.inner_text("#pay-submit-btn"), "Pay USD 15.50 with Bitcoin")
            if errs:
                problems.append(f"CSP/script errors: {errs}")
            ctx.close()
            name = "public Pay Page: assets/pay-qty.js live quantity preview works cleanly under strict CSP"
            print(("FAIL  " if problems else "PASS  ") + name + ("  -> " + "; ".join(problems) if problems else ""))
            return not problems

        def connect_folds_handler(path, req, calls):
            base = path.split("?")[0]
            if base == "/api/v1/admin/status":
                code, st = signed_in(path, req, calls)
                st = json.loads(json.dumps(st))
                st["counters"]["webhooks_failed"] = 1
                st["counters"]["shop_webhooks_failed"] = 1
                return code, st
            if base == "/api/v1/webhook-deliveries":
                qs = urllib.parse.parse_qs(urllib.parse.urlsplit(req.url).query)
                limit = int((qs.get("limit") or ["100"])[0])
                offset = int((qs.get("offset") or ["0"])[0])
                all_rows = [
                    {
                        "id": f"whd_{i:02d}",
                        "event": "invoice.paid",
                        "status": "failed" if i == 0 else "delivered",
                        "attempts": 6 if i == 0 else 1,
                        "last_error": "HTTP 500" if i == 0 else None,
                        "created_at": f"2026-12-28T10:{59 - i:02d}:00Z",
                    }
                    for i in range(12)
                ]
                return 200, all_rows[offset:offset + limit]
            return signed_in(path, req, calls)

        def c_connect_folds_and_log(p, pr, calls):
            p.click('#tabs button[data-v="hooks"]')
            p.wait_for_timeout(300)
            for fid in ("fold-woo-shop", "fold-custom-hooks", "fold-deliveries"):
                if p.evaluate(f"document.getElementById('{fid}').open"):
                    pr.append(f"#{fid} should start collapsed on Connect tab")
            want(pr, "WooCommerce fold title", p.inner_text("#fold-woo-shop > summary"), "Connect your WooCommerce shop")
            want(pr, "Notification log failed hint", p.inner_text("#deliv-fold-sub"), "1 failed notification on page 1")
            p.click("#fold-woo-shop > summary")
            p.click("#fold-deliveries > summary")
            p.wait_for_timeout(150)
            if not p.is_visible("#hook-url"):
                pr.append("expanding #fold-woo-shop should reveal #hook-url")
            # Page 1 must show exactly 10 deliveries and offer Older ->
            rows_p1 = p.locator("#deliveries .row").count()
            if rows_p1 != 10:
                pr.append(f"Notification log page 1 must show 10 rows, saw {rows_p1}")
            want(pr, "page 1 label", p.inner_text("#deliveries .pager"), "Page 1")
            p.click('#deliveries .pager button:text-is("Older →")')
            p.wait_for_timeout(250)
            rows_p2 = p.locator("#deliveries .row").count()
            if rows_p2 != 2:
                pr.append(f"Notification log page 2 must show remaining 2 rows, saw {rows_p2}")
            want(pr, "page 2 label", p.inner_text("#deliveries .pager"), "Page 2")
            # Leaving Connect and coming back must fold everything cleanly again
            p.click('#tabs button[data-v="home"]')
            p.wait_for_timeout(250)
            p.click('#tabs button[data-v="hooks"]')
            p.wait_for_timeout(200)
            for fid in ("fold-woo-shop", "fold-custom-hooks", "fold-deliveries"):
                if p.evaluate(f"document.getElementById('{fid}').open"):
                    pr.append(f"#{fid} should re-fold when leaving Connect tab")
            # Jumping from Home's failed-notifications row opens Notification log automatically
            p.click('#tabs button[data-v="home"]')
            p.wait_for_timeout(250)
            p.click('#attention .row:has-text("Notifications failing to reach your shop")')
            p.wait_for_timeout(250)
            if not p.evaluate("document.getElementById('fold-deliveries').open"):
                pr.append("Home failed-notifications row should open #fold-deliveries")

        ok &= run_case(pw, "Connect tab: WooCommerce, custom webhooks, and Notification log start collapsed, re-fold on leave, and log shows 10 per page", connect_folds_handler, c_connect_folds_and_log)

        def home_pending_handler(counters):
            def h(path, req, calls):
                if path == "/api/v1/admin/status":
                    return 200, {
                        "checks": [],
                        "counters": counters,
                        "wallet": {"offchain_sats": 10000, "in_transit_sats": 0},
                        "mode": "live",
                        "usd_per_btc": 67000,
                        "payout_set": True,
                    }
                if path == "/api/v1/admin/invoices/settings":
                    return 200, {"enabled": True, "currencies": ["USD"], "default_currency": "USD", "next_number": "INV-0001", "customer_names": []}
                if path == "/api/v1/admin/invoices":
                    return 200, []
                if path == "/api/v1/admin/pay-links":
                    return 200, {"enabled": True, "links": []}
                if path == "/api/v1/admin/pay-links/orders":
                    return 200, {"orders": [], "open_count": 0, "handled_count": 0}
                if path.startswith("/api/v1/invoices"):
                    return 200, []
                return signed_in(path, req, calls)
            return h

        def c_home_pending_mixed(p, pr, calls):
            p.wait_for_timeout(400)
            want(pr, "calm heading when only unpaid requests exist", p.inner_text("#attention-title"), "Waiting for payment")
            txt = p.inner_text("#attention")
            want(pr, "clear unpaid label", txt, "Unpaid payment requests")
            want(pr, "source breakdown + auto-expiry + action hint", txt, "1 shop checkout, 1 Pay Page waiting for payment — expire automatically if unpaid. Tap to view in Payments.")
            p.click('#attention [role="button"]:has-text("Unpaid payment requests")')
            p.wait_for_timeout(250)
            if not p.is_visible("#v-orders"):
                pr.append("clicking unpaid payment requests should open Payments tab")

        def c_home_pending_manual_only(p, pr, calls):
            p.wait_for_timeout(400)
            want(pr, "calm heading for manual invoices only", p.inner_text("#attention-title"), "Waiting for payment")
            txt = p.inner_text("#attention")
            want(pr, "manual-only label", txt, "Unpaid invoices")
            want(pr, "manual-only action hint", txt, "Tap to view or cancel in Get Paid.")
            p.click('#attention [role="button"]:has-text("Unpaid invoices")')
            p.wait_for_timeout(450)
            if not p.is_visible("#v-inv") or not p.evaluate("document.getElementById('fold-manual-inv').open"):
                pr.append("clicking unpaid manual invoices should open Get Paid -> Invoices")

        def c_home_pending_with_real_attention(p, pr, calls):
            p.wait_for_timeout(400)
            want(pr, "Needs attention heading stays when real action items exist", p.inner_text("#attention-title"), "Needs attention")
            txt = p.inner_text("#attention")
            want(pr, "shows real action item", txt, "Orders to fulfill")
            want(pr, "also shows unpaid request clearly", txt, "Unpaid payment request")

        ok &= run_case(pw, "Home: unpaid shop + Pay Page requests show calm heading, breakdown, and open Payments", home_pending_handler({"invoices_pending": 2, "invoices_pending_shop": 1, "invoices_pending_manual": 0, "invoices_pending_pay_link": 1}), c_home_pending_mixed)
        ok &= run_case(pw, "Home: unpaid manual invoices show calm heading and open Get Paid -> Invoices", home_pending_handler({"invoices_pending": 2, "invoices_pending_shop": 0, "invoices_pending_manual": 2, "invoices_pending_pay_link": 0}), c_home_pending_manual_only)
        ok &= run_case(pw, "Home: keeps Needs attention heading when action items coexist with unpaid requests", home_pending_handler({"pay_link_orders_open": 1, "invoices_pending": 1, "invoices_pending_shop": 1, "invoices_pending_manual": 0, "invoices_pending_pay_link": 0}), c_home_pending_with_real_attention)

        def home_manual_off_handler(path, req, calls):
            if path == "/api/v1/admin/invoices/settings":
                return 200, {"enabled": False, "currencies": ["USD"], "default_currency": "USD", "next_number": "INV-0001", "customer_names": []}
            return home_pending_handler({"invoices_pending": 1, "invoices_pending_shop": 0, "invoices_pending_manual": 1, "invoices_pending_pay_link": 0})(path, req, calls)

        def c_home_manual_off_fallback(p, pr, calls):
            p.wait_for_timeout(450)
            p.click('#attention [role="button"]')
            p.wait_for_timeout(450)
            if not p.is_visible("#v-orders"):
                pr.append("when Manual Invoices are off, tapping the unpaid row must open Payments (#v-orders)")

        ok &= run_case(pw, "Home: unpaid manual invoice falls back to Payments when Manual Invoices are off", home_manual_off_handler, c_home_manual_off_fallback)

        def home_custom_hooks_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                return 200, {
                    "checks": [
                        {"id": "custom_webhooks", "level": "warn", "title": "Custom notifications failing", "detail": "One custom endpoint is failing."},
                    ],
                    "counters": {"custom_webhooks_failed": 2},
                    "wallet": {"offchain_sats": 10000, "in_transit_sats": 0},
                    "mode": "live",
                    "usd_per_btc": 67000,
                    "payout_set": True,
                }
            if path == "/api/v1/admin/webhooks":
                return 200, {"endpoints": []}
            if path == "/api/v1/admin/webhook-deliveries":
                return 200, []
            return signed_in(path, req, calls)

        def c_home_custom_hooks_nav(p, pr, calls):
            p.wait_for_timeout(400)
            p.click('#attention [role="button"]:has-text("Custom notifications failing")')
            p.wait_for_timeout(300)
            if not p.is_visible("#v-hooks"):
                pr.append("clicking Custom notifications failing attention row should open Connect")
            if not p.evaluate("document.getElementById('fold-custom-hooks').open && document.getElementById('fold-deliveries').open"):
                pr.append("attention row must open both Custom notifications and Notification log folds")
            p.click('#tabs button[data-v="home"]')
            p.wait_for_timeout(350)
            p.click('#health [role="button"]:has-text("Custom notifications failing")')
            p.wait_for_timeout(300)
            if not p.is_visible("#v-hooks") or not p.evaluate("document.getElementById('fold-custom-hooks').open && document.getElementById('fold-deliveries').open"):
                pr.append("custom_webhooks health check must open Connect with both Custom notifications and Notification log folds")

        ok &= run_case(pw, "Home: custom_webhooks check and attention row open Custom notifications + Notification log", home_custom_hooks_handler, c_home_custom_hooks_nav)

        def csv_401_handler(path, req, calls):
            if path == "/api/v1/admin/pay-links":
                return 200, {"enabled": True, "links": []}
            if path == "/api/v1/admin/pay-links/orders":
                return 200, {
                    "orders": [{
                        "invoice_id": "inv_csv_401", "pay_link_title": "Roast", "quantity": 1,
                        "status": "paid", "paid_sats": 10000, "amount_sats": 10000,
                        "paid_at": 1764000000, "created_at": 1764000000, "handled_at": None,
                    }],
                    "open_count": 1, "handled_count": 0,
                }
            if path.startswith("/api/v1/admin/pay-links/orders.csv"):
                return 401, {"error": "unauthorized"}
            if path == "/api/v1/admin/invoices/settings":
                return 200, {"enabled": False, "currencies": ["USD"], "default_currency": "USD", "next_number": "INV-0001", "customer_names": []}
            if path == "/api/v1/admin/invoices":
                return 200, []
            return signed_in(path, req, calls)

        def c_csv_401_no_crash(p, pr, calls):
            p.click('#tabs button[data-v="inv"]')
            p.wait_for_timeout(450)
            p.click("#pl-ord-csv-open")
            p.wait_for_timeout(350)
            if not p.is_visible("#v-login"):
                pr.append("401 from orders.csv should return cleanly to login screen without throwing")

        ok &= run_case(pw, "Store orders CSV 401 signs out cleanly without uncaught TypeError", csv_401_handler, c_csv_401_no_crash)

        def beginner_ux_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                return 200, {
                    "checks": [
                        {"id": "branta", "level": "warn", "title": "Wallet checkmark (Branta) needs attention", "detail": "Branta rejected your API key.", "help_topic": "branta-checkmark"},
                        {"id": "payout", "level": "warn", "title": "Where your money goes is not set", "detail": "Set a payout address."},
                        {"id": "exit", "level": "warn", "title": "Emergency withdrawal needs attention", "detail": "Check your emergency withdrawal."},
                        {"id": "balance", "level": "warn", "title": "A lot of money is sitting on this server", "detail": "Lower your threshold or send now."},
                    ],
                    "counters": {
                        "unmatched_payments_open": 1,
                        "pay_link_orders_open": 1,
                        "invoices_pending": 2,
                        "invoices_pending_shop": 1,
                        "invoices_pending_manual": 1,
                        "invoices_pending_pay_link": 0,
                    },
                    "connections": {"shop_notifications": True, "custom_webhooks": 1},
                    "wallet": {"offchain_sats": 10000, "in_transit_sats": 0},
                    "mode": "live",
                    "usd_per_btc": 67000,
                    "payout_set": True,
                }
            if path == "/api/v1/admin/webhook-endpoints":
                return 200, {
                    "max_endpoints": 5,
                    "endpoints": [
                        {"id": "wh_1", "label": "Zapier", "url": "https://hooks.example.com/1", "events": ["pay_link.paid"], "active": True},
                        {"id": "wh_2", "label": "Make", "url": "https://hooks.example.com/2", "events": ["pay_link.paid"], "active": False},
                    ],
                }
            if path == "/api/v1/admin/invoices/settings":
                return 200, {"enabled": False, "currencies": ["USD"], "default_currency": "USD", "next_number": "INV-0001", "customer_names": []}
            if path == "/api/v1/admin/invoices":
                return 200, []
            if path == "/api/v1/admin/pay-links":
                return 200, {
                    "enabled": True,
                    "public_base": "https://pay.example.com",
                    "accent": "#F7931A",
                    "links": [
                        {
                            "id": "pl_a", "slug": "coffee", "title": "Coffee", "description": "",
                            "currency": "USD", "fixed_amount": "15.00", "presets": [], "allow_custom": False,
                            "allow_note": False, "return_url": None, "active": True,
                            "created_at": "2026-12-20T00:00:00Z", "kind": "store", "require_contact": True,
                            "allow_quantity": True, "max_quantity": 5, "stock_limit": None, "sold_count": 0,
                            "closes_at": None, "show_in_directory": True, "hide_when_sold_out": False,
                            "sort_order": 0, "has_image": False, "image_version": None, "image_url": None,
                            "admin_image_url": None, "oversold": False,
                        },
                        {
                            "id": "pl_b", "slug": "mug", "title": "Mug", "description": "",
                            "currency": "USD", "fixed_amount": "20.00", "presets": [], "allow_custom": False,
                            "allow_note": False, "return_url": None, "active": True,
                            "created_at": "2026-12-20T00:00:00Z", "kind": "store", "require_contact": True,
                            "allow_quantity": True, "max_quantity": 5, "stock_limit": None, "sold_count": 0,
                            "closes_at": None, "show_in_directory": True, "hide_when_sold_out": False,
                            "sort_order": 1, "has_image": False, "image_version": None, "image_url": None,
                            "admin_image_url": None, "oversold": False,
                        },
                        {
                            "id": "pl_flex", "slug": "tips", "title": "Tips", "description": "",
                            "currency": "USD", "fixed_amount": None, "presets": ["5", "10"], "allow_custom": True,
                            "allow_note": False, "return_url": None, "active": True,
                            "created_at": "2026-12-20T00:00:00Z", "kind": "simple", "require_contact": False,
                            "allow_quantity": False, "max_quantity": None, "stock_limit": None, "sold_count": 0,
                            "closes_at": None, "show_in_directory": True, "hide_when_sold_out": False,
                            "sort_order": 2, "has_image": False, "image_version": None, "image_url": None,
                            "admin_image_url": None, "oversold": False,
                        },
                    ],
                }
            if path == "/api/v1/admin/pay-links/orders":
                return 200, {
                    "orders": [{
                        "invoice_id": "inv_npub_1", "pay_link_title": "Coffee", "quantity": 1,
                        "status": "paid", "paid_sats": 15000, "amount_sats": 15000,
                        "paid_at": "2026-12-29T10:00:00Z", "handled_at": None,
                        "buyer_contact": {"handle": "npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqs705336"},
                    }],
                    "open_count": 1, "handled_count": 0,
                }
            return signed_in(path, req, calls)

        def c_beginner_next_actions(p, pr, calls):
            p.wait_for_timeout(400)
            attn_txt = p.inner_text("#attention")
            want(pr, "urgent attention row shows tap cue", attn_txt, "Tap to review and resolve in Alerts.")
            want(pr, "urgent attention row shows chevron", attn_txt, "1 ›")
            want(pr, "mixed pending requests mention Get Paid -> Invoices", attn_txt, "Manage manual invoices under Get Paid → Invoices.")
            # Click Branta, Payout, Exit, and Balance Home checks and verify each opens its exact Settings fold.
            for label, fold_id in [
                ("Wallet checkmark (Branta)", "fold-branta"),
                ("Where your money goes", "fold-payout"),
                ("Emergency withdrawal", "ex-box"),
                ("A lot of money", "fold-when"),
            ]:
                p.click(f'#health [role="button"]:has-text("{label}")'); p.wait_for_timeout(250)
                if not p.is_visible("#v-set") or not p.evaluate(f"document.getElementById('{fold_id}').open"):
                    pr.append(f"Home check '{label}' must open Settings fold #{fold_id}")
                p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(250)

            # Connect tab live fold subtitles.
            p.click('#tabs button[data-v="hooks"]'); p.wait_for_timeout(300)
            want(pr, "WooCommerce fold subtitle shows Connected", p.inner_text("#woo-fold-sub"), "Connected ·")
            want(pr, "Custom hooks fold subtitle shows active + paused count", p.inner_text("#custom-hooks-fold-sub"), "1 active (1 paused) ·")

            # Get Paid -> Pay Pages cart-ready storefront copy, npub copy button, and flexible page Edit/Restock guard.
            p.click("#tab-inv"); p.wait_for_timeout(350)
            want(pr, "2+ same-currency fixed items show multi-item cart storefront heading", p.inner_text("#inv-links-body"), "Your storefront & multi-item cart")
            if not p.locator('[data-pl-order-contact="inv_npub_1"] button:text-is("Copy npub (White Noise)")').count():
                pr.append("npub order card must render Copy npub (White Noise) button")
            p.click('#pl-list-wrap [data-pl-slug="tips"] button:text-is("Edit / Restock")'); p.wait_for_timeout(150)
            store_disabled = p.evaluate('document.querySelector(\'[data-pl-edit-kind="tips"] option[value="store"]\').disabled')
            if not store_disabled:
                pr.append("flexible pay page Edit / Restock must disable One-page store option")
            want(pr, "flexible page kind hint explains creating fixed-price page", p.inner_text('[data-pl-edit-kind-hint="tips"]'), "create a new page with a fixed price")

        ok &= run_case(pw, "Beginner next-actions: Home check jumps, urgent tap cues, Connect subtitles, cart storefront copy, npub copy, flexible edit guard", beginner_ux_handler, c_beginner_next_actions)

        def home_analytics_handler(path, req, calls):
            if path == "/api/v1/admin/status":
                return 200, {
                    "checks": [{"id": "https", "level": "ok", "title": "HTTPS on", "detail": "ok"}],
                    "counters": {"received_sats_total": 270500, "payments_counted": 5},
                    "wallet": {"offchain_sats": 10000, "in_transit_sats": 0},
                    "mode": "live",
                    "usd_per_btc": 100000,
                    "display_currency": {"code": "USD", "source": "default", "per_btc": 100000, "choices": ["USD"]},
                    "payout_set": True,
                    "analytics": {
                        "has_activity": True,
                        "d7": {
                            "sales_sats": 120500,
                            "paid_count": 3,
                            "avg_order_sats": 40166,
                            "trend_pct": 25,
                            "finished_count": 4,
                            "paid_created_count": 3,
                            "conversion_pct": 75,
                            "by_source": {"shop": 1, "pay_link": 2, "manual": 0},
                            "top_item": {"title": "Bitcoin Zine", "units": 4, "orders": 2},
                        },
                        "d30": {
                            "sales_sats": 180500,
                            "paid_count": 4,
                            "avg_order_sats": 45125,
                            "trend_pct": 100,
                            "finished_count": 5,
                            "paid_created_count": 4,
                            "conversion_pct": 80,
                            "by_source": {"shop": 2, "pay_link": 0, "manual": 2},
                            "top_item": None,
                        },
                        "all": {
                            "sales_sats": 270500,
                            "paid_count": 5,
                            "avg_order_sats": 54100,
                            "trend_pct": None,
                            "finished_count": 6,
                            "paid_created_count": 5,
                            "conversion_pct": 83,
                            "by_source": {"shop": 2, "pay_link": 2, "manual": 1},
                            "top_item": {"title": "Bitcoin Zine", "units": 4, "orders": 2},
                        },
                        "daily_7d": [
                            {"days_ago": 6, "sales_sats": 0, "paid_count": 0, "level": 0},
                            {"days_ago": 5, "sales_sats": 0, "paid_count": 0, "level": 0},
                            {"days_ago": 4, "sales_sats": 0, "paid_count": 0, "level": 0},
                            {"days_ago": 3, "sales_sats": 40500, "paid_count": 1, "level": 9},
                            {"days_ago": 2, "sales_sats": 30000, "paid_count": 1, "level": 6},
                            {"days_ago": 1, "sales_sats": 0, "paid_count": 0, "level": 0},
                            {"days_ago": 0, "sales_sats": 50000, "paid_count": 1, "level": 10},
                        ],
                    },
                }
            return signed_in(path, req, calls)

        def c_home_analytics(p, pr, calls):
            p.wait_for_timeout(400)
            if not p.is_visible("#home-analytics"):
                pr.append("#home-analytics must be visible when analytics.has_activity is true")
                return
            # 30d default shows sales, fiat, trend badge, conversion, channel fallback, and 7 sparkline bars.
            txt30 = p.inner_text("#home-analytics")
            want(pr, "Business snapshot title shown", txt30, "Business snapshot")
            want(pr, "30d sales sats shown", txt30, "180,500 sats")
            want(pr, "30d sales fiat shown", txt30, "$180.50")
            want(pr, "30d trend badge shown", txt30, "+100% vs prior 30d")
            want(pr, "30d checkout rate shown", txt30, "80%")
            want(pr, "30d channel fallback shown when top_item is null", txt30, "Shop 2")
            want(pr, "30d secondary channel shown", txt30, "Invoices 2")
            if p.locator("#home-analytics .an-bar").count() != 7:
                pr.append(f"expected 7 daily sparkline bars, got {p.locator('#home-analytics .an-bar').count()}")
            sp_aria = p.get_attribute("#home-analytics .an-spark", "aria-label") or ""
            want(pr, "sparkline aria-label summarizes 7d sats", sp_aria, "sats across")
            # Switching to 7d and All updates immediately with zero extra /api/v1/admin/status calls.
            before_calls = count(calls, "GET", "/api/v1/admin/status")
            p.click('#home-analytics [data-an-win="d7"]'); p.wait_for_timeout(100)
            txt7 = p.inner_text("#home-analytics")
            want(pr, "7d sales sats shown", txt7, "120,500 sats")
            want(pr, "7d top item shown", txt7, "Bitcoin Zine")
            want(pr, "7d top item units shown", txt7, "4 sold · 2 orders")
            p.click('#home-analytics [data-an-win="all"]'); p.wait_for_timeout(100)
            txt_all = p.inner_text("#home-analytics")
            want(pr, "All-time sales sats shown", txt_all, "270,500 sats")
            want(pr, "All-time conversion shown", txt_all, "83%")
            if count(calls, "GET", "/api/v1/admin/status") != before_calls:
                pr.append("switching Business snapshot period must not trigger extra status fetches")
            # View payments button jumps to Payments tab.
            p.click('#home-analytics button:text-is("View payments →")'); p.wait_for_timeout(250)
            if not p.is_visible("#v-orders"):
                pr.append("View payments button in Business snapshot must open the Payments tab")

        ok &= run_case(pw, "Home Business snapshot: 7d/30d/All period switcher, top item, channel fallback, CSP-safe bars, and Payments jump", home_analytics_handler, c_home_analytics)

        # Custom checkout questions, scheduled drops & waitlist drawer, 5-photo gallery manager, and order answers.
        qdg = {
            "links": [
                {
                    "id": "pl_drop", "store_id": "st_1", "kind": "store",
                    "slug": "drop-tee", "title": "Drop Tee", "description": "Limited edition",
                    "currency": "USD", "fixed_amount": "35.00", "shipping_amount": "5.00", "shipping_note": None,
                    "presets": [], "allow_custom": False, "min_sats": 1000, "max_sats": None,
                    "allow_note": True, "return_url": None, "allow_quantity": True, "max_quantity": 5,
                    "stock_limit": 20, "sold_count": 0,
                    "opens_at": 4102444800, "closes_at": None, "allow_waitlist": True, "waitlist_count": 2,
                    "custom_questions": [
                        {"id": "q1", "label": "T-shirt size", "kind": "select", "required": True, "options": ["S", "M", "L"]},
                        {"id": "q2", "label": "Engraving text", "kind": "text", "required": False, "options": []},
                    ],
                    "show_in_directory": True, "hide_when_sold_out": False, "sort_order": 0,
                    "require_contact": True, "image_version": "aa1111111111",
                    "image_versions": ["aa1111111111", "bb2222222222", "cc3333333333"],
                    "active": True, "created_at": 1700000000, "updated_at": 1700000000,
                }
            ],
            "waitlist": [
                {"id": "wl_1", "email": "fan@example.com", "handle": None, "created_at": "2026-12-30T10:00:00Z"},
                {"id": "wl_2", "email": None, "handle": "npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqs705336", "created_at": "2026-12-30T11:00:00Z"},
            ],
            "reorders": [],
            "img_deletes": [],
            "img_uploads": [],
            "wl_csv_hits": 0,
            "wl_cleared": 0,
            "last_patch": None,
            "last_create": None,
        }

        def qdg_handler(path, req, calls):
            if path == "/api/v1/admin/invoices/settings":
                return 200, {"enabled": False, "currencies": ["USD"], "next_number": "1", "customer_names": []}
            if path == "/api/v1/invoices":
                return 200, [{
                    "id": "inv_q_1", "status": "paid", "amount_sats": 35000, "paid_sats": 35000,
                    "fiat_currency": "USD", "fiat_amount": "35.00", "created_at": "2026-12-30T12:00:00Z",
                    "receipt_ref": "EBP-Q1",
                    "buyer_contact": {"email": "buyer@example.com"},
                    "metadata": {
                        "pay_link_title": "Drop Tee",
                        "pay_link_answers": [
                            {"item_slug": "drop-tee", "item_title": "Drop Tee", "question_id": "q1", "label": "T-shirt size", "value": "L"},
                            {"item_slug": "drop-tee", "item_title": "Drop Tee", "question_id": "q2", "label": "Engraving text", "value": "21M"},
                        ],
                    },
                }]
            if path == "/api/v1/admin/pay-links/orders":
                return 200, {
                    "orders": [{
                        "invoice_id": "inv_q_1", "pay_link_title": "Drop Tee", "quantity": 1,
                        "status": "paid", "paid_sats": 35000, "amount_sats": 35000,
                        "fiat_currency": "USD", "fiat_amount": "35.00",
                        "paid_at": "2026-12-30T12:00:00Z", "handled_at": None,
                        "buyer_contact": {"email": "buyer@example.com"},
                        "answers": [
                            {"item_slug": "drop-tee", "item_title": "Drop Tee", "question_id": "q1", "label": "T-shirt size", "value": "L"},
                            {"item_slug": "drop-tee", "item_title": "Drop Tee", "question_id": "q2", "label": "Engraving text", "value": "21M"},
                        ],
                    }],
                    "open_count": 1, "handled_count": 0,
                }
            if path == "/api/v1/admin/pay-links":
                if req.method == "POST":
                    b = json.loads(req.post_data or "{}")
                    qdg["last_create"] = b
                    item = {
                        "id": "pl_created_q", "store_id": "st_1", "kind": b.get("kind", "store"),
                        "slug": b["slug"], "title": b["title"], "description": b.get("description", ""),
                        "currency": b.get("currency", "USD"), "fixed_amount": b.get("fixed_amount"),
                        "shipping_amount": b.get("shipping_amount"), "shipping_note": b.get("shipping_note"),
                        "presets": b.get("presets", []), "allow_custom": b.get("allow_custom", False),
                        "min_sats": 1000, "max_sats": None, "allow_note": b.get("allow_note", True),
                        "return_url": b.get("return_url"), "allow_quantity": b.get("allow_quantity", True),
                        "max_quantity": b.get("max_quantity", 10), "stock_limit": b.get("stock_limit"), "sold_count": 0,
                        "opens_at": b.get("opens_at"), "closes_at": b.get("closes_at"),
                        "allow_waitlist": b.get("allow_waitlist", False), "waitlist_count": 0,
                        "custom_questions": b.get("custom_questions", []),
                        "show_in_directory": True, "hide_when_sold_out": False, "sort_order": 0,
                        "require_contact": True, "image_version": None, "image_versions": [],
                        "active": True, "created_at": 1700000010, "updated_at": 1700000010,
                    }
                    qdg["links"].append(item)
                    return 201, item
                return 200, {"enabled": True, "public_base": "https://pay.example.com", "links": qdg["links"]}
            if path == "/api/v1/admin/pay-links/pl_drop" and req.method == "PATCH":
                b = json.loads(req.post_data or "{}")
                qdg["last_patch"] = b
                for k in ("title", "opens_at", "closes_at", "allow_waitlist", "custom_questions"):
                    if k in b: qdg["links"][0][k] = b[k]
                return 200, qdg["links"][0]
            if path == "/api/v1/admin/pay-links/pl_drop/images/reorder" and req.method == "POST":
                b = json.loads(req.post_data or "{}")
                qdg["reorders"].append(b.get("order"))
                vers = qdg["links"][0]["image_versions"]
                new_vers = [vers[i] for i in b["order"]]
                qdg["links"][0]["image_versions"] = new_vers
                qdg["links"][0]["image_version"] = new_vers[0] if new_vers else None
                return 200, qdg["links"][0]
            if path.startswith("/api/v1/admin/pay-links/") and path.endswith("/image"):
                lid = path.split("/")[5]
                url_q = req.url.split("?", 1)[1] if "?" in req.url else ""
                if req.method == "GET":
                    return 200, PNG_BYTES
                if req.method == "POST":
                    qdg["img_uploads"].append((lid, url_q))
                    for l in qdg["links"]:
                        if l["id"] == lid:
                            nv = f"dd{len(qdg['img_uploads']):010x}"
                            if "mode=append" in url_q:
                                l["image_versions"].append(nv)
                            else:
                                if l["image_versions"]: l["image_versions"][0] = nv
                                else: l["image_versions"] = [nv]
                            l["image_version"] = l["image_versions"][0]
                            return 200, l
                if req.method == "DELETE":
                    qdg["img_deletes"].append((lid, url_q))
                    l = qdg["links"][0]
                    if "slot=all" in url_q:
                        l["image_versions"] = []
                    elif "slot=" in url_q:
                        slot = int(url_q.split("slot=")[1].split("&")[0])
                        if 0 <= slot < len(l["image_versions"]):
                            l["image_versions"].pop(slot)
                    elif l["image_versions"]:
                        l["image_versions"].pop(0)
                    l["image_version"] = l["image_versions"][0] if l["image_versions"] else None
                    return 200, l
            if path == "/api/v1/admin/pay-links/pl_drop/waitlist":
                if req.method == "GET":
                    return 200, {"entries": qdg["waitlist"], "count": len(qdg["waitlist"])}
                if req.method == "DELETE":
                    qdg["wl_cleared"] += 1
                    n = len(qdg["waitlist"])
                    qdg["waitlist"] = []
                    qdg["links"][0]["waitlist_count"] = 0
                    return 200, {"removed": n}
            if path == "/api/v1/admin/pay-links/pl_drop/waitlist.csv":
                qdg["wl_csv_hits"] += 1
                return 200, "joined_at,email,handle\r\n2026-12-30T10:00:00Z,fan@example.com,\r\n"
            return signed_in(path, req, calls)

        def c_pay_pages_questions_drops_gallery_waitlist(p, pr, calls):
            p.wait_for_timeout(300)
            # 1. Payments tab displays custom checkout answers on the Pay Page row.
            p.click('#tabs button[data-v="orders"]'); p.wait_for_timeout(300)
            want(pr, "Payments row renders custom checkout answers", p.inner_text("#orders"), "T-shirt size: L")
            want(pr, "Payments row renders second checkout answer", p.inner_text("#orders"), "Engraving text: 21M")

            # 2. Get Paid -> Pay Pages renders answers in Orders to fulfill, Scheduled/3 photos pills, and Waitlist drawer.
            p.click("#tab-inv"); p.wait_for_timeout(350)
            want(pr, "Orders to fulfill displays custom checkout answers", p.inner_text("#pl-open-orders"), "T-shirt size: L")
            card_txt = p.inner_text('#pl-list-wrap [data-pl-slug="drop-tee"]')
            want(pr, "card shows Scheduled pill", card_txt, "Scheduled")
            want(pr, "card shows 3 photos pill", card_txt, "3 photos")
            want(pr, "card shows 2 checkout questions subtitle", card_txt, "2 checkout questions")
            want(pr, "card shows Waitlist (2) button", card_txt, "Waitlist (2)")

            # Open inline Waitlist drawer -> shows email + npub Copy button, CSV download, and confirmed Clear waitlist.
            p.click('[data-pl-waitlist-btn="drop-tee"]'); p.wait_for_timeout(250)
            wl_txt = p.inner_text('[data-pl-waitlist-box="drop-tee"]')
            want(pr, "waitlist drawer lists email signup", wl_txt, "fan@example.com")
            if not p.locator('[data-pl-waitlist-box="drop-tee"] button:text-is("Copy npub (White Noise)")').count():
                pr.append("waitlist drawer must show Copy npub (White Noise) for npub entries")
            p.click('[data-pl-wl-csv="drop-tee"]'); p.wait_for_timeout(200)
            if qdg["wl_csv_hits"] != 1:
                pr.append("Download waitlist (CSV) must fetch /api/v1/admin/pay-links/{id}/waitlist.csv")
            p.click('[data-pl-wl-clear="drop-tee"]'); p.wait_for_timeout(150)
            p.click('#dlg-back button:text-is("Clear waitlist")'); p.wait_for_timeout(250)
            if qdg["wl_cleared"] != 1:
                pr.append("confirmed Clear waitlist must call DELETE /api/v1/admin/pay-links/{id}/waitlist")
            want(pr, "cleared waitlist shows empty state", p.inner_text('[data-pl-waitlist-box="drop-tee"]'), "No one is on this waitlist yet.")

            # 3. Edit / Restock: 5-photo gallery Make cover + slot Remove + Add photo + custom questions/drop toggles PATCH.
            p.click('#pl-list-wrap [data-pl-slug="drop-tee"] button:text-is("Edit / Restock")'); p.wait_for_timeout(200)
            if not p.is_checked('[data-pl-edit-enable-drop="drop-tee"]') or not p.is_checked('[data-pl-edit-enable-questions="drop-tee"]'):
                pr.append("Edit drawer must pre-check Schedule a timed drop and Ask custom checkout questions when already set")
            edit_txt = p.inner_text('[data-pl-edit-box="drop-tee"]')
            want(pr, "Edit drawer shows beginner subtitle for scheduled drops", edit_txt, "Hold sales until a future date and time")
            want(pr, "Edit drawer shows beginner subtitle for custom questions", edit_txt, "Ask buyers for extra details before paying")
            # Switching Store -> Simple -> Store in Edit must snapshot & restore custom questions and drop date.
            p.select_option('[data-pl-edit-kind="drop-tee"]', "simple"); p.wait_for_timeout(80)
            if p.locator('[data-pl-q-editor="drop-tee"] [data-pl-q-row]').count() != 0:
                pr.append("switching Edit to Simple must clear custom questions temporarily")
            p.select_option('[data-pl-edit-kind="drop-tee"]', "store"); p.wait_for_timeout(80)
            if p.locator('[data-pl-q-editor="drop-tee"] [data-pl-q-row]').count() != 2 or not p.is_checked('[data-pl-edit-enable-drop="drop-tee"]'):
                pr.append("switching Edit back to One-page store must restore snapshotted questions and drop schedule")
            if p.locator('[data-pl-gallery-strip="drop-tee"] [data-pl-gallery-slot]').count() != 3:
                pr.append("Edit / Restock gallery strip must show 3 photo slots")
            # Remove all photos must ask for confirmation (canceling keeps all 3 photos).
            p.click('[data-pl-edit-box="drop-tee"] button:text-is("Remove all photos")'); p.wait_for_timeout(120)
            if not p.is_visible("#dlg-back"):
                pr.append("Remove all photos must show a confirmation dialog")
            else:
                p.click('#dlg-back button:text-is("Keep photos")'); p.wait_for_timeout(100)
            if p.locator('[data-pl-gallery-strip="drop-tee"] [data-pl-gallery-slot]').count() != 3:
                pr.append("canceling Remove all photos must preserve all 3 photos")
            p.click('[data-pl-gallery-strip="drop-tee"] [data-pl-make-cover="2"]'); p.wait_for_timeout(250)
            if qdg["reorders"] != [[2, 0, 1]]:
                pr.append(f"Make cover on slot 2 must POST order=[2, 0, 1], got {qdg['reorders']!r}")
            p.click('[data-pl-gallery-strip="drop-tee"] [data-pl-remove-slot="1"]'); p.wait_for_timeout(250)
            if ("pl_drop", "slot=1") not in qdg["img_deletes"]:
                pr.append(f"Remove on slot 1 must DELETE ?slot=1, got {qdg['img_deletes']!r}")
            if p.locator('[data-pl-gallery-strip="drop-tee"] [data-pl-gallery-slot]').count() != 2:
                pr.append("gallery strip must update in-place to 2 slots after removing slot 1")
            p.set_input_files('[data-pl-edit-photo="drop-tee"]', {"name": "extra.png", "mimeType": "image/png", "buffer": PNG_BYTES})
            p.click('[data-pl-edit-box="drop-tee"] button:text-is("Add photo")'); p.wait_for_timeout(250)
            if ("pl_drop", "mode=append") not in qdg["img_uploads"]:
                pr.append(f"Add photo must POST ?mode=append, got {qdg['img_uploads']!r}")
            p.click('[data-pl-edit-box="drop-tee"] button:text-is("Save changes")'); p.wait_for_timeout(300)
            if not qdg["last_patch"] or len(qdg["last_patch"].get("custom_questions") or []) != 2 or not qdg["last_patch"].get("allow_waitlist"):
                pr.append(f"Edit PATCH must preserve custom_questions & allow_waitlist, got {qdg['last_patch']!r}")

            # 4. Create form: Custom questions, Scheduled drop & Waitlist are OFF by default with clear subtitles; panels hidden until toggled ON.
            p.click('#inv-links-body button:text-is("+ New pay page")'); p.wait_for_timeout(200)
            p.click('#pl-create-card [data-pl-kind="store"]'); p.wait_for_timeout(100)
            if p.is_checked("#pl-enable-questions") or p.is_checked("#pl-enable-drop") or p.is_checked("#pl-allow-waitlist"):
                pr.append("Create form must keep custom questions, scheduled drop, and waitlist OFF by default")
            if p.is_visible("#pl-questions-panel") or p.is_visible("#pl-drop-panel"):
                pr.append("Create form must hide #pl-questions-panel and #pl-drop-panel until toggled ON")
            opts_txt = p.inner_text("#pl-store-opts")
            want(pr, "Create form shows beginner subtitle for custom questions", opts_txt, "Ask buyers for extra details before paying")
            want(pr, "Create form shows beginner subtitle for scheduled drops", opts_txt, "Hold sales until a future date and time")

            p.fill("#pl-title", "Workshop Ticket")
            p.fill("#pl-fixed", "40")
            # Turning scheduled drop ON without picking a date prompts clearly.
            p.check("#pl-enable-drop"); p.wait_for_timeout(80)
            if not p.is_visible("#pl-drop-panel"):
                pr.append("Checking #pl-enable-drop must reveal #pl-drop-panel")
            p.click('#inv-links-body button:text-is("Create pay page")'); p.wait_for_timeout(120)
            want(pr, "enabled scheduled drop without date prompts clearly", p.inner_text("#pl-form-msg"), "Pick a future date and time for your scheduled drop")
            p.fill("#pl-opens-at", "2030-06-01T14:00")
            p.check("#pl-allow-waitlist")
            p.check("#pl-enable-questions"); p.wait_for_timeout(80)
            if not p.is_visible("#pl-questions-panel"):
                pr.append("Checking #pl-enable-questions must reveal #pl-questions-panel")
            if p.locator('[data-pl-q-editor="create"] [data-pl-q-row]').count() != 1:
                pr.append("Checking #pl-enable-questions must auto-add 1 blank question row")
            if p.get_attribute('[data-pl-q-editor="create"] [data-pl-q-label]', "aria-label") != "Question 1 label":
                pr.append("Question 1 label input must carry aria-label='Question 1 label'")
            p.fill('[data-pl-q-editor="create"] [data-pl-q-label]', "Session track")
            p.select_option('[data-pl-q-editor="create"] [data-pl-q-kind]', "select")
            p.fill('[data-pl-q-editor="create"] [data-pl-q-options]', "OnlyOne")
            p.click('#inv-links-body button:text-is("Create pay page")'); p.wait_for_timeout(150)
            want(pr, "dropdown with <2 options rejected client-side", p.inner_text("#pl-form-msg"), "at least 2 comma-separated choices")
            p.fill('[data-pl-q-editor="create"] [data-pl-q-options]', "Morning, Afternoon")
            p.check('[data-pl-q-editor="create"] [data-pl-q-req]')
            # Switching Create to Simple clears store-only options, and switching back restores them!
            p.click('#pl-create-card [data-pl-kind="simple"]'); p.wait_for_timeout(80)
            if p.is_checked("#pl-enable-questions") or p.is_checked("#pl-enable-drop") or p.is_checked("#pl-allow-waitlist"):
                pr.append("switching Create to Simple must clear store-only checkboxes")
            p.click('#pl-create-card [data-pl-kind="store"]'); p.wait_for_timeout(80)
            if not p.is_checked("#pl-enable-questions") or not p.is_checked("#pl-enable-drop") or not p.is_checked("#pl-allow-waitlist") or p.input_value('[data-pl-q-editor="create"] [data-pl-q-label]') != "Session track":
                pr.append("switching Create back to One-page store must restore stashed questions, drop, and waitlist")
            p.set_input_files("#pl-photo", [
                {"name": "p1.png", "mimeType": "image/png", "buffer": PNG_BYTES},
                {"name": "p2.png", "mimeType": "image/png", "buffer": PNG_BYTES},
            ])
            if not p.is_visible("#pl-photo-clear"):
                pr.append("selecting Create photos must reveal #pl-photo-clear button")
            p.click("#pl-photo-clear"); p.wait_for_timeout(60)
            if p.is_visible("#pl-photo-clear"):
                pr.append("clicking #pl-photo-clear must reset selection and hide itself")
            p.set_input_files("#pl-photo", [
                {"name": "p1.png", "mimeType": "image/png", "buffer": PNG_BYTES},
                {"name": "p2.png", "mimeType": "image/png", "buffer": PNG_BYTES},
            ])
            p.click('#inv-links-body button:text-is("Create pay page")'); p.wait_for_timeout(450)
            lc = qdg["last_create"]
            if not lc or not lc.get("opens_at") or not lc.get("allow_waitlist") or len(lc.get("custom_questions") or []) != 1:
                pr.append(f"Create POST must include opens_at, allow_waitlist, custom_questions, got {lc!r}")
            if ("pl_created_q", "") not in qdg["img_uploads"] or ("pl_created_q", "mode=append") not in qdg["img_uploads"]:
                pr.append(f"2-photo Create upload must upload slot 0 then ?mode=append, got {qdg['img_uploads']!r}")

        ok &= run_case(pw, "Pay Pages: custom checkout questions, scheduled drops & waitlist drawer, 5-photo gallery manager, and order answers", qdg_handler, c_pay_pages_questions_drops_gallery_waitlist)

        ok &= run_pay_qty_csp_case(pw)
    print(f"SHARD_SUMMARY shard={_SHARD['k']}/{_SHARD['n']} ran={_SHARD['ran']} total={_SHARD['i']}")
    sys.exit(0 if ok else 1)


main()
