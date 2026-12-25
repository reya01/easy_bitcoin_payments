# If the shop's website is taken over (planning and status)

**Why this exists.** Bugs in PHP, WordPress or a plugin can let a stranger take over
a WooCommerce site. A recent example is PHP2Shell
([Wiz write-up](https://www.wiz.io/blog/php2shell-php-rce)): two bugs in PHP itself
that, according to that write-up, allow remote code execution or memory disclosure
without logging in, on almost every PHP version of the last decade, with fixes
released on 21 October 2026. EBP is not written in PHP and runs on a separate server,
but the shop is part of the system. We cannot fix PHP. We can make a hacked shop
matter less.

**Recorded decision (8 Nov 2026):** the pause switch, owner-only key limits, optional
address lock and payment summary were added specifically in response to PHP2Shell,
so that a future PHP/WordPress takeover has a small, bounded effect. Code comments
in `src/shopkey.rs` and `src/auth.rs` point back here.

## What a hacked shop can and cannot do

| An attacker who controls the shop can... | Today |
|---|---|
| Move money out of the EBP server | **No.** Payout address, sweeps and the wallet need the admin password and phone code/passkey when two-step sign-in is on (or a one-tap passkey approval in opt-in Passkey-only mode, with password + app code as fallback). A payout change waits a day. |
| Reach the EBP server, wallet or recovery words | **No**, if EBP runs on its own server (the recommended setup). Never put WordPress or any PHP on the EBP server. |
| Steal the shop's API key and signing secret | Yes (they are in the shop). |
| Use the API key to change where shop notifications go, replace the key, or mark late payments handled | **No longer.** These need the owner's admin session, and changing the webhook address or rotating the API key also requires the admin password + 2FA / passkey step-up. |
| Use the API key to create, read or cancel payment requests | Yes (that is the shop's job), scoped strictly to shop invoices (`source = 'shop'`, never standalone invoices or Pay Pages) and bounded by the server's size limit per request (default 1 BTC) and 60 new requests a minute. |
| Use the API key to read the payout address, security activity, notification log or late-payment list | **No longer.** These need the owner's admin session. |
| Show customers a fake payment page or address (money goes to the attacker, never touching EBP) | **Yes.** The most dangerous case. Detected by the owner's wallet check and, if turned on, the daily payment summary. The opt-in Branta wallet checkmark can also warn customers in Branta-aware wallets, but it is not a guarantee. |
| Mark orders paid without payment (free goods) | Yes. EBP funds are not lost; the loss is stock. |

## What exists now

- **Pause new payments** (Settings): one switch. New payment requests are refused;
  ones already started still finish. The shop's key cannot undo it.
- **Owner-only actions:** changing the shop notification address, making a new signing
  secret, replacing the API key, resending notifications and marking payments handled need
  the admin session, not the shop's key — and changing the webhook address, rotating the
  signing secret, or replacing the API key also require the admin password and second step
  (or one-tap passkey approval in opt-in Passkey-only mode). Reading the payout address,
  the security activity, the notification log and the late-payment list also require the
  admin session.
- **Limits on the key:** one payment request can be at most `EBP_MAX_INVOICE_SATS`
  (default 100,000,000 sats = 1 BTC) and one key can make at most
  `EBP_INVOICE_RATE_LIMIT_PER_MIN` (default 60) new requests a minute; over that the
  server answers 429 "Too many payment requests".
- **Optional shop-address lock** (Connect tab): the key only works from the address
  you list, so a leaked key is useless elsewhere. Off by default. Shared hosting can
  change its outgoing address, so it is optional and easy to remove.
- **Optional payment summary** on the phone alerts: once a day (only on days with
  payments), every payment, or not at all. Counts only, never amounts. Includes a
  reminder to compare with your own wallet. Alerts themselves stay opt-in.
- **Optional wallet checkmark (Branta)** (Settings): registers invoice addresses with Branta so Branta-aware customer wallets can show your shop name and warn about unknown or tampered addresses. Off by default, a separate paid third-party service, and it never decides payments or protects a compromised server. See [BRANTA.md](BRANTA.md).
- **Written steps** for a hacked or exposed shop:
  [IF_SOMETHING_LOOKS_WRONG.md](../IF_SOMETHING_LOOKS_WRONG.md), section 6.

## Planned, in rough order

1. **Narrow the key further:** separate keys for "create payments" and "read status".
2. **Hourly/daily totals** on the key (the per-minute and per-request limits exist now).
3. **Daily wallet check** on the dashboard (the weekly card stays until there is real
   volume).
4. **Plugin hardening:** keep it small; no file writes; secrets in `wp-config.php`
   rather than the database; signed plugin releases.
5. **A WordPress care page:** managed hosting, automatic PHP and WordPress updates,
   few plugins, two-step sign-in on WordPress, a firewall. (The customer-side address
   check is now implemented as the opt-in Branta wallet checkmark; see above.)

## Open questions

- Is the shop's outgoing address stable enough on typical shared hosting for the
  address lock to be worth recommending?
- Should "pause" also be reachable without the dashboard (for example a link in a
  phone alert)? That would be another way in; undecided.
