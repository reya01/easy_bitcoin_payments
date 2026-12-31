# Technical overview

For developers. Shop owners: start with [START_HERE.md](../START_HERE.md).

Easy Bitcoin Payments (EBP) is a single Rust binary plus SQLite that sits between
your store and Bitcoin. No custodian, no middleman, no software fees. Your keys,
your coins, your server.

This repository is at **v0.3.9-rc1** (a release candidate, 25 December 2026) and remains
**EXPERIMENTAL**: fresh setup defaults to mainnet (real bitcoin, with a permanent-choice
warning and confirmation checkbox) for small amounts, and signet (play money) stays selectable
on the setup page or pre-selected with `EBP_MODE=test`.
It has been tried end to end across 140+ live mainnet payments (see
[MAINNET_RELEASE_STATUS.md](MAINNET_RELEASE_STATUS.md)) but is unaudited and not for production. CI is the
source of truth for tests (it builds, runs `cargo test --all --all-features`, and runs the
browser tests in `tests/e2e/`, see [E2E_TESTING.md](E2E_TESTING.md)); test counts are not
written down here because they go stale at once.

The wallet layer talks to a [barkd](https://second.tech/docs/barkd_index.md) sidecar
(Second's reference Bark wallet daemon, **pinned to barkd 0.9.3**; the earlier 0.9.0 move is in
[BARKD_0_9_0_UPGRADE.md](BARKD_0_9_0_UPGRADE.md) and [archive/BARK_0_9_REVIEW.md](archive/BARK_0_9_REVIEW.md)) over its local REST API:
Ark and Lightning receive, a polling payment watcher with a persisted cursor, a per-coin
expiry queue, and a settlement engine that sends the whole balance to your own wallet once
it reaches a minimum. **EBP takes no regular (on-chain) payments**; the only on-chain things
are the payout to your own on-chain address and the emergency withdrawal. The barkd
request and response shapes EBP relies on are pinned in
[`src/wallet/barkd/live_shapes.rs`](../../src/wallet/barkd/live_shapes.rs) with shape tests, and
`scripts/check_barkd_drift.sh` checks every endpoint against the pinned OpenAPI in CI.

### Documentation map

For shop owners: [START_HERE.md](../START_HERE.md), [WOOCOMMERCE.md](../WOOCOMMERCE.md),
[KEEPING_WORDPRESS_SAFE.md](../KEEPING_WORDPRESS_SAFE.md), [OTHER_HOSTS.md](../OTHER_HOSTS.md),
[RECIPE_BACKUP.md](../RECIPE_BACKUP.md), [RESTORE_DRILL.md](../RESTORE_DRILL.md),
[UPGRADING.md](../UPGRADING.md), [IF_SOMETHING_LOOKS_WRONG.md](../IF_SOMETHING_LOOKS_WRONG.md),
[KNOWN_ISSUES.md](../KNOWN_ISSUES.md), [SILENT_PAYMENTS.md](../SILENT_PAYMENTS.md), [GLOSSARY.md](../GLOSSARY.md).

For developers (this folder):

- [HANDOFF.md](HANDOFF.md): one-stop context for a new developer or agent. Start here.
- Where things stand: [MAINNET_RELEASE_STATUS.md](MAINNET_RELEASE_STATUS.md) (what is proven on real money and what is not),
  [BARKD_0_9_0_UPGRADE.md](BARKD_0_9_0_UPGRADE.md) (the recipe for moving to a new barkd).
- Release and testing: [RC_CHECKLIST.md](RC_CHECKLIST.md), [INVOICE_DRILL.md](INVOICE_DRILL.md) (the real-money invoice checks for 0.4), [SIGNET_DRILL.md](SIGNET_DRILL.md) (the live checks CI cannot do; older test-day sheets are in [archive/](archive/README.md)), [E2E_TESTING.md](E2E_TESTING.md), [REPRODUCIBLE_BUILDS.md](REPRODUCIBLE_BUILDS.md).
- Security and wallet: [THREAT_MODEL.md](THREAT_MODEL.md) (who might attack, what stops them, where to look first), [REVIEWING.md](REVIEWING.md) (what the code already guards), [SHOP_COMPROMISE.md](SHOP_COMPROMISE.md) (what a hacked shop can and cannot do).
- Plans and design notes: [SHOPIFY.md](SHOPIFY.md), [BRANTA.md](BRANTA.md), [spec.md](spec.md) (the original spec).
- [archive/](archive/README.md): finished plans, reviews, drills and test notes, kept for history (the mainnet plan, the Bark audit and 0.9 review, the emergency-exit drill, the old checklists).
- [.github/CONTRIBUTING.md](../../.github/CONTRIBUTING.md), [docs/ebp.example.toml](../ebp.example.toml) (TOML config keys), [LICENSE](../../LICENSE).

---

## What ships today

- **Rust server** — axum 0.8 + SQLite (rusqlite, bundled), single binary, MIT licensed, CI on main and pull requests.
- **Invoice API** — create / get / list / cancel, authenticated with per-store API keys (hashed at rest); the shop's key can do only what a shop needs (see [SHOP_COMPROMISE.md](SHOP_COMPROMISE.md)).
- **Hosted checkout page** — static, mobile-first, live status polling, plain-language states. Lightning is the default; one box switches to Ark. Dollar amounts come from one stored Bitcoin price.
- **Invoices and Pay Pages** — an opt-in Invoices tab for making one-off payment requests (text, picture, 24-hour expiry) and public Pay Pages (`/pay`, `/pay/{slug}`) for tips, donations or fixed prices. Both are owner-enabled switches on the Get Paid tab; Pay Page visitor invoices are rate-limited and bounded per link and by open-invoice quota.
- **Payment watcher** — polls barkd's wallet history with a persisted cursor; address matching, idempotent payment recording, per-coin expiry queue, late and unmatched payments listed for the owner. A per-invoice wake path shortens checkout polling as soon as something changes.
- **Signed webhooks** — `X-EBP-Signature: t=<unix>,v1=<HMAC_SHA256>` with a replay window, a durable delivery queue with retries and a Resend button, and an hourly shop-side check that finishes orders whose notice was lost.
- **Payouts** — the whole balance goes to the owner's own wallet once it reaches a minimum (hard floor per kind of address); a payout-address change waits a day; "Move my money now" by hand; coins that are renewing are never sent. Advanced users can upload a CSV of pre-generated on-chain addresses so each on-chain sweep uses a fresh address (falling back to the single saved address when exhausted).
- **Emergency withdrawal** — opt-in, started by hand, with protected fee money (see "What stays on the server" below).
- **Admin page** at `/admin` (also `/dashboard`) — mobile-first: Home, Payments, Alerts, Connect, Get Paid, Help and Settings. Built-in **Help** tab (searchable answer book and deterministic warning explanations; `src/help.rs`, `GET /api/v1/admin/help`). Sign-in is the admin password plus two-step sign-in (authenticator app, recovery codes) and passkeys (beta); protected actions need the password plus a code or a passkey approval. An opt-in **Passkey-only** mode allows one-tap passkey sign-in and approvals with WebAuthn User Verification while keeping password + app code as a fallback.
- **Optional Branta wallet checkmark** — off by default. Registers Ark/Lightning destinations with Branta's official SDK so compatible customer wallets can verify the shop name; it never decides payments or blocks checkout. See [BRANTA.md](BRANTA.md).
- **Backup and restore** — one encrypted backup file plus the 12 recovery words; restore on a new server at setup.
- **Phone alerts** (ntfy) with per-payment or daily summaries (counts only, never amounts or addresses) and a weekly summary.
- **Updates from the Home tab** — a root helper outside EBP checks the signature and image and updates only after the owner confirms; `scripts/update.sh` does the same from the Console.
- **WooCommerce plugin** (`integrations/woocommerce/`), built and tested against a real WordPress in CI.
- **Config** — env vars plus an optional TOML file, with sane defaults.
- **Deployment** — a pasted setup block on a DigitalOcean droplet (public IP, DNS, TLS), or Docker Compose on any VPS; the container runs read-only with no extra powers.

### The wallet layer: the barkd sidecar

Payments run through a **barkd sidecar** — Second's reference Bark wallet
daemon — on the internal network. barkd holds the keys (Custody Level 0: a
small "till" on the server that is sent whole to your own wallet once it reaches a
minimum; everything the server sends is already yours). The server authenticates with a bearer token:

```bash
# barkd generates the token on first start and stores it in its datadir.
export EBP_BARKD_TOKEN="$(barkd --datadir /path/to/bark secret show)"
```

The token is env-only (`EBP_BARKD_TOKEN`), lives in the deployment env / a
`.env` file next to the compose file, and is never logged. Rotate it with
`barkd secret refresh` + a restart of both daemons. `--expose-mnemonic` stays
off on the compose service; the setup wizard's one-time backup ceremony runs
a separate temporary barkd WITH the flag, reads `GET /wallet/mnemonic` exactly
once, then removes it — the words are never stored or logged by EBP.

Without a token the server boots on a stub wallet (deterministic
placeholder addresses, no payments observed) so development and tests never
need a running barkd.

---

## Quickstart

Requires Rust 1.82+ to build (the exact toolchain 1.100.0 is pinned in `rust-toolchain.toml`).

```bash
# 1. Create a store. The API key is printed once — save it.
cargo run -- store create --name "My Shop" --webhook-url "https://shop.example.com/ebp"
cargo run -- store list
cargo run -- admin set-password         # forgot the admin-page password? reset it here
cargo run -- admin reset-2fa            # lost your phone and your backup codes? turns two-step sign-in off (and removes passkeys)
cargo run -- store rotate-key            # lost your API key? mints a new one, shown once

# 2. Start the server.
cargo run -- serve
```

The server listens on `http://localhost:8080`.

```bash
# 3. Create an invoice.
curl -sS -X POST http://localhost:8080/api/v1/invoices \
  -H "Authorization: Bearer ebp_sk_..." \
  -H "Content-Type: application/json" \
  -d '{
        "order_id": "wc-1234",
        "fiat": { "currency": "EUR", "amount": "42.00" },
        "expiry_minutes": 20
      }'
```

The response contains `checkout_url`, `ark_address`, `lightning_invoice` and
`lightning_fee_estimate_sat` (when Lightning is on), `amount_sats`, the locked `rate`, and
`expires_at`. There is no on-chain address: EBP takes no regular Bitcoin payments. Open `checkout_url` on a
phone — that is the customer's page.

```bash
# 4. Read it back (the source of truth for your store).
curl -sS http://localhost:8080/api/v1/invoices/inv_... \
  -H "Authorization: Bearer ebp_sk_..."

# 5. List, filter, cancel.
curl -sS "http://localhost:8080/api/v1/invoices?status=pending&limit=20" \
  -H "Authorization: Bearer ebp_sk_..."
curl -sS -X POST http://localhost:8080/api/v1/invoices/inv_.../cancel \
  -H "Authorization: Bearer ebp_sk_..."

# 6. Health.
curl -sS http://localhost:8080/api/v1/health
```

### With the barkd sidecar

```bash
# 1. Run barkd (see https://second.tech/docs/barkd/install.md) and get its token.
barkd --datadir ~/.bark-ebp &
export EBP_BARKD_TOKEN="$(barkd --datadir ~/.bark-ebp secret show)"

# 2. Point ebp at it and start the server.
export EBP_BARKD_URL="http://127.0.0.1:3000/api/v1"
cargo run -- serve

# 3. Open http://localhost:8080/setup and let the wizard create the wallet.
#    The wizard only uses a wallet it made itself: a wallet that was already
#    in barkd's folder (made by hand, or by anyone else) is refused, because
#    someone else may hold its recovery words. Start barkd on an empty folder.
```

With the sidecar running, invoices get a real Ark address and a Lightning invoice
(best effort, via the ASP gateway), the watcher polls `/history` (barkd's current history
endpoint) with a persisted cursor, and the settlement engine sends the whole balance to
`EBP_SETTLEMENT_DESTINATION` (or the payout address saved in Settings) once it reaches the minimum.

---

## API

For a concise 5-minute integration walkthrough (`curl`, Node.js, and Python copy-paste examples plus webhook signature verification), see [docs/API_QUICKSTART.md](../API_QUICKSTART.md).

Shop API routes authenticate with `Authorization: Bearer <api key>`; `/api/v1/health` is public. Owner/admin routes use the admin session cookie (plus CSRF header for writes), or a static `EBP_ADMIN_TOKEN` bearer where the row says so.

| Method | Path | Purpose |
| --- | --- | --- |
| `POST` | `/api/v1/invoices` | Create an invoice (fiat-priced or sats-priced); optional `return_url` (http/https) adds a "Back to the shop" link on the checkout page |
| `GET` | `/api/v1/invoices/{id}` | Fetch one invoice (store-scoped; shop Bearer keys are further scoped to `source = 'shop'` invoices only) |
| `GET` | `/api/v1/invoices?status=&since=&limit=&offset=` | List invoices (shop Bearer keys list `source = 'shop'` invoices only) |
| `GET` | `/api/v1/invoices.csv` | Payments export (CSV; includes what the wallet actually received next to what was credited, and the invoice number and customer name as the last two columns, empty for shop orders; shop Bearer keys export `source = 'shop'` invoices only) |
| `GET` | `/api/v1/admin/invoices` | Invoices tab (owner session): list, newest first; `q` searches number and customer name. Each invoice carries `payments` (oldest first: `rail`, `amount_sats`, `detected_at`, `counted`, `reason`, `handled`, and `unmatched_id`: the Alerts row of a payment that was not counted, so the invoice can mark it handled through `POST /api/v1/unmatched-payments/{id}/resolve`), joining `payments` and the `unmatched_payments` rows that name it, plus `late_sats` and `late_at` for money that was not counted. The CSV adds `late_sats` and `late_at` |
| `POST` | `/api/v1/admin/invoices` | Invoices tab: make an invoice (`sats` or `fiat`, `note`, `invoice_number`, `customer_name`; payable for 24 hours, `manual_invoice::OPEN_SECS`; the Lightning invoice asks for the time left and the Ark server may shorten it); refused while the tab is off |
| `GET` | `/api/v1/admin/invoices/settings` | Invoices tab: on or off, next number, customer names used before, store name, open hours, default currency, the currencies with a current price, the Ark server name (real-money mode only) and test mode; `prices` (price of one bitcoin in each of those currencies), `usd_per_btc` and `largest_sats` (largest invoice so far) let the page ask "is this right?" before an unusually large invoice (about $500 or more, or over 10 times the largest so far) |
| `POST` | `/api/v1/admin/invoices/enabled` | Turn the Invoices tab on or off (`{"enabled": true}`) |
| `GET` | `/api/v1/admin/invoices/{id}` | One invoice from the Invoices tab as it is now (404 for a shop order). The page asks every 15 seconds while an open invoice is on screen, so it turns Paid by itself; it stops when the invoice closes or the tab changes |
| `GET` | `/api/v1/admin/invoices/{id}/print` | Printable invoice view (self-contained HTML + `/assets/invoice-print.css`, used by Print / Save PDF) |
| `GET` | `/api/v1/admin/pay-links` | Pay Pages tab (owner session): list saved Pay Pages, their URL, switches and open-invoice usage |
| `POST` | `/api/v1/admin/pay-links` | Pay Pages tab: create a Pay Page (slug, title, optional amount/currency, return URL, visitor note) |
| `POST` | `/api/v1/admin/pay-links/enabled` | Turn the Pay Pages feature on or off (`{"enabled": bool}`) |
| `POST` | `/api/v1/admin/pay-links/{id}/toggle` | Pause or resume one Pay Page |
| `DELETE` | `/api/v1/admin/pay-links/{id}` | Delete one Pay Page |
| `GET` | `/api/v1/admin/address` | Use your own address (`docs/OWN_DOMAIN.md`): the switch, main and backup addresses, the server's IP (from its sslip.io name), the suggested `pay.<shop domain>`, the record to add, the move's step, watch and backup days left, failures, and the host the shop last called with its key |
| `POST` | `/api/v1/admin/address/enabled` | The Settings switch (`{"enabled":bool}`) |
| `POST` | `/api/v1/admin/address/check` | `{"name"}`: does the name reach this server yet? Resolves it with the server's own resolver, spots Cloudflare's proxy, then fetches a one-time `/.well-known/ebp-check/<token>` page over plain http through the name. Changes nothing on the web server |
| `POST` | `/api/v1/admin/address/serve` | Checks again, then asks the address helper to serve the name next to the current address (Caddy gets its certificate) |
| `POST` | `/api/v1/admin/address/make-main` | `{"code"?}` (second step when two-step sign-in is on): checks the name over https with a valid certificate, then makes it the main address; the old one stays as the backup |
| `POST` | `/api/v1/admin/address/go-back` | The backup becomes the main address again |
| `POST` | `/api/v1/admin/address/keep-backup` | Postpones giving up the backup by 7 days |
| `POST` | `/api/v1/admin/address/cancel` | Before the switch only: stop the move and stop serving the new name |
| `GET` | `/.well-known/ebp-check/{token}` | Public: answers with the token while a check runs (random, 30 minutes). Caddy passes this path on over plain http for any host name; every other plain-http request is redirected to https |
| `POST` | `/api/v1/admin/invoices/{id}/lightning` | A fresh Lightning invoice, about 10 minutes after the old one ran out |
| `POST` | `/api/v1/admin/invoices/{id}/cancel` | Cancel an invoice made on the Invoices tab |
| `GET` | `/api/v1/admin/invoices.csv` | Invoices export: number and customer name first |
| `GET` | `/api/v1/admin/settlements.csv` | Transfers and upkeep export (CSV, oldest first; **admin session or `EBP_ADMIN_TOKEN`**): transfers to your own wallet and routine upkeep, with status, destination and note, and `sent_later` ("Sent later" for a held-back transfer that went out with a later one) |
| `POST` | `/api/v1/invoices/{id}/cancel` | Cancel a pending invoice (shop Bearer keys may cancel `source = 'shop'` invoices only) |
| `GET` | `/api/v1/unmatched-payments?limit=&offset=` | Payments that could not complete an order: part payments after expiry, extra payments on a paid order, or anything more than 3 hours late (needs merchant action). Each row has `source` (`shop`, `manual`, or `none` for money at an address of no payment request: reason `unknown_address`, or `exit_fees` (written already handled) for an address shown by `/admin/exit/deposit-address`, remembered in `own_addresses`). Every Lightning invoice ever issued is kept in `ln_invoice_history` (migration 0017), so a payment to a replaced one still finds its request. Rows for an invoice from the Invoices tab carry `invoice_number` and `customer_name`; a new row for a manual invoice queues the phone notice `invoice_paid_late` once (**admin session only**) |
| `POST` | `/api/v1/unmatched-payments/{id}/resolve` | Mark a late payment as handled (**admin session only**; the shop's API key is refused) |
| `GET` | `/api/v1/webhook-deliveries?status=&limit=&offset=` | Webhook delivery log (this store; includes additive `endpoint_id`, `endpoint_label`, `endpoint_active`) (**admin session only**) |
| `POST` | `/api/v1/webhook-deliveries/{id}/resend` | Queue a delivery again (refused if a custom endpoint is paused or deleted) (**admin session only**) |
| `GET`, `POST` | `/api/v1/admin/webhook-endpoints` | List or create opt-in custom HTTPS webhook endpoints (up to 5 per store; signing secret returned once; **admin session only**, `POST` requires admin password + 2FA / passkey step-up and sits behind the password brake) |
| `POST`, `DELETE` | `/api/v1/admin/webhook-endpoints/{id}/{toggle,rotate,test}`, `/api/v1/admin/webhook-endpoints/{id}` | Pause/resume, rotate secret (requires admin password + 2FA / passkey step-up behind the password brake), send test ping (returns additive `delivery_id`), or delete a custom webhook endpoint (**admin session only**) |
| `GET` | `/api/v1/audit-log?limit=&offset=` | Security trail: key/webhook changes, resends, resolved late payments (**admin session only**) |
| `PUT` | `/api/v1/stores/webhook` | (**admin session + password + 2FA / passkey step-up**, behind the password brake) Set/clear the store's webhook URL; issues the signing secret once (`rotate_secret` to replace) |
| `GET` | `/api/v1/admin/version` | Current version, whether a newer release exists, open-order count (**admin session only**) |
| `POST` | `/api/v1/stores/webhook/test` | (**admin session only**) Send a harmless `webhook.test` notification to the store's webhook |
| `POST` | `/api/v1/stores/rotate-key` | (**admin session + password + 2FA / passkey step-up**, behind the password brake) Revoke all API keys for the store and issue a new one (shown once) |
| `GET` | `/api/v1/admin/status` | Operator view: counters, settlements, till (**admin session or `EBP_ADMIN_TOKEN`**; 404 if no admin token and no session). Each `checks` row adds `help_topic` (the `src/help.rs` answer-book topic id) so Home can link a warning to its explanation; additive |
| `GET` | `/api/v1/admin/doctor` | Shareable doctor report: diagnosis with secrets and addresses removed (**admin session or `EBP_ADMIN_TOKEN`**) |
| `GET` | `/api/v1/admin/exports/summary` | Accounting export summary: available kinds and row counts (**admin session or `EBP_ADMIN_TOKEN`**) |
| `GET` | `/api/v1/admin/exports/{kind}` | Accounting export file (QuickBooks, Xero, monthly statement, transfers; **admin session or `EBP_ADMIN_TOKEN`**) |
| `GET` | `/api/v1/admin/help` | **Built-in Help answer book** (**admin session or `EBP_ADMIN_TOKEN`**, read-only): static Rust data from `src/help.rs`, no database/network/log access and no telemetry. `?q=` searches titles/questions/keywords/cause/steps deterministically in Rust (empty/stop-word query returns all in curated order; `?topic=<id>` or `?warning=<id>` opens one article). Returns `version`, `query`, `count`, `total`, `topics`, `warnings` (every `home_check` / `phone_alert` / `phone_notice` id → topic and any existing UI action location), and `index` (`id`, `title` for related labels). Existing actions are named by their current screen/button, never duplicated |
| `GET` | `/api/v1/admin/settlements` | Recent transfers to the owner's wallet (**admin session or `EBP_ADMIN_TOKEN`**) |
| `GET` | `/api/v1/payout` | The saved payout address and any pending change (**admin session only**) |
| `GET` | `/api/v1/health` | Server, database, wallet, ASP reachability |
| `GET` | `/i/{id}` | Hosted checkout page (`Cache-Control: private, no-store`, ETag/304 supported) |
| `GET` | `/i/{id}/qr/{rail}` | QR SVG for the selected rail (cached; ETag/304 supported) |
| `GET` | `/i/{id}/json` | Full invoice JSON (fetched once by the checkout page; `Cache-Control: private, no-store`) |
| `GET` | `/i/{id}/status` | Checkout status JSON (polled by the page; woken per invoice when something changes; `Cache-Control: private, no-store`) |
| `GET` | `/i/{id}/rails` | Backwards-compatible public JSON of which ways to pay this order offers (Lightning, Ark; `Cache-Control: private, no-store`; the built-in checkout page reads `/i/{id}` and `/i/{id}/json`) |
| `GET` | `/r/{token}` | Permanent printable buyer receipt page (256-bit capability token, `private, no-store`, `noindex, nofollow`, uniform 404 when unknown/revoked/unpaid) |
| `GET` | `/assets/embed.js` | Optional zero-dependency Pay Page button helper served with `Cross-Origin-Resource-Policy: cross-origin` (all other assets stay `same-origin`) |
| `GET` | `/brand/logo` | Public shop logo (ETag/304 supported; 404 when no logo is uploaded) |
| `GET` | `/pay`, `/pay/{slug}` | Public Pay Pages directory and one Pay Page (read-only, rate-limited) |
| `POST` | `/pay/{slug}` | Create an invoice from a public Pay Page (cross-site POSTs refused; per-IP and global caps; per-link and open-invoice quotas) |
| `GET` | `/setup`, `/setup/status` | First-run wizard page and state while setup is incomplete |
| `POST` | `/setup/*` | Setup wizard actions (wallet create/restore, recovery-words check, store, payout check); protected by the one-time setup code and a brute-force brake |
| `GET` | `/admin`, `/dashboard` | Merchant admin page (password login; session cookie + CSRF; `Cache-Control: no-store`) |
| `POST` | `/admin/login`, `/admin/login/passkey`, `/admin/logout`, `/admin/password` | Admin session endpoints; `GET /admin/session` reports login state |

### Admin page routes

Unless noted, all are `POST` and need a signed-in session and the CSRF header. Anything that changes who can sign in, changes where money goes, starts/claims an emergency withdrawal, changes the shop webhook or rotates the shop API key (`PUT /api/v1/stores/webhook`, `POST /api/v1/stores/rotate-key`), adds/rotates custom webhook endpoints, or changes/disables Branta also needs the admin password and a second step (an app code, a recovery code, or `pk:<ticket>` from a passkey approval; in opt-in Passkey-only mode a one-tap passkey approval with WebAuthn User Verification satisfies it, with password + app code still available as the fallback). By design, `/admin/sweep` ("Move my money now") requires only a signed-in session and CSRF (no password/second step) because funds can only go to the owner's already-saved payout address, never to a new address. Every route that checks the password sits behind the password brake (`tests/password_brake_guard.rs` fails the build if one does not). `GET /admin/session` reports login state.

| Group | Routes |
| --- | --- |
| Payouts | `/admin/payout` (change address, waits a day), `/admin/payout/cancel`, `/admin/payout/min` (send minimum), `/admin/sweep` ("Move my money now"), `/admin/transfer-outcome` (settle an unclear transfer); `/admin/payout/pool/upload` (CSV of on-chain addresses, max 512 KiB), `/admin/payout/pool/clear`, `/admin/payout/pool/cancel` |
| Emergency withdrawal | `/admin/exit/status`, `/admin/exit/optin`, `/admin/exit/deposit-address`, `/admin/exit/prepare`, `/admin/exit/start`, `/admin/exit/cancel`, `/admin/exit/claim`, `/admin/exit/leftover` |
| Sign-in and passkeys | `/admin/login`, `/admin/login/passkey`, `/admin/login/passkey/begin`, `/admin/login/passkey/finish`, `/admin/logout`, `/admin/password`; `/admin/2fa/status`, `/admin/2fa/skip`, `/admin/2fa/start`, `/admin/2fa/confirm`, `/admin/2fa/disable`; `/admin/passkeys/status`, `/begin`, `/finish`, `/remove`, `/disable`, `/mode`, `/stepup/begin`, `/stepup/finish` |
| Shop | `/admin/pause`, `/admin/keylock/status`, `/admin/keylock/save` |
| Brand and settings | `/admin/brand/status`, `/admin/brand/name`, `/admin/brand/accent`, `/admin/brand/logo` (PNG/JPEG/WebP, max 500 KiB), `/admin/brand/logo/remove`, `/admin/display-currency`, `/admin/price-sources` |
| Alerts, Branta and reconcile | `/admin/alerts/status`, `/enable`, `/disable`, `/test`, `/activity`, `/weekly`, `/new-topic`; `/admin/branta/status`, `/admin/branta/save`, `/admin/branta/disable`; `/admin/reconcile/status`, `/admin/reconcile/done` |
| Backup and update | `/admin/backup`, `/admin/backup/check`, `/admin/update/check`, `/admin/update/apply`, `/admin/update/verify` |

### Built-in Help answer book (`src/help.rs`)

The Help tab is static curated content bundled in Rust and versioned with the release (`version` in the API answer is `crate::VERSION`). `TOPICS` holds complete articles with a plain-English `cause`, ordered `steps` whose `place` always names the device or website, an optional `existing_action` naming an existing control's location, optional technical `details`, `related` ids and a `source` guide. `WARNINGS` maps every emitted warning class to a topic: Home check ids scanned from `src/health_checks.rs`, phone-alert rule keys and one-off notices from `src/alerts.rs`. Tests scan those sources so adding a warning without an explanation fails; a fixed sheet of real beginner questions pins search quality. The browser only renders and searches through `GET /api/v1/admin/help` (never decides money or explains warnings itself), and Home warning links use the additive `help_topic` field on `/api/v1/admin/status`. There is no model, no new dependency, no new outside connection and no extra RAM; the later local-AI helper is not built here.

### Invoice states

```
pending → paid | underpaid | overpaid | expired | cancelled
underpaid → paid | overpaid | expired
```

`overpaid` is treated as paid. An underpaid invoice keeps accepting payments
for 15 minutes after the first partial payment (and never past its own
expiry); if the total reaches the invoice amount it becomes `paid` (or
`overpaid`). A top-up after that window lands in Unmatched payments for you to
reconcile. Refunds are out of scope for v1.0 — Bitcoin payments are final, and the
checkout page says so.

### Webhooks

Every delivery carries:

```
X-EBP-Event: invoice.paid
X-EBP-Idempotency-Key: inv_...:invoice.paid:61000
X-EBP-Signature: t=1700000000,v1=<hex HMAC_SHA256(secret, "<t>.<body>")>
```

Stores must verify the HMAC with their per-store secret, reject timestamps older
than 5 minutes, dedupe on the idempotency key, and treat
`GET /api/v1/invoices/{id}` as the source of truth before fulfilling.

Deliveries go through a durable outbox (round-robin interleaved by target and
dispatched in 4-way concurrent waves so one slow endpoint cannot stall shop
notices): first attempt immediately, then retries after 30 s / 5 min / 30 min /
2 h / 12 h, up to 6 attempts total, honouring numeric `Retry-After` on 429/503.
Merchants may also configure up to 5 opt-in custom HTTPS webhook endpoints
(`src/webhook_endpoints.rs`, off by default) for Pay Page or invoice events:
custom endpoints require `https://` unless private targets are enabled for local
testing, accept plain `200 text/html` acks unless the first 4 KiB look like an
HTML document, fail fast on permanent 4xx codes (keeping 401/403/408/429
retryable; legacy WooCommerce shop webhooks continue retrying all HTTP error
codes), and queue pending rows while paused until resumed.
`GET /api/v1/webhook-deliveries` exposes the delivery log and
`POST /api/v1/webhook-deliveries/{id}/resend` queues a one-tap re-send (same idempotency key).

---

## Configuration

Resolution order: built-in defaults → optional TOML → `EBP_*` environment
variables. See [`docs/ebp.example.toml`](../ebp.example.toml) for the TOML keys; the table below lists the environment variables and defaults.

| Variable | Default | Meaning |
| --- | --- | --- |
| `EBP_BIND_ADDR` | `0.0.0.0:8080` | Listen address |
| `EBP_DATABASE_PATH` | `./data/ebp.sqlite3` | SQLite file |
| `EBP_PUBLIC_BASE_URL` | `http://localhost:8080` | Used to build checkout links |
| `EBP_PUBLIC_ALIASES` | unset | Extra full URLs this server also answers on (comma separated), normally written automatically by the own-domain helper while the old `sslip.io` address is kept as a backup |
| `EBP_DEFAULT_EXPIRY_MINUTES` | `20` | Rate-lock lifetime |
| `EBP_DEFAULT_CURRENCY` | `EUR` | Fallback currency |
| `EBP_ONCHAIN_SWEEP_MAX_FEE_SAT_VB` | `50` | An automatic on-chain withdrawal waits until network fees are at or below this (sat/vB). The manual "move my money now" button ignores it |
| `EBP_WATCHER_INTERVAL_SECS` | `10` | Wallet poll interval: the safety net. The watcher also reads the history the moment barkd answers its `GET /notifications/wait` long-poll (`src/wallet/notifications.rs`, `src/wake.rs`), so payments are normally seen within a second |
| `EBP_LOG_LEVEL` | `info,tower_http=info` | `tracing` filter |
| `EBP_KEY_ENCRYPTION_KEY` | unset | 64 hex chars (32 bytes). Key that encrypts stored secrets at rest (shop and custom webhook secrets, TOTP secrets, the Branta API key, buyer receipt tokens, and CSV payout-pool addresses; ChaCha20-Poly1305). Unset = a 0600 `ebp.key` file is created next to the database. Generate with `openssl rand -hex 32`; keep it OUTSIDE the data volume in production |
| `EBP_CHECKOUT_POLICY_URL` | unset | Refund policy link on checkout |
| `EBP_CHECKOUT_ACCENT_COLOR` | `#f7931a` | Checkout branding |
| `EBP_BARKD_URL` | `http://127.0.0.1:3000/api/v1` | barkd sidecar REST API |
| `EBP_BARKD_TOKEN` | unset | barkd bearer token (`barkd secret show`); env-only |
| `EBP_SETTLEMENT_DESTINATION` | unset | Merchant's Ark or on-chain sweep destination. Checked at startup like any saved address: a typo or an address for the wrong network (mainnet on a test server, or the reverse) stops the server from starting |
| `EBP_SETTLEMENT_INTERVAL_SECS` | `300` | Settlement engine cadence |
| `EBP_CONFIG` | unset | Path to an extra TOML config file (see `docs/ebp.example.toml`) |
| `EBP_RENEWAL_LEAD_TIME_SECS` | `604800` | Lead time before a VTXO's expiry for EBP's expiry-warning queue (`vtxo_expiry.renew_by`). Coin renewals themselves are handled by `barkd 0.9.1+`; EBP no longer runs a renewal scheduler |
| `EBP_LIGHTNING_RECEIVE_ENABLED` | `true` | LN invoice per checkout invoice |
| `EBP_MODE` | unset (`live` on fresh `/setup`; `test` fallback for legacy/CLI installs without `server_mode`) | Optional override for the setup page's initial network: `live` (mainnet, real bitcoin, experimental — the setup page's default with a warning and confirmation box) or `test` (signet, play money). Once the wallet exists, the choice made on the setup page is saved (`server_mode` setting) and always wins over `EBP_MODE`, because a wallet belongs to one network for good. |
| `EBP_RATES_TIMEOUT_SECS` | `4` | How long each Bitcoin-price source gets to answer. The price is fetched in the background (see "The Bitcoin price" below), so this never slows a page down |
| `EBP_RATES_SOURCES` | unset (the default five) | Which Bitcoin-price sources to ask, as a comma separated list: `mempool`, `blockchain`, `kraken`, `coinbase`, `bullbitcoin` (not case sensitive; `rates_sources = ["mempool", "bullbitcoin"]` in the config file). Unset means mempool.space, blockchain.info, Kraken, Coinbase and Bull Bitcoin. At least two sources are required for resiliency; fewer than two, an empty list, an unknown name or a name twice stops the server at startup and says why. See "The Bitcoin price" below |
| `EBP_MAX_EXPIRY_MINUTES` | `1440` | Upper bound on invoice lifetime |
| `EBP_WEBHOOK_TIMEOUT_SECS` | `10` | Webhook delivery timeout |
| `EBP_WEBHOOK_ALLOW_PRIVATE` | unset | `1` lets webhook URLs target loopback/private addresses, and turns off the connection-time check that a website name points at a public address (local dev, or a shop on your own private network; env-only, not in the TOML) |
| `EBP_MAX_INVOICE_SATS` | `100000000` | Largest single payment request the server accepts (1 up to 21 million BTC in sats; the shop's key cannot raise it) |
| `EBP_INVOICE_RATE_LIMIT_PER_MIN` | `60` | New payment requests one shop key may make per minute; over it the server answers 429 `rate_limited` (`0` disables) |
| `EBP_PUBLIC_RATE_LIMIT_PER_MIN` | `120` | Per-client request limit on public routes (`/i/*`, `/r/{token}`, `/brand/logo`, `GET /pay`, `GET /pay/{slug}`; `0` disables) |
| `EBP_TRUST_PROXY_HEADERS` | `false` | Use `X-Forwarded-For` as the rate-limit client key (only behind a proxy that overwrites it) |
| `EBP_UPDATE_CHECK` | `true` | Let the admin page check the public releases page for a newer version (one anonymous cached request). EBP never updates itself |
| `EBP_MANAGED_BARKD` | `false` (`true` in the default Docker image) | EBP runs the barkd wallet daemon itself, so setup needs no token copying or terminal commands. The default root `docker-compose.yml` and Dockerfile managed stage enable it |
| `EBP_ALLOW_INSECURE_SETUP` | `false` | The setup wizard refuses to run over plain `http://` on a non-local address (your recovery words and keys would cross the network unprotected). Set `true` only on a trusted LAN or for throwaway testing |
| `EBP_SETUP_TOKEN` | unset | Optional fixed setup code for automation. Normally leave it unset: until setup is finished the server makes a one-time **SETUP CODE** on every start, prints it where the server runs (`docker compose logs ebp`), and the setup page asks for it |
| `EBP_ADMIN_TOKEN` | unset | Optional static bearer token for read-only operator routes (`GET /api/v1/admin/status`, `/doctor`, `/settlements`, `/settlements.csv`, `/exports/summary`, `/exports/{kind}`, `/help`; 404 when unset and no admin session). It does not sign anyone in to the admin page; that is the password, two-step sign-in and passkeys |
| `EBP_PAYOUT_CHANGE_DELAY_SECS` | `86400` | How long a payout-address change waits before it applies. On a real-money (live) server it is never shorter than 24 hours: a smaller value is ignored (logged at start-up, shown on Home and in the doctor report) and a longer one is kept. On a test (signet) server `0` = at once, for the drills and tests |
| `EBP_ALERTS_SERVER` | `https://ntfy.sh` | The ntfy server phone alerts use unless the owner saved another one in Settings |
| `EBP_BRANTA_HMAC_SECRET` | unset | Optional HMAC signing secret for platforms using Branta's Require HMAC mode (passed through `docker-compose.yml`); only used when the Branta wallet checkmark is turned on |
| `EBP_BARKD_BIN` | `barkd` | Path of the barkd program in managed mode |
| `EBP_UPDATES_DIR` | `/updates` | Where the update helper's request and answer folders are mounted |

**Retired settings.** `EBP_HOT_WALLET_CAP_SATS` and `EBP_ONCHAIN_SWEEP_CAP_SATS` (and `hot_wallet_cap_sats` / `onchain_sweep_cap_sats` in the config file) were removed on 19 November 2026. If still set they are ignored, and the server says so when it starts. The one rule for what stays on the server is the emergency-withdrawal opt-in below.

**What stays on the server, and when the rest is sent (from 19 November 2026).** By default the server keeps **nothing**: when the till holds at least the **send minimum**, the whole balance goes to the payout address in one send. That also leaves no small "change" coin behind (Bark 0.9 can refuse to spend coins under about 1,300 sats). The minimum has a hard floor per kind of payout address, `payout::Rail::floor`: **1,500 sats for Ark** (`ARK_MIN_FLOOR_SATS`) and **50,000 sats for on-chain** (`ONCHAIN_MIN_FLOOR_SATS`). The owner can raise either in **Settings → Where your money goes → When to send my money** (`POST /admin/payout/min` with `kind` `ark` or `onchain` and `min_sats`; null goes back to the floor): signed in, CSRF, admin password, second step when on, in the password-brake group; takes effect at once; security log `payout.min_changed`. Stored as `ark_sweep_min_sats` / `onchain_sweep_min_sats`; a stored value under its floor is ignored. Under the floor the route answers 400 with a plain explanation (`payout::floor_message`) before the slow password check, and the page shows the same words. An automatic on-chain send also waits for `EBP_ONCHAIN_SWEEP_MAX_FEE_SAT_VB`. "Move my money now" ignores the minimum and the fee limit.

Coins that the wallet has registered for a renewal round are never sent: barkd can list them as spendable for up to about an hour. The automatic transfer waits (and forgets its refusal) while any such coin is in a round, for at most `REQUESTED_GIVE_UP_SECS` (2 hours); "Move my money now" sends only the free coins and says so if nothing else is left.

**The emergency withdrawal is opt-in.** The setting `exit_opt_in` (`emergency_exit::opted_in`) is off by default; `POST /admin/exit/optin` (`on` true/false, password, code) turns it on (needs two-step sign-in, like the withdrawal itself) or off (password, plus a code when two-step is on; refused while a withdrawal runs). While it is on:

1. There is no way to keep Ark money back (removed 20 November 2026; the old `sweep_cap_sats` setting and `/admin/payout/cap` route are gone, and an old stored value is simply never read). Sweeps always send everything that is free, and an emergency withdrawal takes out everything on the server. By default little is there between sends, so there may be little to withdraw (the IF_SOMETHING_LOOKS_WRONG guide says so).
2. The server keeps at least `RESERVE_FLOOR_SATS` (5,000) of regular Bitcoin in barkd's own on-chain wallet for exit fees. No sweep touches it, and Home warns when the confirmed amount is under the floor.
3. `POST /admin/exit/leftover` (the **Send back what is above 5,000 sats** button) returns the extra: `emergency_exit::leftover_plan` takes the confirmed balance, less 5,000, less the fast network fee rate times `LEFTOVER_FEE_VBYTES` (600), padded by `LEFTOVER_FEE_PAD_PERCENT` (150%), and refuses with an explanation when under `MIN_LEFTOVER_SEND_SATS` (1,000) would be left to send. It sends through barkd `POST /onchain/send` (`{destination, amount_sat}`).

**Send journal (`wallet::settlement`).** Every Ark send or on-chain offboard first writes a `settlements` line with status `sending` (detail: the coin ids for an offboard), then updates it to `broadcast`. A clear refusal (error answer, connection never opened, update-needed text) deletes the line and goes through `record_failure` as before. A possibly-delivered request (`send_outcome_unknown`: timeout, "request failed", unreadable answer) leaves the line `unknown`; a `sending` line found at the start of a cycle (a restart mid-send; sends run one at a time under `CYCLE_LOCK`) counts the same. While one exists no transfer is sent, timer or button: `settle_from_history` marks it `broadcast` when barkd's history has exactly one outbound entry naming the destination, with an amount up to 10,000 sats above ours and a time not older than the attempt minus 5 minutes, and `failed` for an on-chain send whose named coins are all still free 10 minutes on; anything else waits for the owner (`POST /admin/transfer-outcome`, `arrived` or `not_arrived`, session only, audit `transfer.outcome`). One `transfer_unknown` phone notice per line (`transfer_unknown_alerted`). Home check id `transfer_unknown`.

**Payment-save trouble (`watcher`).** A non-permanent failure while recording a payment sets `payment_save_trouble_at` (cleared by the next clean tick), queues `payment_not_saved` once after 300 seconds, and shows the Home check `payment_not_saved`. A permanent rejection (`BadRequest`/`Conflict`) is parked in `unmatched_payments` with reason `could_not_be_recorded`.

While it is off, or once a withdrawal has been started, the same route sends everything through barkd `POST /onchain/drain` (the button reads **Send leftover to my address**). It is refused while a withdrawal is still running (the money may be needed for fees). Its destination is the address saved when the withdrawal started, never a later one.

Starting, stopping and claiming a withdrawal, and any exit already in progress, never depend on the switch, so an emergency is never blocked by it. The technical rules for starting one are unchanged: at least `MIN_EXIT_SATS` (50,000) on the server, a fresh fee estimate worth it (`MIN_FEE_MULTIPLE` 2), and confirmed fee money that covers the fees (`RESERVE_MIN_SATS` 1,500 is the technical minimum; 5,000 to 10,000 is recommended).

---

### The Bitcoin price

One price, one path (`src/rates.rs`). A background task asks the configured public
sources (five by default: mempool.space, blockchain.info, Kraken, Coinbase, Bull Bitcoin) at once every 10
minutes, 4 seconds each, for USD, EUR, GBP, CHF, CAD, AUD and JPY, takes the median per
currency, and stores it in memory and in the `settings` table (`btc_price`) so a restart
keeps it. Everything else only reads the stored value, so no page or API call ever waits on
an outside website. The same price writes "1,000 sats ($0.40)" and converts orders priced in
a currency into sats (an order can be a little cheaper or more expensive than the very latest
price: accepted, in exchange for never failing because of a price site).

Which sources are asked can be chosen with `EBP_RATES_SOURCES` (see the settings table above).
The default is all five named here; at least two sources must be configured so startup fails
closed instead of running on a single source. `bullbitcoin` uses Bull Bitcoin's public
`getRate` call (`POST https://www.bullbitcoin.com/api/price`, JSON-RPC, one request per
currency; it quotes USD, EUR, CAD and AUD only, and the market `indexPrice` is used, not the
quote with Bull's own spread). The other four sources quote all seven currencies, so GBP, CHF
and JPY still have four sources by default. If you choose a custom two-source list that
includes `bullbitcoin`, currencies Bull Bitcoin does not quote only have the other source's
answer and cannot be set from nothing (one already stored is still kept up to date within 5%
of the last price).

- Any sources failing is fine; none answering keeps the last good price.
- A new price more than 25% from one under an hour old waits for the next round.
- After 24 hours without a refresh the price is dropped: dollars disappear and currency-priced
  orders get a 503 `unavailable` (sats-priced orders are unaffected). Home warns after one hour.
- There is no built-in table of prices, in any mode. At 10-minute pace each source sees about
  4,300 requests a month; one request per source returns all currencies (Bull Bitcoin: one
  request per currency it quotes).

## Docker (VPS-first)

The supported deployment is a Docker Compose stack on a VPS with a public IP. The recommended, beginner-tested path is [DigitalOcean with a pasted setup block](../START_HERE.md); `./scripts/start.sh --https` adds the free padlock address automatically (bundled Caddy); home/Tor-only hosting is out of scope.

```bash
docker build -t easy-bitcoin-payments .
docker run --rm -p 8080:8080 -v ebp-data:/data easy-bitcoin-payments
docker run --rm -v ebp-data:/data easy-bitcoin-payments store create --name "My Shop"
```

The image runs as a non-root user, stores its database on the `/data` volume,
and exposes a healthcheck against `/api/v1/health`. `docker-compose.yml` also runs it
with a read-only filesystem (writable: `/data` and a 64 MB no-exec `/tmp`), all Linux
capabilities dropped and `no-new-privileges`; Caddy keeps only `NET_BIND_SERVICE`.
`scripts/verify_container_lockdown.sh` checks this on a running stack (CI runs it with
`--with-barkd`, which also starts barkd in a throwaway folder under the same limits).

---

## Development

```bash
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all --all-features
```

Every module with logic has unit tests: the invoice state machine, API-key
hashing and authentication, webhook HMAC signing and verification, fiat→sats
conversion, database migrations, and the watcher's payment application path.

---

## Security notes

- **API keys are hashed at rest** (SHA-256) and shown exactly once at creation.
- **Secrets are never logged.** Webhook secrets and API keys do not appear in
  log lines or error responses.
- **Secrets are encrypted at rest** (shop and custom webhook secrets, TOTP secrets,
  the Branta API key, buyer receipt tokens, and CSV payout-pool addresses;
  ChaCha20-Poly1305, random nonce, associated data bound to the record)
  with `EBP_KEY_ENCRYPTION_KEY`, or a `0600` key file `ebp.key` beside the
  database when unset. Set the env key from outside the data volume in
  production: the key file only protects against leaks of the SQLite file alone.
  Back the key up separately from the database (docs/RECIPE_BACKUP.md); if it is
  lost, re-issue secrets with `PUT /api/v1/stores/webhook {"rotate_secret": true}`
  and re-enter the Branta key. Rows from older versions are encrypted
  automatically at startup. Sensitive in-memory buffers (keys, passwords, backup
  plaintext and decrypted secrets) are wiped with `zeroize` when dropped or no
  longer needed.
- **No customer PII is required.** An invoice needs an amount and an opaque
  order reference.
- **Transparent outside connections.** `Settings → Get help` produces the
  read-only doctor report, whose **Connections and privacy** section lists the
  configured Bitcoin price sources and whether they answered, the update check,
  shop notifications, custom payment notifications (on/off with the count of
  active endpoints, without exposing URLs or secrets), phone alerts and Branta
  (off, staging or production), and states that no other outside services are
  contacted (no telemetry, analytics, outside scripts, fonts or images). The
  same summary is additive under `connections` in `GET /api/v1/admin/status`.
- **Custody (Level 0).** barkd holds the keys on the server; the server's
  bearer token can spend what the till holds but cannot touch anything already
  sent to your wallet. The whole balance goes out automatically once it reaches
  the minimum (and ahead of coin expiry), so a compromised server can steal at
  most what is in the till at that moment, plus the fee money if the emergency
  withdrawal is on. The payout address takes a day to change and a change needs
  your password and a second step, and a hacked shop cannot do either
  ([SHOP_COMPROMISE.md](SHOP_COMPROMISE.md)).
- **Sign-in and protected actions.** The admin password (16+ characters, a small
  block list refuses obvious ones; new password hashes use Argon2id with OWASP's
  19 MiB / t=2 / p=1 settings, and legacy PBKDF2-HMAC-SHA256 hashes still verify),
  two-step sign-in with an app code and recovery codes, and passkeys (beta,
  `src/passkey.rs`). Every screen that checks
  the password sits behind one brake: 5 wrong tries a minute and 30 an hour per
  device (a try that succeeds is given back, `ratelimit::limit_failed_tries`, so
  doing several things in a row is never held up),
  20 a minute in total for everyone not signed in, and three wrong codes in a row
  pause code tries for longer each time. A code approves one protected action.
  `tests/password_brake_guard.rs` fails the build if a route that calls
  `verify_login_slow(` is outside the braked group in `src/routes/mod.rs`.
- **Passkeys.** WebAuthn with no attestation and ES256 (checked with `ring`).
  Challenges live only in memory, are single use, expire after two minutes and are
  tied to their purpose and to the signed-in session. A passkey approval for a
  protected action is a one-use ticket tied to the session it was made in
  (`passkeys::ticket_binding`), handed back as `pk:<ticket>` in the action's code
  field. Passkeys sit on top of the app code (it must be on first); the recovery
  codes cover both, and `ebp admin reset-2fa` removes passkeys too. An opt-in
  **Passkey-only** mode lets sign-in and protected approvals use a passkey with
  WebAuthn User Verification in one tap, keeping password + app code available
  behind a fallback control so the owner is never locked out.
- **The container is locked down.** Read-only filesystem, no extra Linux powers,
  `no-new-privileges`, and memory/PID/CPU caps (EBP+barkd share 1,536 MB and 512
  PIDs; Caddy 256 MB, 0.5 CPU and 256 PIDs); see "Docker" above and
  `scripts/verify_container_lockdown.sh`. Caddy applies short header/body
  timeouts, a 32 KiB header cap and per-path body caps (64 KiB normally, 260 MB
  for backup/upload routes), and every response carries `Permissions-Policy`
  disabling camera, microphone, geolocation, payment and USB. Unexpected handler
  panics are caught and returned as a clean 500 response.
- **No inline code in the pages.** The checkout, admin and setup pages load their
  script and stylesheet as files from the server (`assets/<page>.js` and
  `assets/<page>.css`, compiled in and served by `src/routes/page_assets.rs`), so
  the Content-Security-Policy is `script-src 'self'; style-src 'self'` with no
  `'unsafe-inline'`: a script injected into a page would not run. Keep it that way:
  no `<script>` without `src`, no `<style>` blocks, no `style=""` attributes and no
  `onclick=""`-style handlers. Setting styles from a script (`el.style.x = ...`) is
  fine. A Rust test checks the pages and the header, and the browser tests serve
  the real policy and fail on anything it blocks.
- **No public uploads.** The only pictures EBP shows are the success mascots and
  task animations in `assets/mascot/` (13 PNG names plus 7 animated WebP names),
  compiled into the program and served from a fixed list (`GET /assets/mascot/<name>`);
  an unknown name is a plain 404, and every other method gets 405. The checkout page
  picks its success mascot from the payment id and only ever builds image addresses
  from that fixed set. A test (`mascot_art_is_built_in_read_only_and_cannot_be_uploaded`)
  guards this. The Home tab reuses one of these pictures (the weightlifter) for a short cheer
  when a payment arrives: it reads the payments list the Payments tab already reads, at most
  once a minute, and ignores every failure (`tests/e2e/payment_cheer.py`). To change the art,
  change the files in the repository and release a new build.
- **Admin/setup file input is limited and authenticated.** The only uploads are a
  shop logo (`POST /admin/brand/logo`, PNG/JPEG/WebP, max 500 KiB), a CSV of
  pre-generated on-chain addresses (`POST /admin/payout/pool/upload`, max 512 KiB)
  and encrypted backup files for check/restore (`POST /admin/backup/check`,
  `POST /setup/restore-backup`). None is reachable without the signed-in admin
  session (or the setup wizard gate); each has its own body-size limit and is
  re-validated server-side.

---

## License

MIT. See [`LICENSE`](../../LICENSE).

## EBP vs. BTCPay Server: an honest comparison

EBP and BTCPay Server share a mission: self-hosted, self-custodial, free Bitcoin
payments with no middleman between you and your customers. They differ in the
generation of technology underneath. BTCPay is a first-generation implementation:
Lightning channels, a mandatory full node, and a C#/.NET codebase with roughly
seven years of accretion. EBP is a second-generation attempt: Ark instead of
channels, a single Rust binary instead of a monolith, and a design target of a
merchant who has never opened a terminal. Both positions carry real tradeoffs.
This section states them bluntly, including where EBP loses.

| | BTCPay Server | EBP |
| --- | --- | --- |
| Stack | C#/.NET monolith, ~7 years of accretion | Rust, single binary + SQLite |
| Payment rails | Real Lightning channels + on-chain | Ark via a barkd sidecar; Lightning via the ASP gateway; no customer on-chain rail (on-chain is only for payouts and the emergency exit) |
| Inbound liquidity | Required — the #1 Lightning merchant pain | None — Ark receive is passive |
| Bitcoin node | Full node required | None |
| Ops weight | Heavy: chain sync, channel management, multi-service updates | One binary + one sidecar; no chain sync |
| Wallet model | Server-held Lightning keys | Small till, swept whole at a minimum to your own wallet — hot by design, and the UI says so |
| Setup | Sysadmin-grade | Paste one block of text, no terminal |
| Lightning trust | Zero third party on the payment path | ASP dependency + gateway trust window until round refresh |
| Feature breadth | POS, crowdfunding, pay buttons, plugins | Invoice API, checkout, WooCommerce plugin, invoices, Pay Pages |
| Maturity | Thousands of merchants in production | Pre-release |
| Management | Desktop-first | iPhone-first |

### Where BTCPay wins — stated honestly

- **Real Lightning channels.** No third party sits on the payment path. EBP's
  Lightning receive runs through the ASP's gateway and carries a trust window
  until the received VTXO is refreshed in a round, and Ark itself depends on
  the ASP for liveness and coordination. On trust-minimization, BTCPay wins.
- **Battle-tested maturity.** Thousands of merchants, years in production,
  edge cases found and fixed. EBP is pre-release — barkd's response shapes
  have fixture tests, but no independent audit yet.
- **Ecosystem breadth.** In-person POS app, crowdfunding, pay buttons, a
  plugin system. EBP ships an invoice API, a checkout page, and store
  connectors; POS-lite is v1.x.

If you are a trust-minimization purist, use BTCPay.

### Where EBP wins

- **No node, no channels, no inbound liquidity.** Nothing to sync, nothing to
  open, nothing to rebalance. The #1 operational barrier to accepting
  Lightning payments does not exist here.
- **Setup for people who have never opened a terminal.** Paste one setup block
  into DigitalOcean (or run the short Compose steps); no terminal is needed for
  the supported beginner path.
- **iPhone-first management.** Payments, settlement, the expiry queue, and
  health alerts are designed to be handled from a phone. If a flow cannot
  be completed on a phone, it does not ship.
- **Smaller breach blast radius.** The server holds a small till that is sent whole to your own wallet once it
  reaches a minimum (1,500 sats with an Ark payout address, 50,000 with an on-chain one), automatically — the UI
  calls it "cash in a till; we empty it into your vault automatically." A
  compromised server can steal the float, not a full Lightning node's hot
  wallet.
- **A modern, maintainable codebase.** One Rust binary and a SQLite file are
  easier to audit, reason about, and patch than a large C# solution stack.

### Who should pick which

Pick **BTCPay** if you want maximum trust-minimization on Lightning, need
in-person POS or crowdfunding today, or already run a node and are comfortable
as a sysadmin. If you enjoy running a full node, BTCPay is the better tool
for you.

Pick **EBP** if you run (or want to run) an online store, have no node and do
not want one, do not want to manage channels, value running the whole
operation from an iPhone, and accept the ASP and gateway trust windows
documented in the spec.

EBP trades protocol purity for accessibility on purpose — [spec.md](spec.md)
documents every tradeoff in full.

### Incidents inform design

In August 2026, a BTCPay Server vulnerability let unauthenticated attackers
read LND admin macaroon files, and they drained merchants' Lightning channels
(foundationdevices.com and others confirmed losses). The failure class:
a high-value signing credential reachable through the web tier, guarding a
hot wallet whose size is a *requirement* of Lightning (channels must hold
liquidity). EBP is designed against that failure class:

- The server-side wallet is a **small till**, sent whole to your own wallet once it reaches a minimum (1,500 sats
  with an Ark payout address, 50,000 with an on-chain one). A compromised server exposes the
  float, not the vault.
- **You do not have to trust the ASP with your funds — only for liveness.**
  Ark is self-custody: you hold the keys to your VTXOs. The Ark Service
  Provider coordinates payment rounds and keeps the service responsive; it
  cannot spend your money. If the ASP disappears or misbehaves, you take
  your funds home with a unilateral exit — slower, but yours. The worst an
  ASP can do to you is *stall* you, not steal from you.
- The barkd bearer token is the one server credential, bound to loopback,
  never logged, and its blast radius is the small till — not a full Lightning
  node's hot wallet and channels.

The honest counterweight: EBP is unaudited, pre-release, and adds the ASP
liveness dependency. To be precise about the security claim: **we do not
think EBP is more secure than BTCPay Server.** We think it is **lower risk,
on purpose** — an intentional tradeoff that puts a smaller amount of money
in harm's way and constrains what the exposed components can do. A smaller
attack surface with a smaller prize is not the same thing as a stronger
vault; it is a different bet, made deliberately and documented in
`spec.md`.

