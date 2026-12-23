# Shopify (planned, not built)

**Status: research and a written plan only, deliberately parked until after
version 1.0 (owner decision, 22 November 2026: Shopify's recent changes make outside
payments harder, and invoices come first). There is no Shopify code in this
project and the first release does not support Shopify.** WooCommerce is the
supported shop ([WOOCOMMERCE.md](../WOOCOMMERCE.md)). This page records what we learned so the next
step is a decision, not another round of research.

Things marked **[checked]** were read on Shopify's developer documentation
(shopify.dev) when this was written. Things marked **[unverified]** are
assumptions that must be tested on a Shopify development store before anyone
relies on them. Shopify changes these rules; re-check before building.

## How BTCPay Server does it (re-verified against source, 2026-12-22)

BTCPay does not use an approved Shopify payments app. Its current "Shopify v2"
integration (`btcpayserver/btcpayserver-shopify-plugin` + `btcpayserver/shopify-app`)
works like this **[checked in source]**:

1. The merchant adds a **manual payment method** in Shopify whose name contains
   `bitcoin`, `btc`, `btcpayserver`, or `btcpay server`. Placing an order creates
   a `PENDING` `SALE` transaction with `manuallyCapturable = true`.
2. The merchant creates **their own Shopify app** in the Shopify Dev Dashboard
   (a free Partner account is enough), grants *"Allow network access in checkout
   and account UI extensions"*, and installs it on **their one store** using
   "custom distribution" (an install link, no public listing, no Shopify review;
   Basic plan or higher).
3. That app ships a **Thank-you page Checkout UI extension** (`purchase.thank-you.block.render`,
   `network_access = true`, `api_access = false`, Preact). After checkout the buyer
   lands on Shopify's Thank-you page; the extension reads `shopify.checkoutToken.value`,
   calls `GET .../checkout?checkout_token=<token>&redirect=false` after 2 s to
   pre-create the invoice, and renders a **"Complete Payment"** button linking to
   the hosted checkout page (returning to `order.StatusPageUrl` afterwards).
   BTCPay V2 does **not** use an `orders/create` webhook.
4. OAuth uses Shopify's token exchange (`grant_type=urn:ietf:params:oauth:grant-type:token-exchange`,
   `expiring=1`) with refresh 5 minutes before expiry and a daily keep-alive task.
5. On settlement, the server reconciles via **Shopify Admin GraphQL** (`2026-01`):
   - **Paid:** calls `orderCapture` against the `PENDING SALE` transaction for `paid - alreadyCaptured`.
   - **Unpaid expiry:** calls `orderCancel` (`reason: DECLINED`, `restock: true`, `notifyCustomer: false`).
   - **Resend link:** best-effort `orderUpdate` writes invoice ID and checkout URL metafields on the order.
6. Refunds are optional and customer-claimed (BTCPay Pull Payment + email rule via
   a `refunds/create` webhook). That is the only reason BTCPay requests `read_customers`.

The older v1 integration (a private app, a checkout script and a manual payment
method) is closed to new users, and Shopify removes checkout scripts for non-Plus
stores in August 2026, which is why BTCPay moved to an app extension.

**Licensing [checked 2026-12-22]:** Neither `btcpayserver/btcpayserver-shopify-plugin`
nor `btcpayserver/shopify-app` has a `LICENSE` file at repo root. Treat BTCPay's
code as **not cleared for reuse** — study the protocol only, and implement cleanly
from scratch in Rust if we ever build it.

**Why this matters for EBP:** it answers the sovereignty problem below. No
central service and no Shopify partner approval are needed, because every
merchant runs their own copy of the app.

### Can we mirror it, and how would EBP's design differ?

**Possible: yes, in principle.** **Worth it: not before 1.0.** In favour: it is
the only route that keeps our promise (merchant-run, no vendor in the middle),
and Shopify has far more merchants than WooCommerce has appetite for self-hosting.
Against:

- **Setup is much harder than WooCommerce.** Seven+ merchant steps across two
  dashboards (Partner app, Client ID/Secret, CLI automation token, network access
  grant, custom distribution, manual payment method, Thank-you extension block).
- **The extension deploy step** normally uses Shopify's Node CLI (`shopify app deploy`),
  which conflicts with EBP's single-binary, 1-vCPU droplet, and reproducible-build
  rules. Running a permanent Node deployer container alongside EBP + `barkd` + Caddy
  does not fit a 1 GB droplet; before building, Phase 0 should check whether Shopify's
  App Management API can upload/release the tiny ~60-line Thank-you extension directly
  from Rust, or else run an **ephemeral one-shot container** (`docker run --rm`,
  0 idle RAM, built reproducibly in CI).
- **Shopify moves the goalposts** (checkout scripts removed, app rules changed
  repeatedly), creating ongoing maintenance cost.
- **A two-step buyer experience:** order first, pay afterwards on the Thank-you
  page, with the order "payment pending" in between. Note also that a "no-extension
  Phase 1" (`orders/create` webhook + metafield only) has a **customer link-delivery
  gap**: Shopify's order confirmation email fires before the webhook writes the
  metafield, Shopify's Thank-you page does not render arbitrary metafields without
  an extension, and EBP intentionally has no SMTP server — so real buyer UX requires
  either the Thank-you extension or a static order-lookup link in the manual payment
  method's instructions.

If we build it after 1.0, five EBP-specific design decisions differ from BTCPay V2:

1. **In-process SQLite outbox (`shopify_outbox`), not self-HTTP webhooks:** mirror
   `src/branta.rs` with an additive SQLite outbox table + background worker written
   atomically when an invoice settles or passes expiry. No loopback HTTP webhook,
   no extra webhook secret, persistent retries across restarts, and clean separation
   from WooCommerce webhooks.
2. **Respect EBP's 3-hour late-payment window (`src/credit_rule.rs`):** never call
   `orderCancel(restock: true)` immediately on `invoice.expired`, because a full
   Ark/Lightning payment up to 3 hours after expiry still completes the invoice.
   Delay cancellation past the 3-hour window and reconcile recently cancelled orders.
3. **Hourly reconciliation loop + tripwire (improving on BTCPay V2):** recheck
   pending and recently cancelled Shopify Bitcoin orders against EBP's DB, matching
   `class-ebp-watch.php`.
4. **Zero-PII narrow scopes (`read_orders,write_orders` only):** skip BTCPay's
   refund/Pull-Payment flow (EBP has no refunds tooling) and drop `read_customers`.
5. **EBP naming & strict guards:** use `custom.ebp_invoice_id` / `custom.ebp_checkout_url`
   metafields, strict `https://{subdomain}.myshopify.com` SSRF normalization,
   `SecretBox` encryption at rest for Shopify credentials/tokens, amount/currency
   mismatch guard before `orderCapture`, and narrow CORS on `/shopify/checkout`
   (verify exact Shopify extension origin in Phase 0).

**Suggested next step (after 1.0, cheap, no commitment):** on a free Partner
development store, follow BTCPay's v2 guide by hand once to confirm current
Basic-plan extension rules, CORS origin, and whether Shopify's App Management
API avoids needing the Node CLI. Then decide.

## The hard part: Shopify controls who may add a payment method

- **[checked]** Payment extensions (the way an app adds a real payment option to
  Shopify checkout) can only be built by **approved Payments Partners**. A
  public listing needs a separate application and review, and partners must
  accept Shopify's Payments Partner requirements, including revenue-share
  agreements.
- **[checked]** The docs say building a *custom* payments extension is limited to
  eligible **Shopify Plus** merchants.
- **[checked]** Cryptocurrency is listed as a supported payment-method type, and
  there is an "offsite" extension type (the buyer is redirected to a page the
  app hosts, then sent back). That is the shape EBP already has.
- **[checked]** A community answer says a plain custom app cannot redirect
  checkout to an outside gateway; the approved route is a payments app, or a
  manual payment method. (A forum reply, not official, but consistent with the
  docs above.)

So the best experience (Bitcoin shown next to cards at checkout) is gated by a
partner approval and an agreement with Shopify, not by engineering.

## How EBP would map onto the official "offsite" flow

**[checked]** for the Shopify side, our side is a design:

| Shopify does | EBP would do |
|---|---|
| POSTs the order to `payment_session_url`; expects a `redirect_url` back | Create an invoice (`POST /api/v1/invoices`, idempotent per order), return our `/i/{id}` checkout page. Pass Shopify's return link as `return_url` (already supported). |
| Buyer pays on the EBP page | Same as today |
| App must tell Shopify the result | On `invoice.paid` call `paymentSessionResolve`. On expiry call `paymentSessionReject`. While waiting, `paymentSessionPending` with an expiry. |
| POSTs to `refund_session_url` (required) | Bitcoin refunds are manual (we do not know where to send them). Reject with a clear merchant message, and show the merchant the amount and order. |

Requirements that follow: a server Shopify can reach holding Shopify API
credentials, handling Shopify's retries, and HMAC checks on everything Shopify
sends.

## The sovereignty problem

EBP's promise is that the merchant runs their own server and holds their own
keys. An official Shopify payments app normally is a **central app** many
merchants install, run by the app's developer. That means:

- A project-run service would sit between every merchant's Shopify store and
  their EBP. It would hold Shopify access tokens (not funds), be a single
  point of failure and trust, and be a vendor, which is what we said we would
  avoid.
- Doing it per merchant (each merchant's own app) is the part Shopify limits to
  Plus and approved partners.

If we ever do this, the central piece should be as thin as possible: it only
relays "session started" and "paid" between Shopify and the merchant's own EBP,
never sees the merchant's wallet, and the merchant's EBP signs every message.

## Options

| | A. Official offsite payments app | B. Manual payment method + merchant-owned helper | C. Payment link / draft-order invoices | D. WooCommerce only for now |
|---|---|---|---|---|
| Buyer experience | Best: Bitcoin at checkout | Okay: order is placed "payment pending", buyer then pays from a page or email | Poor: merchant sends a link by hand | n/a |
| Needs Shopify approval | **Yes** (Payments Partner, revenue share) | No **[unverified]** | No | No |
| Plans | Public listing: all merchants. Custom: Plus only | All plans **[unverified]** | All plans | n/a |
| Who runs the server | A central app (conflicts with our goals) or each merchant | The merchant's own EBP | The merchant's own EBP | n/a |
| Effort | Large + business process | Medium | Small | None |
| Fits "easy for beginners" | Yes, for the merchant | Mostly | No | Yes (WooCommerce) |

### What option B could look like (the only one we can try without permission)

1. The merchant adds a **manual payment method** called "Bitcoin" in Shopify.
   The order is created as payment pending. **[unverified]**: how much the
   customer sees afterwards, and whether the thank-you page can show a
   per-order link (a thank-you-page extension would need an app; whether a
   merchant-owned app can ship one on every plan is not confirmed).
2. The merchant creates a **custom app inside their own store** (no store
   review) with the narrowest scopes, probably read/write orders only.
   **[unverified]** exact scope names and whether it can read the order from a
   `orders/create` webhook on a basic plan.
3. EBP gets a small "Shopify connection" screen: the store address, the app's
   token, and Shopify's webhook secret. On `orders/create` for a Bitcoin order
   it creates an invoice and emails or shows the link (via order metafield or
   the notification email). On `invoice.paid` it marks the order paid through
   the Admin API.
4. The shop-side tripwire idea from WooCommerce (a check that does not depend on
   the EBP server) has no direct equivalent here and needs its own design.

Risks: the Shopify token is another secret on the EBP server (stored encrypted
like other secrets); a stolen token could mark orders paid, so scopes must stay
minimal and we need the same amount-mismatch guard as WooCommerce (an order
total that changed after the invoice was made must not be auto-paid).

## Recommendation and priority

**WooCommerce is the first-class experience, and will stay that way.** A
WooCommerce plugin runs on the merchant's own site with a single install, which
matches EBP's goals (merchant-run, easy, no one in the middle). Shopify can
only be reached through a heavier, more fragile setup (see above), so it will
always be a secondary, best-effort integration.

**Order of work**

1. Get WooCommerce thoroughly tested and built out first: the DigitalOcean test,
   the signet drill, real shop-host testing, polish from what those find, and a
   stable release. No Shopify engineering starts before that is done.
2. Only then, a cheap feasibility step: follow BTCPay's Shopify v2 guide by hand
   on a free Partner development store, and check the licence on its app code.
3. Decide after that whether to build a Shopify connector (the BTCPay-style
   per-merchant app is the only design that fits our goals). Do not pursue the
   official approved-payments-app route unless Shopify accepts a connector with
   no central service.

Until then Shopify merchants are not supported, and the docs say so plainly.

## Things only the project owner can do

- Create a free Shopify Partner account and a development store (needed for any
  test).
- Contact Shopify Partner support with the question above.

## Sources

- Shopify, "Extensions for payments": https://shopify.dev/docs/apps/build/payments
- Shopify, "Build an offsite payments extension": https://shopify.dev/docs/apps/build/payments/offsite/use-the-cli
- BTCPay Server, Shopify v2 guide: https://docs.btcpayserver.org/ShopifyV2/
- BTCPay Server, Shopify v1 (closed to new users): https://docs.btcpayserver.org/Shopify
- Shopify, "Select a distribution method" (custom distribution): https://shopify.dev/docs/apps/distribution/select-distribution-method
- Shopify Community, custom app redirect question: https://community.shopify.com/t/use-custom-app-to-redirect-payment-requests-to-my-payment-gateway-api/399474
