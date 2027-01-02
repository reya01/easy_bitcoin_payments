#!/usr/bin/env python3
"""Upgrade + backup/restore test with two REAL binaries.

OLD = an earlier build (the "previous release"), NEW = this build. Data is
created on OLD (a paid invoice, a pending one), the server is stopped, NEW is
started on the same data folder, and everything must still be there and
working. Then an encrypted backup is downloaded from NEW, opened and restored
into an empty folder with the `ebp backup` command, and NEW is started on the
restored copy.

Usage: run_upgrade.py <old-ebp> <new-ebp>
"""
import glob
import hashlib
import hmac
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
OLD, NEW = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
FAKE_PORT, PORT, PORT2 = 18791, 18080, 18081
TOKEN, ADMIN_PW = "up-token", "correct horse battery"
tmp = tempfile.mkdtemp(prefix="ebp-upgrade-")
procs, results = [], []


def http(method, url, body=None, headers=None):
    data = json.dumps(body).encode() if body is not None else None
    h = {"content-type": "application/json", **(headers or {})}
    req = urllib.request.Request(url, data=data, method=method, headers=h)
    try:
        with urllib.request.urlopen(req, timeout=15) as r:
            return r.status, dict(r.headers), r.read()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read()


def jhttp(*a, **k):
    code, hdr, raw = http(*a, **k)
    try:
        return code, hdr, json.loads(raw)
    except Exception:
        return code, hdr, raw.decode(errors="replace")


def wait_for(fn, what, timeout=40, every=0.5):
    end, last = time.time() + timeout, None
    while time.time() < end:
        try:
            last = fn()
            if last:
                return last
        except Exception as e:  # noqa: BLE001
            last = e
        time.sleep(every)
    raise AssertionError(f"timed out waiting for: {what} (last: {last})")


def step(name):
    def deco(fn):
        t0 = time.time()
        try:
            fn()
            results.append((name, True))
            print(f"PASS  {name}  ({time.time() - t0:.1f}s)", flush=True)
        except Exception as e:  # noqa: BLE001
            results.append((name, False))
            print(f"FAIL  {name}: {repr(e)[:900]}", flush=True)
        return fn

    return deco


def env_for(data, port, extra_env=None):
    env = {
        "PATH": os.environ["PATH"],
        "EBP_BIND_ADDR": f"127.0.0.1:{port}",
        "EBP_PUBLIC_BASE_URL": f"http://localhost:{port}",
        "EBP_DATABASE_PATH": os.path.join(data, "ebp.sqlite3"),
        "EBP_BARKD_URL": f"http://127.0.0.1:{FAKE_PORT}/api/v1",
        "EBP_BARKD_TOKEN": TOKEN,
        "EBP_WATCHER_INTERVAL_SECS": "1",
        "EBP_SETTLEMENT_INTERVAL_SECS": "3600",
        "EBP_WEBHOOK_ALLOW_PRIVATE": "1",
        "EBP_UPDATE_CHECK": "false",
    }
    if extra_env:
        env.update(extra_env)
    return env


def serve(binary, data, port, name, extra_env=None):
    f = open(os.path.join(tmp, f"{name}.log"), "w")
    p = subprocess.Popen(
        [binary, "serve"],
        stdout=f,
        stderr=subprocess.STDOUT,
        env=env_for(data, port, extra_env=extra_env),
        cwd=tmp,
    )
    procs.append(p)
    wait_for(lambda: http("GET", f"http://127.0.0.1:{port}/api/v1/health")[0] in (200, 503), f"{name} to answer")
    return p


def stop(p):
    p.terminate()
    try:
        p.wait(timeout=15)
    except subprocess.TimeoutExpired:
        p.kill()


def main():
    data = os.path.join(tmp, "data")
    os.makedirs(data)
    ff = open(os.path.join(tmp, "fake.log"), "w")
    procs.append(subprocess.Popen([sys.executable, os.path.join(ROOT, "tests", "e2e", "fake_barkd.py"), str(FAKE_PORT), TOKEN],
                                  stdout=ff, stderr=subprocess.STDOUT, cwd=tmp))
    wait_for(lambda: http("GET", f"http://127.0.0.1:{FAKE_PORT}/ping")[0] == 200, "fake barkd")
    http("POST", f"http://127.0.0.1:{FAKE_PORT}/api/v1/wallet/create", {"network": "signet"})

    def fake(**kw):
        return jhttp("POST", f"http://127.0.0.1:{FAKE_PORT}/__ctl", kw)[2]

    base = f"http://127.0.0.1:{PORT}"
    state = {}

    # ----------------------------------------------------------------- OLD
    # First start only creates the database; setup is marked complete (the
    # wizard has its own browser test) and the old build is restarted, because
    # older builds choose their wallet connection at startup.
    first = serve(OLD, data, PORT, "old-first")
    import sqlite3
    db = sqlite3.connect(os.path.join(data, "ebp.sqlite3"))
    db.execute("INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES ('setup_complete','true',strftime('%s','now'))")
    db.commit()
    state["old_version"] = db.execute("PRAGMA user_version").fetchone()[0]
    db.close()
    stop(first)
    old = serve(OLD, data, PORT, "old")
    out = subprocess.run([OLD, "store", "create", "--name", "Upgrade Shop"], capture_output=True, text=True,
                         env=env_for(data, PORT), cwd=tmp)
    assert out.returncode == 0, out.stderr
    key = re.search(r"(ebp_[A-Za-z0-9_\-]+)", out.stdout).group(1)
    auth = {"authorization": f"Bearer {key}"}

    def inv(i):
        return jhttp("GET", f"{base}/api/v1/invoices/{i}", headers=auth)[2]

    @step("OLD build: create two invoices; one is then marked paid in its database")
    def _():
        # Older builds read payments from the wallet with a different history
        # rule than this fake wallet serves, so "paid" is recorded directly in
        # the old database. What is under test is that the data survives the
        # upgrade, not the old build's watcher.
        c, _, a = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-a", "sats": 2000}, auth)
        assert c in (200, 201), (c, a)
        c, _, b = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-b", "sats": 3000}, auth)
        assert c in (200, 201), (c, b)
        state.update(a=a["id"], b=b["id"], b_addr=b["ark_address"])

    # A build with the Invoices tab (0.3.3-rc2 and later): an invoice made on it
    # with a Lightning invoice, and a payment that arrived after it closed.
    cols = [r[1] for r in sqlite3.connect(os.path.join(data, "ebp.sqlite3")).execute("PRAGMA table_info(invoices)")]
    state["manual"] = "source" in cols and "invoice_number" in cols
    if state["manual"]:
        @step("OLD build: an invoice from the Invoices tab, its Lightning invoice and a late payment")
        def _():
            c, _, m = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-m", "sats": 2500}, auth)
            assert c in (200, 201), (c, m)
            state.update(m=m["id"])

        @step("OLD build: real watcher credits multi-VTXO underpaid, multi-dest, Lightning MPP and unmatched receives")
        def _():
            # Exercise OLD's real watcher on the gnarliest barkd history shapes so
            # any future dedupe-key drift between releases fails the upgrade job.
            c, _, r_part = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-replay-part", "sats": 10000}, auth)
            assert c in (200, 201), (c, r_part)
            c, _, r_d1 = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-replay-d1", "sats": 2100}, auth)
            assert c in (200, 201), (c, r_d1)
            c, _, r_d2 = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-replay-d2", "sats": 1700}, auth)
            assert c in (200, 201), (c, r_d2)
            c, _, r_ln = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-replay-ln", "sats": 4321}, auth)
            assert c in (200, 201), (c, r_ln)
            bolt11 = r_ln.get("lightning_invoice")
            assert bolt11, ("expected lightning_invoice from OLD build", r_ln)

            # 1) Unsorted multi-VTXO partial payment (leaves invoice underpaid so a
            #    re-credit after upgrade would visibly bump paid_sats 4000 -> 8000).
            fake(
                action="pay_ark_multi",
                destinations=[{"address": r_part["ark_address"], "sats": 4000}],
                vtxos=["zz990001:1", "aa110001:0"],
            )
            # 2) Unsorted multi-destination + multi-VTXO receive (reverse address order).
            pair = sorted(
                [(r_d1["ark_address"], 2100), (r_d2["ark_address"], 1700)],
                key=lambda x: x[0],
                reverse=True,
            )
            fake(
                action="pay_ark_multi",
                destinations=[{"address": addr, "sats": amt} for addr, amt in pair],
                vtxos=["ff880002:1", "bb220002:0"],
            )
            # 3) Lightning MPP receive with unsorted htlc_vtxos.
            fake(
                action="pay_lightning",
                bolt11=bolt11,
                sats=4321,
                htlc_vtxos=["zz770003:1", "aa330003:0"],
            )
            # 4) Stranger/unmatched Ark receive with unsorted output_vtxos.
            fake(
                action="pay_ark_multi",
                destinations=[{"address": "tark1qupgradestranger000000000000000000000000000000", "sats": 999}],
                vtxos=["ee660004:1", "cc440004:0"],
            )

            wait_for(
                lambda: inv(r_part["id"])["status"] == "underpaid" and inv(r_part["id"])["paid_sats"] == 4000,
                "OLD watcher credits multi-VTXO underpaid invoice",
            )
            wait_for(
                lambda: inv(r_d1["id"])["status"] == "paid" and inv(r_d2["id"])["status"] == "paid",
                "OLD watcher credits multi-destination Ark invoices",
            )
            wait_for(
                lambda: inv(r_ln["id"])["status"] == "paid",
                "OLD watcher credits Lightning MPP invoice",
            )

            def stranger_parked():
                c_db = sqlite3.connect(os.path.join(data, "ebp.sqlite3"))
                n = c_db.execute(
                    "SELECT COUNT(*) FROM unmatched_payments WHERE amount_sats = 999"
                ).fetchone()[0]
                c_db.close()
                return n >= 1

            wait_for(stranger_parked, "OLD watcher parks unmatched multi-VTXO receive")
            state.update(
                replay_part=r_part["id"],
                replay_d1=r_d1["id"],
                replay_d2=r_d2["id"],
                replay_ln=r_ln["id"],
            )

    stop(old)
    dbc = sqlite3.connect(os.path.join(data, "ebp.sqlite3"))
    dbc.execute("UPDATE invoices SET status='paid', paid_sats=2000, paid_at=strftime('%s','now') WHERE id=?", (state["a"],))
    if state["manual"]:
        dbc.execute("UPDATE invoices SET source='manual', order_id=NULL, invoice_number='7', customer_name='Pat', "
                    "note='Upgrade test', status='expired' WHERE id=?", (state["m"],))
        dbc.execute("INSERT OR REPLACE INTO ln_invoices (invoice_id, bolt11, identifier, created_at) "
                    "VALUES (?, 'lntbs25u1upgradetest', NULL, strftime('%s','now'))", (state["m"],))
        # A build that already keeps every Lightning invoice (migration 0017 and
        # later) writes it to the history table too; do what that build would.
        if dbc.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='ln_invoice_history'").fetchone():
            dbc.execute("INSERT OR IGNORE INTO ln_invoice_history (bolt11, invoice_id, created_at) "
                        "VALUES ('lntbs25u1upgradetest', ?, strftime('%s','now'))", (state["m"],))
        dbc.execute("INSERT INTO unmatched_payments (id, address, invoice_id, rail, amount_sats, vtxo_id, reason, detected_at, created_at) "
                    "VALUES ('unm_up', 'x', ?, 'ark', 2500, 'up_late', 'paid_after_expiry', strftime('%s','now'), strftime('%s','now'))",
                    (state["m"],))
        # Record pre-upgrade payment/unmatched counts and clear watcher.history_cursor
        # so NEW is forced to re-scan the entire wallet history on startup.
        state["pre_payments"] = dbc.execute("SELECT COUNT(*) FROM payments").fetchone()[0]
        state["pre_unmatched"] = dbc.execute("SELECT COUNT(*) FROM unmatched_payments").fetchone()[0]
        assert state["pre_payments"] == 4, ("expected 4 payments credited by OLD watcher", state["pre_payments"])
        assert state["pre_unmatched"] == 2, ("expected 2 unmatched rows before upgrade", state["pre_unmatched"])
        dbc.execute("DELETE FROM settings WHERE key = 'watcher.history_cursor'")
    state["count"] = dbc.execute("SELECT COUNT(*) FROM invoices").fetchone()[0]
    dbc.commit()
    dbc.close()

    # ----------------------------------------------------------------- NEW
    new = serve(NEW, data, PORT, "new")

    @step("NEW build starts on the old data and migrates it")
    def _():
        db = sqlite3.connect(os.path.join(data, "ebp.sqlite3"))
        v = db.execute("PRAGMA user_version").fetchone()[0]
        db.close()
        latest = len(glob.glob(os.path.join(ROOT, "migrations", "*.sql")))
        assert v == latest and v >= state["old_version"], (state["old_version"], v, latest)
        # The last release may already have this build's schema (no migration
        # in between): then there is nothing to migrate, and that is fine.
        note = "" if v > state["old_version"] else " (no database change since the old build)"
        print(f"      schema version {state['old_version']} -> {v}{note}")

    @step("a copy of the database was kept before the upgrade")
    def _():
        files = glob.glob(os.path.join(data, "backups", "ebp-*-before-v*.sqlite3"))
        if not files and state["old_version"] == len(glob.glob(os.path.join(ROOT, "migrations", "*.sql"))):
            print("      no migration ran, so no copy was needed")
            return
        assert files, "no pre-upgrade copy in backups/"
        c = sqlite3.connect(files[0])
        n = c.execute("SELECT COUNT(*) FROM invoices").fetchone()[0]
        c.close()
        assert n == state["count"], (n, state["count"])

    @step("old invoices, the API key and idempotency survived the upgrade")
    def _():
        a, b = inv(state["a"]), inv(state["b"])
        assert a["status"] == "paid" and a["paid_sats"] == 2000, a
        assert b["status"] == "pending" and b["ark_address"] == state["b_addr"], b
        c, _, again = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-b", "sats": 3000}, auth)
        assert again["id"] == state["b"], "same order reference must return the same open invoice"

    @step("a payment for the pending old invoice is credited by the new build")
    def _():
        fake(action="pay_ark", address=state["b_addr"], sats=3000)
        wait_for(lambda: inv(state["b"])["status"] == "paid", "invoice B paid after the upgrade")

    @step("a brand-new invoice works end to end on the new build")
    def _():
        c, _, n = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-c", "sats": 1500}, auth)
        fake(action="pay_ark", address=n["ark_address"], sats=1500)
        wait_for(lambda: inv(n["id"])["status"] == "paid", "invoice C paid")

    if state["manual"]:
        @step("NEW watcher re-scanning OLD history (and reordered arrays) neither double-credits nor parks duplicates")
        def _():
            # Reverse every history array in fake_barkd and trigger one more fresh
            # invoice payment so we know NEW polled the full reordered history.
            fake(action="reorder_history_arrays")
            c, _, d = jhttp("POST", f"{base}/api/v1/invoices", {"order_id": "up-d", "sats": 1234}, auth)
            assert c in (200, 201), (c, d)
            fake(action="pay_ark", address=d["ark_address"], sats=1234)
            wait_for(lambda: inv(d["id"])["status"] == "paid", "invoice D paid after reordered history scan")

            r_part = inv(state["replay_part"])
            assert r_part["status"] == "underpaid" and r_part["paid_sats"] == 4000, (
                "pre-upgrade underpaid invoice was re-credited after upgrade",
                r_part,
            )
            assert inv(state["replay_d1"])["status"] == "paid" and inv(state["replay_d1"])["paid_sats"] == 2100
            assert inv(state["replay_d2"])["status"] == "paid" and inv(state["replay_d2"])["paid_sats"] == 1700
            assert inv(state["replay_ln"])["status"] == "paid" and inv(state["replay_ln"])["paid_sats"] == 4321

            c_db = sqlite3.connect(os.path.join(data, "ebp.sqlite3"))
            post_payments = c_db.execute("SELECT COUNT(*) FROM payments").fetchone()[0]
            post_unmatched = c_db.execute("SELECT COUNT(*) FROM unmatched_payments").fetchone()[0]
            c_db.close()
            # Exactly 3 new payments arrived after upgrade (up-b, up-c, up-d).
            assert post_payments == state["pre_payments"] + 3, (
                "unexpected payment count after upgrade replay",
                state["pre_payments"],
                post_payments,
            )
            assert post_unmatched == state["pre_unmatched"], (
                "upgrade replay parked false unmatched payment(s)",
                state["pre_unmatched"],
                post_unmatched,
            )
            _, _, violations = jhttp("GET", f"http://127.0.0.1:{FAKE_PORT}/__ctl/violations")
            assert violations == [], ("fake_barkd OpenAPI violations", violations)

    @step("a paid invoice gets a buyer receipt link that serves printable HTML")
    def _():
        c, _, st = jhttp("GET", f"{base}/i/{state['a']}/status")
        assert c == 200 and st["status"] == "paid", (c, st)
        rcpt = st.get("receipt_url")
        assert isinstance(rcpt, str) and rcpt.startswith("/r/rcpt_"), st
        c2, hdr2, body2 = http("GET", f"{base}{rcpt}")
        assert c2 == 200 and b"Payment receipt" in body2 and b"2,000 sats" in body2, (c2, body2[:300])
        state["receipt_url"] = rcpt

    # ------------------------------------------------------ backup / restore
    p = subprocess.run([NEW, "admin", "set-password"], input=ADMIN_PW + "\n", capture_output=True, text=True,
                       env=env_for(data, PORT), cwd=tmp)
    assert p.returncode == 0, p.stderr

    received_hooks = []

    class HookHandler(BaseHTTPRequestHandler):
        def do_POST(self):
            n = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(n)
            received_hooks.append({
                "sig": self.headers.get("X-EBP-Signature", ""),
                "event": self.headers.get("X-EBP-Event", ""),
                "body": raw,
            })
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.end_headers()
            self.wfile.write(b"OK")

        def log_message(self, *a):
            pass

    hook_srv = ThreadingHTTPServer(("127.0.0.1", 0), HookHandler)
    hook_port = hook_srv.server_address[1]
    threading.Thread(target=hook_srv.serve_forever, daemon=True).start()

    @step("a custom webhook endpoint can be created on the new build and survives backup/restore")
    def _():
        c, hdr, body = jhttp("POST", f"{base}/admin/login", {"password": ADMIN_PW})
        assert c == 200, (c, body)
        cookie = {k.lower(): v for k, v in hdr.items()}.get("set-cookie", "").split(";")[0]
        h = {"cookie": cookie, "x-ebp-csrf": body["csrf"]}
        c2, _, res = jhttp("POST", f"{base}/api/v1/admin/webhook-endpoints", {
            "label": "Upgrade Hook",
            "url": f"http://127.0.0.1:{hook_port}/hook",
            "events": ["pay_link.paid", "pay_link.overpaid"],
            "admin_password": ADMIN_PW,
        }, headers=h)
        assert c2 == 201 and res["webhook_secret"].startswith("whsec_"), (c2, res)
        state["custom_wh_id"] = res["endpoint"]["id"]
        state["custom_wh_secret"] = res["webhook_secret"]
        c_on, _, _ = jhttp("POST", f"{base}/api/v1/admin/pay-links/enabled", {"enabled": True}, headers=h)
        assert c_on == 200, c_on
        drop_open = int(time.time()) + 7200
        c3, _, pl = jhttp("POST", f"{base}/api/v1/admin/pay-links", {
            "kind": "store",
            "title": "Upgrade Poster",
            "slug": "upgrade-poster",
            "currency": "USD",
            "fixed_amount": "25.00",
            "shipping_amount": "5.00",
            "shipping_note": "Continental 48 US states only — email for elsewhere.",
            "allow_custom": False,
            "allow_quantity": True,
            "require_contact": True,
            "opens_at": drop_open,
            "allow_waitlist": True,
            "custom_questions": [
                {"label": "Size", "kind": "select", "required": True, "options": ["S", "M", "L"]},
                {"label": "Dedication", "kind": "text", "required": False, "options": []},
            ],
        }, headers=h)
        assert (
            c3 == 201
            and pl.get("shipping_amount") == "5.00"
            and pl.get("shipping_note") == "Continental 48 US states only — email for elsewhere."
            and pl.get("opens_at") == drop_open
            and pl.get("allow_waitlist") is True
            and len(pl.get("custom_questions") or []) == 2
        ), (c3, pl)
        state["ship_pl_id"] = pl["id"]
        state["drop_open"] = drop_open
        # Upload 2 valid PNGs (cover + gallery slot 1) and join the encrypted waitlist.
        png1 = bytes([
            0x89, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, 73, 68, 65, 84, 0x78, 0x9C, 0x63,
            0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0, 0, 0, 0, 73, 69,
            78, 68, 0xAE, 0x42, 0x60, 0x82,
        ])
        import zlib
        idat2 = b"\x78\x9c\x63\x60\x00\x00\x00\x02\x00\x01"
        png2 = png1[:33] + len(idat2).to_bytes(4, "big") + b"IDAT" + idat2 + (zlib.crc32(b"IDAT" + idat2) & 0xFFFFFFFF).to_bytes(4, "big") + png1[-12:]
        req1 = urllib.request.Request(
            f"{base}/api/v1/admin/pay-links/{pl['id']}/image",
            data=png1,
            method="POST",
            headers={"content-type": "application/octet-stream", **h},
        )
        with urllib.request.urlopen(req1, timeout=15) as r1:
            assert r1.status == 200
        req2 = urllib.request.Request(
            f"{base}/api/v1/admin/pay-links/{pl['id']}/image?mode=append",
            data=png2,
            method="POST",
            headers={"content-type": "application/octet-stream", **h},
        )
        with urllib.request.urlopen(req2, timeout=15) as r2:
            pl_imgs = json.loads(r2.read())
            assert r2.status == 200 and len(pl_imgs.get("image_versions") or []) == 2, pl_imgs
        wl_req = urllib.request.Request(
            f"{base}/pay/upgrade-poster/waitlist",
            data=b"contact_email=waitlist%40example.com",
            method="POST",
            headers={
                "content-type": "application/x-www-form-urlencoded",
                "sec-fetch-site": "same-origin",
                "host": f"localhost:{PORT}",
            },
        )
        with urllib.request.urlopen(wl_req, timeout=15) as wlr:
            wl_body = wlr.read()
            assert wlr.status == 200 and b"waitlist" in wl_body.lower(), (wlr.status, wl_body[:200])

    if state["manual"]:
        @step("the invoice from the Invoices tab survived, with its late payment shown on it and under Alerts")
        def _():
            c, hdr, body = jhttp("POST", f"{base}/admin/login", {"password": ADMIN_PW})
            assert c == 200, (c, body)
            cookie = {k.lower(): v for k, v in hdr.items()}.get("set-cookie", "").split(";")[0]
            h = {"cookie": cookie}
            c, _, lst = jhttp("GET", f"{base}/api/v1/admin/invoices", headers=h)
            assert c == 200, (c, lst)
            m = [x for x in lst if x["id"] == state["m"]]
            assert m, lst
            m = m[0]
            assert m["invoice_number"] == "7" and m["customer_name"] == "Pat" and m["status"] == "expired", m
            assert m["lightning_invoice"] == "lntbs25u1upgradetest", m
            assert m.get("late_sats") == 2500 and any(not p["counted"] for p in m.get("payments", [])), m
            c, _, alerts = jhttp("GET", f"{base}/api/v1/unmatched-payments", headers=h)
            row = [a for a in alerts if a["id"] == "unm_up"]
            assert row and row[0].get("invoice_number") == "7" and row[0].get("source") == "manual", alerts
            c, _, csv = http("GET", f"{base}/api/v1/admin/invoices.csv", headers=h)
            assert c == 200 and b"Upgrade test" in csv, (c, csv[:300])
            db = sqlite3.connect(os.path.join(data, "ebp.sqlite3"))
            have = db.execute("SELECT COUNT(*) FROM ln_invoice_history WHERE bolt11 = 'lntbs25u1upgradetest'").fetchone()[0]
            db.close()
            assert have == 1, "the old Lightning invoice is kept in the new history table"
    backup = os.path.join(tmp, "test.ebpbackup")

    @step("download an encrypted backup from the running server")
    def _():
        c, hdr, body = jhttp("POST", f"{base}/admin/login", {"password": ADMIN_PW})
        assert c == 200, (c, body)
        cookie = {k.lower(): v for k, v in hdr.items()}.get("set-cookie", "").split(";")[0]
        assert cookie.startswith("ebp_session="), hdr
        code, _, raw = http("POST", f"{base}/admin/backup", {"admin_password": ADMIN_PW},
                            {"cookie": cookie, "x-ebp-csrf": body["csrf"]})
        assert code == 200 and len(raw) > 200, (code, len(raw))
        open(backup, "wb").write(raw)
        assert b"SQLite format" not in raw and b"ebp_" not in raw, "backup must be encrypted"

    restored = os.path.join(tmp, "restored")

    @step("the backup opens only with the right password")
    def _():
        bad = subprocess.run([NEW, "backup", "verify", backup], input="wrong password\n", capture_output=True, text=True)
        assert bad.returncode != 0, "a wrong password must be refused"
        good = subprocess.run([NEW, "backup", "verify", backup], input=ADMIN_PW + "\n", capture_output=True, text=True)
        assert good.returncode == 0 and "ebp.sqlite3" in good.stdout, good.stdout + good.stderr

    @step("restore into an empty folder and the restored database is sound")
    def _():
        r = subprocess.run([NEW, "backup", "restore", backup, restored], input=ADMIN_PW + "\n", capture_output=True, text=True)
        assert r.returncode == 0, r.stdout + r.stderr
        assert os.path.exists(os.path.join(restored, "ebp.sqlite3"))

    stop(new)

    @step("a server started on the restored copy has all the data and the same API key")
    def _():
        s = serve(NEW, restored, PORT2, "restored")
        b2 = f"http://127.0.0.1:{PORT2}"
        for i, want in ((state["a"], "paid"), (state["b"], "paid")):
            r = jhttp("GET", f"{b2}/api/v1/invoices/{i}", headers=auth)[2]
            assert r["status"] == want, r
        rcpt = state.get("receipt_url")
        assert rcpt, "receipt_url should have been captured before backup"
        c2, _, body2 = http("GET", f"{b2}{rcpt}")
        assert c2 == 200 and b"Payment receipt" in body2, (c2, body2[:300])
        c3, hdr3, b3 = jhttp("POST", f"{b2}/admin/login", {"password": ADMIN_PW})
        assert c3 == 200, (c3, b3)
        cookie3 = {k.lower(): v for k, v in hdr3.items()}.get("set-cookie", "").split(";")[0]
        h3 = {"cookie": cookie3, "x-ebp-csrf": b3["csrf"]}
        c4, _, eps = jhttp("GET", f"{b2}/api/v1/admin/webhook-endpoints", headers={"cookie": cookie3})
        assert c4 == 200 and any(e["id"] == state["custom_wh_id"] for e in eps.get("endpoints", [])), (c4, eps)
        c_pl, _, pls = jhttp("GET", f"{b2}/api/v1/admin/pay-links", headers={"cookie": cookie3})
        ship_rows = [x for x in pls.get("links", []) if x["id"] == state["ship_pl_id"]]
        assert (
            c_pl == 200
            and ship_rows
            and ship_rows[0].get("shipping_amount") == "5.00"
            and ship_rows[0].get("shipping_note") == "Continental 48 US states only — email for elsewhere."
            and ship_rows[0].get("opens_at") == state["drop_open"]
            and ship_rows[0].get("allow_waitlist") is True
            and ship_rows[0].get("waitlist_count") == 1
            and len(ship_rows[0].get("custom_questions") or []) == 2
            and len(ship_rows[0].get("image_versions") or []) == 2
        ), (c_pl, pls)
        c_img1, _, img1_bytes = http("GET", f"{b2}/api/v1/admin/pay-links/{state['ship_pl_id']}/image?n=1", headers={"cookie": cookie3})
        assert c_img1 == 200 and img1_bytes.startswith(b"\x89PNG"), (c_img1, len(img1_bytes))
        c_wl, _, wl = jhttp("GET", f"{b2}/api/v1/admin/pay-links/{state['ship_pl_id']}/waitlist", headers={"cookie": cookie3})
        assert c_wl == 200 and wl.get("count") == 1 and wl["entries"][0].get("email") == "waitlist@example.com", (c_wl, wl)
        # Prove the restored custom webhook's encrypted secret decrypts and signs a real test delivery.
        received_hooks.clear()
        c5, _, tres = jhttp("POST", f"{b2}/api/v1/admin/webhook-endpoints/{state['custom_wh_id']}/test", {}, headers=h3)
        assert c5 == 200 and tres.get("queued") and tres.get("delivery_id"), (c5, tres)
        wait_for(lambda: len(received_hooks) > 0, "restored custom webhook test delivery", timeout=20, every=0.25)
        got = received_hooks[-1]
        assert got["event"] == "webhook.test", got
        parts = dict(p.split("=", 1) for p in got["sig"].split(",") if "=" in p)
        signed = f"{parts['t']}.".encode() + got["body"]
        expected_v1 = hmac.new(state["custom_wh_secret"].encode(), signed, hashlib.sha256).hexdigest()
        assert hmac.compare_digest(parts.get("v1", ""), expected_v1), (parts, expected_v1)
        stop(s)

    @step("EBP_KEY_ENCRYPTION_KEY backup omits ebp.key and restores through the setup wizard")
    def _():
        env_key = open(os.path.join(restored, "ebp.key")).read().strip()
        assert len(env_key) == 64, env_key
        wrong_key = ("b" if env_key[0] != "b" else "c") * 64
        # Remove ebp.key from the source folder so it runs strictly on EBP_KEY_ENCRYPTION_KEY.
        os.remove(os.path.join(restored, "ebp.key"))
        env_src = serve(
            NEW,
            restored,
            PORT2,
            "env-src",
            extra_env={"EBP_KEY_ENCRYPTION_KEY": env_key},
        )
        b_env = f"http://127.0.0.1:{PORT2}"
        c_l, hdr_l, body_l = jhttp("POST", f"{b_env}/admin/login", {"password": ADMIN_PW})
        assert c_l == 200, (c_l, body_l)
        cookie_l = {k.lower(): v for k, v in hdr_l.items()}.get("set-cookie", "").split(";")[0]
        h_l = {"cookie": cookie_l, "x-ebp-csrf": body_l["csrf"]}
        c_bk, hdr_bk, raw_env_bk = http("POST", f"{b_env}/admin/backup", {"admin_password": ADMIN_PW}, headers=h_l)
        hdr_bk_l = {k.lower(): v for k, v in hdr_bk.items()}
        assert c_bk == 200 and hdr_bk_l.get("x-ebp-key-included") == "false", (c_bk, hdr_bk_l)
        env_backup_path = os.path.join(tmp, "env-key.ebpbackup")
        open(env_backup_path, "wb").write(raw_env_bk)
        ver = subprocess.run([NEW, "backup", "verify", env_backup_path], input=ADMIN_PW + "\n", capture_output=True, text=True)
        assert ver.returncode == 0 and "ebp.sqlite3" in ver.stdout and "ebp.key" not in ver.stdout, ver.stdout + ver.stderr
        stop(env_src)

        # Fresh server directory for setup-wizard restore.
        env_dst = os.path.join(tmp, "env-restored")
        os.makedirs(env_dst)
        setup_tok = "upgrade-env-setup-token"
        pw_bytes = ADMIN_PW.encode()
        upload_payload = len(pw_bytes).to_bytes(4, "big") + pw_bytes + raw_env_bk

        # 1) Wrong EBP_KEY_ENCRYPTION_KEY must be refused BEFORE staging anything.
        s_wrong = serve(
            NEW,
            env_dst,
            PORT2,
            "env-wrong",
            extra_env={"EBP_KEY_ENCRYPTION_KEY": wrong_key, "EBP_SETUP_TOKEN": setup_tok},
        )
        db_w = sqlite3.connect(os.path.join(env_dst, "ebp.sqlite3"))
        db_w.execute(
            "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES ('setup_wallet_restored','true',strftime('%s','now'))"
        )
        db_w.commit()
        db_w.close()
        req_wrong = urllib.request.Request(
            f"{b_env}/setup/restore-backup",
            data=upload_payload,
            method="POST",
            headers={
                "content-type": "application/octet-stream",
                "x-ebp-setup-token": setup_tok,
                "host": f"localhost:{PORT2}",
            },
        )
        try:
            urllib.request.urlopen(req_wrong, timeout=15)
            raise AssertionError("wrong EBP_KEY_ENCRYPTION_KEY must be rejected")
        except urllib.error.HTTPError as err:
            err_body = err.read().decode(errors="replace")
            assert err.code == 400 and "could not unlock the secrets" in err_body, (err.code, err_body)
        assert not os.path.exists(os.path.join(env_dst, "restore-pending"))
        stop(s_wrong)

        # 2) Matching EBP_KEY_ENCRYPTION_KEY stages cleanly via the wizard, restarts,
        #    applies on startup, and decrypts all stored secrets without writing ebp.key.
        s_stage = serve(
            NEW,
            env_dst,
            PORT2,
            "env-stage",
            extra_env={"EBP_KEY_ENCRYPTION_KEY": env_key, "EBP_SETUP_TOKEN": setup_tok},
        )
        req_ok = urllib.request.Request(
            f"{b_env}/setup/restore-backup",
            data=upload_payload,
            method="POST",
            headers={
                "content-type": "application/octet-stream",
                "x-ebp-setup-token": setup_tok,
                "host": f"localhost:{PORT2}",
            },
        )
        with urllib.request.urlopen(req_ok, timeout=20) as r_ok:
            res_ok = json.loads(r_ok.read())
            assert r_ok.status == 200 and res_ok.get("ok") and res_ok.get("restarting"), res_ok
        # Wait for the staged server to finish its scheduled restart exit (or stop it).
        try:
            s_stage.wait(timeout=10)
        except subprocess.TimeoutExpired:
            stop(s_stage)

        s_applied = serve(
            NEW,
            env_dst,
            PORT2,
            "env-applied",
            extra_env={"EBP_KEY_ENCRYPTION_KEY": env_key},
        )
        assert not os.path.exists(os.path.join(env_dst, "ebp.key")), "env-key restore must not write ebp.key"
        c_a, hdr_a, b_a = jhttp("POST", f"{b_env}/admin/login", {"password": ADMIN_PW})
        assert c_a == 200, (c_a, b_a)
        cookie_a = {k.lower(): v for k, v in hdr_a.items()}.get("set-cookie", "").split(";")[0]
        h_a = {"cookie": cookie_a, "x-ebp-csrf": b_a["csrf"]}
        c_wl2, _, wl2 = jhttp("GET", f"{b_env}/api/v1/admin/pay-links/{state['ship_pl_id']}/waitlist", headers={"cookie": cookie_a})
        assert c_wl2 == 200 and wl2.get("count") == 1 and wl2["entries"][0].get("email") == "waitlist@example.com", (c_wl2, wl2)
        received_hooks.clear()
        c_wh, _, tres2 = jhttp("POST", f"{b_env}/api/v1/admin/webhook-endpoints/{state['custom_wh_id']}/test", {}, headers=h_a)
        assert c_wh == 200 and tres2.get("queued"), (c_wh, tres2)
        wait_for(lambda: len(received_hooks) > 0, "env-key restored custom webhook delivery", timeout=20, every=0.25)
        got2 = received_hooks[-1]
        parts2 = dict(p.split("=", 1) for p in got2["sig"].split(",") if "=" in p)
        signed2 = f"{parts2['t']}.".encode() + got2["body"]
        expected_v1_2 = hmac.new(state["custom_wh_secret"].encode(), signed2, hashlib.sha256).hexdigest()
        assert hmac.compare_digest(parts2.get("v1", ""), expected_v1_2), (parts2, expected_v1_2)
        hook_srv.shutdown()
        stop(s_applied)


try:
    main()
except Exception as e:  # noqa: BLE001
    print(f"FAIL  setup: {e!r}"[:1500], flush=True)
    results.append(("setup", False))
finally:
    for p in procs:
        if p.poll() is None:
            p.terminate()
    failed = [n for n, ok in results if not ok]
    if failed:
        for n in ("old", "new", "restored", "env-src", "env-wrong", "env-stage", "env-applied", "fake"):
            f = os.path.join(tmp, f"{n}.log")
            if os.path.exists(f):
                print(f"--- {n}.log (tail)\n" + open(f).read()[-2000:])
    shutil.rmtree(tmp, ignore_errors=True)

failed = [n for n, ok in results if not ok]
print(f"\n{len(results) - len(failed)}/{len(results)} steps passed")
sys.exit(1 if failed else 0)
