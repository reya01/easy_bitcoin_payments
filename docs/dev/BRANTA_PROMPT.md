# Prompt for the EBP coding AI — Branta integration (optional wallet checkmark), v2

You are working on **Easy Bitcoin Payments (EBP)** (`reya01/easy_bitcoin_payments`).
Read `AGENTS.md`, `CONTRIBUTING.md`, `docs/ROADMAP.md`, `docs/dev/HANDOFF.md`,
`docs/dev/TECHNICAL.md`, `docs/dev/REVIEWING.md`, `docs/dev/THREAT_MODEL.md`,
`docs/dev/BRANTA.md` and `docs/KNOWN_ISSUES.md` first; they win if anything here
disagrees with them. Branch, then PR, as `AGENTS.md` describes.

> **DRAFT FOR REVIEW — no code until the owner explicitly approves.**
> This adds a new outside connection (Branta), a new crate dependency and a
> third-party per-call fee. `AGENTS.md` requires the owner's approval for all
> three. `docs/dev/BRANTA.md` stays the source of truth and this plan is merged
> into it when approved.

## Background and audience

EBP is a self-hosted Bitcoin checkout for WooCommerce shops, for **beginners who
do not accept Bitcoin today because it is too hard**. They run it from a phone,
cannot use a command line, and cannot fix a broken server. A typical user runs
the $12/mo DigitalOcean droplet (2 GiB RAM, 1 vCPU) alongside barkd and Caddy.

Branta (`branta.pro`, `github.com/BrantaOps`) lets a customer's wallet show a
shop's **name and logo** when the customer scans a payment code — and, in newer
wallets such as Bark Wallet, warn when a scanned destination does not match what
the shop registered. EBP is the **receive** side: it registers each invoice's
Ark address and Lightning invoice with Branta; the customer's wallet does the
lookup and shows the card.

What is verified (checked 2026-12-17; re-check before coding):
- SDK: crate `branta` v4.8.0, MIT, Rust MSRV 1.75 (EBP requires 1.82), pulls
  reqwest 0.13.4 (a second reqwest next to EBP's 0.12), aes-gcm, uuid, etc.
- Destinations: `DestinationType::{ArkAddress, Bolt11}` are first-class. `ark1`/
  `tark1` and bolt11 are hash-ZK and looked up from the bare value, so EBP's
  current `ark.svg`/`ln.svg` QR payloads need **no change**.
- `add_payment` encrypts every destination it can (strict/zero-knowledge default;
  no separate strict flag call needed). SDK has `set_brand`,
  `set_description`, `add_metadata`, `set_ttl`, `is_api_key_valid`.
- Receive setup: Guardrail account → Platform Request (manual, light KYB review
  of the platform brand) → API key; HMAC secret only if Branta enables
  "Require HMAC". Branta's docs say self-hosted single-tenant products like
  BTCPay are **each their own platform with their own API key** — so one Branta
  account/key per EBP shop is the expected model.
- **Branta receive is PAID per API call.** As of the docs read: Trial plan
  $0.02 per API call (no monthly fee/minimum); Growth/Standard are quoted.
  "Each payment destination a business registers is one API call. Registering
  several destinations in one request counts as several calls." Send/lookup by
  wallets is free. **A shop registering both Ark and bolt11 pays for 2 calls per
  invoice (~$0.04/invoice on Trial).** No UI copy may say "free".
- Wallets: Bark Wallet (Second's reference app, v0.13.0, Dec 2026), Arkade and
  Manna support Branta send-side checks; verify which of EBP's recommended
  wallets (Noah, Arké) do too before promising anything in owner copy.
- EBP facts: `src/secrets.rs` encrypts readable secrets at rest
  (`SecretBox`, ChaCha20-Poly1305, AAD-bound, key file/`EBP_KEY_ENCRYPTION_KEY`);
  migrations are SQL files `migrations/00NN_*.sql` added only, latest is 0019;
  `GET /brand/logo` is public; invoice creation runs in `src/routes/invoices.rs`
  and `src/routes/manual_invoices.rs`; fresh Lightning invoices are issued by
  `issue_lightning` / `POST /api/v1/admin/invoices/{id}/lightning` and change the
  bolt11. `Invoice` has no `description` field (metadata_json, order_id; manual
  invoices have note/customer_name).

## Hard rules

1. **barkd and payments always win.** Branta must never be in the invoice
   creation, checkout, watcher, payout or webhook path. Invoice creation must
   return at the same speed even if Branta is slow or down.
2. **No new outside connection without owner approval.** `AGENTS.md`: the price
   lookups and GitHub update check are the only accepted outside calls. Branta is
   a new one; get the owner's explicit approval, then update the docs that state
   this rule and `docs/dev/THREAT_MODEL.md`/`docs/dev/BRANTA.md`.
3. **No new dependency without owner approval.** `branta` brings a second
   reqwest/TLS stack and new transitive crates. Update `Cargo.lock`, make
   `cargo audit` / `cargo deny` / reproducible builds pass.
4. **No extra steps for beginners / optional by default.** Feature is OFF by
   default. One Settings card, plain words, no jargon ("API", "key management",
   "HMAC", "KYB", "webhook", "endpoint" never appear on screens the owner reads).
   No CLI, no terminal, no helper script.
5. **Be honest about cost and what Branta is.** It is an optional, separate,
   paid company service with a manual approval step and a per-payment-code
   charge paid by the owner to Branta. Say so in plain words in the card and
   docs. Never write "free".
6. **No personal data to Branta.** Do not send customer names, notes, order
   IDs or anything identifying. Destinations are encrypted/ZK by the SDK; there
   is no amount field. Decide the minimal non-personal description (or none).
   Never commit real addresses, keys or secrets.
7. **Secrets never leak.** API key, HMAC secret, and any Branta `secret`:
   encrypted at rest through `src/secrets.rs`, never logged, never returned to
   the browser beyond "connected"/masked state, never in exports or CSV.
8. **Honest threat model.** A fully compromised payment server holds the shop's
   Branta API key and can register attacker destinations under the shop's brand
   — the checkmark is **not** proof the server is honest. Branta helps against
   unregistered/fake destinations and mismatched codes, and adds a positive
   brand signal. Write that plainly; do not overpromise.

## Gate 0 — Resolve before writing code

Do not start implementation until all of these are answered and recorded in
`docs/dev/BRANTA.md` (update the existing plan, do not create a parallel doc):

1. **Owner approval + cost:** confirm Branta's price/terms for self-hosted
   merchants (including both Ark + bolt11 = 2 calls per invoice); ask whether
   Branta offers a plan for EBP/BTCPay-style self-hosted users. Owner explicitly
   accepts the new outside connection, dependency and per-call cost. Record the
   exact cost wording for the Settings card.
2. **Staging proof (signet only for EBP testing; staging and production are
   siloed):** create a Branta staging account, Platform Request and API key.
   Create a staging EBP invoice; register Ark + bolt11; verify in a real
   Branta-aware wallet (Bark Wallet, Arkade, Manna at minimum) that scanning
   EBP's existing `ark.svg`/`ln.svg` QR shows the shop's name and logo (`match`).
   Record what the wallet shows for `unknown`/`tampered`/`incomplete`. Check
   whether Noah/Arké support Branta; say plainly if they do not.
   Confirm: logo fetch from EBP's public HTTPS `/brand/logo` (fallback to name
   only when it fails); TTL semantics for 20-minute shop invoices and 24-hour
   manual invoices (EBP still credits full late payments up to 3 hours after
   expiry — TTL must cover it or accept "unknown" for late payers); whether
   `AddPaymentResult.secret` must be stored for bolt11/ark; duplicate/lost
   response behavior; whether HMAC is required.
3. **Threat model update:** compromised server with API key, stolen shop API
   key creating many invoices (each registration is billable — add a cost cap or
   explicit limit), Branta outage/unknown/tampered semantics, no funds/keys ever
   touched. Decide whether the customer checkout page stays **identical** or
   gets a quiet "Verify this payment" link to `verify_url` (existing
   `docs/dev/BRANTA.md` previously wanted the quiet link; this plan's UI draft
   said zero changes — pick one and make every section and acceptance criterion
   agree).

## Build shape (only after Gate 0)

- **Dependency:** `branta = "=4.8.0"` (exact pin) in `Cargo.toml`; check
  `deny.toml`, `cargo deny`, `cargo audit`, reproducible build. Prefer existing
  tokio stub-server test patterns over adding wiremock.
- **New module `src/branta.rs`:** builds `BrantaService` from encrypted
  settings; disabled when no key or toggle off; production default; staging is
  developer config/env only, **not** a switch in the beginner UI. HMAC likewise
  developer/advanced config only (or only if Branta requires it — Gate 0).
- **Database:** new add-only migration `migrations/0020_branta.sql` (never edit
  shipped migrations). Add columns with defaults or a new table keyed by
  invoice: registration state (`none`/`pending`/`registered`/`failed`/`skipped`),
  `branta_payment_id`, `branta_verify_url`, attempts, next-retry time, safe
  last-error text, and an encrypted `branta_secret` only if Gate 0 says it is
  needed. Never plaintext secrets. Update `tests/upgrade/run_upgrade.py` with the
  data this touches.
- **Background outbox/worker only:** after the invoice is committed and
  payable-visible, a background task registers it. Never register inside
  invoice creation, never on page/status `GET`, never block checkout. Retries
  use persisted attempts, exponential backoff, a cap and a deadline (invoice
  expiry + late-payment grace); stop on disabled; invalid key stops retries and
  surfaces one quiet Settings line. Handle the success-but-lost-response case
  (avoid duplicate spam or document it).
- **Every rail-issuing path must register its destinations:**
  - shop API invoice create (`src/routes/invoices.rs`)
  - manual invoice create (`src/routes/manual_invoices.rs`)
  - fresh Lightning invoice (`issue_lightning` and `POST
    /api/v1/admin/invoices/{id}/lightning` / Invoices-tab refresh): the **new
    bolt11** must be registered; leaving it unregistered defeats the feature
  - payment links (`src/pay_links.rs`) if they mint invoices
  - register both Ark and bolt11 (each is a billable call); owner decides if
    both are registered or only one; document the cost per invoice
  - TTL covers the invoice's payment window + late grace; handle expiry/cancel.
- **Registration payload:** `PaymentBuilder::new()` with
  `.add_destination(ark_address, Some(DestinationType::ArkAddress))`,
  `.add_destination(bolt11, Some(DestinationType::Bolt11))`,
  `.set_brand(store_name, logo_url, None)` (absolute public HTTPS URL to
  `/brand/logo`, only when a logo exists; empty logo must not fail registration),
  `.set_ttl(...)`. No `inv.description`; keep description/metadata minimal and
  non-personal (or omit). Do not store/display the returned `secret` unless Gate
  0 requires it; if stored, use `SecretBox`.
- **Settings card (off by default):** plain words, "Wallet checkmark (Branta)",
  says it is optional, comes from a separate company called Branta, needs a
  Branta account with manual approval, and **costs money per payment code paid
  to Branta** (no "free"). Turning on shows 3 steps: make a Branta account
  (button opens Guardrail), ask Branta to approve your store (button opens the
  Platform Request form, with a ready-made sentence using store name + site),
  paste the key (password field + Save, checked with `is_api_key_valid`).
  States: Connected, Waiting for approval, key problem. No staging/HMAC switches
  in the beginner UI. Keep secrets out of client payloads/logs.
- **Admin invoice view:** optional quiet line "Branta: registered ✓" or nothing;
  no per-invoice actions.
- **Checkout page:** follow the Gate 0 owner decision exactly. If zero changes:
  no link, no badge, nothing new for any customer. If the quiet link is chosen:
  only when registered, plain "Verify this payment" wording in Branta's quiet
  style, no extra scripts, no external resource loads.
- **Failure UX:** Branta outage/slow response is invisible to checkout and
  invoice creation; no dashboard red; no alerts; no impact on payments. Only a
  rejected key after retries appears as the one quiet Settings line.

## Tests and gates (definition of done)

- Disabled/no key: zero outbound Branta calls; invoice creation/checkout
  behave exactly as today.
- Slow/down/fault: fault in the simulator or local stub proves invoice creation
  p95 and checkout are unaffected; state retries with backoff/cap/deadline.
- Fresh Lightning invoice path registers the new bolt11; expiry/cancel handled;
  both rails registered when enabled.
- Key validation: good key connects; bad key sets a quiet state and stops
  retries; no repeated billable calls.
- Secret handling: API key/HMAC/secret never in logs, admin payloads, CSV or
  exports; encrypted at rest; test the migration + upgrade from the previous
  release.
- Browser state tests in `tests/e2e/` for the Settings card (off, on, steps,
  connected, key error); display-only fixes still get browser tests.
- `cargo fmt`, SQL safety script, clippy, `cargo test --all --all-features`,
  `cargo audit`, `cargo deny`, reproducible image build, e2e, upgrade and
  restore, WooCommerce run all green; only add code after Gate 0 is signed off.
- Docs: merge this plan into `docs/dev/BRANTA.md`; update `CHANGELOG.md` under
  Unreleased, `docs/TECHNICAL.md`, `docs/KNOWN_ISSUES.md`, user guide/settings
  docs, threat model and the "outside calls" wording. State the paid third-party
  service, the encrypted/zero-knowledge what-is-shared facts, the threat-model
  limits and the no-block rule plainly.
- Staging verification recorded (wallet `match` with brand on EBP's existing
  QR, negative path); production only after Branta approves and the owner
  accepts.

## Open owner decisions (ask; do not assume)

1. Accept Branta's per-call cost and which plan; exact wording of the cost line.
2. Register both rails (2 calls/invoice) or one; any monthly/registration cap.
3. Checkout page: completely unchanged vs. quiet "Verify this payment" link.
4. Final UI name and wording.

## How to report back

Lead with what happened and what needs the owner's action. Say plainly anything
you could not verify (wallet support, logo fetch, TTL, secret need, pricing).
Keep it short, plain words, numbered steps where the owner must act, and say
which place each step happens in. Never create, move or delete tags; the owner
cuts releases.
