# 0.3.9-rc1: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.9-rc1: adds permanent unguessable buyer receipt links (`/r/{token}`), opt-in custom webhook endpoints (`pay_link.paid` / `invoice.*`), Pay Pages copy-paste Website buttons with an optional self-hosted `/assets/embed.js` script, Kani formal verification proofs of the ledger crediting rules, and comprehensive money-core, Emergency Exit, security, UX, host-helper, and WooCommerce plugin hardening.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in `0.3.8-rc1` (including Bark `0.9.1` with native scheduled delegated refreshes).

**Upgrade notes:**
- Includes two additive database migrations (`21` → `23`, adding `buyer_receipts` and `webhook_endpoints` — existing tables and data are untouched). As always, download a fresh encrypted backup first (**Settings → Backups**) before updating.
- **Update the WooCommerce plugin too (`ebp-bitcoin-woocommerce.zip`, `0.3.8-rc1` → `0.3.9-rc1`):** this release includes important WooCommerce security and reliability fixes, not just a version bump.
- **Tightened access controls (for custom scripts or API integrations):**
  - WooCommerce Bearer API keys are now scoped strictly to `source = 'shop'` invoices (they can no longer list, read, export, or cancel owner-only manual/Pay Page invoices, and reserved internal metadata keys are stripped from shop-created invoices). Owner browser sessions keep full visibility.
  - `GET /api/v1/admin/version` now requires an owner browser session instead of accepting a shop API key.
  - Admin password + 2FA (or **Passkey-only** approval when enabled) is now required to add or rotate custom webhook endpoints, save or disable Branta, update/rotate/turn off the WooCommerce shop webhook URL (`PUT /api/v1/stores/webhook`), or rotate the WooCommerce shop API key (`POST /api/v1/stores/rotate-key`).
- **Renamed labels:** *"Passkey-first"* is now **"Passkey-only"**; *"Move my money now"* is now **"Send my money now"**; *"Shop notification log"* is now **"Notification log"**.

### What is new

- **Permanent buyer receipt links (`/r/{token}`):**
  - Once an invoice is `paid` or `overpaid`, EBP lazily mints a 256-bit random capability receipt link (`receipt_url`, shown via a **View / save receipt** button on checkout). Receipts are zero-JavaScript, CSP-safe printable HTML (`Cache-Control: private, no-store`, `X-Robots-Tag: noindex, nofollow`) with zero customer PII or payment addresses, a non-capability `RCPT-…` reference (also shown in dashboard Payments rows), and a friendly HTML page for unavailable or unpaid links.
- **Custom webhook endpoints & signed `pay_link.paid` events (opt-in):**
  - Under **Connect → Paid notifications for your own tools**, merchants can add up to 5 opt-in HTTPS webhook endpoints (separate from WooCommerce) to receive signed `pay_link.paid` / `pay_link.overpaid` (and optional `invoice.paid` / `invoice.overpaid`) events via `X-EBP-Signature` HMAC, SSRF guards, encrypted-at-rest secrets (`SecretBox`), pause/resume/test/rotate/delete controls, and live delivery-log tracking (including **Retry now** on backed-off pending deliveries).
- **Pay Pages copy-paste Website button + optional `/assets/embed.js`:**
  - Every active Pay Page on **Get Paid** now includes a **Website button** drawer with live preview, editable button text, zero-JavaScript plain HTML `<a>` and Markdown snippets, and an optional folded `/assets/embed.js` snippet served from your own EBP server (`Cross-Origin-Resource-Policy: cross-origin`, while all other assets remain `same-origin` and all pages stay `X-Frame-Options: DENY` / `frame-ancestors 'none'`) supporting declarative `data-ebp-pay` buttons and accessible checkout confirmation panels.
- **Formal ledger proofs (Kani in CI):**
  - Added bounded symbolic Kani proofs (`tests/proofs/kani_ledger_model.rs`) verifying single-counting across `payments` and `unmatched_payments`, per-invoice `(invoice_id, txid)` uniqueness, 0-sat Alerts parking, Lightning fee-margin crediting (with a 50% downside floor), and sat conservation.

### Security, money-core, UX & reliability hardening

- **Money core, Emergency Exit & payout safety:**
  - Unilateral **Emergency Exit** now works even when the Ark server is offline (`/wallet/ark-info` returning 404), serializes under the settlement cycle lock, and cleans up orphaned destination state on clear refusals.
  - Activating a new single payout address clears any older active CSV payout-pool entries so sweeps never silently continue to an older wallet; CSV pool changes now queue phone alerts, surface on Home, stage/promote atomically, release reserved addresses on clear offboard refusals, and fail closed if `mark_used` errors.
  - Manual **Send my money now** surfaces clear failure reasons even while other funds are renewing/confirming; `/admin/transfer-outcome` serializes under the settlement lock bound to the verified settlement id; unclear-send history checks exclude already-recorded broadcast sends 1-to-1 with symmetric time windows.
  - Invoice creation wraps address-uniqueness + insert atomically; public checkout and `/i/{id}/rails` use read-only display expiry (never closing a DB row before the watcher credits an in-grace payment), omit expired Lightning BOLT11s, and treat closed-topup `underpaid` invoices as terminal; watcher skips expiring invoices that hit a transient DB save error in the same tick and enforces a 50% downside floor on Lightning fee-margin snapping; accounting exports exclude test invoices in live mode, push UTC date bounds into SQL, and return `X-Ebp-Truncated: true` when capped.
- **Auth, rate limits, backups, setup & external I/O:**
  - Encrypted backup snapshots now scrub deleted 2FA, passkey, recovery-code, and session rows with `PRAGMA secure_delete = ON` + `VACUUM INTO` in an isolated `0700` scratch directory off the SQLite mutex, zeroize mnemonics/entries, and guard restores with a RAII lock.
  - Added pre-body session checks (`signed_in_only`) on `/admin/*`, session-isolated password brake buckets (`session:` vs `anon:`), bounded outermost rate limiters, IPv6-safe shop allowlists (`exact_client_ip`), slot release before long-poll waits, non-cancellable serialized managed-`barkd` mnemonic ceremonies, and Pay Page PoW replay/LAN-check/429-HTML fixes.
  - Webhook outbox now claims per target with 4-way round-robin delivery waves (preventing head-of-line blocking), scopes permanent-4xx fail-fast to custom endpoints (keeping WooCommerce's full retry ladder), and honours numeric `Retry-After`; Branta re-checks `monthly_cap` and key identity per row; own-domain probes bound response reads and block/redact private IPs; price/update/webhook HTTP clients harden proxy, redirect, size, and IPv6-SSRF rules; and large hot-wallet warnings also trigger when no payout address is set.
- **Dashboard, checkout, setup & accessibility polish:**
  - Signing out immediately cancels all background polling/timers and wipes in-memory and DOM secrets; 2FA recovery codes stay visible until "I saved them" (or sign-out); Passkey-only step-up controls initialize on boot and tab switches with passkey-aware focus; request-generation guards stop stale list overwrites; checkout adds bfcache cleanup, `/json` error retry, 44px touch targets, and WCAG contrast (`on_accent`), and stops 1s `aria-live` countdown spam; setup prevents double-submit and `pagehide` secret retention; Pay Page PoW reloads cleanly on bfcache restore.
- **WooCommerce plugin (`0.3.8-rc1` → `0.3.9-rc1`):**
  - Manually cancelled or refunded previously paid orders are never resurrected by the hourly recheck; server-returned `checkout_url` is validated (`/i/<invoice_id>`, scheme/downgrade/credential safety); webhooks and rechecks verify payment-method ownership and `_ebp_invoice_id` matching on expiry; `process_payment` guards already-paid orders and `order-pay`; invoice status is fetched outside the per-order lock before reloading a fresh order; `EBP_Blocks::is_active()` normalizes URLs; HTTP redirects are disabled (`'redirection' => 0`); currency-specific decimals are used; and stale `server_down` admin notices clear on healthy checks.
- **Also changed (scripts, Docker, dependencies & CI):**
  - `Dockerfile` now copies `rust-toolchain.toml` to keep Docker builds pinned to the exact Rust toolchain; Debian base image digest updated (`e67eeea` → `8fc2319`) and Rust dependencies updated (`tokio` 1.55.0, `zeroize` 1.9.2, `tracing` 0.1.45, `tracing-subscriber` 0.3.24).
  - `scripts/start.sh` rejects symlink `.env`, polls `/api/v1/health` inside the container, prints `SETUP CODE:` once healthy, and exits non-zero on crash-loops; `scripts/update.sh` anchors downgrade protection to host-owned `installed-version` + git tag, writes `.env` atomically (`0600`), and rolls back both git ref and `EBP_IMAGE` on startup failure.
  - Host helpers (`update-helper.sh`, `address-helper.sh`, `install-update-helper.sh`, `src/host_helper.rs`) serialize on a shared `.lock`, require single-use root-owned `last-check.json` receipts, verify root ownership and reject symlinks, stage `last-run.log` atomically, disable git hooks/fsmonitor, and restart Caddy/EBP on address-helper rollback.
  - `.github/workflows/release.yml` gates Docker publication and GitHub release creation on artifact + image hygiene checks, verifies release tags are ancestors of `origin/main`, and attaches `IMAGE_DIGEST` atomically.
  - Release hygiene: `.gitignore` and `.dockerignore` now exclude `.env*` variants (`.env.new`, `.env.bak.*`, `.env.[0-9a-f]*`), `backups/`, `updates/`, `bin/`, `dist/`, and `dist-repro*` from the repository and Docker build context.

### Updating

On **your payment server**: first download a fresh backup under **Settings → Backups**. Then open **Home → Update**, read the version and digest shown, tick both boxes (backup taken, recovery words still saved), and confirm. To run the update by hand from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

Then, on **your WooCommerce site**: Plugins, Add New Plugin, Upload Plugin, choose `ebp-bitcoin-woocommerce.zip`, **Install Now**, then **Replace current with uploaded**. Your settings are kept.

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

## Test sheet (about 10–15 minutes)

On a desktop, with your phone next to you. Use small amounts. You are updating from `0.3.8-rc1`.

1. **Take a fresh backup first** (**Settings → Backups → Download backup**).
2. **Check & update** (**Home → Update**): it offers `0.3.9-rc1`. Verify version, digest, and "signature OK", tick both boxes, and confirm.
3. **Verify upgrade & Doctor report**:
   - Open **Settings → Get help** and confirm `0.3.9-rc1`, `Database version: 23`, and all Doctor checks OK.
   - Confirm **"Passkey-only"** wording under **Settings → Safety → Two-step sign-in** and **"Send my money now"** in Settings/Home.
4. **Buyer receipt link & Pay Page Website button**:
   - Open **Get Paid**, expand **Website button** on an active Pay Page, confirm the live preview, HTML/Markdown copy snippets, and folded optional `embed.js` snippet.
   - Make 1 small Pay Page payment; on the paid screen click **View / save receipt** (`/r/{token}`) and confirm the clean printable receipt (`RCPT-…`, no raw invoice ID or customer note) and that `RCPT-…` appears in **Payments**.
5. **Connect step-up auth & custom webhooks (including testing with a Carrd website):**
   - Open **Connect**: confirm the WooCommerce webhook save/rotate/off and API key rotation controls show the admin password + 2FA (or **Passkey-only** approve) step-up inputs.
   - **Test with a Carrd website (Website button + custom webhook):**
     - *Note:* Carrd is a static website builder, so the **Pay Page button** goes on Carrd itself, while the **custom webhook** (`pay_link.paid`) goes to an HTTPS receiver/automation tool you connect alongside Carrd (such as **Zapier** Webhooks, **Make** Custom Webhook, **n8n**, **Pipedream**, a Cloudflare Worker, or a temporary test URL from `https://webhook.site`).
     - **A. Add the payment button to your Carrd site:**
       1. On your EBP server, open **Get Paid**, press **Website button** on an active Pay Page, edit **Button text** if desired, and press **Copy HTML button** (zero JavaScript) — or expand **Optional: checkout panel script (`embed.js`)** and press **Copy panel embed** to test the confirmation panel.
       2. In **Carrd (Pro):** click **+** → **Embed**, set **Type** to `Code` and **Style** to `Inline`, paste the snippet into **Code**, click **Done**, and **Publish** the site *(Carrd does not run embedded scripts inside the editor preview, so test on the live published URL)*.
       3. In **Carrd (Free, without Embed):** click **+** → **Button**, set the button label, paste your Pay Page URL from **Copy link** (`https://YOUR-DOMAIN/pay/<slug>`) into **URL**, and **Publish**. *(This still triggers `pay_link.paid` custom webhooks below — there is no separate "webhook button"; webhooks always fire from your EBP server whenever the Pay Page is paid, regardless of which button sent the buyer there.)*
       4. *(Optional)* Set your Carrd thank-you page URL as the Pay Page's **Return URL** so buyers land back on your Carrd site after paying.
     - **B. Connect the custom webhook (`pay_link.paid`):**
       1. Grab the `https://` webhook URL from your receiver/automation tool (e.g., Zapier/Make/n8n/Pipedream or `https://webhook.site` for a quick live check).
       2. On your EBP server, open **Connect → Paid notifications for your own tools (Pay Pages & custom webhooks)**.
       3. Fill in **Name (for your own list)** (e.g., `Carrd test`), paste the `https://` **Webhook address**, and keep **Pay Page paid (`pay_link.paid`, `pay_link.overpaid`)** ticked.
       4. Enter your admin password + 2FA code (or press **Approve with passkey**), click **Add webhook**, and **Copy** the one-time **Signing secret** (`X-EBP-Signature: t=<unix>, v1=<hmac-sha256>`) into your receiver if it verifies signatures.
       5. Press **Test** on the new endpoint and confirm it shows delivered in both your receiver and the **Notification log** below.
     - **C. End-to-end Carrd payment test:**
       1. Open your published Carrd site, click your Bitcoin button, verify it opens the confirmation panel (if using `embed.js`) and your Pay Page, and pay a small amount.
       2. Confirm your receiver gets a signed `pay_link.paid` POST containing `amount_sats`, `paid_sats`, `fiat_currency`, `fiat_amount`, `pay_link` (`id`, `slug`, `title`), and any optional buyer `note`, and confirm the **Notification log** marks it delivered.
       3. When done testing, press **Pause** or **Delete** on the test webhook endpoint if you only used a temporary test URL.
6. **WooCommerce plugin (`0.3.9-rc1`)**:
   - Upload `ebp-bitcoin-woocommerce.zip` on your WooCommerce site and confirm version `0.3.9-rc1` on the Plugins page.
   - Send a **Test notification** from **Connect**, and run 1 small WooCommerce order + sweep to confirm end-to-end checkout, webhook delivery, and receipt/bookkeeping reconciliation.

## After the tag

- Verify the release (signature, checksums, image digest, build record, artifact & image hygiene) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.9-rc1`.
