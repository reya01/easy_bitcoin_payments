# 0.3.7-rc2: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.7-rc2: adds the built-in Help tab with plain-English warning explanations, puts the Get Paid tab on by default with Invoices and Pay Pages switches in one place, upgrades shop logos and adds an editable Shop name, brings fun mascot celebration animations for common tasks, and ships important payment, settlement, and security fixes.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in `0.3.7-rc1` (including Bark `0.9.1` with native scheduled delegated refreshes).

**No breaking changes and no database schema change (stays at schema `19`).** As always, download a fresh encrypted backup first (**Settings → Backups**) before updating. **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release (in the plugin, only the version number changed: `0.3.7-rc1` → `0.3.7-rc2`).

### What is new

- **Built-in Help tab & plain-English warning explanations (zero extra RAM, no outside calls):**
  - Added a **Help** tab at the bottom of your payment server with a searchable answer book covering ~35 real beginner questions (updates, backups/restore, recovery words, own domain, checkout banners, payout addresses, renewals, emergency withdrawal, shop connection, WooCommerce plugin, phone alerts, two-step sign-in, Invoices & Pay Pages, shop branding, and more).
  - Every warning on Home now includes a **What does this mean?** link that opens its exact plain-English explanation, numbered steps (always stating whether each step happens on your payment server, your WooCommerce site, your phone, or your hosting company), and a folded **More details** section.
- **Get Paid tab always on & easier Invoices / Pay Pages setup:**
  - The **Get Paid** tab is now always visible in the bottom bar, and the **Invoices** and **Pay Pages** on/off switches moved out of Settings directly onto **Get Paid** so beginners find everything in one place.
- **Larger framed logos & editable Shop name:**
  - Upgraded the Dashboard header to a crisp framed `76px` logo badge with your shop name (and *"Easy Bitcoin Payments"* underneath), upgraded public Pay Pages (`/pay` & `/pay/{slug}`) to center a `96px` framed logo matching Customer Checkout, and added a **Shop name** editor at the top of **Settings → Your checkout's look** that updates Dashboard, Checkout, Pay Pages, and receipts immediately.
- **Fun mascot celebration animations:**
  - Common tasks now trigger playful, non-blocking animations using 7 built-in transparent WebP characters: EBP Logos 1 & 2 zoom across the screen when turning on or creating **Invoices** and **Pay Pages**, Register Cat bounces while golden Bitcoin coins pour out of the drawer when a sweep completes (manual or automatic), Da Boy Bitcoin stomps with exhaust steam on encrypted backups, Judge slams the gavel on payout saves and weekly wallet checks, Dad grills on shop connection tests and brand saves, and Satoshi struts on test payments and test phone alerts. Tap anywhere on a banner to dismiss early; respects `prefers-reduced-motion`.
- **Money-safety, privacy & security fixes:**
  - **Settlement fail-closed:** If `barkd`'s active rounds list cannot be read, automatic sweeps and **Move my money now** now refuse to send and retry in a minute instead of assuming no coins are locked in a round.
  - **Payments blank-ID guard:** Trimmed empty `vtxo_id`/`txid` strings to missing so a blank wallet ID can never occupy the unique index and make a later real payment look like a duplicate.
  - **Pay Pages fiat input guard:** Fiat amount boxes now refuse ambiguous comma thousands separators (like `1,500` on a EUR page) and mismatched currency symbols (`$5` on EUR, `€5` on USD); sats inputs still accept commas (`5,000`).
  - **Cryptography & Doctor privacy:** Replaced the custom constant-time comparison loop with `ring::hmac::verify`, switched session/CSRF/API-key/salt randomness to `OsRng`, fixed stale *"safety cap"* wording on Home's payout line, and extended the Doctor report scrubber to redact bare `host:port` and `ip:port` strings.
  - **Own-domain DNS hint:** Two-part domain endings like `.co.uk` now show the right DNS `Name` (for example `pay` for `pay.myshop.co.uk`).

### Also changed

- Updated dependencies: `rusqlite` `0.44.0` (bundled SQLite `3.55.0`), `serde` `1.0.230`, `tokio` `1.54.2`, `chrono` `0.4.46`, and `caddy:2.11` digest; raised PHP `memory_limit` to `512M` in the WooCommerce E2E CI harness for WooCommerce `11.4+`; moved the CI upgrade baseline to `v0.3.7-rc1`; grouped historical release notes under `docs/dev/release-notes/`.

### Updating

On **your payment server**: first download a fresh backup under **Settings → Backups**. Then open **Home → Update**, read the version and digest shown, tick both boxes (backup taken, recovery words still saved), and confirm. To run the update by hand from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

Then, on **your WooCommerce site**: Plugins, Add New Plugin, Upload Plugin, choose `ebp-bitcoin-woocommerce.zip`, **Install Now**, then **Replace current with uploaded**. Your settings are kept.

### Known limits (also in `docs/KNOWN_ISSUES.md`)

- Invoices, Pay Pages, and Use your own address are in testing (Invoices and Pay Pages are off until turned on in the **Get Paid** tab).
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

On a desktop, with your phone next to you. Use small amounts. You are updating from `0.3.7-rc1`.

1. **Take a fresh backup first** (**Settings → Backups → Download backup**).
2. **Check & update** (**Home → Update**): it offers `0.3.7-rc2`. Verify version, digest, and "signature OK", tick both boxes, and confirm.
3. **Check bottom nav & Help tab on your phone**:
   - Confirm all 7 tabs (`Home`, `Payments`, `Alerts`, `Connect`, `Get Paid`, `Help`, `Settings`) fit cleanly with no sideways scrolling.
   - Open **Help**, search for `backup` and `shop name`, open an answer, and expand **More details**.
4. **Shop name & larger framed logos**:
   - Open **Settings → Your checkout's look**, save your **Shop name** (watch Dad celebrate!), and confirm the framed logo + shop name look sharp on the Dashboard header, a public Pay Page, and Customer Checkout.
5. **Get Paid tab & fun animations**:
   - Open **Get Paid**, toggle **Invoices** or **Pay Pages** on (or create a new Pay Page / invoice) and watch EBP Logos 1 & 2 zoom across!
   - Confirm a Pay Page refuses `1,500` on a fiat page and refuses `$5` on a EUR page.
6. **Payment & sweep (Register Cat!)**:
   - Run 1 small test payment (or WooCommerce order) and let it sweep (or press **Move my money now**): watch Register Cat pour Bitcoin out of the cash drawer, and confirm the funds arrive in your wallet.
7. **WooCommerce plugin & Doctor report**:
   - Upload `ebp-bitcoin-woocommerce.zip` on your WooCommerce site, send a test notification from **Connect**, and confirm **Settings → Get help** shows `0.3.7-rc2` and `Database version: 19`.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.7-rc2`.
