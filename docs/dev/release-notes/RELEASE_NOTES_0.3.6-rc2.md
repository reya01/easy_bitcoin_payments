# 0.3.6-rc2: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.6-rc2: choose Bitcoin price sources in Settings, styled PDF receipts, 72-hour payout-change warning on Home, cleaner navigation & Settings layout, quieter tiny remainders, and a `serde_json` security update.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in 0.3.6-rc1.

**No breaking changes for existing `barkd 0.9.0` servers, and no database schema change.** The Update button never goes back to an older version, on purpose. If you ever need to, restore the backup you took before updating (`docs/UPGRADING.md`, "The safety net"). **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release. In the plugin, only the version number changed (`0.3.6-rc1` → `0.3.6-rc2`).

### What is new

- **Choose Bitcoin price sources from your phone (`Settings → Your money → Bitcoin price sources`):** pick any 2 or more of the 5 public price sources (`mempool.space`, `blockchain.info`, `Kraken`, `Coinbase`, `Bull Bitcoin`) directly on **your payment server → Settings** without editing config files or restarting. Changes save to SQLite, enforce the 2-source minimum in Rust (`POST /api/v1/admin/price-sources`), and trigger an immediate background price refresh (with a **Use all 5** reset button).
- **Styled printable invoices & Save as PDF:** moved the printable invoice stylesheet to `/assets/invoice-print.css` so it passes the strict Content-Security-Policy (`style-src 'self'`, fixing the unstyled Times New Roman PDF where words ran together), styled the sheet with the warm Easy Bitcoin Payments card look, and formatted timestamps cleanly (`Dec 8, 2026 · 05:03 UTC`).
- **72-hour warning after a payout address change (`Home → Is everything OK?`):** changing your payout address from an earlier address now shows a yellow warning for 72 hours ("Your payout address changed recently") reminding you to verify it in **Settings → Where your money goes** (or pause payments and change your password if it wasn't you).
- **Quieter on tiny (< 330 sat) unrenewable remainders:** removed the yellow Home warning ("X sats on the server are too small to renew") and stopped the coin-expiry phone alert from firing when the entire spendable balance on the server is under 330 sats (the Ark server's minimum to renew). Larger balances still trigger coin-expiry warnings and phone alerts as before.
- **Clearer bottom navigation bar & cleaner layout:** stacked each bottom-bar icon tightly above its label (fixing the wide desktop gap), centered the tabs, and added outlines around each button; moved **Your checkout's look** and **Use your own address (in testing)** out of **Your money** into their own **Look and web address** section on **Settings**; and moved **Weekly wallet check** below **Is everything OK?** on **Home**.

### Also changed

- **Security update:** bumped `serde_json` (`1.0.154` → `1.0.157`) in `Cargo.lock` to address RustSec advisories `RUSTSEC-2026-0649` and `RUSTSEC-2026-0650`.
- **Docs & CI:** documented how this repository is continuously reviewed for security problems in `README.md` and `docs/SECURITY_REVIEW.md`, and moved the CI upgrade test's "last release" baseline to `v0.3.6-rc1`.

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

## Test sheet (about 15–20 minutes)

On a desktop, with your phone next to you. "Payment server" means your EBP admin page; "WooCommerce site" means your shop. Use small amounts. You are updating from 0.3.6-rc1.

1. **Check & update** (**your payment server → Home → Update**): it offers `0.3.6-rc2`. Press **Start update**, verify version, digest and "signature OK", tick both boxes, and confirm. Home says `0.3.6-rc2`, balance and history are unchanged, and **Check that this server runs the real release** passes.
2. **Home layout & bottom nav** (**your payment server → Home**): confirm **Weekly wallet check** sits below **Is everything OK?**, no yellow "too small to renew" warning appears for a sub-330-sat remainder, and the bottom navigation bar shows each icon closely stacked above its label inside an outlined button (both desktop and phone widths).
3. **Settings layout & Bitcoin price sources** (**your payment server → Settings**):
   - Confirm **Your checkout's look** and **Use your own address (in testing)** now appear under **Look and web address** (not under **Your money**).
   - Open **Your money → Bitcoin price sources**: confirm all 5 sources are checked by default, unchecking down to 1 is refused with a plain message, saving 2+ sources (for example `Bull Bitcoin` + `mempool.space`) persists across a page reload and refreshes the Bitcoin price on Home, and **Use all 5** restores all 5.
4. **Styled PDF receipt** (**your payment server → Invoices**): open **Print / Save PDF** on any paid invoice and choose **Save as PDF** — confirm the page and saved PDF show the warm EBP card styling, store logo, green paid hero box, cleanly separated rows, and human-readable UTC timestamps (with the print-instructions banner hidden in the PDF).
5. **WooCommerce plugin** (**your WooCommerce site**): upload `ebp-bitcoin-woocommerce.zip` and replace the current plugin. Confirm Home shows the plugin line green (`up to date (0.3.6-rc2)`).
6. **Get help** (**your payment server → Settings → Get help**): doctor report shows `0.3.6-rc2` and all checks OK.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.6-rc2`; update `docs/dev/HANDOFF.md` and `docs/dev/RC_CHECKLIST.md`.
