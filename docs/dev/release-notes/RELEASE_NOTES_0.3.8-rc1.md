# 0.3.8-rc1: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.8-rc1: graduates Invoices, Pay Pages, and Use your own address out of testing; adds opt-in Passkey-first sign-in, opt-in Wallet checkmark (Branta Guardrail v2 via the official SDK), mobile native Share buttons, an advanced encrypted CSV on-chain sweep address list, a Connections & privacy panel + plain-English glossary, major security hardening (Argon2id, zeroize, Caddy/container limits, Pay Page anti-spam PoW, reproducible builds), and faster dashboard loading.**

This is a release candidate. Try it with play money first, and with small amounts if you use real money. It contains everything in `0.3.7-rc2` (including Bark `0.9.1` with native scheduled delegated refreshes).

**No breaking changes.** Includes two additive database migrations (`19` → `21`, adding the `branta_outbox` and `payout_address_pool` tables — existing data is untouched). As always, download a fresh encrypted backup first (**Settings → Backups**) before updating. **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release (in the plugin, only the version number changed: `0.3.7-rc2` → `0.3.8-rc1`).

### What is new

- **Invoices, Pay Pages, and Use your own address graduated out of testing:**
  - All three have been proven end to end on mainnet and no longer show *"In testing"* badges. All three remain opt-in switches (off until you turn them on).
- **Passkey-first sign-in & approvals (opt-in):**
  - Under **Settings → Safety → Two-step sign-in (2FA)**, once 2FA and a passkey are set up, you can turn on one-tap passkey sign-in and approvals (fingerprint, face, or device PIN) while keeping password + authenticator app code available as a fallback. Encrypted backup downloads and password changes still ask for your admin password.
- **Mobile native Share buttons on Pay Pages & Invoices:**
  - One-tap **Share** buttons on active Pay Pages, `/pay`, Invoices, and Receipts let you text, WhatsApp, or AirDrop links directly from a phone (with clean clipboard fallback).
- **Opt-in Wallet checkmark (Branta Guardrail v2, official SDK):**
  - Off by default. When enabled in Settings with a Branta API key, payment destinations are registered in the background via the official `branta` Rust SDK (`v4.8.0`) so compatible customer wallets can verify your address before paying — with zero PII, zero changes to Customer Checkout, per-destination monthly safety caps, and atomic claim-before-POST protection against duplicate registrations.
- **Advanced CSV on-chain sweep address list (encrypted at rest):**
  - For owners sweeping on-chain who want fresh addresses per payout, **Settings → Where your money goes** now offers an advanced folded CSV upload. Uploaded addresses are encrypted at rest (`SecretBox` ChaCha20-Poly1305 with AAD), respect the payout safety delay, and automatically fall back to your saved on-chain address once used up (or if decryption/network checks fail).
- **Connections & privacy panel + Plain-English glossary:**
  - **Settings → Get help** now includes a **Connections and privacy** panel listing every outside service configured (price sources, update check, shop notices, phone alerts, Branta) and confirming no other outside services are contacted. Added `docs/GLOSSARY.md` and a built-in **Help** glossary answer.
- **Security, reliability & performance:**
  - **Argon2id** for new admin passwords (OWASP 19 MiB / t=2 / p=1; existing PBKDF2 hashes keep working without a reset), **`zeroize`** to wipe keys/secrets from memory, **`CatchPanicLayer`** + **`governor`** rate limiters, **`Permissions-Policy`** header, Caddy & Docker resource/body limits (`260MiB` uploads / `64KiB` normal), and **progressive browser WebCrypto SHA-256 PoW** on Pay Pages under load (zero WASM binaries, strict CSP, reproducible builds).
  - **Fresh VPS host hardening (`deploy/cloud-init.yaml`):** new DigitalOcean installs now install and enable `ufw` (deny incoming; allow OpenSSH, `80/tcp`, and `443/tcp`), `fail2ban`, and `unattended-upgrades` automatically (applies to fresh cloud-init installs only; existing servers updating in place are unchanged).
  - **Faster dashboard:** throttled session `last_seen` writes to every 5 minutes, shared keep-alive `barkd` HTTP client pool, 5-second cache for Home wallet status (invalidated on sweeps/exits), and stale-while-revalidate tab freshness in the dashboard.
  - **Bug fixes & release hygiene:** keyed checkout QR SVG cache by exact payload so refreshed Lightning invoices never show a stale QR, exempted `/api/v1/health` from the global admin/API rate cap, gated release artifacts & Docker images on automated hygiene checks, and updated stale "multi-arch" labels in `.github/workflows/release.yml` to "amd64" (published images have been `linux/amd64`-only since PR #222; no platform change).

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

On a desktop, with your phone next to you. Use small amounts. You are updating from `0.3.7-rc2`.

1. **Take a fresh backup first** (**Settings → Backups → Download backup**).
2. **Check & update** (**Home → Update**): it offers `0.3.8-rc1`. Verify version, digest, and "signature OK", tick both boxes, and confirm.
3. **Verify upgrade & Doctor report**:
   - Open **Settings → Get help** and confirm `0.3.8-rc1`, `Database version: 21`, and the new **Connections and privacy** panel.
4. **Dashboard snappiness & mobile layout**:
   - Bounce between **Home**, **Payments**, **Get Paid**, **Alerts**, and **Settings** — tabs should switch cleanly and feel noticeably snappier.
   - Confirm **Get Paid** (Invoices & Pay Pages) and **Use your own address** no longer show *"In testing"* badges.
5. **Passkey-first (if using 2FA + passkey)**:
   - Under **Settings → Safety → Two-step sign-in**, toggle **Passkey-first sign-in & approvals** on, sign out, and sign back in with one tap.
6. **Share button & fresh Lightning QR**:
   - On a phone, open an active Pay Page or Invoice and tap **Share** to verify the native share sheet opens.
   - Create a manual invoice, click **Fresh Lightning invoice** once expired/tested, and confirm the QR updates immediately to match the new BOLT11.
7. **WooCommerce plugin**:
   - Upload `ebp-bitcoin-woocommerce.zip` on your WooCommerce site, send a test notification from **Connect**, and run 1 small payment + sweep.

## After the tag

- Verify the release (signature, checksums, image digest, build record, artifact & image hygiene) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.8-rc1`.
