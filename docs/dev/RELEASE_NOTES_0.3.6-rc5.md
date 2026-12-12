# 0.3.6-rc5: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own server before telling anyone else to update.

## Release notes

**Bitcoin checkout, v0.3.6-rc5: security, reliability, and edge-case hardening across checkout, Payment Links, root host helpers, own-domain setup, and logo sanitization (plus an ARM64 Linux `O_NOFOLLOW` fix).**

This is a release candidate focused on security review, bug fixes, and testing after `0.3.6-rc4`. Try it with play money first, and with small amounts if you use real money. It contains everything in `0.3.6-rc4`.

**No breaking changes for existing `barkd 0.9.0` servers, and no database schema change (stays at schema `19`).** The Update button never goes back to an older version, on purpose. If you ever need to, restore the backup you took before updating (`docs/UPGRADING.md`, "The safety net"). **Update the WooCommerce plugin too:** the zip (`ebp-bitcoin-woocommerce.zip`) is attached to this release. In the plugin, only the version number changed (`0.3.6-rc4` → `0.3.6-rc5`).

### What is new

- **Checkout, Payment Links & rate-limiting hardening:**
  - Pressing **Enter** inside a Payment Link's custom-amount box now submits the custom amount you typed instead of accidentally picking the first preset button.
  - Payment Link creation now runs the open-invoice cap check and insert inside a single database transaction, counts `underpaid` invoices toward the cap, enforces satoshi min/max bounds, verifies the cached price quote currency matches the link, returns a clean HTML message on `429 Too Many Requests`, and blocks cross-site POSTs before touching rate-limit counters.
  - Hardened `return_url` checking with standard URL parsing (rejecting backslashes, embedded credentials, and non-`http(s)` links), added `Cache-Control: no-cache` on `/i/{id}`, stopped already-finished invoices from holding long-poll connections or flashing hidden QR boxes, grouped IPv6 rate-limit buckets by `/64` prefix (and matched IPv4-mapped IPv6 addresses to IPv4), added checked bit-length math in the pure-Rust QR encoder, and required an exact on-chain prefix when building `mempool.space` links.
- **Root host helper & script hardening (`ebp host-helper` + host scripts):**
  - `.env` updates are now batched atomically at mode `0600` (preserving untouched lines byte-for-byte) and automatically rolled back if Docker Compose fails to restart after a domain change.
  - Hardened root scripts (`address-helper.sh`, `update-helper.sh`, `extract-host-helper.sh`, `install-update-helper.sh`, `start.sh`) with blocking `flock -w` locks, atomic `address-last-run.log` writes, directory-safe request cleanup, `0600` temp files, multiline domain/IP injection protection, strict prerelease version checks, and stricter root/mode/parent-directory + `self-test` verification before executing the host helper binary (removing the `$PWD/ebp` fallback).
  - Fixed the Linux `aarch64`/`arm` `O_NOFOLLOW` constant in `src/host_helper.rs` (`0o100000 | 0o4000`) so symlink-safe file opens work cleanly on ARM/ARM64 Linux as well as `amd64`.
- **Use your own address (own-domain state machine) hardening:**
  - If the host helper reports a failed run, the server now automatically unwinds a stuck pending step instead of staying stuck waiting.
  - You can re-check a domain cleanly from `Retired`, `/check` is blocked while serving is actively changing, `make_main` / `go_back` check upfront that the host helper is active, canceling during `ServeRequested` cleans up properly, concurrent requests are re-checked after async waits, and DNS hints now show `@` for root domains and the full subdomain prefix for multi-level subdomains.
- **Stricter pure-Rust logo sanitizer (`src/brand.rs`):**
  - Uploaded PNG, JPEG, and WebP logos are now checked against strict chunk/marker allowlists with pure-Rust IEEE CRC-32 verification for PNGs. Embedded ICC color profiles (`iCCP` / `ICCP`), thumbnails inside JPEG `APP0`, metadata/comment chunks, and unknown/trailing bytes are stripped, and malformed, zero-dimension, or CRC-broken uploads are rejected cleanly instead of stored.

### Also changed

- **Expanded tests & CI baseline:** added regression tests across `tests/api_flows.rs`, `src/pay_links.rs`, `src/ratelimit.rs`, `src/host_helper.rs`, `src/own_domain.rs`, `src/brand.rs`, and the shell helper suites (`scripts/test_address_helper.sh`, `scripts/test_update_helper.sh`, `scripts/test_start_https.sh`), and moved the CI upgrade test's `last release` baseline to `v0.3.6-rc4`.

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

On a desktop, with your phone next to you. "Payment server" means your EBP admin page; "WooCommerce site" means your shop. Use small amounts. You are updating from `0.3.6-rc4`.

1. **Check & update** (**your payment server → Home → Update**): it offers `0.3.6-rc5`. Press **Start update**, verify version, digest and "signature OK", tick both boxes, and confirm. Home says `0.3.6-rc5`, balance and history are unchanged, and **Check that this server runs the real release** passes.
2. **Payment Links custom amount & Enter key** (**your payment server → Invoices → Invoice Links**):
   - Open an Invoice Link that has both preset buttons and a custom-amount box, type a small custom amount, and press **Enter** on your keyboard (without clicking any button). Confirm the checkout opens for the exact custom amount you typed (not preset #1).
   - Pay it with Lightning or Ark, confirm the 6-second return countdown brings you back cleanly, then reopen the paid `/i/...` page and confirm it shows paid status with no scannable QR code.
3. **Logo upload sanitizer** (**your payment server → Settings → Look and web address → Your checkout's look**):
   - Re-upload your real PNG/JPEG/WebP logo and confirm it saves cleanly and shows on both Home and checkout.
4. **Use your own address check** (**your payment server → Settings → Look and web address → Use your own address**):
   - Open the section and confirm the helper shows ready (no CLI prompt) and DNS hints look accurate if you test checking a domain.
5. **WooCommerce plugin & Get help**:
   - Upload `ebp-bitcoin-woocommerce.zip` on **your WooCommerce site**, place 1 small test order, and confirm Home shows `up to date (0.3.6-rc5)`.
   - Open **your payment server → Settings → Get help** and confirm the doctor report shows `0.3.6-rc5`, `Database version: 19`, and all checks OK.

## After the tag

- Verify the release (signature, checksums, image digest, build record) and rebuild the download in CI.
- Move the CI `last release` baseline (`.github/workflows/ci.yml`) to `v0.3.6-rc5`; update `docs/dev/HANDOFF.md`, `docs/ROADMAP.md`, and `docs/dev/RC_CHECKLIST.md`.
