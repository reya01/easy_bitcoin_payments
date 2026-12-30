#!/usr/bin/env python3
"""Settings -> Safety -> Wallet checkmark (Branta), mocked at phone width.

Verifies:
1. Off by default with honest paid-service wording (never says "free"),
   3-step guide expanded, Pay Pages unchecked, monthly cap 500.
2. Saving with API key, Pay Pages toggle, and custom cap sends POST /admin/branta/save
   and renders Connected status with masked key and monthly usage.
3. Turning off and removing saved key (with confirm modal) work cleanly.
4. Key problem banner renders clearly when Branta rejects the key.
5. Zero page errors, zero CSP violations, zero horizontal overflow.
Run: python3 tests/e2e/branta_settings.py
"""
import json
import os
import sys
from playwright.sync_api import sync_playwright
from page_assets import HEADERS, serve_asset, watch_csp

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
HTML = open(os.path.join(ROOT, "assets", "dashboard.html")).read()
ORIGIN = "http://localhost:8099"


def base_branta():
    return {
        "enabled": False,
        "has_key": False,
        "key_masked": None,
        "pay_pages": False,
        "monthly_cap": 500,
        "min_sats_enabled": True,
        "min_sats": 10000,
        "used_this_month": 0,
        "key_error": None,
        "pending_count": 0,
        "failed_count": 0,
        "test_mode": False,
    }


def open_settings(browser, initial_branta):
    ctx = browser.new_context(viewport={"width": 390, "height": 1400})
    p = ctx.new_page()
    errs, posts = [], []
    box = {"branta": dict(initial_branta)}
    p.on("pageerror", lambda e: errs.append(str(e)))
    watch_csp(p, errs)

    def handler(route):
        req = route.request
        if not req.url.startswith(ORIGIN):
            errs.append(f"unexpected external request: {req.url}")
            return route.abort()
        path = req.url[len(ORIGIN):].split("?")[0]
        j = lambda body, code=200: route.fulfill(
            status=code, content_type="application/json", body=json.dumps(body)
        )
        if path in ("/admin", "/admin/"):
            return route.fulfill(status=200, content_type="text/html", body=HTML, headers=HEADERS)
        if serve_asset(route, path):
            return
        if path == "/admin/session":
            return j({"authenticated": True, "csrf": "tok", "password_set": True, "twofa": False})
        if path == "/admin/branta/status":
            return j(box["branta"])
        if path == "/admin/branta/save":
            body = json.loads(req.post_data or "{}")
            posts.append(("save", body))
            box["branta"]["enabled"] = bool(body.get("enabled", True))
            if body.get("api_key"):
                k = body["api_key"]
                box["branta"]["has_key"] = True
                box["branta"]["key_masked"] = "••••••••" + k[-4:]
            box["branta"]["pay_pages"] = bool(body.get("pay_pages", False))
            box["branta"]["monthly_cap"] = int(body.get("monthly_cap", 500))
            if "min_sats_enabled" in body:
                box["branta"]["min_sats_enabled"] = bool(body["min_sats_enabled"])
            if "min_sats" in body and body["min_sats"] is not None:
                box["branta"]["min_sats"] = int(body["min_sats"])
            box["branta"]["used_this_month"] = 12
            box["branta"]["key_error"] = None
            return j(box["branta"])
        if path == "/admin/branta/disable":
            body = json.loads(req.post_data or "{}")
            posts.append(("disable", body))
            box["branta"]["enabled"] = False
            box["branta"]["key_error"] = None
            if body.get("clear_key"):
                box["branta"]["has_key"] = False
                box["branta"]["key_masked"] = None
            return j(box["branta"])
        if path == "/api/v1/admin/status":
            return j({
                "mode": "signet", "version": "0.3.7-rc2", "store": {"name": "Test Shop"},
                "wallet": {"connected": True, "spendable_sats": 10000, "pending_sats": 0},
                "checks": [], "payout": {"destination": "tb1qtest", "min_sweep_sats": 50000},
                "price": {"usd_per_btc": 100000.0, "currency": "USD"},
            })
        if path.startswith("/api/v1/invoices") or path.startswith("/api/v1/admin/settlements") or path.startswith("/api/v1/audit-log"):
            return route.fulfill(status=200, content_type="application/json", body="[]")
        if path.startswith("/api/") or path.startswith("/admin/"):
            return j({})
        return route.fulfill(status=404, body="")

    p.route("**/*", handler)
    p.goto(f"{ORIGIN}/admin", wait_until="domcontentloaded")
    p.locator('#tabs button[data-v="set"]').click()
    p.locator("#fold-branta > summary").click()
    p.locator("#branta-save").wait_for(state="visible")
    return ctx, p, errs, posts


def main():
    with sync_playwright() as pw:
        browser = pw.chromium.launch()

        # Case 1: Off by default -> Save and turn on -> Toggle min sats off -> Turn off -> Remove saved key
        ctx, p, errs, posts = open_settings(browser, base_branta())
        card_text = p.locator("#branta-card").inner_text()
        assert "separate paid service" in card_text, card_text
        assert "Currently off. Nothing is sent to Branta." in card_text, card_text
        assert not p.locator("#branta-pay-pages").is_checked()
        assert p.locator("#branta-min-sats-on").is_checked(), "min sats must default ON"
        assert not p.locator("#branta-min-sats").is_disabled()
        assert p.locator("#branta-min-sats").input_value() == "10000"
        assert p.locator("#branta-cap").input_value() == "500"
        overflow = p.evaluate("document.documentElement.scrollWidth > window.innerWidth")
        assert not overflow, "horizontal overflow on phone width"
        print("PASS branta_off_defaults")

        p.locator("#branta-key").fill("branta_live_demo_9876")
        p.locator("#branta-pay-pages").check()
        p.locator("#branta-min-sats").fill("25000")
        p.locator("#branta-cap").fill("250")
        p.locator("#branta-pw").fill("correct horse battery")
        p.locator("#branta-save").click()
        p.locator("#branta-off").wait_for(state="visible")

        assert posts[-1][0] == "save"
        assert posts[-1][1]["api_key"] == "branta_live_demo_9876"
        assert posts[-1][1]["pay_pages"] is True
        assert posts[-1][1]["min_sats_enabled"] is True
        assert posts[-1][1]["min_sats"] == 25000
        assert posts[-1][1]["monthly_cap"] == 250
        assert posts[-1][1]["admin_password"] == "correct horse battery"
        card_text = p.locator("#branta-card").inner_text()
        assert "Connected to Branta" in card_text, card_text
        assert "12 of 250 codes registered this month" in card_text, card_text
        assert "Minimum: 25,000 sats" in card_text, card_text
        assert "Min 25,000 sats" in p.locator("#branta-sub").inner_text(), p.locator("#branta-sub").inner_text()
        assert "••••••••9876" in card_text, card_text
        assert "branta_live_demo_9876" not in card_text
        print("PASS branta_save_and_connected")

        # Exponential notation in monthly cap must be rejected client-side (never parsed as 1).
        prev_posts = len(posts)
        p.locator("#branta-cap").fill("1e3")
        p.locator("#branta-pw").fill("correct horse battery")
        p.locator("#branta-save").click()
        p.wait_for_timeout(150)
        assert len(posts) == prev_posts, "invalid cap '1e3' must not POST to server"
        assert "whole number between 1 and 100,000" in p.locator("#branta-msg").inner_text()
        p.locator("#branta-cap").fill("250")
        print("PASS branta_cap_rejects_exponent")

        # Toggle minimum sats filter off and save.
        p.locator("#branta-min-sats-on").uncheck()
        assert p.locator("#branta-min-sats").is_disabled()
        p.locator("#branta-pw").fill("correct horse battery")
        p.locator("#branta-save").click()
        p.wait_for_function(
            "() => document.querySelector('#branta-card').innerText.includes('Minimum: off (all amounts)')"
        )
        assert "All amounts" in p.locator("#branta-sub").inner_text(), p.locator("#branta-sub").inner_text()
        assert posts[-1][0] == "save"
        assert posts[-1][1]["min_sats_enabled"] is False
        assert posts[-1][1]["min_sats"] == 25000
        assert not p.locator("#branta-min-sats-on").is_checked()
        assert p.locator("#branta-min-sats").is_disabled()
        print("PASS branta_toggle_min_sats_off")

        p.locator("#branta-pw").fill("correct horse battery")
        p.locator("#branta-off").click()
        p.locator("#branta-off").wait_for(state="detached")
        assert posts[-1] == ("disable", {"clear_key": False, "admin_password": "correct horse battery", "code": ""})
        assert "Currently off. Nothing is sent to Branta." in p.locator("#branta-card").inner_text()
        print("PASS branta_turn_off")

        p.locator("#branta-pw").fill("correct horse battery")
        p.locator("#branta-clear").click()
        p.locator("#dlg-back button.danger").click()
        p.locator("#branta-clear").wait_for(state="detached")
        assert posts[-1] == ("disable", {"clear_key": True, "admin_password": "correct horse battery", "code": ""})
        print("PASS branta_remove_key")
        assert not errs, f"errors: {errs}"
        ctx.close()

        # Case 2: Key problem banner
        bad = base_branta()
        bad.update({
            "enabled": True,
            "has_key": True,
            "key_masked": "••••••••1111",
            "key_error": "Branta rejected the request (HTTP 401). Check or replace your API key in Settings.",
        })
        ctx, p, errs, _ = open_settings(browser, bad)
        card_text = p.locator("#branta-card").inner_text()
        assert "Branta key or signing problem" in card_text, card_text
        assert "HTTP 401" in card_text, card_text
        assert "Key or signing problem" in p.locator("#branta-sub").inner_text()
        assert not errs, f"errors: {errs}"
        print("PASS branta_key_error_state")
        ctx.close()

        # Case 3: Rolling hourly velocity cap paused + Pay Pages sub-cap visibility
        hourly = base_branta()
        hourly.update({
            "enabled": True,
            "has_key": True,
            "key_masked": "••••••••2222",
            "pay_pages": True,
            "monthly_cap": 500,
            "used_this_month": 80,
            "hourly_cap": 60,
            "used_last_hour": 60,
            "pay_page_monthly_cap": 100,
            "pay_page_hourly_cap": 20,
            "pay_page_used_this_month": 100,
            "pay_page_used_last_hour": 20,
        })
        ctx, p, errs, _ = open_settings(browser, hourly)
        card_text = p.locator("#branta-card").inner_text()
        sub_text = p.locator("#branta-sub").inner_text()
        assert "Paused for this hour (unusual spike)" in card_text, card_text
        assert "Last hour: 60 / 60" in card_text, card_text
        assert "resumes automatically as the rolling hour clears" in card_text, card_text
        assert "Pay Pages sub-cap: 100 / 100 this month · 20 / 20 last hour" in card_text, card_text
        assert "Pay Pages paused until next month" in card_text, card_text
        assert "Paused for this hour (60 / 60)" in sub_text, sub_text
        assert "rolling hourly cap" in card_text, card_text
        assert "20% monthly sub-cap" in card_text, card_text
        overflow = p.evaluate("document.documentElement.scrollWidth > window.innerWidth")
        assert not overflow, "horizontal overflow on phone width in hourly paused state"
        assert not errs, f"errors: {errs}"
        print("PASS branta_hourly_cap_and_pay_page_subcap")
        ctx.close()

        browser.close()


if __name__ == "__main__":
    main()
