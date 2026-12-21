#!/usr/bin/env python3
"""Self-test for scripts/check_release_artifacts.py with synthetic artifacts."""
from __future__ import annotations

import hashlib
import io
import struct
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECKER = ROOT / "scripts/check_release_artifacts.py"
PLUGIN_SRC = ROOT / "integrations/woocommerce/ebp-bitcoin"
TARGET = "x86_64-unknown-linux-musl"
COMMIT = "0123456789abcdef0123456789abcdef01234567"


def fake_elf(dynamic: bool = False) -> bytes:
    # Minimal 64-bit LE x86-64 ELF. Static: one PT_LOAD. Dynamic: adds PT_INTERP.
    e_ident = b"\x7fELF" + bytes([2, 1, 1, 0]) + b"\x00" * 8
    phnum = 2 if dynamic else 1
    phoff = 64
    header = e_ident + struct.pack(
        "<HHIQQQIHHHHHH",
        2,  # ET_EXEC
        62,  # EM_X86_64
        1,
        0,
        phoff,
        0,
        0,
        64,
        56,
        phnum,
        0,
        0,
        0,
    )
    load = struct.pack("<IIQQQQQQ", 1, 5, 0, 0, 0, 4096, 4096, 0x1000)
    interp = b"/lib/ld-linux.so.2\x00" if dynamic else b""
    interp_off = 64 + 56 * phnum
    phdrs = load
    if dynamic:
        phdrs += struct.pack(
            "<IIQQQQQQ",
            3,  # PT_INTERP
            4,
            interp_off,
            0,
            0,
            len(interp),
            len(interp),
            1,
        )
    data = bytearray(header + phdrs + interp)
    if len(data) < 220_000:
        data.extend(b"\x00" * (220_000 - len(data)))
    return bytes(data)


def make_dist(tmp: Path, *, elf: bytes | None = None, extra_zip_file: bool = False) -> Path:
    dist = tmp / "dist"
    dist.mkdir()
    elf = elf or fake_elf()
    # Tarball containing just `ebp`.
    tarpath = dist / f"ebp-{TARGET}.tar.gz"
    with tarfile.open(tarpath, "w:gz") as tf:
        info = tarfile.TarInfo("ebp")
        info.size = len(elf)
        info.mode = 0o755
        info.mtime = 1795000000
        tf.addfile(info, io.BytesIO(elf))
    # Build record.
    digest = hashlib.sha256(elf).hexdigest()
    (dist / f"ebp-{TARGET}.build-info.txt").write_text(
        f"commit:  {COMMIT}\n"
        "image:   rust:1-bookworm@sha256:test\n"
        "rustc:   rustc 1.100.0\n"
        "cargo:   cargo 1.100.0\n"
        "gcc:     gcc 12\n"
        "musl:    1.2.3-1\n"
        "epoch:   1795000000\n"
        f"binary:  {digest}\n",
        encoding="utf-8",
    )
    # Plugin zip copied from the real source tree.
    zpath = dist / "ebp-bitcoin-woocommerce.zip"
    with zipfile.ZipFile(zpath, "w", zipfile.ZIP_DEFLATED) as zf:
        for f in sorted(PLUGIN_SRC.rglob("*")):
            if f.is_file():
                rel = f.relative_to(PLUGIN_SRC).as_posix()
                zf.write(f, f"ebp-bitcoin/{rel}")
        if extra_zip_file:
            zf.writestr("ebp-bitcoin/tests/secret.txt", "not allowed")
    # SHA256SUMS covering the three files.
    names = [tarpath.name, f"ebp-{TARGET}.build-info.txt", zpath.name]
    lines = []
    for name in names:
        h = hashlib.sha256((dist / name).read_bytes()).hexdigest()
        lines.append(f"{h}  {name}")
    (dist / "SHA256SUMS").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return dist


def run(dist: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(CHECKER),
            "--dist",
            str(dist),
            "--expected-commit",
            COMMIT,
        ],
        text=True,
        capture_output=True,
    )


def main() -> int:
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        dist = make_dist(tmp)
        ok = run(dist)
        assert ok.returncode == 0, f"good artifacts rejected:\n{ok.stdout}\n{ok.stderr}"

        # A dynamic binary must be refused.
        tmp2 = tmp / "dynamic"
        tmp2.mkdir()
        bad = make_dist(tmp2, elf=fake_elf(dynamic=True))
        r = run(bad)
        assert r.returncode != 0 and "PT_INTERP" in r.stderr, r.stderr

        # Extra file in the plugin zip (tests/secret.txt) must be refused.
        tmp3 = tmp / "extra"
        tmp3.mkdir()
        bad = make_dist(tmp3, extra_zip_file=True)
        r = run(bad)
        assert r.returncode != 0 and "extra file" in r.stderr, r.stderr

        # A tampered SHA256SUMS must be refused.
        tmp4 = tmp / "sums"
        tmp4.mkdir()
        bad = make_dist(tmp4)
        sums = bad / "SHA256SUMS"
        sums.write_text(sums.read_text().replace("  ebp-", "0" * 64 + "  ebp-", 1))
        r = run(bad)
        assert r.returncode != 0, r.stdout

        # Wrong expected commit must be refused (same artifacts, wrong tag).
        r = subprocess.run(
            [
                sys.executable,
                str(CHECKER),
                "--dist",
                str(dist),
                "--expected-commit",
                "f" * 40,
            ],
            text=True,
            capture_output=True,
        )
        assert r.returncode != 0 and "expected" in r.stderr, r.stderr

    print("PASS release artifact hygiene checker (valid + four tamper cases)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
