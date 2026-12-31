#!/usr/bin/env python3
"""Run all mocked browser UI suites in parallel across worker processes.

Preserves 100% of test coverage from the 16 mocked Playwright scripts while
cutting wall time from ~7-8 minutes serial down to ~2 minutes on a 4-vCPU host.
For sharded scripts (`dashboard_states.py`, `checkout_states.py`), verifies
that the sum of cases executed across all shards equals the exact total case
count so no test can ever be silently skipped.
"""
import concurrent.futures
import os
import re
import subprocess
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SUMMARY_RE = re.compile(r"^SHARD_SUMMARY shard=(\d+)/(\d+) ran=(\d+) total=(\d+)$", re.M)

# Ordered longest-first so the 4-worker pool packs tightly with minimal tail.
TASKS = [
    ("Admin page states (1/4)", ["tests/e2e/dashboard_states.py", "--shard", "1/4"], "dashboard_states.py"),
    ("Admin page states (2/4)", ["tests/e2e/dashboard_states.py", "--shard", "2/4"], "dashboard_states.py"),
    ("Admin page states (3/4)", ["tests/e2e/dashboard_states.py", "--shard", "3/4"], "dashboard_states.py"),
    ("Admin page states (4/4)", ["tests/e2e/dashboard_states.py", "--shard", "4/4"], "dashboard_states.py"),
    ("Checkout page states (1/2)", ["tests/e2e/checkout_states.py", "--shard", "1/2"], "checkout_states.py"),
    ("Checkout page states (2/2)", ["tests/e2e/checkout_states.py", "--shard", "2/2"], "checkout_states.py"),
    ("Invoices tab", ["tests/e2e/invoices_tab.py"], None),
    ("Update card states", ["tests/e2e/update_card.py"], None),
    ("Own address", ["tests/e2e/own_address.py"], None),
    ("Payment cheer", ["tests/e2e/payment_cheer.py"], None),
    ("Fun task animations", ["tests/e2e/fun_animations.py"], None),
    ("Passkey-first mode", ["tests/e2e/passkey_first.py"], None),
    ("Setup wizard states", ["tests/e2e/setup_wizard_states.py"], None),
    ("Mainnet screens", ["tests/e2e/mainnet_screens.py"], None),
    ("Cross-origin headers", ["tests/e2e/cross_origin_headers.py"], None),
    ("Payout form", ["tests/e2e/payout_form.py"], None),
    ("Branta settings", ["tests/e2e/branta_settings.py"], None),
    ("Payout CSV pool", ["tests/e2e/payout_pool.py"], None),
    ("Pay Page embed script", ["tests/e2e/embed_script.py"], None),
    ("Pay Page multi-item cart", ["tests/e2e/pay_cart.py"], None),
]

EXPECTED_SHARDS = {
    "dashboard_states.py": 4,
    "checkout_states.py": 2,
}


def run_one(label, args, shard_group):
    t0 = time.monotonic()
    proc = subprocess.run(
        [sys.executable, *args],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    dt = time.monotonic() - t0
    return label, shard_group, proc.returncode, dt, proc.stdout


def main():
    workers = max(1, min(int(os.environ.get("EBP_MOCKED_WORKERS", "4")), len(TASKS)))
    t_start = time.monotonic()
    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        futs = [pool.submit(run_one, label, args, group) for label, args, group in TASKS]
        for fut in futs:
            results.append(fut.result())

    failed = []
    shard_counts = {}
    for label, group, rc, dt, out in results:
        status = "PASS" if rc == 0 else f"FAIL (exit {rc})"
        print(f"=== {label}: {status} in {dt:.1f}s ===")
        if rc != 0:
            failed.append(label)
            print(out.rstrip())
        else:
            # Print compact pass count + any unexpected lines.
            lines = out.splitlines()
            n_pass = sum(1 for l in lines if l.startswith("PASS"))
            print(f"    {n_pass} checks passed")
            if group:
                m = SUMMARY_RE.search(out)
                if not m:
                    failed.append(f"{label} (missing SHARD_SUMMARY)")
                else:
                    k, n, ran, total = map(int, m.groups())
                    shard_counts.setdefault(group, []).append((k, n, ran, total))

    # Verify every sharded script executed 100% of its cases across all shards.
    for group, expected_n in EXPECTED_SHARDS.items():
        entries = shard_counts.get(group, [])
        if len(entries) != expected_n:
            failed.append(f"{group}: expected {expected_n} shards, saw {len(entries)}")
            continue
        totals = {e[3] for e in entries}
        ran_sum = sum(e[2] for e in entries)
        ks = sorted(e[0] for e in entries)
        if ks != list(range(1, expected_n + 1)) or len(totals) != 1 or ran_sum != next(iter(totals)):
            failed.append(f"{group}: shard coverage mismatch ({entries})")
        else:
            print(f"=== Shard completeness OK: {group} ran {ran_sum}/{ran_sum} cases across {expected_n} shards ===")

    total_dt = time.monotonic() - t_start
    print(f"\nMocked UI suite finished in {total_dt:.1f}s ({workers} parallel workers).")
    if failed:
        print("FAILED:", ", ".join(failed), file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
