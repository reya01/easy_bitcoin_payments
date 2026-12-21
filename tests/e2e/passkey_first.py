#!/usr/bin/env python3
"""Passkey-first sign-in & approvals UI tests (mocked server).

Verifies Option A (opt-in passkey-first mode with password+TOTP fallback):
1. Login screen shows one-tap "Sign in with a passkey" when passkey_first_login is true,
   tucks #login-form behind "Or sign in with password instead", and signs in via
   /admin/login/passkey/begin -> finish.
2. Login screen stays unchanged when passkey_first_login is false, and the password
   fallback toggle reveals #login-form cleanly.
3. Settings -> Safety -> Two-step sign-in shows the "Passkey-first sign-in & approvals"
   toggle card and turns it on via /admin/passkeys/mode.
4. Protected action forms (e.g. Payout address) show "Approve with passkey" and submit
   with a `pkf:` ticket and empty password, keep "Use password & app code instead"
   working as fallback, and keep the Backup download password box visible.
"""
import json
import os
import sys
from playwright.sync_api import sync_playwright
from page_assets import HEADERS, serve_asset, watch_csp

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
HTML = open(os.path.join(ROOT, "assets", "dashboard.html")).read()
ORIGIN = "http://ebp.test"

KEY = {
    "id": 1,
    "name": "Bitwarden on laptop",
    "synced": True,
    "created_at": 1700000000,
    "last_used_at": 1700000100,
}

GET_OPTIONS = {
    "challenge": "Y2hhbGxlbmdlLTEyMzQ1Njc4OTA",
    "rpId": "ebp.test",
    "timeout": 120000,
    "userVerification": "required",
    "allowCredentials": [{"type": "public-key", "id": "Y3JlZC0x"}],
}

FAKE_WEBAUTHN = """
window.PublicKeyCredential = function () {};
Object.defineProperty(navigator, 'credentials', {
  configurable: true,
  value: {
    create: function () { return Promise.reject(new Error('not used')); },
    get: function () {
      var enc = function (s) {
        var b = new Uint8Array(s.length);
        for (var i = 0; i < s.length; i++) b[i] = s.charCodeAt(i);
        return b.buffer;
      };
      return Promise.resolve({
        id: 'Y3JlZC0x',
        response: {
          clientDataJSON: enc('{"type":"webauthn.get"}'),
          authenticatorData: enc('authdata'),
          signature: enc('sig')
        }
      });
    }
  }
});
"""


def make_ctx(browser, state, calls):
    ctx = browser.new_context(viewport={"width": 412, "height": 915})
    p = ctx.new_page()
    p.set_default_timeout(5000)
    p.add_init_script(FAKE_WEBAUTHN)
    errs = []
    p.on("pageerror", lambda e: errs.append(str(e)))
    watch_csp(p, errs)

    def handler(route):
        req = route.request
        path = req.url[len(ORIGIN):].split("?")[0]
        if path in ("/admin", "/admin/"):
            return route.fulfill(status=200, content_type="text/html", body=HTML, headers=HEADERS)
        if serve_asset(route, path):
            return
        body_raw = req.post_data or ""
        calls.append((req.method, path, body_raw))

        def ok(obj):
            return route.fulfill(status=200, content_type="application/json", body=json.dumps(obj))

        if path == "/admin/session":
            return ok({
                "authenticated": state["auth"],
                "csrf": "tok" if state["auth"] else None,
                "password_set": True,
                "twofa": state["auth"] and True,
                "twofa_declined": False,
                "paused": False,
                "passkeys": state["auth"] and True,
                "passkey_first": state["auth"] and state["pk_first"],
                "passkey_first_login": state["pk_first"],
            })
        if path == "/admin/login/passkey/begin":
            return ok({"options": GET_OPTIONS, "passkey_domain_moved": False})
        if path == "/admin/login/passkey/finish":
            state["auth"] = True
            return ok({"authenticated": True, "csrf": "tok"})
        if path == "/admin/2fa/status":
            return ok({"enabled": True, "recovery_left": 10, "passkeys": 1})
        if path == "/admin/passkeys/status":
            return ok({
                "two_step_on": True,
                "passkeys": [KEY],
                "passkey_first": state["pk_first"],
                "max": 10,
                "unavailable": None,
            })
        if path == "/admin/passkeys/mode":
            data = json.loads(body_raw or "{}")
            state["pk_first"] = bool(data.get("passkey_first"))
            return ok({"passkey_first": state["pk_first"]})
        if path == "/admin/passkeys/stepup/begin":
            return ok({"options": GET_OPTIONS, "passkey_first": state["pk_first"]})
        if path == "/admin/passkeys/stepup/finish":
            return ok({"ticket": "tkt123", "prefix": "pkf:" if state["pk_first"] else "pk:"})
        if path == "/admin/payout":
            return ok({
                "address": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsy",
                "kind": "onchain",
                "sweep_min_sats": 50000,
                "sweep_min_floor_sats": 50000,
                "sweep_min_is_custom": False,
                "ark_min_floor_sats": 1500,
                "onchain_min_floor_sats": 50000,
                "pending_address": None,
                "change_delay_hours": 72,
                "live": False,
                "applied_now": True,
            })
        if path == "/api/v1/payout":
            return ok({
                "address": None,
                "kind": None,
                "sweep_min_sats": 1500,
                "sweep_min_floor_sats": 1500,
                "ark_min_floor_sats": 1500,
                "onchain_min_floor_sats": 50000,
                "live": False,
            })
        if path == "/api/v1/admin/status":
            return ok({"checks": [], "counters": {}, "wallet": {"offchain_sats": 0, "in_transit_sats": 0}, "mode": "test"})
        if path == "/api/v1/admin/invoices/settings":
            return ok({"enabled": False})
        if path == "/api/v1/admin/pay-links":
            return ok({"enabled": False, "links": []})
        if path == "/admin/brand/status":
            return ok({"name": "Test Shop", "logo": None, "accent": None})
        if path == "/admin/alerts/status":
            return ok({"state": "off"})
        if path == "/admin/reconcile/status":
            return ok({"due": False})
        if path == "/api/v1/admin/address":
            return ok({"enabled": False, "step": "idle"})
        if path == "/admin/exit/status":
            return ok({"allowed": False, "switched_off": True, "two_step_on": True})
        if path in ("/api/v1/invoices", "/api/v1/admin/settlements", "/api/v1/audit-log"):
            return ok({"items": [], "invoices": [], "settlements": [], "entries": []})
        if path == "/api/v1/admin/version":
            return ok({"current": "0.3.7-rc2"})
        return ok({})

    p.route(ORIGIN + "/**", handler)
    return ctx, p, errs


def run_case(browser, name, state, fn):
    calls = []
    ctx, p, errs = make_ctx(browser, state, calls)
    problems = []
    try:
        p.goto(ORIGIN + "/admin", wait_until="domcontentloaded")
        p.wait_for_timeout(400)
        fn(p, calls, problems)
    except Exception as e:
        problems.append(f"exception: {e}")
    finally:
        ctx.close()
    if errs:
        problems.append(f"page/CSP errors: {errs}")
    if problems:
        print(f"FAIL {name}: " + "; ".join(problems))
        return False
    print(f"PASS {name}")
    return True


def main():
    ok = True
    with sync_playwright() as pw:
        browser = pw.chromium.launch()

        def c_login_pk_first(p, calls, pr):
            if not p.is_visible("#login-pk-first-btn"):
                pr.append("Sign in with a passkey button should be visible")
            if p.is_visible("#login-form"):
                pr.append("password form should be hidden behind fallback toggle by default")
            if not p.is_visible("#login-pw-toggle"):
                pr.append("Or sign in with password instead toggle should be visible")
            p.click("#login-pk-first-btn")
            p.wait_for_timeout(400)
            if not any(c[1] == "/admin/login/passkey/finish" for c in calls):
                pr.append("expected POST /admin/login/passkey/finish")
            if not p.is_visible("#v-home"):
                pr.append("should be signed in on Home after passkey-first login")

        ok &= run_case(
            browser,
            "login: passkey-first offers one-tap passkey sign-in and signs in",
            {"auth": False, "pk_first": True},
            c_login_pk_first,
        )

        def c_login_fallback(p, calls, pr):
            p.click("#login-pw-toggle")
            p.wait_for_timeout(150)
            if not p.is_visible("#login-form"):
                pr.append("clicking password fallback should reveal #login-form")

        ok &= run_case(
            browser,
            "login: password fallback toggle reveals password form",
            {"auth": False, "pk_first": True},
            c_login_fallback,
        )

        def c_login_off(p, calls, pr):
            if p.is_visible("#login-pk-first"):
                pr.append("passkey-first section must stay hidden when off")
            if not p.is_visible("#login-form"):
                pr.append("normal password form must be visible when passkey-first is off")

        ok &= run_case(
            browser,
            "login: unchanged when passkey-first is off",
            {"auth": False, "pk_first": False},
            c_login_off,
        )

        def c_settings_toggle_and_actions(p, calls, pr):
            p.click('button[data-v="set"]')
            p.wait_for_timeout(400)
            p.locator("#fold-2fa summary").click()
            p.wait_for_timeout(400)
            if not p.is_visible("#pk-first-box"):
                pr.append("Passkey-first card should appear under Settings -> Two-step sign-in")
            p.locator("#pk-first-box").get_by_role("button", name="Turn on passkey-first").click()
            p.wait_for_timeout(200)
            p.fill("#pk-pw", "a good long password")
            p.fill("#pk-code", "123456")
            p.locator("#pk-box").get_by_role("button", name="Turn on passkey-first").click()
            p.wait_for_timeout(400)
            mode_calls = [c for c in calls if c[1] == "/admin/passkeys/mode"]
            if len(mode_calls) != 1 or '"passkey_first":true' not in mode_calls[0][2]:
                pr.append(f"expected /admin/passkeys/mode with passkey_first=true, saw {mode_calls}")
            if "Turn off passkey-first" not in p.inner_text("#pk-first-box"):
                pr.append("button should switch to Turn off passkey-first once enabled")

            # Payout form: password & code hidden, Approve with passkey visible, submits pkf: with empty password.
            p.locator("#fold-payout > summary").click()
            p.wait_for_timeout(300)
            if p.is_visible("#po-pw"):
                pr.append("#po-pw should be hidden by default when passkey-first is on")
            if p.is_visible("#po-code"):
                pr.append("#po-code should be hidden by default when passkey-first is on")
            po_card = p.locator("#fold-payout")
            po_card.get_by_role("button", name="Approve with passkey").click()
            p.wait_for_timeout(400)
            if not p.input_value("#po-code").startswith("pkf:"):
                pr.append(f"expected pkf: ticket in #po-code, got {p.input_value('#po-code')!r}")
            p.fill("#po-addr", "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsy")
            p.click("#po-go")
            p.wait_for_timeout(400)
            po_calls = [c for c in calls if c[1] == "/admin/payout"]
            if len(po_calls) != 1:
                pr.append(f"expected 1 POST /admin/payout, saw {po_calls}")
            else:
                sent = json.loads(po_calls[0][2])
                if sent.get("admin_password") != "" or not str(sent.get("code", "")).startswith("pkf:"):
                    pr.append(f"expected empty password + pkf: code, saw {sent}")

            # Fallback toggle reveals password & code inputs.
            po_card.get_by_role("button", name="Use password & app code instead").click()
            p.wait_for_timeout(150)
            if not p.is_visible("#po-pw") or not p.is_visible("#po-code"):
                pr.append("fallback toggle must reveal #po-pw and #po-code")

            # Backup download ALWAYS keeps its password input visible (encryption key).
            p.locator("#fold-backup summary").click()
            p.wait_for_timeout(250)
            if not p.is_visible("#bk-admin"):
                pr.append("#bk-admin password box must stay visible for encrypted backups")

        ok &= run_case(
            browser,
            "settings & actions: toggle passkey-first, approve payout with pkf:, fallback works, backup keeps password",
            {"auth": True, "pk_first": False},
            c_settings_toggle_and_actions,
        )

        browser.close()
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
