# Roadmap

Plain and honest. **Order, not dates.** Every stage ends at a **gate**: a test
someone can run, not a day on the calendar. A stage is finished when its gate
passes. The owner decides what ships. Detailed plans live in `docs/dev/`.

Rules that shape every stage:

- **Not losing money comes first.** A feature waits if its money path has not been tried.
- **One easy path for beginners** (DigitalOcean, Noah on Android, Arké on iPhone).
  Other routes are for advanced users, and are labelled that way.
- **Design for safe AI agents, not just browsers.** Every new or substantially changed workflow should have a documented machine-readable API/contract usable by a merchant or buyer AI agent with least-privilege capabilities, or an explicit reason it is human-only. Dangerous actions need server-enforced owner approval that an agent cannot bypass; agents never receive the admin password, recovery words, signing secrets, or unrestricted owner/store credentials. Before adding new admin or storefront surfaces, write and follow the agent capability/auth model (scoped tokens, pairing, approval queue, audit, capability matrix); `EBP_ADMIN_TOKEN` is a legacy read-only stopgap. Human UI remains the default face; machine operability is a first-class property of the core.
- **Money code is Rust.** JavaScript is for design only.
- **Real volume for every step.** v0.4 needs 1,000,000 sats received on the owner's real-money server (shop payments and invoices together, as Home's "Received so far" counts them). Every 0.1 step after that needs another 1,000,000: 2,000,000 in total for v0.5, 3,000,000 for v0.6, and so on to 7,000,000 for 1.0. Counted from the first payment, never reset.
- **1 GB RAM beginner VPS budget.** While EBP ships as a single edition, keep it lightweight and safe on a 1 GB RAM / 1 vCPU VPS (such as a $6/month DigitalOcean droplet). Ideas that would push memory above 1 GB are still welcome — we place them further out on the roadmap for a possible future **Beginner (1 GB) vs. Advanced** split.
- **No tracking.** Nothing new phones home.
- A change that breaks something for existing users is marked **BREAKING** in the
  release notes and is tested before it ships.

## Where we are

| | |
| --- | --- |
| **Live: WooCommerce** | Lightning and Ark checkout, automatic payout to your own wallet, backups, one-tap updates, emergency withdrawal, releases you can rebuild and check. Still experimental: start small. |
| **Available (opt-in): Invoices, Pay Pages and your own address** | Get paid without a web shop: make an invoice to send as text or a picture (paid by Lightning or Ark within 24 hours), or share a Pay Page with your name and logo for tips, donations or fixed prices. **Use your own address** moves from the free `sslip.io` name to your own domain, keeping the old one as a backup. All three graduated out of testing on 20 December 2026 and stay off until you turn them on. Plan: [docs/dev/INVOICES.md](dev/INVOICES.md). |
| **Release candidate: v0.4.1-rc1** | Release candidate for `v0.4.1` (31 December 2026, DB schema `32`, `barkd 0.9.3`, WooCommerce plugin `0.4.1-rc1`): backed by 45+ days on mainnet without losing funds and `1,398,865+` sats received across `161+` live payments (including a fresh $6/month 1 GB RAM DigitalOcean droplet, One-page store live payment + short-pay, and live Branta Guardrail v2 verification). Expands **One-page store** with a lean multi-item storefront cart (`/pay/cart`), once-per-order flat-rate shipping + shipping note, up to 5 item photos per page, optional custom checkout questions, optional scheduled drops (`opens_at`) & encrypted waitlists, editable store prices, and Store orders CSV export; adds the **Home → Business snapshot** analytics card, actionable **Waiting for payment** Home card, collapsed **Connect** tab folds, **Branta** lazy per-rail registration + toggleable 10,000-sat minimum + hourly/Pay-Page velocity shield, `argon2` 0.6.0, hardened host scripts/rate-limits/WooCommerce plugin, `docs/API_QUICKSTART.md`, and enforced 1 GB VPS runtime/RAM guardrails. |
| **Next: v0.4.1 → v0.5** | Finish live smoke testing of `v0.4.1-rc1` (multi-item cart, flat shipping, custom questions, scheduled drop/waitlist, and 1 remaining Day 2 invoice drill `10a+10d`), then move to `v0.5`: agent capability/auth model + OpenAPI/capabilities/`llms.txt`/simulated Test checkout/read-only MCP, independent security review (Issue #444), independent release rebuilds, and 2,000,000 sats received in total. |

## The way to 1.0

### v0.4: Steady shops and invoices

*The goal: a shop owner or an invoice sender can rely on it every day.*

1. **Invoices at a high level of stability.**
   - Every invoice path tried on real money in small amounts: Lightning, Ark, paid late, part paid, cancelled then paid, expired then fresh. The step-by-step sheet is [docs/dev/INVOICE_DRILL.md](dev/INVOICE_DRILL.md) (the fresh Lightning invoice can only appear on a server whose Lightning window is shorter than 24 hours, so that one step is done on play money).
   - Invoices graduated out of "in testing" on 20 December 2026 and stay an opt-in switch (off until the owner turns them on). The 0.4 gate still needs the remaining real-money drill rows.
2. **WooCommerce at a high level of stability.**
   - The plugin tested on current WordPress and WooCommerce, in both the block checkout and the classic checkout, with a real WordPress in the automatic checks (both checkouts are in CI since 0.3.4-rc4). The oldest versions the plugin supports (WordPress 6.8, PHP 8.1, WooCommerce 10.6) are tested weekly.
   - Orders always end up right: paid, expired, cancelled, paid late, notice lost and resent. A load test with hundreds of simulated payments (300 at once, in CI since 0.3.4-rc4).

*Gate:* 30 days of real use on the owner's own shop with **no lost funds** (time already run counts; a display or report glitch is fixed but does not restart the count), **1,000,000 sats received in total across shop payments and invoices** on that real-money server, and every invoice and order path above tried.

### v0.5: Checkable by others

*The goal: you do not have to take our word for it.*

1. **An independent security review** of the code that handles money, keys and sign-in, plus a current threat model ([THREAT_MODEL.md](dev/THREAT_MODEL.md), refreshed for the audit pack). Every finding is fixed or written in [KNOWN_ISSUES.md](KNOWN_ISSUES.md).
2. **Someone else rebuilds a release** and gets the same files, and releases are also signed with a key the maintainer holds. (Releases already rebuild byte for byte on two machines inside GitHub; this adds a person outside it.)
3. Smaller: a signed "paid" event for people who connect their own tools, a copy-paste "Pay with Bitcoin" link and button for any website (plus optional self-hosted `/assets/embed.js`), and a buyer receipt link (`/r/{token}`). All built in code and awaiting the mainnet gate below. (Invoice duplicate and Print / Save PDF shipped in 0.3.6.) This is the first step of the [after-1.0 commerce track](dev/COMMERCE.md).
4. Machine-checked money logic: extend the existing fuzz, whole-server simulator and Kani proofs with a bounded ledger-model proof (`tests/proofs/kani_ledger_model.rs`, 2 invoices / 6 ledger rows / up to 3-coin symbolic sequences, wired into the Kani workflow alongside SQLite integration and property tests) checking that coins are counted at most once, only credit their owning invoice, follow Lightning fee-margin rules, and conserve received sats.
5. **Agent capability/auth model first.** Before adding more admin or storefront features, write the model for scoped agent tokens, one-time pairing, an owner approval queue, per-agent audit, and the capability matrix. Decide `EBP_ADMIN_TOKEN` is a legacy read-only stopgap and do not expand it into a general agent credential.
6. **Agent-ready API contracts and simulated test checkout (v0.5).** Ship OpenAPI for the public/operator API, `GET /api/v1/capabilities`, `llms.txt`, consistent idempotency keys and machine-readable error conventions, the simulated zero-sat **Test checkout** flow (clearly badged; fires a clearly tagged `test: true` signed webhook without touching `barkd`, real balances or accounting CSVs; no second signet `barkd` container), and a read-only MCP bridge over the API.

*Gate:* review done and findings closed; two independent rebuilds match the published image; a Pay Page button and the signed event tried on a real website; the agent capability/auth model written and its first OpenAPI/capabilities/`llms.txt`/test-checkout/read-only-MCP contracts passing contract and smoke tests; 2,000,000 sats received in total.

### v0.6: Someone else runs it

*The goal: it works for people who are not us.*

1. **A second operator** who is not the owner gets from START_HERE to a paid order without help, then completes an update.
2. **Seen across time.** Coin renewals watched over several coin lifetimes, and the weekly "does your wallet agree?" check shown to catch a changed payout address.

*Gate:* the second operator finishes both without help; renewals run a full cycle with no manual fix; 3,000,000 sats received in total.

### v0.7: A steady foundation, safer backups

*The goal: Bark updates and bad days cost you nothing.*

1. **Follow Bark on purpose.** Move to the current Bark by one written recipe: backup first, the wallet identity unchanged, a restore from the 12 words, one small send that must arrive as an Ark payment. A weekly check warns us when Bark changes something we use. Second's open questions answered (whether a missed Lightning claim can be retried, how long a client works after the server raises its minimum version) and the code or docs updated to match.
2. **Easier, safer backups.** An opt-in backup that happens on its own to a place the owner chooses (today the encrypted backup is a manual download). Off by default, no new outside connection unless the owner sets it up.

*Gate:* a Bark move with an identical wallet before and after and a working restore; a server destroyed and rebuilt from the automatic backup and the 12 words; 4,000,000 sats received in total.

### v0.8: More places to run it

*The goal: not tied to one host or one kind of server.*

1. **Sovereign Hybrid Compute: a tested guide for advanced users.** A written, step-by-step install on a Sovereign Hybrid Compute server, tried from scratch and by update from the previous release. DigitalOcean stays the easy path unless the provider offers a paste-in script or a first-boot user-data API. Research (24 December 2026): SHC is Bitcoin-only, runs servers in Texas and Kansas, offers Ubuntu 24.04, and says every image is cloud-init ready, but its web order form has no user-data/initialization-script box and its ordering API does not accept cloud-init at order time; newer API versions offer post-provision cloud-init only. A rough draft for advanced users and AI helpers is [dev/SHC_START_HERE_DRAFT.md](dev/SHC_START_HERE_DRAFT.md); it is not tested yet.
2. **ARM servers return** (smaller, cheaper hosts), installed and tried.

*Gate:* the guide followed from scratch by someone other than its writer, ending in a paid test order, and an ARM install that does the same; 5,000,000 sats received in total.

### v0.9: The 1.0 candidate

*The goal: nothing new, everything proven.*

1. **Feature freeze.** Only fixes. Every drill (pause and resume, "Move my money now", restore, a small emergency withdrawal) repeated on the exact release.
2. **Docs and newcomer pass.** Both hosts (DigitalOcean, Sovereign Hybrid Compute) tested from scratch and by update on that release; every doc step says where it happens (payment server, shop site or phone wallet).
3. **A recipe for a whole shop on DigitalOcean, with an AI assistant's help.**
   - One tested recipe a person can hand to an AI assistant (or follow by hand) to go from an empty DigitalOcean account to a WooCommerce store **and** an Easy Bitcoin Payments server, connected, with a paid test order.
   - Two servers, one for the shop and one for the payment server, so a hacked shop cannot reach the payment server ([docs/dev/SHOP_COMPROMISE.md](dev/SHOP_COMPROMISE.md)).
   - Written for beginners and for phones, and says which place each step happens in. The assistant never sees your recovery words, admin password, API key or signing secret: you type those yourself.
   - Tried with more than one AI assistant, and by someone who did not write it.

*Gate:* the recipe works from an empty account to a paid test order for someone who did not write it, and every box on the 1.0 list below is ticked except the one waiting on Bark 1.0; 6,000,000 sats received in total.

### v1.0: A promise

1.0 is a promise of stability and honesty, not a feature count. It is tagged only when:

- EBP runs on Bark 1.0 or a later 1.x, and the real-money drills were repeated on that pair, then a 30-day soak.
- Every rescue path has been tried on real money on the exact release.
- The independent review is done and a second operator has run it.
- Releases are signed, rebuild identically, and update from the previous release keeps all data.
- WooCommerce and invoices are tested on two hosts.
- The AI-assisted DigitalOcean recipe (shop and payment server) has been followed to a paid order by someone who did not write it.
- 7,000,000 sats received in total on the owner's real-money server.
- The owner decides whether "experimental" comes off the README.

Backups, the shop connection and the settings names keep working across 1.x. A change that cannot is a 2.0.

## After 1.0

One at a time, only when WooCommerce and invoices are solid. Each stage still ends at a gate. The commerce track below makes WooCommerce optional: first selling from any website, then digital goods, then a small physical-goods shop. The detailed plan is [docs/dev/COMMERCE.md](dev/COMMERCE.md).

### v1.1: Rich Pay Pages — selling from any website

*The goal: a Pay Page is enough to sell on any website or profile, with no shop software.*

1. **Copy-paste button.** Every Pay Page gets a plain link snippet for any site, newsletter or profile, plus an optional self-hosted embed script (no outside scripts, display only). Started in v0.5.
2. **Quantity and atomic stock caps.** A fixed-price Pay Page can ask how many and can have a maximum number of sales. Stock is taken only when an invoice is paid or overpaid, never while pending. The signed `pay_link.paid` event from v0.5 carries the result for automation.
3. **Buyer receipt link.** Started in v0.5: an unguessable link shown after payment opens the receipt; no buyer account or email needed.

*Gate:* a real website sells with the copy-paste button on mainnet; a 300-request concurrent test proves a capped page never oversells; the signed event is verified by an outside receiver; upgrade from 1.0 keeps all data.

### v1.2: Digital goods — the "Sovereign Gumroad" idea

*The goal: sell files, ebooks, software and license keys directly from EBP with no platform in the middle.*

1. **Deliver a file after payment.** Encrypted at rest and downloaded with a time-limited, download-limited link shown on the paid page. No buyer account or email needed by default.
2. **License and voucher pools.** Encrypted CSV pools reuse the payout-address pool pattern: a paid order claims one code, once, atomically.
3. **Safe serving and backups.** Downloads always leave as attachments with strict headers; product files stay separate from the main backup file.

*Gate:* real-money file and license purchase on mainnet; concurrent buyers can never claim the same code; upload/download fuzz tests pass; backup and restore keep the product.

### v1.3: Micro-store — physical goods without WordPress

*The goal: a small physical-goods shop can retire WordPress and sell from EBP alone.*

1. **Variants and advanced shipping rules (expanding the multi-item cart).** Build on the lean multi-item `/pay` storefront cart and once-per-order flat-rate shipping already shipped in Rich Pay Pages (multiple fixed-price items, quantities, optional flat shipping, one combined Bitcoin invoice, itemized receipts/orders/webhooks, and atomic multi-item stock settlement) by adding simple product variants (for example size or weight) and server-computed weight/zone shipping rules in Rust.
2. **Privacy by design for addresses.** Shipping addresses are encrypted at rest, never logged, and deleted after a short set time once the order is shipped.
3. **Fulfilment queue and one-tap Pirate Ship CSV export.** Mark paid → packed → shipped; export unshipped orders as a CSV Pirate Ship can import, with no API keys and no new outside connections.
4. **Opt-in transactional updates (local White Noise chat + owner-supplied SMTP) & live order tracking on `/r/{token}`.** An optional, opt-in headless White Noise / Marmot sidecar (`marmot-protocol/mdk` `wn-agent`, MIT-licensed, off by default so `ebpd` stays lean and 1 GB VPSs pay zero overhead when unused) using a dedicated store White Noise identity (never the owner's personal `nsec`). When a buyer pays with a White Noise `npub1…`, EBP starts an end-to-end encrypted per-order chat (2-party buyer + store in `/admin`, or 3-party buyer + store + owner's phone so the owner can jump into the same thread when needed), sends automatic payment confirmations and 1-tap prepopulated status updates (packed, shipped/tracking, pickup ready, missing details) over owner-configured Nostr relays with no email/SMTP provider required, falls back to a 1-tap store QR/invite on the receipt page if the buyer has not published a Marmot `KeyPackage` yet, and includes MLS chat state in backups with graceful fresh-thread fallback. Without needing to run a relay, EBP also keeps a local `SecretBox`-encrypted copy of each order's messages in SQLite (included in encrypted backups, auto-deleted after retention, with manual clear) so order history survives outside relays pruning messages or a fresh restore. Alongside local White Noise chat, offer optional **owner-supplied SMTP** (strictly opt-in, off by default, using the owner's own mail relay) for automated emailed receipts and packed/shipped updates, plus **live order-status tracking on `/r/{token}`** (showing `Paid → Packed → Shipped` and optional tracking number with zero buyer accounts).

*Gate:* 10 real physical orders from browse to shipped label; cart and shipping rules covered by property tests and mutants; upgrade and restore drills pass; address auto-delete verified on a test clock; opt-in White Noise order chat verified end-to-end on real relays (including missing-KeyPackage fallback and backup/restore), live `/r/{token}` order tracking, and optional owner-supplied SMTP tested cleanly.

### Then: Shopify, payouts and hosts

- **Shopify.** After the commerce track, and later than first hoped: Shopify's recent changes make outside payments harder, so it needs its own careful plan ([docs/dev/SHOPIFY.md](dev/SHOPIFY.md)).
- Silent Payments payouts, Lightning payouts, refunds, and automatic updates. (Branta address checks are already built as an opt-in setting; see [docs/dev/BRANTA.md](dev/BRANTA.md).)
- More hosts (Render and others).
- **A DigitalOcean Marketplace 1-click app.** Tap "create", open the setup page on your phone, done in about 10 minutes. The server image is built and tested by the automatic checks like every release.

### Far out: in-person counter POS (after Shopify)

*Not scheduled; it waits until the commerce track and Shopify are done.*

- A phone or tablet cash register at `/pos`: keypad and item tiles, optional tip, a loud paid screen, and a scoped staff device that can ring up sales but cannot see settings, balances or payouts.
- Later, Android Chrome tap-to-pay for NFC cards (Bolt Cards / Ark tap) and one-tap mobile wallet checkout.

Already shipped in 0.3.x and no longer future work: Pay Pages (a public "pay me" page with fresh invoices), the shareable doctor report, accounting exports (QuickBooks, Xero, monthly statement) and Branta wallet address checks (opt-in).

## Ideas for later (not yet scheduled)

- **Pay-when-ready Net-15 / Net-30 invoice links.** Let freelancers, contractors, and B2B senders issue an invoice with a real payment due date (e.g. Net-15 or Net-30) instead of a fixed 24-hour Lightning/Ark expiry: the customer opens the link whenever they are ready to pay and EBP locks a fresh live BTC quote + Lightning/Ark invoice on demand, while tracking Open / Due soon / Overdue status in the dashboard.
- **Discount codes & optional "Pay with Bitcoin" discount.** Server-enforced coupon codes in Rust (percentage or fixed amount off, free-shipping thresholds, limited-use counters, expiry dates) for One-page store & `/pay/cart`, plus an optional automatic **"Pay with Bitcoin" discount** in WooCommerce and Pay Pages so merchants can share card-fee savings with Bitcoin buyers to boost checkout conversion.
- **Storefront scale basics.** Expand One-page store item photo galleries beyond the initial 5-photo cap, add item categories/collections and search/filtering once a catalog grows past ~10 items, and add self-hosted store gift cards / credit codes (reusing encrypted voucher pools redeemed atomically at `/pay/cart`).
- **Quotes / Estimates → Deposit → Final balance.** Let service businesses send a Quote/Estimate, collect an upfront 30–50% deposit to book the job, and generate the linked remaining-balance invoice upon completion instead of modeling only one-shot invoices.
- **Recurring billing reminders & membership tracking.** Fit push-based Bitcoin to recurring businesses with scheduled monthly/yearly invoice links generated on a cadence, a clean **Active / Due / Overdue / Lapsed** member list, and signed webhooks (`membership.paid` / `membership.lapsed`) to sync access with Discord, Ghost, or private member sites.
- **Scoped staff & bookkeeper roles.** Beyond a far-out counter POS device, add narrow dashboard roles for small teams:
  - **Fulfillment staff access:** view **Orders to fulfill**, export Orders CSV, and mark orders packed/shipped — with zero access to balances, payouts, recovery words, or Settings.
  - **Read-only bookkeeper access:** view payments and download QuickBooks, Xero, and monthly statement CSVs — with zero write permissions.
- **More advanced built-in business analytics across money-handling tabs.** Expand the basic Home business snapshot with focused status and activity summaries at the top of each tab that handles money (Payments, Get Paid / Invoices / Pay Pages, and Connect) — all computed in Rust from SQLite with zero external trackers.
- **Split payouts (operating cash flow vs. cold storage).** Let thin-margin shops split automatic sweeps by percentage across two self-configured payout destinations (for example, 80% to an operational/off-ramp wallet such as Strike, River, or Bull Bitcoin to cover suppliers and expenses, and 20% to long-term cold storage) while keeping full self-custody and existing 24-hour payout-change delays.
- **Optional single-QR BIP-321 checkout (`bitcoin:?…`).** Use `barkd`'s built-in `POST /api/v1/wallet/bip321` endpoint (`?uppercase=true` for compact QR encoding) to offer an opt-in unified Lightning + Ark QR code alongside the separate copyable tabs. Keep it opt-in until wallet compatibility is verified across popular wallets and the interaction with lazy Ark Branta registration (which currently registers Ark only when a buyer switches to the Ark tab) is settled cleanly without inflating Branta costs.
- **Optional on-chain receive for large / B2B invoices (off by default, or only above a threshold).** Keep small retail checkouts Lightning + Ark only (so beginners never deal with mempool waits, RBF, or dust), while letting merchants opt in to accepting regular on-chain Bitcoin (`bc1…`, via `barkd`'s `/api/v1/onchain/addresses/next`) strictly for larger invoices — for example above a configurable minimum threshold, paired with Net-15 / Net-30 invoice links — so cold-storage and B2B payers can settle directly on-chain without needing Lightning or Ark. *(Note: requires explicitly lifting the current "no on-chain payments" product limit in `AGENTS.md` when scheduled.)*
- **Presigned emergency exits (`/api/v1/exits/presign` & `/api/v1/exits/remaining`).** Wire up `barkd 0.9.3`'s presigned CPFP emergency-exit endpoints in `src/emergency_exit.rs` so owners can pre-sign unilateral exit fee-bump transactions ahead of time and export remaining unconfirmed exit transactions in broadcast order — letting an external exit service or offline recovery workflow broadcast and fee-bump an emergency exit without keeping the wallet online or holding on-chain fee BTC on the VPS.
- **Podcasting 2.0 boosts & Lightning Address tips on Simple Pay Pages (blocked on upstream Bark support, not yet scheduled).** Let a Simple Pay Page (`kind = "simple"`) opt in to a **Lightning Address** (`{slug}@yourdomain.com` via `/.well-known/lnurlp/{slug}`, LUD-06/LUD-16 + LUD-12 comments) so listeners can send Podcasting 2.0 boosts (`<podcast:valueRecipient type="lnaddress">`, including RSS payment metadata / BoostBox comments) and Nostr NIP-57 zaps straight into EBP. **Why this waits:** classic Podcasting 2.0 boosts use **Lightning keysend** (`bLIP-10` TLV `7629169`), which Bark/Ark does not support (no persistent Lightning channels or spontaneous keysend). The newer Lightning Address (`lnaddress`) path works without keysend, but strict LNURL-pay wallets require the BOLT11 invoice's `description_hash` (`h` tag) to match `SHA256(metadata)`, and `barkd`'s `POST /api/v1/lightning/receives/invoice` currently only accepts a plain-text `description` memo — not `description_hash`. Once Bark/`captaind` adds optional `description_hash` support (and we decide how to handle sub-1,000-sat micro-boosts without dust/spam), EBP can add opt-in LNURL-pay / `lnaddress` boosts cleanly with no Bark-operator lock-in.
- **Choose a Bark Ark server (ASP) (post-v0.5, not yet scheduled).** Let owners pick between Second's Bark server (still the default easy path) and other Bark-compatible (`captaind`) Ark Service Providers — or enter a custom Bark server URL under Advanced — so EBP is not tied to a single operator. Covers: persisting the chosen ASP URL and display name, pre-flight network and capability checks at setup, replacing the remaining hardcoded `ark.second.tech` strings (printable invoices, payout advice, Help) with the configured server, and a guarded "Switch Ark server" flow (requires a drained till and zero active emergency exits, archives the old `barkd` data folder, runs a fresh recovery-words ceremony, and re-checks any Ark payout address while keeping on-chain `bc1…` payout addresses working). **Scope:** Bark-compatible ASPs only for now; supporting other Ark protocol implementations (such as Arkade / `arkd`) is not planned and would only be revisited as a distant future brainstorm.
- **Gradual Nostr & Bark NWC (NIP-47) integration (opt-in, off by default, not yet scheduled).** Build Nostr capabilities gradually behind one collapsed **Nostr & White Noise (optional)** card in **Connect** (never shown during setup or on Home, zero idle relay connections or extra RAM when off, and never asking for the owner's personal `nsec`):
  1. **Shared relay & store-identity foundation.** One opt-in relay list (2–3 reliable defaults, editable under Advanced) and an EBP-managed store Nostr identity reused by both Bark NWC and future White Noise order chat.
  2. **View-only, then receive-only NWC via `barkd 0.9.3` (`/api/v1/nwc/*`).** Start with a plain-English **View-only** preset (`get_info`, `get_balance`, `list_transactions`, `lookup_invoice`; `make_invoice` and `pay_invoice` explicitly `false`), single scannable QR, 1-tap revoke, and passkey/2FA step-up so owners can view their till in apps like Alby Go or Zeus with zero extra containers and zero spend/accounting risk. Add **Receive-only** (`make_invoice: true`, still `pay_invoice: false`) only after EBP reconciles external `barkd` Lightning receives into its ledger and accounting CSVs (unlocking Nostr shops like Shopstr), and surface/offer 1-tap revoke of restored `barkd/nwc.json` connections on backup restore.
  3. **White Noise order chat + in-chat EBP payment cards (v1.3).** Reuse the same relay list and store identity for the opt-in Marmot (`wn-agent`) order chat; follow-up quotes and custom-order requests send normal EBP invoices (BOLT11 + `/i/{id}` link) that White Noise renders as native payment cards while keeping EBP's ledger, receipts, Branta checks, and accounting intact with no NWC spend risk.
  4. **Guarded outbound NWC (`pay_invoice`, Advanced / post-v1.3 only).** Keep unrestricted `pay_invoice` disabled in beginner mode (it bypasses EBP's 24-hour payout-address lock and has no per-connection budget in `barkd 0.9.3`). Enable spending only behind strict per-payment and daily sat budgets, pause checks, passkey/2FA approval, and accounting expense/refund logging — unlocking 1-tap customer refunds inside White Noise order threads.
- **Pirate Ship shipping integration.** A CSV export of unshipped paid orders that Pirate Ship can import is part of the v1.3 micro-store (no API keys, no new outside connections). Live label/tracking integration stays later and needs its own privacy and third-party review.
- **One-time "Pair WooCommerce" code.** Replace copying the Server address, API key and signing secret into the plugin with a short-lived one-time pairing code that the WooCommerce plugin exchanges for the connection details; keep the existing manual setup working alongside it.
- **Umbrel app + outbound-only WooCommerce pull mode (brainstorm — not promised).** An Umbrel-only app (no Start9, RaspiBlitz, spare Android phones, or third-party relays) that runs EBP at home with `/admin` kept LAN-only and zero open router ports: works immediately for Invoices, and connects to an existing WooCommerce shop via outbound-only polling and Ed25519-signed invoice/status pushes from the home box. **Caveat:** this is a brainstorm and is not guaranteed to be built. Buying or running home hardware departs somewhat from EBP's main focus on beginners who want the easiest possible setup from a phone (DigitalOcean stays the primary beginner path), so we will only pursue it if it stays simple and does not dilute that focus. Notes: [docs/dev/UMBREL.md](dev/UMBREL.md).
- **Plug-in Raspberry Pi box & cost-covering fundraiser kits (brainstorm — not promised).** A plug-in home/shop box built without maintaining a custom OS image or designing a custom mainboard: stock, already FCC/CE-certified **1 GB Raspberry Pi 4 ($35) or Pi 5 ($45)** (~$65–$75 all-in with official USB-C power supply, high-endurance SD card, and custom open-source 3D-printed EBP enclosure) running stock Ubuntu Server 24.04 ARM64 flashed with Raspberry Pi Imager and EBP's existing `cloud-init` setup block. Reachable on LAN at `ebp.local` with `/admin` never exposed to the public internet and **zero third-party relays** (works out of the box for Invoices, Outbound-Only WooCommerce Pull Mode, and eventually Counter POS; optional direct home UPnP/DDNS for public Pay Pages). An optional tiny, open-source low-speed **GPIO Status HAT** (~$4–$8 assembled; OLED screen for `ebp.local` / `"Paid!"`, status LEDs, and a physical Pause switch) could add bespoke EBP hardware without modifying the Pi or triggering $5k–$25k FCC/CE recertification (no custom SBCs or CM4/CM5 carrier boards). EBP software and all enclosure/HAT/flashing files will **always stay free and open source**; pre-flashed kits could optionally be offered in small pre-ordered batches purely as a **transparent, cost-covering fundraiser** (never for profit) to help pay for testing, domains and project expenses — and EBP's setup wizard still refuses any pre-existing wallet so only the buyer ever generates or sees their 12 recovery words. An optional plain-Markdown **EBP Agent Skill** (for Omarchy and other AI-assisted desktops) could also help owners walk through setup and read scrubbed Doctor reports without ever touching secrets. **Caveat:** this is a brainstorm and is not guaranteed. Supporting physical hardware departs somewhat from EBP's primary beginner-first cloud path (DigitalOcean stays the easiest day-one path), and it would only be considered after `v1.0`, ARM64 (`v0.8`), and outbound pull mode are proven. Notes: [docs/dev/APPLIANCE.md](dev/APPLIANCE.md).
- **Optional Bitcoin-backed credit line through Surge (brainstorm — not promised).** Let an owner, only if they turn it on, open a **Bitcoin-backed credit line** from their dashboard through [Surge](https://www.surge.credit/) — non-custodial credit infrastructure where each credit line is its own Taproot vault on Bitcoin (the bitcoin never leaves the vault), a threshold signer network cosigns, and lending pools on Base fund the stablecoin draw (about 30 minutes to arrive; borrow without selling your coins, repay and the same BTC comes back). Sketch: a collapsed **Advanced → Bitcoin credit (Surge)** card; the owner's own wallet signs and **EBP itself never signs, never holds funds or keys, never takes custody and never becomes the lender** (the money comes from Surge's lending pools, not from EBP); plus a plain-English warning screen explaining what a collateralised loan is — at **90% loan-to-value** (or when the term ends unpaid) the vault's BTC can be **liquidated by open Dutch auction**, which is exactly how beginners lose coins, so it is off by default, labelled advanced, and never part of the easy path. **How EBP could earn — optional only:** Surge lets a platform set its own fee on each draw; EBP would offer that as a **voluntary donation the owner chooses, 0–1% (default 0.5%)**, where **0 turns it off entirely** — no required cost for anyone, which is intended to keep EBP out of the “financial entity” line. *(Caveat: brainstorm, not promised. Depends on Surge API access and maturity (pilot-scale volumes as of late 2026), a TypeScript Borrow SDK inside EBP's mostly-Rust/JS dashboard, on-chain Taproot BTC as collateral (Ark VTXOs and Lightning funds would have to be offboarded to on-chain first), the owner's own AML/sanctions checks, and — because this is a margin position — probably a post-v1.0, opt-in advanced feature at most.)*

## What is not promised

Shopify before 1.0, in-person counter POS before Shopify, refunds (bitcoin payments are final), more than two hosts before 1.0, non-Bark Ark implementations (such as Arkade), browsers other than Chrome and Brave, and big balances: the server keeps only a small till by design.
