# Roadmap

Plain and honest. **Order, not dates.** Every stage ends at a **gate**: a test
someone can run, not a day on the calendar. A stage is finished when its gate
passes. The owner decides what ships. Detailed plans live in `docs/dev/`.

Rules that shape every stage:

- **Not losing money comes first.** A feature waits if its money path has not been tried.
- **One easy path for beginners** (DigitalOcean, Noah on Android, Arké on iPhone).
  Other routes are for advanced users, and are labelled that way.
- **Money code is Rust.** JavaScript is for design only.
- **Real volume for every step.** v0.4 needs 1,000,000 sats received on the owner's real-money server (shop payments and invoices together, as Home's "Received so far" counts them). Every 0.1 step after that needs another 1,000,000: 2,000,000 in total for v0.5, 3,000,000 for v0.6, and so on to 7,000,000 for 1.0. Counted from the first payment, never reset.
- **No tracking.** Nothing new phones home.
- A change that breaks something for existing users is marked **BREAKING** in the
  release notes and is tested before it ships.

## Where we are

| | |
| --- | --- |
| **Live: WooCommerce** | Lightning and Ark checkout, automatic payout to your own wallet, backups, one-tap updates, emergency withdrawal, releases you can rebuild and check. Still experimental: start small. |
| **Available (opt-in): Invoices, Pay Pages and your own address** | Get paid without a web shop: make an invoice to send as text or a picture (paid by Lightning or Ark within 24 hours), or share a Pay Page with your name and logo for tips, donations or fixed prices. **Use your own address** moves from the free `sslip.io` name to your own domain, keeping the old one as a backup. All three graduated out of testing on 20 December 2026 and stay off until you turn them on. Plan: [docs/dev/INVOICES.md](dev/INVOICES.md). |
| **Release candidates: 0.3.4 – 0.3.7** | Release candidates (latest 0.3.7-rc2, 20 December 2026: adds the built-in Help tab & deterministic warning explanations, Get Paid tab on by default with Invoices/Pay Pages switches, larger framed logos + editable Shop name, fun mascot task animations, Pay Pages fiat-comma & currency guard, watcher blank-dedupe fix, settlement fail-closed round check, `ring` constant-time auth & `OsRng`, `.co.uk` DNS hint, Doctor `host:port` scrub, and `rusqlite 0.44` / `caddy 2.11` updates; 0.3.7-rc1 upgraded the wallet to Bark `0.9.1` with native scheduled delegated refreshes, retired EBP's hand-rolled renewal scheduler, simplified coin-expiry alerts, and added Pay Pages; 0.3.6 added the Settings Bitcoin price-sources picker, CSP-safe EBP-styled PDF receipts, 72-hour payout-address change warning on Home, quieter sub-330-sat remainders, stacked/outlined bottom nav, Bull Bitcoin price source, and faster pages/leaner VPS footprint; 0.3.5 added the running-release check, Home in your own currency, money received and milestones, weekly phone summary, and checkout branding; 0.3.4 added): use your own address (for example `pay.myshop.com`) behind a Settings switch, a payout-address wait of at least 24 hours on real-money servers, bookkeeping files with every payment, phone alerts that arrive in seconds with the topic name hidden, and a reminder to turn on two-step sign-in. |
| **Next: v0.4** | Steady shops and invoices (below): 30 days of real use on the owner's shop with no lost funds, 1,000,000 sats received in total across payments and invoices, and the short real-money invoice list in [INVOICE_DRILL_COVERAGE.md](dev/INVOICE_DRILL_COVERAGE.md). |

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

1. **An independent security review** of the code that handles money, keys and sign-in, plus a current threat model ([first version](dev/THREAT_MODEL.md)). Every finding is fixed or written in [KNOWN_ISSUES.md](KNOWN_ISSUES.md).
2. **Someone else rebuilds a release** and gets the same files, and releases are also signed with a key the maintainer holds. (Releases already rebuild byte for byte on two machines inside GitHub; this adds a person outside it.)
3. Smaller: a signed "paid" event for people who connect their own tools. (Invoice duplicate and Print / Save PDF shipped in 0.3.6.)
4. Machine-checked money logic: extend the existing fuzz, whole-server simulator and Kani proofs to prove that a coin is counted once and only to its own invoice (needs a model of the database).

*Gate:* review done and findings closed; two independent rebuilds match the published image; 2,000,000 sats received in total.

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

1. **Sovereign Hybrid Compute: a tested guide for advanced users.** A written, step-by-step install on a Sovereign Hybrid Compute server, tried from scratch and by update from the previous release. DigitalOcean stays the easy path unless the provider offers a paste-in script or an API. First we find out what they offer (server locations, a standard Linux image, startup scripts, an API, whether they accept bitcoin); their site does not say.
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

One at a time, only when WooCommerce and invoices are solid:

- **Shopify.** Later than first hoped: Shopify's recent changes make outside payments harder, so it needs its own careful plan ([docs/dev/SHOPIFY.md](dev/SHOPIFY.md)).
- Silent Payments payouts, Lightning payouts, refunds, and automatic updates. (Branta address checks are already built as an opt-in setting; see [docs/dev/BRANTA.md](dev/BRANTA.md).)
- More hosts (Render and others).
- **A DigitalOcean Marketplace 1-click app.** Tap "create", open the setup page on your phone, done in about 10 minutes. The server image is built and tested by the automatic checks like every release.

Already shipped in 0.3.x/0.4.0 and no longer future work: Pay Pages (a public "pay me" page with fresh invoices), the shareable doctor report, accounting exports (QuickBooks, Xero, monthly statement) and Branta wallet address checks (opt-in).

## Ideas for later (not yet scheduled)

- **Pirate Ship shipping integration.** A specific integration with [Pirate Ship](https://www.pirateship.com/) for shipping labels/tracking alongside WooCommerce orders, kept separate from payment secrets and requiring its own privacy and third-party review before implementation.
- **One-time "Pair WooCommerce" code.** Replace copying the Server address, API key and signing secret into the plugin with a short-lived one-time pairing code that the WooCommerce plugin exchanges for the connection details; keep the existing manual setup working alongside it.

## What is not promised

Shopify before 1.0, refunds (bitcoin payments are final), more than two hosts before 1.0, browsers other than Chrome and Brave, and big balances: the server keeps only a small till by design.
