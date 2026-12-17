# 0.3.7-rc1: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.7-rc1: upgrades the wallet to Bark `0.9.1` with automatic scheduled delegated refreshes, retires EBP's hand-rolled renewal logic and simplifies phone alerts, introduces Pay Pages with two-decimal fiat formatting and smart `https://` return links, enlarges the checkout shop logo, and ships major speed and security hardening.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in `0.3.6-rc6`.

**Important before updating: download a fresh encrypted backup first (`Settings → Backups`).** EBP's own database has no schema change (stays at schema `19`), and there are no breaking changes to your settings or URLs, **but `barkd 0.9.1` runs one-way SQLite migrations on its internal wallet folder**. The Update button never goes back to an older version, on purpose — if you ever need to roll back, restore the pre-upgrade encrypted backup (`docs/UPGRADING.md`, "The safety net"). **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release. In the plugin, only the version number changed (`0.3.6-rc6` → `0.3.7-rc1`).

### What is new

- **Bark `0.9.1` wallet upgrade & native scheduled delegated refreshes:**
  - `barkd 0.9.1` now automatically schedules a delegated refresh for every spendable coin the moment it arrives (so coins stay protected even if your server goes offline) while still self-signing refreshes trustlessly whenever your server is online.
  - Also brings Bark `0.9.1` security and Lightning reliability fixes (forfeit persistence in delegated rounds, repeated HTLC protection, faster mailbox reconnection, and +2 CLTV block claim margin on Lightning receives).
  - Retired ~1,390 lines of EBP's custom coin-renewal scheduler and state machine, keeping sweeps fast and unblocked on future-scheduled coins (`delegated-pending`), cleanly closing any pre-`0.3.7` waiting renewal rows on upgrade, and simplifying **coins expiring** phone alerts to only fire when a coin is genuinely unscheduled under 12 hours or still un-renewed under 4 hours.
- **Pay Pages & adaptive Get Paid tab:**
  - Renamed **Invoice Links** to **Pay Pages** (*"Shareable pages for tips, donations, or fixed prices on your own web address"*) with one-tap **Copy link**, **Open**, **Pause**, and **Delete**, 3 starter templates (**Tip / Coffee**, **Donation**, **Fixed price**), auto-filled page addresses, and two-decimal fiat display (`USD 1.00`, `USD 2.50`, etc.). All existing `/pay/...` links keep working unchanged.
  - Typing a plain return address like `yoursite.com/thanks` now adds `https://` automatically.
  - The bottom tab adapts automatically to what you turned on in Settings (**Pay Pages**, **Invoices**, or **Get Paid** when both are on).
- **Cleaner checkout, Pay Pages & dashboard sad-path polish:**
  - Shop logos on customer checkout now display larger (`112px`) in a crisp framed card centered above your shop name and amount; overpaid checkouts now also gently auto-return after 10 seconds (with a **Stay on this page** button), and 404/offline checkouts hide the empty QR card cleanly.
  - Paused, missing, or disabled Pay Pages now show a friendly branded notice page instead of raw JSON; Pay Page amount boxes accept `$5`, `€10.50`, `5,000`, and `.50` (safely refusing ambiguous `10,50` and fractional `JPY`); starter templates adapt automatically for `SATS` and `JPY`; and the dashboard list shows two decimal places for fiat amounts.
  - Fixed upgrade-safety and error recovery across the dashboard: legacy pre-`0.3.7` failed renewal rows never cause a permanent Home alarm, sign-in rate-limit/server errors keep their real message instead of blaming your password, **Use your own address** calculates `@` for root domains and strips `https://`, and Alerts / Phone alerts / Backups / Update recover cleanly from errors.
  - **Weekly wallet check** stays hidden on Home until a check is actually due; own-domain WooCommerce reminder also tells you to run **Connect → Send a test notification**.
- **Faster & stronger under the hood:**
  - Switched admin/backup PBKDF2 hashing to `ring::pbkdf2::derive` (~4–5× faster sign-ins and backups with the same 600,000 iterations and identical hashes) and parallelized Home/Doctor wallet status calls via `tokio::join!`.
  - Red-team hardening: refused id-less payment events in `record_payment`/`record_unmatched`, pinned `X-Forwarded-For {remote_host}` in Caddy, sharded rate-limiter overflow across 1,024 per-process hash buckets, rejected port `0` return URLs, and added new deterministic fuzz and mutation tests.

### Also changed

- **CI speed:** parallelized pull-request checks and mocked Playwright E2E shards (~3.5–4× faster CI with zero loss of test coverage); updated `fake_barkd.py` to emit `barkd 0.9.1` `delegated-pending` rounds and `ArkInfo` limits; moved the CI upgrade baseline to `v0.3.6-rc6`.

### Updating

On **your payment server**: first download a fresh backup under **Settings → Backups**. Then open **Home → Update**, read the version and digest shown, tick both boxes (backup taken, recovery words still saved), and confirm. To run the update by hand from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

Then, on **your WooCommerce site**: Plugins, Add New Plugin, Upload Plugin, choose `ebp-bitcoin-woocommerce.zip`, **Install Now**, then **Replace current with uploaded**. Your settings are kept.

### Known limits (also in `docs/KNOWN_ISSUES.md`)

- Pay Pages, Use your own address, and Invoices are in testing (each off by default until turned on in Settings).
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

## Test sheet (about 10–15 minutes)

On a desktop, with your phone next to you. Use small amounts. You are updating from `0.3.6-rc6`.

1. **Take a fresh backup first** (**Settings → Backups → Download backup**) because `barkd 0.9.1` migrates the wallet SQLite database one-way.
2. **Check & update** (**Home → Update**): it offers `0.3.7-rc1`. Verify version, digest, and "signature OK", tick both boxes, and confirm.
3. **Verify Bark `0.9.1` & zero false locking**:
   - Confirm Home loads quickly, shows **Is everything OK?** green, and does **not** falsely say your balance is "in routine upkeep" when idle.
   - Confirm **Weekly wallet check** is hidden (unless due).
4. **Test payments & automatic sweep**:
   - Place 1 small Lightning order and 1 small Ark order (or pay a Pay Page).
   - Confirm payments arrive promptly, the checkout logo looks clean and centered, and the automatic sweep (or **Move my money now**) sends funds immediately without claiming coins are locked in a renewal round.
5. **Pay Pages & Get Paid tab**:
   - Open **Pay Pages** / **Get Paid**, confirm preset and fixed-price amounts show two decimal places (`USD 1.00`, etc.), and confirm entering a return page without `https://` saves cleanly.
6. **WooCommerce plugin & Doctor report**:
   - Upload `ebp-bitcoin-woocommerce.zip` on your WooCommerce site, send a test notification from **Connect**, and confirm **Settings → Get help** shows `0.3.7-rc1` and `Database version: 19`.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.7-rc1`; update `docs/dev/HANDOFF.md`, `docs/ROADMAP.md`, and `docs/dev/RC_CHECKLIST.md`.
