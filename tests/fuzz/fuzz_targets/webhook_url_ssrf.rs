//! Webhook URL SSRF guard & custom endpoint validators: never panic, keep
//! `validate_custom_webhook_url` strictly at least as strict as `validate_webhook_url`,
//! and never allow loopback, `.localhost`, `.internal`, or non-HTTPS custom webhooks
//! when private targets are disallowed.
#![no_main]
use easy_bitcoin_payments::webhook::{validate_custom_webhook_url, validate_webhook_url};
use easy_bitcoin_payments::webhook_endpoints::{clean_label, validate_events, MAX_LABEL_LEN};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };

    let public_ok = validate_webhook_url(s, false).is_ok();
    let private_ok = validate_webhook_url(s, true).is_ok();
    let custom_public_ok = validate_custom_webhook_url(s, false).is_ok();
    let custom_private_ok = validate_custom_webhook_url(s, true).is_ok();

    if public_ok {
        assert!(
            private_ok,
            "public URL refused when allow_private=true: {s:?}"
        );
    }
    if custom_public_ok {
        assert!(
            public_ok,
            "custom public URL not accepted by base check: {s:?}"
        );
        assert!(
            custom_private_ok,
            "custom public URL refused when allow_private=true: {s:?}"
        );
        // WHATWG URL parsing trims leading/trailing C0 controls & space and strips ASCII tab/LF/CR.
        let cleaned: String = s
            .trim_matches(|c: char| c <= '\u{20}')
            .chars()
            .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
            .collect();
        assert!(
            cleaned.len() >= 6 && cleaned[..6].eq_ignore_ascii_case("https:"),
            "custom public webhook must use https scheme, got {s:?}"
        );
    }

    let label = clean_label(s);
    assert!(label.chars().count() <= MAX_LABEL_LEN);
    assert!(!label.chars().any(char::is_control));

    let items: Vec<String> = s.split(',').map(|p| p.to_string()).collect();
    if let Ok(ev) = validate_events(Some(&items)) {
        assert!(!ev.is_empty());
    }
});
