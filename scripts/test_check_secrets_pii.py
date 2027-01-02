#!/usr/bin/env python3
"""Self-tests for scripts/check_secrets_pii.py using synthetic violations constructed dynamically."""

from __future__ import annotations

import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_secrets_pii as scanner  # noqa: E402


def assert_true(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def test_forbidden_paths() -> None:
    for bad in (
        ".env",
        ".env.local",
        "subdir/.env.prod",
        "ebp.key",
        "data/ebp.key",
        "nwc.json",
        "backup.ebpbackup",
        "data/ebp.sqlite3",
        "keys/server.pem",
        "id_ed25519",
    ):
        assert_true(scanner.is_forbidden_path(bad) is not None, f"must reject {bad}")

    for ok in (
        ".env.example",
        "docs/START_HERE.md",
        "src/secrets.rs",
        "scripts/check_secrets_pii.py",
    ):
        assert_true(scanner.is_forbidden_path(ok) is None, f"must allow {ok}")


def test_synthetic_secret_and_pii_patterns() -> None:
    # Build synthetic secret-shaped strings dynamically so no literal secret lives in source.
    pem = "-----" + "BEGIN PRIVATE KEY" + "-----"
    assert_true(bool(scanner.scan_line("docs/a.md", 1, pem, strict_emails=True)), "PEM marker")

    env_secret = "EBP_KEY_ENCRYPTION_KEY=" + ("a1B2c3D4" * 4)
    assert_true(
        bool(scanner.scan_line("docker-compose.yml", 2, env_secret, strict_emails=True)),
        "EBP_KEY_ENCRYPTION_KEY secret",
    )
    env_placeholder = "EBP_KEY_ENCRYPTION_KEY=your_example_placeholder_key"
    assert_true(
        not scanner.scan_line("docs/a.md", 2, env_placeholder, strict_emails=True),
        "placeholder env value must be allowed",
    )

    gh_tok = "ghp_" + ("Ab12Cd34Ef56" * 3)
    assert_true(bool(scanner.scan_line("a.txt", 1, gh_tok, strict_emails=True)), "ghp token")

    do_tok = "dop_v1_" + ("a1b2c3d4" * 8)
    assert_true(bool(scanner.scan_line("a.txt", 1, do_tok, strict_emails=True)), "DO token")

    nsec = "nsec1" + ("qpzry9x8gf" * 5) + "2tvdw0s3"
    assert_true(len(nsec) == 63, "nsec length")
    assert_true(bool(scanner.scan_line("a.txt", 1, nsec, strict_emails=True)), "Nostr nsec")

    nwc = "nostr+walletconnect://" + ("a" * 64) + "?relay=wss://r.example&secret=" + ("f" * 64)
    assert_true(bool(scanner.scan_line("a.txt", 1, nwc, strict_emails=True)), "NWC secret URI")

    xprv = "xprv" + ("9s21ZrQH143K" * 9)
    assert_true(bool(scanner.scan_line("a.txt", 1, xprv, strict_emails=True)), "Bitcoin xprv")

    body49 = "p28f7K9mQ3nR5tV8wX2yZ4aB6cD7eF9gH1jK2mN3pQ4rS5tU6"
    wif = "5H" + body49
    assert_true(bool(scanner.scan_line("a.txt", 1, wif, strict_emails=True)), "Bitcoin WIF")

    branta_real = "branta_live_" + "9f8e7d6c5b4a3210"
    assert_true(
        bool(scanner.scan_line("a.txt", 1, branta_real, strict_emails=True)),
        "Branta live key",
    )
    branta_demo = "branta_live_" + "demo_9876"
    assert_true(
        not scanner.scan_line("tests/e2e/branta_settings.py", 1, branta_demo, strict_emails=True),
        "Branta demo test key must be allowed",
    )

    session_url = "https://" + "claude.ai/chat/" + "12345678-1234-1234-1234-123456789abc"
    assert_true(
        bool(scanner.scan_line("docs/a.md", 1, session_url, strict_emails=True)),
        "AI session URL",
    )

    personal_email = "alice" + "@" + "gmail.com"
    assert_true(
        bool(scanner.scan_line("docs/a.md", 1, personal_email, strict_emails=False)),
        "personal email in full scan",
    )
    work_email = "alice" + "@" + "myrealshop.biz"
    assert_true(
        bool(scanner.scan_line("docs/a.md", 1, work_email, strict_emails=True)),
        "non-placeholder email in staged/diff scan",
    )
    dummy_email = "buyer" + "@" + "example.com"
    assert_true(
        not scanner.scan_line("docs/a.md", 1, dummy_email, strict_emails=True),
        "RFC 2606 example.com email must be allowed",
    )


def test_staged_mode_in_temp_git_repo() -> None:
    with tempfile.TemporaryDirectory() as td:
        repo = Path(td)
        subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
        (repo / "ok.md").write_text("Contact buyer@example.com for tests.\n", encoding="utf-8")
        subprocess.run(["git", "add", "ok.md"], cwd=repo, check=True)
        assert_true(scanner.check_staged(repo) == [], "clean staged file must pass")

        (repo / ".env").write_text("EBP_MODE=test\n", encoding="utf-8")
        subprocess.run(["git", "add", "-f", ".env"], cwd=repo, check=True)
        hits = scanner.check_staged(repo)
        assert_true(any(".env" in h for h in hits), f"staged .env must fail, got {hits}")

        subprocess.run(["git", "reset", "-q", ".env"], cwd=repo, check=True)
        (repo / ".env").unlink()

        bad_email = "owner" + "@" + "proton.me"
        (repo / "notes.md").write_text(f"Reach me at {bad_email}\n", encoding="utf-8")
        subprocess.run(["git", "add", "notes.md"], cwd=repo, check=True)
        for cfg in (
            ["diff.mnemonicPrefix", "true"],
            ["diff.noprefix", "true"],
            ["diff.mnemonicPrefix", "false"],
        ):
            subprocess.run(["git", "config", *cfg], cwd=repo, check=True)
            hits = scanner.check_staged(repo)
            assert_true(
                any("personal email" in h for h in hits) and bad_email not in "\n".join(hits),
                f"staged PII email must fail under {cfg}, got {hits}",
            )
        subprocess.run(["git", "config", "--unset-all", "diff.noprefix"], cwd=repo, check=True)
        subprocess.run(["git", "reset", "-q", "notes.md"], cwd=repo, check=True)
        (repo / "notes.md").unlink()

        # NUL-prefixed file containing a live secret marker must still be caught.
        nul_secret = b"\x00\x00" + ("-----BEGIN " + "PRIVATE KEY-----\n").encode("ascii")
        (repo / "blob.txt").write_bytes(nul_secret)
        subprocess.run(["git", "add", "blob.txt"], cwd=repo, check=True)
        hits = scanner.check_staged(repo)
        assert_true(any("blob.txt" in h for h in hits), f"NUL-prefixed secret must fail, got {hits}")
        all_hits = scanner.check_all_tracked(repo)
        assert_true(any("blob.txt" in h for h in all_hits), f"NUL-prefixed tracked secret must fail, got {all_hits}")
        subprocess.run(["git", "reset", "-q", "blob.txt"], cwd=repo, check=True)
        (repo / "blob.txt").unlink()

        # `.gitattributes` `-diff` file with PII email must still be caught in staged mode.
        (repo / ".gitattributes").write_text("*.opaque -diff\n", encoding="utf-8")
        (repo / "leak.opaque").write_text(f"Contact: {bad_email}\n", encoding="utf-8")
        subprocess.run(["git", "add", ".gitattributes", "leak.opaque"], cwd=repo, check=True)
        hits = scanner.check_staged(repo)
        assert_true(
            any("leak.opaque" in h and "personal email" in h for h in hits),
            f"-diff file PII must fail staged scan, got {hits}",
        )
        subprocess.run(["git", "reset", "-q", "leak.opaque"], cwd=repo, check=True)
        (repo / "leak.opaque").unlink()

        # M5 bypass 1: line starting with `++ ` (diff renders as `+++ `) must NOT be
        # mistaken for a file header and skipped.
        (repo / "plusplus.md").write_text(f"normal line\n++ {bad_email}\n", encoding="utf-8")
        subprocess.run(["git", "add", "plusplus.md"], cwd=repo, check=True)
        hits = scanner.check_staged(repo)
        assert_true(
            any("plusplus.md" in h and "personal email" in h for h in hits),
            f"++ line containing PII must fail staged scan, got {hits}",
        )
        subprocess.run(["git", "reset", "-q", "plusplus.md"], cwd=repo, check=True)
        (repo / "plusplus.md").unlink()

        # M5 bypass 2: line `++ scripts/test_check_secrets_pii.py` must NOT spoof
        # current_file into SKIP_CONTENT_FILES for subsequent lines.
        (repo / "spoof.md").write_text(
            f"normal line\n++ scripts/test_check_secrets_pii.py\n{bad_email}\n",
            encoding="utf-8",
        )
        subprocess.run(["git", "add", "spoof.md"], cwd=repo, check=True)
        hits = scanner.check_staged(repo)
        assert_true(
            any("spoof.md" in h and "personal email" in h for h in hits),
            f"spoofed ++ SKIP_CONTENT_FILES header must fail staged scan, got {hits}",
        )
        subprocess.run(["git", "reset", "-q", "spoof.md"], cwd=repo, check=True)
        (repo / "spoof.md").unlink()

        # M5 bypass 3: non-ASCII filenames with `-diff` or NUL bytes must NOT be skipped
        # due to git path quoting.
        non_ascii_opaque = "leak-\u00e9.opaque"
        (repo / non_ascii_opaque).write_text(f"Contact: {bad_email}\n", encoding="utf-8")
        subprocess.run(["git", "add", non_ascii_opaque], cwd=repo, check=True)
        hits = scanner.check_staged(repo)
        assert_true(
            any(non_ascii_opaque in h and "personal email" in h for h in hits),
            f"non-ASCII -diff file PII must fail staged scan, got {hits}",
        )
        all_hits = scanner.check_all_tracked(repo)
        assert_true(
            any(non_ascii_opaque in h and "personal email" in h for h in all_hits),
            f"non-ASCII -diff file PII must fail full tracked scan, got {all_hits}",
        )


def main() -> int:
    test_forbidden_paths()
    test_synthetic_secret_and_pii_patterns()
    test_staged_mode_in_temp_git_repo()
    print("PASS: scripts/check_secrets_pii.py self-tests")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
