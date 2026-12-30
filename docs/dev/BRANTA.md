# Branta Guardrail v2 (optional integration — implemented, off by default)

**Status: implemented (off by default, zero outbound calls when off).**
Gate 0 was signed off by the owner on 20 December 2026:
- **Rails & sources:** Lazy per-rail registration on hosted checkout pages (WooCommerce shop orders and opt-in Pay Pages — off by default): when Lightning is available, EBP registers **only Lightning (`bolt11`)** at creation (1 billable code instead of 2) and lazily registers **`ark_address`** only if the customer actually opens the Ark QR (`GET /i/{id}/qr/ark.svg`, including underpaid Ark top-ups); when Lightning is disabled/unavailable, `ark_address` is registered up front. Manual invoices (which are shared directly as text, PNG, or PDF without `/i/{id}`) register **both** Lightning and Ark up front so Ark payers stay verified. A **toggleable minimum invoice amount** (default **ON** at **10,000 sats** for new setups, editable or toggleable off in Settings; existing installs that already had Branta enabled preserve prior "all amounts" verification on upgrade) skips tiny payments, and a default monthly safety cap of **500 billable destination codes/month** caps total spend.
- **Checkout page:** Wallet-side only — Customer Checkout stays 100% unchanged with zero external links or scripts.
- **Dependencies:** Uses the official [`branta`](https://github.com/BrantaOps/branta-rust) Rust SDK (v4.8.0) for destination encryption, wire format, health checks, and HMAC signing; there is no custom crypto in EBP. EBP's own `reqwest` dependency is 0.13 so the SDK does not pull a second HTTP/TLS stack.
- **Environments:** Play-money (`test`) servers use Branta Staging (`https://staging.guardrail.branta.pro`, the sandbox); real-money (`live`) servers use Production (`https://guardrail.branta.pro`).
- **Safe retries:** The outbox claims each row as `sending` before POSTing. It retries only HTTP 429 or connection errors before a request was sent. Timeouts, 5xx responses, malformed success responses, and any post-send local update failure stay non-retryable (failed or `sending`) instead of risking a duplicate registration/charge (the Branta API has no idempotency key). `sending` rows count conservatively toward the monthly safety cap.
- **Optional HMAC:** `EBP_BRANTA_HMAC_SECRET` (passed through `docker-compose.yml`) enables SDK request signing when the platform has Require HMAC turned on.


## What it is, and why we want it

Branta (<https://branta.pro>, <https://github.com/BrantaOps>) lets a customer's
wallet display a shop's **name and logo** when the customer scans a Bitcoin
payment code — and warn when a scanned destination does not match what the shop
registered. EBP acts as the **receive** side (Branta Guardrail): when enabled,
EBP registers each invoice's Ark address and Lightning invoice with Branta, and
the customer's wallet performs the lookup.

Why it fits EBP:
- Gives customers a recognizable brand signal (shop name + logo) inside
  Branta-aware wallets before they hit send.
- Helps catch unregistered/fake payment pages or third-party address swapping.
- Stays 100% optional and off by default for beginners who want zero outside
  services.

## Verified facts (checked December 2026 — re-verify at Gate 0)

- **Destination support:** `DestinationType::{ArkAddress, Bolt11}` are
  first-class. `ark1`/`tark1` and BOLT11 strings are hash/zero-knowledge looked
  up from the bare payment string, so EBP's existing `ark.svg` and `ln.svg` QR
  codes need **no format change**.
- **Privacy / encryption:** Branta's `add_payment` encrypts destinations by
  default (zero-knowledge lookup) and carries no amount field. EBP must never
  send customer names, invoice notes, order IDs, or personal data.
- **Pricing (paid per destination — never describe it as no-cost):**
  - Branta's receive side is **paid per API call** (send-side wallet lookups are
    not charged). As of December 2026, Branta's Trial plan is **$0.02 per API call**
    with no monthly fee; Growth/Standard plans are custom-quoted.
  - Each registered destination counts as one call — registering both an Ark
    address and a BOLT11 invoice costs **2 calls (~$0.04/invoice on Trial)**.
  - Self-hosted products (like BTCPay Server and EBP) each operate as their own
    Branta platform with their own account and API key (manual light KYB/brand
    approval via Branta's Platform Request).
- **Wallet support:** Bark Wallet (Second's reference app, v0.13.0, Dec 2026),
  Arkade, and Manna support Branta send-side verification. Check whether EBP's
  recommended wallets (Noah, Arké) support Branta before mentioning them in UI
  copy.
- **SDK / dependency footprint:** The official `branta` crate (v4.8.0, MIT, MSRV
  1.75) is used directly. EBP's `reqwest` was moved to 0.13 at the same time
  (with the `query` feature) so only one HTTP/TLS stack is compiled.
- **Existing EBP building blocks already in place:**
  - Public `/brand/logo` endpoint and editable **Shop name** (`src/brand.rs`).
  - Authenticated encryption at rest for readable secrets (`SecretBox`,
    ChaCha20-Poly1305 with AAD in `src/secrets.rs`).
  - Add-only SQL migrations (`migrations/00NN_*.sql`, never editing shipped
    migrations).

## Hard rules

1. **Payments and `barkd` always win.** Branta must never run inline in invoice
   creation, checkout page rendering, watcher polling, payout sweeps, or shop
   webhooks. If Branta is slow or unreachable, checkout stays unchanged and
   invoices return at normal speed.
2. **Explicit owner approval before adding the outside connection & crate.**
   `AGENTS.md` restricts outbound calls to price lookups and the GitHub update
   check unless approved; update `AGENTS.md`, `docs/dev/THREAT_MODEL.md`, and
   user docs when shipping.
3. **Off by default, zero CLI, plain beginner words.** One optional card in
   Settings ("Wallet checkmark (Branta)"). Never put jargon ("API", "HMAC",
   "KYB", "endpoint", "webhook") in owner-facing screens.
4. **Honest about cost and third-party status.** Clearly state in Settings and
   docs that Branta is a separate paid company service requiring account
   approval and charging per payment code registered. Never write "free".
5. **Bill-shock protection.** Because every registered destination is billable
   (including public Pay Pages or a stolen WooCommerce API key), include a
   configurable safety cap (e.g. max registrations per hour/month) and clear
   rail/source controls so spam cannot create an unexpected Branta bill.
6. **Secrets never leak.** Store the Branta API key (and HMAC secret or
   `AddPaymentResult.secret` if required) encrypted via `src/secrets.rs`. Never
   log them, never return them to the browser beyond masked/connected state, and
   never include them in CSVs, receipts, or Doctor reports.
7. **Honest threat model.** A fully compromised EBP server holds the shop's
   Branta API key and can register attacker destinations under the shop's brand.
   Branta protects against fake/tampered checkout pages and unregistered
   addresses, **not** against a compromised payment server. State this plainly.
8. **No hand-rolled cryptography.** Use the official SDK or audited crates only.

## Gate 0 — Owner sign-off checklist (completed 20 December 2026)

1. **Owner approval + pricing confirmation:** Re-check Branta's current pricing
   and terms for self-hosted merchants (including whether Branta offers a
   self-hosted tier), explicitly approve the outbound connection + dependency,
   and finalize the Settings cost wording.
2. **Signet staging proof (signet only — staging and production are siloed):**
   - Create a Branta staging account, Platform Request, and staging API key.
   - Register an EBP signet invoice's Ark address and BOLT11 invoice.
   - Scan EBP's existing `ark.svg` and `ln.svg` QR codes in real Branta-aware
     wallets (Bark Wallet, Arkade, Manna; also check Noah and Arké) and confirm
     the shop name and logo appear (`match`), plus record wallet behavior for
     `unknown`, `tampered`, and `incomplete`.
   - Verify:
     - Branta's logo fetch from EBP's public HTTPS `/brand/logo` (and graceful
       name-only fallback when no logo is uploaded or fetch fails).
     - TTL behavior for 20-minute shop invoices and 24-hour manual invoices
       (covering EBP's 3-hour late-payment grace window, or documenting
       `unknown` behavior for late payers).
     - Whether `AddPaymentResult.secret` must be persisted for Ark/BOLT11.
     - Duplicate-submission / lost-response idempotency and whether HMAC is
       required.
3. **Owner product decisions:**
   - **Rails & sources:** Register both Ark + Lightning (2 calls/invoice) or one
     rail? Should public Pay Pages register by default or opt in separately?
     What default monthly/hourly registration safety cap?
   - **Checkout page:** Keep Checkout completely unchanged (wallet-side only),
     or add a quiet *"Verify this payment"* link (`verify_url`) once registered
     (zero external scripts/resources)?
   - **Final UI name & wording** for the Settings card.

## Architecture as built

- **Module (`src/branta.rs`):** Encrypted settings; the official `branta` SDK builds/encrypts payments (`PaymentBuilder` + `BrantaService::add_payment`), checks the API key (`is_api_key_valid`), and signs POSTs with HMAC when configured. Disabled by default with zero outbound calls when off or unconfigured. Play-money servers use Branta Staging; real-money servers use Production.
- **Lazy per-rail registration & minimum sats filter (`src/branta.rs`, `src/routes/checkout.rs`, `migrations/0029_branta_upgrade_and_cart_slug.sql`):** Checkout-driven invoices (`shop` and opt-in `pay_page` / multi-item carts) queue only Lightning (`bolt11`) when available (1 billable code) or Ark (`ark_address`) when Lightning is unavailable; viewing `GET /i/{id}/qr/ark.svg` lazily queues `ark_address` on demand (pure SQLite `INSERT OR IGNORE`, deduped via `idx_branta_outbox_invoice_dest` and `dedup_key`, zero network I/O on the QR response) and immediately wakes the background worker via `tokio::sync::Notify` (prioritizing interactive lazy Ark rows). Manual `invoice` creations continue registering both rails up front (2 codes when Lightning is available) because they can be shared directly as text, PNG, or PDF without opening `/i/{id}`. A toggleable minimum invoice size filter (`branta_min_sats_enabled`, default `"1"` / ON for new installs and preserved as `"0"` on upgrade for existing Branta-enabled servers via `0029`; `branta_min_sats`, default `10000` sats) skips smaller payments across both creation and lazy Ark registration.
- **Database (`migrations/0020_branta_outbox.sql`, `src/branta.rs`):** `branta_outbox` holds one row per registration attempt: invoice id, source, Ark address/BOLT11, dedup key, TTL/expiry, status, attempt count, next-retry timestamp, safe last-error summary, and timestamps, with startup-idempotent covering index `idx_branta_outbox_invoice_dest` on `(invoice_id, ark_address, bolt11)`. `used_this_month` counts billable destinations (Ark and BOLT11 each count as one) for registered rows, and the cap checks a row's destination count before sending it. Rows older than 40 days are pruned.
- **Background worker (`branta::run`, spawned in `main.rs`):** Wakes immediately on new outbox inserts and polls every 3 seconds as a fallback. Invoice creation and QR serving only insert a SQLite row; SDK HTTP calls happen in the background after commit. Covers WooCommerce/API invoices, manual invoices, fresh Lightning invoices, and Pay Pages (opt-in). Before each send it re-checks that Branta is still enabled with a key, Pay Pages verification is still enabled for `pay_page` rows (skipping queued rows as `skipped_disabled` when turned off), and the invoice is still payable (`pending`, or `underpaid` Ark-only while the 15-minute top-up window is open). It retries only HTTP 429 or connection errors (definitely not accepted); ambiguous transport/5xx failures are marked failed and not retried so they cannot double-register or double-bill. HTTP 401/403 records one Settings key/signing problem and halts retries until fixed.
- **Settings card (`assets/dashboard.html`, `assets/dashboard.js`, `src/routes/branta.rs`):** Off by default. Shows connected/usage state, masked key, recent failed registrations, Pay Pages opt-in, toggleable minimum payment amount (default ON at 10,000 sats), monthly safety cap, and a 3-step guide (staging dashboard on play-money servers, production on real-money). Turning on or changing settings requires the existing second step; the API key is encrypted at rest with `SecretBox` (`aad = "branta:api_key"`), never returned raw, logged, or put in backups in plaintext. On play-money servers the card says staging is used.
- **Environment config:** `EBP_BRANTA_HMAC_SECRET` (optional, HMAC signing; passed through `docker-compose.yml` and documented there). Branta staging vs production follows EBP's persisted `test`/`live` mode; there is no custom base-URL override.

## Tests

- Unit tests in `src/branta.rs`: environment selection, disabled-by-default no-op, encrypted key round-trip, Pay Pages opt-in, minimum sats threshold defaults/customization/toggle-off, `initial_destinations` & `source_for_invoice_source`, and monthly usage counting billable destinations rather than rows.
- `tests/branta_flows.rs`: drives the official SDK against a local mock on the SDK's Localhost environment: health check, disabled = 0 calls, per-destination cap enforcement, open `underpaid` top-up registration vs. `paid` `skipped_closed`, encrypted Ark+BOLT11 payload with zero PII, HMAC headers, 401 halt, no raw key exposure, and no duplicate POST when the local update fails after a successful Branta request.
- `tests/branta_enqueue_paths.rs`: route-level checks across shop invoices, manual invoices, fresh Lightning invoices, and Pay Pages verifying default 10,000-sat minimum filtering, LN-only initial registration, lazy Ark registration via `GET /i/{id}/qr/ark.svg` with dedupe, Lightning-off Ark-first fallback, Pay Page opt-in gating on both creation and lazy Ark, and admin API validation/toggling of `min_sats_enabled` / `min_sats`.
- `tests/e2e/branta_settings.py`: Settings card states at phone width (off defaults including 10,000-sat minimum ON, save/connected with custom minimum & cap, toggle minimum off, turn off, remove key, key/signing error), no external requests, no CSP errors or horizontal overflow. Customer Checkout is unchanged.

## Sources

- Branta website & GitHub: <https://branta.pro>, <https://github.com/BrantaOps>
- Case study, merchants using Guardrail:
  <https://brantaops.substack.com/p/case-study-merchants-implement-brantas>
- Manna wallet partnership:
  <https://bitcoinmagazine.com/business/manna-wallet-branta-guardrails-self-custodial-bitcoin-payments-now-show-verified-merchant-details>
