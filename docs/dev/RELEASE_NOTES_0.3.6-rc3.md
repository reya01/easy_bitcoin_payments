# 0.3.6-rc3: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.6-rc3: opt-in public Payment Links (`/pay`), collapsible Manual Invoices & Invoice Links on the Invoices tab, 5-per-page pagination on Payments and Manual Invoices, dedicated "Send my money now" row in Settings, and calmer phone alerts.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in 0.3.6-rc2.

**No breaking changes for existing `barkd 0.9.0` servers. Additive database migration `0018_pay_links.sql` (schema `17` → `18`) runs automatically on startup.** The Update button never goes back to an older version, on purpose. If you ever need to, restore the backup you took before updating (`docs/UPGRADING.md`, "The safety net"). **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release. In the plugin, only the version number changed (`0.3.6-rc2` → `0.3.6-rc3`).

### What is new

- **Opt-in public Payment Links (`/pay` and `/pay/{slug}`, in testing):** turn on **Payment links (in testing)** under **Settings → Your money**, then manage your links on the **Invoices** tab under **Invoice Links**. Create fixed-price, preset-button, or choose-your-amount links to drop into any website, button, email, or bio without needing WooCommerce or a backend. Every visitor click creates a fresh single-use Lightning/Ark checkout (15-minute expiry, zero JavaScript on `/pay`, strict CSP via `/assets/pay.css`, cross-site POST blocking, all validation and money logic in Rust, protected by `5/min` + `20/hr` per-IP limits, a `30/min` global cap, and a `100`-open-invoice cap). Off by default (`/pay` returns `404` until turned on).
- **Cleaner Invoices tab & 5-per-page pagination:** the **Invoices** tab now separates **Manual Invoices** and **Invoice Links** into two collapsible sections (both start closed, and each only appears if opted in under Settings). Both **Invoices → Manual Invoices** and the **Payments** tab now show 5 items per page with **← Newer / Older →** page controls.
- **Stop false "Some coins are close to expiring" phone alerts after updates & Lightning orders:** capped the coin-expiry alert window at 12 hours (so brand-new ~24h–72h Lightning VTXOs never start inside the warning zone), added a 20-minute grace period (4 settlement cycles) before alerting your phone, and stopped temporary startup restarts from overwriting the saved Ark renewal window with the 7-day fallback.
- **Unified payment & invoice phone alerts (`Alerts → Tell me about payments and invoices`):** paid manual invoices no longer fire a separate immediate `"An invoice was paid"` phone ping — both shop orders and paid invoices now follow your chosen frequency (**Once a day**, **Every payment or invoice**, or **Not at all**). Late payments after an invoice expires still alert immediately.
- **Dedicated "Send my money now" row in Settings:** moved **Send my money now** out of **When to send my money** into its own top-level row right below it under **Settings → Your money**.
- **Clearer checkout FAQ heading:** renamed the folded **Help** section on customer checkout to **Bitcoin Payments Common Questions** so it stands apart from **New to paying with Bitcoin? (3 quick steps)** right above it.

### Also changed

- **CI & docs:** moved the CI upgrade test's "last release" baseline to `v0.3.6-rc2` and updated `docs/dev/HANDOFF.md`, `docs/ROADMAP.md`, and `docs/dev/RC_CHECKLIST.md`.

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

On a desktop, with your phone next to you. "Payment server" means your EBP admin page; "WooCommerce site" means your shop. Use small amounts. You are updating from 0.3.6-rc2.

1. **Check & update** (**your payment server → Home → Update**): it offers `0.3.6-rc3`. Press **Start update**, verify version, digest and "signature OK", tick both boxes, and confirm. Home says `0.3.6-rc3`, balance and history are unchanged, **Check that this server runs the real release** passes, and no false "Some coins are close to expiring" phone alert fires.
2. **Settings & Payments pagination** (**your payment server**):
   - Under **Settings → Your money**, confirm **Send my money now** has its own row right below **When to send my money**, and **Payment links (in testing)** is off by default (`/pay` returns `404`).
   - On **Payments**, confirm only the 5 newest payments show on page 1 with **← Newer / Older →** controls.
3. **Payment Links (`/pay`) & Invoices tab** (**your payment server → Settings → Payment links (in testing)**):
   - Turn **Payment links** on, then open the **Invoices** tab: confirm **Manual Invoices** (5-per-page pagination) and **Invoice Links** both start folded.
   - Open **Invoice Links**, create a small fixed-price link (e.g. `test-tip`, `1000` sats), open `/pay/test-tip` in a new tab, submit it, confirm it redirects to `/i/...` with **Bitcoin Payments Common Questions** below the 3 quick steps, pay it with Lightning or Ark, and confirm it lands on Home and sweeps cleanly.
   - Confirm pausing the link makes `/pay/test-tip` return `404` and deleting removes it while keeping the paid record.
4. **Alerts & WooCommerce plugin** (**your payment server → Alerts** and **your WooCommerce site**):
   - Confirm **Alerts** reads **Tell me about payments and invoices** and paying a manual invoice does not fire an extra immediate ping when set to **Once a day**.
   - Upload `ebp-bitcoin-woocommerce.zip` on **your WooCommerce site** and confirm Home shows `up to date (0.3.6-rc3)`.
5. **Get help** (**your payment server → Settings → Get help**): doctor report shows `0.3.6-rc3`, `Database version: 18`, and all checks OK.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.6-rc3`; update `docs/dev/HANDOFF.md`, `docs/ROADMAP.md`, and `docs/dev/RC_CHECKLIST.md`.
