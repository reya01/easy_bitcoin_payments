# Prompt for the EBP coding AI — Help tab now, optional local AI helper later (roadmap v3)

> **DRAFT FOR REVIEW — not approved, not scheduled.** Roadmap placement is still
> being determined (see "Status / roadmap placement" below). Part 1 is the only
> part authorised to build; Part 2 is a design specification that must wait for
> the owner's explicit go-ahead.

You are working on **Easy Bitcoin Payments (EBP)** (`reya01/easy_bitcoin_payments`).
Read `AGENTS.md`, `CONTRIBUTING.md`, `docs/ROADMAP.md`, `docs/dev/HANDOFF.md`,
`docs/dev/TECHNICAL.md`, `docs/dev/REVIEWING.md`, `docs/dev/THREAT_MODEL.md` and
`docs/KNOWN_ISSUES.md` first; they win if anything here disagrees with them.
Unless told otherwise, set up a branch and PR as `AGENTS.md` describes.

## Background and audience

EBP is a self-hosted Bitcoin checkout for WooCommerce shops, for **beginners who
do not accept Bitcoin today because it is too hard**. They run it from a phone,
cannot use a command line, and cannot fix a broken server. A typical user bought
the **$12/mo DigitalOcean Droplet (2 GiB RAM, 1 vCPU, 50 GiB disk)** because
`docs/START_HERE.md` told them to, and runs barkd + Caddy (~0.6–0.8 GiB resident)
alongside the EBP server.

We want their EBP instance to help them run it, troubleshoot it, and answer
basic questions — in plain language, with nothing happening by itself. A later
option is a small local AI helper on their own droplet. This document tells you
what to build now, what **not** to build yet, and the exact rules the later
option must obey so earlier mistakes are not repeated.

**Status / roadmap placement:** where this work fits in `docs/ROADMAP.md` is
**still being determined** and is not scheduled by this prompt. Do not edit
`docs/ROADMAP.md` to insert it unless the owner explicitly asks.

## What is authorised now vs. later

- **Build now — Part 1 (no AI):** the Help tab / answer book and deterministic
  plain-English explanations of existing warnings. This is valuable on its own,
  uses zero RAM, and is the baseline any AI helper would have to beat. It ships
  whenever the owner decides to take it.
- **Do not build yet — Part 2 (the local AI helper):** no model files, no
  llama.cpp, no chat UI, no image changes, no new dependencies. Part 2 only
  starts after the owner explicitly approves it ("decide to do this") and the
  entry gates below are met. Treat the Part 2 section below as a **binding
  design specification** for when that happens — not as a work order today.

Ask the owner before: any new dependency, any new outside connection, a breaking
change, a change to money rules or limits, anything changing what users see in a
way they did not ask for. Otherwise take the most reasonable reading, say which
one you took, and carry on.

## Hard rules for everything (from `AGENTS.md` plus this plan)

1. **barkd always wins.** Nothing in this work may delay or block checkout,
   the payment watcher, payouts or updates. No AI/help work may run in a path
   that money moves through.
2. **It must just work — no extra steps for beginners.** No command line, no
   helper script, no separate download, no torrents, no config-file editing.
   Every part of this must be reachable by a beginner from the web admin on a
   phone.
3. **No surprising outside connections.** Nothing new phones home. The price
   lookups and the GitHub update check remain the only accepted outside calls.
   No telemetry.
4. **No shell for the model or the user.** The helper never touches the shell
   and never shows commands to copy-paste. Fixes are **pre-built, audited
   actions in EBP's own code**, surfaced as buttons in the web admin; the user
   approves each with a click. The model (when it exists) only diagnoses and
   picks among vetted actions; it cannot emit or modify commands.
5. **Grounded with a hard "I don't know".** Answers come only from EBP's own
   bundled answer book/docs and the user's existing **doctor report**
   (`ebp-doctor-report-*.txt` — already scrubbed of passwords, keys, recovery
   words, addresses and host names) plus safe instance status. No raw logs, no
   open-ended generation about bitcoin economics, no advice beyond running EBP.
6. **Everything stays on the droplet.** No persisted transcripts unless the
   owner later asks for a local "Clear history" option.
7. **Beginner honesty.** A wrong confident answer on a bitcoin server is worse
   than no answer. Say plainly the assistant can be wrong. Never ask a user for
   recovery words, passwords, API keys or signing secrets.
8. **Follow EBP's wording and design rules** (`AGENTS.md`): plain words, say
   which place a step happens in ("your payment server" vs "your WooCommerce
   site"), show amounts in sats, one curated easy path, test-mode banner
   wording, docs condensed and DigitalOcean-first, do not edit the README
   unless asked, no mockups.

## Part 1 — Build this now (no AI, zero RAM)

### 1A. "Help" tab and answer book
- Add a **Help** tab/screen in the web admin, reachable on a phone, built into
  EBP and versioned with releases.
- The answer book is static curated content derived from EBP's own user docs
  (`docs/IF_SOMETHING_LOOKS_WRONG.md`, doctor-report warnings,
  `docs/KNOWN_ISSUES.md`, the beginner guides): the questions beginners actually
  ask — an update says X, what do I do?; my domain isn't working; is my backup
  current?; the checkout shows a red banner; ports; restore.
- Searchable, plain language, no jargon, exact next step for each answer.
- No new outside connection, no JavaScript money decisions (design-only rule),
  no fake data in test mode.
- Add browser state tests (`tests/e2e/`) for the Help tab.

### 1B. Deterministic plain-English explanations of warnings
- For every warning class EBP can already emit on Home / alerts / the doctor
  report, write a plain-English cause in the answer book and, where a safe
  action exists, map it to a **pre-built, audited EBP action** shown as a
  confirm-first button. "Your backup hasn't run since Tuesday — here's the
  likely cause" must be a deterministic rule over the existing doctor report,
  **not** an AI feature.
- Use existing scrubbed doctor-report data; do not invent a new raw-log or
  secret-reading pipeline.
- Every new remediation button follows the existing admin auth rules (session,
  CSRF, and password + second step where required); no command execution by a
  model.

### Part 1 gates (definition of done)
- A beginner finds the right answer unaided for a fixed sheet of ~20–25 real
  beginner questions; e2e tests cover the Help tab.
- Every warning class EBP can emit has a written cause and (where applicable) a
  mapped pre-built Fix button; no new network call appears.
- `CHANGELOG.md` updated under Unreleased; user docs and `TECHNICAL.md` updated
  with any behaviour change; CI green.

## Part 2 — The on-droplet assistant ("Ask EBP") — DO NOT BUILD YET

Build this only after the owner explicitly approves it and Part 1 is done.
If approved, follow every rule here; they correct an earlier draft that had
wrong model sizes, assumed third-party binaries, added outside connections and
counted only decode speed.

### Two droplet options (beginner only — no power-user tiers)
There is no larger "power-user" tier, no agentic assistant, and no laptop or
remote-model path. Only: go to the digital ocean and choose.

| Droplet | Model | File size (`Q2_0`) | Runs |
| --- | --- | --- | --- |
| $12 — 2 GiB / 1 vCPU (default) | Bonsai 2 2B (Qwen3.5-2B base) | 0.55 GB | On demand only |
| $24 — 4 GiB / 2 vCPU (optional) | Bonsai 2 4B (Qwen3.5-4B base) | 1.21 GB | Resident, niced |

- Both models are Apache-2.0, text-only (**no vision projector**), and use the
  **`Q2_0` packing** running on stock llama.cpp **`b11556` or newer**. Do not
  use `PQ2_0` or `PTQ1_0` files or PrismML-only binaries. Pinning the runtime
  is load-bearing: older llama.cpp builds load `Q2_0` and output gibberish with
  no warning.

### How users meet it
- **Existing user upgrading their current droplet:** they take the normal
  one-tap EBP update. The release already contains the smaller model and
  runtime. The option is surfaced in the web admin (Help tab / a card like the
  Invoices tab). Choosing it is a tap — no CLI, no download, no setup wizard,
  no resize.
- **New user in `docs/START_HERE.md`:** the size step offers the two
  DigitalOcean choices above, depending on how much AI help they want. The $12
  option stays the default recommendation; both are one pick on the same
  droplet-creation screen and neither is required to run EBP.

### Runtime and serving
- Build stock llama.cpp in EBP's own reproducible pipeline from a pinned source
  commit (same discipline as the container image and barkd). No prebuilt
  third-party binaries.
- `llama-server` binds `127.0.0.1` only, never exposed through Caddy. The Rust
  server proxies the admin-only chat route; CSP and the browser surface do not
  change.
- Thinking mode disabled; output capped; short plain answers.
- Context is the answer book plus the existing doctor report and safe status
  facts. Instance state/logs remain untrusted text (injection shield) before
  entering any prompt; doctor-report exclusions stay excluded.
- $12 droplet: ctx 8K, threads 1, `nice -n 10`, high `oom_score_adj` so the
  kernel kills the helper first under memory pressure and never barkd;
  on-demand load; unload after ~5 min idle; weights mmapped.
- Speed is measured **including prompt prefill**, not decode only.
- One release image carries both model files; the server picks by available
  memory (2B on 2 GiB, 4B on 4 GiB). State the image-size cost in release
  notes.

### Delivery and verification (no new outside connections)
- Model files are baked into the release image, built by CI, byte-identical
  rebuildable, signed and digest-pinned like current releases.
- Their **SHA-256 hashes are pinned in the EBP GitHub repo** (checked-in
  manifest and release notes) — the same source the server already uses for the
  update check — and compiled into the build, so the server verifies the
  bundled model locally at first use and on every load. No Hugging Face call,
  no runtime download, no torrents, no helper script.
- On mismatch/corruption the helper hard-blocks with a plain message ("the
  assistant's model file couldn't be verified, so it won't run") and points to
  the normal update/reinstall path. No override.

### Part 2 gates (before shipping)
- **Before starting:** an evidence sheet of real beginner questions that Part 1
  could not answer.
- **Speed:** p95 short answer under 60 seconds on a real $12 (2 GiB/1 vCPU)
  droplet including prefill; faster on $24.
- **Payments unaffected:** a paid checkout completes during inference with no
  measurable checkout-latency or watcher regression.
- **Memory:** under artificial RAM pressure the helper dies first and barkd
  survives.
- **Quality:** blind-graded answer sheet beats the Part 1 deterministic
  baseline; if it does not clearly win, do not ship it.
- **Supply chain:** reproducible image rebuild passes; tampered/missing model
  test hard-blocks; network audit shows no new outside host.
- **Stability:** 30-day soak on the owner's server, no new user-facing bugs.

### Not promised (do not build these)
Agentic assistant, larger-model or laptop/remote-model path, paid tiers beyond
the optional $24 droplet size, bitcoin/financial advice, guaranteed correct
answers, shell commands, telemetry, cloud fallback.

## Open decisions for the owner (ask; do not assume)

1. Where this fits in `docs/ROADMAP.md` (still being determined; not scheduled).
2. Whether the helper is always available in the Help tab or surfaced as a
   one-tap option in the web admin.
3. Whether carrying both models in the image (~1.76 GB extra) is acceptable, or
   whether to offer only the 2B helper on both droplet sizes.
4. Final UI name and wording.

## How to report back
Lead with what happened and what needs the owner's action. Say plainly anything
you could not verify. Keep it short, plain words, numbered steps where the owner
must act, and say which place each step happens in. Credit Spiral, BTCPay
Server, Second (Bark) and Rearden Code where due. Never create, move or delete
tags; the owner cuts releases.
