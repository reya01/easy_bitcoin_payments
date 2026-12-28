# 0.4.0: release notes and test sheet

Paste the "Release notes" section into the GitHub release. The test sheet is for the owner's own verification (including a fresh 1 GB RAM DigitalOcean droplet test and upgrading the live server from `0.3.10-rc1`).

## Release notes

**Easy Bitcoin Payments, v0.4.0: steady shops & invoices, Rich Pay Pages (Store items in Early testing), encrypted buyer contact & fulfillment checklist, and 1 GB RAM VPS optimizations.**

`v0.4.0` is the first non-prerelease (`latest`) release of Easy Bitcoin Payments, backed by **42+ days of live mainnet use with zero lost funds** and **`1,114,100+` sats received across `148+` real payments**. **EBP is still experimental and has not yet had an independent security audit** — keep amounts small and read `docs/KNOWN_ISSUES.md` first. Fresh installs default to **Mainnet: real bitcoin (experimental)** with a warning and required confirmation checkbox, with **Signet: play money (for testing)** one click away.

**Upgrade notes:**
- **Download a fresh encrypted backup first (`Settings → Backups`)** and confirm you have your 12 recovery words saved before updating.
  - Updating from `0.3.10-rc1` runs three automatic, additive SQLite migrations (`24` → `27`: `0025_pay_links_rich.sql`, `0026_pay_link_contact.sql`, `0027_pay_link_orders.sql`) plus one startup-idempotent index (`idx_pay_link_fulfillments_list_order`). Existing Pay Pages stay **Simple pay pages** with buyer contact turned off unless they already have store features enabled.
  - Updating from `0.3.9-rc1` or earlier also upgrades bundled `barkd` to `0.9.3` (which runs one-way `barkd` wallet migration `m0045_htlc_preimage`) and runs `0024_perf_indexes.sql`.
- **First `latest` release:** because `v0.4.0` has no `-rc` suffix, GitHub marks it as **Latest**. Fresh `START_HERE.md` x86_64 installs now pull the Cosign-verified `v0.4.0` image automatically, and existing release-candidate servers will see `0.4.0` offered on **Home → Update**.
- **WooCommerce plugin (`0.4.0`):** version-label bump only since `0.3.9-rc1` (no PHP or JS behavior changed since `0.3.9-rc1`; requires **WordPress 6.8+, PHP 8.1+, and WooCommerce 10.6+** as since `0.3.4`). Updating the plugin zip is optional if you already run `0.3.9-rc1` or `0.3.10-rc1`, and clears any "plugin is older" notice.
- **No breaking changes** to existing backups, APIs, settings, or shop connections.

### What is new since `0.3.10-rc1`

- **Rich Pay Pages & Store items (`Early testing`):**
  - **Simple vs. Store item picker:** **Get Paid → Pay Pages → + New pay page** defaults to **Simple pay page** (best for tips, donations, and quick payments) with **Store item (`Early testing`)** one click away (simple one-page store with buyer contact on by default, order phone alerts, and fulfillment tracking), switchable any time in **Edit / Restock**.
  - **Item photos & storefront catalog (`/pay`):** upload sanitized PNG/JPEG/WebP item photos (up to 250 KB, auto-shrunk in the browser, EXIF/metadata/trailing polyglot bytes stripped via `brand::sanitize_logo`, served from a bounded cache with `ETag`/`304`, `nosniff`, and `Cross-Origin-Resource-Policy: same-origin`; Caddy permits up to 300 KiB on `/api/v1/admin/pay-links/*/image`). `/pay` renders a responsive storefront card grid with live availability pills (`"3 left"`, `"Only 1 left"`, `"Sold out"`, `"Closed"`), visibility toggles, and custom sort order.
  - **Quantity, atomic stock caps & close dates:** fixed-price Pay Pages can offer a zero-JS quantity selector (capped at 50 and bounded by `EBP_MAX_INVOICE_SATS`, with exact `i128` minor-unit fiat math and live total preview via `pay-qty.js`), optional stock limits (`409 Conflict` when sold out or closed), and close dates. Stock is decremented atomically inside `record_payment` on settlement; if two simultaneous last-unit payments arrive, neither is ever lost — the item flags **Oversold** on **Get Paid** and **Home → Needs attention** and sends a `pay_link_oversold` phone alert.
  - **Encrypted buyer contact for fulfillment:** Store items ask buyers for at least one validated contact (**Email address** including punycode IDN TLDs, or **Nostr `npub1…` for White Noise chat** with BIP-173 Bech32 checksum/padding validation, or **X `@handle`**, normalizing `nostr:` / `x.com` / `mobile.x.com` / `twitter.com` links). Contacts are stored in `invoice_contacts` encrypted at rest with ChaCha20-Poly1305 (`SecretBox` bound to `(store_id, invoice_id)` AAD), visible only to the signed-in owner (with 1-tap **Copy contact** and **Clear contact**), never logged or exposed in `/i/{id}`, `/r/{token}` receipts, Doctor reports, CSV exports, phone alerts, or shop API keys, dynamically hydrated into custom `pay_link.paid` / `pay_link.overpaid` webhooks right before signing (never stored in plaintext in `webhook_deliveries`), purged automatically 3 hours after unpaid expiry/cancellation, and auto-deleted after 90 days.
  - **Orders to fulfill checklist & alerts:** Store item settlements atomically create a fulfillment row, queue a zero-PII `pay_link_order_paid` phone alert, light up a red count badge on **Get Paid**, add an **Orders to fulfill** row on **Home → Needs attention**, and list open orders on **Get Paid → Pay Pages** with **Copy contact**, **Mark as processed**, **Clear contact** (with confirmation), and a collapsed **Processed orders (N)** fold with undo.
- **Alerts, Checkout & Receipt UX polish:**
  - **Alerts → Payments that need you** keeps open items front and center and tucks handled items into a collapsed **Past handled payments (N)** fold (5 per page) so handled cards never pile up above Phone alerts.
  - Clarified closed-invoice phone alerts (*"A closed invoice received money"*), deduplicated double high-priority `invoice_paid_late` + `unmatched` phone buzzes, drained queued notices while alerts are off, woke checkout SSE immediately on cancel/expiry, and added a zero-PII `part_paid_expired` warning alert + honest part-paid expired views on `/i/{id}` and **Payments** (omitting *"try again"* to prevent double-pays).
  - Upgraded presets-only Pay Pages with contact/note fields to zero-JS selectable radio pills, stopped auto-redirecting paid Pay Page buyers back to `/pay/{slug}` unless a custom `return_url` is set (giving Store items a gentler 15-second auto-return that pauses in background tabs and cancels if the buyer clicks **View / save receipt**), added Store-order confirmation copy on `/i/{id}` and `/r/{token}` receipts (zero PII), persisted `"pay_link_had_contact"` metadata so clearing contact never rewrites checkout footer history, and polished dark mode, contrast, touch targets, and error recovery across `pay.css`, `embed.js`, `pay-pow.js`, `checkout.js`, and `dashboard.js`.
- **1 GB RAM DigitalOcean VPS optimizations:**
  - `deploy/cloud-init.yaml` now creates a 2 GB `/swapfile` in `bootcmd:` before package upgrades and Docker setup, and `docker-compose.yml` enables `json-file` log rotation (`10m × 3`) on `ebp` and `caddy` plus `GOMEMLIMIT: "128MiB"` on Caddy.
  - Bounded `PayLinkImageCache` to **8 MiB** with FIFO byte eviction (alongside the 64-entry cap), rewrote `purge_expired_unpaid_contacts` to an O(active contacts) correlated `EXISTS` query, and added `idx_pay_link_fulfillments_list_order` to eliminate temp B-tree sorts on `list_orders`.
- **Security & rate-limiting hardening:**
  - Fixed inverted Axum middleware ordering in `src/routes/mod.rs` so per-IP rate limiters always run outside global limiters, isolated `/pay/{slug}/image` and `/brand/logo` into a dedicated `public_media` limiter, added `Retry-After: 60` on handler `429`s, added `Cache-Control: no-store` on PoW GETs, sticky-contact validation re-renders, and missing-image/dynamic `404`s, closed `POST /pay/{slug}` transaction TOCTOU checks, and hardened WebP `ANMF`/`VP8` metadata stripping.

### Highlights since `0.3.3` (if upgrading from an older release candidate)

- **Bark `0.9.3`** (round recovery, native scheduled delegated coin refreshes, Lightning receive claim priority, `CachedChainSource`).
- **Mainnet-default fresh setup wizard** (with explicit confirmation checkbox; Signet one click away) and **Cosign-verified prebuilt x86_64 first installs** via `scripts/vps-setup.sh`.
- **Invoices & Pay Pages** (graduated out of testing 20 Dec 2026), **Use your own address** zero-CLI domain helper, **permanent `/r/{token}` buyer receipt links**, **copy-paste Website buttons + optional self-hosted `/assets/embed.js`**, **custom webhooks (`pay_link.paid` / `invoice.*`)**, and the built-in **Help** tab with beginner website-button guides and copy-paste **Ask an AI helper** prompts.
- **Security & accounting:** **Passkey-only** sign-in & approvals, Argon2id password hashing + 160-bit keyed PBKDF2 recovery codes, opt-in **Branta Guardrail v2** wallet checkmark, encrypted CSV payout address pools, QuickBooks/Xero/Monthly Statement CSV exports with nearest-price estimates, Kani bounded formal proofs of crediting/payout/ledger rules, 17 libFuzzer targets, and full-stack backup/SQLite/bridge/watcher/frontend performance optimizations.

### Tested

- **Real money (mainnet):** 42+ days without losing funds, `1,114,100+` sats received across `148+` live payments (WooCommerce orders, Manual Invoices, Pay Pages, Website buttons, buyer receipts, Ark sweeps, coin renewals, late payments, wallet restore, Passkey-only sign-in, full emergency withdrawal, and Day 1 invoice drills `1.5`, `3.1+3.2`, `4.1–4.3`, `5.1` on `v0.3.10-rc1` with `barkd 0.9.3`). Remaining live checks: Day 2 invoice drill (`10a+10d`), live 1 GB droplet test, and first live Rich Pay Pages Store item order.
- **Automated CI:** Rust unit, integration, property, and whole-server simulation tests; Kani formal proofs; 17 libFuzzer targets; Playwright desktop, iPhone, and mocked UI suites (including 300-payment load test); real WordPress + WooCommerce (block + classic checkouts, plus weekly oldest-supported WP 6.8 / PHP 8.1 / WC 10.6 run); upgrade + encrypted backup/restore from both oldest build and `v0.3.10-rc1`; clean Ubuntu 24.04 DigitalOcean install rehearsal; `barkd 0.9.3` OpenAPI contract check; `cargo audit`; `shellcheck`; and byte-identical reproducible builds on Ubuntu 22.04 and 24.04.

### Updating

On **your payment server**: first download a fresh backup under **Settings → Backups**. Then open **Home → Update**, check the version (`0.4.0`), digest, and "signature OK", tick both boxes (backup taken, recovery words still saved), and confirm. To run the update from the DigitalOcean Console instead, see "Update a DigitalOcean server from the Console" in `docs/UPGRADING.md`.

On **your WooCommerce site** (optional if already on `0.3.9-rc1` or `0.3.10-rc1`, as only the plugin version label changed): Plugins → Add New Plugin → Upload Plugin → choose `ebp-bitcoin-woocommerce.zip` → **Install Now** → **Replace current with uploaded**. Your settings are kept.

### Known limits (also in `docs/KNOWN_ISSUES.md`)

- **Still experimental (no independent security audit yet):** keep amounts small on mainnet; independent security audit is planned for `v0.5` (Issue #444).
- **Store item Pay Pages (`Early testing`):** new in `v0.4.0` and ready for real-world testing; buyer contacts are encrypted at rest and auto-deleted after 90 days, and custom webhooks receive buyer contact if you configure one.
- **1 GB RAM DigitalOcean droplet support:** requires an `x86_64` droplet using the prebuilt signed image + 2 GB swap (do **not** set `EBP_BUILD_FROM_SOURCE=1` on 1 GB RAM); heavy traffic bursts still prefer 2 GB.
- Bull Bitcoin quotes USD, EUR, CAD and AUD (the other four default sources quote all seven currencies).
- The running-release check can be faked by someone with full control of the server, and does not prove the code has no bugs.
- Estimated values in bookkeeping CSVs are estimates — please check them. A small difference (a few hundred sats over weeks) between received and swept totals is explained in `docs/KNOWN_ISSUES.md`.
- Emergency withdrawal is lightly tested on real money; x86-64 prebuilt images only (`arm64` planned for `v0.8`).
- Release signatures prove this project's release workflow built the files, not that a named person vouches for them.

## Test sheet

### Part A — Fresh 1 GB RAM / 1 vCPU DigitalOcean Droplet test (~15–20 minutes)

1. **Create a 1 GB droplet:** DigitalOcean → Ubuntu 24.04 LTS (`x86_64`), **Basic → Regular → 1 GB / 1 CPU** (~$6/month), paste `deploy/cloud-init.yaml` into **User Data** (`docs/START_HERE.md`).
2. **Verify swap, prebuilt image pull & memory headroom** (in DigitalOcean Console):
   - Confirm `vps-setup.sh` pulled the Cosign-verified `v0.4.0` image without compiling Rust (total setup ~2–4 minutes).
   - Run `swapon --show && free -h && docker stats --no-stream`: confirm `/swapfile` (`2G`) is active, `ebp` + `caddy` fit comfortably inside 1 GB RAM + 2 GB swap (~350–550 MB total RSS at idle).
3. **Setup wizard:** open the setup URL, verify Step 4 pre-selects **Mainnet (experimental)** with the warning and required checkbox (pick **Signet** or a tiny **Mainnet** test), finish setup, and check **Settings → Get help** (`0.4.0`, `Database version: 27`, `barkd 0.9.3`, all Doctor checks OK).
4. **Rich Pay Pages end-to-end (Simple + Store item):**
   - Open **Get Paid → Pay Pages** → turn Pay Pages on → click **+ New pay page** and confirm **Simple pay page** is selected by default.
   - Switch to **Store item (`Early testing`)**, confirm buyer contact is checked by default, add a title, fixed price (e.g. 1,000 sats), quantity (max 3), stock limit (2), and upload a test item photo. Save and check `/pay` (catalog card grid + photo + `"2 left"`) and `/pay/{slug}` (hero photo, quantity dropdown, live total, email / Nostr `npub1…` / X `@handle` validation).
   - Complete 1 small payment (quantity 1) with a test email or `@handle`:
     - Confirm `/i/{id}` shows item title, Store confirmation copy, **View / save receipt** (click it — `/r/{token}` shows Store confirmation and **zero** buyer contact PII), and does **not** unexpectedly bounce back to `/pay/{slug}`.
     - Confirm **Get Paid** shows the red badge (`1`), **Home → Needs attention** lists **Orders to fulfill**, and **Get Paid → Pay Pages → Orders to fulfill** shows the order with **Copy contact**, **Mark as processed**, and **Clear contact**.
     - Test **Edit / Restock**, **Mark as processed** (confirm it moves to collapsed **Processed orders (1)**), and **Clear contact** (confirm confirmation dialog, and reload `/i/{id}` to confirm the footer still states contact was saved rather than rewriting history).
5. **Backup & verify on 1 GB RAM:** **Settings → Backups → Download a backup**, then **Check a backup** to confirm the streaming backup completes smoothly without memory pressure.

### Part B — Upgrade your existing mainnet server (`0.3.10-rc1` → `0.4.0`, ~10 minutes)

1. **Download a fresh backup first** (**Settings → Backups**).
2. **Update from Home:** **Home → Update** → confirm `0.4.0`, digest, and "signature OK", tick both boxes, and confirm.
3. **Post-upgrade sanity checks:**
   - **Settings → Get help:** confirm `0.4.0`, `Database version: 27`, `barkd 0.9.3`, and 8/8 Doctor checks OK.
   - **Get Paid → Pay Pages:** confirm existing Pay Pages stayed `Simple` with buyer contact off; optionally try creating a Store item Pay Page.
   - **Alerts:** confirm **Payments that need you** shows *"Nothing here — good."* with past handled items neatly folded under **Past handled payments (N)**.
   - Optional: upload `ebp-bitcoin-woocommerce.zip` (`0.4.0`) on WooCommerce to clear any "plugin is older" notice.

### Part C — Remaining Day 2 invoice drill (`10a + 10d`, ~5 minutes, if not yet run)

- Between **deadline + 5 minutes** and **deadline + 2 hours** on `Drill L1`, confirm it shows **Expired** and pay its copied Ark address the full 2,000 sats (`Expired` → `Paid`, no Alert).
- Paste `Drill L3`'s expired Lightning invoice into a real Lightning wallet and confirm the wallet refuses it cleanly.
- Download **Invoices CSV** to verify `paid_sats` and `late_sats` match to the sat, then delete your temporary private note.
