#!/usr/bin/env python3
"""Settings -> Where your money goes -> Advanced CSV on-chain address list, mocked at phone width.

Verifies:
1. Hidden when Ark is selected and no pool exists (beginners don't see it).
2. Gracefully emerges (still folded) when On-chain Bitcoin is clicked.
3. Uploading a CSV file sends POST /admin/payout/pool/upload and shows active count + next address.
4. Low (<= 5 left), exhausted (0 left fallback), and pending + cancel states render cleanly.
5. Remove address list asks confirmation before calling POST /admin/payout/pool/clear.
6. Zero page errors, zero CSP violations, zero horizontal overflow.
Run: python3 tests/e2e/payout_pool.py
"""
import json
import os
from playwright.sync_api import sync_playwright
from page_assets import HEADERS, serve_asset, watch_csp

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
HTML = open(os.path.join(ROOT, "assets", "dashboard.html")).read()
ORIGIN = "http://localhost:8099"

TB1_A = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"
TB1_B = "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7"


def base_payout(kind="ark", pool=None):
    return {
        "address": "tark1qqqqqqqqqqqqqqqqqqqqqqqq" if kind == "ark" else TB1_A,
        "kind": kind,
        "sweep_min_sats": 1500 if kind == "ark" else 50000,
        "sweep_min_floor_sats": 1500 if kind == "ark" else 50000,
        "sweep_min_is_custom": False,
        "ark_min_floor_sats": 1500,
        "onchain_min_floor_sats": 50000,
        "exit_opted_in": False,
        "exit_min_sats": 50000,
        "small_coin_sats": 1300,
        "onchain_max_fee_sat_vb": 20,
        "pending_address": None,
        "pending_effective_at": None,
        "set_by_server_config": False,
        "change_delay_hours": 24,
        "live": False,
        "pool": pool or {
            "active_total": 0,
            "active_remaining": 0,
            "active_used": 0,
            "next_address": None,
            "low": False,
            "exhausted": False,
            "pending_count": 0,
            "pending_effective_at": None,
            "low_threshold": 5,
        },
    }


def open_payout(browser, initial_payout):
    ctx = browser.new_context(viewport={"width": 390, "height": 1400})
    p = ctx.new_page()
    errs, posts = [], []
    box = {"payout": json.loads(json.dumps(initial_payout))}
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
        if path == "/api/v1/payout":
            return j(box["payout"])
        if path == "/admin/payout/pool/upload":
            body = json.loads(req.post_data or "{}")
            posts.append(("upload", body))
            box["payout"]["pool"].update({
                "active_total": 10,
                "active_remaining": 10,
                "active_used": 0,
                "next_address": TB1_A,
                "low": False,
                "exhausted": False,
                "pending_count": 0,
            })
            resp = dict(box["payout"])
            resp.update({"uploaded": 10, "duplicates_skipped": 1, "applied_now": True})
            return j(resp)
        if path == "/admin/payout/pool/cancel":
            posts.append(("cancel", {}))
            box["payout"]["pool"]["pending_count"] = 0
            box["payout"]["pool"]["pending_effective_at"] = None
            return j(box["payout"])
        if path == "/admin/payout/pool/clear":
            body = json.loads(req.post_data or "{}")
            posts.append(("clear", body))
            box["payout"]["pool"].update({
                "active_total": 0,
                "active_remaining": 0,
                "active_used": 0,
                "next_address": None,
                "low": False,
                "exhausted": False,
                "pending_count": 0,
            })
            return j(box["payout"])
        if path == "/api/v1/admin/status":
            return j({
                "mode": "signet", "version": "0.3.7-rc2", "store": {"name": "Test Shop"},
                "wallet": {"connected": True, "spendable_sats": 10000, "pending_sats": 0},
                "checks": [], "payout": {"destination": box["payout"]["address"], "min_sweep_sats": 50000},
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
    p.locator("#fold-payout > summary").click()
    p.locator("#po-kind-ark").wait_for(state="visible")
    return ctx, p, errs, posts


def main():
    with sync_playwright() as pw:
        browser = pw.chromium.launch()

        # Case 1: Hidden on Ark, emerges folded on On-chain, upload CSV, then clear
        ctx, p, errs, posts = open_payout(browser, base_payout("ark"))
        assert p.locator("#po-pool-fold").is_hidden(), "CSV pool should be hidden for Ark beginners"
        print("PASS pool_hidden_on_ark")

        p.locator("#po-kind-onchain").click()
        p.locator("#po-pool-fold").wait_for(state="visible")
        assert not p.evaluate("document.getElementById('po-pool-fold').open"), "CSV pool should start folded"
        print("PASS pool_emerges_folded_on_onchain")

        p.locator("#po-pool-fold > summary").click()
        p.locator("#po-pool-file").set_input_files({
            "name": "addresses.csv",
            "mimeType": "text/csv",
            "buffer": f"{TB1_A},{TB1_B}\n".encode("utf-8"),
        })
        p.locator("#po-pool-file-info").wait_for(state="visible")
        assert "addresses.csv" in p.locator("#po-pool-file-info").inner_text()
        p.locator("#po-pool-pw").fill("my-super-long-admin-pass")
        p.locator("#po-pool-go").click()
        p.locator("#po-pool-clear").wait_for(state="visible")

        assert posts[-1][0] == "upload"
        assert TB1_A in posts[-1][1]["csv"] and TB1_B in posts[-1][1]["csv"]
        assert "10 of 10 unused" in p.locator("#po-pool-banner").inner_text()
        overflow = p.evaluate("document.documentElement.scrollWidth > window.innerWidth")
        assert not overflow, "horizontal overflow on phone width"
        print("PASS pool_upload_and_active_banner")

        p.locator("#po-pool-pw").fill("my-super-long-admin-pass")
        p.locator("#po-pool-clear").click()
        p.locator("#dlg-back button.danger").click()
        p.locator("#po-pool-clear").wait_for(state="hidden")
        assert posts[-1][0] == "clear"
        assert not errs, f"errors: {errs}"
        print("PASS pool_clear_confirmed")
        ctx.close()

        # Case 2: Low + Pending + Cancel
        low_pool = {
            "active_total": 20, "active_remaining": 3, "active_used": 17,
            "next_address": TB1_B, "low": True, "exhausted": False,
            "pending_count": 50, "pending_effective_at": 1900000000, "low_threshold": 5,
        }
        ctx, p, errs, posts = open_payout(browser, base_payout("onchain", low_pool))
        banner = p.locator("#po-pool-banner").inner_text()
        assert "running low: 3 of 20 left" in banner, banner
        assert "50 fresh addresses" in banner, banner
        p.locator("#po-pool-cancel").click()
        p.locator("#po-pool-cancel").wait_for(state="detached")
        assert posts[-1][0] == "cancel"
        assert not errs, f"errors: {errs}"
        print("PASS pool_low_and_pending_cancel")
        ctx.close()

        # Case 3: Exhausted fallback banner
        ex_pool = {
            "active_total": 10, "active_remaining": 0, "active_used": 10,
            "next_address": None, "low": False, "exhausted": True,
            "pending_count": 0, "pending_effective_at": None, "low_threshold": 5,
        }
        ctx, p, errs, _ = open_payout(browser, base_payout("onchain", ex_pool))
        banner = p.locator("#po-pool-banner").inner_text()
        assert "used up (0 of 10 left)" in banner and "fallback address" in banner, banner
        assert not errs, f"errors: {errs}"
        print("PASS pool_exhausted_fallback_banner")
        ctx.close()

        browser.close()


if __name__ == "__main__":
    main()
