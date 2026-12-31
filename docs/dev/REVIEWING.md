# Notes for reviewers and automated scanners

What the code already guards, so a review spends its time on what is left. Every statement
below names where it lives; if the code and this page ever disagree, the code wins, and please
tell us (that is a finding too). Report anything serious privately: see
[.github/SECURITY.md](../../.github/SECURITY.md). For who we think might attack, what stops them and where we
would look first, read [THREAT_MODEL.md](THREAT_MODEL.md).

## Who can do what

| Who | How they prove it | What they can do |
|---|---|---|
| Whoever runs the server | Root on the machine: the `.env` file, Docker, the database | Everything. Server configuration (`EBP_*` settings) is trusted input, not attacker input. |
| The owner, signed in | Admin session cookie plus the CSRF header on every change (`require_session`, `src/routes/admin_session.rs`) | Use the admin page, including "Move my money now" (`/admin/sweep`, which can only send to the already-saved payout address). |
| The owner, for risky actions | The above, plus the admin password and the authenticator code or passkey when two-step sign-in is on (`check_second_step`); in opt-in Passkey-only mode, a one-tap passkey approval with WebAuthn UV (password + app code remain the fallback) | Change the payout address, start an emergency withdrawal, turn risky settings on. |
| The shop (WooCommerce plugin) | The store API key | Create, read and cancel shop invoices (`source = 'shop'`) for its orders. It cannot read standalone invoices or Pay Pages, sign in, change the payout address or move money: those routes take only the admin session. |
| Anyone | Nothing | Checkout pages (`/i/{id}`), buyer receipt links (`/r/{token}`), public Pay Pages (`/pay`, `/pay/{slug}`), `/brand/logo`, `/.well-known/ebp-check/{token}`, static assets (including `/assets/embed.js`), `/api/v1/health`, and the setup wizard before setup is complete (all rate-limited where applicable). |

The static `EBP_ADMIN_TOKEN` (`src/config.rs`, `src/routes/admin.rs`) is a **legacy read-only stopgap** for selected operator views (status, doctor, exports, help, settlements). Do not expand it into a general agent credential; scoped agent tokens, pairing, approval queue, audit and the capability matrix are planned in `ROADMAP.md` (v0.5).

## Where money can leave the server

Only two ways:

1. **Automatic transfers to the payout address** (`src/wallet/settlement.rs`). The address is
   checked again at the moment of sending: checksum, form and network (`payout::check`), and an
   Ark address on a different Ark server than the wallet's is refused
   (`payout::ark_address_on_server`). A refused address sends nothing and shows on the
   dashboard. So an address that reached the database some other way (the setup wizard's "I
   understand" path, a pending change saved before the server's network changed) still cannot receive money unless it
   passes these checks.
2. **The emergency withdrawal** (`src/routes/exit.rs`): admin session, the tick box, password
   and second step, a fresh fee estimate and fee money already on the server. Its Settings
   switch (`emergency_exit::opted_in`) is by design only a setup choice: it shows the
   withdrawal on the admin page and keeps 5,000 sats of fee money from being sent out. It is
   not a lock, and the start route does not check it; the checks above are the protection. The destination
   is saved before the wallet is asked, and later claims and left-over sends always use the
   saved one (`settled_destination`), so a later request cannot redirect it. No automatic
   transfer runs while it starts (`settlement::lock_cycle`).

## Changing the payout address

- The waiting period comes from server configuration, `EBP_PAYOUT_CHANGE_DELAY_SECS` (default
  24 hours; negative values refused at start-up, `src/config.rs`). It is never taken from a
  request: the Settings route passes `state.config.payout_delay_secs()`
  (`src/routes/payout.rs`). On a real-money (`live`) server that is never under 24 hours
  (`payout::effective_delay`): a shorter setting is ignored, logged at start-up and shown on Home.
  On a test (signet) server `0` still means at once, because the signet drill and the automated
  tests switch addresses mid-run; whoever can set it already controls the server.
- A change needs the admin password and second step (or a one-tap passkey approval in opt-in
  Passkey-only mode, with password + app code as the fallback), queues a phone notice, and can
  be cancelled during the wait.
- Only the setup wizard sets a first address at once, behind the setup code.

## Incoming payments

- Payment notices (webhooks) are only a nudge. The plugin checks the signature
  (`EBP_Core::verify_signature`), then asks the server for the invoice and acts on the server's
  answer (`handle_webhook` and `apply_invoice` in `class-ebp-gateway.php`). Nothing in the
  notice body decides whether an order is paid, so replaying one changes nothing.
- The plugin also asks the server about on-hold orders every hour for 7 days, so a lost notice
  is caught up.

## Build facts that change findings

- Release builds do not trap integer overflow (Cargo's default; `[profile.release]` in
  `Cargo.toml` does not turn it on); debug builds and fuzzing do. Money arithmetic should still
  be checked, but "panics in debug" is not "crashes the release".
- Code that is only used by tests or fuzz targets (for example the Rust
  `webhook::verify_signature`; the plugin checks signatures in PHP) is not reachable from the
  network.

## Agent-safe design review

For any new or substantially changed workflow, also check:

- Can a merchant or buyer AI agent use it through a documented machine-readable API/contract with least privilege, or is the UI-only part an explicit human-only safety checkpoint?
- Can an agent escalate, self-approve, or bypass a human approval? Are risky actions server-gated with owner approval and single-use confirmation?
- Are credentials scoped, revocable, audited and rate-limited, and kept out of logs, prompts and tool output? `EBP_ADMIN_TOKEN` must stay a legacy read-only stopgap, not grow new privileges.
- Is customer/order content treated as untrusted input (prompt-injection boundary), and are fields exposed to an agent limited to the minimum needed?
- Does the beginner human path stay the default and work unchanged?

## A useful report

- Names the file and line, and the path from something an outsider controls (a request, a
  payment, a notice, a file) to the problem.
- Says which of the checks above it gets past, or why they do not apply.
- Says what happens to money: lost, sent elsewhere, wrongly counted, stuck, or none.

Decided trade-offs and known limits are in [KNOWN_ISSUES.md](../KNOWN_ISSUES.md); please do
not re-report those unless something has changed.
