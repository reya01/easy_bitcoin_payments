# 0.3.6-rc1: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.6-rc1: Bull Bitcoin price source & source selection, branded paid receipts & printable invoices, live checkout preview, smoother checkout return, and faster pages with a leaner VPS footprint.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in 0.3.5-rc1.

**No breaking changes for existing `barkd 0.9.0` servers, and no database schema change.** The Update button never goes back to an older version, on purpose. If you ever need to, restore the backup you took before updating (`docs/UPGRADING.md`, "The safety net"). **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release. In the plugin, only the version number changed (`0.3.5-rc1` → `0.3.6-rc1`).

### What is new

- **Bull Bitcoin price source (replacing CoinGecko) and configurable price sources (`EBP_RATES_SOURCES` / `rates_sources`):** thank you to `@RealBusinessCat` for the first outside pull request! Your payment server's default five public price sources are now `mempool`, `blockchain`, `kraken`, `coinbase` and `bullbitcoin` (Bull Bitcoin replaces CoinGecko, which often rate-limits shared VPS IP addresses; Bull Bitcoin quotes USD, EUR, CAD and AUD while the other four cover all seven currencies). You can also pick a custom list with `EBP_RATES_SOURCES` (for example `bullbitcoin,mempool`) or `rates_sources` in `ebp.toml`. At least two sources are required for resiliency; fewer than two, an empty list, an unknown name or a duplicate name stops startup with a plain message.
- **Live Checkout Preview, your brand on your payment server's screens, and auto-shrinking logos up to 500 KB:** on **your payment server → Settings → Your checkout's look**, a live mini checkout card updates as you pick a button colour (with Rust-backed contrast checking and a note if a colour is very light). Your logo and button colour now appear on your payment server's own screens too, the checkout logo is larger (64px tall instead of 40px), and pictures over 500 KB are shrunk automatically in the browser before upload (server limit raised from 200 KB to 500 KB, still checking real PNG/JPEG/WebP bytes).
- **Branded Paid Receipt picture, Duplicate, and Print / Save PDF on Invoices:** on **your payment server → Invoices**, paid invoices build canonical receipt text in Rust and show a branded receipt picture you can copy, save or share (with no customer name or addresses). Every invoice row has a **Duplicate** button for repeat clients and a **Print / Save PDF** button backed by a self-contained Rust printable view (`GET /api/v1/admin/invoices/{id}/print`).
- **Smooth checkout handoff and mobile polish:** after a customer pays in full on the checkout page, a 6-second countdown returns them to **your WooCommerce site** (with a **Stay on this page** button to cancel, and never on overpaid orders so they see the note). Copy buttons highlight with `✓ Copied!`, and a folded **New to paying with Bitcoin? (3 quick steps)** helper sits above Help.
- **No false "large balance" warning on Home when an automatic transfer is upcoming:** receiving a payment over 100,000 sats on a server with automatic transfers set up and healthy no longer flashes a yellow warning while waiting for the next scheduled transfer (or while coins finish an Ark renewal round).
- **Missing Settings row icons fixed:** **Your currency**, **Your checkout's look**, **Use your own address**, and **Get help** on **your payment server → Settings** now show their icons.

### Also changed

- **Faster pages and leaner database on 1–2 GB VPSs:** `GET /api/v1/admin/status` now reads Home's database state in 1 SQLite round-trip instead of 12; embedded dashboard/checkout assets and mascot art send strong SHA-256 `ETag` headers (`304 Not Modified` on repeat loads); SQLite caps its page cache (~4 MiB), disables `mmap`, bounds `-wal` growth to 16 MiB, and tidies the WAL after every 6-hour log sweep and on clean shutdown.
- **Lower idle CPU when wallet notifications are healthy:** while `barkd`'s push notifications are healthy and no invoice is currently open (`pending` or `underpaid`), the payment watcher stretches its safety-net poll interval 3× (e.g. 10s → 30s). Incoming payments still wake it immediately.
- **Stricter `barkd` client (`src/wallet/barkd.rs`) and cleaner module layout ahead of the v0.5 security audit:** removed pre-0.9 `flex::*` JSON fallback guesses now that all endpoints are pinned to `barkd 0.9.0` (malformed wallet responses now fail closed), and split inline test suites and the first-run setup gate out of the four largest Rust files (`settlement.rs`, `setup.rs`, `invoice.rs`, `passkey.rs`) with no behaviour change.
- **Maintenance & docs:** bumped `toml` (`1.2.2+spec-1.1.0` → `1.2.3+spec-1.1.0`), clarified the running-release check wording, and tightened the release-notes checklist.

### Updating

On **your payment server**: Home, **Update**. Read the version and digest the page shows, tick both boxes (backup taken, recovery words still saved), then follow the page. The update checks the release's signature for you before it changes anything, applies exactly the version and digest it showed, and refuses to go to an older version. To run the update by hand from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

Then, on **your WooCommerce site**: Plugins, Add New Plugin, Upload Plugin, choose `ebp-bitcoin-woocommerce.zip`, **Install Now**, then **Replace current with uploaded**. Your settings are kept.

### Known limits (also in `docs/KNOWN_ISSUES.md`)

- Bull Bitcoin quotes USD, EUR, CAD and AUD (the other four default sources quote all seven currencies, so GBP, CHF and JPY still have four sources by default).
- The running-release check can be faked by someone with full control of the server, and it does not show that the code has no bugs.
- The currency on Home is for display. Bookkeeping files keep the currency each payment was made in.
- Estimated values in the bookkeeping files are estimates. Please check them.
- A small difference between what was received and what reached your wallet (a few hundred sats over weeks of use) is explained in `docs/KNOWN_ISSUES.md`.
- Use your own address and Invoices are in testing.
- Emergency withdrawal is lightly tested on real money.
- 0.3.4-rc2 cannot be installed with the Update button from an older version. Use rc3 or later.
- A plain "server error" answer to a send is treated as "not sent" (decided: kept).
- A payment that is one sat over shows as "overpaid" (decided: left as is).
- Release signatures prove this project's release workflow built the files. They do not show that a particular person vouches for them.

## Test sheet (about 20–30 minutes)

On a desktop, with your phone next to you. "Payment server" means your EBP admin page; "WooCommerce site" means your shop. Use small amounts. You are updating from 0.3.5-rc1.

1. **Check & update** (**your payment server → Home → Update**): it offers `0.3.6-rc1`. Press **Start update**, verify version, digest and "signature OK", tick both boxes, and confirm. Home says `0.3.6-rc1`, balance and history are unchanged, and **Check that this server runs the real release** passes.
2. **Price sources** (**your payment server → Home** and logs): confirm a Bitcoin price is shown on Home and the startup log lists the 5 default sources (`mempool.space,blockchain.info,kraken,coinbase,bullbitcoin`). Optionally test `EBP_RATES_SOURCES=bullbitcoin,mempool` (starts and shows a price) and `EBP_RATES_SOURCES=mempool` or `EBP_RATES_SOURCES=nope` (refuses to start with a plain error).
3. **Settings icons & Checkout look** (**your payment server → Settings**): confirm icons appear next to **Your currency**, **Your checkout's look**, **Use your own address**, and **Get help**. Open **Your checkout's look**: pick a colour and confirm the live mini checkout card updates; upload a logo > 500 KB and confirm it shrinks automatically and appears in the top bar of **your payment server** as well as larger (64px) on checkout.
4. **Checkout return & plugin** (**your WooCommerce site**): upload `ebp-bitcoin-woocommerce.zip` and replace the current plugin. Place and pay a small test order: confirm **New to paying with Bitcoin? (3 quick steps)** opens cleanly, copy buttons show `✓ Copied!`, and after full payment the 6-second countdown returns you to **your WooCommerce site** (and **Stay on this page** cancels it if tapped). Home shows the plugin line green (`up to date (0.3.6-rc1)`).
5. **Invoices polish** (**your payment server → Invoices**, if enabled): pay a small invoice, confirm the **Branded Paid Receipt** picture copies/saves cleanly (no customer name or addresses), **Duplicate** pre-fills a new invoice, and **Print / Save PDF** opens a clean printable view.
6. **Large balance warning** (**your payment server → Home**): if your test server holds > 100,000 sats with automatic transfers healthy and upcoming, confirm no false yellow "large balance" warning flashes.
7. **Get help** (**your payment server → Settings → Get help**): doctor report shows `0.3.6-rc1` and all checks OK.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.6-rc1`; update `docs/dev/HANDOFF.md` and `docs/dev/RC_CHECKLIST.md`.
