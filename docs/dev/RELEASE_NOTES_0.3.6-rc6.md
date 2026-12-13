# 0.3.6-rc6: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.6-rc6: fixes Payment Links form submission in real browsers, simplifies the Home screen for beginners, adds passkey & troubleshooting guidance to Use your own address, and adds a delete confirmation on Invoice Links.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in `0.3.6-rc5`.

**No breaking changes for existing `barkd 0.9.0` servers, and no database schema change (stays at schema `19`).** The Update button never goes back to an older version, on purpose. If you ever need to, restore the backup you took before updating (`docs/UPGRADING.md`, "The safety net"). **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release. In the plugin, only the version number changed (`0.3.6-rc5` → `0.3.6-rc6`).

### What is new

- **Payment Links (`/pay/{slug}`): fixed false "Cross-site payment submissions are not allowed" error in real browsers.** EBP's global `Referrer-Policy: no-referrer` header caused browsers to send `Origin: null` alongside `Sec-Fetch-Site: same-origin` on plain HTML form submissions. `/pay` and `/pay/{slug}` now set `Referrer-Policy: same-origin` (still never leaking `/pay/{slug}` to external sites), and the cross-site guard allows `Origin: null` only when `Sec-Fetch-Site: same-origin` is explicitly present (still blocking cross-site or headerless `Origin: null` POSTs with `403`).
- **Simpler, calmer Home screen for beginners:**
  - **Cleaner balance card:** focuses on your current balance (`Held on your server`), one calm status line (replacing Ark renewal jargon with *"Routine upkeep in progress — it will send automatically once done."*), and a clean divider above **All-time received**. Moved **Sound for new payments** to its own **Browser sound** card on the **Alerts** tab.
  - **Collapsible "Is everything OK?":** collapses to a single green bar (**`✓ All good`** · `Show details (N checks)`) when all checks pass, while automatically expanding whenever any warning, problem, or release check needs your attention.
  - **Fixed & dismissible "Updated to version …" banner:** fixed wording (*"Check below that everything looks good…"*) and added a **Dismiss** button remembered in your browser.
  - **Quieter below the fold:** hides **Needs attention** when empty and folds **Routine upkeep** closed by default (auto-collapsing when you switch tabs).
- **Use your own address: passkey guidance & DNS troubleshooting FAQ:**
  - **Before switching domains (Step 4):** prominent yellow warning reminding you that passkeys from the old address will stop working on the new address and to check that you still have your 6-digit authenticator app or backup codes, plus a confirmation dialog when you have passkeys set up.
  - **When signing in on the new domain:** shows a yellow reminder inside the 2FA step to sign in with your authenticator app code and add a new passkey under **Settings → Two-step sign-in** (automatically disappears once you add a passkey on the new address).
  - **Further help needed (troubleshooting & FAQ):** collapsible plain-English DNS & HTTPS troubleshooting section at the bottom of **Use your own address** that auto-collapses when you switch tabs.
- **Invoices → Invoice Links: confirm before deleting.** Pressing **Delete** on an invoice link now opens EBP's in-page confirmation dialog (**Keep it** / **Delete link**) to prevent accidental deletions; past payments stay in your history.

### Also changed

- **Tests & CI baseline:** added unit and Playwright E2E coverage for `Referrer-Policy: same-origin` + `Origin: null` same-origin form POSTs, Invoice Links delete confirmation, own-domain passkey reminder & DNS FAQ auto-collapse, and the simplified Home layout (`dashboard_states.py`, `payment_cheer.py`, `update_card.py`, `own_address.py`); moved the CI upgrade test's `last release` baseline to `v0.3.6-rc5`.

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

## Test sheet (about 10–15 minutes)

On a desktop, with your phone next to you. "Payment server" means your EBP admin page (now on your own domain); "WooCommerce site" means your shop. Use small amounts. You are updating from `0.3.6-rc5`.

1. **Check & update** (**your payment server → Home → Update**): it offers `0.3.6-rc6`. Press **Start update**, verify version, digest and "signature OK", tick both boxes, and confirm.
2. **Simplified Home screen**:
   - Confirm the **Updated to version 0.3.6-rc6** banner has a **Dismiss** button and hides cleanly when tapped.
   - Confirm the orange balance card looks clean (with **All-time received** below the divider and **Sound for new payments** moved to **Alerts → Browser sound**).
   - Confirm **Is everything OK?** starts collapsed as a single green **`✓ All good · Show details`** bar, expands when clicked, and **Check that this server runs the real release** passes.
   - Confirm **Needs attention** is hidden when empty and **Routine upkeep** starts folded closed.
3. **Payment Links (real browser submit + Enter key + Delete confirmation)**:
   - Open an Invoice Link in your browser, type a small custom amount, press **Enter** (or click a preset), confirm it creates a checkout cleanly with NO `Cross-site payment submissions` error, and pay it.
   - On **Invoices → Invoice Links**, tap **Delete** on a throwaway link and confirm the **Keep it / Delete link** dialog appears before deleting.
4. **Use your own address FAQ & passkey reminder**:
   - Under **Settings → Look and web address → Use your own address**, confirm **Further help needed (troubleshooting & FAQ)** starts collapsed, expands cleanly, and auto-collapses when you switch tabs.
   - If you haven't added a passkey on your new domain yet, sign out and start signing back in to see the yellow passkey reminder on the 2FA screen, then add a new passkey under **Settings → Two-step sign-in** and verify the reminder disappears next time.
5. **WooCommerce plugin & Get help**:
   - Upload `ebp-bitcoin-woocommerce.zip` on **your WooCommerce site**, place 1 small test order, and confirm **Settings → Get help** shows `0.3.6-rc6` and `Database version: 19`.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.6-rc6`; update `docs/dev/HANDOFF.md`, `docs/ROADMAP.md`, and `docs/dev/RC_CHECKLIST.md`.
