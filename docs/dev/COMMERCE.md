# Sovereign commerce: making WooCommerce optional (planned)

**Status: Stage 1 (v0.5) is built in code (awaiting its mainnet gate); Stages 2–4 remain planned
for after 1.0. Nothing here is a promise of dates.**
This is the "after 1.0" commerce track in [ROADMAP.md](../ROADMAP.md). Each stage is a gate
someone can run, in the same way as the stages before 1.0.

## The idea

Today EBP needs either WooCommerce (WordPress, PHP, a second server to look after) or a
manual invoice to get paid. Both work. But a shop owner who only wants to sell a few things
pays for that with a website that is easy to break into, and someone who only wants a pay
button has to use a payment company or paste a payment link by hand.

Pay Pages and invoices already work without any shop software. This track grows them, one
stage at a time, until a beginner can:

1. put a "Pay with Bitcoin" button on any website or profile (v0.5 and v1.1);
2. sell a file, an ebook, software or a license key directly from EBP (v1.2);
3. run a small physical-goods shop from EBP alone (v1.3).

Only then do we look at Shopify, payouts and hosts again. In-person counter POS comes after
Shopify. The aim is not to replace an accountant's software or a full storefront platform;
it is to make the common small-shop case need nothing else.

## What already exists (checked in the code, 24 December 2026)

- **Pay Pages & Website button** (`src/pay_links.rs`, `src/routes/pay_links.rs`, `assets/embed.js`,
  `src/routes/page_assets.rs`, migration 0018): opt-in public `/pay` and `/pay/{slug}` pages,
  fresh single-use invoices with a 15-minute expiry, strict per-IP, per-link and global caps,
  WebCrypto SHA-256 PoW, optional return page, copy-paste HTML/Markdown buttons, and an optional
  self-hosted display-only `/assets/embed.js` script.
- **Hosted checkout** `/i/{id}` with `/i/{id}/json`, `/i/{id}/status`, and backwards-compatible
  `/i/{id}/rails`; Lightning and Ark, live status, return to the shop link.
- **Signed webhook outbox & custom webhook endpoints** (`src/webhook_outbox.rs`,
  `src/webhook_endpoints.rs`, `src/routes/webhook_endpoints.rs`): `X-EBP-Signature`, 5-minute
  replay window, idempotency key, durable retries, pause/resume, and a Resend button for both the
  shop webhook and up to five opt-in custom HTTPS endpoints (including `pay_link.paid`; adding or
  rotating a custom endpoint requires admin password + 2FA / passkey step-up behind the password
  brake). Shop API keys are scoped to `source = 'shop'` invoices only. Receivers verify the
  signature, then ask the server (`GET /api/v1/invoices/{id}`) before acting.
- **Permanent buyer receipt links** (`src/receipts.rs`, `src/routes/checkout.rs`): 256-bit
  OS-random `/r/{token}` capability links shown after payment with no buyer account or admin
  sign-in, showing a non-capability `RCPT-…` reference (or manual invoice number) and no buyer
  notes or PII.
- **Secrets at rest** (`src/secrets.rs`, `SecretBox`, `EBP_KEY_ENCRYPTION_KEY`): ChaCha20-Poly1305
  with its own key or generated key file, used by webhook, TOTP, Branta, receipt-token and
  payout-pool secrets.
- **Encrypted CSV pool** (`src/payout_pool.rs`, migration 0021): CSV upload, per-row encryption
  with bound AAD, fail-closed decryption and atomic claim. The same pattern fits license codes.
- **Receipts and exports**: the CSP-safe print/PDF receipt and QuickBooks/Xero/monthly CSVs.
- **Retention and backup** (`src/retention.rs`, `src/backup.rs`): a place for short retention
  windows and one encrypted backup file (with SQLite free-page scrubbing).

## Rules every stage keeps

- **Money code is Rust, in `src/`.** JavaScript only displays and asks "are you sure?". The
  server computes every price, total, stock count, shipping charge and sats conversion from
  its own database and rates. Nothing the browser sends is trusted as a price.
- **No buyer accounts or passwords.** An unguessable link is the credential. Links come from
  the OS random source, are looked up by hash (with a `SecretBox`-encrypted copy stored when
  redisplay to the checkout page or owner is needed), and require no email by default.
- **No outside scripts, fonts, trackers or CDNs.** Any optional embed script is served by the
  merchant's own EBP server, with a strict CSP. Optional buyer email and outside services
  stay strictly opt-in and off by default.
- **Opt-in and additive.** Every stage is off until the owner turns it on. Migrations only add
  tables or columns with defaults. Existing backups, settings and APIs keep working across 1.x.
- **Small till stays small.** Every rail still sweeps to the owner's own wallet. The server
  never starts holding more money than before.
- **Privacy by design.** Personal data is encrypted at rest, never logged, never put in a
  doctor report or export the owner did not ask for, and deleted after a short, stated time.
- **Every money rule is tested.** New modules are added to `scripts/money_code_files.txt`
  with unit, property or simulator, fuzz and mutant tests; arithmetic and status rules get a
  Kani proof statement where one fits. CI stays the judge.

## Stage 1 (v0.5): a Pay Page button for any website (built; awaiting mainnet gate)

This is the smaller "signed paid event" already listed in v0.5, grown by the bits that need
no new money rules.

- **Copy-paste button (built).** Every Pay Page card in the Get Paid tab shows a plain HTML link
  and Markdown snippet:
  `<a href="https://pay.example.com/pay/coffee">Pay with Bitcoin</a>`. Works in any static
  site, Carrd, Ghost, Webflow, Squarespace, Substack, Linktree, email signature or chat, with
  no JavaScript at all.
- **Optional self-hosted embed script (built).** `/assets/embed.js` (no dependencies, display only,
  `Cross-Origin-Resource-Policy: cross-origin` scoped solely to `embed.js` while keeping
  `X-Frame-Options: DENY` and `frame-ancestors 'none'` on every EBP page): supports declarative
  `data-ebp-pay="<slug>"` buttons and an optional `data-ebp-mode="panel"` verified-origin handoff
  dialog that opens `/pay/{slug}` in a new tab (`noopener noreferrer`).
- **Signed `pay_link.paid` event (built)** on the existing outbox (`payment received` and
  `pay page` metadata) through opt-in custom HTTPS webhook endpoints, using the same signature,
  replay window, idempotency key, retries and Resend button. A receiver verifies the signature,
  dedupes, and reads the invoice before doing anything. No new signing scheme.
- **Buyer receipt link (built)** shown after payment on `/i/{id}`: an unguessable `/r/{token}`
  capability link that opens the receipt view with no admin sign-in and no customer data.

*Gate:* a real website sells through the copy-paste button on mainnet; the signed event is
verified by an outside receiver; the receipt opens on a phone without signing in; upgrade
from the previous release keeps all data.

## Stage 2 (Tier A, planned — candidate to pull forward ahead of v1.1): Rich Pay Pages

The Stripe Payment Links / single-page micro-store step — still with zero buyer accounts, zero customer PII, zero cart complexity, and zero breaking changes. Every existing Pay Page, checkout, backup, and API stays untouched.

- **Additive migration (`migrations/0024_pay_links_rich.sql`):**
  - Add columns with safe defaults to `pay_links`: `allow_quantity INTEGER NOT NULL DEFAULT 0`, `max_quantity INTEGER NOT NULL DEFAULT 10`, `stock_limit INTEGER`, `sold_count INTEGER NOT NULL DEFAULT 0`, and `closes_at INTEGER`.
  - Store optional item photos in a separate `pay_link_images(link_id TEXT PRIMARY KEY REFERENCES pay_links(id) ON DELETE CASCADE, mime TEXT NOT NULL, bytes BLOB NOT NULL, version TEXT NOT NULL)` table so normal `pay_links` queries stay lean and backup size stays bounded.
- **Server-authoritative quantity math (`src/pay_links.rs`):**
  - Extend `resolve_charge` with `submitted_qty: Option<u32>`. Quantity is honoured **only** when `fixed_amount.is_some() && allow_quantity` (clamped in Rust to `1..=max_quantity`, hard upper bound `50`); otherwise forced to `1`.
  - Multiply in Rust with checked arithmetic (`unit_minor * qty` before `fiat_to_sats`, or `checked_mul` for sats), still enforcing `MIN_AMOUNT_SATS`, `max_sats`, and `server_max_sats`.
  - Record `pay_link_qty` in `invoices.metadata_json` (stripped from shop API creates like other reserved keys), include additive `"quantity"` in `pay_link.paid` / `pay_link.overpaid` webhook payloads, and show `× N` on `/r/{token}` receipts when `qty > 1`.
- **Spam-proof atomic stock cap & close date (`src/pay_links.rs`, `src/watcher.rs`):**
  - `POST /pay/{slug}` refuses new invoices when `closes_at <= now` or `sold_count + qty > stock_limit` (plain message: *"Sold out"*, *"Only N left"*, or *"Sales closed"*).
  - Stock is **never** reserved on `pending` (so unpaid spam cannot lock out buyers); `sold_count` increments atomically in the watcher's SQLite transaction when an invoice first transitions to `paid` or `overpaid`.
  - If two buyers simultaneously pay for the last unit, both payments still credit and sweep safely (never lose money), and `new_sold_count > stock_limit` raises an **Alerts** item (*"Pay Page oversold — contact buyer or restock"*).
- **Item photos (`src/brand.rs`, `src/routes/pay_links.rs`):**
  - Reuse `brand::sanitize_logo` (decode/re-encode PNG/JPEG/WebP, strip EXIF, per-image byte cap e.g. `<= 250 KB`, browser auto-shrink on upload).
  - Serve at `GET /pay/{slug}/image?v=<version>` with magic-byte `Content-Type`, `X-Content-Type-Options: nosniff`, and `Cross-Origin-Resource-Policy: same-origin`.
- **Mini-store UI (`assets/pay.css`, `assets/dashboard.js`):**
  - Upgrade `/pay` into a responsive catalog card grid showing optional thumbnails, prices, and availability pills (`"3 left"`, `"Sold out"`, `"Closed"`).
  - Show optional photo, quantity stepper, and sold-out/closed states on `/pay/{slug}`.
  - Add a folded *"Store item options (optional)"* section in **Get Paid → Pay Pages** with photo picker, quantity toggle, stock limit (with live `sold / limit` counter and restock adjustment), and close date.
- **2-PR rollout & tests:**
  - **PR 1 (data + Rust money/stock rules):** migration `0024`, `resolve_charge` quantity math, atomic `sold_count` + oversell alert, webhook/receipt quantity fields, unit + property tests on quantity/stock overflow, concurrent 300-request stock-cap test, and mutant/Kani coverage.
  - **PR 2 (photos + mini-store UI):** `pay_link_images` route + upload, `/pay` grid & `/pay/{slug}` quantity/sold-out views, dashboard controls, mocked & desktop/phone E2E, and backup/restore round-trip test.

*Gate:* a real capped product sells on mainnet without overselling; concurrent test passes; the totals appear correctly in the accounting exports; upgrade and restore drills pass.

## Stage 3 (v1.2): Digital goods (the "Sovereign Gumroad" idea)

Selling a file or a code with no platform taking a cut.

- **File delivery.** The owner uploads a file on the Pay Page in the dashboard (photo too,
  reusing the brand image rules). Files are stored encrypted at rest with `SecretBox`, outside
  the static web folder, and size-capped by Caddy and by Rust. After `paid` or `overpaid`, the
  paid page shows a download link: a random token, stored only as a hash, valid for a set
  number of hours and downloads (for example 72 hours / 5 downloads). The owner can revoke.
- **License and voucher pools.** Upload a CSV of codes; rows are encrypted with per-row AAD
  like the payout-address pool. A paid order claims exactly one code atomically and shows it
  once. Fail-closed on decryption errors; no code is ever shown twice or logged.
- **Safe serving.** Downloads always leave as `Content-Disposition: attachment` with
  `X-Content-Type-Options: nosniff` and a sandbox CSP, from their own route, so an uploaded
  file can never become a page on the EBP origin.
- **Backups stay small by default.** Product files are optional in the encrypted backup file
  and their state is stated in the backup summary, so the phone backup stays quick.

*Gate:* real-money file and license purchases on mainnet; concurrent buyers can never claim
the same code; upload/download path-traversal and XSS fuzz tests pass; backup and restore
keep the product; a revoked link stops working at once.

## Stage 4 (v1.3): Micro-store, physical goods without WordPress

A small roaster, publisher, honey farm or printer can sell from EBP alone.

- **Catalog and cart.** Products with a photo, description, price, simple variants (for
  example size or weight), stock and parcel weight. A mobile cart sends only variant IDs and
  quantities; Rust computes the authoritative subtotal, shipping and sats amount.
- **Shipping rules in Rust** (`src/shipping_rule.rs`): flat rate, weight tiers, and home
  country vs. rest of world. No carrier API keys, no outside calls.
- **Addresses, encrypted then deleted.** A street address is asked for only when the cart has
  physical items, encrypted at once with `SecretBox`, kept out of logs and doctor reports, and
  deleted on a short schedule after the order is marked shipped (extending `src/retention.rs`).
- **Fulfilment queue** on a phone: paid → packed → shipped, with an optional tracking number
  shown on the buyer's receipt page. Buyers check status through their unguessable receipt
  link.
- **Pirate Ship CSV export.** One button in the admin exports unshipped paid orders as a CSV
  that Pirate Ship's spreadsheet upload can take. No API keys, no new outbound connection, and
  payment secrets stay where they are. Live label/tracking integration stays out of scope.

*Gate:* 10 real physical orders from browse to shipped label; cart and shipping rules covered
by property tests and mutants; upgrade and restore drills pass; address auto-delete verified
on a test clock.

## Far out (after Shopify): in-person counter POS

Not scheduled. It waits until the commerce track and Shopify are done.

- **A register page at `/pos`** on a phone or tablet: quick amount keypad, item tiles, optional
  tip presets, a loud full-screen paid confirmation and "next customer". Rust computes all
  prices and tips.
- **Scoped staff device.** The owner pairs a counter tablet from their phone with a one-time
  code. The tablet gets a POS-only credential in an HttpOnly cookie that can create register
  sales and read the status of its own sale, and cannot reach settings, balances, payout
  addresses, backup or any admin route. The owner can revoke it in one tap. Refusals are
  proven by negative tests at the extractor.
- **Later:** Android Chrome tap-to-pay for NFC cards (Bolt Cards / Ark tap) and one-tap mobile
  wallet checkout. Browsers stay the two already supported (Chrome and Brave).

## Not doing

- No buyer accounts, passwords or profiles.
- No plugin runtime, third-party scripts, CDNs or tracking.
- No long-term customer address book: addresses are deleted after the stated window.
- No refunds tooling; Bitcoin payments are final and the checkout says so.
- Not a tax, ERP or inventory platform; the WooCommerce plugin stays first-class for shops that
  want one.
