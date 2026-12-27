# 0.3.10-rc1: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.10-rc1: upgrades bundled `barkd` to `0.9.3`, defaults fresh setup wizards to Mainnet (experimental, with confirmation), pulls Cosign-verified signed images on fresh x86_64 installs, upgrades new 2FA recovery codes to 160-bit keyed PBKDF2-HMAC-SHA256, adds beginner website-button guides and copy-paste "Ask an AI helper" prompts, and delivers major full-stack performance and runtime security hardening.**

This is a release candidate. Try it with small amounts first when running on mainnet (experimental), or pick **Signet: play money (for testing)** on a fresh setup. It contains everything in `0.3.9-rc1`.

**Upgrade notes:**
- **Download a fresh encrypted backup first (`Settings → Backups`) before updating:**
  - Bundled `barkd` moves from `0.9.1` to `0.9.3`, which runs one additive `barkd` wallet SQLite migration (`m0045_htlc_preimage`). Like every Bark upgrade, that wallet database migration is one-way — keep a fresh backup and your 12 recovery words handy before updating.
  - EBP also runs one additive, index-only SQLite migration (`23` → `24`, `0024_perf_indexes.sql`) automatically on startup; existing tables and data are untouched.
- **Existing servers keep their network:** defaulting the fresh setup wizard to Mainnet affects *new* installs only. Existing signet and mainnet servers always keep their saved `server_mode` on upgrade.
- **WooCommerce plugin (`0.3.9-rc1` → `0.3.10-rc1`):** this release bumps the plugin version label only so it matches the server version (no PHP or JS behavior changed since `0.3.9-rc1`). Updating the plugin zip is optional if you are already running `0.3.9-rc1`, and clears any "plugin is older" version notice.

### What is new

- **Bark `0.9.3` (`barkd 0.9.1` → `0.9.3`):**
  - Pins Second's provenance-verified `barkd 0.9.3` release binaries (`amd64` and `arm64`, skipping `0.9.2`). Brings Bark's round-recovery fix for missed `Finished` events / lost cosign responses (`#2978`), restores Lightning receive claim priority over stuck Ark sends during daemon sync, fixes a force-exit VTXO locking race, auto-resumes interrupted seed recovery (`#2986`), and adds `CachedChainSource` with a 60s Esplora timeout (`#2846`).
- **Fresh installs default to Mainnet (experimental) & pull signed images:**
  - Step 4 of the fresh setup wizard now pre-selects **Mainnet: real bitcoin (experimental)** (`https://ark.second.tech`) with a prominent `REAL MONEY` experimental warning banner and a required permanent-choice confirmation checkbox (`#mainnet-ok`, enforced on both client and server). **Signet: play money (for testing)** remains one click away in the dropdown (or via `EBP_MODE=test`).
  - Fresh x86_64 installs via `scripts/vps-setup.sh` now pull the Cosign-verified signed release Docker image via `scripts/update.sh --prepare-only` instead of compiling Rust from source (honoring pinned git tags, skipping existing containers or custom `EBP_IMAGE`, and falling back automatically to building from source if `EBP_BUILD_FROM_SOURCE=1` or verification/pull is unavailable).
- **160-bit 2FA recovery codes:**
  - Newly generated two-step sign-in recovery codes now carry 160-bit entropy and are stored using keyed PBKDF2-HMAC-SHA256 (`SecretBox::keyed_pbkdf2_hex`). Existing recovery codes continue to verify seamlessly without resetting 2FA.
- **Beginner website-button guides & "Ask an AI helper" prompts:**
  - Added a step-by-step **Website button & Pay Page link** Help article covering Carrd (Free vs Pro), WordPress, Squarespace, Ghost, Substack, Wix, Linktree/social bios, and plain HTML — linked directly from the Pay Page **Website button** drawer.
  - Added 12 copy-paste, secret-safe **Ask an AI helper** prompts across 10 Help topics (including a new **Bookkeeping** guide for QuickBooks, Xero, and CSV exports) with a safety reminder and one-tap copy button, and refreshed `docs/START_HERE.md` with collapsed beginner/AI-assisted setup prompts.

### Full-stack performance & runtime security hardening

- **Server, database & backup performance:**
  - **~1× peak RAM backups:** backup sealing, inspection, and restore now use `ring` in-place AEAD and disk-to-buffer streaming (down from ~5× peak RAM on 1 GB VPSs, keeping the exact same `.ebpbackup` wire format), and move file-backed `VACUUM INTO` off the global SQLite mutex onto a separate read-only WAL connection.
  - **Indexed SQLite & fast accounting exports:** migration `0024_perf_indexes.sql` eliminates full-table scans across watcher, pagination, reconciliation, Branta, and Home queries; accounting exports replace `O(C × N × P)` linear scans with a binary-searched `RateIndex`, load inline labels off-lock, and build CSVs on `spawn_blocking`; Home `sent_later` drops from `O(N²)` to `O(N)`.
  - **Concurrent `barkd` bridge & bounded timeouts:** replaced the single-threaded `BarkdWallet` channel loop with concurrent task execution and clean in-runtime cancellation, capped best-effort Lightning invoice creation at 5s (degrading cleanly to Ark-only `201 Created`), overlapped LN fee lookup with Ark address derivation, parallelized `/admin/exit/status` RPCs under a 5s cap, added singleflight coalescing + 3s timeout on `/api/v1/admin/status`, and latched `setup_complete` in memory.
  - **Watcher, webhook outbox & HTTP/frontend speedups:** incremental FIFO `HandledCache` + batched watcher lookups, transactional change-guarded VTXO expiry writes, work-stealing `JoinSet` webhook outbox (`8` in-flight / `2` per target) backed by a partial pending-target index, keep-alive `2xx` body draining, in-memory `/brand/logo` cache, `~2×` smaller QR SVGs + slim `/i/{id}/json?qr=0`, immutable `?v=<etag>` asset caching, `encode zstd gzip` in `docker/Caddyfile`, faster client QR (`qr.js`) and Pay Page PoW (`pay-pow.js`), `AbortController` invoice long-polls, and additive `offset` pagination (`6` rows/page) on `/api/v1/admin/invoices`.
- **Deep-scan runtime security & correctness hardening:**
  - Zeroized `aead::open_in_place` buffers on Poly1305 tag mismatch, added RAII wipe guards in backup/setup routes, opened `BackupSource::File` once with `O_NOFOLLOW` + `fstat` + post-read EOF verification, made scratch-dir creation exclusive (`0700`), disabled redirects and clamped readiness probe timeouts in `ManagedBarkd`, and throttled `pow::verify` pruning.
  - Restricted `BarkdWallet` Lightning `expiry_secs` fallback retries to one retry on HTTP `400` or expiry-specific HTTP `500` (never retrying timeouts/connect/401/403/502/503/504/generic 500s), bounded bridge concurrency to 32 permits, keyed the admin wallet-status cache by token hash and invalidated it on exit/settlement/setup mutations, persisted `lightning_fee_estimate_sat` only when LN invoice creation succeeds, and made `emergency_exit::start_deadline` and `/admin/exit/status` fail closed on unknown `exit_delta_blocks` or unknown on-chain balance (with additive `live_error`).
  - Filtered live-mode test invoices and test rates before export row caps, bounded `raw_rates` and `est_price` to `±MAX_GAP_SECS`, normalized `valid_day` to canonical `YYYY-MM-DD`, validated export parameters pre-DB, used `unsigned_abs()` in `write_cents`, and defused leading `\n` in CSV cells.
  - Drained remaining webhook `JoinSet` tasks cleanly on batch errors, capped keep-alive draining to 100 ms, throttled targets on `429`/`503`/`Retry-After`, fixed round-robin outbox indexing, excluded failed payments from watcher `recorded_keys`, updated `LogoCache` inside transactional DB writes, added deterministic `?v=<hash>` fingerprints to checkout QR URLs with broken-image recovery, and hardened dashboard bfcache/online/pagination/CSRF, `pay-pow.js` cleanup/bit clamping, and `qr.js` option validation.
- **Also changed (testing, fuzzing & CI):**
  - Fixed libFuzzer CI (`--fuzz-dir .`) and added 7 new fuzz targets (`17` total); expanded `scripts/money_code_files.txt` (+13 files), ran a 20-shard mutation sweep, and added 26+ targeted unit tests across 21+ modules; added non-release Cargo profiles (`mutants`, `ci-e2e`, and dev-only Argon2 optimization — `[profile.release]` and `Cargo.lock` dependencies are unchanged) plus workflow cache, Buildx isolation, `EBP_FUZZ_MAX_CASES` cap, and `reproducible-build.yml` trigger improvements.

### Updating

On **your payment server**: first download a fresh backup under **Settings → Backups** (important because `barkd` upgrades from `0.9.1` to `0.9.3`). Then open **Home → Update**, read the version and digest shown, tick both boxes (backup taken, recovery words still saved), and confirm. To run the update by hand from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

On **your WooCommerce site** (optional if already on `0.3.9-rc1`, as only the plugin version label changed): Plugins, Add New Plugin, Upload Plugin, choose `ebp-bitcoin-woocommerce.zip`, **Install Now**, then **Replace current with uploaded**. Your settings are kept.

### Known limits (also in `docs/KNOWN_ISSUES.md`)

- Bull Bitcoin quotes USD, EUR, CAD and AUD (the other four default sources quote all seven currencies, so GBP, CHF and JPY still have four sources by default).
- The running-release check can be faked by someone with full control of the server, and it does not show that the code has no bugs.
- The currency on Home is for display. Bookkeeping files keep the currency each payment was made in.
- Estimated values in the bookkeeping files are estimates. Please check them.
- A small difference between what was received and what reached your wallet (a few hundred sats over weeks of use) is explained in `docs/KNOWN_ISSUES.md`.
- Emergency withdrawal is lightly tested on real money.
- 0.3.4-rc2 cannot be installed with the Update button from an older version. Use rc3 or later.
- A plain "server error" answer to a send is treated as "not sent" (decided: kept).
- A payment that is one sat over shows as "overpaid" (decided: left as is).
- Release signatures prove this project's release workflow built the files. They do not show that a particular person vouches for them.

## Test sheet (about 10–15 minutes for release check + ~15–20 min Day 1 / 5 min Day 2 for v0.4.0 invoice gate)

On a desktop, with your phone next to you. Use small amounts. You are updating from `0.3.9-rc1`.

### Part A — Release update & smoke checks (~10–15 minutes)

1. **Take a fresh backup first** (**Settings → Backups → Download backup**) and confirm you still have your 12 recovery words (`barkd` migrates from `0.9.1` to `0.9.3`).
2. **Check & update** (**Home → Update**): it offers `0.3.10-rc1`. Verify version, digest, and "signature OK", tick both boxes, and confirm.
3. **Verify upgrade, `barkd 0.9.3` & Doctor report:**
   - Open **Settings → Get help** and confirm `0.3.10-rc1`, `Database version: 24`, wallet connected on `barkd 0.9.3`, and all Doctor checks OK.
   - Download a fresh backup on `0.3.10-rc1` and run **Check a backup** to confirm the new in-place AEAD backup format opens cleanly.
4. **Live payment + checkout QR + receipt check:**
   - Place 1 small WooCommerce order (or Pay Page payment) and confirm the checkout QR renders sharply and fast (both Lightning and Ark tabs), marks **Paid** cleanly, and shows **View / save receipt**.
   - Confirm **Payments** and **Invoices** pagination feel snappy and that **QuickBooks / Xero / Monthly statement / Payments / Transfers** CSV exports download quickly and reconcile cleanly.
5. **Help tab guides & AI prompts:**
   - Open **Help** → check *"How do I add a Pay Page link or Bitcoin button to my website?"*, the new **Bookkeeping** topic, and expand **Ask an AI helper** to verify the safety banner and **Copy prompt** button.
   - Open **Get Paid** → **Website button** on a Pay Page and verify the shortcut link to the website-button Help guide works.
6. **Optional (only if testing a fresh droplet):**
   - Run a clean DigitalOcean install via `docs/START_HERE.md`, confirm `vps-setup.sh` pulls the Cosign-verified signed image quickly without compiling Rust, and verify Step 4 pre-selects **Mainnet (experimental)** with the warning banner and required confirmation checkbox (while **Signet** stays one click away).

### Part B — Remaining v0.4.0 gate checks: Invoice Drill (5 checks, ~10,000 sats total)

The 30-day zero-loss soak, 1,000,000-sat volume gate, and WooCommerce CI/mainnet checks are already complete. Completing these **5 remaining real-money checks** (from `docs/dev/INVOICE_DRILL.md` and `docs/dev/INVOICE_DRILL_COVERAGE.md`) closes the **v0.4.0** gate. You are paying yourself — all ~10,000 sats sweep back to your payout address, less fees.

**Before you start:**
- Make sure **Invoices** is turned on (**Get Paid → Invoices**).
- Keep a private temporary note open to paste copied invoice text (delete the note when done — never paste real addresses/invoices into GitHub or chat). **Remember:** EBP stops showing the text/address once an invoice closes, so always press **Copy text** *before* cancelling, paying twice, or letting a 24 h deadline pass.
- Have your **Ark wallet** (e.g. Noah / Arké on `ark.second.tech`) and a **second wallet** (Lightning wallet) ready.

#### Day 1 (~15–20 minutes)

1. **Check `1.5` — Two different real wallets scan the QR codes (no payment needed for this step alone, or reuse `Drill C` below):**
   - Open **Get Paid → Invoices** and make a **2,000-sat** invoice (customer `Drill C`, or view its invoice picture/QR codes on your desktop).
   - Scan the **Lightning QR** with one real wallet (confirm it reads the BOLT11 invoice cleanly — you don't need to pay it), then scan the **Ark QR** with a **second** real wallet (confirm it reads the Ark address cleanly).
   - Write down the names of both wallets (e.g. "Phoenix + Noah" or "Zeus + Arké").
2. **Check `3.1 + 3.2` — Part payment, then finish within 15 minutes (2,000 sats):**
   - On `Drill C` (2,000 sats), pay **1,000 sats by Ark** (typing `1000` in your Ark wallet).
   - **Expect (`3.1`):** within ~1–2 minutes the invoice shows pill **Part paid** and *"Part paid: 1,000 of 2,000 sats so far"*.
   - Within **15 minutes**, pay the remaining **1,000 sats by Ark** to the same Ark address.
   - **Expect (`3.2`):** the invoice flips to **Paid** (2,000 sats counted).
3. **Check `4.1–4.3` — Cancelled, then paid anyway (2,000 sats):**
   - Make a new **2,000-sat** invoice (`Drill F`).
   - Press **Copy text** and paste it into your private note **first**.
   - Press **Cancel this invoice** and confirm. **Expect (`4.1`):** pill **Cancelled**.
   - From your Ark wallet, pay the copied Ark address **2,000 sats** anyway.
   - **Expect (`4.2`):** money reaches your wallet; the invoice shows **Cancelled** + **Paid after cancelling** (*"2,000 sats arrived by Ark after it was cancelled. It is in your wallet."*), is **not** counted as paid, appears under **Alerts**, and sends a late-payment phone alert (if enabled).
   - On the invoice, press **Mark handled**. **Expect (`4.3`):** line shows marked handled, stays in "What happened", Alerts item clears, and Home's "Payments that need you" count drops.
4. **Check `5.1` — Paid twice to the same Ark address (4,000 sats):**
   - Make a new **2,000-sat** invoice (`Drill G`) and press **Copy text** into your private note **first**.
   - Pay **2,000 sats by Ark** and wait until it shows **Paid**.
   - Pay **2,000 sats by Ark** a **second time** to the same copied Ark address.
   - **Expect (`5.1`):** invoice shows **Paid** + **Paid again**; only the first 2,000 sats are counted as paid, and the second 2,000 sats appear under **Alerts** and on the invoice. Press **Mark handled**.
5. **Set up Day 2 (`10a + 10d` — create now, pay tomorrow):**
   - Make two **2,000-sat** invoices: **`Drill L1`** and **`Drill L3`**.
   - Press **Copy text** on **both**, paste them into your private note, and note the exact **made at** time (their 24-hour deadline is `made at + 24 hours`). Do **not** pay either today.

#### Day 2 (~5 minutes, right after `made at + 24 hours`)

6. **Check `10a` — Full Ark payment inside the 3-hour late grace window (2,000 sats):**
   - Between **deadline + 5 minutes** and **deadline + 2 hours**, confirm `Drill L1` shows **Expired**, then pay `Drill L1`'s copied Ark address the full **2,000 sats** from your Ark wallet.
   - **Expect (`10a`):** `Drill L1` flips from **Expired** → **Paid** (within ~1–2 minutes) and does **not** go under Alerts.
7. **Check `10d` — Expired Lightning invoice in a real Lightning wallet (0 sats):**
   - Just after `Drill L3`'s 24-hour deadline, paste `Drill L3`'s copied Lightning invoice into a real Lightning wallet and try to pay it.
   - **Expect (`10d`):** the Lightning wallet refuses it as expired and nothing moves (**PASS** — write down what the wallet showed; if a wallet somehow paid it inside 3 h, EBP should handle it like `10a`).
8. **Final quick check (`8.4`) — CSV reconciliation after the drill settles:**
   - Open **Get Paid → Invoices → Download all invoices (CSV)** (plus **Payments CSV** / **Transfers CSV** once swept) and confirm `Drill C` (`paid_sats = 2000`), `Drill F` (`paid_sats = 0`, `late_sats = 2000`), `Drill G` (`paid_sats = 2000`, `late_sats = 2000`), and `Drill L1` (`paid_sats = 2000`) match to the sat.
   - Delete your temporary private note containing copied addresses/invoices, and share which two wallets you used for `1.5` + what your Lightning wallet showed for `10d` so we can record the completed v0.4.0 gate in `INVOICE_DRILL.md` and `MAINNET_RELEASE_STATUS.md`.

