# 0.4.1-rc1: release notes and test sheet

## Release notes

Paste this section into the GitHub release body for `v0.4.1-rc1`.

**Easy Bitcoin Payments, v0.4.1-rc1: One-page store multi-item cart, flat-rate shipping, custom checkout questions, scheduled drops & encrypted waitlist, 5-photo item galleries, Home Business snapshot analytics, Branta cost shield, and 1 GB VPS / security hardening.**

This is a **release candidate** for `v0.4.1`, backed by **45+ days of live mainnet use with zero lost funds** and **`1,398,865+` sats received across `161+` real payments** (including a fresh $6/month 1 GB RAM DigitalOcean droplet setup in ~4 minutes, live One-page store orders + intentional short-pay recovery, and live Branta Guardrail v2 wallet verification). **EBP is still experimental and has not yet had an independent security audit** — keep amounts small and read `docs/KNOWN_ISSUES.md` first.

### What's new since `v0.4.0-rc1`

**Database schema:** `27` → `32` (5 automatic additive migrations: multi-item cart line items, upgrade-safe Branta settings, flat shipping, custom questions/scheduled drops/waitlists/photo galleries, and redundant-index cleanup). **Wallet daemon:** `barkd 0.9.3` (unchanged). **WooCommerce plugin (`0.4.1-rc1`):** updated with checkout throttling and query optimizations — updating the plugin zip is recommended.

- **One-page store upgrades & lean multi-item storefront cart (`/pay/cart`):**
  - Renamed *"Store item"* to **One-page store** (fixed-price only, editable price inside **Edit / Restock**, and **Allow quantity selection**, **Require buyer contact**, and **Optional short note** on by default when creating a One-page store).
  - **Multi-item storefront cart (`/pay/cart`):** whenever two or more same-currency fixed-price items are live on `/pay`, buyers get **Add to cart**, a live `Cart (N)` header pill, a stateless review/checkout page, one combined Bitcoin invoice (Lightning + Ark), itemized `/r/{token}` receipts, itemized **Orders to fulfill**, and atomic multi-item stock settlement in one SQLite transaction.
  - **Simple flat-rate shipping + optional shipping note:** charge one flat shipping amount per order (applied once on multi-item carts as the highest shipping fee among cart items) with an optional plain-English shipping note (for example, *"We only ship to the continental 48 US states"*).
  - **Up to 5 photos per item:** upload, preview, reorder (**Make cover**), and remove up to 5 sanitized photos per Pay Page with an accessible click/keyboard gallery on `/pay/{slug}` (still fits inside the 8 MiB image cache on 1 GB droplets).
  - **Optional custom checkout questions (off by default):** add up to 5 short-text or dropdown prompts per item (such as *"T-shirt size"* or *"Local pickup day"*), validated in Rust on both `/pay/{slug}` and `/pay/cart`, shown to the owner in Orders, Payments, Orders CSV, and custom webhooks, and kept strictly off public `/r/{token}` receipts.
  - **Optional scheduled product drops (`opens_at`) & encrypted waitlist (off by default):** schedule when an item opens (live local-time countdown on `/pay/{slug}` and drop badge on `/pay`), and optionally collect encrypted buyer waitlist contacts (email, Nostr `npub1…` for White Noise chat, or X `@handle`; 90-day auto-purge; view, CSV export, and clear inline).
  - **Store orders CSV export & pagination:** export open or all store orders (`GET /api/v1/admin/pay-links/orders.csv`, formula-injection-safe, `Cache-Control: no-store`, audited) for external fulfillment while keeping **Payments** accounting CSVs contact-free; open **Orders to fulfill** now paginates 5 orders per page.
- **Home, Connect & beginner UX clarity:**
  - **Home → Business snapshot:** compact Rust-computed analytics card (`7d` / `30d` / `All` switcher, sales in sats + fiat with trend vs. prior period, paid orders & average size, checkout completion rate, top item, 7-day sparkline, and **View payments →** jump) with zero external trackers and zero extra RAM.
  - **Actionable Home "Waiting for payment" card:** replaces the bare *"Pending checkouts"* row with a calm breakdown by source (shop / invoices / Pay Pages), auto-expiry note, and tap-to-view jump.
  - **Consistent Connect tab folds:** **Connect your WooCommerce shop**, custom webhooks, and **Notification log** all start collapsed like **Get Paid** and **Settings**, and **Notification log** shows 10 rows per page (down from 15).
  - **Beginner next-action & buyer resilience polish:** styled HTML wait cards on `429`/`503` (zero inline JS), better checkout retry/backoff and mobile Ark copy actions, clickable Home health-check jumps to Settings folds, split **Copy email** / **Email buyer** / **Copy npub** / **Copy @handle** buttons, Edit drawer safety guards, `"← Back to store"` hidden on `/r/{token}` when Pay Pages are off or `/pay` is empty, and versioned asset URLs on unknown `/i/{id}` fallbacks.
- **Branta Guardrail v2 cost reduction & abuse shield:**
  - **Lazy per-rail registration:** Checkout-driven orders (WooCommerce, Pay Pages, carts) register only Lightning up front and lazily register the Ark address only if the customer actually switches to the Ark QR tab (manual invoices still register both rails up front because they can be shared as text/PNG/PDF).
  - **Toggleable minimum payment size:** new installs default to **ON at 10,000 sats** (editable or toggleable off in **Settings → Safety → Wallet checkmark**); existing Branta-enabled servers upgrading from `v0.4.0-rc1` automatically preserve *"all amounts"* via migration `0029`.
  - **Velocity & Pay Page sub-caps:** rolling hourly cap (`60/hr` at the default `500/mo` cap, scaling to `monthly_cap / 10`, max `500/hr`) plus a dedicated public Pay Page sub-cap (`20%/mo`, max `20/hr`), explicit `15s`/`10s` timeouts, ambiguous-failure cap accounting, `HEAD`/non-image Ark probe filtering, and Home warnings on key errors.
- **Security, DoS resilience & 1 GB RAM VPS efficiency:**
  - **Rate-limit, PoW & session hardening:** isolated unauthenticated and forged-credential rate-limit buckets (with `cred_global` refunds on `401`/`403`/`404`/`405`/`408`/`429`/`503`) so forged traffic cannot lock out the signed-in owner or valid shop; `AdminReadAuth` checked before query parsing and `401` returned before session-only login brakes; IP-bound progressive PoW with atomic per-IP open-invoice reservation (`3` concurrent unpaid Pay Page invoices per IP), long-poll waiter caps on `/i/{id}/status`, and per-purpose passkey challenges.
  - **1 GB RAM / 25 GB disk efficiency:** `argon2` updated from `0.5.3` to stable `0.6.0` (dropping `rand 0.8` and `axum/macros`); `MALLOC_ARENA_MAX=2` and cached `barkd` layer in `Dockerfile`; Caddy switched to `encode gzip` with `6m`/`20s` write timeouts and `260MiB` body cap narrowed strictly to backup restore/check; 60 s idle backoff + immediate wakeups on Branta and webhook outbox workers (fixing paused-endpoint spin); bounded Tokio workers (`2..=4`) and immutable `?v=<etag>` asset caching; quantized PNG-8 mascots (`-434 KB`); batched cart SQL queries & redundant index cleanup (`0032`); and enforced 1 GB VPS guardrails in `tests/repo_safety.rs` and CI (`vps-rehearsal` idle memory check).
  - **Host script hardening:** shared root-safe helpers extracted into `scripts/lib/host-common.sh` (used by `start.sh`, `update.sh`, `update-helper.sh`, `address-helper.sh`, `install-update-helper.sh`) with pre-source ownership/type/symlink checks, `safe.directory` pinning, pre-checkout `.env` symlink checks, and safer rollback handling.
- **WooCommerce plugin (`0.4.1-rc1` — recommended update):**
  - Adds a per-public-IP transient checkout throttle (`10` new unpaid Bitcoin orders per 10 minutes, exempting retries, admins, and loopback/private proxy IPs; strict `REMOTE_ADDR` by default with opt-in `ebp_checkout_trust_proxy_headers` filter and global transient cap).
  - Resolves webhook orders directly from server-verified `order_id` (replacing full-table `_ebp_invoice_id` meta scans) with `WC_Order` type checks, replaces up-to-500 `wc_get_order` loops in `EBP_Watch` with ID-only paid-status intersection (guarded for empty paid-status lists), and reuses the registered `EBP_Gateway` singleton.
- **Developer docs & codebase:** adds the concise 1-page `docs/API_QUICKSTART.md` (`curl`, Node.js, Python), updates `docs/ROADMAP.md` / `AGENTS.md` (1 GB RAM rule, agent-first rules, gradual Nostr/Bark NWC plan), and splits Pay Pages core/routes/tests into focused submodules (no runtime or API change).

### Also changed (renames, removals & dependency notes)

- **Renamed UI labels:** *"Store item"* → **One-page store** (API/DB `"store"` value unchanged); Connect *"Connect your shop"* → **Connect your WooCommerce shop** (all three Connect folds start collapsed; Notification log shows 10 rows per page instead of 15); Home *"Pending checkouts"* → **Waiting for payment** when no real action items exist.
- **Removed from One-page store Create form:** **Quick-pick buttons**, **Allow visitors to enter a custom amount**, and tip/donation starters are hidden when **One-page store** is selected (One-page store items are fixed-price only; **Simple pay page** still keeps quick-pick buttons and custom amounts).
- **Removed superseded script:** `scripts/release.sh` (superseded by `scripts/repro-build-musl.sh`). Added `scripts/lib/host-common.sh`, which must stay alongside `scripts/update.sh` (see `docs/UPGRADING.md`).
- **Additive CSV columns:** `GET /api/v1/admin/pay-links/orders.csv` includes `shipping_display` (column 17) and `answers` (column 18); existing bookkeeping CSVs on **Payments** are unchanged.
- **Dependencies:** `argon2` `0.5.3` → `0.6.0`, `tokio` `1.55.0` → `1.55.1`, `thiserror` `2.0.21` → `2.0.27`; removed `rand 0.8` and `axum/macros`; `branta` stays `4.8.0` (deferred `5.0.0` major bump until after `v0.4.1-rc1`); `barkd` stays `0.9.3`; GitHub Actions `softprops/action-gh-release` `3.1.0` → `3.1.1` and `taiki-e/install-action` `2.91.5` → `2.91.12`.

### Tested

- **Real money (mainnet):** 45+ days without losing funds, `1,398,865+` sats received across `161+` live payments (WooCommerce orders, Manual Invoices, Simple & One-page store Pay Pages including intentional short-pay recovery, fresh $6/mo 1 GB RAM DigitalOcean droplet install + sweep, Website buttons, buyer receipts, Ark sweeps, coin renewals, wallet restore, Passkey-only sign-in, Branta Guardrail v2 verification, full emergency withdrawal, and Day 1 invoice drills `1.5`, `3.1+3.2`, `4.1–4.3`, `5.1` on `barkd 0.9.3`). Still to verify live on mainnet: multi-item `/pay/cart`, flat shipping, custom checkout questions, scheduled drop/waitlist, WooCommerce `0.4.1-rc1`, and the remaining Day 2 invoice drill (`10a+10d`).
- **Automated CI:** Rust unit, integration, property, and simulation tests (`cargo nextest` + doctests); Kani bounded formal proofs; 17 libFuzzer targets; targeted mutation testing on Branta, Pay Pages, and cart code; Playwright desktop, iPhone, and 20 mocked UI suites (including 300-payment load test and cart/gallery/drop/waitlist flows); real WordPress + WooCommerce E2E (block + classic checkouts, plus weekly WP 6.8 / PHP 8.1 / WC 10.6 run); upgrade + encrypted backup/restore from both oldest build and `v0.4.0-rc1`; clean Ubuntu 24.04 DigitalOcean install rehearsal + idle memory check; `barkd 0.9.3` OpenAPI contract check; `cargo audit`; `shellcheck`; and byte-identical reproducible builds on Ubuntu 22.04 and 24.04.

### Updating

On **your payment server**: first download a fresh backup under **Settings → Backups**. Then open **Home → Update**, check the version (`0.4.1-rc1`), digest, and "signature OK", tick both boxes (backup taken, recovery words still saved), and confirm. To run the update from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

On **your WooCommerce site** (recommended — includes checkout throttling and webhook/watch query optimizations): Plugins → Add New Plugin → Upload Plugin → choose `ebp-bitcoin-woocommerce.zip` (`0.4.1-rc1`) → **Install Now** → **Replace current with uploaded**. Your settings are kept.

### Known limits (also in `docs/KNOWN_ISSUES.md`)

- **Still experimental (no independent security audit yet):** keep amounts small on mainnet; independent security audit is planned for `v0.5` (Issue #444).
- **One-page store (`Early testing`):** multi-item cart, flat shipping, custom questions, scheduled drops, waitlists, and 5-photo galleries are new in `v0.4.1-rc1` and ready for live testing; buyer contacts and waitlist entries are encrypted at rest and auto-deleted after 90 days.
- **1 GB RAM DigitalOcean droplet support:** requires an `x86_64` droplet using the prebuilt signed image + 2 GB swap (do **not** set `EBP_BUILD_FROM_SOURCE=1` on 1 GB RAM); heavy traffic bursts still prefer 2 GB.
- Bull Bitcoin quotes USD, EUR, CAD and AUD (the other four default sources quote all seven currencies).
- The running-release check can be faked by someone with full control of the server, and does not prove the code has no bugs.
- Estimated values in bookkeeping CSVs are estimates — please check them. A small difference (a few hundred sats over weeks) between received and swept totals is explained in `docs/KNOWN_ISSUES.md`.
- Emergency withdrawal is lightly tested on real money; x86-64 prebuilt images only (`arm64` planned for `v0.8`).
- Release signatures prove this project's release workflow built the files, not that a named person vouches for them.

## Test sheet

### Part A — Upgrade your existing mainnet server (`v0.4.0-rc1` → `v0.4.1-rc1`, ~10 minutes)

1. **Download a fresh backup first** (**Settings → Backups**).
2. **Update from Home:** **Home → Update** → confirm `0.4.1-rc1`, digest, and "signature OK", tick both boxes, and confirm.
3. **Post-upgrade sanity checks:**
   - **Settings → Get help:** confirm `0.4.1-rc1`, `Database version: 32`, `barkd 0.9.3`, and 8/8 Doctor checks OK.
   - **Home:** check the new **Business snapshot** card (`7d` / `30d` / `All` tabs match your past mainnet totals) and verify any open pending invoice renders cleanly under **Waiting for payment**.
   - **Connect:** confirm all three folds (**Connect your WooCommerce shop**, custom webhooks, **Notification log**) start collapsed, and **Notification log** shows 10 rows per page.
   - **Settings → Safety → Wallet checkmark (Branta):** confirm your existing Branta setting preserved *"all amounts"* on upgrade (and optionally toggle the 10,000-sat minimum ON to test it) and displays hourly & Pay Page cap usage.
4. **Update WooCommerce plugin:** upload `ebp-bitcoin-woocommerce.zip` (`0.4.1-rc1`) on your WordPress site and place 1 small live WooCommerce test order to confirm checkout + webhook + accounting CSVs stay exact.

### Part B — Live smoke test of new One-page store features (~10–15 minutes)

1. **Multi-item cart + flat shipping + custom question + multi-photo gallery:**
   - Create (or edit) two **One-page store** items in the same currency (e.g., 1,000 sats and 1,500 sats), add a flat shipping fee (e.g., 500 sats + short shipping note) on one item, enable **Ask custom checkout questions** on one item (e.g., *"T-shirt size"* dropdown `S, M, L`), and add 2+ photos to one item.
   - Open `/pay` on your phone: confirm gallery thumbnails work on `/pay/{slug}`, add both items to the cart, open `/pay/cart`, confirm flat shipping is applied once, answer the custom question, enter a test contact, and pay the single combined invoice.
   - Verify `/r/{token}` shows itemized lines + flat shipping and **zero** buyer PII or custom answers; verify **Get Paid → Pay Pages → Orders to fulfill** shows the itemized order, shipping, and custom answers, and click **Download open orders (CSV)** to verify the exported CSV.
2. **Scheduled drop & encrypted waitlist (0 sats):**
   - Create a temporary **One-page store** item with **Schedule drop** set 1 hour in the future and **Collect waitlist** enabled.
   - Open `/pay/{slug}`, confirm the local-time countdown + waitlist form (and no buy button), join the waitlist with a test email or `npub1…`, confirm it appears under **Waitlist (1)** in `/admin`, test CSV export and **Clear waitlist**, then delete the temporary item.

### Part C — Remaining Day 2 invoice drill (`10a + 10d`, ~5 minutes, if not yet run)

- Between **deadline + 5 minutes** and **deadline + 2 hours** on an expired invoice, pay its copied Ark address the full amount (`Expired` → `Paid`, no Alert), and confirm a Lightning wallet refuses an expired BOLT11 cleanly.
