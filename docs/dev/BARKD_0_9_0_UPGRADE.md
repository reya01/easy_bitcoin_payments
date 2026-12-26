# Moving barkd to a new version: the recipe (written for 0.8.0 → 0.9.0; now on 0.9.3)

**Status 25 December 2026:** the 0.8.0 → 0.9.0 move was done in `v0.3.0-rc1`, 0.9.0 → 0.9.1 in `v0.3.7-rc1`, and 0.9.1 → 0.9.3 ahead of `v0.4.0` (skipping `0.9.2`, whose binaries panicked on first TLS connection — fixed in `0.9.3`; current pin: barkd 0.9.3 in both Dockerfiles, the mainnet-compat workflow, and `docs/barkd-openapi.json`). This page stays as the recipe for the next move (the `bark-canary` workflow points here). The details below describe the 0.9.0 move in the past tense; repeat them for the next version. Still unconfirmed on a real 0.9.3 send: settling an unclear transfer from the wallet's history; the emergency-exit re-drill with small coins; Second's answers (step 8).

## Why a version move is not a one-line change

Since 0.8.1, `POST /wallet/send` pays a bare bitcoin address on-chain, and with no `method` it picks Ark, then Lightning, then on-chain. EBP's Ark sweep used to send only `destination` and `amount_sat`, so a refused Ark payment could have turned into an on-chain payment with fees. Every Ark sweep now sends `"method": "ark"`.

## What the code move found (20 November 2026)

- The 0.9.0 binaries' checksums were computed by CI, not copied, and equal the release's own `SHA256SUMS` (amd64 `840d559d...1eb4`, arm64 `7dd4b94d...d344`). Both Dockerfiles and the mainnet-compat workflow pin them.
- The OpenAPI spec was fetched from the running 0.9.0 daemon (`docs/barkd-openapi.json`). It adds `/exits/presign`, `/exits/remaining` and `/nwc/*`, none of which EBP calls, and changes `ArkInfo` and the exit status shape. All 33 path constants and the 27-endpoint field contract EBP uses pass the contract check with 0 problems.
- `POST /wallet/send` documents `method` (`ark`, `lightning`, `onchain`). `docs/barkd-contract.json` now lists it, so the contract check fails if a future spec drops it.
- Not yet run: the mainnet-compat workflow against the real Ark server, and everything in step 7.

## Steps, in order

1. OpenAPI spec refreshed (done).
2. `"method": "ark"` on every Ark sweep, test and contract updated (done).
3. Binary pin and both checksums in `Dockerfile` and `docker/barkd.Dockerfile` (done, computed by CI).
4. `mainnet-compat-check.yml` moved to 0.9.0 (done). **Run it from the Actions tab before merging.** It must pass.
5. Checks that must be green: the barkd OpenAPI drift check, the contract check, the upgrade test, the signet smoke and pay workflows.
6. **On a test wallet (owner):** run `./scripts/drill_capture.sh --with-debug-info` before and after the move and compare the VTXO xpub. It must be identical. Do one small Ark sweep and confirm it arrives as an Ark payment, not on-chain. Keep that capture private (it holds the xpub).
7. **Emergency-exit re-drill with small coins (owner):** coins under 330, around 1,000 and around 1,500 sats. 0.9 is aimed at the "own output is below the dust limit" failure of drill F9; the old plain message stays as a fallback.
8. **Ask Second:** the date `ark.second.tech` moves to 0.9, the exact upgrade-error text and the threshold (330 sats isolated, about 1,300 sats refused for Bark 0.8.1 or older wallets). Until Second moves, a 0.9 wallet against a 0.8 server must be checked in step 4.

## Not part of this move

Presigned emergency exits and NWC stay out.
