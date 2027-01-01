# White Noise order chat — early MVP plan and spike results

Status: proposed early experimental slice for the next release; docs only, not implemented.
This is a deliberately narrow slice of the larger [v1.3 White Noise chat item](../ROADMAP.md) and
the gradual Nostr item. It uses MDK's `wn` CLI / `wnd` daemon; it does **not** depend on the old
`wn-agent` connector (that moved to the Marmot Agents project).

## Goal

Let a buyer who pays a **One-page store / Rich Pay Page** order with a White Noise `npub1…`
contact get one automated payment-received message in an end-to-end encrypted 3-member White Noise
group: **buyer + EBP store identity + owner's personal npub**. The owner can then send manual
plain-text follow-ups from either the payment server's **Orders to fulfill** card (as the store
identity) or from their personal npub in the White Noise app.

It is a best-effort communication convenience, not a payment path or a guaranteed delivery channel.
The order is paid and fulfillable whether chat succeeds or not.

## Scope (MVP)

### In scope

- Opt-in, off by default; no sidecar or relay activity when off.
- **Owner setup card** (Connect, beside the future Nostr/White Noise card):
  - toggle;
  - paste owner **npub** only (reject nsec/private keys);
  - relay list with 2–3 defaults and Advanced editing;
  - KeyPackage preflight status for the owner npub ("found" / "open White Noise once and check again").
  - EBP creates and owns a dedicated **store White Noise identity** inside the sidecar; never the
    owner's personal nsec.
- **Buyer**: reuse the existing encrypted buyer contact `npub1…` on the One-page store checkout.
  Chat starts only for paid/overpaid One-page store orders (including multi-item `/pay/cart` orders)
  where the buyer contact is an npub. Simple pay pages, manual invoices and WooCommerce are out of
  scope for this slice.
- **After paid/overpaid**:
  - enqueue one idempotent chat job per order;
  - fetch KeyPackages for buyer and owner;
  - create one 3-member group with a unique order marker in the name/description;
  - verify both members are in the group before sending anything;
  - send one fixed server-generated plain-text message (for example: `Payment received for
    [store]: [item summary] — [total] sats. Reply here if you have questions.`);
  - record group id and status;
  - never block order payment/fulfillment on chat.
- **Manual messages**:
  - in **Orders to fulfill**, show chat status and a plain-text **Send message** box (sent through
    the sidecar as the store identity);
  - owner replies from their personal npub in the White Noise app (they are a group member);
  - no NIP-46/remote-signing requirement in this slice.
- **Order UI**: show chat state (`pending`, `waiting for buyer key`, `waiting for owner key`,
  `active`, `failed`), a safe error reason (no npubs/decrypted text in logs), and a retry action.

### Out of scope for this slice

- No inbound chat timeline mirror or local encrypted transcript in EBP.
- No group chat display in `/admin`; owner reads/replies in the White Noise app.
- No custom owner templates or automatic packed/shipped/tracking buttons yet.
- No attachments/media, reactions, edits/deletes, group membership controls, or AI/agent replies.
- No chat for Simple pay pages, manual invoices or WooCommerce orders.
- No chat/MLS-state backup in this first slice. On restore, old groups may stop working; new orders
  start fresh threads. The future automated-backup work can add chat/MLS state separately once a
  consistent snapshot/restore path is verified.
- No promise that an arbitrary npub can receive chat: both buyer and owner must have published a
  current White Noise KeyPackage.

## Spike: what was tested and what happened

Run on 1 January 2027 against MDK master:

- Repository: `https://github.com/marmot-protocol/mdk`
- Commit: `6d828cc543de34d9dedb2c2ac5d6a1aef0a3b053` (`wn 0.26.0-dev`)
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`)
- Local relay: `docker.io/dockurr/strfry:1.0.4@sha256:df140472554e5a0b5bbe08ec417805d283098621833e44827d8018c98b74243d`
  on `ws://127.0.0.1:27777`
- Three separate `WN_HOME` directories (store, buyer, owner), each with its own `wnd` daemon,
  `WN_SECRET_STORE=file`, `WN_ALLOW_LOOPBACK_RELAYS=1`
- Test identities are throwaway local identities; their npubs/nsecs are omitted here.

### Build and runtime results

- Debug build: `cargo build -p wn-cli --locked --bins` succeeded in 3m12s. `wnd`
  **stack-overflowed** on group creation in a Tokio worker (`fatal runtime error: stack overflow`).
- Release build: `cargo build --release -p wn-cli --locked --bins` succeeded in 4m40s; group
  creation and messaging worked. **Ship/test the sidecar as a release build.**
- Release binary sizes: `wn` ≈ 82 MB, `wnd` ≈ 84 MB.
- Idle `wnd` RSS per daemon measured ≈ 89–95 MB; one account's `WN_HOME` was ≈ 7.5–9.4 MB after
  this small test. This is why the sidecar must stay optional/off by default on 1 GB VPSs.

### 3-member group and message flow

Using three separate homes and accounts (store, buyer, owner):

1. Each `create-identity` succeeded and published a KeyPackage (5,551 bytes reported). Relay lists
   were published and complete on the loopback relay.
2. Store ran:
   ```sh
   wn --account "$STORE_NPUB" groups create "Order 1001" "$BUYER_NPUB" "$OWNER_NPUB" \
     --description "Test order chat"
   ```
   - exit 0; group created;
   - `member_outcomes` showed **both** buyer and owner as `status: "selected"`,
     `selected_device_count: 1`;
   - `members` listed all three accounts (store admin, buyer, owner);
   - admin policy listed the store as admin.
3. Store sent the fixed message with `messages send --group <group> <text>`:
   - exit 0, `published: 1`, one message id;
   - `chats list` and `messages list` on the store, buyer and owner homes all contained the
     message; buyer and owner received it without a manual `groups accept` step in the CLI homes.
4. Owner (personal npub) sent a reply from the owner home with `messages send`:
   - exit 0, `published: 1`, one message id;
   - store and buyer timelines both received the owner reply; owner timeline recorded it as sent;
   - result carried `maintenance_disposition: post_join_rotation_pending_retryable` (non-blocking).
5. Restart test: stopped the store `wnd` daemon, restarted it against the same home/relay, and sent
   another store message:
   - group persisted after restart;
   - buyer timeline contained all three messages (initial automated, owner reply, post-restart
     store message).

### Missing-KeyPackage result (critical)

With a valid buyer npub and a valid-format npub that had no KeyPackage published on the relay:

- `groups create` exited **0** and returned a **non-null group id**.
- `member_outcomes` showed the buyer as `selected`, the missing account as
  `status: "missing_key_package"`, `selected_device_count: 0`.
- The group's `members` contained only the store and buyer — the missing member was omitted.
- **Therefore the MVP must not trust group creation success alone.** Preflight both buyer and owner
  KeyPackages and verify both are `selected` in `member_outcomes` (and that the group has three
  accounts) before sending any message. A partial group must not silently send to only the store and
  buyer or only the store and owner.
- `wn keys fetch <npub> --bootstrap-relays <relay>` succeeded for the buyer and returned the cached
  KeyPackage event.
- `wn keys check <npub>` in this build returned `daemon_state_unknown` / connection reset for both
  tested npubs; do not rely on `keys check` until re-tested/upstream-checked. Prefer `keys fetch`
  plus `member_outcomes` verification.

### Not tested in this spike

- Real White Noise Android/iOS apps and their invite/accept UX (all three parties were CLI homes).
- Public relays, relay downtime/retry behavior, or relay pruning.
- Multiple devices/device linking, membership changes, group maintenance over time.
- Backup/restore of `WN_HOME`, MLS state, or chat transcript.
- Sidecar integration inside EBP, browser UI, or combined memory use on a real 1 GB VPS.
- Attachments/media, reactions, edits/deletes, or AI/agent participants.

## Proposed implementation plan

### 1. Sidecar packaging and bridge (largest piece)

- Add an optional `ebp-chat` sidecar built from a pinned MDK release/commit (not rolling `master`)
  and a reproducible release build in CI. Pin/record the exact commit and license/audit status.
- Run `wnd` plus `wn` in release mode with its own `WN_HOME` volume and file secret store (owner-only
  permissions). Never expose its socket to the host/public; never give it the EBP host Docker socket.
- Expose a tiny local bridge (Unix socket or loopback-only internal endpoint) with a narrow JSON
  surface, not raw command execution:
  - `preflight(npub)` → KeyPackage fetch/status;
  - `create_group(order_marker, buyer_npub, owner_npub)` → group id + member outcomes;
  - `send_message(group_id, text, client_token)` → message id/status;
  - `list_groups`/status for ambiguous-create recovery.
- Default stack must stay `ebp + caddy` only. For the first release, make chat an explicit optional
  Compose profile/opt-in (advanced), or add a host-helper path only if browser-only enable is
  required. Measure sidecar memory on a 1 GB VPS before promoting it to a normal setting.
- Use `--client-token` on message sends where available for at-most-once sends. Group creation has
  no obvious idempotency key in the spike: use a unique deterministic order marker in the group
  name/description, and on an ambiguous create look for an existing matching group before retrying
  so a crash cannot create duplicate groups.
- Preflight both KeyPackages (`keys fetch`); create group; verify `member_outcomes` for both buyer
  and owner; verify three group members; only then send the fixed message. If either is missing,
  record a waiting/failed status and retry with a bounded backoff or owner retry.

### 2. EBP data and settings

Additive migration and settings only:

- `order_chats` (one row per order/invoice; unique order key): group id, status, attempt count,
  safe public error code, timestamps. Keep buyer npub in existing `invoice_contacts`; do not
  duplicate it in logs or new plaintext columns.
- `chat_outbox` for pending manual messages (and auto message if not sent synchronously): encrypted
  text at rest with `SecretBox`, client token, status/attempts. Do not log message text.
- Settings: `white_noise_enabled`, owner npub, relay list, store identity npub/status display.
  Reuse existing npub validation (and reject `nsec…` explicitly).

### 3. Paid-order trigger

- Hook the existing paid/overpaid One-page store/`pay_link.paid` path; create exactly one chat job
  per order.
- Only when chat is enabled, order is paid/overpaid, buyer contact is an npub, and owner npub is
  configured/ready.
- Never block order state updates or fulfillment on chat. Safe statuses on the order card:
  `waiting for buyer KeyPackage`, `waiting for owner KeyPackage`, `creating`, `active`, `failed`;
  owner can retry.
- Fixed server-generated message, plain text, length-capped, no customer note/contact/address; no
  owner-editable template in this slice.

### 4. Manual send UI

- In **Orders to fulfill** order card: chat status + plain-text textarea (bounded length) +
  **Send message** for active groups; sends via sidecar as the store identity.
- Owner personal replies happen in the White Noise app as the third group member; EBP does not hold
  or need owner nsec. No inbound mirror/read UI in this slice.
- Rate-limit manual sends and audit actions without logging text/npubs.

### 5. Security, privacy and failure boundaries

- Never request/store owner nsec, recovery words, wallet keys or seed material; reject pasted
  `nsec…` with a clear warning.
- Keep buyer npub encrypted (existing `invoice_contacts`); avoid logging npubs, group members,
  message text, or full sidecar command lines.
- Only paid orders can create groups; no attachments; bounded retries; owner can disable chat.
- Treat sidecar home (store identity secret + MLS state) as sensitive; MVP does not include it in
  encrypted backups yet, so document fresh-thread fallback on restore.
- Update `AGENTS.md`, `docs/dev/THREAT_MODEL.md`, `docs/KNOWN_ISSUES.md` for the opt-in relay
  connections, sidecar memory, and backup limitation before shipping code.
- Check `wnd` logs for secrets and set bounded log rotation; sidecar has no public listener.

## Acceptance gate before release

1. Real White Noise clients (not only CLI homes) for store/buyer/owner on test relays: paid One-page
   store order with buyer npub → 3-member group → fixed message visible to buyer and both owner
   identities; owner personal reply visible to buyer and store; server manual reply visible to
   buyer and owner.
2. Missing buyer KeyPackage and missing owner KeyPackage: no partial-group message sent; order
   still completes; clear waiting/failed status; retry succeeds after the key is published.
3. Duplicate/retried paid webhook and sidecar crash/restart during create/send: no duplicate groups
   or duplicate automated messages; existing group still works after restart.
4. Relay/sidecar offline: payment/fulfillment unaffected; bounded retry/status; no secrets in logs.
5. Chat off/default: no sidecar, no relay connections, default stack unchanged. Chat on: measure
   memory/CPU on a 1 GB VPS with EBP + Caddy + sidecar.
6. Restore without chat backup documented: old groups may stop working; new orders start fresh
   threads; wallet/money restore unaffected.
7. No buyer/owner secrets, message text or npubs leak into logs, Doctor report, CSV, webhooks or
   backups; manual text encrypted at rest pending delivery.

## Open decisions before coding

- Exact pinned MDK release/tag (the spike used `master` commit `6d828cc...`; prefer a tagged release
  for shipping) and reproducible sidecar image/build reproducible in CI.
- Sidecar control protocol implementation: reuse/adapt an existing MDK/Marmot connector vs a small
  EBP-owned bridge; keep command surface narrow and audited.
- Whether the first release enables chat via an optional Compose profile (lowest risk) or needs a
  browser toggle/host-helper path immediately.
- Re-test `wn keys check`; use `keys fetch` until confirmed.
- Confirm real White Noise app invite/accept behavior and whether messages before acceptance are
  visible/retained by the app.
- Confirm exact backup scope: MVP clearly excludes chat/MLS state and documents fresh-thread
  fallback; add chat/MLS state to the future encrypted backup protocol separately.
