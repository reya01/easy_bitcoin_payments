# Umbrel app + outbound-only WooCommerce pull mode (brainstorm, not promised)

**Status: brainstorm and written design notes only — not scheduled and not promised.**
There is no Umbrel packaging or pull-mode code in this repository, and we are not
guaranteeing this will ever be built.

**Caveat on EBP's focus:** EBP's primary mission is helping **beginners** accept Bitcoin
as easily as possible from a phone, with one curated path (DigitalOcean). Buying or
maintaining home hardware departs somewhat from that focus — for someone starting from
zero, a small cloud VPS is still cheaper and simpler on day one than buying an Umbrel.
We record the design here so we do not lose the research, and will only consider building
it after 1.0 if it stays genuinely simple and does not dilute the beginner path.

## Scope boundaries (decided for this brainstorm)

- **Umbrel only.** No Start9, no RaspiBlitz, no custom Raspberry Pi OS image, and no
  spare Android phone app.
- **Zero third-party relays.** The merchant must never depend on a community relay or
  central proxy they do not control.
- **Zero breaking changes.** Existing Direct (VPS) WooCommerce connections, migrations,
  APIs, and backups stay untouched. Pull mode is strictly opt-in (zero outbound bridge
  calls when off).
- **Zero CLI** for setup or updates.

## Why Umbrel + outbound pull mode is interesting

Many Bitcoiners already run an Umbrel at home, and run into two walls with BTCPay on
Umbrel: Lightning channel/liquidity management, and exposing Umbrel to public shoppers
without `.onion` links, Cloudflare Tunnel (which terminates TLS), router port-forwarding,
or renting a separate VPS reverse proxy.

A WooCommerce merchant **already has a public HTTPS server** (`https://myshop.com`).
Instead of WooCommerce calling *into* EBP, EBP on Umbrel connects **outbound only** to
the merchant's own WooCommerce plugin:

```text
Customer Browser (normal HTTPS to myshop.com)
   │
   ▼
Merchant's WooCommerce Site (already public HTTPS)
   │  • Exposes POST /?wc-api=ebp_bitcoin_bridge (never cached)
   │  • Renders Bitcoin pay page from Umbrel's signed invoice payload
   ▲
   │  OUTBOUND ONLY from home (works behind CGNAT, Starlink, home Wi-Fi)
   │  1. POST ?wc-api=ebp_bitcoin_bridge&op=pull   (bearer token + timestamp)
   │  2. POST ?wc-api=ebp_bitcoin_bridge&op=push   (Ed25519-signed invoice / status)
   │
EBP + barkd on Umbrel (at home, ZERO inbound ports, /admin LAN-only)
```

What works immediately on Umbrel even **without** WooCommerce:
- The **Invoices** tab (create on home Wi-Fi or Tailscale, share Ark/Lightning text or
  QR picture over Signal/Proton/email), automatic sweeps, backups, and accounting exports.

What does **not** work without a public web host:
- Standalone public Pay Pages (`/pay/{slug}`), digital downloads, or a standalone
  micro-store (those still belong on a cloud host or a public endpoint).

## Core technical design

### 1. Umbrel packaging (umbrelOS 2.0+)
- `umbrel-app.yml` (`manifestVersion: 2.0`, `requiresHttps: true` so WebAuthn passkeys
  work on LAN, `storage.dataRoot: data`) + `docker-compose.yml` using Umbrel's
  `app_proxy` → `ebp:8080`, `user: "1000:1000"`, and the multi-arch GHCR image
  (`linux/amd64` + `linux/arm64`, built in v0.8) pinned by immutable `@sha256:` digest.
- Start in an Umbrel Community App Store repo (no review gate), then submit to the
  official `getumbrel/umbrel-apps` store only if proven stable.
- `/admin` and `/setup` stay strictly behind Umbrel's `app_proxy` (LAN / private
  Tailscale only) — **never exposed to the public internet**.

### 2. Shared-host-safe transport (`POST /?wc-api=ebp_bitcoin_bridge`)
- Use `POST` on WooCommerce's native `?wc-api=` hook (not `GET /wp-json/...`) plus
  `DONOTCACHEPAGE`, `Cache-Control: private, no-store`, and
  `X-LiteSpeed-Cache-Control: no-cache`, so LiteSpeed Cache, WP Rocket, Cloudflare, and
  Nginx FastCGI never cache responses and broken permalinks never break the bridge.
- **Zero PHP `sleep()` / zero long-polling:** every poll finishes in ~15–30 ms so it
  works on cheap shared WordPress hosting without exhausting PHP-FPM workers.
- **Two-gear adaptive polling** (friendly to Wordfence & shared-host CPU limits):
  - **Idle:** every 10 s (6 req/min) when no shopper is on Checkout and no pull order is open.
  - **Active:** every 2 s (30 req/min) for 5 minutes once a shopper opens Checkout or while
    a pull order is `requested`/`pending`/`underpaid`.
  - **Backoff:** 15 s → 30 s → 60 s on HTTP `429`/`5xx`/timeout, with a clear Home warning.

### 3. Asymmetric cryptography & threat model
- **Directional credentials:**
  1. **Shop pull token** (`ebp_bt_<64 hex>`): generated on WooCommerce, stored hashed
     (SHA-256) on WooCommerce and encrypted at rest (`SecretBox`) on Umbrel. Authorizes
     `op=pull` and `op=push`.
  2. **Umbrel Ed25519 keypair** (`ring::signature::Ed25519KeyPair`): private seed
     encrypted at rest (`SecretBox`) on Umbrel; public key registered on WooCommerce
     during one-shot pairing (`op=pair`).
- Every invoice payload and status transition pushed by Umbrel is Ed25519-signed
  (`X-EBP-Bridge-Sig: t=<unix>,ed25519=<hex>`, 300 s replay window, verified in PHP via
  built-in `sodium_crypto_sign_verify_detached`).
- WooCommerce holds **only Umbrel's public key** — no secret on WordPress can forge an
  EBP-signed payment status, and WooCommerce still enforces `EBP_Core::amounts_match` on
  every push.
- Outbound requests from Umbrel still pass through `webhook::validate_webhook_url`,
  `PublicOnlyResolver`, `redirect::Policy::none()`, and HTML-page rejection.
- **Hacked WordPress:** same boundary as VPS mode (attacker cannot reach Umbrel, keys,
  or payout address; optional Branta Guardrail v2 on Umbrel registers the genuine
  Ark/BOLT11 destination independently of WordPress).

### 4. Checkout flow & sad paths
1. WooCommerce records `ebp_bridge_last_seen_at` on every poll. If Umbrel has been
   offline >2 minutes, `process_payment()` fails fast with *"Bitcoin checkout is
   temporarily unavailable"* instead of creating a broken order.
2. Otherwise `process_payment()` writes `_ebp_pull_state = 'requested'` (order stays
   `pending`, stock **not** reduced yet) and redirects immediately to the shop's own
   Bitcoin pay page (`/?wc-api=ebp_bitcoin_pay&order={id}&key={order_key}`).
3. The pay page shows a brief *"Preparing your Bitcoin payment…"* spinner (~1–2 s in
   active gear) while Umbrel pulls the order, mints the invoice in Rust (using the exact
   existing `credit_rule`, rate-lock, `barkd`, and SVG QR code paths), and pushes the
   signed invoice back.
4. Once `invoice.ready` arrives and passes signature + `amounts_match`, WooCommerce
   moves the order to `on-hold`, reduces stock once, empties the cart, and renders the
   QR page (Lightning default + Ark toggle + part-paid Ark top-up). If Umbrel does not
   answer within 20 s, the page offers **Try again** / **Choose another payment method**
   with no stock reduced.
5. When `barkd` observes payment, Umbrel pushes the signed status (`paid`, `overpaid`,
   `underpaid`, `expired`, `cancelled`) through the existing durable `webhook_outbox`.
6. `EBP_Watch` checks `time() - last_seen_at` in pull mode and emails/alerts the owner
   if Umbrel goes offline (plus keeps the 7-day "no payments" tripwire).

### 5. Additive data & test plan (if ever built)
- Additive migration (`shop_bridges` table with `SecretBox`-encrypted token & Ed25519
  seed; preserved in `.ebpbackup`, zeroized on drop, never logged or exposed in Doctor).
- New Rust module added to `scripts/money_code_files.txt` with RFC 8032 Ed25519 vectors,
  fuzz tests, pure-PHP verification tests, a real WordPress + WooCommerce CI test where
  EBP has zero reachable inbound ports, upgrade + backup/restore coverage, and a real
  ARM64 Umbrel + shared-host soak test before calling it stable.

## Who this is (and is not) for

- **Good fit:** Bitcoiners who already own an Umbrel and run a small WooCommerce shop or
  freelance invoicing business; merchants who refuse to keep a payment server on a cloud
  VPS; circular-economy volunteers onboarding local shops without a monthly cloud bill.
- **Not a fit:** Beginners who do not already own an Umbrel (DigitalOcean stays cheaper
  and easier on day one); merchants with no website who want public Pay Pages or a
  built-in micro-store; high-volume shops that need datacenter uptime.
