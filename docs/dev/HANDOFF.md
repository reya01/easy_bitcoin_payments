# Handoff — Easy Bitcoin Payments (EBP)

For a new developer or agent. Read this first, then [TECHNICAL.md](TECHNICAL.md).

## Where things stand (21 December 2026)

- **Latest release:** `v0.3.7-rc2` (pre-release, 20 December 2026, tagged at `ebc0c11`; built-in Help tab with ~35 deterministic plain-English answers and warning-to-help mapping, Get Paid tab on by default with Invoices & Pay Pages switches, larger framed logos across Dashboard / Checkout / Pay Pages & editable Shop name, 7 built-in WebP mascot celebration animations, comma-separator refusal on fiat Pay Pages, blank wallet-ID dedupe hardening, `.co.uk` DNS hint fix, `ring` constant-time comparison + `OsRng` cleanup, `rusqlite 0.44` & `caddy:2.11`, and settlement safety guard when `/wallet/rounds` is unreadable; verified on mainnet on 20 December 2026 with WooCommerce orders, Pay Pages, mascot animations, doctor report 8/8 OK, and penny-exact CSVs). No database schema change (stays at schema `19`); update the WooCommerce plugin too (version `0.3.7-rc2`). Earlier: `v0.3.7-rc1` (pre-release, 17 December 2026, tagged at `0333c02`; Bark `barkd 0.9.1` with native scheduled delegated refreshes, EBP's hand-rolled renewal scheduler retired, Pay Pages (renamed from Invoice Links) with adaptive Get Paid tab and two-decimal fiat display, bigger framed checkout logo, hidden Weekly wallet check until due, own-domain/help text fixes, forgiving Pay Pages amount parsing, admin sign-in error-message and button-recovery fixes, red-team hardening (id-less payments refused, Caddy XFF overwrite, sharded rate-limiter overflow, port-0 return URLs refused), and faster CI/browser tests. No database schema change (stays at schema `19`); update the WooCommerce plugin too (version 0.3.7-rc1). Earlier: `v0.3.6-rc1` (pre-release, 7 December 2026, tagged at `30ceda8`; Bull Bitcoin price source replacing CoinGecko in the default five plus configurable `EBP_RATES_SOURCES` / `rates_sources` requiring at least 2 sources, live checkout preview & auto-shrinking logos up to 500 KB shown on payment server screens too, branded paid receipt picture + Duplicate + Print/Save PDF on Invoices, smooth 6-second checkout auto-return, no false large-balance warning while an automatic sweep is upcoming, missing Settings icons fixed, batched Home status SQLite snapshot, asset `ETag`/`304`, bounded SQLite RAM/WAL, 3× idle watcher backoff when `barkd` notifications are healthy, stricter `barkd 0.9.0` client with pre-0.9 `flex::*` guesses removed, and split monolith modules ahead of v0.5 security audit; contains everything in `v0.3.5-rc1`; no database migration, no breaking change for `barkd 0.9.0`). Earlier: `v0.3.5-rc1` (pre-release, 5 December 2026, tagged at `b345aae`; Home can check that the server runs exactly the signed release, Home in your own currency, "Received so far", milestones, live payments with optional ka-ching, weekly phone summary, checkout logo and colour, backup-age line, and plugin minimums WordPress 6.8 / PHP 8.1 / WooCommerce 10.6). Earlier: `v0.3.4-rc5` (pre-release, 3 December 2026; "An invoice was paid" arrives on the phone as a green check mark at normal priority, phone notices go out within a second or two instead of up to a minute, the Alerts tab hides the phone-alert topic name until "Show topic name" and shows its parts as three folded rows, real-money servers keep a reminder to turn on two-step sign-in, and every answer carries `Cross-Origin-Opener-Policy` and `Cross-Origin-Resource-Policy` (`same-origin`); it contains everything in `v0.3.4-rc4`; no migration, no breaking change; signed the older way (cosign 2.6.1), certificate commit equals the tagged commit 8ef2131; verified: checksums, checksum signature and commit, image digest in the notes equals IMAGE_DIGEST, build record, plugin version, one tarball). Earlier: `v0.3.4-rc4` (1 December 2026; bookkeeping files (QuickBooks, Xero, monthly statement) now include every payment with a labelled "estimated value: please check" where the price was not known, the transfers file and the doctor report say "Sent later", a button makes a new phone-alert topic (password, then code or passkey, with a red warning), a stored price with an impossible number of digits can no longer give a wrong value; it contains everything in `v0.3.4-rc3`; no migration since 0.3.4-rc1; signed the older way (cosign 2.6.1) so rc1 and rc2 servers can read the signature; verified: checksums, signature and commit, image digest, build record, CI rebuilds). Earlier: `v0.3.4-rc3` (the Update button works again from every earlier version), Earlier: `v0.3.4-rc2` (cannot be installed with the Update button from an older version), `v0.3.4-rc1`, `v0.3.3-rc6`, `v0.1.0-rc1`, `-rc2`,
  `v0.2.0-rc1` to `-rc5`, `v0.2.1-rc1`, `-rc2`, `v0.2.2-rc1`, `v0.3.0-rc1` to `-rc4`, `v0.3.1`, `v0.3.2-rc1` to `-rc3`, `v0.3.3-rc1` to `-rc5`. The release process is in
  [RC_CHECKLIST.md](RC_CHECKLIST.md); [CHANGELOG.md](../../CHANGELOG.md) says what is in each.
- **On `main` after `v0.3.7-rc2` (unreleased):** schema `21` (migrations 20 `branta_outbox` and 21 `payout_address_pool`); the opt-in Branta wallet checkmark using the official `branta` SDK v4.8.0; opt-in passkey-first sign-in and approvals; the advanced CSV list of pre-generated on-chain payout addresses; mobile Share buttons; Argon2id for new admin password hashes (legacy PBKDF2 still verifies); request admission control, Pay Page quotas and checkout QR/logo caching (#585, #586); fuzz, property and mutation-testing additions; and the #568 graduation of Invoices, Pay Pages and Use your own address out of testing (all remain opt-in switches; the Get Paid tab is always visible). Reproducible builds cover the binary and musl download; the whole Docker image is still to do.
- **Experimental.** Signet (play money) is the default; mainnet is opt-in and has been tried end
  to end with small real money (Lightning and Ark payments, a real WooCommerce shop, payouts,
  renewals, restore, a full emergency exit). What is proven on real money and what is not:
  [MAINNET_RELEASE_STATUS.md](MAINNET_RELEASE_STATUS.md). How the code behaves in detail:
  [TECHNICAL.md](TECHNICAL.md).
- **What 0.3.0 is, in one paragraph:** 0.3.0 ran on **barkd 0.9.0** (now pinned to 0.9.1 since `v0.3.7-rc1`; every Ark send says `"method":"ark"`; native scheduled delegated refreshes handle renewals);
  every transfer to the owner's wallet is written to a **send journal** first and an unclear one stops all
  transfers until it is settled from the wallet's history or by the owner ("It arrived" / "It did not
  arrive"); the server sends the **whole balance** once it reaches a minimum and keeps nothing (the
  keep-an-amount setting is gone); the emergency withdrawal is **opt-in**, always takes everything, and only
  the 5,000-sat fee money stays; the emergency section on Settings is one plain "next step"; Home's Update card
  has the Console steps as a folded backup; rc3 adds the fixes from the full-repo review (setup only uses a
  wallet it made itself, stricter transfer, sign-in and Lightning checks, no lost shop events, the weekly wallet
  check covering a skipped week). The review and what was fixed or declined are noted in `CHANGELOG.md`.
- **What 0.3.3 adds (release candidates, 24 to 25 November 2026):** the **Invoices tab** (graduated out of testing in #568; still off by default), with owner-made invoices (a text and a picture to send, payable for 24 hours by Lightning or Ark; paid on real money by both on 24 November), invoice number and customer name columns, a reproducible-build check of the image, a calmer look (balance card, status pills, Settings in groups), a clearer "Where your money goes", and a fix for a repeated "invoice was paid" phone notice. Plan and status: [INVOICES.md](INVOICES.md).
- **barkd is pinned at 0.9.1** (checksums in both Dockerfiles, `mainnet-compat-check.yml`, the OpenAPI
  snapshot in `docs/barkd-openapi.json`). To move to a newer barkd, follow
  [BARKD_0_9_0_UPGRADE.md](BARKD_0_9_0_UPGRADE.md) (the recipe from the last move). The `bark-canary` workflow
  warns when a newer barkd appears.

## Working rules

- **Money safety comes first.** When in doubt, refuse and say why in plain words; nothing may move
  funds without the admin password and a second step.
- **Beginner-friendly, no jargon, no terminal.** The owner works from a phone. Every screen and
  message must make sense to a first-time shop owner.
- **The owner owns** tags, releases, GitHub settings, the DigitalOcean test server and anything
  that spends real money. Agents prepare PRs and docs; they do not tag or release.
- **CI is the compiler.** There is no local `cargo build` in the usual agent environment; push a
  branch and read the checks. Browser page tests (`tests/e2e/`) and `rustfmt` can run locally.
  A pull request that changes only documents skips the heavy checks (they run in full once it is merged to `main`); see `.github/CONTRIBUTING.md`.
- **Never commit real Bitcoin addresses** (treat them like personal data); use dummy ones.
- **Docs move with the code.** A change to behavior updates `CHANGELOG.md`, the user guide it
  touches, `TECHNICAL.md` and, if it needs a live check, the test sheet for
  the next release (see [RC_CHECKLIST.md](RC_CHECKLIST.md); older sheets are in the archive). Finished plans and dated reports go to [archive/](archive/README.md).

## Read first

1. [README.md](../../README.md): what this is. AI assistants: [AGENTS.md](../../AGENTS.md) first.
2. [TECHNICAL.md](TECHNICAL.md): the technical overview, API, config and security notes.
3. [START_HERE.md](../START_HERE.md): the beginner install; [UPGRADING.md](../UPGRADING.md): updating.
4. [KNOWN_ISSUES.md](../KNOWN_ISSUES.md): open issues and what has not been tested enough.
5. [RC_CHECKLIST.md](RC_CHECKLIST.md): what CI proves, what a person must do, how to cut a release candidate.
6. [.github/CONTRIBUTING.md](../../.github/CONTRIBUTING.md) and [docs/ebp.example.toml](../ebp.example.toml) (the TOML config keys; environment variables are in TECHNICAL.md).
7. [.github/SECURITY.md](../../.github/SECURITY.md) and [SILENT_PAYMENTS.md](../SILENT_PAYMENTS.md): reporting, and why payout cannot use silent payment addresses.
8. History, only if you need the why: [archive/](archive/README.md) (the mainnet plan, the Bark 0.9 review, drills and old checklists).

## Architecture decisions and WHY

- **barkd sidecar, not the Bark SDK.** EBP is a thin Rust client of Second’s
  reference Bark wallet daemon over its local REST API. WHY: barkd is built for
  server/webshop use, keeps wallet state and signing in one audited daemon, and
  lets EBP stay a single Rust binary + SQLite. The SDK would couple EBP to
  Bark’s internal Rust API and force wallet state into the payments process.
- **Nothing kept, Custody Level 0.** The server holds only a small “till” and sends the **whole balance** to the
  merchant’s own wallet once it reaches a minimum (hard floors: 1,500 sats for an Ark payout address, 50,000 for an on-chain one; the owner can choose more in Settings, from 19 November 2026). Before that date it kept 1,000 / 1,000,000 sats (`EBP_HOT_WALLET_CAP_SATS` / `EBP_ONCHAIN_SWEEP_CAP_SATS`, both removed on 19 November 2026; if still set they are ignored with a note at start-up) and sent only the excess. Nothing is kept back (the amount-to-keep setting was removed on 20 November 2026); with the opt-in emergency withdrawal on, the 5,000-sat on-chain fee money is protected. “Move my money now” ignores the minimum. WHY: passive Ark receive needs a server-side wallet,
  but the honest custody story is “minimize, cap, sweep home, document exactly.”
  (The on-chain exit-reserve warning was removed: it asked for more money on the server, against that principle.)
- **No upstream assumptions.** EBP works with Bark/barkd/Arké as they exist
  today. WHY: the spec explicitly assumes no upstream contributions and no
  upstream roadmap; missing capabilities are designed around inside EBP.
- **VPS-first, no Umbrel.** Supported deploy is Docker on a VPS with public IP,
  DNS, and TLS. WHY: the payment server must be reachable by stores and
  customers; home/Tor-only hosting is out of scope for v1.0.
- **Lightning via the ASP gateway.** Lightning receive is on by default and
  uses the Ark Service Provider’s Lightning gateway. WHY: Lightning wallets
  vastly outnumber Ark wallets today; the gateway is the only LN receive rail
  available without adding a separate node/swap provider. Fees are the payer’s
  and are shown when the live fee table is available.
- **Refunds out of scope for v1.0.** Bitcoin payments are final; the checkout
  page says so. WHY: refunds require a separate custody/approval model and are
  not needed to prove the payment loop.

## Verified live shapes

- Pointer: [`src/wallet/barkd/live_shapes.rs`](../../src/wallet/barkd/live_shapes.rs).
- Pinned against: **barkd 0.9.1** (the OpenAPI spec was taken from a running 0.9.0 daemon; the
  response shapes were first measured on 0.8.0 on signet, 1 to 3 November, and the mainnet
  drills of 15 to 16 November confirmed the Lightning, Ark, renewal, exit and restore shapes on
  real money). A real 0.9 send has still to confirm settling an unclear transfer from history.
- Covered: wallet mnemonic (`{"mnemonic": "…"}` under `--expose-mnemonic`),
  wallet connected (`{"connected": true}`), Lightning receive fee body, VTXO
  list empty shape (`[]`), and the other client-facing response bodies used by
  the watcher/settlement/setup paths — plus the REAL history-entry shape:
  receives carry `subsystem.kind`, `received_on[]` (destination objects:
  LN = type "invoice" + the BOLT11 string; amount in `amount_sat`),
  `metadata.htlc_vtxos` (dedupe key), `time.completed_at` (RFC 3339), and
  `status` ("successful" required before crediting). There is NO
  entry-level address/amount/id.
- **Crediting is FAIL-CLOSED**: an invoice is credited only on live-verified
  receive evidence (`subsystem.kind = "receive"`, non-empty `received_on`,
  or an explicit `direction: "receive"`). Round/send/board movements and
  signal-less entries NEVER credit; a refused payment-looking entry logs a
  loud pin-me warning. (EBP no longer takes regular on-chain payments, so the
  on-chain receive entry shape no longer matters for crediting.)
- Drift check: [`scripts/check_barkd_drift.sh`](../../scripts/check_barkd_drift.sh)
  verifies every `PATH_*` constant against
  [`docs/barkd-openapi.json`](../barkd-openapi.json) in CI (and fails loudly if
  the scanner itself matches nothing).

## Hardening + ops (added 2026-11-03)

- **Build guards**: the Dockerfile's dep-cache step (which builds a throwaway
  stub binary) deletes the stub after warming, refreshes source mtimes before
  the real build, and runs a usage smoke test — the stub-ship failure class
  that caused the 22h restart-loop cannot ship again
  ([docs/KNOWN_ISSUES.md](../KNOWN_ISSUES.md) has the full forensic record).
- **CI**: builds the release image for amd64 only (arm64 dropped on 17 Nov 2026 as too slow; planned back in 0.8, see the [roadmap](../ROADMAP.md)),
  shellchecks every shipped script, clippy `-D warnings`, drift check,
  tests. Verify CI is GREEN after every push — it once went red for a day
  unnoticed.
- **Backups**: the admin page's Settings → Download a backup gives one
  encrypted file (database, encryption key, and in managed mode the wallet
  folder). Nothing is automatic yet. The paper recovery words remain the
  only human-verifiable wallet backup.
- **Schema ownership**: the `settings` table (key/value/`updated_at NOT NULL`)
  is owned by `src/settings.rs`; `db.rs`'s `get_setting`/`set_setting` are
  aliases. Migration 0003 creates the table; 0004's `IF NOT EXISTS` copy
  no-ops. Never add a second settings implementation.
- **Wiring test**: `tests/routes_wiring.rs` serves the real composed router
  and asserts the checkout page's fetched routes (`/i/{id}/json` once slipped
  through unwired), the setup gate (503 pre-setup), and API auth (401).

## Drills performed and what they proved

- **Ark sweep drill.** Sent from the till to an Arké signet address; proved the
  settlement engine’s Ark-send path, cap trigger, and destination parsing
  (`ark1…` / `tark1…`) work against live barkd.
- **Lightning checkout drill.** Created a checkout invoice with LN enabled,
  paid the BOLT11 from a signet LN wallet, and watched the claim land as a VTXO.
  Proved the ASP-gateway receive path, BOLT11 attribution in
  `find_pending_by_address`, and the payer-fee behavior (5,020 sent for a
  5,000-sat invoice; payee receives the full invoice amount).
- **Byte Store purchase drill.** End-to-end store purchase against the hosted
  checkout; proved invoice creation, checkout polling, payment attribution,
  state transition, and signed webhook emission.

## What is open

The authoritative lists are [KNOWN_ISSUES.md](../KNOWN_ISSUES.md) and section 3 of
[MAINNET_RELEASE_STATUS.md](MAINNET_RELEASE_STATUS.md). Current headline items (21 December 2026):

1. **Real-money checks still to do:**
   - Finish the remaining invoice drill rows in [INVOICE_DRILL.md](INVOICE_DRILL.md): a Lightning payment after expiry, a part payment, and a cancelled-then-paid invoice (the fresh Lightning invoice step is play-money only).
   - Observe one native `barkd 0.9.1` scheduled delegated renewal on mainnet; confirm settling an unclear transfer from 0.9.1 history on a live send; try one fresh restore from a `v0.3.7+` `.ebpbackup` covering Pay Pages, branding, own-domain settings and two-step sign-in coming back off.
   - Try the post-`v0.3.7-rc2` features live after they reach a release: opt-in passkey-first sign-in/approvals, the opt-in Branta wallet checkmark, and the advanced CSV payout address pool.
   - Second's answers on Lightning claims and Ark server changes; independent security audit of the payment server and wallet integration before v0.5 (Issue #444).
2. **Owner decisions and actions:** public name before 1.0, repository settings (private vulnerability reporting, secret scanning and push protection, `main` ruleset, protected `v*` tags, commit signing), README comparison-table wording, held Dependabot PRs, and the decisions in [RC_CHECKLIST.md](RC_CHECKLIST.md) section 3.
3. **Later:** the v0.4 gate in [ROADMAP.md](../ROADMAP.md) (steady shops and invoices), then release candidates to 1.0. Invoices, Pay Pages and Use your own address are built and out of testing (opt-in); the own-domain helper shipped in 0.3.4 and was verified on mainnet on 12–13 December 2026. Shopify is after 1.0 ([SHOPIFY.md](SHOPIFY.md) is a plan); refunds, Lightning and Silent Payments payouts, and automatic backups/updates remain later work.

## Cold-start commands

```bash
cargo test --all --all-features
cargo run -- store create --name "My Shop" --webhook-url "https://shop.example.com/ebp"
cargo run -- serve
curl -sS http://localhost:8080/api/v1/health
docker compose up -d
docker compose logs --tail=200 ebp
```
