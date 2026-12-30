#!/usr/bin/env python3
"""The Get Paid tab (in testing), with the server mocked, at phone width.

It must: stay visible by default as the Get Paid tab with the Invoices and Pay Pages
switches on that tab (not in Settings); make an invoice with the next
number filled in; show the payment request text (amount, business, note, number,
Lightning with its exact end time, Ark) WITHOUT the customer name; draw the
picture (only the facts, QR codes that decode when OpenCV is available); always
show the send-privately warning under an open invoice; drop the Lightning part
once it has run out; offer no sharing for a paid invoice; copy text and picture
to the clipboard; keep an open invoice up to date while it is on screen (and stop
asking once the tab changes); ask "is this right?" before an unusually large amount;
fill the form for the rest of a part payment and for "Invoice again" without making
anything; mark late money handled from the invoice; offer a receipt once paid; and
never scroll sideways or trip the Content-Security-Policy.
Run: python3 tests/e2e/invoices_tab.py [screenshot-dir]
"""
import base64, datetime, json, os, sys
from playwright.sync_api import sync_playwright
from page_assets import HEADERS, serve_asset, watch_csp

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
HTML = open(os.path.join(ROOT, "assets", "dashboard.html")).read()
# localhost is a secure context, so the clipboard works in the test browser.
ORIGIN = "http://localhost:8099"
SHOTS = sys.argv[1] if len(sys.argv) > 1 else ""
BOLT11 = "lntbs10u1p5jfqgqdqydxyzxqr23sqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqpmn3vw"
ARK = "tark1qqexampleexampleexampleexampleexampleexampleexample7f3k"


def iso(seconds_from_now):
    t = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=seconds_from_now)
    return t.strftime("%Y-%m-%dT%H:%M:%SZ")


def inv(n, status="pending", ln_left=3 * 3600, name="Sam Rivera", refresh=False):
    return {
        "id": f"inv_{n}", "invoice_number": str(n), "customer_name": name, "note": "Bathroom tap repair",
        "status": status, "amount_sats": 25000, "paid_sats": 25000 if status == "paid" else 0,
        "fiat_currency": None, "fiat_amount": None, "ark_address": ARK,
        "lightning_invoice": BOLT11, "lightning_expires_at": iso(ln_left), "can_refresh_lightning": refresh,
        "lightning_fee_estimate_sat": 20, "expires_at": iso(24 * 3600), "created_at": iso(-60),
        "paid_at": iso(-10) if status == "paid" else None, "store_name": "Sam's Plumbing",
        "ark_server": None, "test_mode": True,
    }


def run(b, name, steps, clock=False):
    ctx = b.new_context(viewport={"width": 390, "height": 1400}, timezone_id="America/New_York")
    ctx.grant_permissions(["clipboard-read", "clipboard-write"], origin=ORIGIN)
    p = ctx.new_page()
    if clock:
        p.clock.install()
    errs, posts = [], []
    state = {"enabled": False, "list": [], "next": "3", "made": None, "settings": {}, "one": {}, "gets": []}
    p.on("pageerror", lambda e: errs.append(str(e)))
    watch_csp(p, errs)

    def handler(route):
        req = route.request
        path = req.url[len(ORIGIN):].split("?")[0]
        if path in ("/admin", "/admin/"):
            return route.fulfill(status=200, content_type="text/html", body=HTML, headers=HEADERS)
        if serve_asset(route, path):
            return
        if path == "/admin/session":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"authenticated": True, "csrf": "tok", "password_set": True, "twofa": False}))
        if path == "/api/v1/admin/invoices/settings":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({
                "enabled": state["enabled"], "next_number": state["next"], "customer_names": ["Sam Rivera", "Alex"],
                "store_name": "Sam's Plumbing", "open_hours": 24,
                "default_currency": "USD", "currencies": ["USD", "EUR"], "ark_server": None, "test_mode": True,
                **state["settings"]}))
        if path == "/api/v1/admin/invoices/enabled":
            body = json.loads(req.post_data or "{}")
            posts.append(("enabled", body, req.headers.get("x-ebp-csrf")))
            state["enabled"] = bool(body.get("enabled"))
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"enabled": state["enabled"]}))
        if path == "/api/v1/admin/invoices" and req.method == "POST":
            body = json.loads(req.post_data or "{}")
            posts.append(("create", body, req.headers.get("x-ebp-csrf")))
            made = state["made"] or inv(int(body.get("invoice_number") or 3), name=body.get("customer_name") or None)
            state["list"] = [made] + state["list"]
            state["next"] = "4"
            return route.fulfill(status=201, content_type="application/json", body=json.dumps(made))
        if path == "/api/v1/admin/invoices":
            qs = req.url.split("?", 1)[1] if "?" in req.url else ""
            state.setdefault("list_queries", []).append(qs)
            items = state["list"]
            if qs:
                from urllib.parse import parse_qs
                params = parse_qs(qs)
                off = int(params.get("offset", ["0"])[0])
                lim = int(params.get("limit", [str(len(items) or 50)])[0])
                items = items[max(0, off):max(0, off) + max(1, lim)]
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(items))
        if path.startswith("/api/v1/unmatched-payments/") and path.endswith("/resolve"):
            posts.append(("resolve", path.split("/")[4], req.headers.get("x-ebp-csrf")))
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"resolved": True}))
        if path.startswith("/api/v1/admin/invoices/") and path.endswith("/lightning") and req.method == "POST":
            iid = path.split("/")[-2]
            posts.append(("lightning", iid, req.headers.get("x-ebp-csrf")))
            num = int(iid.split("_", 1)[1]) if "_" in iid and iid.split("_", 1)[1].isdigit() else 5
            fresh = inv(num, ln_left=3600, refresh=False)
            state["list"] = [fresh if x["id"] == iid else x for x in state["list"]]
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(fresh))
        if path.startswith("/api/v1/admin/invoices/") and req.method == "GET":
            iid = path.rsplit("/", 1)[1]
            state["gets"].append(iid)
            state.setdefault("queries", []).append(req.url.split("?", 1)[1] if "?" in req.url else "")
            found = state["one"].get(iid) or next((x for x in state["list"] if x["id"] == iid), None)
            if found is None:
                return route.fulfill(status=404, content_type="application/json", body="{}")
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(found))
        if path == "/api/v1/admin/status":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(
                {"checks": [], "counters": {}, "wallet": {}, "mode": "test", "usd_per_btc": 67000}))
        if path == "/api/v1/admin/pay-links" and req.method == "GET":
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(state.get("pay_links") or {"enabled": False, "links": []}))
        if "/api/v1/admin/pay-links/" in path and path.endswith("/toggle") and req.method == "POST":
            body = json.loads(req.post_data or "{}")
            link_id = path.split("/")[-2]
            for x in (state.get("pay_links") or {}).get("links", []):
                if x.get("id") == link_id:
                    x["active"] = bool(body.get("active"))
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"active": bool(body.get("active"))}))
        if "/api/v1/admin/pay-links/" in path and req.method == "DELETE":
            link_id = path.rsplit("/", 1)[-1]
            pl = state.get("pay_links") or {}
            pl["links"] = [x for x in pl.get("links", []) if x.get("id") != link_id]
            return route.fulfill(status=200, content_type="application/json", body=json.dumps({"deleted": True}))
        if path.startswith("/api/v1/invoices") or path.startswith("/api/v1/admin/settlements") or path.startswith("/api/v1/audit-log"):
            return route.fulfill(status=200, content_type="application/json", body="[]")
        return route.fulfill(status=200, content_type="application/json", body="{}")

    p.route(ORIGIN + "/**", handler)
    p.goto(ORIGIN + "/admin")
    p.wait_for_timeout(600)
    problems = []
    try:
        steps(p, problems, state, posts)
    except Exception as e:  # noqa: BLE001
        problems.append(f"check crashed: {e}")
    if errs:
        problems.append(f"script or policy errors: {errs}")
    if p.evaluate("document.documentElement.scrollWidth - window.innerWidth") > 0:
        problems.append("the page scrolls sideways")
    ctx.close()
    print(("FAIL  " if problems else "PASS  ") + name + ("  -> " + "; ".join(problems) if problems else ""))
    return not problems


def open_tab(p):
    p.click("#tab-inv")
    p.wait_for_timeout(400)
    p.evaluate("var f = document.getElementById('fold-manual-inv'); if (f) f.open = true;")
    p.wait_for_timeout(150)


def decode_picture(p):
    """Decode the QR codes in the drawn picture with OpenCV, if it is installed."""
    try:
        import cv2, numpy as np  # noqa: E401
    except Exception:  # noqa: BLE001
        return None
    data = p.evaluate("document.getElementById('inv-pic').src")
    raw = base64.b64decode(data.split(",", 1)[1])
    img = cv2.imdecode(np.frombuffer(raw, np.uint8), cv2.IMREAD_COLOR)
    ok, texts, _, _ = cv2.QRCodeDetector().detectAndDecodeMulti(img)
    return sorted(t for t in texts if t) if ok else []


def main():
    ok = True
    with sync_playwright() as _pw, _pw.chromium.launch() as pw:
        def s_turn_on(p, pr, st, posts):
            if not p.is_visible("#tab-inv"): pr.append("the Get Paid tab must be visible by default")
            if p.inner_text("#tab-inv").strip() != "Get Paid": pr.append(f"the tab must say Get Paid: {p.inner_text('#tab-inv')!r}")
            p.click("#tab-inv"); p.wait_for_timeout(300)
            if "Turn invoices on" not in p.inner_text("#inv-set"): pr.append("the Get Paid tab must offer to turn invoices on")
            if p.is_visible("#fold-manual-inv"): pr.append("the invoices form must stay hidden while invoices are off")
            p.click('#tabs button[data-v="set"]'); p.wait_for_timeout(250)
            if p.is_visible("#inv-set") or p.is_visible("#pay-links-card"): pr.append("the Invoices and Pay Pages switches must not be in Settings")
            p.click("#tab-inv"); p.wait_for_timeout(300)
            p.click("#inv-set button:text-is('Turn invoices on')"); p.wait_for_timeout(400)
            if not posts or posts[-1][0] != "enabled" or posts[-1][1] != {"enabled": True}: pr.append(f"turning on must post enabled=true: {posts}")
            elif posts[-1][2] != "tok": pr.append("the change must carry the CSRF token")
            if not p.is_visible("#tab-inv"): pr.append("the Get Paid tab must stay visible once turned on")
            if p.inner_text("#tab-inv").strip() != "Get Paid": pr.append("the tab must still say Get Paid once turned on")
            if not p.is_visible("#fold-manual-inv"): pr.append("the invoices section must appear once turned on")
        ok &= run(pw, "Get Paid tab visible by default; turn invoices on from that tab", s_turn_on)

        def s_make(p, pr, st, posts):
            st["enabled"] = True
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            if p.input_value("#inv-num") != "3": pr.append(f"the next number must be filled in: {p.input_value('#inv-num')!r}")
            opts = p.eval_on_selector_all("#inv-unit option", "os => os.map(o => o.value)")
            if opts != ["sats", "USD", "EUR"]: pr.append(f"the amount menu must be sats first, then the priced currencies: {opts}")
            if p.input_value("#inv-unit") != "sats": pr.append("the amount menu starts on sats")
            lim = p.inner_text("#inv-limits")
            for must in ["24 hours", "Lightning or Ark", "exact end time", "make a fresh one", "still reaches your wallet"]:
                if must not in lim: pr.append(f"the time limits note is missing {must!r}")
            if p.query_selector("#inv-days"): pr.append("the 'stays open for' menu must be gone")
            p.fill("#inv-amt", "25000"); p.fill("#inv-note", "Bathroom tap repair")
            p.click("#inv-more summary"); p.wait_for_timeout(150); p.fill("#inv-cust", "Sam Rivera")
            p.evaluate("(function(){window.__ft=[];var f=CanvasRenderingContext2D.prototype.fillText;CanvasRenderingContext2D.prototype.fillText=function(t){window.__ft.push(String(t));return f.apply(this,arguments)}})()")
            p.click("#inv-go"); p.wait_for_timeout(600)
            drawn = p.evaluate("window.__ft")
            if "25,000 sats" not in drawn or "about $16.75" not in drawn: pr.append(f"the picture must show the sats and the dollar figure: {drawn}")
            sent = [x for x in posts if x[0] == "create"]
            if not sent: pr.append("nothing was sent"); return
            body = sent[-1][1]
            want = {"sats": 25000, "note": "Bathroom tap repair", "invoice_number": "3", "customer_name": "Sam Rivera"}
            for k, v in want.items():
                if body.get(k) != v: pr.append(f"{k}: sent {body.get(k)!r}, want {v!r}")
            text = p.inner_text("#inv-text")
            for must in ["25,000 sats", "Sam's Plumbing", "Bathroom tap repair", "(invoice 3)", "Pay with Lightning", "It works until", "UTC", BOLT11, "Pay with Ark", ARK, "TEST INVOICE"]:
                if must not in text: pr.append(f"the text is missing {must!r}")
            if "Please pay 25,000 sats (about $16.75) to Sam's Plumbing" not in text: pr.append("the text must show the dollar figure next to the sats: " + text[:120])
            if "Sam Rivera" in text: pr.append("the customer name must not be in the text sent to the customer")
            if "AMOUNT: 25,000 sats\n" + ARK not in text: pr.append("the Ark amount must be on its own line right above the address")
            big = p.evaluate("(function(){var e=document.querySelector('#inv-ark-amt strong');return e?[e.textContent,parseFloat(getComputedStyle(e).fontSize),getComputedStyle(e).fontWeight]:null})()")
            if not big or big[0] != "25,000 sats" or big[1] < 24 or int(big[2]) < 700: pr.append(f"the Ark amount must be big and bold on screen: {big}")
            w = p.inner_text("#inv-warn") if p.is_visible("#inv-warn") else ""
            for must in ["Send this privately", "Proton Mail", "Signal", "cannot stop"]:
                if must not in w: pr.append(f"the warning is missing {must!r}")
            if not p.evaluate("(function(){var i=document.getElementById('inv-pic');return !!i&&i.complete&&i.naturalWidth>=1000})()"):
                pr.append("the picture was not drawn")
            texts = decode_picture(p)
            if texts is not None and texts and texts != sorted([ARK, "lightning:" + BOLT11]):
                pr.append(f"the picture's QR codes decode to {texts}")
            # Copy text, then copy picture: both land on the clipboard.
            p.click("text=Copy text"); p.wait_for_timeout(300)
            if p.evaluate("navigator.clipboard.readText()") != text: pr.append("Copy text must copy exactly the shown text")
            p.click("text=Copy picture"); p.wait_for_timeout(800)
            types = p.evaluate("navigator.clipboard.read().then(function(items){return items.map(function(i){return i.types.join(',')})})")
            if not any("image/png" in t for t in types): pr.append(f"Copy picture must put a PNG on the clipboard: {types}")
            if p.input_value("#inv-num") != "4": pr.append("after making one, the next number must be filled in")
            if "3 · Sam Rivera" not in p.inner_text("#inv-list"): pr.append("the new invoice must be listed with its customer")
            if p.evaluate("getComputedStyle(document.querySelector('#inv-list .pl')).flexDirection") != "column": pr.append("the amount and the invoice line must be on two lines")
            if SHOTS:
                os.makedirs(SHOTS, exist_ok=True)
                p.locator("#inv-out").screenshot(path=os.path.join(SHOTS, "invoice-made.png"))
                data = p.evaluate("document.getElementById('inv-pic').src")
                open(os.path.join(SHOTS, "invoice-picture.png"), "wb").write(base64.b64decode(data.split(",", 1)[1]))
                p.locator("#inv-new").screenshot(path=os.path.join(SHOTS, "invoice-form.png"))
        ok &= run(pw, "makes an invoice: text without the customer name, picture, warning, copy", s_make)

        def s_expired(p, pr, st, posts):
            st["enabled"] = True
            st["list"] = [
                inv(5, ln_left=-3600, refresh=True),
                inv(15, ln_left=-60, refresh=False),
            ]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            rows = p.locator("#inv-list .inv-row")
            rows.nth(1).click(); p.wait_for_timeout(300)
            if p.is_visible("text=Make a fresh Lightning invoice"):
                pr.append("grace-window invoice must not show fresh-invoice button yet")
            if "about 10 minutes after the old one runs out" not in p.inner_text("#inv-out"):
                pr.append(f"grace-window invoice must explain 10-minute wait: {p.inner_text('#inv-out')!r}")
            rows.nth(0).click(); p.wait_for_timeout(300)
            text = p.inner_text("#inv-text")
            if "Lightning" in text or BOLT11 in text: pr.append("a run-out Lightning invoice must not be in the text")
            if ARK not in text: pr.append("the Ark address must stay")
            if not p.is_visible("text=Make a fresh Lightning invoice"): pr.append("the fresh-invoice button must show")
            if not p.is_visible("#inv-warn"): pr.append("the warning must show under every open invoice")
            texts = decode_picture(p)
            if texts is not None and texts and texts != [ARK]: pr.append(f"the picture must hold only the Ark code: {texts}")
            p.click("text=Make a fresh Lightning invoice"); p.wait_for_timeout(400)
            if not any(x[0] == "lightning" for x in posts):
                pr.append("clicking Make a fresh Lightning invoice must POST /lightning")
            if "Fresh Lightning invoice ready" not in p.inner_text("#inv-out-msg"):
                pr.append(f"refreshing Lightning invoice must confirm readiness: {p.inner_text('#inv-out-msg')!r}")
            if BOLT11 not in p.inner_text("#inv-text"):
                pr.append("refreshed invoice text must include the fresh Lightning invoice")
        ok &= run(pw, "a run-out Lightning invoice explains the 10-minute grace window, leaves Ark only, and confirms refresh", s_expired)

        def s_paid(p, pr, st, posts):
            st["enabled"] = True
            st["list"] = [inv(6, status="paid")]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            if p.is_visible("#inv-text") or p.is_visible("text=Copy text") or p.is_visible("#inv-pic"):
                pr.append("a paid invoice must offer nothing to send")
            if "Paid" not in p.inner_text("#inv-out"): pr.append("a paid invoice must say Paid")
        ok &= run(pw, "a paid invoice offers nothing to send", s_paid)

        def s_late(p, pr, st, posts):
            st["enabled"] = True
            late = inv(7, status="expired")
            late["created_at"], late["expires_at"] = iso(-30 * 3600), iso(-6 * 3600)
            late["payments"] = [{"rail": "ark", "amount_sats": 25000, "detected_at": iso(-60), "counted": False,
                                 "reason": "paid_after_expiry", "handled": False}]
            late["late_sats"], late["late_at"] = 25000, iso(-60)
            part = inv(8, status="underpaid")
            part["paid_sats"] = 10000
            part["payments"] = [{"rail": "lightning", "amount_sats": 10000, "detected_at": iso(-30), "counted": True,
                                 "reason": None, "handled": False}]
            st["list"] = [late, part]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            rows = p.locator("#inv-list .inv-row")
            first = rows.nth(0).inner_text()
            if "Expired" not in first or "Paid late" not in first:
                pr.append(f"an invoice paid after its time shows both Expired and Paid late: {first!r}")
            if "25,000 sats arrived by Ark after its 24 hours ran out" not in first:
                pr.append(f"the row says what arrived: {first!r}")
            if "Part paid: 10,000 of 25,000 sats" not in rows.nth(1).inner_text():
                pr.append("a part-paid invoice says how much of it was paid")
            rows.nth(0).click(); p.wait_for_timeout(300)
            if not p.is_visible("#inv-late") or "listed under Alerts" not in p.inner_text("#inv-late"):
                pr.append("the opened invoice explains the late money")
            story = p.inner_text("#inv-story")
            for want in ("Made", "Time to pay ran out", "arrived after it stopped taking payments"):
                if want not in story: pr.append(f"the story must say {want!r}: {story!r}")
            if story.index("Time to pay ran out") > story.index("arrived after"):
                pr.append("the story is in time order")
            if p.is_visible("#inv-text"): pr.append("an expired invoice offers nothing to send")
            rows.nth(1).click(); p.wait_for_timeout(300)
            if "Paid 10,000 sats by Lightning" not in p.inner_text("#inv-story"):
                pr.append("a counted payment is in the story")
            if not p.is_visible("#inv-text"): pr.append("a part-paid invoice can still be sent again")
            if SHOTS:
                rows.nth(0).click(); p.wait_for_timeout(200)
                p.locator("#inv-list").screenshot(path=os.path.join(SHOTS, "invoice-late-list.png"))
                p.locator("#inv-out").screenshot(path=os.path.join(SHOTS, "invoice-late-story.png"))
        ok &= run(pw, "money after the invoice closed shows on it: Expired and Paid late, and its story", s_late)

        def s_cancelled_and_twice(p, pr, st, posts):
            # Invoice drill 4.2 and 5.1: money after cancelling, and a second payment, are shown
            # on the invoice with their own words and are never counted.
            st["enabled"] = True
            gone = inv(9, status="cancelled")
            gone["payments"] = [{"rail": "ark", "amount_sats": 25000, "detected_at": iso(-60), "counted": False,
                                 "reason": "invoice_closed", "handled": False}]
            gone["late_sats"], gone["late_at"] = 25000, iso(-60)
            twice = inv(10, status="paid")
            twice["payments"] = [
                {"rail": "ark", "amount_sats": 25000, "detected_at": iso(-120), "counted": True, "reason": None, "handled": False},
                {"rail": "ark", "amount_sats": 25000, "detected_at": iso(-60), "counted": False, "reason": "invoice_closed", "handled": False},
            ]
            twice["late_sats"], twice["late_at"] = 25000, iso(-60)
            st["list"] = [gone, twice]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            rows = p.locator("#inv-list .inv-row")
            first, second = rows.nth(0).inner_text(), rows.nth(1).inner_text()
            if "Cancelled" not in first or "Paid after cancelling" not in first:
                pr.append(f"a cancelled invoice that was paid shows Cancelled and Paid after cancelling: {first!r}")
            if "25,000 sats arrived by Ark after it was cancelled" not in first:
                pr.append(f"the row says what arrived after cancelling: {first!r}")
            if "Paid again" not in second:
                pr.append(f"a second payment shows Paid again: {second!r}")
            if "after it was already paid" not in second:
                pr.append(f"the row says the money came after it was already paid: {second!r}")
            if "Paid late" in first + second:
                pr.append("neither is called Paid late")
            rows.nth(0).click(); p.wait_for_timeout(300)
            if not p.is_visible("#inv-late") or "listed under Alerts" not in p.inner_text("#inv-late"):
                pr.append("the opened cancelled invoice explains the money and points to Alerts")
            if p.is_visible("#inv-text"): pr.append("a cancelled invoice offers nothing to send")
        ok &= run(pw, "money after cancelling and a second payment show on the invoice with their own words", s_cancelled_and_twice)

        def s_live(p, pr, st, posts):
            st["enabled"] = True
            st["list"] = [inv(9)]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            left = p.inner_text("#inv-left") if p.is_visible("#inv-left") else ""
            if "left to pay" not in left or not left.startswith(("23 h", "24 h")):
                pr.append(f"an open invoice says how long is left: {left!r}")
            # Nothing changed: the screen stays as it is.
            p.clock.fast_forward(16000); p.wait_for_timeout(300)
            if "inv_9" not in st["gets"]: pr.append("an open invoice on screen is asked for again")
            # It asks the server to answer the moment the invoice changes, and says what it shows now.
            if not any("wait=15" in q and "seen=pending" in q and "got=0" in q for q in st.get("queries", [])):
                pr.append(f"an open invoice asks to be told when it changes: {st.get('queries')!r}")
            # The customer pays: it turns Paid by itself.
            paid = inv(9, status="paid")
            st["one"]["inv_9"] = paid; st["list"] = [paid]
            p.clock.fast_forward(16000); p.wait_for_timeout(400)
            out = p.inner_text("#inv-out")
            if "Paid" not in p.inner_text("#inv-out .pills"): pr.append(f"it must turn Paid without a reload: {out[:200]!r}")
            if "Paid. The money is in your wallet." not in out: pr.append("it must say it was paid")
            if p.is_visible("#inv-left"): pr.append("a paid invoice shows no time left")
            # Closed now, and on another tab: no more asking.
            n = len(st["gets"])
            p.clock.fast_forward(60000); p.wait_for_timeout(300)
            if len(st["gets"]) != n: pr.append("a paid invoice is not asked for again")
            st["list"] = [inv(11)]
            p.click('#tabs button[data-v="home"]'); open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(200)
            n = len(st["gets"])
            p.clock.fast_forward(60000); p.wait_for_timeout(300)
            if len(st["gets"]) != n: pr.append("leaving the tab stops the asking")
        ok &= run(pw, "an open invoice on screen keeps itself up to date and shows the time left", s_live, clock=True)

        def s_big(p, pr, st, posts):
            st["enabled"] = True
            st["settings"] = {"largest_sats": 25000, "usd_per_btc": 67000, "prices": {"USD": 67000, "EUR": 62000}}
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            # A usual amount: no question.
            p.fill("#inv-amt", "30000"); p.click("#inv-go"); p.wait_for_timeout(400)
            if p.is_visible(".dlg"): pr.append("a usual amount must not ask")
            if len([x for x in posts if x[0] == "create"]) != 1: pr.append("a usual amount is made straight away")
            # A typo with an extra zero or two: asked first, and Go back makes nothing.
            p.fill("#inv-amt", "2500000"); p.click("#inv-go"); p.wait_for_timeout(300)
            if not p.is_visible(".dlg"): pr.append("a very large amount must ask first"); return
            d = p.inner_text(".dlg")
            for want in ("2,500,000 sats", "about $1,675", "more than 10 times your largest invoice so far (25,000 sats)"):
                if want not in d: pr.append(f"the question must say {want!r}: {d!r}")
            if SHOTS: p.screenshot(path=os.path.join(SHOTS, "invoice-big-amount.png"))
            p.click("text=Go back and check"); p.wait_for_timeout(300)
            if len([x for x in posts if x[0] == "create"]) != 1: pr.append("Go back must make nothing")
            # In dollars: the dollar amount itself is checked.
            p.select_option("#inv-unit", "USD"); p.fill("#inv-amt", "2400"); p.click("#inv-go"); p.wait_for_timeout(300)
            d = p.inner_text(".dlg") if p.is_visible(".dlg") else ""
            if "USD 2400" not in d or "about $2,400" not in d: pr.append(f"a large dollar amount asks too: {d!r}")
            p.click("text=Yes, make it"); p.wait_for_timeout(400)
            made = [x for x in posts if x[0] == "create"]
            if len(made) != 2 or made[-1][1].get("fiat") != {"currency": "USD", "amount": "2400"}:
                pr.append(f"Yes must make it as typed: {made[-1:]}")
        ok &= run(pw, "asks before an unusually large amount", s_big)

        def s_rest(p, pr, st, posts):
            st["enabled"] = True
            part = inv(10, status="expired")
            part["paid_sats"] = 10000
            part["created_at"], part["expires_at"] = iso(-30 * 3600), iso(-6 * 3600)
            part["payments"] = [{"rail": "lightning", "amount_sats": 10000, "detected_at": iso(-29 * 3600), "counted": True,
                                 "reason": None, "handled": False, "unmatched_id": None}]
            st["list"] = [part]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            btn = p.locator("text=Make a new invoice for the 15,000 sats still owed")
            if not btn.is_visible(): pr.append("an expired part-paid invoice offers to bill the rest"); return
            btn.click(); p.wait_for_timeout(300)
            got = {k: p.input_value(k) for k in ("#inv-amt", "#inv-unit", "#inv-note", "#inv-cust", "#inv-num")}
            want = {"#inv-amt": "15000", "#inv-unit": "sats", "#inv-note": "Rest of invoice 10: Bathroom tap repair",
                    "#inv-cust": "Sam Rivera", "#inv-num": "3"}
            if got != want: pr.append(f"the form must be filled for the rest: {got}")
            if "still owed" not in p.inner_text("#inv-msg"): pr.append("the form says where it came from")
            if any(x[0] == "create" for x in posts): pr.append("filling the form must not make an invoice")
            # The rest arrived too late: offering to bill it again could charge twice.
            part["late_sats"], part["late_at"] = 15000, iso(-60)
            part["payments"].append({"rail": "ark", "amount_sats": 15000, "detected_at": iso(-60), "counted": False,
                                     "reason": "paid_after_expiry", "handled": False, "unmatched_id": "unm_r"})
            st["list"] = [part]
            p.click('#tabs button[data-v="home"]'); open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            if p.locator("#inv-out button", has_text="still owed").count(): pr.append("no 'bill the rest' once late money has arrived")
        ok &= run(pw, "bills the rest of a part payment by filling the form", s_rest)

        def s_again(p, pr, st, posts):
            st["enabled"] = True
            old = inv(6, status="paid")
            old["fiat_currency"], old["fiat_amount"] = "USD", "25.00"
            st["list"] = [old]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            p.click("text=Invoice again"); p.wait_for_timeout(300)
            got = {k: p.input_value(k) for k in ("#inv-amt", "#inv-unit", "#inv-note", "#inv-cust")}
            want = {"#inv-amt": "25.00", "#inv-unit": "USD", "#inv-note": "Bathroom tap repair", "#inv-cust": "Sam Rivera"}
            if got != want: pr.append(f"Invoice again copies the amount, note and customer: {got}")
            if "today's price" not in p.inner_text("#inv-msg"): pr.append("a money amount says it is priced again today")
            if any(x[0] == "create" for x in posts): pr.append("Invoice again must not make anything by itself")
        ok &= run(pw, "Invoice again fills the form from an old invoice", s_again)

        def s_fiat_made(p, pr, st, posts):
            st["enabled"] = True
            made = inv(8)
            made["fiat_currency"], made["fiat_amount"] = "EUR", "20.00"
            st["list"] = [made]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            p.evaluate("(function(){window.__ft=[];var f=CanvasRenderingContext2D.prototype.fillText;CanvasRenderingContext2D.prototype.fillText=function(t){window.__ft.push(String(t));return f.apply(this,arguments)}})()")
            p.click("#inv-list .inv-row"); p.wait_for_timeout(500)
            text = p.inner_text("#inv-text") if p.query_selector("#inv-text") else ""
            if "Please pay 25,000 sats (EUR 20.00) to" not in text: pr.append("an invoice made in euros shows the exact euro amount next to the sats: " + text[:120])
            drawn = p.evaluate("window.__ft")
            if "EUR 20.00" not in drawn: pr.append(f"the picture shows the exact euro amount: {drawn}")
        ok &= run(pw, "an invoice made in euros shows euros by the sats", s_fiat_made)

        def s_handled(p, pr, st, posts):
            st["enabled"] = True
            late = inv(7, status="expired")
            late["created_at"], late["expires_at"] = iso(-30 * 3600), iso(-6 * 3600)
            pay = {"rail": "ark", "amount_sats": 25000, "detected_at": iso(-60), "counted": False,
                   "reason": "paid_after_expiry", "handled": False, "unmatched_id": "unm_1"}
            late["payments"], late["late_sats"], late["late_at"] = [pay], 25000, iso(-60)
            st["list"] = [late]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            done = json.loads(json.dumps(late)); done["payments"][0]["handled"] = True
            st["one"]["inv_7"] = done
            p.click("#inv-out >> text=Mark handled"); p.wait_for_timeout(500)
            res = [x for x in posts if x[0] == "resolve"]
            if res != [("resolve", "unm_1", "tok")]: pr.append(f"Mark handled marks its Alerts row, with the CSRF token: {res}")
            txt = p.inner_text("#inv-late")
            if "You marked it handled." not in txt: pr.append(f"the invoice says it was handled: {txt!r}")
            if p.locator("#inv-out >> text=Mark handled").count(): pr.append("no button once handled")
            if "Paid late" not in p.inner_text("#inv-out .pills"): pr.append("it still shows Paid late")
            if "marked handled under Alerts" not in p.inner_text("#inv-story"): pr.append("the story keeps the payment, as handled")
        ok &= run(pw, "late money can be marked handled from the invoice", s_handled)

        def s_receipt(p, pr, st, posts):
            st["enabled"] = True
            st["list"] = [inv(6, status="paid")]
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            r = p.inner_text("#inv-receipt") if p.is_visible("#inv-receipt") else ""
            for want in ("TEST RECEIPT", "Receipt from Sam's Plumbing", "Invoice 6: Bathroom tap repair", "Paid in full: 25,000 sats", "Paid on", "Thank you!"):
                if want not in r: pr.append(f"the receipt must say {want!r}: {r!r}")
            for never in ("Sam Rivera", ARK, BOLT11):
                if never in r: pr.append(f"the receipt must not hold {never!r}")
            p.click("text=Copy receipt"); p.wait_for_timeout(300)
            if p.evaluate("navigator.clipboard.readText()") != r: pr.append("Copy receipt copies the shown receipt")
            if "Receipt copied." not in p.inner_text("#inv-out-msg"): pr.append("it says the receipt was copied")
            if not p.is_visible("#inv-receipt-pic"): pr.append("a paid invoice shows a receipt picture to copy or save")
            if not p.is_visible("#inv-print"): pr.append("an invoice has a Print / Save PDF button")
            p.click("#inv-list button:has-text('Duplicate')"); p.wait_for_timeout(200)
            if p.input_value("#inv-amt") != "25000" or p.input_value("#inv-cust") != "Sam Rivera":
                pr.append("Duplicate in the invoice list pre-fills the new-invoice form")
            if SHOTS: p.locator("#inv-out").screenshot(path=os.path.join(SHOTS, "invoice-receipt.png"))
        ok &= run(pw, "a paid invoice offers a receipt (text and picture), Print/Save PDF, and Duplicate", s_receipt)

        def s_native_share(p, pr, st, posts):
            st["enabled"] = True
            st["list"] = [inv(9)]
            st["pay_links"] = {
                "enabled": True,
                "public_base": "https://pay.myshop.com",
                "links": [
                    {"id": "pl_1", "slug": "coffee", "title": "Buy me a coffee", "currency": "USD", "fixed_amount": "5", "presets": [], "allow_custom": False, "active": True},
                    {"id": "pl_2", "slug": "old", "title": "Old promo", "currency": "USD", "fixed_amount": "10", "presets": [], "allow_custom": False, "active": False},
                ],
            }
            p.add_init_script("""
                window.__shares = [];
                window.__shareMode = 'ok';
                navigator.share = function(data) {
                    window.__shares.push({ title: data.title || '', text: data.text || '', url: data.url || '', hasFiles: !!(data.files && data.files.length) });
                    if (window.__shareMode === 'abort') {
                        var err = new Error('cancelled'); err.name = 'AbortError';
                        return Promise.reject(err);
                    }
                    return Promise.resolve();
                };
            """)
            p.reload(); p.wait_for_timeout(600)
            p.click("#tab-inv"); p.wait_for_timeout(400)
            p.evaluate("var f = document.getElementById('fold-inv-links'); if (f) f.open = true;")
            p.wait_for_timeout(200)
            # Active Pay Page has Share button; paused Pay Page does not; main /pay has Share main link.
            if p.locator("#inv-links-body button", has_text="Share main link").count() != 1:
                pr.append("Pay Pages should show Share main link when navigator.share is available")
            share_btns = p.locator("#pl-list-wrap .pl-item button", has_text="Share")
            if share_btns.count() != 1:
                pr.append(f"expected 1 Share button (active Pay Page only), saw {share_btns.count()}")
            p.locator("#inv-links-body button", has_text="Share main link").click(); p.wait_for_timeout(150)
            share_btns.first.click(); p.wait_for_timeout(150)
            # Cancelled share (AbortError) must not show an error message.
            p.evaluate("window.__shareMode = 'abort'")
            share_btns.first.click(); p.wait_for_timeout(150)
            if p.is_visible("#pl-msg") and p.inner_text("#pl-msg").strip():
                pr.append("cancelling the native share sheet must stay silent")
            p.evaluate("window.__shareMode = 'ok'")
            # Open invoice Share passes title + text.
            p.evaluate("var f = document.getElementById('fold-manual-inv'); if (f) f.open = true;")
            p.click("#inv-list .inv-row"); p.wait_for_timeout(300)
            p.locator("#inv-out button", has_text="Share").first.click(); p.wait_for_timeout(200)
            shares = p.evaluate("window.__shares")
            if len(shares) != 4:
                pr.append(f"expected 4 share calls, saw {len(shares)}: {shares}")
            else:
                if shares[0]["url"] != "https://pay.myshop.com/pay":
                    pr.append(f"main link share URL mismatch: {shares[0]}")
                if shares[1]["url"] != "https://pay.myshop.com/pay/coffee" or shares[1]["title"] != "Buy me a coffee":
                    pr.append(f"Pay Page share mismatch: {shares[1]}")
                if shares[3]["title"] != "Invoice 9" or "25,000 sats" not in shares[3]["text"]:
                    pr.append(f"Invoice share mismatch: {shares[3]}")
        ok &= run(pw, "native Share button (navigator.share) works on Pay Pages and Invoices", s_native_share)

        def s_website_button(p, pr, st, posts):
            st["enabled"] = True
            st["pay_links"] = {
                "enabled": True,
                "public_base": "https://pay.myshop.com",
                "accent": "#1a7f5a",
                "links": [
                    {"id": "pl_1", "slug": "coffee", "title": "Buy me a coffee", "currency": "USD", "fixed_amount": "5", "presets": [], "allow_custom": False, "active": True},
                    {"id": "pl_2", "slug": "old", "title": "Old promo", "currency": "USD", "fixed_amount": "10", "presets": [], "allow_custom": False, "active": False},
                ],
            }
            p.reload(); p.wait_for_timeout(600)
            p.click("#tab-inv"); p.wait_for_timeout(400)
            p.evaluate("var f = document.getElementById('fold-inv-links'); if (f) f.open = true;")
            p.wait_for_timeout(200)
            btns = p.locator("#pl-list-wrap .pl-item button", has_text="Website button")
            if btns.count() != 1:
                pr.append(f"expected 1 Website button (active Pay Page only), saw {btns.count()}")
                return
            btns.first.click(); p.wait_for_timeout(200)
            box = p.locator("[data-pl-button-box='coffee']")
            if not box.is_visible():
                pr.append("Website button panel did not open")
                return
            html_snip = p.inner_text("[data-pl-html='coffee']")
            md_snip = p.inner_text("[data-pl-md='coffee']")
            if 'href="https://pay.myshop.com/pay/coffee"' not in html_snip or 'data-ebp-pay="coffee"' not in html_snip:
                pr.append(f"unexpected HTML button snippet: {html_snip!r}")
            if "background:#1a7f5a;color:#ffffff;" not in html_snip:
                pr.append(f"expected store accent colour in HTML button: {html_snip!r}")
            if "<script" in html_snip.lower():
                pr.append("HTML button snippet must contain zero JavaScript")
            if md_snip != "[Pay with Bitcoin](https://pay.myshop.com/pay/coffee)":
                pr.append(f"unexpected Markdown snippet: {md_snip!r}")
            # Custom label with HTML/script characters must be escaped cleanly.
            p.fill("[data-pl-button-label='coffee']", "Buy <script>alert(1)</script> [now]")
            p.wait_for_timeout(150)
            html_snip2 = p.inner_text("[data-pl-html='coffee']")
            md_snip2 = p.inner_text("[data-pl-md='coffee']")
            if "&lt;script&gt;alert(1)&lt;/script&gt;" not in html_snip2 or "<script" in html_snip2.lower():
                pr.append(f"HTML label was not escaped: {html_snip2!r}")
            if "\\[now\\]" not in md_snip2:
                pr.append(f"Markdown brackets were not escaped: {md_snip2!r}")
            p.locator("[data-pl-button-box='coffee'] button", has_text="Copy HTML button").click(); p.wait_for_timeout(200)
            if p.evaluate("navigator.clipboard.readText()") != html_snip2:
                pr.append("Copy HTML button did not copy the shown HTML snippet")
            if "HTML button copied." not in p.inner_text("#pl-msg"):
                pr.append("missing HTML copy confirmation")
            p.locator("[data-pl-button-box='coffee'] button", has_text="Copy Markdown").click(); p.wait_for_timeout(200)
            if p.evaluate("navigator.clipboard.readText()") != md_snip2:
                pr.append("Copy Markdown did not copy the shown Markdown snippet")
            if "Markdown link copied." not in p.inner_text("#pl-msg"):
                pr.append("missing Markdown copy confirmation")
            # Optional panel embed fold carries data-ebp-mode="panel" and self-hosted /assets/embed.js.
            p.locator("[data-pl-button-box='coffee'] details.fold summary").click(); p.wait_for_timeout(150)
            emb_snip = p.inner_text("[data-pl-embed='coffee']")
            if 'data-ebp-mode="panel"' not in emb_snip or 'src="https://pay.myshop.com/assets/embed.js"' not in emb_snip:
                pr.append(f"unexpected panel embed snippet: {emb_snip!r}")
            if "&lt;script&gt;alert(1)&lt;/script&gt;" not in emb_snip:
                pr.append(f"panel embed did not escape custom label: {emb_snip!r}")
            p.locator("[data-pl-button-box='coffee'] button", has_text="Copy panel embed").click(); p.wait_for_timeout(200)
            if p.evaluate("navigator.clipboard.readText()") != emb_snip:
                pr.append("Copy panel embed did not copy the shown embed snippet")
            if "Panel embed copied." not in p.inner_text("#pl-msg"):
                pr.append("missing panel embed copy confirmation")
        ok &= run(pw, "Pay Pages offer a copy-paste Website button (HTML, Markdown, and optional panel embed)", s_website_button)

        def s_website_button_mutations(p, pr, st, posts):
            st["enabled"] = True
            st["pay_links"] = {
                "enabled": True,
                "public_base": "https://pay.myshop.com",
                "accent": "#1a7f5a",
                "links": [
                    {"id": "pl_1", "slug": "coffee", "title": "Buy me a coffee", "currency": "USD", "fixed_amount": "5", "presets": [], "allow_custom": False, "active": True},
                    {"id": "pl_2", "slug": "tea", "title": "Buy tea", "currency": "USD", "fixed_amount": "6", "presets": [], "allow_custom": False, "active": True},
                    {"id": "pl_3", "slug": "sup", "title": "Buy soup", "currency": "USD", "fixed_amount": "7", "presets": [], "allow_custom": False, "active": True},
                ],
            }
            p.reload(); p.wait_for_timeout(600)
            p.click("#tab-inv"); p.wait_for_timeout(400)
            p.evaluate("var f = document.getElementById('fold-inv-links'); if (f) f.open = true;")
            p.wait_for_timeout(200)
            coffee = p.locator("#pl-list-wrap .pl-item", has_text="Buy me a coffee")
            coffee.locator("button", has_text="Website button").click(); p.wait_for_timeout(200)
            if not p.locator("[data-pl-button-box='coffee']").is_visible():
                pr.append("Website button panel did not open"); return
            # Pause a *different* Pay Page while the Website button panel is open.
            tea = p.locator("#pl-list-wrap .pl-item", has_text="Buy tea")
            tea.locator("button", has_text="Pause").click(); p.wait_for_timeout(500)
            if "Paused" not in tea.inner_text():
                pr.append("pausing another Pay Page while the Website button panel is open must refresh the list")
            if "Pay page paused." not in p.inner_text("#pl-msg"):
                pr.append("pause confirmation message must show even with the Website button panel open")
            if not p.locator("[data-pl-button-box='coffee']").is_visible():
                pr.append("the open Website button panel for the untouched page should stay open")
            # Delete another Pay Page while the panel is open.
            sup = p.locator("#pl-list-wrap .pl-item", has_text="Buy soup")
            sup.locator("button", has_text="Delete").click(); p.wait_for_timeout(200)
            p.locator(".dlg button", has_text="Delete pay page").click(); p.wait_for_timeout(500)
            if p.locator("#pl-list-wrap .pl-item", has_text="Buy soup").count() != 0:
                pr.append("deleting another Pay Page while the Website button panel is open must refresh the list")
            if "Pay page deleted." not in p.inner_text("#pl-msg"):
                pr.append("delete confirmation message must show even with the Website button panel open")
        ok &= run(pw, "Pay Page mutations refresh the list while a Website button panel is open", s_website_button_mutations)

        def s_pagination_and_abort_long_poll(p, pr, st, posts):
            st["enabled"] = True
            # 12 invoices (newest 12 .. oldest 1): tests 5-per-page server-side paging with limit=6&offset=...
            st["list"] = [inv(12 - i) for i in range(12)]
            p.add_init_script("""
                window.__waitMax = 0;
                window.__waitCur = 0;
                window.__waitAborts = 0;
                var origFetch = window.fetch;
                window.fetch = function(url, opts) {
                    if (typeof url === 'string' && url.indexOf('?wait=15') >= 0) {
                        window.__waitCur++;
                        if (window.__waitCur > window.__waitMax) window.__waitMax = window.__waitCur;
                        var sig = opts && opts.signal;
                        return new Promise(function(resolve, reject) {
                            var done = false;
                            if (sig) {
                                sig.addEventListener('abort', function() {
                                    if (done) return;
                                    done = true;
                                    window.__waitCur--;
                                    window.__waitAborts++;
                                    var e = new Error('Aborted'); e.name = 'AbortError';
                                    reject(e);
                                });
                            }
                        });
                    }
                    return origFetch.apply(this, arguments);
                };
            """)
            p.reload(); p.wait_for_timeout(600)
            open_tab(p)
            queries = st.get("list_queries", [])
            if not queries or "limit=6&offset=0" not in queries[-1]:
                pr.append(f"page 1 must request limit=6&offset=0, saw {queries[-1:]!r}")
            rows = p.locator("#inv-list .inv-row")
            if rows.count() != 5 or "Invoice 12" not in rows.nth(0).inner_text():
                pr.append(f"page 1 must render 5 rows starting at Invoice 12, saw count={rows.count()}")
            # Click 3 open invoices rapidly, then switch page, then leave tab: at most 1 long-poll at a time and 0 left after leaving.
            for i in range(3):
                rows.nth(i).click(); p.wait_for_timeout(80)
            p.locator("#inv-list .pager button", has_text="Older").click(); p.wait_for_timeout(300)
            if "limit=6&offset=5" not in st.get("list_queries", [""])[-1]:
                pr.append(f"page 2 must request limit=6&offset=5, saw {st.get('list_queries', [])[-1:]!r}")
            if "Invoice 7" not in p.locator("#inv-list .inv-row").nth(0).inner_text():
                pr.append("page 2 must start at Invoice 7")
            p.locator("#inv-list .pager button", has_text="Older").click(); p.wait_for_timeout(300)
            if "limit=6&offset=10" not in st.get("list_queries", [""])[-1]:
                pr.append(f"page 3 must request limit=6&offset=10, saw {st.get('list_queries', [])[-1:]!r}")
            if p.locator("#inv-list .inv-row").count() != 2:
                pr.append("page 3 must show the final 2 invoices")
            p.click('#tabs button[data-v="home"]'); p.wait_for_timeout(150)
            ws = p.evaluate("({max: window.__waitMax, cur: window.__waitCur, aborts: window.__waitAborts})")
            if ws["max"] != 1 or ws["cur"] != 0 or ws["aborts"] < 3:
                pr.append(f"long-poll must abort previous request and leave 0 in-flight on leave: {ws}")
        ok &= run(pw, "invoice list uses server-side offset pagination and aborts stale ?wait=15 long-polls", s_pagination_and_abort_long_poll)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
