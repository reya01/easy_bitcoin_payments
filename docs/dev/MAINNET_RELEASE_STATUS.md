# First real-money release: where things stand (updated 29 December 2026)

This is the one page to read before deciding to cut a release that is meant to be
tried with real money. It replaces older signet-only wording in
`RC_CHECKLIST.md`; the rest of that file (CI checks, release steps, name and
security decisions) still applies. Nothing here publishes anything: tags,
releases and GitHub settings stay with the owner.

No addresses, invoices or transaction ids are recorded here or anywhere in the
repository. Results are described in words.

## 1. Confirmed on mainnet with real money

| What | Result | Where recorded |
| --- | --- | --- |
| Setup on a fresh server in live mode, wizard end to end | Worked | owner's run, 15 Nov |
| Lightning payment, 1,000 sats (admin test payment) | Paid; the server held the full amount, no fee taken | `archive/MAINNET_DRILL_2026-11-15.md`, owner's run |
| Ark payment, 1,000 sats | Paid; full amount held | owner's run |
| Shop link-up (real WooCommerce store), then two small orders, one Lightning and one Ark (about 154 sats each) | Both orders paid and the shop received the payment notices ("Your shop is receiving payment notices") | owner's run, 15 Nov |
| Sweep to the owner's own Ark wallet | 1,000 sats arrived | owner's run |
| Routine upkeep (coin renewal) | Three renewals (1,000, 554 and 754 sats) all completed; the held balance fell by about 5 sats in total | owner's run, 16 Nov |
| Late full payment: a 1,000-sat Lightning invoice paid after its 20-minute countdown ended (the page showed Expired first) | Expired order turned Paid within about two minutes of paying | owner's run, 16 Nov |
| Ark checkout: the new "type this exact amount" box (309 sats), typed into Arké | Box clear and prominent; order paid and the shop was notified | owner's run, 16 Nov |
| Weekly wallet check on a new server; Pause and Resume; test notification; payments CSV; backup download and check | All worked: the check waited until 22 November, pausing refused new payments, the CSV matched every payment, the backup held 6 files | owner's run, 16 Nov |
| Test server, 17 Nov: pause and resume with a code box, a phone test alert, one Ark and one Lightning order through the real shop (about 155 sats each, the paid page showed a mascot), the payments CSV with the new `received_sats` column, Resend, a backup download and check, the "not available right now" message at the shop while paused, the checkout on a phone, and a server restart | All worked | owner's run, 17 Nov |
| Test server, 18 Nov: the first real signed update, 0.2.0-rc5 to 0.2.1-rc1 with `update.sh` (cosign signature checked against the release workflow and tag commit, digest identical to the release notes, version and balance and history unchanged, wallet connected). Then on rc1: the new Settings and Alerts tabs, pause and resume with a code, a phone test alert, one Lightning and one Ark order, a backup download and check, `update.sh --check` for the same version ("already runs") and for the older rc5 (refused as older), and a restart | All worked | owner's run, 18 Nov |
| Receive fees on Lightning | Receiver pays nothing at any size; EBP's crediting rule is correct | `archive/LIGHTNING_RECEIVE_FEES_2026-11-15.md` |
| Duplicate and late payments, stuck claims, fee ranges, board and offboard sizes | Measured; code changed to match (late full payment now completes) | `archive/SERIES2_TESTS_2026-11-15.md`, `archive/MAINNET_DRILL_RESPONSE.md` |
| Wallet restore from the 12 words, crash recovery | Worked (about a second) | `archive/MAINNET_DRILL_2026-11-15_round2.md` |
| Emergency exit, whole lifecycle on about 99,000 sats | Worked: claimable after about 24 hours at the predicted block; the claim paid the owner's own Bitcoin address directly; total cost about 700 sats (0.7%) | `archive/EMERGENCY_EXIT_2026-11-15.md` |
| Custom domain switch (`Use your own address`, zero-CLI address helper) + WooCommerce update | Worked end to end: switched from sslip.io to own domain with HTTPS certificate, updated WooCommerce Server address, and completed 3 live orders | owner's run, 12–13 Dec (`v0.3.6-rc5`/`rc6`) |
| Manual Invoices (Lightning & Ark) + styled PDF receipts + Pay Pages (`/pay/{slug}`) | Worked end to end on mainnet: paid Lightning invoice with PDF receipt, multiple Pay Page payments with auto-return and two-decimal USD formatting | owner's run, 12–20 Dec (`v0.3.6-rc5`–`v0.3.7-rc2`) |
| `v0.3.7-rc1` & `v0.3.7-rc2` signed Home updates on `barkd 0.9.1` (117 cumulative mainnet payments, 776,857 sats, 34 sweeps) | Worked: Home update cleanly moved to `0.3.7-rc2` + WooCommerce `0.3.7-rc2`; framed logos, Get Paid tab, Help tab, mascot celebrations, fiat comma guard (`1,500` refused), 8/8 Doctor checks OK, and penny-exact reconciliation across Payments, Transfers, QuickBooks, Xero, and Monthly Statement CSVs | owner's run, 17 & 20 Dec (`v0.3.7-rc1`/`rc2`) |
| `v0.3.8-rc1` signed Home update + **1,000,000-sat milestone** (135 cumulative mainnet payments, **1,098,922 sats**, 0 sats held) | Worked: 2 WooCommerce orders + 1 Pay Page payment, Passkey-only sign-in, mobile native Share, test notification, 8/8 Doctor checks OK (DB schema 21), and penny-exact reconciliation across all 5 CSVs | owner's run, 22 Dec (`v0.3.8-rc1`) |
| `v0.3.9-rc1` signed Home update + WooCommerce `0.3.9-rc1` + buyer receipt links + HTML Website button (143 cumulative mainnet payments, **1,107,677 sats**) | Worked: 5 WooCommerce orders + 2 Pay Page payments (including via pasted HTML Website button + auto-return), printable buyer receipts (`/r/{token}` with `RCPT-…`), Ark auto-sweep (4,444 sats exact), 8/8 Doctor checks OK (DB schema 23, plugin `0.3.9-rc1`), and sat-/penny-exact reconciliation across all 5 CSVs | owner's run, 25 Dec (`v0.3.9-rc1`) |
| `v0.3.10-rc1` signed Home update (`barkd 0.9.3`, DB schema `24`) + Day 1 `v0.4.0` invoice drills (148+ cumulative mainnet payments, **1,114,100+ sats**) | Worked: clean update to `0.3.10-rc1` + `barkd 0.9.3` (8/8 Doctor checks OK), 2 WooCommerce orders (exact + 1-sat overpaid with buyer receipt), and all 4 Day 1 invoice drills passed on mainnet: **3.1+3.2** part-paid (`1,000 + 1,000` sats Ark → `Part paid` → `Paid`), **4.1–4.3** cancelled then paid (`Cancelled` + `Paid after cancelling` alert → marked handled), **5.1** paid twice (`Paid` + `Paid again` alert, not double-counted → marked handled), and **1.5** two real wallets (Arké & Noah on iPhone) scanned QR and paid via Ark on Noah | owner's run, 27 Dec (`v0.3.10-rc1`) |
| `v0.4.0-rc1` signed Home update (DB schema `27`, `barkd 0.9.3`) + **1,245,188-sat milestone** (156 cumulative mainnet payment events across 150 paid/overpaid invoices, **1,245,188 sats**) | Worked: clean update from `0.3.10-rc1` to `0.4.0-rc1` (8/8 Doctor checks OK), 3 live WooCommerce orders (2 small + 1 larger order totaling 125,088 sats) all paid cleanly within 11–25 s, full 125,488-sat held balance auto-swept to the owner's Ark wallet on the next cycle, 0 PII leaked in exports, and exact sat-/penny-level reconciliation across Payments, Transfers, QuickBooks, Xero, and Monthly Statement CSVs | owner's run, 28 Dec (`v0.4.0-rc1`) |
| `v0.4.0-rc1` fresh **$6/mo 1 GB RAM DigitalOcean droplet** + **One-page store** live orders & intentional short-pay (161 cumulative mainnet payments, **1,398,865 sats**) | Worked: fresh 1 vCPU / 1 GB RAM droplet went from cloud-init to HTTPS setup in ~4 minutes, created a One-page store, completed 2 live test payments, and auto-swept to 0 sats in Arké; on the main server, created a One-page store (`USD 25.00` with hero photo, quantity, stock limit, buyer contact, and optional note), intentionally short-paid via Ark (checkout prompted cleanly for just the remaining balance), completed payment (`51,847 sats`), and confirmed the paid celebration, Home alert, Get Paid badge (`1`), and **Orders to fulfill** count | owner's run, 28–29 Dec (`v0.4.0-rc1`) |
| Opt-in **Branta Guardrail v2** live mainnet wallet verification | Worked: scanning a live mainnet EBP Lightning invoice in a Branta-compatible wallet displayed the shop name, logo, and *"Address verified by Branta"* badge | owner's run, 29 Dec (`v0.4.0-rc1`) |

## 2. Built before the later live runs, checked by CI and browser tests first

These items were built after the first 15–16 November tests and checked by
CI/browser tests first. Section 1 records what has since been confirmed on
mainnet; anything not reflected there or in section 3 still needs a live check.

- Emergency exit: automatic refresh before pricing, the optional "set aside
  fee money" box, the 1,500-sat floor with 5,000 to 10,000 recommended, the
  hard stop when the wallet cannot fund the exit, the outside-wallet wording,
  and the lower 50,000-sat minimum.
- Settings tab: every section folded to one compact row (title and a
  one-sentence summary); Phone alerts live on the Alerts tab.
- Phone alerts: the Home "Set up now" button leading to the steps, and the QR
  code removed. Copy-and-paste setup and a test alert worked on a real phone
  (16 November); the "open in ntfy" tap link is still untried.
- The optional first test payment (setup page and Home; the live server already
  had paid payments, so the Home card stayed hidden).
- Amounts in error messages shown in sats, clearer Alerts wording, and a
  checkout fix so the link back to the shop keeps the right wording.
- The brighter look on the checkout page and the admin page (colour, thick
  outlines, bottom tab bar with icons, mint "paid" page; styling only, every
  word and element id unchanged), and the four animated "paid" scenes with
  their built-in, read-only pictures (added after rc4, 17 November). Looked at
  in screenshots against a stub server and covered by the browser tests, not
  yet on a live server or a real phone. Worth a look in light and dark mode:
  Home, Settings, the checkout waiting, paid and expired pages.

- Added after that run, CI and browser tests only: compact Settings rows with Phone alerts on the Alerts tab, one Turn off button for two-step sign-in, Home no longer calling a failed routine renewal a failed withdrawal, and the signed `update.sh` (first real use is v0.2.1-rc1).

The next real-money session should look at these: update the server and look
at the folded Settings tab; set up phone alerts from Home; set up a fresh
server and look at the test-payment prompt on its setup page and Home (a play
money server shows the same screens); and, when there is enough on the server,
open the emergency-exit page.

**Added in 0.2.2-rc1 (19 November 2026); later live runs are recorded in section 1:**

- The whole balance is sent once it reaches a minimum, and nothing is kept by default (hard floors 1,500 sats for an Ark payout address, 50,000 for an on-chain one; the owner can raise them in Settings). Open question for the live test: an Ark send of an exact whole balance, with no change coin left, and whether the wallet takes any fee on it.
- The emergency withdrawal is opt-in. While on, 5,000 sats of regular Bitcoin stay as fee money (nothing else is kept back); **Send back what is above 5,000 sats** returns the extra (barkd `/onchain/send`). The opt-in and protection have been through CI and browser tests; sending back the extra fee money has not been tried on real money.
- Passkeys (beta): add, sign in with one, approve protected actions; the approval is tied to the signed-in session.
- A transfer never sends coins that are waiting in a renewal round (found in the pre-release review).
- A locked-down container, tighter password limits and a weak-password block.
- The checkout offers only Lightning and Ark; the code for regular Bitcoin payments is gone.
- The update helper's first real use was this update (0.2.1-rc2 to 0.2.2-rc1) on the owner's test server, 19 November 2026.

**Added in 0.3.0-rc1 to rc3 (20 to 21 November 2026), CI and browser tests; the owner's live checks of them are the next step:**

- barkd 0.9.0 (every Ark send says `"method":"ark"`), and the send journal: each transfer is written down first, an
  unclear one stops all transfers until the wallet's history or the owner ("It arrived" / "It did not arrive")
  settles it. Settling from history has not yet been confirmed on a real 0.9 send.
- The keep-an-amount setting is gone: every transfer sends everything that is free, and an emergency withdrawal
  takes everything on the server. Only the 5,000-sat fee money stays.
- The emergency section opens with one "next step"; the update card keeps the Console steps as a folded
  backup. A false "fee money is below what is kept" warning (found on the owner's test server; the check read an
  on-chain balance that is always 0 on this barkd); fixed in rc2.
- rc3 (fixes from a full-repo review): setup only uses a wallet it made itself; stricter transfer, sign-in and
  Lightning checks; no lost shop events; the weekly wallet check covers a skipped week. Details and what was
  declined: the project doc `full-review-validation-2026-11-21`.

**Added in 0.3.0-rc4 to 0.3.2-rc1 (21 to 22 November 2026); rc4 and 0.3.1 were tried by the owner on the test server:**

- Home: "Next round in" for upkeep waiting on the Ark server, the reason a renewal was asked for, a "waiting for the Ark
  server" line and a mempool.space link for an on-chain transfer, and a CSV download of transfers and upkeep (with
  fiat and price columns when a recent price was saved). Settings folds up when you leave it.
- 0.3.2-rc1 (CI only so far): "It did not arrive" is refused while the wallet history shows the transfer pending
  or sent for a different amount; the bare-binary installer checks the release signature; the update helper
  trusts its pinned cosign first; every container image is pinned by digest; a weekly check compares the pinned barkd
  with Second's Docker Hub image, GitLab's checksums and the tag's commit (Second does not sign releases).

**Added in 0.3.3-rc1 and rc2 (24 November 2026), CI and browser tests only:**

- rc1: a refused connection says why; a per-shop limit of 300 open payment requests; invoice number and customer name columns (migration 0015); the image's program matches the reproducible build, with `scripts/verify-release.sh`.
- rc2: the Invoices tab, off by default (graduated out of testing on 20 December 2026; migration 0016): owner-made invoices with a text and a picture to send, a send-privately warning, fresh Lightning invoice, cancel, search and CSV. Paid on real money by Lightning and by Ark (below); the rest of the drill is still to do.

**Added in 0.3.3-rc3 and rc4 (25 November 2026):**

- rc3: design only (balance card on Home, status pills, Settings in three groups, the Lightning or Ark switch at the top of the checkout). The owner updated, downloaded and checked a backup, and looked it over on a phone.
- rc4: invoices payable for 24 hours by Lightning or Ark with the real end time shown, the amount menu limited to currencies with a current price, a fix for the "invoice was paid" phone notice being repeated every minute or two, and a clearer "Where your money goes". CI and browser tests; the owner's check of rc4 is next.

**Tried by the owner on the real-money test server, 24 November 2026 (0.3.3-rc2 to rc3 code):**

- Invoices tab: one invoice paid by Lightning (1,111 sats) and one by Ark (priced at 1 euro, 1,845 sats); both showed Paid and the invoices CSV matched. The text and the picture copied and pasted. The repeated phone notice was found here (fixed in rc4).
- A real-money Lightning invoice asked for 24 hours got the full 24 hours from `ark.second.tech` (the play-money server gave 3 hours on 15 November).
- One Lightning and one Ark order through the real shop: both paid.
- "Move my money now" while coins were being renewed: nothing moved, and the page said how much was locked and to try again in a few minutes. Backup download and check: worked.

**Added in 0.3.2-rc3 (24 November 2026), CI and browser tests only:**

- Six new checkout characters (thirteen mascot pictures in all, ten scenes) and a small cheer on Home when a payment arrives (at most once a minute; it fails quietly).
- Setup: a wallet-create retry no longer stays blocked when nothing was made; an unclear transfer is settled from wallet history before the next send.

**Added in 0.3.2-rc2 (22 November 2026), CI and browser tests only:**

- Updating from Home asks for a fresh backup and the 12 recovery words (two boxes to tick; the server refuses without both). It first shows on the update after rc2.
- An unclear on-chain transfer's coin list stays readable, so the wallet's history can settle it; a test guards that only the emergency-withdrawal buttons can spend the on-chain fee money.
- The bare-binary installer uses the newest pre-release while there is no stable release.
- Newer database library (SQLite) and Caddy 2.11 (later confirmed on mainnet with `v0.3.7-rc2`; see section 1).

## 3. Still open (ahead of v0.4.0 & v0.5 audit)

Needs a real-money check or an answer from someone else:

- Finish the **1 remaining real-money Day 2 invoice drill check** for the `v0.4.0` gate
  (`10a+10d`: multi-day expired invoice + next-day reconciliation; `1.5`, `3.1+3.2`, `4.1–4.3`,
  and `5.1` were completed on `v0.3.10-rc1` mainnet on 27 December 2026; see
  [INVOICE_DRILL.md](INVOICE_DRILL.md) and [INVOICE_DRILL_COVERAGE.md](INVOICE_DRILL_COVERAGE.md)).
  The 30-day soak and 1,000,000-sat volume gate are already complete.
- Observe one native `barkd 0.9.3` scheduled delegated renewal on mainnet (now
  that EBP's hand-rolled renewal scheduler is retired).
- Confirm one fresh restore from a `v0.3.7+` `.ebpbackup` (verifying Pay Pages,
  custom branding/logo, own-domain settings, and two-step sign-in coming back
  off cleanly).
- Confirm settling an unclear transfer from `barkd 0.9.3` history on a live send.
- Try one real on-chain sweep using the advanced CSV payout address pool (shipped in `v0.3.8-rc1`).
- Lightning claims depend on mailbox notifications; a missed one stayed stuck
  for hours in the drills. Ask Second how claims are issued and whether a
  missed one can be retried.
- Independent security audit of the payment server and wallet integration
  (Issue #444, targeted for `v0.5`).

Decided (16 November 2026):

- Spending exited coins into a wallet kept on the server needs the wallet's
  database file and is untested. Closed by wording: the screen and guide tell
  owners to send the claim to an outside wallet, which the real exit test showed
  works directly. The backup guide already says the database file carries an
  exit in progress.
- The emergency-exit floor is 50,000 sats (was 100,000): a full real exit cost
  about 700 sats. Moving money to the payout address stays the better first
  choice.

Decisions for the owner:

- Public name, security reports setting, protected tags, stale branches
  (`RC_CHECKLIST.md` section 3).

## 4. Suggested wording about real money, for release notes

Use this in place of any signet-only line in the notes of a release:

> Fresh setup defaults to real bitcoin (mainnet) with an explicit experimental-software
> warning; play money (signet) remains selectable on the setup screen or via
> `EBP_MODE=test` (see `docs/START_HERE.md`). Real bitcoin has been used end to end on a
> small scale: payments over Lightning and Ark, a WooCommerce shop, payouts to
> the owner's own wallet, and a full emergency withdrawal. It is still
> experimental. Use only an amount you can afford to lose, keep payments small
> (the server can cap each one), and read `docs/KNOWN_ISSUES.md` first. The
> emergency withdrawal is off until you turn it on, takes at least a day, needs
> regular Bitcoin on the server for fees (the page asks for at least 5,000 sats
> once it is on), and should pay an address in a wallet you hold outside the
> server.

Before tagging: move the `Unreleased` part of `CHANGELOG.md` under a new
heading, update the version in the places `RC_CHECKLIST.md` section 4 lists
(`scripts/check_release_version.sh` checks them), and run the manual
**Release dry run**. A server created from `main` already runs these changes;
a server built from an older tag needs `docs/UPGRADING.md`.
