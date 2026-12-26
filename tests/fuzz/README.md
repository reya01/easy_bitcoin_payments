# Fuzz tests

Both kinds run in CI:

- **Seeded tests** (`fuzz_*` in `src/`, using the helpers in `src/fuzz.rs`) run with every
  `cargo test` for a quick number of cases and with `EBP_FUZZ_CASES=200000` in the weekly `fuzz`
  workflow. They always use the same seeds, so a failure names the case number and reproduces
  locally.
- **libFuzzer targets** (this folder) are coverage-guided: each target feeds millions of random
  and malformed inputs to code that reads data from outside, and stops at the first crash or
  broken rule. Every file in `fuzz_targets/` is discovered and run for 10 minutes by the weekly
  `fuzz` workflow (and on demand through Actions, fuzz, Run workflow).

| Target | What it reads | Rule checked |
| --- | --- | --- |
| `lightning_invoice` | Lightning invoices from the Ark server | never crashes; an expiry is never before 1970 |
| `payout_address` | addresses the owner pastes | never crashes; an accepted address is accepted again, unchanged |
| `webhook_signature` | payment-notice signatures | good ones verify; a changed body, secret or signature never does |
| `wallet_history` | the wallet's history entries (JSON) | never crashes; every payment has a positive amount and an address |
| `fiat_amount` | money amount and price | an answer is always 1 sat to the whole money supply |
| `logo_sanitize` | uploaded PNG/JPEG/WebP logos | never crashes; accepted output stays inside the size cap and is idempotent |
| `host_helper` | host-helper JSON requests | never crashes; no control or shell characters; `apply` requires a sha256 digest |
| `qr_encode` | text for a QR code | never crashes; valid matrix dimensions and finder patterns; no script markup |
| `pay_links_url` | Pay Links return URLs, slugs and amounts | never crashes; only http(s), no control characters or credentials in the authority |
| `payout_pool_csv` | uploaded CSV on-chain payout address lists | never crashes; every accepted entry is a unique valid on-chain address for the right network |
| `backup_container` | `.ebpbackup` container framing and entry names | never crashes; safe relative names only inside `MAX_ENTRIES`; `open` and `inspect` agree |
| `passkey_webauthn` | WebAuthn CBOR, base64url, RP URLs and assertions | never crashes; CBOR never reads past end; no bare IP or non-localhost HTTP RPs; random assertions fail |
| `webhook_url_ssrf` | shop and custom webhook URLs and endpoint inputs | never crashes; custom public webhooks require `https://` and stay strictly inside the base SSRF guard |
| `pow_challenge` | public Pay Page proof-of-work challenges | never crashes; untrusted unsigned tokens never verify |
| `own_domain` | custom domain and Caddy host validators | never crashes; accepted hostnames are clean lowercase ASCII and idempotent |
| `accounting_csv` | accounting decimals, dates, CSV cells and receipt HTML | never crashes; valid calendar ranges; spreadsheet formulas defused; no raw `<script` |
| `price_feeds` | all five Bitcoin price source JSON parsers and source lists | never crashes; only finite positive rates for known currencies; at least `MIN_SOURCES` unique sources |

The WooCommerce plugin is PHP and is not covered here; its checks are tested end to end in CI.

**In CI:** the `fuzz` workflow runs every libFuzzer target for `libfuzzer_seconds` (default 600)
every week and on demand. Each target is its own job; crash inputs and the corpus are uploaded as
the `libfuzzer-<target>` artifact. A crash also prints the input (`Base64:` in the log).

**On your own computer** (needs rustup): `cargo install cargo-fuzz`, then from this folder
`cargo fuzz run --fuzz-dir . payout_address -- -max_total_time=60`. To replay a failing input from CI, save it
(`echo '<base64>' | base64 -d > crash`) and run `cargo fuzz run --fuzz-dir . <target> crash`.
