# Sovereign commerce: making WooCommerce optional

**Status: Stage 1 (v0.5) and Stage 2 (Tier A — Rich Pay Pages) are built in code (awaiting their
mainnet gates); Stages 3–4 remain planned for after 1.0. Nothing here is a promise of dates.**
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

## What already exists (checked in the code, 27 December 2026)

- **Pay Pages, Website button & Rich Pay Pages micro-store** (`src/pay_links.rs`,
  `src/routes/pay_links.rs`, `assets/embed.js`, `assets/pay-qty.js`, `src/routes/page_assets.rs`,
  migrations 0018, 0019, and 0025): opt-in public `/pay` storefront catalog grid and `/pay/{slug}` pages,
  fresh single-use invoices with a 15-minute expiry, strict per-IP, per-link and global caps,
  WebCrypto SHA-256 PoW, optional return page, copy-paste HTML/Markdown buttons, optional
  self-hosted display-only `/assets/embed.js`, server-authoritative quantity multiplication,
  atomic stock caps & oversold alerts, close dates, storefront visibility/ordering, sanitized
  item photos (`/pay/{slug}/image`), and owner Edit / Restock controls.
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

## Stage 2 (Tier A, pulled forward ahead of v0.4.0 — built; mainnet One-page store tested): Rich Pay Pages & Lean Multi-Item Cart

The Stripe Payment Links / lightweight storefront step — zero buyer accounts, zero server-side abandoned-cart state, and zero breaking changes (with opt-in, encrypted, auto-expiring buyer contact only when the merchant turns it on per item). Every existing Pay Page, checkout, backup, and API stays untouched.

- **Additive migrations (`migrations/0025_pay_links_rich.sql`, `migrations/0026_pay_link_contact.sql`, `migrations/0027_pay_link_orders.sql`, `migrations/0028_pay_link_cart.sql`, `migrations/0029_branta_upgrade_and_cart_slug.sql`, `migrations/0030_pay_link_shipping.sql`, built):**
  - `0025`: adds columns with safe defaults to `pay_links` (`allow_quantity`, `max_quantity`, `stock_limit`, `sold_count`, `closes_at`, `show_in_directory`, `hide_when_sold_out`, `sort_order`) and stores optional item photos in `pay_link_images(link_id TEXT PRIMARY KEY REFERENCES pay_links(id) ON DELETE CASCADE, mime TEXT NOT NULL, bytes BLOB NOT NULL, version TEXT NOT NULL)` so normal `pay_links` queries stay lean and backup size stays bounded.
  - `0026`: adds `require_contact INTEGER NOT NULL DEFAULT 0` to `pay_links` and a dedicated `invoice_contacts(invoice_id TEXT PRIMARY KEY REFERENCES invoices(id) ON DELETE CASCADE, store_id TEXT NOT NULL REFERENCES stores(id) ON DELETE CASCADE, contact_enc TEXT NOT NULL, created_at INTEGER NOT NULL)` table so buyer contact details stay encrypted at rest, isolated from `invoices.metadata_json`, and cleanly purgeable without rewriting invoices.
  - `0027`: adds `kind TEXT NOT NULL DEFAULT 'simple'` on `pay_links` (`'simple'` vs `'store'`, preserving simple Pay Pages as `'simple'` and backfilling legacy store-configured Pay Pages with `require_contact = 1 OR stock_limit IS NOT NULL OR allow_quantity = 1` to `'store'`) and a dedicated `pay_link_fulfillments(invoice_id TEXT PRIMARY KEY REFERENCES invoices(id) ON DELETE CASCADE, store_id TEXT NOT NULL REFERENCES stores(id) ON DELETE CASCADE, pay_link_id TEXT, handled_at INTEGER, created_at INTEGER NOT NULL)` table for tracking open vs. processed One-page store orders.
  - `0028`, `0029` & `0030`: `0028` adds `invoice_line_items` for immutable per-invoice multi-item snapshots; `0029` renames any pre-existing Pay Page with `slug = 'cart'` to `cart-item` (or `cart-item-N`) so `/pay/cart` never shadows an existing link; `0030` adds nullable `shipping_amount TEXT` and `shipping_note TEXT` to `pay_links` (both default `NULL` for existing Pay Pages) for optional once-per-order flat-rate shipping in the item's currency plus an optional short buyer-facing shipping requirements note (max 160 chars).
- **Server-authoritative quantity & flat-rate shipping math (`src/pay_links.rs`, built):**
  - `resolve_charge_with_qty` honours quantity **only** when `fixed_amount.is_some() && allow_quantity` (clamped in Rust to `1..=max_quantity`, hard upper bound `50`); otherwise forced to `1`.
  - Multiplies in Rust with exact checked `i128` minor-unit arithmetic (`unit_minor * qty + shipping_minor` before a single `fiat_to_sats`, or checked sats addition), still enforcing `MIN_AMOUNT_SATS`, `max_sats`, and `server_max_sats`. Flat shipping is charged once per order (never multiplied by quantity), and in a multi-item `/pay/cart` order only the highest flat shipping fee across the items in the cart applies (`max(shipping_minor)`), guarded by transactional TOCTOU checks on `POST /pay/{slug}` and `POST /pay/cart`.
  - Records `pay_link_qty`, `pay_link_track_order`, and (when present) `pay_link_shipping_amount` / `pay_link_shipping_currency` in `invoices.metadata_json` (stripped from shop API creates like other reserved keys), includes additive `pay_link.quantity`, `pay_link.oversold`, `pay_link.shipping`, and delivery-time-hydrated `pay_link.contact` in `pay_link.paid` / `pay_link.overpaid` webhook payloads, and shows `× N` and `Flat shipping` on `/r/{token}` receipts.
- **Buyer contact for fulfillment (`src/pay_links.rs`, `src/routes/pay_links.rs`, `src/routes/invoices.rs`, `src/routes/unmatched.rs`, `src/retention.rs`, `src/watcher.rs`, `src/webhook_outbox.rs`, built):**
  - Per-Pay-Page `require_contact` checkbox: **off by default** on Simple pay pages and **turned on automatically** (alongside quantity selection and optional buyer note) when choosing **One-page store (`Early testing`)** so store orders never get lost, editable any time in **Edit / Restock**; existing Pay Pages keep `require_contact = 0` on upgrade (`0026`) so live tip jars never break unexpectedly.
  - When enabled, `/pay/{slug}` shows two inputs requiring **at least one** (both allowed): an **Email address** (basic format validation) and a **Nostr `npub1…` (contactable via White Noise chat) or X `@handle`** (strict NIP-19 Bech32 checksum + BIP-173 zero-padding validation for `npub1…` normalized to lowercase, or `@` + 1–15 ASCII `[A-Za-z0-9_]` for X handles).
  - Encrypted at rest with `SecretBox` (ChaCha20-Poly1305) bound to `(store_id, invoice_id)` via AEAD AAD; never written in plaintext to `webhook_deliveries.payload_json`, logs, Doctor reports, `/r/{token}` receipts, `/api/v1/invoices.csv`, or shop API key responses (`pay_link.contact` is hydrated dynamically inside `webhook_outbox::deliver_one` right before signing/sending, so clearing or expiring a contact immediately stops it from being resent).
  - Visible only to the signed-in owner in **Get Paid → Orders to fulfill** (plus owner-only **Orders CSV** export), **Payments** (with a one-click **Clear contact** button backed by `DELETE /api/v1/admin/invoices/{id}/contact` + `invoice.contact_cleared` audit entry), and **Alerts** (with **Copy contact** and **Clear contact** for late/duplicate `pay_link` unmatched payments), and included as additive `pay_link.contact` in `pay_link.paid` / `pay_link.overpaid` custom webhooks.
  - Automatically purged for unpaid expired/cancelled invoices once the 3-hour late-payment revival window closes (preserving contacts while an open unmatched payment alert exists) and auto-deleted after 90 days by `src/retention.rs`.
- **Simple Pay Pages vs. One-page store (`Early testing`) & Order fulfillment (`src/pay_links.rs`, `src/alerts.rs`, `src/invoice.rs`, `src/routes/admin.rs`, `src/routes/pay_links.rs`, `assets/dashboard.js`, built):**
  - **+ New pay page** starts on **Simple pay page** (`kind = "simple"`, best for tips, donations, and quick payments, no buyer contact or order checklist) with **One-page store (`Early testing`)** (`kind = "store"`, fixed-price per unit with quantity, buyer contact, and optional note on by default, optional flat shipping and short shipping requirements note, phone alerts, and order fulfillment tracking) one click away beside it. Fixed prices, flat shipping, and shipping notes can be edited any time in **Edit / Restock** without changing existing/paid invoices.
  - When any One-page store Pay Page (or any Pay Page with `require_contact`, `shipping_amount`, `shipping_note`, `stock_limit`, `allow_quantity`, `pay_link_track_order`, or a stored buyer contact) settles (`paid`/`overpaid`), `invoice::record_payment` atomically inserts a `pay_link_fulfillments` row and queues a `pay_link_order_paid` good-news phone alert (zero amounts, addresses, or buyer PII).
  - `GET /api/v1/admin/status` exposes additive `counters.pay_link_orders_open`, driving a badge on the **Get Paid** tab (`#inv-badge`) and a clickable **Orders to fulfill** row on **Home → Needs attention** (remaining accessible even if Pay Pages are later turned off while open orders or oversold items exist).
  - Owner-only `GET /api/v1/admin/pay-links/orders`, `GET /api/v1/admin/pay-links/orders.csv`, and `POST /api/v1/admin/pay-links/orders/{id}/handle` (session + CSRF protected, audited with `pay_link.order_handled` / `pay_link.order_reopened` / `pay_link.orders_csv_exported`) power the **Orders to fulfill** checklist right on **Get Paid → Pay Pages**, with 5-per-page pagination, **Download open/all orders (CSV)** (including an additive trailing `shipping_amount` column), 1-tap **Copy contact**, **Mark as processed**, **Clear contact**, and a collapsed, 5-per-page paginated **Processed orders (N)** fold with **Mark unprocessed** undo.
- **Spam-proof atomic stock cap & close date (`src/pay_links.rs`, `src/invoice.rs`, `src/watcher.rs`, built):**
  - `POST /pay/{slug}` refuses new invoices (pre-quote and atomically inside the creation transaction, HTTP `409 Conflict`) when `closes_at <= now` or `sold_count + qty > stock_limit`.
  - Stock is **never** reserved on `pending` (so unpaid spam cannot lock out buyers); `sold_count` increments atomically inside `invoice::record_payment` when an invoice first transitions to `paid` or `overpaid`.
  - If two buyers simultaneously pay for the last unit, both payments still credit and sweep safely (never lose money), and `sold_count > stock_limit` records a `pay_link.oversold` audit row and queues a `pay_link_oversold` phone alert.
- **Item photos (`src/pay_links.rs`, `src/routes/pay_links.rs`, `docker/Caddyfile`, built):**
  - Reuses `brand::sanitize_logo` (strict PNG/JPEG/WebP allowlist & EXIF/polyglot stripping, max `250 KB`, client-side auto-shrink on upload, with a dedicated `300 KiB` Caddy upload rule on `/api/v1/admin/pay-links/*/image`) and serves at `GET /pay/{slug}/image?v=<version>` from a bounded per-`AppState` cache (`PayLinkImageCache`, invalidated on upload/delete/toggle/disable) with magic-byte `Content-Type`, `ETag`/`304`, `immutable` caching, `X-Content-Type-Options: nosniff`, and `Cross-Origin-Resource-Policy: same-origin`, plus owner-only `GET /api/v1/admin/pay-links/{id}/image` for dashboard thumbnails (including paused Pay Pages).
- **Mini-store UI (`assets/pay.css`, `assets/pay-qty.js`, `assets/pay-cart.js`, `assets/dashboard.js`, `assets/dashboard.css`, built):**
  - Upgrades `/pay` into a responsive catalog card grid showing optional thumbnails, prices, optional flat shipping hints, and availability pills (`"3 left"`, `"Only 1 left"`, `"Sold out"`, `"Closed"`).
  - Shows optional hero photo, flat shipping fee and optional shipping requirements note, quantity selector with progressive-enhancement live total preview (`assets/pay-qty.js`), optional buyer contact fieldset, and sold-out/closed states on `/pay/{slug}`.
  - Adds a 2-card **Simple pay page** (default) vs. **One-page store (`Early testing`)** picker and collapsed *"One-page store options"* fold in **Get Paid → Pay Pages**, plus **Orders to fulfill**, item thumbnails, live `One-page store` / `sold / limit` / `Oversold` / `"N paid"` pills, `"Contact required"` subtitle, and an inline **Edit / Restock** drawer (`PATCH /api/v1/admin/pay-links/{id}` with editable price, optional flat shipping + shipping requirements note, and photo upload/remove).
- **Rollout & tests (built):**
  - **PR 1 (`#687`, merged):** migration `0025`, `resolve_charge_with_qty` minor-unit math, atomic `sold_count` + oversell alert, `PATCH /api/v1/admin/pay-links/{id}`, webhook/receipt quantity fields, unit + fuzz tests, and 300-task concurrency test.
  - **PR 2 (`#689`, merged):** `pay_link_images` endpoints & bounded cache, `/pay` catalog grid & `/pay/{slug}` hero photo + `pay-qty.js`, dashboard controls, mocked Playwright E2E, HTTP photo/cache tests, and encrypted backup/restore round-trip test.
  - **PR 3 (`#690`, merged):** pre-`v0.4.0` hardening, admin image route, `public_media` limiter, WebP sanitizer hardening, oversold Home/webhook/Alerts polish, and mutant-gap tests.
  - **PR 4 (`#691`, merged):** migration `0026`, `invoice_contacts` encrypted storage, email / White Noise `npub1…` / X `@handle` validation, 90-day + expired-unpaid auto-purge, `DELETE /api/v1/admin/invoices/{id}/contact`, owner Payments/Alerts UI, and `pay_link.contact` webhook field.
  - **PR 5 (`#692`, merged):** migration `0027`, `pay_links.kind` (`simple` vs `store`), `pay_link_fulfillments` checklist, `pay_link_order_paid` phone alert, `#inv-badge` + Home `Orders to fulfill` row, and Simple vs. Store picker.
  - **PR 6 (`#693`, merged):** dynamic delivery-time webhook contact hydration (zero plaintext buyer PII in `webhook_deliveries`), Caddy `300 KiB` Pay Page photo upload rule + early cloud-init swap + Docker log rotation, off-mode **Orders to fulfill** / oversold visibility, `pay_link_track_order` checkout snapshot + fresh transaction metadata, **+ New pay page** defaulting to Simple pay page, Alerts 15-min wording + Copy/Clear contact, BIP-173 `npub` padding check, and `v24 → v27` upgrade test.
  - **One-page store polish, Lean multi-item storefront cart & Flat-rate shipping (`#701`, `#702`, `#707`, `#710`, `#711`, `#712`; `migrations/0028_pay_link_cart.sql`, `migrations/0029_branta_upgrade_and_cart_slug.sql`, `migrations/0030_pay_link_shipping.sql`, `assets/pay-cart.js`, `GET`/`POST /pay/cart`, built):** renames **Store item** to **One-page store** with fixed-price-only creation, editable prices & optional once-per-order flat-rate shipping + short shipping requirements note in **Edit / Restock**, default-on quantity/contact/note, 5-per-page open order pagination + **Orders CSV** export (with trailing `shipping_amount` column); adds additive `invoice_line_items` (`v27 → v28`), reserved `"cart"` slug migration (`v28 → v29`), and nullable `pay_links.shipping_amount` + `pay_links.shipping_note` (`v29 → v30`); adds zero-cookie `sessionStorage` (`ebp_pay_cart_v1`) progressive cart UI on `/pay` and `/pay/{slug}` (only shown when 2+ buyable fixed-price items exist, with single-currency cart clarity and automatic `Buy separately` fallback on mixed currencies), stateless SSR `/pay/cart` review & checkout with exact `i128` minor-unit Rust totals (`resolve_cart_charge`, applying only the highest flat shipping fee once per order, and showing deduplicated/item-labeled shipping requirements notes dynamically as items are removed), price/shipping/stock/availability TOCTOU guards inside the SQLite creation transaction, atomic multi-item `sold_count` settlement and oversell alerts, itemized `/r/{token}` buyer receipts (with a `Flat shipping` row when present), itemized **Orders to fulfill** cards and **Orders CSV**, and additive `pay_link.items` + `pay_link.shipping` on `pay_link.paid` / `pay_link.overpaid` webhooks.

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
