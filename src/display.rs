//! Canonical plain-English display text and formatting rules in pure Rust.
//!
//! Keeps merchant-facing wording and rules (mempool explorer URLs, sweep
//! result messages, payout minimum explanations, milestone labels, satoshi
//! formatting) in one Rust module covered by `cargo test` instead of
//! duplicating business rules in browser JavaScript.

/// Format an integer with ASCII thousands commas (e.g. `"1,500"`, `"-50,000"`).
pub fn format_commas(n: i64) -> String {
    let neg = n < 0;
    let abs = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(abs.len() + abs.len() / 3 + usize::from(neg));
    if neg {
        out.push('-');
    }
    for (i, ch) in abs.chars().enumerate() {
        if i > 0 && (abs.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Format a satoshi amount with thousands separators (e.g. `"1,500 sats"`).
pub fn format_sats(n: i64) -> String {
    let mut out = format_commas(n);
    out.push_str(" sats");
    out
}

/// Escape `&`, `<`, `>`, `"`, and `'` for safe inclusion in HTML text or
/// double/single-quoted attributes.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Build the `mempool.space` lookup link for an on-chain Bitcoin transaction id.
///
/// Mainnet addresses (`bc1...`, `1...`, `3...`) use the main site; signet /
/// testnet addresses (`tb1...`, `m...`, `n...`, `2...`) use `/signet/tx/...`.
/// Returns `None` if `txid` is not a valid 64-character hex string or `address`
/// is missing / not a recognizable Bitcoin on-chain address (e.g. an Ark address).
pub fn mempool_tx_url(address: Option<&str>, txid: &str) -> Option<String> {
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let clean_txid = txid.to_ascii_lowercase();
    let a = address?.trim().to_ascii_lowercase();
    let prefix = if a.starts_with("bc1") || a.starts_with('1') || a.starts_with('3') {
        ""
    } else if a.starts_with("tb1") || a.starts_with('m') || a.starts_with('n') || a.starts_with('2')
    {
        "signet/"
    } else {
        return None;
    };
    Some(format!("https://mempool.space/{prefix}tx/{clean_txid}"))
}

/// Canonical plain-English result message for `"Send my money now"` (`POST /admin/sweep`).
///
/// Names any coins that could not be included in the send (`renewing`,
/// `collecting`, `confirming`) so it never looks like part of the till went
/// missing.
pub fn sweep_message(swept_sats: i64, held_back: &[(&str, i64)], note: Option<&str>) -> String {
    let mut parts = Vec::new();
    for &(kind, sats) in held_back {
        if sats <= 0 {
            continue;
        }
        let reason = match kind {
            "renewing" => " are being renewed by the Ark server and are locked for now.",
            "collecting" => " from a Lightning payment is still being collected.",
            "confirming" => " is waiting for network confirmations.",
            _ => continue,
        };
        parts.push(format!("{}{reason}", format_sats(sats)));
    }
    let tail = if parts.is_empty() {
        String::new()
    } else {
        format!(
            " {} Try again in a few minutes to move the rest.",
            parts.join(" ")
        )
    };
    if swept_sats > 0 {
        let not_inc = if parts.is_empty() {
            String::new()
        } else {
            format!(" Not included:{tail}")
        };
        format!(
            "Sent {} to your payout address. It can take a few minutes to arrive.{not_inc}",
            format_sats(swept_sats)
        )
    } else if let Some(note) = note.filter(|s| !s.trim().is_empty()) {
        if parts.is_empty() {
            note.to_string()
        } else {
            format!("{note}{tail}")
        }
    } else if !parts.is_empty() {
        format!("Nothing could be moved right now.{tail}")
    } else {
        "Nothing to move right now.".to_string()
    }
}

/// Human label for a payout rail kind (`"ark"` or `"onchain"`).
pub fn payout_kind_label(kind: &str) -> &'static str {
    match kind {
        "ark" => "Ark",
        "onchain" => "On-chain",
        _ => "Unknown",
    }
}

/// Canonical explanation under `"When to send my money"` in Settings.
pub fn payout_min_why(is_onchain: bool, floor_sats: i64) -> String {
    if is_onchain {
        "We recommend much more than the lowest amount: every on-chain withdrawal pays a network fee that can be high and changes a lot from day to day, so fewer, bigger withdrawals cost far less. It is your decision. If you expect small amounts, an Ark payout address is almost free to send to.".into()
    } else {
        format!(
            "{} is the lowest to ensure reliability.",
            format_sats(floor_sats)
        )
    }
}

/// Canonical milestone headline text for Home celebrations.
pub fn milestone_label(sats: i64) -> String {
    if sats <= 1 {
        "Your first payment!".into()
    } else {
        format!("{} received!", format_sats(sats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sats_with_commas() {
        assert_eq!(format_commas(0), "0");
        assert_eq!(format_commas(1_500), "1,500");
        assert_eq!(format_commas(-50_000), "-50,000");
        assert_eq!(format_sats(0), "0 sats");
        assert_eq!(format_sats(420), "420 sats");
        assert_eq!(format_sats(1_500), "1,500 sats");
        assert_eq!(format_sats(1_234_567), "1,234,567 sats");
        assert_eq!(format_sats(-50_000), "-50,000 sats");
    }

    #[test]
    fn escapes_html_special_characters() {
        assert_eq!(
            escape_html(r#"<a href="x" title='y'>a & b</a>"#),
            "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;a &amp; b&lt;/a&gt;"
        );
        assert_eq!(escape_html("plain text 123"), "plain text 123");
    }

    #[test]
    fn mempool_url_selects_network_and_validates_txid() {
        let tx = "a".repeat(64);
        assert_eq!(
            mempool_tx_url(Some("bc1qxyz"), &tx).as_deref(),
            Some(format!("https://mempool.space/tx/{tx}").as_str())
        );
        assert_eq!(
            mempool_tx_url(Some("tb1qxyz"), &tx).as_deref(),
            Some(format!("https://mempool.space/signet/tx/{tx}").as_str())
        );
        assert_eq!(mempool_tx_url(None, &tx), None);
        assert_eq!(mempool_tx_url(Some("ark1qxyz"), &tx), None);
        assert_eq!(mempool_tx_url(Some("tark1qxyz"), &tx), None);
        assert_eq!(mempool_tx_url(Some("bc1qxyz"), "not-a-txid"), None);
    }

    #[test]
    fn sweep_message_names_sent_and_held_back_funds() {
        assert_eq!(
            sweep_message(25_000, &[], None),
            "Sent 25,000 sats to your payout address. It can take a few minutes to arrive."
        );
        let partial = sweep_message(10_000, &[("renewing", 3_000), ("collecting", 500)], None);
        assert!(partial.contains("Sent 10,000 sats"));
        assert!(partial.contains("Not included:"));
        assert!(partial.contains("3,000 sats are being renewed"));
        assert!(partial.contains("500 sats from a Lightning payment"));
        assert_eq!(
            sweep_message(0, &[("confirming", 2_000)], None),
            "Nothing could be moved right now. 2,000 sats is waiting for network confirmations. Try again in a few minutes to move the rest."
        );
        assert_eq!(
            sweep_message(0, &[], Some("Till is empty.")),
            "Till is empty."
        );
        let refused_with_held = sweep_message(
            0,
            &[("renewing", 1_000)],
            Some("Your wallet could not send right now."),
        );
        assert!(refused_with_held.contains("Your wallet could not send right now."));
        assert!(refused_with_held.contains("1,000 sats are being renewed"));
    }

    #[test]
    fn payout_and_milestone_helpers_match_plain_english_copy() {
        assert_eq!(payout_kind_label("ark"), "Ark");
        assert_eq!(payout_kind_label("onchain"), "On-chain");
        assert!(payout_min_why(false, 1_500).contains("1,500 sats"));
        assert!(payout_min_why(true, 50_000).contains("on-chain withdrawal"));
        assert_eq!(milestone_label(1), "Your first payment!");
        assert_eq!(milestone_label(100_000), "100,000 sats received!");
    }

    #[test]
    fn fuzz_display_helpers() {
        use crate::fuzz::{cases, Rng};

        for extreme in [
            i64::MIN,
            i64::MIN + 1,
            -1_000_000,
            -1,
            0,
            1,
            999,
            1_000,
            i64::MAX,
        ] {
            let s = format_sats(extreme);
            assert!(s.ends_with(" sats"), "extreme={extreme} gave {s}");
            if extreme < 0 {
                assert!(s.starts_with('-'));
            }
        }

        for case in 0..cases(600) {
            let mut rng = Rng::for_case(0xD159_1A01, case);
            let n = rng.next() as i64;
            let formatted = format_sats(n);
            assert!(formatted.ends_with(" sats"), "case {case}");
            let digits_only: String = formatted
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            assert_eq!(digits_only, n.to_string(), "case {case}");

            let addr_bytes = rng.bytes(48);
            let addr = String::from_utf8_lossy(&addr_bytes);
            let tx_bytes = rng.bytes(72);
            let tx = if rng.below(3) == 0 {
                let mut h = String::with_capacity(64);
                for _ in 0..64 {
                    let nib = (rng.below(16)) as u8;
                    let ch = match nib {
                        0..=9 => (b'0' + nib) as char,
                        _ => {
                            if rng.below(2) == 0 {
                                (b'a' + (nib - 10)) as char
                            } else {
                                (b'A' + (nib - 10)) as char
                            }
                        }
                    };
                    h.push(ch);
                }
                h
            } else {
                String::from_utf8_lossy(&tx_bytes).into_owned()
            };

            if let Some(url) = mempool_tx_url(Some(&addr), &tx) {
                assert!(url.starts_with("https://mempool.space/"), "case {case}");
                let suffix = url.rsplit('/').next().unwrap();
                assert_eq!(suffix.len(), 64, "case {case}");
                assert!(
                    suffix
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "case {case}: non-lowercase-hex txid in {url}"
                );
            }

            let held = [
                ("renewing", (rng.below(50_000)) as i64),
                ("collecting", (rng.below(50_000)) as i64),
                ("confirming", (rng.below(50_000)) as i64),
            ];
            let msg = sweep_message((rng.below(100_000)) as i64, &held, None);
            assert!(!msg.is_empty(), "case {case}");
            assert!(!milestone_label((rng.below(5_000_000)) as i64).is_empty());
        }
    }
}
