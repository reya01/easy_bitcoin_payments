# Invoice drill: what the automatic checks already cover

For [INVOICE_DRILL.md](INVOICE_DRILL.md), the real-money checks the v0.4 roadmap asks for. This page
says which rows CI already proves on every change, so the owner's real-money time goes only to what
a test cannot show: real wallets, real fees, real phones, the real Ark server.

An invoice from the Invoices tab is an ordinary row in `invoices` with `source = 'manual'`
(`src/manual_invoice.rs`). Every rule that counts money (counted once, part payments, the top-up
window, the 3-hour late window, cancelled invoices) is the same code as for shop orders, and is
machine-checked in `src/credit_rule.rs` (Kani, `tests/proofs/`). So a shop-order test of one of those
rules covers Invoices-tab invoices too.

Kinds of test: **Rust** (`cargo test`, unit and watcher tests), **API** (`tests/api_flows.rs`, the
real server over HTTP), **Browser** (`tests/e2e/invoices_tab.py`, the real page with mocked answers),
**Full stack** (`tests/e2e/run_e2e.py`, the real server with a fake wallet).

| Row | Covered by | Mainnet / phone status (as of 25 Dec 2026) |
|---|---|---|
| 1.1 make an invoice | API `the_invoices_tab_is_owner_only_off_by_default_and_numbers_invoices`; Rust `an_invoice_is_open_for_a_day` | Done on mainnet |
| 1.2 the message text | Browser "makes an invoice: text without the customer name, picture, warning, copy" | Done on mainnet |
| 1.3 Lightning expiry | Rust `lightning_expiry_is_read_from_the_invoice`, `crafted_lightning_invoices_are_read_exactly` | Done on mainnet (24 h window confirmed on `ark.second.tech`) |
| 1.4 copy, share, picture | Browser (copy, picture decoded: no customer name or note) | Done on mainnet (copy, picture, mobile native Share verified) |
| 1.5 two wallets scan the QR codes | QR maker checked with OpenCV and a browser render | **LEFT TO DO:** scan Lightning QR & Ark QR with two different real wallets |
| 1.6 "Send this privately." | Browser | Covered by CI |
| 2.1 paid by Lightning, receipt, alert | Rust `a_lightning_payment_of_our_own_invoice_pays_the_order_in_full`, `a_paid_invoice_from_the_invoices_tab_notifies_the_phone_once`; Browser receipt case | Done on mainnet (paid, PDF receipt, phone alert verified) |
| 2.2 paid by Ark, amount typed | Rust `tick_applies_matching_payment`; Full stack "ark payment" | Done on mainnet |
| 2.3 balance on Home | | Done on mainnet (1,107,677 sats across 143 payments, all swept) |
| 3.1 part paid | Rust `an_underpaid_invoice_is_still_the_open_one_for_its_order`; Browser part-paid row | **LEFT TO DO:** pay 1,000 of 2,000 sats by Ark |
| 3.2 rest within 15 minutes | Rust `topup_completes_an_underpaid_invoice`, `a_top_up_five_minutes_after_the_first_payment_is_counted` | **LEFT TO DO:** pay remaining 1,000 sats within 15 min |
| 3.3 rest after 16 minutes | Rust `topup_window_closes_after_the_first_partial_payment`, `a_top_up_written_down_as_too_late_is_never_also_counted_after_expiry` | Covered by CI |
| 3.4 part paid, left | Rust as 3.1 | Covered by CI |
| 4.1 cancel | Rust `cancel_pending_invoice`, `cannot_cancel_twice`; API (cancel) | **LEFT TO DO** (part of 4.1–4.3) |
| 4.2 paid after cancelling | Rust `cancelled_invoice_is_never_revived`, `a_payment_to_a_cancelled_invoice_is_written_down_against_it_and_not_counted`; Browser "money after cancelling and a second payment show on the invoice with their own words" | **LEFT TO DO:** pay copied Ark address after cancelling |
| 4.3 mark handled | Browser "late money can be marked handled from the invoice"; Rust `late_and_counted_payments_show_on_the_invoice` | **LEFT TO DO:** press **Mark handled** on 4.2 |
| 5.1 paid twice | Rust `an_invoice_paid_twice_on_time_counts_the_first_and_writes_down_the_second`, `fuzz_payment_streams_are_counted_once_and_only_to_their_own_invoice`; Browser (Paid again) | **LEFT TO DO:** pay same Ark address twice, press **Mark handled** |
| 6.1 to 6.4 numbers | Rust `a_number_points_to_one_invoice_only`, `default_number_counts_up_and_skips_labels`; API (used number in any case refused) | Covered by CI |
| 6.5 lengths | Rust `labels_are_trimmed_and_checked`, `notes_are_trimmed_and_checked`; API `invoice_inputs_are_bounded_and_unmatched_list_paginates` | Covered by CI |
| 6.6 search, 6.7 name suggestions | API (list and search); Rust `labels_are_read_back_for_the_export_and_suggestions` | Covered by CI |
| 7.1 invoice in dollars | API `a_sats_invoice_keeps_the_days_usd_price_for_the_bookkeeping_files` (priced in euros); Browser "an invoice made in euros shows euros by the sats" | Done on mainnet (EUR invoice & USD payments verified) |
| 7.2 asks before a large amount | Browser "asks before an unusually large amount"; Rust `the_whole_money_supply_is_the_largest_invoice` | Covered by CI |
| 7.3 paused | API `the_invoices_tab_makes_no_invoice_while_payments_are_paused` | Covered by CI |
| 7.4 tab turned off, payment still counts | Rust `an_invoice_still_counts_its_payment_after_the_invoices_tab_is_turned_off`; API (turned off: no new invoices, list still reads) | Covered by CI |
| 8.1 to 8.3 the spreadsheets | API (column order of both files); Rust `cells_are_quoted_and_formulas_are_defused` | Done on mainnet (`v0.3.7-rc2`, `v0.3.8-rc1` & `v0.3.9-rc1` CSV exports verified) |
| 8.4 money matches to the sat | Rust fuzz and simulator (every sat on an invoice or the owner's list) | Done on mainnet (re-check once after remaining 5 checks settle) |
| 9.1 restart | Full stack "restart" (same rows for shop and Invoices-tab invoices) | Done on mainnet |
| 10a full payment within 3 hours late | Rust `a_full_payment_within_the_late_window_completes_an_invoice_from_the_invoices_tab` | **LEFT TO DO (Day 2):** one real Ark payment within 3 h after 24 h deadline |
| 10b after 3 hours | Rust `payment_to_an_expired_invoice_is_recorded_as_unmatched_once`, `a_late_payment_for_an_invoice_from_the_invoices_tab_notifies_once`; Browser "Expired and Paid late" | Covered by CI |
| 10c part paid then expired, bill the rest | Browser "bills the rest of a part payment by filling the form"; Rust `part_payment_after_expiry_is_still_parked` | Covered by CI |
| 10d Lightning wallet and an expired invoice | | **LEFT TO DO (Day 2):** try an expired Lightning invoice in a real wallet |
| 11 fresh Lightning invoice (play money) | Rust `a_fresh_lightning_invoice_is_offered_only_ten_minutes_after_the_old_one_ran_out`; Browser "a run-out Lightning invoice leaves Ark only and offers a fresh one" | Covered by CI (optional on signet; real-money server gives 24 h) |

## The short real-money list (as of 25 December 2026)

### Already done on mainnet
- [x] Make an invoice, check text/picture/24 h expiry, copy and mobile Share (1.1–1.4).
- [x] Pay one by Lightning and one by Ark; verify Home balance, phone alert, and PDF receipt (2.1–2.3).
- [x] Fiat-priced invoice/payment (7.1).
- [x] Download CSVs and reconcile to the sat (8.1–8.4) and survive server restarts (9.1).
- [x] 30-day real-money soak (40 days, 0 lost funds) and 1,000,000-sat milestone (`1,107,677` sats across 143 payments).

### Left to do for v0.4.0 (5 short checks, ~10,000 sats total)
- [ ] **1.5 — Two wallets scan the QR codes:** scan one invoice's Lightning QR with one real wallet and its Ark QR with a second real wallet (write down which two wallets).
- [ ] **3.1 + 3.2 — Part payment, then the rest:** make a 2,000-sat invoice, pay 1,000 by Ark (`Part paid`), then pay the other 1,000 by Ark within 15 minutes (`Paid`).
- [ ] **4.1–4.3 — Cancelled, then paid:** make a 2,000-sat invoice, press **Copy text**, cancel it (`Cancelled`), pay the copied Ark address 2,000 anyway (`Paid after cancelling` under Alerts, not counted), then press **Mark handled**.
- [ ] **5.1 — Paid twice:** make a 2,000-sat invoice, press **Copy text**, pay 2,000 by Ark (`Paid`), pay the same Ark address 2,000 a second time (`Paid again` under Alerts, not double-counted), then press **Mark handled**.
- [ ] **10a + 10d — Day 2 (after 24 h expiry):** on Day 1 make `Drill L1` and `Drill L3` (2,000 sats each) and **Copy text** on both. On Day 2, pay `Drill L1` the full 2,000 by Ark between 5 minutes and 2 hours after its 24 h deadline (`Expired` → `Paid`), and try pasting/paying `Drill L3`'s expired Lightning invoice in a real Lightning wallet (note how the wallet rejects it).

*(Quick final check after those settle: download the Invoices CSV once more to confirm `paid_sats` and `late_sats` match the drill.)*

Rows 1.6, 3.3, 3.4, 6.1–6.7, 7.2–7.4, 10b, 10c and 11 are proved by CI on every change and need not
be repeated by hand unless a release touches their code.
