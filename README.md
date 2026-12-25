# Easy Bitcoin Payments

**Easy Bitcoin Payments lets you accept Bitcoin without a payment company in the middle.** You run a small server of your own — connected to your **WooCommerce shop**, or standalone with **Pay Pages and Invoices** (no shop needed). Customers pay with Bitcoin on a simple checkout page (Lightning or Ark), receive a printable/saveable receipt link, and orders are marked paid automatically. Your earnings are moved to a wallet that you control, and there are no software fees. It is free and open source, still experimental, and fine to try on **real bitcoin (mainnet) in small amounts** (or practice on play money first).

> **⚠ EXPERIMENTAL: NOT FOR PRODUCTION USE.** This is pre-release software. Its
> wallet integration has not been audited and no independent security audit has
> been completed. Running on **real bitcoin (mainnet)** with small amounts is
> okay — just pick **Mainnet: real bitcoin (experimental)** during setup (see
> [START_HERE.md](docs/START_HERE.md#real-money-experimental); the setup page
> starts on play money / signet if you want zero-cost practice first, or you can
> pre-select mainnet with `EBP_MODE=live`). Mainnet has been tested end to end
> across 140+ live payments (Lightning and Ark, WooCommerce, Pay Pages, website
> buttons, buyer receipts, payouts to the owner's own wallet, and a full
> emergency withdrawal; results in
> [docs/dev/MAINNET_RELEASE_STATUS.md](docs/dev/MAINNET_RELEASE_STATUS.md)).
> Still, treat it as experimental: keep only small amounts (a few thousand sats)
> on the server — an amount you can afford to lose.

[Tip/Donate to the project using Easy Bitcoin Payments Pay Pages feature](https://pay.easybitcoinpayments.xyz/pay/beer)

## Goals

Accept Bitcoin **while holding your own keys**, in a way that is as easy as
possible, even for someone who has never used a terminal. The aim is that a
non-technical shop owner can set it up and manage it entirely from a phone, and
that nobody else, not us and not a payment company, ever holds their money. We
trade some purist trust-minimization for that accessibility, on purpose, and we say
plainly where.

**Why Ark?** Ark makes a fundamentally lower-risk design possible for a small
business. Moving money off the server with regular Bitcoin transactions is only
worthwhile in larger amounts, but Ark lets the server sweep even tiny payments out
to your own wallet within minutes. Less bitcoin sitting on a server that is
connected to the internet means less to lose if it is ever compromised, while you
still hold your own keys. (In exchange, fast payments rely on the Ark server staying
online; if it ever disappears you can exit to regular Bitcoin on your own.)

**Our design stance.** AI is making software easier to attack, and in this
environment a hack is a matter of *when*, not *if*. We cannot fix that by "coding
harder": every program has bugs we have not found yet. So EBP is built around
choices that make a break-in matter less: keep little money on the server,
keep the keys with you, make payouts go to one fixed address that takes a day to
change, ask for a second lock (a code from your phone, or **Passkey-only** approval) before anything risky, and
keep the amount of code and number of moving parts small. (Example: after the PHP2Shell bugs showed that any PHP shop can be taken over, we made sure a hacked shop cannot move your money, and added a one-click pause and optional limits on the shop's key.) We still write careful
code and test it, but we plan as if something will go wrong and ask, "what is the
worst that could happen then?"

## What we do and do not protect against

Being honest about this matters more than sounding safe.

**Built to hold up if these happen:**
- *Your shop website is hacked.* The shop's key can create payment requests (scoped to shop invoices only) but cannot change where your money goes. You can pause new payments with one switch.
- *Someone learns your admin password.* With two-step sign-in on (or **Passkey-only** mode), they still need a code from your phone or a registered passkey to sign in, change your payout address, change shop/custom webhooks, rotate your API key, or change when the server sends money to you — and a changed payout address waits a day before it is used.
- *The payment server is attacked.* It holds only a small amount at a time (the rest is moved to your own wallet), and nobody but you holds your keys.

**Not protected, so please plan for it:**
- Someone with full control of the payment server can take what it holds at that moment, and can read its keys.
- Your recovery words, phone or authenticator in the wrong hands. Lose the recovery words and nobody, including us, can recover them.
- A hacked shop can still show your customers a fake payment page. EBP cannot see that happen.
- Bugs in the software we build on (including the Ark server and wallet) and in ours. No independent security audit has been done yet, which is why real money should stay limited to small experimental amounts.

The longer lists are in [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md) and [docs/dev/SHOP_COMPROMISE.md](docs/dev/SHOP_COMPROMISE.md).

## Continuous security review

Security of merchant funds is our primary design constraint, not an afterthought. This repository is under continuous, layered automated review using multiple independent AI model families — so no single model's judgment is trusted on its own:

- **Diff, aggregate, and full-repo audits:** Newly merged changes are reviewed at the diff level (with priority on payment and key-handling code), merged history is reviewed in aggregate to catch split-commit attacks, and the full codebase is periodically re-audited.
- **Supply-chain and release checks:** Dependencies are checked against RustSec and the CISA KEV catalog, dependency-update PRs get dedicated scrutiny, and release notes are cross-checked against the actual code diff.
- **Human-in-the-loop fixes:** Confirmed findings are verified independently before alerting the maintainer; automated patch proposals require a failing-then-passing reproduction test, green CI, and an adversarial review from another model family — and a human always merges or rejects every change.

We intentionally do not publish exact scan schedules, model choices, or internal thresholds. For the full overview and honest limitations, see [docs/SECURITY_REVIEW.md](docs/SECURITY_REVIEW.md).

## Get started (beginner path)

A small DigitalOcean server, plus either a WooCommerce shop or standalone Pay Pages & Invoices. No terminal needed.

1. **Create the server** by pasting our ready-made setup text into DigitalOcean.
2. **Wait 15 to 30 minutes**, then read the web address and setup code from the server's Console.
3. **Open that address** and follow the setup page: network choice, 12 recovery words, admin password, and your payout wallet.
4. **Connect your shop** with the WooCommerce plugin — or turn on **Pay Pages / Invoices** under **Get Paid** with no shop at all.

Every click is spelled out in **[docs/START_HERE.md](docs/START_HERE.md)**. Once running, your dashboard also includes a searchable **Help** tab with plain-English guides and copy-paste AI helper prompts.

## Other ways to run it

Another hosting company, or your own computer: [docs/OTHER_HOSTS.md](docs/OTHER_HOSTS.md). On a VPS from the command line: [docs/START_HERE_ADVANCED.md](docs/START_HERE_ADVANCED.md).
WooCommerce is the supported, first-class shop. On the **Get Paid** tab (off until you turn them on), you can also use **Invoices** (send as a link, printable invoice, or QR code) and **Pay Pages** (shareable pages for tips, donations, or fixed prices, plus an optional embeddable **Website button**, buyer receipt links at `/r/{token}`, and signed custom webhooks for `pay_link.paid`). Shopify comes after version 1.0 ([roadmap](docs/ROADMAP.md), [Shopify notes](docs/dev/SHOPIFY.md)). Optional wallet-side payment-address verification with Branta can be turned on in Settings (off by default; a separate paid Branta account/approval is required; [notes](docs/dev/BRANTA.md)).

## How it compares to BTCPay Server

BTCPay Server is the established self-hosted Bitcoin payment processor, and it is
the right tool for many merchants. EBP shares its mission (self-hosted, you hold
the keys, no middleman) but aims at a different merchant.

| | BTCPay Server | EBP |
| --- | --- | --- |
| Stack | C#/.NET, years of accumulated features | Rust, a single binary plus SQLite |
| Payment rails | Lightning channels and on-chain | Ark (Lightning and on-chain also supported) |
| Inbound liquidity | You must arrange it | None needed |
| Bitcoin node | Full node required | None |
| Upkeep | Chain sync, channel management, several services | One server, no chain sync |
| Money on the server | Lightning keys and channel funds | A small "till", sent whole to your wallet automatically |
| Setup | Sysadmin-grade | Paste one block of text, no terminal |
| Lightning trust | No third party on the payment path | Depends on the Ark server |
| Features | POS, crowdfunding, pay buttons, plugins | Invoice API, checkout page, buyer receipts, WooCommerce plugin, Get Paid tab (invoices, pay pages, website buttons, custom webhooks), built-in Help |
| Maturity | Thousands of merchants in production | Pre-release, unaudited |
| Managed from | Desktop first | Phone friendly |

**Where BTCPay wins:** real Lightning channels with no third party in the payment
path, years of production use, and a much broader ecosystem. If you want maximum
trust-minimization, or you already run a node, use BTCPay.

**Where EBP wins:** no node, no channels and no liquidity to manage; setup a
beginner can finish; and little or no loss if the server is ever compromised.

We do **not** claim EBP is more secure than BTCPay Server. It is **lower risk, on
purpose**: the server only ever holds a small amount of money, so less is in harm's
way. A smaller prize is not a stronger vault; it is a different bet.

For example, set your payout address to an Ark wallet on your phone (Noah on Android, Arké on iPhone). The server
keeps nothing: once it holds at least 1,500 sats (the default and lowest setting
for an Ark address), it sends everything to your wallet, usually within minutes
(coins the Ark server is renewing follow after its next round, usually under an
hour). So with the default settings the server holds only a few thousand sats at
most at any moment. (With an on-chain payout address the minimum is 50,000 sats,
because every on-chain send pays a network fee.) Then, if your wallet
supports it, have the phone wallet move funds to regular on-chain Bitcoin once they
pass a threshold you choose. You hold the keys the whole way, and as your balance
grows, more of it sits in colder storage. The full, blunt comparison:
[docs/dev/TECHNICAL.md](docs/dev/TECHNICAL.md#ebp-vs-btcpay-server-an-honest-comparison).

## More

- [docs/WOOCOMMERCE.md](docs/WOOCOMMERCE.md): connect a WooCommerce shop
- [docs/OWN_DOMAIN.md](docs/OWN_DOMAIN.md): move from `sslip.io` to your own domain (like `pay.myshop.com`)
- [docs/KEEPING_WORDPRESS_SAFE.md](docs/KEEPING_WORDPRESS_SAFE.md): keeping the shop itself safe
- [docs/RECIPE_BACKUP.md](docs/RECIPE_BACKUP.md): backups and restore
- [docs/RESTORE_DRILL.md](docs/RESTORE_DRILL.md): practice a restore on a new server, step by step
- [docs/UPGRADING.md](docs/UPGRADING.md): updating
- [docs/SILENT_PAYMENTS.md](docs/SILENT_PAYMENTS.md): using Silent Payments (`sp1…`) for on-chain sweeps
- [docs/GLOSSARY.md](docs/GLOSSARY.md): plain-English glossary of terms
- [docs/IF_SOMETHING_LOOKS_WRONG.md](docs/IF_SOMETHING_LOOKS_WRONG.md) and [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md)
- [docs/SECURITY_REVIEW.md](docs/SECURITY_REVIEW.md): how this repository is continuously reviewed for security problems
- [.github/SECURITY.md](.github/SECURITY.md): reporting a vulnerability
- **Developers:** [docs/dev/TECHNICAL.md](docs/dev/TECHNICAL.md) (architecture, API, configuration), [.github/CONTRIBUTING.md](.github/CONTRIBUTING.md)

MIT licensed ([LICENSE](LICENSE)).
