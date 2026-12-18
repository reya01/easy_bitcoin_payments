# 0.3.6-rc4: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.6-rc4: zero-CLI own-domain setup on update, automatic visitor return after paying Invoice Links (with optional custom return page), readable Invoice Links form, server-rendered pure-Rust checkout QR codes, strict server-side logo metadata stripping, and compiled Rust host helpers.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in 0.3.6-rc3.

**No breaking changes for existing `barkd 0.9.0` servers. Additive database migration `0019_pay_links_return_url.sql` (schema `18` → `19`) runs automatically on startup.** The Update button never goes back to an older version, on purpose. If you ever need to, restore the backup you took before updating (`docs/UPGRADING.md`, "The safety net"). **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release. In the plugin, only the version number changed (`0.3.6-rc3` → `0.3.6-rc4`).

### What is new

- **Use your own address with zero CLI (`Settings → Look and web address → Use your own address`):** updating from **Home → Update** now automatically installs and refreshes the own-domain helper (`ebp-address-helper`) on systemd servers, including servers originally set up before `v0.3.4-rc1`. Replaced the old `sudo` terminal instructions in Settings with a plain **Go to Home → Update** prompt when the helper isn't active yet, hid the non-working **Serve** button until ready, and fixed styling on Step 4's authenticator code box.
- **Payment Links (`/pay/{slug}`): automatic return after paying + readable form:**
  - After a visitor pays an Invoice Link in full, the checkout page now shows the 6-second return countdown (with a **Stay on this page** button; never auto-redirecting on overpaid payments) and sends them back to `/pay/{slug}`, or to an optional **Return page after paying** web address configured by the owner on that link (validated in Rust to plain `https://`/`http://` URLs with no embedded credentials or control characters).
  - Fixed the **New invoice link** form layout on **Invoices → Invoice Links**: every text box now renders full width with standard styling, helper descriptions sit clearly below each field instead of truncated placeholders, and the nested double card border is gone.
- **Faster checkout with pure-Rust QR codes & server-rendered first paint:** `/i/{id}` now hydrates the store name, amount, sats, mode banner, payment address, and a crisp pure-Rust SVG QR (`GET /i/{id}/qr/{ln|ark}.svg`, zero external crates) directly on first paint for payable invoices (finished/paid/expired/cancelled invoices show plain status text with no scannable QR). Works faster on mobile and even if JavaScript is slow or disabled.
- **Stronger server-side logo privacy & safety (`src/brand.rs`):** every uploaded PNG, JPEG, or WebP logo is now stripped in pure Rust before saving (removing EXIF/GPS, XMP, comments, text chunks, and trailing bytes after the image end marker, and rejecting malformed uploads instead of storing raw bytes).
- **Compiled Rust host helpers (`ebp host-helper`, automatic host install):** moved root-privileged request validation (`parse-update`, `parse-address`), symlink-safe file reads (`O_NOFOLLOW`), atomic `.env` updates, atomic JSON status writes, and the own-domain helper cycle into compiled Rust. On install and every **Home → Update**, `scripts/install-update-helper.sh` copies `/usr/local/bin/ebp` from an unstarted container created from the verified Docker image layer, self-tests it on the host (`ebp host-helper self-test`), and atomically installs it to `updates/bin/ebp` (`root:root 0755`, unmounted from the container), with safe automatic fallback if absent or incompatible.
- **Dashboard formatting & business rules consolidated into Rust (`src/display.rs`):** canonical satoshi formatting, `mempool.space` links, `"Send my money now"` result messages, payout rail labels / minimum explanations, and Home milestone headlines are now computed and unit-tested in Rust and served directly to the dashboard.

### Also changed

- **Testing & CI hardening:** ported the repository safety guards (SQL parameter binding, pinned `barkd` OpenAPI contract, container digest pinning, Render blueprint wallet-disk rules, and PEM/WIF/token secret scanning) into `cargo test` (`tests/repo_safety.rs`, retiring `scripts/secret_scan.py`); added deterministic `fuzz_*` tests and 4 `libFuzzer` targets for logo sanitization, host helpers, QR encoding, display rules, and Payment Links; expanded `cargo-mutants` coverage (`mutants-pr.yml` and `mutants.yml`) to cover those 5 modules; added a real-Docker host-helper extraction & Rust-binary test step to the Ubuntu 24.04 DigitalOcean CI rehearsal; and moved the CI upgrade test's `last release` baseline to `v0.3.6-rc3`.

### Updating

On **your payment server**: Home, **Update**. Read the version and digest the page shows, tick both boxes (backup taken, recovery words still saved), then follow the page. The update checks the release's signature for you before it changes anything, applies exactly the version and digest it showed, and refuses to go to an older version. To run the update by hand from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

Then, on **your WooCommerce site**: Plugins, Add New Plugin, Upload Plugin, choose `ebp-bitcoin-woocommerce.zip`, **Install Now**, then **Replace current with uploaded**. Your settings are kept.

### Known limits (also in `docs/KNOWN_ISSUES.md`)

- Payment links, Use your own address, and Invoices are in testing (each off by default until turned on in Settings).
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

## Test sheet (about 15–20 minutes)

On a desktop, with your phone next to you. "Payment server" means your EBP admin page; "WooCommerce site" means your shop. Use small amounts. You are updating from 0.3.6-rc3.

1. **Check & update** (**your payment server → Home → Update**): it offers `0.3.6-rc4`. Press **Start update**, verify version, digest and "signature OK", tick both boxes, and confirm. Home says `0.3.6-rc4`, balance and history are unchanged, and **Check that this server runs the real release** passes.
2. **Use your own address (zero CLI)** (**your payment server → Settings → Look and web address → Use your own address**):
   - Open the section and confirm it NO LONGER asks you to open a Console or run `sudo ./scripts/install-update-helper.sh` — the helper is ready automatically after the update (if you want to test adding a real custom domain, you can run through the steps directly from the browser).
3. **Invoice Links form & automatic return** (**your payment server → Invoices → Invoice Links**):
   - Confirm the **New invoice link** inputs are full width and every field description sits cleanly below its box.
   - Create a small test link with a **Return page after paying** (or leave it blank to test default return to `/pay/{slug}`), open it, submit it, scan the pure-Rust QR with a Lightning or Ark wallet, pay it, and confirm the 6-second countdown returns you automatically (and **Stay on this page** cancels the redirect if tapped).
   - Reopen the paid `/i/...` link and confirm it shows paid status with no scannable QR code.
4. **Logo upload & WooCommerce plugin**:
   - Under **Settings → Look and web address → Your checkout's look**, re-upload your logo and confirm it saves and displays cleanly on Home and checkout (EXIF/metadata stripped server-side).
   - Place 1 small test order on **your WooCommerce site** (after uploading `ebp-bitcoin-woocommerce.zip`) and confirm Home shows `up to date (0.3.6-rc4)` and the checkout QR scans cleanly.
5. **Get help** (**your payment server → Settings → Get help**): doctor report shows `0.3.6-rc4`, `Database version: 19`, and all checks OK.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.6-rc4`; update `docs/dev/HANDOFF.md`, `docs/ROADMAP.md`, and `docs/dev/RC_CHECKLIST.md`.
