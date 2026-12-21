# Branta Guardrail v2 (optional integration — implemented, off by default)

**Status: implemented (off by default, zero outbound calls when off).**
Gate 0 was signed off by the owner on 20 December 2026:
- **Rails & sources:** Both Ark (`ark_address`) and Lightning (`bolt11`) on WooCommerce shop orders and manual invoices, with Pay Pages opt-in (off by default) and a default monthly safety cap of **500** registrations/month.
- **Checkout page:** Wallet-side only — Customer Checkout stays 100% unchanged with zero external links or scripts.
- **Dependencies:** Implemented directly in [`src/branta.rs`](../../src/branta.rs) using EBP's existing `reqwest 0.12`, `ring`, `hmac`, and `sha2` crates (zero new crates) with Guardrail v2 derived-key AES-256-GCM encryption verified against Branta's cross-SDK test vectors.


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
- **Pricing (paid per destination — never say "free"):**
  - Branta's receive side is **paid per API call** (send-side wallet lookups are
    free). As of December 2026, Branta's Trial plan is **$0.02 per API call**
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
  1.75) pulls `reqwest 0.13` alongside EBP's current `reqwest 0.12` (plus
  `aes-gcm`, `uuid`, etc.). Before adding it, upgrade EBP to `reqwest 0.13` (or
  check the latest `branta` crate) so we do not bundle two HTTP/TLS stacks.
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

## Gate 0 — Must complete before writing code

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

## Planned architecture (after Gate 0 sign-off)

- **Module (`src/branta.rs`):** Reads encrypted settings; completely disabled
  (zero outbound calls) when off or unconfigured. Production default; staging
  endpoint and HMAC (if optional) stay env/developer-only, never beginner UI
  toggles.
- **Database (new add-only migration):** Tracks per-invoice registration state
  (`none` / `pending` / `registered` / `failed` / `skipped`), `branta_payment_id`,
  `branta_verify_url`, attempt count, next-retry timestamp, safe last-error
  summary, and encrypted `branta_secret` only if Gate 0 requires it. Update
  `tests/upgrade/run_upgrade.py` alongside the migration.
- **Background outbox worker:**
  - Enqueues asynchronously after invoice commit — never inline on create or
    `GET` status/page requests.
  - Covers **every rail-issuing path**: WooCommerce/API invoices
    (`src/routes/invoices.rs`), manual invoices
    (`src/routes/manual_invoices.rs`), Pay Pages (`src/pay_links.rs`, if
    enabled), and **fresh Lightning invoices** (`issue_lightning` /
    `POST /api/v1/admin/invoices/{id}/lightning`) whenever a new BOLT11 is
    minted.
  - Persisted retries with exponential backoff, max-attempt cap, registration
    rate/budget cap, and expiry/cancel deadline. An invalid API key halts
    retries immediately and surfaces one quiet Settings status line (no Home red
    banner, no phone alert, no payment impact).
- **Settings card:** Off by default. Turning on walks through 3 plain steps:
  1. Create a Branta account (opens Guardrail).
  2. Request store approval (opens Platform Request with pre-filled shop name
     and site).
  3. Paste the key (password input + Save, verified via `is_api_key_valid`).
  States: Connected, Waiting for approval, Key problem.
- **Tests required before shipping:**
  - Disabled/unconfigured: zero outbound calls; identical checkout behavior.
  - Slow/unreachable Branta stub: invoice creation latency and checkout
    unaffected; outbox retries with backoff/cap/deadline.
  - Fresh Lightning invoice re-registration, expiry/cancel handling, and
    budget/rate cap enforcement.
  - Secret handling (encrypted at rest, never in logs/API responses/CSV/Doctor)
    plus `upgrade + backup/restore` coverage.
  - Mocked Playwright browser tests (`tests/e2e/`) for every Settings card state
    and Checkout (if the quiet link option is chosen).
  - Full CI green (`cargo audit`, `cargo deny`, reproducible builds, E2E,
    WooCommerce).

## Sources

- Branta website & GitHub: <https://branta.pro>, <https://github.com/BrantaOps>
- Case study, merchants using Guardrail:
  <https://brantaops.substack.com/p/case-study-merchants-implement-brantas>
- Manna wallet partnership:
  <https://bitcoinmagazine.com/business/manna-wallet-branta-guardrails-self-custodial-bitcoin-payments-now-show-verified-merchant-details>
