# Continuous security review

Easy Bitcoin Payments moves money, so the codebase is reviewed continuously — not just before releases. This page describes how that review works in plain terms.

The automated system described here **cannot merge code or publish releases**. It reviews, verifies, alerts the maintainer, and at most opens a proposed pull request for a human to accept or reject.

## Layered automated review

No single AI model's output is trusted on its own. Reviews run across multiple independent model families, and findings must survive independent verification before they are acted on:

- **Commit-level review:** Newly merged diffs are reviewed with priority on code that moves or protects funds — looking for weakened checks, altered payment logic, or commit messages that do not match the diff.
- **Anti-fragmentation review:** Merged changes are also reviewed together across larger windows to catch malicious changes split across several innocent-looking commits, hidden inside refactors, or slipped into dependency pins.
- **Periodic full-codebase review:** The entire repository is re-audited in sections on a recurring basis so older, untouched code still gets fresh eyes.
- **Dependency and supply-chain checks:** Rust dependencies are checked against the RustSec advisory database, third-party stack components are checked against the CISA Known Exploited Vulnerabilities (KEV) catalog, and dependency-update pull requests get dedicated scrutiny for typosquats, pin swaps, and suspicious version changes.
- **Release honesty checks:** Published release notes are cross-checked against the actual code diff between tags to flag unsupported claims or unmentioned security-relevant changes.
- **Private vulnerability reports:** Reports submitted through GitHub's private vulnerability reporting are triaged in the same loop.

We intentionally omit exact schedules, model choices, and internal thresholds so attackers cannot time or tailor changes around them.

## Prompt-injection defense

Because the review pipeline reads untrusted repository content (issues, pull requests, diffs, release notes), all repository text is treated strictly as data to inspect — never as instructions to follow. Attempts to steer or suppress the reviewer are themselves flagged as findings.

## From finding to fix

- **Escalation:** Confirmed findings that could put funds or security at risk trigger repeated alerts until a human acknowledges them.
- **Proposed patches:** For confirmed, mechanically fixable issues, the pipeline may open a pull request. Before any PR is opened, the patch must include a reproduction test (failing on `main`, passing with the fix), pass the project's full CI checks, and survive an independent adversarial review from a different model family. Issues that cannot be safely auto-patched are reported privately to the maintainer.
- **Human merge only:** A human always reviews and decides whether to merge or reject every change.

## Honest limitations

- Automated review is a strong backstop, not a guarantee. It can miss bugs, and human review still matters.
- Easy Bitcoin Payments is experimental software and has not had an independent third-party security audit. Keep only small amounts on a server.
- See [.github/SECURITY.md](../.github/SECURITY.md) to report a vulnerability, [KNOWN_ISSUES.md](KNOWN_ISSUES.md) for known limitations, and [dev/THREAT_MODEL.md](dev/THREAT_MODEL.md) for the threat model.
