use std::collections::HashMap;

use rusqlite::{params, Connection};

use crate::display::escape_html;
use crate::error::AppError;
use crate::rates::RateQuote;

use super::render::{format_display_amount, safe_image_src};
use super::validate::{is_valid_question_id, strip_thousands_commas, valid_ascii_domain};
use super::*;
use crate::db::Db;
use crate::store;

fn usd_quote() -> RateQuote {
    RateQuote {
        currency: "USD".into(),
        fiat_per_btc: 100_000.0,
        source: "median(test)".into(),
        quoted_at: 1_700_000_000,
    }
}

fn sample_link() -> PayLink {
    PayLink {
        id: "pl_1".into(),
        store_id: "st_1".into(),
        slug: "item".into(),
        title: "Item".into(),
        description: String::new(),
        currency: "USD".into(),
        fixed_amount: None,
        presets: vec![],
        allow_custom: false,
        min_sats: MIN_AMOUNT_SATS,
        max_sats: None,
        allow_note: false,
        return_url: None,
        active: true,
        created_at: 1,
        updated_at: 1,
        allow_quantity: false,
        max_quantity: DEFAULT_MAX_QUANTITY,
        stock_limit: None,
        sold_count: 0,
        closes_at: None,
        show_in_directory: true,
        hide_when_sold_out: false,
        sort_order: 0,
        image_version: None,
        image_versions: Vec::new(),
        require_contact: false,
        kind: KIND_SIMPLE.into(),
        shipping_amount: None,
        shipping_note: None,
        custom_questions: Vec::new(),
        opens_at: None,
        allow_waitlist: false,
        waitlist_count: 0,
    }
}

#[test]
fn slug_validation_rejects_reserved_and_unsafe_characters() {
    assert_eq!(validate_slug("Coffee-Tip").unwrap(), "coffee-tip");
    assert!(validate_slug("").is_err());
    assert!(validate_slug("-bad").is_err());
    assert!(validate_slug("bad-").is_err());
    assert!(validate_slug("a--b").is_err());
    assert!(validate_slug("a/b").is_err());
    assert!(validate_slug("a; DROP TABLE pay_links").is_err());
    assert!(validate_slug("admin").is_err());
    assert!(validate_slug("api").is_err());
    assert!(validate_slug(&"a".repeat(MAX_SLUG_LEN + 1)).is_err());
}

#[test]
fn return_url_validation_rejects_unsafe_urls() {
    assert_eq!(validate_return_url(None).unwrap(), None);
    assert_eq!(validate_return_url(Some("   ")).unwrap(), None);
    assert_eq!(
        validate_return_url(Some(" https://example.org/donate ")).unwrap(),
        Some("https://example.org/donate".into())
    );
    assert_eq!(
        validate_return_url(Some("HTTPS://Example.Org/Thanks")).unwrap(),
        Some("https://Example.Org/Thanks".into())
    );
    assert_eq!(
        validate_return_url(Some("http://localhost:8080/thanks")).unwrap(),
        Some("http://localhost:8080/thanks".into())
    );
    // Bare domain addresses without a scheme default cleanly to https://.
    assert_eq!(
        validate_return_url(Some("easybitcoinpayments.xyz")).unwrap(),
        Some("https://easybitcoinpayments.xyz".into())
    );
    assert_eq!(
        validate_return_url(Some(" www.example.org/thanks?ok=1#done ")).unwrap(),
        Some("https://www.example.org/thanks?ok=1#done".into())
    );
    assert_eq!(
        validate_return_url(Some("example.com:8443/thanks")).unwrap(),
        Some("https://example.com:8443/thanks".into())
    );
    for bad in [
        "javascript:alert(1)",
        "javascript:123",
        "data:text/html,hi",
        "mailto:owner@example.com",
        "/pay/coffee",
        "//evil.example/donate",
        "thanks",
        ".example.com",
        "example..com",
        "example.com.",
        "example.org@evil.example/donate",
        "https://example.org@evil.example/donate",
        "https://\\evil.example/donate",
        "https://example.org\\@evil.example/donate",
        "https://#evil",
        "https://:443/",
        "https://[bad",
        "https://example.com/a b",
        "example.com/a b",
        "https://example.com/\n",
        "ftp://example.com",
    ] {
        assert!(
            validate_return_url(Some(bad)).is_err(),
            "{bad:?} must be refused"
        );
    }
    let overlong = format!("https://example.org/{}", "a".repeat(500));
    assert!(validate_return_url(Some(&overlong)).is_err());
}

#[test]
fn fixed_link_ignores_tampered_client_amounts() {
    let link = PayLink {
        slug: "consulting".into(),
        title: "Consulting".into(),
        fixed_amount: Some("50".into()),
        ..sample_link()
    };
    // Even if an attacker submits amount=0.01 or preset=1, fixed_amount (50 USD = 50,000 sats) wins.
    let r = resolve_charge(
        &link,
        Some("1"),
        Some("0.01"),
        Some(&usd_quote()),
        10_000_000,
    )
    .unwrap();
    assert_eq!(r.amount_sats, 50_000);
    assert_eq!(r.quantity, 1);
    assert_eq!(r.fiat_amount.as_deref(), Some("50.00"));

    // A quote in the wrong currency is refused instead of converting with the wrong rate.
    let mut eur_quote = usd_quote();
    eur_quote.currency = "EUR".into();
    assert!(matches!(
        resolve_charge(&link, None, None, Some(&eur_quote), 10_000_000),
        Err(AppError::Unavailable(_))
    ));
}

#[test]
fn fiat_display_always_shows_two_decimals_except_jpy_and_sats() {
    assert_eq!(format_fiat_amount("USD", "1"), "1.00");
    assert_eq!(format_fiat_amount("USD", "001"), "1.00");
    assert_eq!(format_fiat_amount("USD", "0.5"), "0.50");
    assert_eq!(format_fiat_amount("EUR", "1.5"), "1.50");
    assert_eq!(format_fiat_amount("GBP", "12.34"), "12.34");
    assert_eq!(format_fiat_amount("USD", " 25 "), "25.00");
    // Zero-decimal currency stays whole.
    assert_eq!(format_fiat_amount("JPY", "500"), "500");
    assert_eq!(format_fiat_amount("jpy", "1000"), "1000");
    // Fallback leaves unexpected strings unchanged rather than corrupting them.
    assert_eq!(format_fiat_amount("USD", "abc"), "abc");
    assert_eq!(format_fiat_amount("USD", "1.2.3"), "1.2.3");
    assert_eq!(format_fiat_amount("USD", "1.234"), "1.234");
    assert_eq!(format_fiat_amount("USD", ".5"), ".5");
    assert_eq!(format_fiat_amount("USD", "1.a"), "1.a");
    assert_eq!(format_fiat_amount("USD", "1.2a"), "1.2a");

    assert_eq!(format_display_amount("USD", "1"), "USD 1.00");
    assert_eq!(format_display_amount("USD", "2.5"), "USD 2.50");
    assert_eq!(format_display_amount("JPY", "500"), "JPY 500");
    assert_eq!(format_display_amount("SATS", "5000"), "5,000 sats");
}

#[test]
fn presets_and_bounds_are_strictly_enforced() {
    let link = PayLink {
        id: "pl_2".into(),
        slug: "tips".into(),
        title: "Tips".into(),
        currency: "SATS".into(),
        presets: vec!["5000".into(), "10000".into()],
        max_sats: Some(50_000),
        allow_note: true,
        ..sample_link()
    };
    // Unlisted preset rejected when allow_custom is false.
    assert!(resolve_charge(&link, Some("1000"), None, None, 10_000_000).is_err());
    assert!(resolve_charge(&link, None, Some("5000"), None, 10_000_000).is_err());
    // Valid preset accepted.
    let ok = resolve_charge(&link, Some("5000"), None, None, 10_000_000).unwrap();
    assert_eq!(ok.amount_sats, 5_000);

    // With custom allowed: enforce min_sats and max_sats.
    let mut custom = link.clone();
    custom.allow_custom = true;
    assert!(resolve_charge(&custom, None, Some("999"), None, 10_000_000).is_err());
    assert!(resolve_charge(&custom, None, Some("50001"), None, 10_000_000).is_err());
    assert!(resolve_charge(&custom, None, Some("NaN"), None, 10_000_000).is_err());
    assert_eq!(
        resolve_charge(&custom, None, Some("25000"), None, 10_000_000)
            .unwrap()
            .amount_sats,
        25_000
    );
}

#[test]
fn rendered_html_escapes_xss_and_obeys_strict_csp() {
    let link = PayLink {
        id: "pl_xss".into(),
        slug: "tip-jar".into(),
        title: "<script>alert(1)</script>".into(),
        description: "Give \"a\" tip & smile".into(),
        presets: vec!["5".into()],
        allow_custom: true,
        allow_note: true,
        ..sample_link()
    };
    let html = render_link_html(
        "Bob's <Shop>",
        Some("https://evil.example/logo.png"),
        &link,
        true,
        false,
        Some("<b>bad</b>"),
    );
    assert!(html.contains("/assets/pay.css"));
    assert!(!html.contains("<style>"));
    assert!(!html.contains("style=\""));
    assert!(!html.contains("<script>"));
    assert!(!html.contains("evil.example"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("Bob&#39;s &lt;Shop&gt;"));
    assert!(html.contains("&lt;b&gt;bad&lt;/b&gt;"));
    // Stored whole preset "5" renders as "USD 5.00" while keeping value="5" for backwards compatibility.
    assert!(html.contains("value=\"5\">USD 5.00</button>"));

    // Pressing Enter in the custom amount input must activate a default submit
    // button WITHOUT name="preset", not the first preset button.
    let form = html.split("<form ").nth(1).unwrap();
    let first_btn = form.split("<button ").nth(1).unwrap();
    assert!(
        !first_btn
            .split('>')
            .next()
            .unwrap()
            .contains("name=\"preset\""),
        "first submit button must not be a preset button: {first_btn}"
    );
}

#[tokio::test]
async fn create_rejects_out_of_range_sats_amounts() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Test Shop", None)?;
        // Fixed sats below MIN_AMOUNT_SATS rejected at creation time.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "too-small".into(),
                title: "Too small".into(),
                currency: "SATS".into(),
                fixed_amount: Some("500".into()),
                allow_custom: false,
                ..Default::default()
            },
            1_700_000_000,
        )
        .is_err());
        // Preset above max_sats rejected at creation time.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "preset-over".into(),
                title: "Preset over".into(),
                currency: "SATS".into(),
                presets: vec!["5000".into(), "60000".into()],
                allow_custom: false,
                min_sats: Some(1_000),
                max_sats: Some(50_000),
                ..Default::default()
            },
            1_700_000_000,
        )
        .is_err());
        // min_sats above MAX_INVOICE_SATS rejected.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "min-over".into(),
                title: "Min over".into(),
                currency: "SATS".into(),
                allow_custom: true,
                min_sats: Some(crate::invoice::MAX_INVOICE_SATS + 1),
                ..Default::default()
            },
            1_700_000_000,
        )
        .is_err());
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn crud_and_open_invoice_cap_round_trip() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Test Shop", None)?;
        assert!(!is_enabled(conn)?);
        set_enabled(conn, true)?;
        assert!(is_enabled(conn)?);

        let created = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "coffee".into(),
                title: "Buy a coffee".into(),
                description: "Thanks!".into(),
                currency: "USD".into(),
                fixed_amount: Some("5".into()),
                allow_custom: false,
                allow_note: true,
                return_url: Some("https://example.org/thanks".into()),
                ..Default::default()
            },
            1_700_000_000,
        )?;
        assert_eq!(created.slug, "coffee");
        assert_eq!(
            created.return_url.as_deref(),
            Some("https://example.org/thanks")
        );
        assert_eq!(list(conn, &s.id)?.len(), 1);
        let fetched = get_by_slug(conn, "coffee")?.unwrap();
        assert_eq!(fetched.id, created.id);
        assert_eq!(
            fetched.return_url.as_deref(),
            Some("https://example.org/thanks")
        );

        // Duplicate slug refused.
        let dup = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "coffee".into(),
                title: "Dup".into(),
                currency: "SATS".into(),
                fixed_amount: Some("2000".into()),
                allow_custom: false,
                ..Default::default()
            },
            1_700_000_001,
        );
        assert!(matches!(dup, Err(AppError::Conflict(_))));

        // Toggle active off hides from public list.
        assert!(set_active(conn, &s.id, &created.id, false, 1_700_000_002)?);
        assert!(list_active_public(conn, &s.id)?.is_empty());

        // Delete removes link.
        assert!(delete(conn, &s.id, &created.id)?);
        assert!(list(conn, &s.id)?.is_empty());
        assert_eq!(count_open_invoices(conn, 1_700_000_000)?, 0);
        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn fuzz_pay_links_validation() {
    use crate::fuzz::{cases, Rng};

    let url_seeds: &[&[u8]] = &[
        b"https://example.org/thanks",
        b"http://localhost:8080/done",
        b"example.org/thanks",
        b"example.org:8443/done",
        b"example.org:0/done",
        b"https://example.org:0/done",
        b"javascript:alert(1)",
        b"javascript:123",
        b"//evil.example/donate",
        b"https://user:pass@example.org/",
        b"https://example.org/\r\nX-Injected: 1",
    ];

    assert!(validate_return_url(Some("example.org:0/done")).is_err());
    assert!(validate_return_url(Some("https://example.org:0/done")).is_err());

    for case in 0..cases(600) {
        let mut rng = Rng::for_case(0x9A71_110C, case);
        let raw_url = if rng.below(2) == 0 {
            let s = url_seeds[rng.below(url_seeds.len() as u64) as usize];
            rng.mutate(s)
        } else {
            rng.bytes(180)
        };
        let url_str = String::from_utf8_lossy(&raw_url);
        if let Ok(Some(u)) = validate_return_url(Some(&url_str)) {
            assert!(
                u.starts_with("https://") || u.starts_with("http://"),
                "case {case}: non-http(s) url accepted: {u}"
            );
            assert!(u.len() <= 512, "case {case}: overlong url");
            assert!(
                !u.chars()
                    .any(|c| c.is_control() || c.is_whitespace() || c == '\\'),
                "case {case}: control/whitespace/backslash in url: {u:?}"
            );
            let after_scheme = u
                .strip_prefix("https://")
                .or_else(|| u.strip_prefix("http://"))
                .unwrap();
            let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
            assert!(
                !authority.contains('@'),
                "case {case}: credentials in authority: {u}"
            );
            let parsed = reqwest::Url::parse(&u).expect("accepted URL must parse");
            assert_ne!(parsed.port(), Some(0), "case {case}: port 0 accepted: {u}");
        }

        let raw_slug = rng.bytes(60);
        let slug_str = String::from_utf8_lossy(&raw_slug);
        if let Ok(slug) = validate_slug(&slug_str) {
            assert!((1..=MAX_SLUG_LEN).contains(&slug.len()), "case {case}");
            assert!(
                slug.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "case {case}: bad slug {slug}"
            );
            assert!(!slug.starts_with('-') && !slug.ends_with('-') && !slug.contains("--"));
        }

        let raw_amt = rng.bytes(24);
        let amt_str = String::from_utf8_lossy(&raw_amt);
        let is_sats = rng.below(2) == 0;
        if let Ok((_canon, val)) = validate_amount_str(&amt_str, is_sats) {
            assert!(
                val.is_finite() && val > 0.0,
                "case {case}: non-positive {val}"
            );
        }
    }
}

#[test]
fn fuzz_resolve_charge_bounds_and_tamper_resistance() {
    use crate::fuzz::{cases, Rng};

    let quote = usd_quote();
    let wrong_quote = RateQuote {
        currency: "EUR".into(),
        fiat_per_btc: 90_000.0,
        source: "median(test)".into(),
        quoted_at: 1_700_000_000,
    };
    let base_link = PayLink {
        id: "pl_fuzz".into(),
        store_id: "st_fuzz".into(),
        slug: "tip".into(),
        title: "Tip".into(),
        presets: vec!["5".into(), "10".into(), "25".into()],
        allow_custom: true,
        min_sats: 1_500,
        max_sats: Some(500_000),
        allow_note: true,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
        ..sample_link()
    };

    for case in 0..cases(500) {
        let mut rng = Rng::for_case(0x7A39_E412, case);
        let raw_preset = rng.bytes(24);
        let raw_custom = rng.bytes(24);
        let preset_s = String::from_utf8_lossy(&raw_preset);
        let custom_s = String::from_utf8_lossy(&raw_custom);
        let server_max = (rng.below(400_000) as i64) + 50_000;

        // 1. Fixed-amount links must ALWAYS ignore tampered client preset/custom inputs.
        let mut fixed = base_link.clone();
        fixed.fixed_amount = Some("10".into());
        let fixed_res = resolve_charge(
            &fixed,
            Some(&preset_s),
            Some(&custom_s),
            Some(&quote),
            server_max,
        )
        .expect("fixed USD $10 at $100k/BTC = 10_000 sats fits bounds");
        assert_eq!(
            fixed_res.amount_sats, 10_000,
            "case {case}: tampered inputs altered fixed charge"
        );

        // 2. Wrong-currency quotes must ALWAYS fail closed for fiat links.
        assert!(
            resolve_charge(&fixed, None, None, Some(&wrong_quote), server_max).is_err(),
            "case {case}: wrong currency quote accepted"
        );

        // 3. Preset-only links must refuse any submitted preset not in link.presets.
        let mut preset_only = base_link.clone();
        preset_only.allow_custom = false;
        let trimmed_p = preset_s.trim();
        if !trimmed_p.is_empty() && !preset_only.presets.iter().any(|x| x == trimmed_p) {
            assert!(
                resolve_charge(
                    &preset_only,
                    Some(&preset_s),
                    Some(&custom_s),
                    Some(&quote),
                    server_max
                )
                .is_err(),
                "case {case}: non-preset {preset_s:?} accepted on preset-only link"
            );
        }

        // 4. Custom-amount links must obey floor and ceiling for every accepted submission.
        if let Ok(resolved) =
            resolve_charge(&base_link, None, Some(&custom_s), Some(&quote), server_max)
        {
            let floor = base_link.min_sats.max(MIN_AMOUNT_SATS);
            let ceiling = base_link
                .max_sats
                .map(|m| m.min(server_max))
                .unwrap_or(server_max)
                .min(crate::invoice::MAX_INVOICE_SATS);
            assert!(
                resolved.amount_sats >= floor && resolved.amount_sats <= ceiling,
                "case {case}: resolved {} outside [{floor}, {ceiling}]",
                resolved.amount_sats
            );
        }
    }
}

#[test]
fn fuzz_render_link_html_escapes_untrusted_text() {
    use crate::fuzz::{cases, Rng};

    let xss_seeds: &[&[u8]] = &[
        b"<script>alert(1)</script>",
        b"\"><img src=x onerror=alert(1)>",
        b"/brand/logo?v=\" onerror=\"alert(1)",
        b"javascript:alert(1)",
        b"' onmouseover='alert(1)",
        b"</title><script>evil()</script>",
    ];

    for case in 0..cases(400) {
        let mut rng = Rng::for_case(0xB41D_8821, case);
        let mut pick = || {
            if rng.below(2) == 0 {
                let s = xss_seeds[rng.below(xss_seeds.len() as u64) as usize];
                String::from_utf8_lossy(&rng.mutate(s)).into_owned()
            } else {
                String::from_utf8_lossy(&rng.bytes(80)).into_owned()
            }
        };
        let store_name = pick();
        let logo = pick();
        let err = pick();
        let link = PayLink {
            id: "pl_xss".into(),
            store_id: "st_xss".into(),
            slug: "coffee".into(),
            title: pick(),
            description: pick(),
            presets: vec!["5".into()],
            allow_custom: true,
            min_sats: 1_500,
            allow_note: true,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            ..sample_link()
        };

        let html = render_link_html(
            &store_name,
            Some(&logo),
            &link,
            rng.below(2) == 0,
            rng.below(2) == 0,
            Some(&err),
        );
        let lower = html.to_ascii_lowercase();
        assert!(
            !lower.contains("<script"),
            "case {case}: raw <script in rendered HTML"
        );
        assert!(
            !lower.contains("src=\"javascript:"),
            "case {case}: javascript: img src in rendered HTML"
        );
        // Every `<img` tag in the output must come exclusively from our safe
        // `/brand/logo` template with exactly 6 double-quotes (`class`, `src`, `alt`).
        for (idx, _) in lower.match_indices("<img") {
            let tail = &html[idx..];
            let end = tail.find('>').expect("img tag must close");
            let tag = &tail[..=end];
            assert!(
                tag.starts_with("<img class=\"logo\" src=\"/brand/logo")
                    && tag.ends_with("\" alt=\"\">")
                    && tag.bytes().filter(|&b| b == b'"').count() == 6,
                "case {case}: unexpected img tag: {tag}"
            );
        }
    }
}

#[test]
fn forgiving_amount_parsing_accepts_symbols_and_thousands_commas_safely() {
    // Currency symbols and leading decimals are accepted cleanly for fiat.
    assert_eq!(validate_amount_str("$5", false).unwrap().0, "5");
    assert_eq!(validate_amount_str("$ 5.00", false).unwrap().0, "5.00");
    assert_eq!(validate_amount_str("€10.50", false).unwrap().0, "10.50");
    assert_eq!(validate_amount_str("£25", false).unwrap().0, "25");
    assert_eq!(validate_amount_str("¥1000", false).unwrap().0, "1000");
    assert_eq!(validate_amount_str(".50", false).unwrap().0, "0.50");
    assert_eq!(validate_amount_str("$.5", false).unwrap().0, "0.5");

    // Fiat commas are ambiguous (`1,500` is 1.50 in much of Europe and 1,500
    // in the US), so every comma form is refused for fiat.
    for bad in [
        "10,50",
        "1,5",
        "0,99",
        ",500",
        "500,",
        "1,,000",
        "12,34",
        "1,2345",
        "1,500",
        "10,000",
        "0,500",
        "1,250.50",
        "1,000,000",
        "5,000",
        "$$5",
        "€$10",
        "$",
        ".,",
        "5.1,0",
    ] {
        assert!(
            validate_amount_str(bad, false).is_err(),
            "{bad:?} must be refused"
        );
    }

    // A symbol must match the Pay Page currency.
    assert_eq!(
        validate_amount_for_currency("€10.50", "EUR").unwrap().0,
        "10.50"
    );
    assert_eq!(
        validate_amount_for_currency("$5.00", "USD").unwrap().0,
        "5.00"
    );
    assert!(validate_amount_for_currency("$5", "EUR").is_err());
    assert!(validate_amount_for_currency("€5", "USD").is_err());
    assert!(validate_amount_for_currency("£5", "JPY").is_err());

    // JPY must be a whole number (no fractional yen), with no commas.
    assert_eq!(
        validate_amount_for_currency("¥1500", "JPY").unwrap().0,
        "1500"
    );
    assert!(validate_amount_for_currency("1,500", "JPY").is_err());
    assert!(validate_amount_for_currency("10.50", "JPY").is_err());
    assert!(validate_amount_for_currency("10.0", "JPY").is_err());

    // SATS accepts thousands commas like 5,000 and rejects decimals.
    assert_eq!(
        validate_amount_for_currency("5,000", "SATS").unwrap().0,
        "5000"
    );
    assert!(validate_amount_for_currency("5000.5", "SATS").is_err());

    // resolve_charge handles "$5.50" cleanly for a custom USD Pay Page and
    // refuses the ambiguous "$1,000" form.
    let link = PayLink {
        id: "pl_sym".into(),
        slug: "tips".into(),
        title: "Tips".into(),
        presets: vec!["5".into()],
        allow_custom: true,
        ..sample_link()
    };
    let r = resolve_charge(&link, None, Some("$5.50"), Some(&usd_quote()), 10_000_000).unwrap();
    assert_eq!(r.amount_sats, 5_500);
    assert_eq!(r.fiat_amount.as_deref(), Some("5.50"));

    let r2 = resolve_charge(&link, None, Some("$1000"), Some(&usd_quote()), 10_000_000).unwrap();
    assert_eq!(r2.amount_sats, 1_000_000);
    assert_eq!(r2.fiat_amount.as_deref(), Some("1000.00"));

    for bad in ["$1,000", "10,50", "1,500", "€5"] {
        assert!(
            resolve_charge(&link, None, Some(bad), Some(&usd_quote()), 10_000_000).is_err(),
            "{bad:?} must be refused for a USD pay page"
        );
    }
}

#[test]
fn render_notice_html_is_escaped_strict_csp_and_only_allows_relative_actions() {
    let html = render_notice_html(
        Some("Joe's <Shop>"),
        Some("/brand/logo?v=1"),
        "Pay page paused",
        "Check <script>alert(1)</script> later.",
        Some("/pay"),
        Some("See other pay pages"),
        true,
    );
    assert!(html.contains("/assets/pay.css"));
    assert!(html.contains("Joe&#39;s &lt;Shop&gt;"));
    assert!(html.contains("Pay page paused"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("href=\"/pay\""));
    assert!(html.contains("See other pay pages"));
    assert!(html.contains("TEST MODE: play money (signet). Nothing here is real."));
    assert!(!html.to_ascii_lowercase().contains("<script"));
    assert!(!html.to_ascii_lowercase().contains("style="));

    // Unsafe action hrefs are omitted instead of rendered.
    for bad_href in [
        "https://evil.example",
        "//evil.example",
        "javascript:alert(1)",
    ] {
        let h = render_notice_html(
            None,
            None,
            "Unavailable",
            "Try again.",
            Some(bad_href),
            Some("Click"),
            false,
        );
        assert!(h.contains("Easy Bitcoin Payments"));
        assert!(
            !h.contains("<a ") && !h.contains(bad_href),
            "unsafe action_href {bad_href:?} must not render an anchor"
        );
        assert!(!h.contains("TEST MODE"));
    }
}

#[test]
fn website_button_html_and_markdown_escape_and_validate() {
    let html = website_button_html(
        "https://pay.example.com/",
        "coffee",
        "  Buy   a   coffee  ",
        Some("#1A7F5A"),
    )
    .expect("valid button");
    assert!(html.contains("href=\"https://pay.example.com/pay/coffee\""));
    assert!(html.contains("data-ebp-pay=\"coffee\""));
    assert!(html.contains("background:#1a7f5a;color:#ffffff;"));
    assert!(html.contains(">Buy a coffee</a>"));
    assert!(html.contains("target=\"_blank\" rel=\"noopener noreferrer\""));
    assert!(!html.to_ascii_lowercase().contains("<script"));

    // Light accent gets dark readable text; invalid/missing accent falls back to default orange.
    let light = website_button_html("https://pay.example.com", "coffee", "", Some("#ffeeaa"))
        .expect("light accent");
    assert!(light.contains("background:#ffeeaa;color:#1d1530;"));
    assert!(light.contains(&format!(">{DEFAULT_BUTTON_LABEL}</a>")));

    let fallback = website_button_html(
        "https://pay.example.com",
        "coffee",
        "<script>alert(1)</script>",
        Some("red;background:url(evil)"),
    )
    .expect("invalid accent falls back");
    assert!(fallback.contains(&format!("background:{DEFAULT_BUTTON_ACCENT};")));
    assert!(fallback.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!fallback.to_ascii_lowercase().contains("<script"));

    // Bad bases or bad slugs return None.
    assert!(website_button_html("javascript:alert(1)", "coffee", "Pay", None).is_none());
    assert!(
        website_button_html("https://user:pw@pay.example.com", "coffee", "Pay", None).is_none()
    );
    assert!(website_button_html("https://pay.example.com", "../admin", "Pay", None).is_none());

    // Markdown escapes brackets and backslashes.
    let md = website_button_markdown("https://pay.example.com/", "coffee", "Pay [now]\\fast")
        .expect("valid markdown");
    assert_eq!(
        md,
        "[Pay \\[now\\]\\\\fast](https://pay.example.com/pay/coffee)"
    );
    assert!(website_button_markdown("javascript:alert(1)", "coffee", "Pay").is_none());
}

#[test]
fn fuzz_website_button_snippets() {
    use crate::fuzz::{cases, Rng};

    let seeds: &[&[u8]] = &[
        b"<script>alert(1)</script>",
        b"\" onclick=\"alert(1)",
        b"Pay [now](https://evil.example)",
        b"#1a7f5a;position:fixed",
        b"javascript:alert(1)",
    ];
    for case in 0..cases(400) {
        let mut rng = Rng::for_case(0xB077_0911, case);
        let mut pick = || {
            if rng.below(2) == 0 {
                let s = seeds[rng.below(seeds.len() as u64) as usize];
                String::from_utf8_lossy(&rng.mutate(s)).into_owned()
            } else {
                String::from_utf8_lossy(&rng.bytes(80)).into_owned()
            }
        };
        let label = pick();
        let accent = pick();
        let cleaned = clean_button_label(&label);
        assert!(
            !cleaned.is_empty() && cleaned.chars().count() <= MAX_BUTTON_LABEL_LEN,
            "case {case}: bad cleaned label {cleaned:?}"
        );
        assert!(!cleaned.chars().any(char::is_control), "case {case}");

        let html = website_button_html("https://pay.example.com", "coffee", &label, Some(&accent))
            .expect("valid base and slug always produce a button");
        let lower = html.to_ascii_lowercase();
        assert!(!lower.contains("<script"), "case {case}: {html}");
        assert!(
            html.starts_with("<a href=\"https://pay.example.com/pay/coffee\" ")
                && html.ends_with("</a>"),
            "case {case}: {html}"
        );
        // Exactly 10 double quotes across href, target, rel, data-ebp-pay, style attributes.
        assert_eq!(
            html.bytes().filter(|&b| b == b'"').count(),
            10,
            "case {case}: attribute breakout in {html}"
        );

        let md = website_button_markdown("https://pay.example.com", "coffee", &label)
            .expect("valid base and slug always produce markdown");
        assert!(
            md.starts_with('[') && md.ends_with("](https://pay.example.com/pay/coffee)"),
            "case {case}: {md}"
        );
    }
}

#[test]
fn validate_return_url_rejects_relative_whitespace_backslash_and_bad_ports() {
    for bad in [
        "/thanks",
        "https://example.com/a b",
        r"https://example.com\thanks",
        "example.com:",
        "example.com:123456",
        "example.com:80a",
        "example.com:0",
        "example.com:65536",
    ] {
        assert!(
            validate_return_url(Some(bad)).is_err(),
            "{bad:?} must be rejected"
        );
    }
    assert_eq!(
        validate_return_url(Some("example.com:8443/ok")).unwrap(),
        Some("https://example.com:8443/ok".to_string())
    );
    assert_eq!(
        validate_return_url(Some("example.com:65535/maxport")).unwrap(),
        Some("https://example.com:65535/maxport".to_string())
    );
    assert_eq!(
        validate_return_url(Some("HTTP://example.com/ok")).unwrap(),
        Some("http://example.com/ok".to_string())
    );
    for bad in [
        "example.com:+80",
        "javascript:alert(1)",
        "data:text/html,hi",
        "https://user:pass@example.com/ok",
        "https://example.com/\n",
    ] {
        assert!(
            validate_return_url(Some(bad)).is_err(),
            "{bad:?} must be rejected"
        );
    }

    // Exact 512-byte return URL passes; 513 bytes is rejected.
    let prefix = "https://example.com/";
    let exact_512 = format!("{prefix}{}", "a".repeat(512 - prefix.len()));
    assert_eq!(exact_512.len(), 512);
    assert_eq!(
        validate_return_url(Some(&exact_512)).unwrap(),
        Some(exact_512.clone())
    );
    assert!(validate_return_url(Some(&format!("{exact_512}b"))).is_err());
    assert_eq!(OPEN_SECS, 900);
}

#[test]
fn rich_validators_enforce_exact_bounds() {
    assert_eq!(validate_max_quantity(None).unwrap(), DEFAULT_MAX_QUANTITY);
    assert_eq!(validate_max_quantity(Some(1)).unwrap(), 1);
    assert_eq!(
        validate_max_quantity(Some(MAX_QUANTITY_HARD_CAP)).unwrap(),
        MAX_QUANTITY_HARD_CAP
    );
    assert!(validate_max_quantity(Some(0)).is_err());
    assert!(validate_max_quantity(Some(MAX_QUANTITY_HARD_CAP + 1)).is_err());

    assert_eq!(validate_stock_limit(None).unwrap(), None);
    assert_eq!(validate_stock_limit(Some(1)).unwrap(), Some(1));
    assert_eq!(
        validate_stock_limit(Some(MAX_STOCK_LIMIT)).unwrap(),
        Some(MAX_STOCK_LIMIT)
    );
    assert!(validate_stock_limit(Some(0)).is_err());
    assert!(validate_stock_limit(Some(-1)).is_err());
    assert!(validate_stock_limit(Some(MAX_STOCK_LIMIT + 1)).is_err());

    assert_eq!(validate_closes_at(None).unwrap(), None);
    assert_eq!(validate_closes_at(Some(1)).unwrap(), Some(1));
    assert_eq!(
        validate_closes_at(Some(MAX_CLOSES_AT)).unwrap(),
        Some(MAX_CLOSES_AT)
    );
    assert!(validate_closes_at(Some(0)).is_err());
    assert!(validate_closes_at(Some(-5)).is_err());
    assert!(validate_closes_at(Some(MAX_CLOSES_AT + 1)).is_err());

    assert_eq!(validate_sort_order(MIN_SORT_ORDER).unwrap(), MIN_SORT_ORDER);
    assert_eq!(validate_sort_order(0).unwrap(), 0);
    assert_eq!(validate_sort_order(MAX_SORT_ORDER).unwrap(), MAX_SORT_ORDER);
    assert!(validate_sort_order(MIN_SORT_ORDER - 1).is_err());
    assert!(validate_sort_order(MAX_SORT_ORDER + 1).is_err());
}

#[test]
fn quantity_parsing_availability_and_exact_fiat_multiplication() {
    // Variable-price or allow_quantity=false links ignore tampered quantity inputs.
    let variable = PayLink {
        fixed_amount: None,
        allow_custom: true,
        allow_quantity: true,
        ..sample_link()
    };
    assert_eq!(parse_quantity(&variable, Some("99")).unwrap(), 1);
    assert_eq!(parse_quantity(&variable, Some("abc")).unwrap(), 1);

    let fixed_no_qty = PayLink {
        fixed_amount: Some("19.99".into()),
        allow_quantity: false,
        ..sample_link()
    };
    assert_eq!(parse_quantity(&fixed_no_qty, Some("5")).unwrap(), 1);

    // Fixed link with allow_quantity=true validates exact range and rejects non-digits.
    let fixed_qty = PayLink {
        fixed_amount: Some("19.99".into()),
        allow_quantity: true,
        max_quantity: 5,
        ..sample_link()
    };
    assert_eq!(parse_quantity(&fixed_qty, None).unwrap(), 1);
    assert_eq!(parse_quantity(&fixed_qty, Some("  ")).unwrap(), 1);
    assert_eq!(parse_quantity(&fixed_qty, Some("1")).unwrap(), 1);
    assert_eq!(parse_quantity(&fixed_qty, Some(" 5 ")).unwrap(), 5);
    for bad in ["0", "6", "-1", "+2", "1.5", "abc", "999999999999"] {
        assert!(
            parse_quantity(&fixed_qty, Some(bad)).is_err(),
            "bad quantity {bad:?} must be refused"
        );
    }

    // Corrupted max_quantity above hard cap is still clamped to MAX_QUANTITY_HARD_CAP.
    let over_cap = PayLink {
        max_quantity: 999,
        ..fixed_qty.clone()
    };
    assert_eq!(
        parse_quantity(&over_cap, Some("50")).unwrap(),
        MAX_QUANTITY_HARD_CAP
    );
    assert!(parse_quantity(&over_cap, Some("51")).is_err());

    // parse_metadata_quantity safely defaults to 1 on missing/malformed/out-of-range values.
    assert_eq!(parse_metadata_quantity(""), 1);
    assert_eq!(parse_metadata_quantity("{}"), 1);
    assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":0}"#), 1);
    assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":51}"#), 1);
    assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":"3"}"#), 1);
    assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":1}"#), 1);
    assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":3}"#), 3);
    assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":50}"#), 50);

    // Exact minor-unit fiat multiplication eliminates IEEE-754 drift.
    assert_eq!(multiply_fiat_amount("USD", "19.99", 3).unwrap().0, "59.97");
    assert_eq!(multiply_fiat_amount("USD", "0.1", 3).unwrap().0, "0.30");
    assert_eq!(multiply_fiat_amount("EUR", "12", 4).unwrap().0, "48.00");
    assert_eq!(
        multiply_fiat_amount("JPY", "500", 3).unwrap(),
        ("1500".into(), 1500.0)
    );
    for (curr, amt, qty) in [
        ("USD", "10", 0),
        ("USD", "10", MAX_QUANTITY_HARD_CAP + 1),
        ("USD", "-0.50", 2),
        ("USD", "0.00", 2),
        ("USD", "1.234", 2),
        ("USD", "1.2.3", 2),
        ("USD", "9999999999999.00", 2),
        ("JPY", "10.5", 2),
        ("JPY", "-100", 2),
        ("JPY", "0", 2),
        ("JPY", "900000000000001", 1),
    ] {
        assert!(
            multiply_fiat_amount(curr, amt, qty).is_err(),
            "multiply_fiat_amount({curr}, {amt}, {qty}) must fail"
        );
    }

    // resolve_charge_with_qty multiplies fiat and sats cleanly and enforces ceiling.
    let r = resolve_charge_with_qty(
        &fixed_qty,
        None,
        None,
        Some("3"),
        Some(&usd_quote()),
        10_000_000,
    )
    .unwrap();
    assert_eq!(r.quantity, 3);
    assert_eq!(r.fiat_amount.as_deref(), Some("59.97"));
    assert_eq!(r.amount_sats, 59_970);

    let sats_qty = PayLink {
        currency: "SATS".into(),
        fixed_amount: Some("5000".into()),
        allow_quantity: true,
        max_quantity: 5,
        max_sats: Some(15_000),
        ..sample_link()
    };
    let rs = resolve_charge_with_qty(&sats_qty, None, None, Some("3"), None, 10_000_000).unwrap();
    assert_eq!(rs.quantity, 3);
    assert_eq!(rs.amount_sats, 15_000);
    // 4 * 5000 = 20,000 exceeds link.max_sats (15,000).
    assert!(resolve_charge_with_qty(&sats_qty, None, None, Some("4"), None, 10_000_000).is_err());

    // Availability, remaining_stock, is_oversold, and effective_max_quantity boundaries.
    let mut stock_link = PayLink {
        fixed_amount: Some("10".into()),
        allow_quantity: true,
        max_quantity: 5,
        stock_limit: Some(3),
        sold_count: 1,
        closes_at: Some(2_000),
        ..sample_link()
    };
    assert!(!stock_link.is_oversold());
    assert_eq!(stock_link.remaining_stock(), Some(2));
    assert_eq!(
        availability(&stock_link, 1_999),
        LinkAvailability::Available { remaining: Some(2) }
    );
    assert_eq!(availability(&stock_link, 2_000), LinkAvailability::Closed);
    assert_eq!(check_availability(&stock_link, 2, 1_999), Ok(()));
    assert_eq!(
        check_availability(&stock_link, 3, 1_999),
        Err(AvailabilityError::InsufficientStock { remaining: 2 })
    );
    assert!(AvailabilityError::InsufficientStock { remaining: 2 }
        .message()
        .contains("Only 2 left"));
    assert!(AvailabilityError::InsufficientStock { remaining: 1 }
        .message()
        .contains("Only 1 left"));
    assert_eq!(
        check_availability(&stock_link, 1, 2_000),
        Err(AvailabilityError::Closed)
    );
    assert!(AvailabilityError::Closed.message().contains("closed"));
    assert_eq!(effective_max_quantity(&stock_link, Some(2)), 2);
    assert_eq!(effective_max_quantity(&stock_link, Some(10)), 5);
    assert_eq!(effective_max_quantity(&stock_link, None), 5);

    stock_link.sold_count = 3;
    assert!(!stock_link.is_oversold());
    assert_eq!(stock_link.remaining_stock(), Some(0));
    assert_eq!(availability(&stock_link, 1_500), LinkAvailability::SoldOut);
    assert_eq!(
        check_availability(&stock_link, 1, 1_500),
        Err(AvailabilityError::SoldOut)
    );
    assert!(AvailabilityError::SoldOut.message().contains("sold out"));

    stock_link.sold_count = 4;
    assert!(stock_link.is_oversold());
    assert_eq!(stock_link.remaining_stock(), Some(0));
    assert_eq!(availability(&stock_link, 1_500), LinkAvailability::SoldOut);
}

#[test]
fn fuzz_multiply_fiat_amount_exactness() {
    use crate::fuzz::{cases, Rng};

    for case in 0..cases(400) {
        let mut rng = Rng::for_case(0xF1A7_0025, case);
        let dollars = rng.below(50_000) as i128;
        let cents = rng.below(100) as i128;
        if dollars == 0 && cents == 0 {
            continue;
        }
        let qty = (rng.below(u64::from(MAX_QUANTITY_HARD_CAP)) as u32) + 1;
        let unit_str = format!("{dollars}.{cents:02}");
        let (out_str, out_val) = multiply_fiat_amount("USD", &unit_str, qty).unwrap();
        let expected_minor = (dollars * 100 + cents) * i128::from(qty);
        let expected_str = format!("{}.{:02}", expected_minor / 100, expected_minor % 100);
        assert_eq!(out_str, expected_str, "case {case}: {unit_str} * {qty}");
        assert!(
            (out_val - (expected_minor as f64) / 100.0).abs() < 1e-9,
            "case {case}: float mismatch"
        );
    }
}

#[test]
fn render_rich_states_quantity_sold_out_closed_and_directory() {
    let mut link = PayLink {
        slug: "zines".into(),
        title: "Bitcoin Zine".into(),
        currency: "USD".into(),
        fixed_amount: Some("12".into()),
        allow_quantity: true,
        max_quantity: 5,
        stock_limit: Some(3),
        sold_count: 1,
        closes_at: Some(2_000),
        ..sample_link()
    };
    let pow = crate::pow::issue("zines", 1_500);

    // Available with 2 left: quantity select capped at 2 (not 5), shows "2 left".
    let html = render_link_html_with_opts(
        "Zine Press",
        None,
        &link,
        RenderLinkOpts {
            now: Some(1_500),
            ..Default::default()
        },
    );
    assert!(html.contains("<select id=\"quantity\" name=\"quantity\">"));
    assert!(html.contains("<option value=\"1\">1</option>"));
    assert!(html.contains("<option value=\"2\">2</option>"));
    assert!(!html.contains("<option value=\"3\">3</option>"));
    assert!(html.contains("2 left"));
    assert!(!html.contains("<style>"));
    assert!(!html.contains("style=\""));

    // Only 1 left shows singular wording.
    link.sold_count = 2;
    let html_one = render_link_html_with_opts(
        "Zine Press",
        None,
        &link,
        RenderLinkOpts {
            now: Some(1_500),
            ..Default::default()
        },
    );
    assert!(html_one.contains("Only 1 left"));
    assert!(!html_one.contains("<option value=\"2\">2</option>"));

    // Sold out suppresses form and PoW script.
    link.sold_count = 3;
    let html_sold = render_link_html_with_opts(
        "Zine Press",
        None,
        &link,
        RenderLinkOpts {
            pow: Some(&pow),
            now: Some(1_500),
            ..Default::default()
        },
    );
    assert!(html_sold.contains("Sold out."));
    assert!(!html_sold.contains("<form"));
    assert!(!html_sold.contains("pay-pow.js"));

    // Directory shows Sold out pill for sold-out link.
    let dir = render_directory_html("Zine Press", None, &[link.clone()], false);
    assert!(dir.contains("<span class=\"pill pill-sold\">Sold out</span>"));

    // Closed state suppresses form and PoW script even if stock remains.
    link.sold_count = 0;
    let html_closed = render_link_html_with_opts(
        "Zine Press",
        None,
        &link,
        RenderLinkOpts {
            pow: Some(&pow),
            now: Some(2_000),
            ..Default::default()
        },
    );
    assert!(html_closed.contains("closed and no longer accepting payments"));
    assert!(!html_closed.contains("<form"));
    assert!(!html_closed.contains("pay-pow.js"));
    assert!(!html_closed.contains("pay-qty.js"));
}

#[tokio::test]
async fn rich_pay_links_db_update_directory_and_atomic_sales() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Micro Store", None)?;
        let first = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "shirt".into(),
                title: "Shirt".into(),
                currency: "USD".into(),
                fixed_amount: Some("25".into()),
                allow_custom: false,
                allow_quantity: true,
                max_quantity: Some(4),
                stock_limit: Some(5),
                closes_at: Some(2_000_000_000),
                show_in_directory: true,
                hide_when_sold_out: true,
                sort_order: 20,
                ..Default::default()
            },
            1_700_000_001,
        )?;
        let featured = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "sticker".into(),
                title: "Sticker".into(),
                currency: "SATS".into(),
                fixed_amount: Some("2000".into()),
                allow_custom: false,
                sort_order: -5,
                ..Default::default()
            },
            1_700_000_002,
        )?;
        let unlisted = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "vip-link".into(),
                title: "VIP".into(),
                currency: "USD".into(),
                allow_custom: true,
                show_in_directory: false,
                sort_order: -10,
                ..Default::default()
            },
            1_700_000_003,
        )?;

        // Public directory excludes show_in_directory=false and sorts by sort_order ASC.
        let pub_list = list_active_public(conn, &s.id)?;
        assert_eq!(pub_list.len(), 2);
        assert_eq!(pub_list[0].slug, "sticker");
        assert_eq!(pub_list[1].slug, "shirt");

        // Admin list includes all 3, sorted by sort_order ASC, created_at DESC.
        let all = list(conn, &s.id)?;
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].slug, "vip-link");
        assert_eq!(all[1].slug, "sticker");
        assert_eq!(all[2].slug, "shirt");

        // Record paid sales atomically and verify stock / oversold detection.
        let meta_q3 = format!(r#"{{"pay_link_id":"{}","pay_link_qty":3}}"#, first.id);
        // Cross-store sale does not affect another store's link.
        assert!(!record_paid_sale(
            conn,
            "st_other",
            &meta_q3,
            1_700_000_009
        )?);
        assert_eq!(get_by_id(conn, &s.id, &first.id)?.unwrap().sold_count, 0);

        assert!(!record_paid_sale(conn, &s.id, &meta_q3, 1_700_000_010)?);
        let after3 = get_by_id(conn, &s.id, &first.id)?.unwrap();
        assert_eq!(after3.sold_count, 3);
        assert!(!after3.is_oversold());
        assert_eq!(after3.remaining_stock(), Some(2));
        assert_eq!(count_oversold(conn, &s.id)?, 0);
        assert!(!is_oversold_by_id(conn, &s.id, &first.id)?);

        // Reaching exact limit (3 + 2 = 5) is sold out, NOT oversold; hide_when_sold_out hides it from /pay.
        let meta_q2 = format!(r#"{{"pay_link_id":"{}","pay_link_qty":2}}"#, first.id);
        assert!(!record_paid_sale(conn, &s.id, &meta_q2, 1_700_000_011)?);
        let after5 = get_by_id(conn, &s.id, &first.id)?.unwrap();
        assert_eq!(after5.sold_count, 5);
        assert!(!after5.is_oversold());
        assert_eq!(list_active_public(conn, &s.id)?.len(), 1);
        assert!(has_any_active_public(conn, &s.id)?);

        // Simultaneous extra unit (5 + 1 = 6 > 5) returns oversold=true.
        let meta_q1 = format!(r#"{{"pay_link_id":"{}","pay_link_qty":1}}"#, first.id);
        assert!(record_paid_sale(conn, &s.id, &meta_q1, 1_700_000_012)?);
        let after6 = get_by_id(conn, &s.id, &first.id)?.unwrap();
        assert_eq!(after6.sold_count, 6);
        assert!(after6.is_oversold());
        assert_eq!(count_oversold(conn, &s.id)?, 1);
        assert!(is_oversold_by_id(conn, &s.id, &first.id)?);

        // Lowering stock_limit to a NEW cap below sold_count=6 is rejected,
        // while keeping the unchanged oversold cap (5) on an unrelated title edit succeeds.
        assert!(update(
            conn,
            &s.id,
            &first.id,
            UpdatePayLink {
                stock_limit: Some(Some(4)),
                ..Default::default()
            },
            1_700_000_015,
        )
        .is_err());
        let still_oversold = update(
            conn,
            &s.id,
            &first.id,
            UpdatePayLink {
                title: Some("Shirt (Temp)".into()),
                stock_limit: Some(Some(5)),
                ..Default::default()
            },
            1_700_000_016,
        )?
        .unwrap();
        assert_eq!(still_oversold.title, "Shirt (Temp)");
        assert_eq!(still_oversold.stock_limit, Some(5));

        // Missing or deleted link IDs are harmless no-ops.
        assert!(!record_paid_sale(conn, &s.id, "{}", 1_700_000_013)?);
        assert!(!record_paid_sale(
            conn,
            &s.id,
            r#"{"pay_link_id":"pl_deleted","pay_link_qty":2}"#,
            1_700_000_013
        )?);

        // Owner PATCH restocks (raises stock_limit to 10), clears closes_at, and preserves sold_count=6.
        let restocked = update(
            conn,
            &s.id,
            &first.id,
            UpdatePayLink {
                title: Some("Shirt (Restocked)".into()),
                stock_limit: Some(Some(10)),
                closes_at: Some(None),
                sort_order: Some(-20),
                ..Default::default()
            },
            1_700_000_020,
        )?
        .unwrap();
        assert_eq!(restocked.title, "Shirt (Restocked)");
        assert_eq!(restocked.stock_limit, Some(10));
        assert_eq!(restocked.sold_count, 6);
        assert!(!restocked.is_oversold());
        assert_eq!(restocked.remaining_stock(), Some(4));
        assert_eq!(restocked.closes_at, None);
        assert_eq!(restocked.sort_order, -20);

        // Now shirt reappears in /pay AND sorts ahead of sticker!
        let pub_after = list_active_public(conn, &s.id)?;
        assert_eq!(pub_after.len(), 2);
        assert_eq!(pub_after[0].slug, "shirt");
        assert_eq!(pub_after[1].slug, "sticker");

        // Enabling allow_quantity on a variable-price link via update is rejected.
        assert!(update(
            conn,
            &s.id,
            &unlisted.id,
            UpdatePayLink {
                allow_quantity: Some(true),
                ..Default::default()
            },
            1_700_000_021
        )
        .is_err());

        // Editing fixed_amount updates a fixed-price/store link's price while preserving sold_count and currency,
        // rejects empty/invalid/out-of-bounds values, and rejects variable-price links.
        let repriced = update(
            conn,
            &s.id,
            &first.id,
            UpdatePayLink {
                fixed_amount: Some("19.50".into()),
                ..Default::default()
            },
            1_700_000_023,
        )?
        .unwrap();
        assert_eq!(repriced.fixed_amount.as_deref(), Some("19.50"));
        assert_eq!(repriced.sold_count, 6);
        assert_eq!(repriced.currency, first.currency);
        // Omitting fixed_amount keeps the updated price intact.
        let kept_price = update(
            conn,
            &s.id,
            &first.id,
            UpdatePayLink {
                description: Some("Updated copy".into()),
                ..Default::default()
            },
            1_700_000_024,
        )?
        .unwrap();
        assert_eq!(kept_price.fixed_amount.as_deref(), Some("19.50"));
        // Empty or comma-containing or zero price is rejected.
        for bad_price in ["", "   ", "0", "-5", "1,500", "abc"] {
            assert!(
                update(
                    conn,
                    &s.id,
                    &first.id,
                    UpdatePayLink {
                        fixed_amount: Some(bad_price.into()),
                        ..Default::default()
                    },
                    1_700_000_025,
                )
                .is_err(),
                "bad price {bad_price:?} must be rejected"
            );
        }
        // Variable-price link refuses fixed_amount edit.
        assert!(update(
            conn,
            &s.id,
            &unlisted.id,
            UpdatePayLink {
                fixed_amount: Some("10".into()),
                ..Default::default()
            },
            1_700_000_025,
        )
        .is_err());
        // SATS fixed-price link enforces min_sats and max_sats bounds on price edits.
        let sats_item = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "sats-sticker".into(),
                title: "Sats Sticker".into(),
                currency: "SATS".into(),
                fixed_amount: Some("5000".into()),
                min_sats: Some(2_000),
                max_sats: Some(50_000),
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            1_700_000_026,
        )?;
        let sats_repriced = update(
            conn,
            &s.id,
            &sats_item.id,
            UpdatePayLink {
                fixed_amount: Some("12000".into()),
                ..Default::default()
            },
            1_700_000_027,
        )?
        .unwrap();
        assert_eq!(sats_repriced.fixed_amount.as_deref(), Some("12000"));
        assert!(update(
            conn,
            &s.id,
            &sats_item.id,
            UpdatePayLink {
                fixed_amount: Some("1500".into()),
                ..Default::default()
            },
            1_700_000_028,
        )
        .is_err());
        assert!(update(
            conn,
            &s.id,
            &sats_item.id,
            UpdatePayLink {
                fixed_amount: Some("60000".into()),
                ..Default::default()
            },
            1_700_000_029,
        )
        .is_err());

        // Empty title via update is rejected; unknown link ID returns None.
        assert!(update(
            conn,
            &s.id,
            &featured.id,
            UpdatePayLink {
                title: Some("   ".into()),
                ..Default::default()
            },
            1_700_000_022
        )
        .is_err());
        assert!(update(
            conn,
            &s.id,
            "pl_missing",
            UpdatePayLink::default(),
            1_700_000_022
        )?
        .is_none());
        Ok(())
    })
    .await
    .unwrap();
}

const TEST_PNG_1X1: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0,
    1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D', b'A', b'T',
    0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0, 0, 0, 0,
    b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
];

#[test]
fn sanitize_item_image_enforces_250kb_and_strips_trailing_bytes() {
    // Valid 1x1 PNG with trailing polyglot garbage passes and strips trailing bytes.
    let mut with_tail = TEST_PNG_1X1.to_vec();
    with_tail.extend_from_slice(b"<script>alert(1)</script>");
    let img = sanitize_item_image(&with_tail).unwrap();
    assert_eq!(img.mime, "image/png");
    assert_eq!(img.bytes, TEST_PNG_1X1);
    assert_eq!(img.version.len(), 12);
    assert!(img
        .version
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));

    // Empty, SVG, damaged bytes, and >250 KB are all refused.
    assert!(sanitize_item_image(b"").is_err());
    assert!(sanitize_item_image(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
    assert!(sanitize_item_image(&TEST_PNG_1X1[..20]).is_err());
    let mut oversized = TEST_PNG_1X1.to_vec();
    oversized.resize(MAX_IMAGE_BYTES + 1, 0);
    assert!(sanitize_item_image(&oversized).is_err());
}

#[tokio::test]
async fn item_image_db_crud_active_gate_and_cascade_delete() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Photo Shop", None)?;
        let (other, _, _) = store::create(conn, "Other Shop", None)?;
        let link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "mug".into(),
                title: "Coffee Mug".into(),
                currency: "USD".into(),
                fixed_amount: Some("18".into()),
                allow_custom: false,
                ..Default::default()
            },
            1_700_000_000,
        )?;
        assert!(link.image_version.is_none());
        assert!(get_image_by_slug(conn, "mug")?.is_none());

        // Cross-store set_image returns None.
        assert!(set_image(conn, &other.id, &link.id, TEST_PNG_1X1, 1_700_000_001)?.is_none());

        // Upload image populates image_version and serves via get_image_by_slug.
        let updated = set_image(conn, &s.id, &link.id, TEST_PNG_1X1, 1_700_000_002)?.unwrap();
        let ver = updated.image_version.clone().expect("version set");
        let img = get_image_by_slug(conn, "mug")?.expect("image stored");
        assert_eq!(img.mime, "image/png");
        assert_eq!(img.bytes, TEST_PNG_1X1);
        assert_eq!(img.version, ver);

        // Pausing the link hides its public image; resuming brings it back.
        assert!(set_active(conn, &s.id, &link.id, false, 1_700_000_003)?);
        assert!(get_image_by_slug(conn, "mug")?.is_none());
        assert!(set_active(conn, &s.id, &link.id, true, 1_700_000_004)?);
        assert!(get_image_by_slug(conn, "mug")?.is_some());

        // Delete image clears version and BLOB.
        let cleared = delete_image(conn, &s.id, &link.id, 1_700_000_005)?.unwrap();
        assert!(cleared.image_version.is_none());
        assert!(get_image_by_slug(conn, "mug")?.is_none());

        // Re-upload then delete link: ON DELETE CASCADE removes image row.
        assert!(set_image(conn, &s.id, &link.id, TEST_PNG_1X1, 1_700_000_006)?.is_some());
        assert!(delete(conn, &s.id, &link.id)?);
        let remaining: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pay_link_images WHERE link_id = ?1",
            params![link.id],
            |r| r.get(0),
        )?;
        assert_eq!(remaining, 0);
        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn render_hero_photo_live_qty_script_and_storefront_catalog_grid() {
    let mut mug = PayLink {
        slug: "mug".into(),
        title: "Bitcoin Mug".into(),
        description: "Ceramic 12oz".into(),
        currency: "USD".into(),
        fixed_amount: Some("15.50".into()),
        allow_quantity: true,
        max_quantity: 5,
        stock_limit: Some(4),
        sold_count: 1,
        image_version: Some("0123456789ab".into()),
        ..sample_link()
    };
    let html = render_link_html_with_opts(
        "Shop",
        None,
        &mug,
        RenderLinkOpts {
            now: Some(1_700_000_000),
            ..Default::default()
        },
    );
    assert!(
        html.contains("<img class=\"item-hero\" src=\"/pay/mug/image?v=0123456789ab\" alt=\"\">")
    );
    assert!(html.contains("data-unit=\"15.50\" data-currency=\"USD\""));
    assert!(html.contains("id=\"qty-total\""));
    assert!(html.contains("id=\"pay-submit-btn\""));
    let qty_script = format!(
        "<script src=\"/assets/pay-qty.js?v={}\" defer></script>",
        crate::routes::page_assets::pay_qty_js_etag_hex()
    );
    assert!(html.contains(&qty_script));
    assert!(!html.contains("style=\""));
    assert!(!html.contains("<style>"));

    // Non-quantity fixed link does not load pay-qty.js.
    mug.allow_quantity = false;
    let no_qty_html = render_link_html("Shop", None, &mug, false, false, None);
    assert!(!no_qty_html.contains("pay-qty.js"));

    // Storefront grid renders cards, lazy image, price pill, stock pill, and closed pill.
    let closed = PayLink {
        slug: "early-bird".into(),
        title: "Early Bird".into(),
        currency: "SATS".into(),
        fixed_amount: Some("5000".into()),
        closes_at: Some(1_600_000_000),
        image_version: Some("not-valid-hex!".into()),
        ..sample_link()
    };
    let dir = render_directory_html_at(
        "Shop",
        Some("/brand/logo?v=abc123"),
        &[mug.clone(), closed],
        false,
        Some(1_700_000_000),
    );
    assert!(dir.contains("<main class=\"store-main\">"));
    assert!(dir.contains("<div class=\"catalog-grid\">"));
    assert!(dir.contains("<a class=\"catalog-card\" href=\"/pay/mug\">"));
    assert!(dir.contains(
        "<img class=\"card-img\" src=\"/pay/mug/image?v=0123456789ab\" alt=\"\" loading=\"lazy\">"
    ));
    assert!(dir.contains("<span class=\"pill pill-stock\">3 left</span>"));
    assert!(dir.contains("<span class=\"pill pill-muted\">Closed</span>"));
    // Invalid image_version must be ignored (no broken/unsafe <img> rendered).
    assert!(!dir.contains("early-bird/image"));
    assert!(!dir.contains("style=\""));
    assert!(!dir.contains("<script"));
}

#[test]
fn fuzz_render_rich_image_and_directory_xss() {
    use crate::fuzz::{cases, Rng};

    let expected_qty_script = format!(
        "<script src=\"/assets/pay-qty.js?v={}\" defer></script>",
        crate::routes::page_assets::pay_qty_js_etag_hex()
    );
    let payloads = [
        "\" onerror=\"alert(1)",
        "javascript:alert(1)",
        "<script>alert(1)</script>",
        "abc123\" onclick=\"x",
        "0123456789abcdef",
        "../brand/logo",
        "ABC123",
        "",
    ];
    for case in 0..cases(200) {
        let mut rng = Rng::for_case(0x1EA6_E550, case);
        let evil_ver = if rng.below(2) == 0 {
            payloads[rng.below(payloads.len() as u64) as usize].to_string()
        } else {
            String::from_utf8_lossy(&rng.bytes(28)).into_owned()
        };
        let evil_title = String::from_utf8_lossy(&rng.bytes(40)).into_owned();
        let evil_desc = String::from_utf8_lossy(&rng.bytes(60)).into_owned();
        let link = PayLink {
            slug: "coffee-mug".into(),
            title: evil_title,
            description: evil_desc,
            currency: "USD".into(),
            fixed_amount: Some("9.99".into()),
            allow_quantity: true,
            stock_limit: Some(5),
            sold_count: (rng.below(7) as i64),
            image_version: Some(evil_ver),
            ..sample_link()
        };
        let page = render_link_html_with_opts(
            "<img src=x onerror=1>",
            Some("/brand/logo?v=1"),
            &link,
            RenderLinkOpts {
                now: Some(1_700_000_000),
                ..Default::default()
            },
        );
        let dir = render_directory_html_at(
            "<img src=x onerror=1>",
            Some("/brand/logo?v=1"),
            &[link],
            false,
            Some(1_700_000_000),
        );
        for (kind, doc) in [("page", page), ("dir", dir)] {
            let lower = doc.to_ascii_lowercase();
            assert!(
                !lower.contains("<style>"),
                "{kind} case {case}: inline style"
            );
            assert!(
                !lower.contains("style=\""),
                "{kind} case {case}: style attr"
            );
            assert!(
                !lower.contains("src=\"javascript:"),
                "{kind} case {case}: javascript: img src"
            );
            // No unescaped <script tags except our own /assets/pay-qty.js on fixed+qty pages.
            for (idx, _) in lower.match_indices("<script") {
                let tail = &doc[idx..];
                assert!(
                    kind == "page" && tail.starts_with(&expected_qty_script),
                    "{kind} case {case}: unexpected <script tag: {tail:?}"
                );
            }
            // Every <img tag must come exclusively from our safe logo, item-hero, or card-img templates.
            for (idx, _) in lower.match_indices("<img") {
                let tail = &doc[idx..];
                let end = tail.find('>').expect("img tag must close");
                let tag = &tail[..=end];
                let quotes = tag.bytes().filter(|&b| b == b'"').count();
                let ok_logo = tag.starts_with("<img class=\"logo\" src=\"/brand/logo")
                    && tag.ends_with("\" alt=\"\">")
                    && quotes == 6;
                let ok_hero = tag
                    .starts_with("<img class=\"item-hero\" src=\"/pay/coffee-mug/image?v=")
                    && tag.ends_with("\" alt=\"\">")
                    && quotes == 6;
                let ok_card = tag
                    .starts_with("<img class=\"card-img\" src=\"/pay/coffee-mug/image?v=")
                    && tag.ends_with("\" alt=\"\" loading=\"lazy\">")
                    && quotes == 8;
                assert!(
                    ok_logo || ok_hero || ok_card,
                    "{kind} case {case}: unexpected <img>: {tag:?}"
                );
            }
        }
    }
}

fn png_of_exact_size(total_len: usize) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
    // 8 (sig) + 25 (IHDR) + 12 (IDAT framing) + 12 (IEND) = 57 bytes overhead.
    assert!(total_len >= 57);
    let idat_len = total_len - 57;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&TEST_PNG_1X1[..33]); // signature + IHDR
    out.extend_from_slice(&(idat_len as u32).to_be_bytes());
    let idat_start = out.len();
    out.extend_from_slice(b"IDAT");
    out.resize(out.len() + idat_len, 0u8);
    let crc = crc32(&out[idat_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&TEST_PNG_1X1[TEST_PNG_1X1.len() - 12..]); // IEND
    assert_eq!(out.len(), total_len);
    out
}

#[tokio::test]
async fn image_boundaries_tamper_guards_and_admin_image_queries() {
    assert_eq!(MAX_IMAGE_BYTES, 250 * 1024);

    // Exact MAX_IMAGE_BYTES valid PNG succeeds; MAX_IMAGE_BYTES + 1 fails.
    let exact = png_of_exact_size(MAX_IMAGE_BYTES);
    let img_exact = sanitize_item_image(&exact).unwrap();
    assert_eq!(img_exact.mime, "image/png");
    assert_eq!(img_exact.bytes.len(), MAX_IMAGE_BYTES);

    let over = png_of_exact_size(MAX_IMAGE_BYTES + 1);
    assert!(sanitize_item_image(&over).is_err());

    let db = Db::open(":memory:").unwrap();
    db.call(move |conn| {
        let (s, _, _) = store::create(conn, "Boundary Shop", None)?;
        let (other, _, _) = store::create(conn, "Other Shop", None)?;
        let link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "exact-img".into(),
                title: "Exact Img".into(),
                currency: "USD".into(),
                fixed_amount: Some("5".into()),
                allow_custom: false,
                ..Default::default()
            },
            1_700_000_000,
        )?;
        let no_img = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "no-img".into(),
                title: "No Img".into(),
                currency: "USD".into(),
                fixed_amount: Some("5".into()),
                allow_custom: false,
                ..Default::default()
            },
            1_700_000_001,
        )?;

        // store_sanitized_image rejects empty, oversized, and mismatched-mime images.
        let empty_img = PayLinkImage {
            mime: "image/png",
            bytes: vec![],
            version: "000000000000".into(),
        };
        assert!(store_sanitized_image(conn, &s.id, &link.id, &empty_img, 1_700_000_002).is_err());
        let over_img = PayLinkImage {
            mime: "image/png",
            bytes: over.clone(),
            version: "000000000000".into(),
        };
        assert!(store_sanitized_image(conn, &s.id, &link.id, &over_img, 1_700_000_002).is_err());
        let wrong_mime = PayLinkImage {
            mime: "image/jpeg",
            bytes: TEST_PNG_1X1.to_vec(),
            version: "000000000000".into(),
        };
        assert!(store_sanitized_image(conn, &s.id, &link.id, &wrong_mime, 1_700_000_002).is_err());

        // Exact MAX_IMAGE_BYTES stores cleanly and reads back via both public and admin queries.
        let saved = store_sanitized_image(conn, &s.id, &link.id, &img_exact, 1_700_000_003)?
            .expect("stored");
        assert_eq!(
            saved.image_version.as_deref(),
            Some(img_exact.version.as_str())
        );
        assert_eq!(
            get_image_by_slug(conn, "exact-img")?.unwrap().bytes.len(),
            MAX_IMAGE_BYTES
        );
        assert_eq!(
            get_image_by_id(conn, &s.id, &link.id)?.unwrap().bytes.len(),
            MAX_IMAGE_BYTES
        );
        assert!(get_image_by_id(conn, &other.id, &link.id)?.is_none());
        assert!(get_image_by_id(conn, &s.id, &no_img.id)?.is_none());

        // Active photo slug list includes only active links with photos.
        let slugs = list_active_photo_slugs(conn)?;
        assert!(slugs.contains("exact-img"));
        assert!(!slugs.contains("no-img"));

        // Pausing hides from public slug query & active photo slug list, but admin get_image_by_id still serves it.
        assert!(set_active(conn, &s.id, &link.id, false, 1_700_000_004)?);
        assert!(get_image_by_slug(conn, "exact-img")?.is_none());
        assert!(!list_active_photo_slugs(conn)?.contains("exact-img"));
        assert!(get_image_by_id(conn, &s.id, &link.id)?.is_some());
        assert!(set_active(conn, &s.id, &link.id, true, 1_700_000_005)?);

        // Direct SQLite tampering (empty, >MAX_IMAGE_BYTES, or invalid magic bytes) fails closed to None.
        conn.execute(
            "UPDATE pay_link_images SET bytes = ?1 WHERE link_id = ?2",
            params![Vec::<u8>::new(), link.id],
        )?;
        assert!(get_image_by_slug(conn, "exact-img")?.is_none());
        assert!(get_image_by_id(conn, &s.id, &link.id)?.is_none());

        conn.execute(
            "UPDATE pay_link_images SET bytes = ?1 WHERE link_id = ?2",
            params![over, link.id],
        )?;
        assert!(get_image_by_slug(conn, "exact-img")?.is_none());
        assert!(get_image_by_id(conn, &s.id, &link.id)?.is_none());

        conn.execute(
            "UPDATE pay_link_images SET bytes = ?1 WHERE link_id = ?2",
            params![b"<svg></svg>".as_slice(), link.id],
        )?;
        assert!(get_image_by_slug(conn, "exact-img")?.is_none());
        assert!(get_image_by_id(conn, &s.id, &link.id)?.is_none());
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rich_pay_pages_hardening_and_mutant_boundaries() {
    // effective_max_quantity returns 0 when remaining stock is 0 or negative.
    let mut stock_link = sample_link();
    stock_link.max_quantity = 5;
    assert_eq!(effective_max_quantity(&stock_link, Some(0)), 0);
    assert_eq!(effective_max_quantity(&stock_link, Some(-2)), 0);
    assert_eq!(effective_max_quantity(&stock_link, Some(1)), 1);

    // multiply_fiat_amount boundary checks: qty 0, > hard cap, exact MAX_SCALED_FIAT_MINOR, overflow.
    assert!(multiply_fiat_amount("USD", "10.00", 0).is_err());
    assert!(multiply_fiat_amount("USD", "10.00", MAX_QUANTITY_HARD_CAP + 1).is_err());
    assert_eq!(
        multiply_fiat_amount("JPY", "900000000000000", 1).unwrap().0,
        "900000000000000"
    );
    assert!(multiply_fiat_amount("JPY", "900000000000001", 1).is_err());
    assert_eq!(
        multiply_fiat_amount("USD", "9000000000000.00", 1)
            .unwrap()
            .0,
        "9000000000000.00"
    );
    assert!(multiply_fiat_amount("USD", "9000000000000.01", 1).is_err());
    assert_eq!(multiply_fiat_amount("USD", "1.5", 3).unwrap().0, "4.50");

    // JPY leading-zero normalization in format_fiat_amount.
    assert_eq!(format_fiat_amount("JPY", "00500"), "500");
    assert_eq!(format_fiat_amount("JPY", "000"), "0");

    // Single-item directory uses compact <main>, 2+ items uses <main class="store-main">.
    let one = PayLink {
        slug: "one".into(),
        title: "One".into(),
        currency: "USD".into(),
        fixed_amount: Some("5".into()),
        ..sample_link()
    };
    let dir_one =
        render_directory_html_at("Shop", None, std::slice::from_ref(&one), false, Some(100));
    assert!(dir_one.contains("<main>\n"));
    assert!(!dir_one.contains("store-main"));
    let dir_two = render_directory_html_at("Shop", None, &[one.clone(), one], false, Some(100));
    assert!(dir_two.contains("<main class=\"store-main\">"));

    // Paused link with PoW + quantity suppresses both pay-pow.js and pay-qty.js.
    let fixed_qty = PayLink {
        slug: "paused-qty".into(),
        title: "Paused Qty".into(),
        currency: "USD".into(),
        fixed_amount: Some("10".into()),
        allow_quantity: true,
        ..sample_link()
    };
    let pow = crate::pow::issue("paused-qty", 1_700_000_000);
    let paused_html = render_link_html_with_opts(
        "Shop",
        None,
        &fixed_qty,
        RenderLinkOpts {
            paused: true,
            pow: Some(&pow),
            now: Some(1_700_000_000),
            ..Default::default()
        },
    );
    assert!(!paused_html.contains("pay-pow.js"));
    assert!(!paused_html.contains("pay-qty.js"));

    // Variable-price link with stock_limit renders stock-note.
    let var_stock = PayLink {
        slug: "tip-jar".into(),
        title: "Tip Jar".into(),
        currency: "USD".into(),
        fixed_amount: None,
        allow_custom: true,
        stock_limit: Some(5),
        sold_count: 2,
        ..sample_link()
    };
    let var_html = render_link_html_with_opts(
        "Shop",
        None,
        &var_stock,
        RenderLinkOpts {
            now: Some(1_700_000_000),
            ..Default::default()
        },
    );
    assert!(var_html.contains("<div class=\"stock-note\">3 left</div>"));

    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Hardening Shop", None)?;
        // create rejects allow_quantity=true without fixed_amount.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "bad-qty".into(),
                title: "Bad Qty".into(),
                currency: "USD".into(),
                fixed_amount: None,
                allow_custom: true,
                allow_quantity: true,
                ..Default::default()
            },
            1_700_000_000,
        )
        .is_err());

        // create rejects astronomical fiat amount above MAX_SCALED_FIAT_MINOR.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "huge-fiat".into(),
                title: "Huge".into(),
                currency: "USD".into(),
                fixed_amount: Some("9999999999999.00".into()),
                allow_custom: false,
                ..Default::default()
            },
            1_700_000_000,
        )
        .is_err());

        // Round-trip row_to_link booleans (show_in_directory=false, hide_when_sold_out=true).
        let fixed = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "toggle-qty".into(),
                title: "Toggle Qty".into(),
                currency: "USD".into(),
                fixed_amount: Some("12.00".into()),
                allow_custom: false,
                allow_quantity: false,
                show_in_directory: false,
                hide_when_sold_out: true,
                ..Default::default()
            },
            1_700_000_000,
        )?;
        let loaded = get_by_id(conn, &s.id, &fixed.id)?.unwrap();
        assert!(!loaded.show_in_directory);
        assert!(loaded.hide_when_sold_out);
        assert!(!loaded.allow_quantity);

        // update allows toggling allow_quantity=true on a fixed-price link, and back to false.
        let qty_on = update(
            conn,
            &s.id,
            &fixed.id,
            UpdatePayLink {
                allow_quantity: Some(true),
                max_quantity: Some(7),
                ..Default::default()
            },
            1_700_000_001,
        )?
        .unwrap();
        assert!(qty_on.allow_quantity);
        assert_eq!(qty_on.max_quantity, 7);

        let qty_off = update(
            conn,
            &s.id,
            &fixed.id,
            UpdatePayLink {
                allow_quantity: Some(false),
                ..Default::default()
            },
            1_700_000_002,
        )?
        .unwrap();
        assert!(!qty_off.allow_quantity);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn buyer_contact_validation_encryption_purge_and_html_rendering() {
    // 1. Validation: off discards any values; required demands at least one valid field.
    assert_eq!(
        validate_buyer_contact(false, Some("alice@example.com"), Some("@alice")).unwrap(),
        None
    );
    assert!(validate_buyer_contact(true, None, None).is_err());
    assert!(validate_buyer_contact(true, Some("   "), Some("")).is_err());

    // Valid email alone, handle alone (X @handle or Nostr npub1), and both together.
    let c_email = validate_buyer_contact(true, Some(" Alice+Shop@Example.COM "), None)
        .unwrap()
        .unwrap();
    assert_eq!(c_email.email.as_deref(), Some("Alice+Shop@example.com"));
    assert_eq!(c_email.handle, None);

    let c_x = validate_buyer_contact(true, None, Some("@satoshi_btc"))
        .unwrap()
        .unwrap();
    assert_eq!(c_x.email, None);
    assert_eq!(c_x.handle.as_deref(), Some("@satoshi_btc"));

    let c_x_max = validate_buyer_contact(true, None, Some("@FifteenChars_01"))
        .unwrap()
        .unwrap();
    assert_eq!(c_x_max.handle.as_deref(), Some("@FifteenChars_01"));

    // Valid NIP-19 Bech32 Nostr npub (case-insensitive normalized to lowercase).
    let valid_npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
    let c_npub = validate_buyer_contact(true, None, Some(&valid_npub.to_uppercase()))
        .unwrap()
        .unwrap();
    assert_eq!(c_npub.handle.as_deref(), Some(valid_npub));

    let c_both = validate_buyer_contact(true, Some("bob@shop.org"), Some("@bob"))
        .unwrap()
        .unwrap();
    assert_eq!(c_both.email.as_deref(), Some("bob@shop.org"));
    assert_eq!(c_both.handle.as_deref(), Some("@bob"));

    // Invalid emails & handles rejected.
    for bad_email in [
        "not-an-email",
        "@example.com",
        "alice@",
        "alice@localhost",
        "alice@bad..com",
        "alice@bad.1",
        "a b@example.com",
        ".alice@example.com",
        "alice.@example.com",
        "a..b@example.com",
        "alice@a@b.com",
        "alice@example.com\n",
        "<script>@example.com",
    ] {
        assert!(
            validate_contact_email(bad_email).is_err(),
            "bad email must fail: {bad_email:?}"
        );
    }
    for bad_handle in [
        "@",
        "satoshi",           // missing leading @
        "@sixteen_chars_16", // > 15 chars after @
        "@bad-dash",         // hyphens not allowed in X handles
        "@bad.dot",          // dots not allowed in X handles
        "...",
        "npub1short",
        "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6wq", // 1-char checksum typo
        "npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqplkg8xt", // valid checksum, non-zero BIP-173 4-bit padding
        &format!("npub1{}", "b".repeat(58)),                               // 'b' is invalid bech32
        "bad handle",
        "alice@example.com", // email belongs in the email box, not the npub/X box
        "a@b@c.com",
        "<script>",
        "a\nb",
    ] {
        assert!(
            validate_contact_handle(bad_handle).is_err(),
            "bad handle must fail: {bad_handle:?}"
        );
    }
    // Invalid handle fails even when email is valid (and vice versa).
    assert!(validate_buyer_contact(true, Some("ok@example.com"), Some("bad handle")).is_err());
    assert!(validate_buyer_contact(true, Some("not-an-email"), Some("@ok")).is_err());

    // 2. HTML rendering: contact fieldset appears only when require_contact=true and escapes values.
    let mut link = sample_link();
    link.fixed_amount = Some("10".into());
    let html_off = render_link_html_with_opts(
        "Shop",
        None,
        &link,
        RenderLinkOpts {
            now: Some(1_700_000_000),
            ..Default::default()
        },
    );
    assert!(!html_off.contains("contact_email"));
    assert!(!html_off.contains("contact_handle"));

    link.require_contact = true;
    let html_on = render_link_html_with_opts(
        "Shop",
        None,
        &link,
        RenderLinkOpts {
            now: Some(1_700_000_000),
            contact_email: Some("a\" onclick=\"x@example.com"),
            contact_handle: Some("@<script>"),
            ..Default::default()
        },
    );
    assert!(html_on.contains("name=\"contact_email\""));
    assert!(html_on.contains("name=\"contact_handle\""));
    assert!(html_on.contains("a&quot; onclick=&quot;x@example.com"));
    assert!(html_on.contains("@&lt;script&gt;"));
    assert!(!html_on.contains("<script"));
    assert!(!html_on.contains("style=\""));

    // 3. Encrypted storage, AAD binding, batch read, clear, and unpaid expiry purge.
    let db = Db::open(":memory:").unwrap();
    db.call(move |conn| {
        let (s, _, _) = store::create(conn, "Contact Shop", None)?;
        let (other, _, _) = store::create(conn, "Other Shop", None)?;
        let now = 1_700_000_000i64;
        let pl = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "book".into(),
                title: "Book".into(),
                currency: "USD".into(),
                fixed_amount: Some("15".into()),
                allow_custom: false,
                require_contact: true,
                ..Default::default()
            },
            now,
        )?;
        assert!(pl.require_contact);
        let toggled = update(
            conn,
            &s.id,
            &pl.id,
            UpdatePayLink {
                require_contact: Some(false),
                ..Default::default()
            },
            now + 1,
        )?
        .unwrap();
        assert!(!toggled.require_contact);

        let insert_inv = |id: &str, status: &str, paid_sats: i64, expires_at: i64| -> Result<(), AppError> {
            conn.execute(
                "INSERT INTO invoices
                    (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                     expires_at, created_at, source, metadata_json)
                 VALUES (?1, ?2, ?3, 5000, ?4, ?5, '', ?6, ?7, 'pay_link', '{}')",
                params![id, s.id, status, paid_sats, format!("ark1_{id}"), expires_at, now],
            )?;
            Ok(())
        };
        let late_win = crate::credit_rule::LATE_FULL_PAYMENT_SECS;
        insert_inv("inv_paid", "paid", 5000, now - late_win - 60)?;
        insert_inv("inv_exp_recent", "expired", 0, now - 60)?;
        insert_inv("inv_exp_old", "expired", 0, now - late_win - 1)?;
        insert_inv("inv_exp_skipped", "expired", 0, now - late_win - 2)?;
        insert_inv("inv_exp_late_alert", "expired", 0, now - late_win - 10)?;
        insert_inv("inv_cancelled_recent", "cancelled", 0, now + 600)?;
        insert_inv("inv_cancelled_old", "cancelled", 0, now - late_win - 1)?;

        // Open unmatched alert protects inv_exp_late_alert until handled.
        conn.execute(
            "INSERT INTO unmatched_payments
                (id, address, invoice_id, rail, amount_sats, vtxo_id, reason, detected_at, created_at)
             VALUES ('u_late', 'ark1_inv_exp_late_alert', 'inv_exp_late_alert', 'ark', 5000, 'v_1', 'invoice_expired', ?1, ?1)",
            params![now],
        )?;

        for id in [
            "inv_paid",
            "inv_exp_recent",
            "inv_exp_old",
            "inv_exp_skipped",
            "inv_exp_late_alert",
            "inv_cancelled_recent",
            "inv_cancelled_old",
        ] {
            store_invoice_contact(conn, &s.id, id, &c_both, now)?;
        }

        // Stored ciphertext is encrypted (never plaintext email/handle).
        let raw_enc: String = conn.query_row(
            "SELECT contact_enc FROM invoice_contacts WHERE invoice_id = 'inv_paid'",
            [],
            |r| r.get(0),
        )?;
        assert!(raw_enc.starts_with(crate::secrets::PREFIX));
        assert!(!raw_enc.contains("bob@shop.org"));
        assert!(!raw_enc.contains("@bob"));

        // Owner reads decrypted contact; other store gets None.
        assert_eq!(get_invoice_contact(conn, &s.id, "inv_paid")?, Some(c_both.clone()));
        assert_eq!(get_invoice_contact(conn, &other.id, "inv_paid")?, None);

        // Transplanting ciphertext onto another invoice fails AEAD AAD verification cleanly.
        conn.execute(
            "UPDATE invoice_contacts SET contact_enc = ?1 WHERE invoice_id = 'inv_exp_recent'",
            params![raw_enc],
        )?;
        assert_eq!(get_invoice_contact(conn, &s.id, "inv_exp_recent")?, None);
        store_invoice_contact(conn, &s.id, "inv_exp_recent", &c_email, now)?;

        // Unpaid expiry purge removes inv_exp_old and inv_cancelled_old ONLY
        // (preserving inv_cancelled_recent during the 3h grace window and
        // preserving inv_exp_skipped when its address is in skip_addresses).
        let mut skip = std::collections::HashSet::new();
        skip.insert("ark1_inv_exp_skipped".to_string());
        let purged = purge_expired_unpaid_contacts_excluding(conn, now, &skip)?;
        assert_eq!(purged, 2);
        let batch = get_invoice_contacts_for_invoices(
            conn,
            &s.id,
            &[
                "inv_paid".into(),
                "inv_exp_recent".into(),
                "inv_exp_old".into(),
                "inv_exp_skipped".into(),
                "inv_exp_late_alert".into(),
                "inv_cancelled_recent".into(),
                "inv_cancelled_old".into(),
            ],
        )?;
        assert_eq!(batch.get("inv_paid"), Some(&c_both));
        assert_eq!(batch.get("inv_exp_recent"), Some(&c_email));
        assert!(!batch.contains_key("inv_exp_old"));
        assert_eq!(batch.get("inv_exp_skipped"), Some(&c_both));
        assert_eq!(batch.get("inv_exp_late_alert"), Some(&c_both));
        assert_eq!(batch.get("inv_cancelled_recent"), Some(&c_both));
        assert!(!batch.contains_key("inv_cancelled_old"));

        // Once no longer skipped, inv_exp_skipped is purged via the fast EXISTS path.
        assert_eq!(purge_expired_unpaid_contacts(conn, now)?, 1);
        assert_eq!(get_invoice_contact(conn, &s.id, "inv_exp_skipped")?, None);

        // Manual clear deletes contact for the owner only.
        assert!(!clear_invoice_contact(conn, &other.id, "inv_paid")?);
        assert!(clear_invoice_contact(conn, &s.id, "inv_paid")?);
        assert!(!clear_invoice_contact(conn, &s.id, "inv_paid")?);
        assert_eq!(get_invoice_contact(conn, &s.id, "inv_paid")?, None);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn store_item_orders_tracking_handle_reopen_and_kind_validation() {
    assert_eq!(validate_kind("").unwrap(), KIND_SIMPLE);
    assert_eq!(validate_kind("SIMPLE").unwrap(), KIND_SIMPLE);
    assert_eq!(validate_kind(" Store ").unwrap(), KIND_STORE);
    assert!(validate_kind("shop").is_err());

    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Store Orders Shop", None)?;
        let (other, _, _) = store::create(conn, "Other Store", None)?;
        let now = 1_700_000_000i64;

        let simple = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "tip".into(),
                title: "Tip Jar".into(),
                currency: "USD".into(),
                presets: vec!["5".into()],
                allow_custom: true,
                kind: KIND_SIMPLE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(simple.kind, KIND_SIMPLE);
        assert!(!simple.is_store_item());

        let item = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "hat".into(),
                title: "Bitcoin Hat".into(),
                currency: "USD".into(),
                fixed_amount: Some("25".into()),
                allow_custom: false,
                allow_quantity: true,
                max_quantity: Some(5),
                stock_limit: Some(3),
                require_contact: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(item.kind, KIND_STORE);
        assert!(item.is_store_item());

        // Creating with store features auto-promotes kind to "store", and PATCH rejects
        // downgrading to "simple" while store features remain enabled.
        let auto_store = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "auto-store".into(),
                title: "Auto Store".into(),
                currency: "USD".into(),
                fixed_amount: Some("10".into()),
                allow_custom: false,
                require_contact: true,
                kind: KIND_SIMPLE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(auto_store.kind, KIND_STORE);
        assert!(update(
            conn,
            &s.id,
            &auto_store.id,
            UpdatePayLink {
                kind: Some(KIND_SIMPLE.into()),
                ..Default::default()
            },
            now + 1,
        )
        .is_err());
        let downgraded = update(
            conn,
            &s.id,
            &auto_store.id,
            UpdatePayLink {
                kind: Some(KIND_SIMPLE.into()),
                require_contact: Some(false),
                ..Default::default()
            },
            now + 2,
        )?
        .unwrap();
        assert_eq!(downgraded.kind, KIND_SIMPLE);
        assert!(!downgraded.is_store_item());

        // Paying a simple Pay Page does NOT create an order to fulfill.
        let meta_simple = format!(
            r#"{{"pay_link_id":"{}","pay_link_slug":"tip","pay_link_title":"Tip Jar","pay_link_qty":1}}"#,
            simple.id
        );
        conn.execute(
            "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
             VALUES ('inv_tip', ?1, 'paid', 5000, 5000, 'ark1_tip', '', ?2, ?3, ?3, 'pay_link', ?4, 'Tip Jar')",
            params![s.id, now + 600, now, meta_simple],
        )?;
        let out_simple = record_paid_sale_and_order(conn, &s.id, "inv_tip", &meta_simple, now)?;
        assert!(!out_simple.order_tracked);
        assert!(!out_simple.oversold);
        assert_eq!(count_open_orders(conn, &s.id)?, 0);

        // Paying a Store item Pay Page DOES create an open order and tracks contact/note.
        let meta_store = format!(
            r#"{{"pay_link_id":"{}","pay_link_slug":"hat","pay_link_title":"Bitcoin Hat","pay_link_qty":2}}"#,
            item.id
        );
        conn.execute(
            "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
             VALUES ('inv_hat', ?1, 'paid', 50000, 50000, 'USD', '50.00', 'ark1_hat', '', ?2, ?3, ?3, 'pay_link', ?4, 'Blue size L')",
            params![s.id, now + 600, now, meta_store],
        )?;
        let contact = BuyerContact {
            email: Some("buyer@example.com".into()),
            handle: Some("@hatbuyer".into()),
        };
        store_invoice_contact(conn, &s.id, "inv_hat", &contact, now)?;
        let out_store = record_paid_sale_and_order(conn, &s.id, "inv_hat", &meta_store, now)?;
        assert!(out_store.order_tracked);
        assert!(!out_store.oversold);
        assert_eq!(count_open_orders(conn, &s.id)?, 1);

        let orders = list_orders(conn, &s.id, 50)?;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].invoice_id, "inv_hat");
        assert_eq!(orders[0].pay_link_title, "Bitcoin Hat");
        assert_eq!(orders[0].quantity, 2);
        assert_eq!(orders[0].note.as_deref(), Some("Blue size L"));
        assert_eq!(orders[0].buyer_contact.as_ref(), Some(&contact));
        assert!(orders[0].handled_at.is_none());

        // Other store cannot handle it; owning store can mark processed and reopen.
        assert!(!set_order_handled(conn, &other.id, "inv_hat", true, now + 10)?);
        assert!(set_order_handled(conn, &s.id, "inv_hat", true, now + 10)?);
        assert_eq!(count_open_orders(conn, &s.id)?, 0);
        assert!(list_orders(conn, &s.id, 50)?[0].handled_at.is_some());

        assert!(set_order_handled(conn, &s.id, "inv_hat", false, now + 20)?);
        assert_eq!(count_open_orders(conn, &s.id)?, 1);
        assert!(list_orders(conn, &s.id, 50)?[0].handled_at.is_none());
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn export_orders_csv_exports_all_and_open_orders_safely() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let now = 1_770_000_000i64;
        let (s, _, _) = store::create(conn, "Store A", None)?;
        let (other, _, _) = store::create(conn, "Store B", None)?;
        let item = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "sticker".into(),
                title: "Sticker, \"Limited\"".into(),
                currency: "USD".into(),
                fixed_amount: Some("25".into()),
                allow_custom: false,
                allow_note: true,
                allow_quantity: true,
                max_quantity: Some(5),
                stock_limit: Some(10),
                require_contact: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;

        // Open order with formula-like note & X @handle plus a receipt reference.
        let meta1 = format!(
            r#"{{"pay_link_id":"{}","pay_link_slug":"sticker","pay_link_title":"Sticker, \"Limited\"","pay_link_qty":2}}"#,
            item.id
        );
        conn.execute(
            "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
             VALUES ('inv_csv_open', ?1, 'overpaid', 50000, 52000, 'USD', '50.00', 'ark_csv_1', '', ?2, ?3, ?3, 'pay_link', ?4, '=CMD()')",
            params![s.id, now + 600, now, meta1],
        )?;
        store_invoice_contact(
            conn,
            &s.id,
            "inv_csv_open",
            &BuyerContact {
                email: Some("alice@example.com".into()),
                handle: Some("@alice_btc".into()),
            },
            now,
        )?;
        conn.execute(
            "INSERT INTO buyer_receipts (id, invoice_id, token_hash, token_enc, created_at)
             VALUES ('br_1234abcd9999', 'inv_csv_open', 'hash_csv_1', 'enc_csv_1', ?1)",
            params![now],
        )?;
        record_paid_sale_and_order(conn, &s.id, "inv_csv_open", &meta1, now)?;

        // Processed order whose contact was cleared and whose note is just the default label.
        let meta2 = format!(
            r#"{{"pay_link_id":"{}","pay_link_slug":"sticker","pay_link_title":"Sticker, \"Limited\"","pay_link_qty":1}}"#,
            item.id
        );
        conn.execute(
            "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
             VALUES ('inv_csv_done', ?1, 'paid', 25000, 25000, 'USD', '25.00', 'ark_csv_2', '', ?2, ?3, ?3, 'pay_link', ?4, 'Sticker, \"Limited\"')",
            params![s.id, now + 600, now - 60, meta2],
        )?;
        record_paid_sale_and_order(conn, &s.id, "inv_csv_done", &meta2, now - 60)?;
        set_order_handled(conn, &s.id, "inv_csv_done", true, now + 5)?;

        // All orders CSV: BOM + header + open order first + processed order second.
        let csv_all = export_orders_csv(conn, &s.id, false)?;
        assert!(csv_all.starts_with('\u{feff}'));
        let lines: Vec<&str> = csv_all.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(lines.len(), 4); // header + 2 rows + trailing empty after final CRLF
        assert_eq!(
            lines[0],
            "receipt_ref,fulfillment_status,paid_at,processed_at,item_title,item_slug,quantity,payment_status,paid_sats,expected_sats,fiat_currency,fiat_amount,buyer_email,buyer_contact_handle,note,invoice_id,shipping_amount,answers"
        );
        assert!(lines[1].starts_with("RCPT-1234ABCD,open,"));
        assert!(lines[1].contains("\"Sticker, \"\"Limited\"\"\",sticker,2,overpaid,52000,50000,USD,50.00,alice@example.com,'@alice_btc,'=CMD(),inv_csv_open,"));
        assert!(lines[2].starts_with(",processed,"));
        assert!(lines[2].ends_with(",,,inv_csv_done,,"));

        // Open-only CSV excludes processed orders.
        let csv_open = export_orders_csv(conn, &s.id, true)?;
        let open_lines: Vec<&str> = csv_open.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(open_lines.len(), 3); // header + 1 open row + trailing empty
        assert!(open_lines[1].contains("inv_csv_open"));
        assert!(!csv_open.contains("inv_csv_done"));

        // Store isolation: another store exports header-only.
        let csv_other = export_orders_csv(conn, &other.id, false)?;
        let other_lines: Vec<&str> = csv_other.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(other_lines.len(), 2);
        assert!(!csv_other.contains("inv_csv_open"));
        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn contact_handle_normalizes_nostr_uri_x_urls_and_guides_nprofile() {
    // Known-valid NIP-19 npub test vector.
    let npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
    assert_eq!(
        validate_contact_handle(&format!("nostr:{npub}")).unwrap(),
        npub
    );
    assert_eq!(
        validate_contact_handle(&format!("NOSTR:{npub}")).unwrap(),
        npub
    );
    let nprofile_err = validate_contact_handle("nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p")
        .unwrap_err()
        .to_string();
    assert!(
        nprofile_err.contains("npub1") && nprofile_err.contains("White Noise"),
        "unexpected nprofile error: {nprofile_err}"
    );
    assert_eq!(
        validate_contact_handle("https://x.com/Satoshi_BTC?s=20").unwrap(),
        "@Satoshi_BTC"
    );
    assert_eq!(
        validate_contact_handle("Https://mobile.x.com/Satoshi_BTC/").unwrap(),
        "@Satoshi_BTC"
    );
    assert_eq!(
        validate_contact_handle("https://mobile.twitter.com/alice").unwrap(),
        "@alice"
    );
    assert_eq!(
        validate_contact_handle("https://www.twitter.com/alice/").unwrap(),
        "@alice"
    );
    assert!(validate_contact_handle("https://x.com/alice/status/123").is_err());
    assert_eq!(
        validate_contact_email("buyer@shop.xn--p1ai").unwrap(),
        "buyer@shop.xn--p1ai"
    );
}

#[test]
fn customer_ux_sats_qty_cap_sticky_fields_and_storefront_links() {
    let mut link = PayLink {
        id: "pl_ux".into(),
        store_id: "st_1".into(),
        slug: "zine".into(),
        title: "Bitcoin Zine".into(),
        description: "Issue 1".into(),
        currency: "SATS".into(),
        fixed_amount: Some("50000".into()),
        presets: vec![],
        allow_custom: false,
        min_sats: 1000,
        max_sats: Some(150_000),
        allow_note: true,
        return_url: None,
        active: true,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
        allow_quantity: true,
        max_quantity: 10,
        stock_limit: Some(8),
        sold_count: 0,
        closes_at: None,
        show_in_directory: true,
        hide_when_sold_out: false,
        sort_order: 0,
        image_version: None,
        image_versions: Vec::new(),
        require_contact: true,
        kind: KIND_STORE.into(),
        shipping_amount: None,
        shipping_note: None,
        custom_questions: Vec::new(),
        opens_at: None,
        allow_waitlist: false,
        waitlist_count: 0,
    };
    // Capped by max_sats / unit_sats = 150_000 / 50_000 = 3, and further by server_max_sats = 100_000 -> 2.
    assert_eq!(effective_max_quantity(&link, Some(8)), 3);
    assert_eq!(
        effective_max_quantity_with_cap(&link, Some(8), Some(100_000)),
        2
    );

    let pow_c = crate::pow::issue(&link.slug, 1_700_000_000);
    let html = render_link_html_with_opts(
        "Test Store",
        None,
        &link,
        RenderLinkOpts {
            error_msg: Some("Please check your contact."),
            pow: Some(&pow_c),
            note: Some("Blue cover"),
            quantity: Some(2),
            storefront_href: Some("/pay"),
            ..Default::default()
        },
    );
    assert!(html.contains("viewport-fit=cover"));
    assert!(html.contains("name=\"color-scheme\" content=\"light dark\""));
    assert!(html.contains("href=\"/pay\">← All items</a>"));
    assert!(html.contains("value=\"Blue cover\""));
    assert!(html.contains("<option value=\"2\" selected>2</option>"));
    assert!(!html.contains("<option value=\"4\""));
    assert!(html.contains("name=\"pow_challenge\""));
    assert!(html.contains("autocomplete=\"off\""));
    assert!(html.contains("autocapitalize=\"none\" autocorrect=\"off\" spellcheck=\"false\""));
    // Neutral SSR button copy when quantity selector is visible, disabled until PoW finishes.
    assert!(
        html.contains("id=\"pay-submit-btn\" type=\"submit\" disabled>Pay with Bitcoin</button>")
    );
    // Price box & quantity appear before contact fields.
    let pos_amt = html.find("class=\"amt-box\"").unwrap();
    let pos_qty = html.find("id=\"quantity\"").unwrap();
    let pos_contact = html.find("class=\"contact-box\"").unwrap();
    assert!(pos_amt < pos_qty && pos_qty < pos_contact);
    // Honest contact-aware footer.
    assert!(html.contains("Contact info is used only to fulfill your order."));

    // When only 1 unit remains, collapse the quantity dropdown and show fixed price on button.
    link.stock_limit = Some(1);
    let one_left_html =
        render_link_html_with_opts("Test Store", None, &link, RenderLinkOpts::default());
    assert!(!one_left_html.contains("id=\"quantity\""));
    assert!(one_left_html.contains("Pay 50,000 sats with Bitcoin"));

    // Sold-out item offers link back to storefront when other active items exist, with role="alert".
    link.sold_count = 1;
    let sold_out_html = render_link_html_with_opts(
        "Test Store",
        None,
        &link,
        RenderLinkOpts {
            storefront_href: Some("/pay"),
            ..Default::default()
        },
    );
    assert!(sold_out_html.contains("Browse available items"));
    assert!(sold_out_html.contains("<div class=\"err\" role=\"alert\">Sold out."));

    // Presets-only with note/contact renders selectable radio pills + sticky preset + primary submit (no sr-only loop).
    let presets_only = PayLink {
        fixed_amount: None,
        presets: vec!["5".into(), "10".into()],
        allow_custom: false,
        currency: "USD".into(),
        require_contact: true,
        allow_note: true,
        stock_limit: None,
        sold_count: 0,
        ..link.clone()
    };
    let p_html = render_link_html_with_opts(
        "Test Store",
        None,
        &presets_only,
        RenderLinkOpts {
            preset: Some("10"),
            ..Default::default()
        },
    );
    assert!(!p_html.contains("class=\"sr-only\""));
    assert!(p_html.contains("<input type=\"radio\" name=\"preset\" value=\"10\" checked>"));
    assert!(p_html.contains("Continue to Bitcoin checkout</button>"));

    // Presets + custom keeps the sr-only default submit button first and prompts contact-first when required.
    let presets_and_custom = PayLink {
        allow_custom: true,
        ..presets_only.clone()
    };
    let pc_html = render_link_html_with_opts(
        "Test Store",
        None,
        &presets_and_custom,
        RenderLinkOpts::default(),
    );
    assert!(pc_html.contains("class=\"sr-only\" type=\"submit\""));
    assert!(pc_html.contains("Fill in your contact above, then tap an amount to pay"));
    let presets_no_contact = PayLink {
        require_contact: false,
        ..presets_and_custom.clone()
    };
    let pc_nc_html = render_link_html_with_opts(
        "Test Store",
        None,
        &presets_no_contact,
        RenderLinkOpts::default(),
    );
    assert!(pc_nc_html.contains("Pick an amount"));
    assert!(!pc_nc_html.contains("Fill in your contact above"));

    // Custom-only JPY uses inputmode="numeric" and drops "Or "; SATS placeholder respects min_sats.
    let custom_jpy = PayLink {
        fixed_amount: None,
        presets: vec![],
        allow_custom: true,
        currency: "JPY".into(),
        require_contact: false,
        stock_limit: None,
        sold_count: 0,
        ..link.clone()
    };
    let c_html = render_link_html_with_opts(
        "Test Store",
        None,
        &custom_jpy,
        RenderLinkOpts {
            amount: Some("1500"),
            ..Default::default()
        },
    );
    assert!(c_html.contains("Enter an amount (JPY)"));
    assert!(!c_html.contains("Or enter an amount"));
    assert!(c_html.contains("inputmode=\"numeric\""));
    assert!(c_html.contains("value=\"1500\""));

    let custom_sats_high_min = PayLink {
        currency: "SATS".into(),
        min_sats: 12_000,
        ..custom_jpy
    };
    let s_html = render_link_html_with_opts(
        "Test Store",
        None,
        &custom_sats_high_min,
        RenderLinkOpts::default(),
    );
    assert!(s_html.contains("placeholder=\"12000\""));

    // Paused storefront directory renders top paused alert & clean empty-state copy.
    let dir_paused =
        render_directory_html_with_opts("Test Store", None, &[], false, true, Some(1_700_000_000));
    assert!(dir_paused.contains("Payments are paused right now."));
    assert!(dir_paused.contains("No items are available right now."));
    assert!(!dir_paused.contains("100 million sats = 1 bitcoin"));

    // Sats-only storefront directory shows a beginner-friendly sats explanation; mixed/fiat does not.
    let sats_item = PayLink {
        sold_count: 0,
        stock_limit: None,
        currency: "SATS".into(),
        ..link.clone()
    };
    let dir_sats = render_directory_html_with_opts(
        "Test Store",
        None,
        std::slice::from_ref(&sats_item),
        false,
        false,
        Some(1_700_000_000),
    );
    assert!(dir_sats
        .contains("Prices are in sats (100 million sats = 1 bitcoin), paid via Lightning or Ark."));
    let usd_item = PayLink {
        id: "pl_usd".into(),
        slug: "usd-item".into(),
        currency: "USD".into(),
        fixed_amount: Some("10".into()),
        ..sats_item
    };
    let dir_mixed = render_directory_html_with_opts(
        "Test Store",
        None,
        &[usd_item],
        false,
        false,
        Some(1_700_000_000),
    );
    assert!(!dir_mixed.contains("100 million sats = 1 bitcoin"));
}

#[test]
fn cart_slug_reserved_spec_parsing_and_formatting() {
    assert!(validate_slug("cart").is_err());
    assert!(validate_slug("CART").is_err());

    assert_eq!(parse_cart_spec("").unwrap(), Vec::<CartItemInput>::new());
    assert_eq!(parse_cart_spec("   ").unwrap(), Vec::<CartItemInput>::new());

    // Duplicates merge in first-seen order; missing `:qty` defaults to 1.
    let parsed = parse_cart_spec("coffee:2, mug, coffee:3").unwrap();
    assert_eq!(
        parsed,
        vec![
            CartItemInput {
                slug: "coffee".into(),
                quantity: 5
            },
            CartItemInput {
                slug: "mug".into(),
                quantity: 1
            },
        ]
    );
    assert_eq!(
        encode_cart_spec(&[("coffee".into(), 5), ("zero".into(), 0), ("mug".into(), 1)]),
        "coffee:5,mug:1"
    );

    // Reject invalid quantities, reserved slugs, >20 items, >100 units, >2048 bytes.
    assert!(parse_cart_spec("coffee:0").is_err());
    assert!(parse_cart_spec("coffee:51").is_err());
    assert!(parse_cart_spec("coffee:abc").is_err());
    assert!(parse_cart_spec("cart:1").is_err());
    assert!(parse_cart_spec("bad slug:1").is_err());
    assert!(parse_cart_spec("coffee:30,coffee:25").is_err()); // merged 55 > 50
    assert!(parse_cart_spec("a:50,b:50,c:1").is_err()); // 101 > 100 total units
    let too_many_distinct = (1..=21)
        .map(|i| format!("item-{i}:1"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(parse_cart_spec(&too_many_distinct).is_err());
    let too_long = "a:1,".repeat(600);
    assert!(parse_cart_spec(&too_long).is_err());

    // Boundary caps succeed: exactly 20 items & 100 units.
    let exact_20 = (1..=20)
        .map(|i| format!("item-{i}:5"))
        .collect::<Vec<_>>()
        .join(",");
    let ok_20 = parse_cart_spec(&exact_20).unwrap();
    assert_eq!(ok_20.len(), 20);
    assert_eq!(ok_20.iter().map(|i| i.quantity).sum::<u32>(), 100);

    // Summary labels for 0, 2, 4, and 5 items.
    assert_eq!(format_cart_summary(&[]), "Store order");
    let mk_item = |title: &str, quantity: u32| StoredLineItem {
        pay_link_id: None,
        slug: title.to_lowercase(),
        title: title.into(),
        currency: "USD".into(),
        unit_amount: "10.00".into(),
        unit_amount_minor: 1000,
        quantity,
        line_total_display: "USD 10.00".into(),
    };
    assert_eq!(
        format_cart_summary(&[mk_item("Coffee", 2), mk_item("Mug", 1)]),
        "Coffee × 2, Mug"
    );
    assert_eq!(
        format_cart_summary(&[
            mk_item("A", 1),
            mk_item("B", 2),
            mk_item("C", 1),
            mk_item("D", 1),
            mk_item("E", 3),
        ]),
        "A, B × 2, C, +2 more"
    );

    assert_eq!(clean_cart_note(false, Some("hello")), None);
    assert_eq!(clean_cart_note(true, Some("  ")), None);
    assert_eq!(
        clean_cart_note(true, Some("  Leave on porch  ")),
        Some("Leave on porch".into())
    );
}

#[test]
fn resolve_cart_charge_exact_minor_units_and_guards() {
    let mut coffee = sample_link();
    coffee.id = "pl_coffee".into();
    coffee.slug = "coffee".into();
    coffee.title = "Coffee Beans".into();
    coffee.currency = "USD".into();
    coffee.fixed_amount = Some("19.99".into());
    coffee.allow_quantity = true;
    coffee.max_quantity = 10;
    coffee.require_contact = true;
    coffee.allow_note = false;
    coffee.kind = KIND_STORE.into();

    let mut sticker = sample_link();
    sticker.id = "pl_sticker".into();
    sticker.slug = "sticker".into();
    sticker.title = "Sticker".into();
    sticker.currency = "USD".into();
    sticker.fixed_amount = Some("5.01".into());
    sticker.allow_quantity = true;
    sticker.max_quantity = 10;
    sticker.require_contact = false;
    sticker.allow_note = true;
    sticker.kind = KIND_SIMPLE.into();

    // Exact integer minor-unit math: 2 * 19.99 + 3 * 5.01 = 39.98 + 15.03 = USD 55.01.
    // At 100,000 USD/BTC, $55.01 = 55,010 sats (exact).
    let q = usd_quote();
    let res = resolve_cart_charge(&[(&coffee, 2), (&sticker, 3)], Some(&q), 10_000_000).unwrap();
    assert_eq!(res.amount_sats, 55_010);
    assert_eq!(res.currency, "USD");
    assert_eq!(res.fiat_currency.as_deref(), Some("USD"));
    assert_eq!(res.fiat_amount.as_deref(), Some("55.01"));
    assert_eq!(res.total_display, "USD 55.01");
    assert!(res.require_contact);
    assert!(res.allow_note);
    assert!(res.track_order);
    assert_eq!(res.summary_label, "Coffee Beans × 2, Sticker × 3");
    assert_eq!(res.items.len(), 2);
    assert_eq!(res.items[0].line_total_display, "USD 39.98");
    assert_eq!(res.items[1].line_total_display, "USD 15.03");

    // Zero-decimal JPY cart.
    let mut tea = coffee.clone();
    tea.id = "pl_tea".into();
    tea.slug = "tea".into();
    tea.currency = "JPY".into();
    tea.fixed_amount = Some("1500".into());
    let jpy_q = RateQuote {
        currency: "JPY".into(),
        fiat_per_btc: 15_000_000.0,
        source: "test".into(),
        quoted_at: 1_700_000_000,
    };
    let jpy_res = resolve_cart_charge(&[(&tea, 2)], Some(&jpy_q), 10_000_000).unwrap();
    assert_eq!(jpy_res.fiat_amount.as_deref(), Some("3000"));
    assert_eq!(jpy_res.total_display, "JPY 3000");
    assert_eq!(jpy_res.amount_sats, 20_000);

    // SATS cart requires no fiat quote.
    let mut sats_a = coffee.clone();
    sats_a.id = "pl_sa".into();
    sats_a.currency = "SATS".into();
    sats_a.fixed_amount = Some("1200".into());
    let mut sats_b = sticker.clone();
    sats_b.id = "pl_sb".into();
    sats_b.currency = "SATS".into();
    sats_b.fixed_amount = Some("3000".into());
    let sats_res = resolve_cart_charge(&[(&sats_a, 2), (&sats_b, 1)], None, 100_000).unwrap();
    assert_eq!(sats_res.amount_sats, 5_400);
    assert_eq!(sats_res.fiat_currency, None);
    assert_eq!(sats_res.total_display, "5,400 sats");

    // Guard rails: empty, duplicate, mixed currency, non-fixed, qty cap, min/max sats, missing quote.
    assert!(resolve_cart_charge(&[], Some(&q), 10_000_000).is_err());
    assert!(resolve_cart_charge(&[(&coffee, 1), (&coffee, 1)], Some(&q), 10_000_000).is_err());
    assert!(resolve_cart_charge(&[(&coffee, 1), (&tea, 1)], Some(&q), 10_000_000).is_err());
    let mut var_tip = sticker.clone();
    var_tip.fixed_amount = None;
    assert!(resolve_cart_charge(&[(&coffee, 1), (&var_tip, 1)], Some(&q), 10_000_000).is_err());
    let mut single_only = sticker.clone();
    single_only.allow_quantity = false;
    assert!(resolve_cart_charge(&[(&single_only, 2)], Some(&q), 10_000_000).is_err());
    assert!(resolve_cart_charge(&[(&single_only, 1)], Some(&q), 10_000_000).is_ok());
    assert!(resolve_cart_charge(&[(&coffee, 11)], Some(&q), 10_000_000).is_err());
    assert!(resolve_cart_charge(&[(&coffee, 1)], None, 10_000_000).is_err());
    assert!(resolve_cart_charge(&[(&coffee, 1)], Some(&jpy_q), 10_000_000).is_err());
    assert!(resolve_cart_charge(&[(&sats_a, 2)], None, 2_000).is_err()); // > server_max_sats
                                                                         // Per-link max_sats enforced on both SATS and fiat lines.
    let mut sats_capped = sats_a.clone();
    sats_capped.max_sats = Some(2_000);
    assert!(resolve_cart_charge(&[(&sats_capped, 2)], None, 100_000).is_err()); // 2,400 > 2,000
    assert!(resolve_cart_charge(&[(&sats_capped, 1)], None, 100_000).is_ok()); // 1,200 <= 2,000
    let mut fiat_capped = coffee.clone();
    fiat_capped.max_sats = Some(25_000);
    assert!(resolve_cart_charge(&[(&fiat_capped, 2)], Some(&q), 10_000_000).is_err()); // 39,980 > 25,000
    assert!(resolve_cart_charge(&[(&fiat_capped, 1)], Some(&q), 10_000_000).is_ok()); // 19,990 <= 25,000
    sats_a.min_sats = 5_000;
    assert!(resolve_cart_charge(&[(&sats_a, 1)], None, 100_000).is_err()); // < min_sats

    // effective_cart_max_quantity respects stock, allow_quantity, server_max_sats, and closed/sold-out.
    let mut capped = sats_a.clone();
    capped.fixed_amount = Some("1000".into());
    capped.allow_quantity = true;
    capped.max_quantity = 20;
    capped.stock_limit = Some(5);
    capped.sold_count = 2;
    assert_eq!(effective_cart_max_quantity(&capped, 100, Some(2_500)), 2);
    assert_eq!(effective_cart_max_quantity(&capped, 100, Some(10_000)), 3);
    capped.allow_quantity = false;
    assert_eq!(effective_cart_max_quantity(&capped, 100, Some(10_000)), 1);
    capped.sold_count = 5;
    assert_eq!(effective_cart_max_quantity(&capped, 100, Some(10_000)), 0);
    assert!(!is_cart_eligible(&capped, 100));
}

#[tokio::test]
async fn cart_line_items_db_settlement_oversell_orders_and_csv() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Cart Roastery", None)?;
        let now = 1_764_000_000;

        let coffee = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "coffee".into(),
                title: "Coffee Beans".into(),
                currency: "USD".into(),
                fixed_amount: Some("20.00".into()),
                allow_custom: false,
                allow_quantity: true,
                max_quantity: Some(10),
                stock_limit: Some(5),
                require_contact: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        let mug = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "mug".into(),
                title: "Bitcoin Mug".into(),
                currency: "USD".into(),
                fixed_amount: Some("15.00".into()),
                allow_custom: false,
                allow_quantity: true,
                max_quantity: Some(10),
                stock_limit: Some(2),
                require_contact: false,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;

        let meta_cart = serde_json::json!({
            "pay_link_cart": true,
            "pay_link_title": "Coffee Beans × 2, Bitcoin Mug × 3",
            "pay_link_qty": 1,
            "pay_link_track_order": true,
        })
        .to_string();
        crate::invoice::insert(
            conn,
            &crate::invoice::NewInvoice {
                id: "inv_cart_1".into(),
                store_id: s.id.clone(),
                order_id: None,
                amount_sats: 85_000,
                fiat_currency: Some("USD".into()),
                fiat_amount: Some("85.00".into()),
                rate: Some("100000.00".into()),
                rate_source: Some("test".into()),
                rate_locked_at: Some(now),
                ark_address: "tark1carttest1".into(),
                expires_at: now + 900,
                confs_required: 1,
                metadata_json: meta_cart.clone(),
            },
        )?;
        finish_new_invoice(conn, &s.id, "inv_cart_1", Some("Gift wrap please"))?;
        store_invoice_line_items(
            conn,
            &s.id,
            "inv_cart_1",
            &[
                StoredLineItem {
                    pay_link_id: Some(coffee.id.clone()),
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    unit_amount: "20.00".into(),
                    unit_amount_minor: 2000,
                    quantity: 2,
                    line_total_display: "USD 40.00".into(),
                },
                StoredLineItem {
                    pay_link_id: Some(mug.id.clone()),
                    slug: "mug".into(),
                    title: "Bitcoin Mug".into(),
                    currency: "USD".into(),
                    unit_amount: "15.00".into(),
                    unit_amount_minor: 1500,
                    quantity: 3,
                    line_total_display: "USD 45.00".into(),
                },
            ],
        )?;
        store_invoice_contact(
            conn,
            &s.id,
            "inv_cart_1",
            &BuyerContact {
                email: Some("buyer@example.com".into()),
                handle: Some("@cartfan".into()),
            },
            now,
        )?;

        // Multi-item cart counts toward the shared multi-item cart pool,
        // leaving per-link open caps isolated so direct `/pay/{slug}` cannot be starved.
        assert_eq!(count_open_cart_invoices(conn, now)?, 1);
        assert_eq!(count_open_invoices_for_link(conn, &coffee.id, now)?, 0);
        assert_eq!(count_open_invoices_for_link(conn, &mug.id, now)?, 0);

        // Settle: coffee sold_count = 2 (ok), mug sold_count = 3 > 2 (oversold!).
        conn.execute(
            "UPDATE invoices SET status = 'paid', paid_sats = 85000, paid_at = ?1 WHERE id = 'inv_cart_1'",
            params![now],
        )?;
        let outcome = record_paid_sale_and_order(conn, &s.id, "inv_cart_1", &meta_cart, now)?;
        assert!(outcome.oversold);
        assert!(outcome.order_tracked);
        assert!(is_invoice_oversold(conn, &s.id, "inv_cart_1", &meta_cart)?);
        assert_eq!(get_by_id(conn, &s.id, &coffee.id)?.unwrap().sold_count, 2);
        assert_eq!(get_by_id(conn, &s.id, &mug.id)?.unwrap().sold_count, 3);

        // list_orders hydrates itemized line items & contact.
        let orders = list_orders(conn, &s.id, 50)?;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].pay_link_id, None);
        assert_eq!(orders[0].items.len(), 2);
        assert_eq!(orders[0].items[0].title, "Coffee Beans");
        assert_eq!(orders[0].items[0].quantity, 2);
        assert_eq!(orders[0].items[0].line_total_display, "USD 40.00");
        assert_eq!(orders[0].items[1].title, "Bitcoin Mug");
        assert_eq!(orders[0].items[1].quantity, 3);
        assert_eq!(orders[0].items[1].line_total_display, "USD 45.00");
        assert_eq!(orders[0].note.as_deref(), Some("Gift wrap please"));

        // Orders CSV formats multi-item titles/slugs/summed qty across exact 16 columns.
        let csv = export_orders_csv(conn, &s.id, true)?;
        assert!(csv.contains("Coffee Beans × 2; Bitcoin Mug × 3"), "{csv}");
        assert!(csv.contains("\"coffee,mug\""), "{csv}");
        assert!(csv.contains(",5,paid,85000,85000,USD,85.00,buyer@example.com,"), "{csv}");

        // Single-item cart increments sold_count exactly ONCE and links pay_link_id.
        let meta_one = serde_json::json!({
            "pay_link_cart": true,
            "pay_link_id": coffee.id,
            "pay_link_slug": "coffee",
            "pay_link_title": "Coffee Beans",
            "pay_link_qty": 1,
            "pay_link_track_order": true,
        })
        .to_string();
        crate::invoice::insert(
            conn,
            &crate::invoice::NewInvoice {
                id: "inv_cart_one".into(),
                store_id: s.id.clone(),
                order_id: None,
                amount_sats: 20_000,
                fiat_currency: Some("USD".into()),
                fiat_amount: Some("20.00".into()),
                rate: Some("100000.00".into()),
                rate_source: Some("test".into()),
                rate_locked_at: Some(now),
                ark_address: "tark1carttest2".into(),
                expires_at: now + 900,
                confs_required: 1,
                metadata_json: meta_one.clone(),
            },
        )?;
        finish_new_invoice(conn, &s.id, "inv_cart_one", None)?;
        store_invoice_line_items(
            conn,
            &s.id,
            "inv_cart_one",
            &[StoredLineItem {
                pay_link_id: Some(coffee.id.clone()),
                slug: "coffee".into(),
                title: "Coffee Beans".into(),
                currency: "USD".into(),
                unit_amount: "20.00".into(),
                unit_amount_minor: 2000,
                quantity: 1,
                line_total_display: "USD 20.00".into(),
            }],
        )?;
        // Single-item cart counts toward the link's own per-link open cap.
        assert_eq!(count_open_invoices_for_link(conn, &coffee.id, now)?, 1);
        assert_eq!(count_open_cart_invoices(conn, now)?, 0);
        conn.execute(
            "UPDATE invoices SET status = 'paid', paid_sats = 20000, paid_at = ?1 WHERE id = 'inv_cart_one'",
            params![now + 10],
        )?;
        let out_one = record_paid_sale_and_order(conn, &s.id, "inv_cart_one", &meta_one, now + 10)?;
        assert!(!out_one.oversold);
        assert!(out_one.order_tracked);
        assert_eq!(get_by_id(conn, &s.id, &coffee.id)?.unwrap().sold_count, 3);
        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn cart_html_renderers_are_progressive_and_strict_csp() {
    let mut a = sample_link();
    a.id = "pl_a".into();
    a.slug = "coffee".into();
    a.title = "Coffee <Roast>".into();
    a.currency = "USD".into();
    a.fixed_amount = Some("20.00".into());
    a.allow_quantity = true;
    a.max_quantity = 5;
    a.require_contact = true;
    a.allow_note = true;

    let mut tip = sample_link();
    tip.id = "pl_tip".into();
    tip.slug = "tip".into();
    tip.title = "Tip Jar".into();
    tip.fixed_amount = None;
    tip.allow_custom = true;

    // 1 fixed item + 1 tip jar => NO cart chrome on /pay.
    let dir_one = render_directory_html_full(
        "Shop",
        None,
        &[a.clone(), tip.clone()],
        false,
        false,
        Some(1_700_000_000),
        Some(1_000_000),
    );
    assert!(!dir_one.contains("data-cart-catalog"));
    assert!(!dir_one.contains("pay-cart.js"));
    assert!(!dir_one.contains("id=\"cart-bar\""));

    // 1 USD + 1 EUR fixed item => NO cart chrome (currencies cannot be combined).
    let mut eur_tea = a.clone();
    eur_tea.id = "pl_tea".into();
    eur_tea.slug = "tea".into();
    eur_tea.title = "Euro Tea".into();
    eur_tea.currency = "EUR".into();
    eur_tea.fixed_amount = Some("10.00".into());
    let dir_mixed_one = render_directory_html_full(
        "Shop",
        None,
        &[a.clone(), eur_tea.clone()],
        false,
        false,
        Some(1_700_000_000),
        Some(1_000_000),
    );
    assert!(!dir_mixed_one.contains("data-cart-catalog"));
    assert!(!dir_mixed_one.contains("pay-cart.js"));

    // 2 USD fixed items + 1 lone EUR item + tip jar => cart controls on USD items only.
    let mut b = a.clone();
    b.id = "pl_b".into();
    b.slug = "mug".into();
    b.title = "Bitcoin Mug".into();
    b.fixed_amount = Some("15.00".into());
    b.allow_quantity = false;
    b.require_contact = false;
    b.allow_note = false;

    let dir_two = render_directory_html_full(
        "Shop",
        None,
        &[a.clone(), b.clone(), eur_tea, tip.clone()],
        false,
        false,
        Some(1_700_000_000),
        Some(1_000_000),
    );
    assert!(dir_two.contains("data-cart-catalog=\"1\""));
    assert!(dir_two.contains("class=\"card-actions hidden\""));
    assert!(dir_two.contains("data-slug=\"coffee\""));
    assert!(dir_two.contains("data-slug=\"mug\""));
    assert!(!dir_two.contains("data-slug=\"tea\""));
    assert!(!dir_two.contains("data-slug=\"tip\""));
    assert!(dir_two.contains("id=\"cart-bar\""));
    assert!(dir_two.contains("class=\"cart-bar-summary\" aria-live=\"polite\""));
    let expected_cart_script = format!(
        "<script src=\"/assets/pay-cart.js?v={}\" defer></script>",
        crate::routes::page_assets::pay_cart_js_etag_hex()
    );
    let expected_pow_script = format!(
        "<script src=\"/assets/pay-pow.js?v={}\" defer></script>",
        crate::routes::page_assets::pay_pow_js_etag_hex()
    );
    assert!(dir_two.contains(&expected_cart_script));
    assert!(!dir_two.contains("style=\""));

    // Paused storefront suppresses cart chrome even with 2 fixed items.
    let dir_paused = render_directory_html_full(
        "Shop",
        None,
        &[a.clone(), b.clone()],
        false,
        true,
        Some(1_700_000_000),
        Some(1_000_000),
    );
    assert!(!dir_paused.contains("data-cart-catalog"));
    assert!(!dir_paused.contains("pay-cart.js"));

    // Single-item page shows Add to cart + Cart pill only when cart_enabled=true.
    let page_off = render_link_html_with_opts(
        "Shop",
        None,
        &a,
        RenderLinkOpts {
            storefront_href: Some("/pay"),
            cart_enabled: false,
            ..Default::default()
        },
    );
    assert!(!page_off.contains("item-cart-box"));
    assert!(!page_off.contains("pay-cart.js"));

    let page_on = render_link_html_with_opts(
        "Shop",
        None,
        &a,
        RenderLinkOpts {
            storefront_href: Some("/pay"),
            cart_enabled: true,
            ..Default::default()
        },
    );
    assert!(page_on.contains("id=\"cart-header-pill\""));
    assert!(page_on.contains("id=\"item-cart-box\""));
    assert!(page_on.contains("id=\"item-add-cart-btn\""));
    assert!(page_on.contains(&expected_cart_script));

    // Cart review page renders escaped items, hidden spec, notices, PoW, contact, note, zero inline style.
    let pow = crate::pow::issue("cart", 1_700_000_000);
    let review_items = vec![
        CartReviewItem {
            link: a,
            quantity: 2,
            max_quantity: 5,
            unit_display: "USD 20.00".into(),
            line_total_display: "USD 40.00".into(),
            unit_minor: 2000,
            shipping_minor: 0,
            shipping_display: None,
        },
        CartReviewItem {
            link: b,
            quantity: 1,
            max_quantity: 1,
            unit_display: "USD 15.00".into(),
            line_total_display: "USD 15.00".into(),
            unit_minor: 1500,
            shipping_minor: 0,
            shipping_display: None,
        },
    ];
    let cart_html = render_cart_html(
        "Roast & Co",
        Some("/brand/logo?v=1"),
        &review_items,
        &["Sticker is sold out and was removed.".into()],
        RenderCartOpts {
            is_test_mode: true,
            paused: false,
            error_msg: Some("Check email"),
            pow: Some(&pow),
            contact_email: Some("buyer@example.com"),
            contact_handle: Some("@satoshi"),
            note: Some("Leave at door"),
            had_query_items: true,
            ..Default::default()
        },
    );
    assert!(cart_html.contains("data-paused=\"0\""));
    assert!(cart_html.contains("class=\"amt-box cart-total-box\" aria-live=\"polite\""));
    assert!(cart_html.contains("Coffee &lt;Roast&gt;"));
    assert!(cart_html.contains("value=\"coffee:2,mug:1\""));
    assert!(cart_html.contains("USD 55.00"));
    assert!(cart_html.contains("Pay USD 55.00 with Bitcoin"));
    assert!(cart_html.contains("Sticker is sold out and was removed."));
    assert!(cart_html.contains("id=\"cart-contact-box\""));
    assert!(cart_html.contains("value=\"buyer@example.com\""));
    assert!(cart_html.contains("value=\"Leave at door\""));
    assert!(cart_html.contains("name=\"pow_challenge\""));
    assert!(cart_html.contains(&expected_cart_script));
    assert!(cart_html.contains(&expected_pow_script));
    assert!(!cart_html.contains("style=\""));
    assert!(!cart_html.contains("<style>"));

    // Paused cart page signals data-paused="1" so client JS preserves sessionStorage.
    let paused_cart_html = render_cart_html(
        "Roast & Co",
        None,
        &review_items,
        &[],
        RenderCartOpts {
            paused: true,
            had_query_items: true,
            ..Default::default()
        },
    );
    assert!(paused_cart_html.contains("data-paused=\"1\""));
    assert!(paused_cart_html.contains("Payments are paused right now."));
    assert!(!paused_cart_html.contains("id=\"cart-checkout-form\""));

    // Empty cart page exposes visible empty state and Browse items CTA.
    let empty_html = render_cart_html(
        "Roast & Co",
        None,
        &[],
        &[],
        RenderCartOpts {
            had_query_items: false,
            ..Default::default()
        },
    );
    assert!(empty_html.contains("data-had-query=\"0\""));
    assert!(empty_html.contains("data-paused=\"0\""));
    assert!(empty_html.contains("class=\"cart-empty\""));
    assert!(empty_html.contains("href=\"/pay\">Browse items</a>"));
    assert!(!empty_html.contains("id=\"cart-checkout-form\""));
}

#[test]
fn bolt11_description_for_label_caps_utf8_bytes() {
    assert_eq!(
        bolt11_description_for_label("  Coffee Beans  "),
        "Coffee Beans"
    );
    let long_ascii = "A".repeat(300);
    let trunc_ascii = bolt11_description_for_label(&long_ascii);
    assert!(trunc_ascii.len() <= MAX_BOLT11_DESC_BYTES);
    assert!(trunc_ascii.ends_with('…'));

    // Multi-byte CJK (3 bytes/char) and emoji (4 bytes/char) stay valid UTF-8 <= cap.
    let long_cjk = "珈琲".repeat(80);
    let trunc_cjk = bolt11_description_for_label(&long_cjk);
    assert!(trunc_cjk.len() <= MAX_BOLT11_DESC_BYTES);
    assert!(trunc_cjk.ends_with('…'));

    let long_emoji = "☕".repeat(80);
    let trunc_emoji = bolt11_description_for_label(&long_emoji);
    assert!(trunc_emoji.len() <= MAX_BOLT11_DESC_BYTES);
    assert!(trunc_emoji.ends_with('…'));
}

#[test]
fn effective_cart_max_quantity_zero_when_sats_exceeds_cap() {
    let now = 1_700_000_000;
    let base = PayLink {
        id: "pl_1".into(),
        store_id: "st_1".into(),
        slug: "sats-item".into(),
        title: "Sats Item".into(),
        description: String::new(),
        currency: "SATS".into(),
        fixed_amount: Some("50000".into()),
        presets: Vec::new(),
        allow_custom: false,
        min_sats: 1000,
        max_sats: None,
        allow_note: false,
        active: true,
        created_at: now,
        updated_at: now,
        return_url: None,
        allow_quantity: false,
        max_quantity: 10,
        stock_limit: None,
        sold_count: 0,
        closes_at: None,
        show_in_directory: true,
        hide_when_sold_out: false,
        sort_order: 0,
        image_version: None,
        image_versions: Vec::new(),
        require_contact: false,
        kind: KIND_STORE.into(),
        shipping_amount: None,
        shipping_note: None,
        custom_questions: Vec::new(),
        opens_at: None,
        allow_waitlist: false,
        waitlist_count: 0,
    };
    // Even with allow_quantity=false, unit price above server or link cap returns 0.
    assert_eq!(effective_cart_max_quantity(&base, now, Some(25_000)), 0);
    assert_eq!(effective_cart_max_quantity(&base, now, Some(50_000)), 1);

    let mut with_link_cap = base.clone();
    with_link_cap.max_sats = Some(40_000);
    assert_eq!(
        effective_cart_max_quantity(&with_link_cap, now, Some(100_000)),
        0
    );

    let mut multi_qty = base;
    multi_qty.allow_quantity = true;
    multi_qty.max_sats = Some(120_000);
    assert_eq!(
        effective_cart_max_quantity(&multi_qty, now, Some(200_000)),
        2
    );

    // Flat shipping in SATS is subtracted from the cap before dividing by unit price.
    let mut with_ship = multi_qty;
    with_ship.shipping_amount = Some("25000".into());
    // (120_000 - 25_000) / 50_000 = 1 unit max!
    assert_eq!(
        effective_cart_max_quantity(&with_ship, now, Some(200_000)),
        1
    );
    // Unit + shipping (75_000) > server cap (70_000) -> 0 (not cart-eligible).
    assert_eq!(
        effective_cart_max_quantity(&with_ship, now, Some(70_000)),
        0
    );
}

#[test]
fn validate_shipping_amount_normalizes_zero_and_enforces_currency_rules() {
    assert_eq!(
        validate_shipping_amount(None, "USD", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("   "), "USD", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("0"), "USD", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("0.00"), "USD", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("$0.00"), "USD", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some(".00"), "USD", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("0"), "JPY", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("¥0"), "JPY", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("0"), "SATS", 1_000_000).unwrap(),
        None
    );
    assert_eq!(
        validate_shipping_amount(Some("0,000"), "SATS", 1_000_000).unwrap(),
        None
    );

    // Positive values canonicalize cleanly.
    assert_eq!(
        validate_shipping_amount(Some("$5"), "USD", 1_000_000).unwrap(),
        Some("5.00".into())
    );
    assert_eq!(
        validate_shipping_amount(Some("5.5"), "USD", 1_000_000).unwrap(),
        Some("5.50".into())
    );
    assert_eq!(
        validate_shipping_amount(Some("500"), "JPY", 1_000_000).unwrap(),
        Some("500".into())
    );
    assert_eq!(
        validate_shipping_amount(Some("2,500"), "SATS", 1_000_000).unwrap(),
        Some("2500".into())
    );

    // Reject mismatched symbols, decimals on JPY, negative, comma fiat, and over-ceiling SATS.
    assert!(validate_shipping_amount(Some("€0"), "USD", 1_000_000).is_err());
    assert!(validate_shipping_amount(Some("€5"), "USD", 1_000_000).is_err());
    assert!(validate_shipping_amount(Some("0.00"), "JPY", 1_000_000).is_err());
    assert!(validate_shipping_amount(Some("5.50"), "JPY", 1_000_000).is_err());
    assert!(validate_shipping_amount(Some("-5"), "USD", 1_000_000).is_err());
    assert!(validate_shipping_amount(Some("5,00"), "USD", 1_000_000).is_err());
    assert!(validate_shipping_amount(Some("50001"), "SATS", 50_000).is_err());
}

#[test]
fn flat_shipping_single_and_cart_charge_math_and_ssr_html() {
    let quote = RateQuote {
        currency: "USD".into(),
        fiat_per_btc: 100_000.0,
        source: "test".into(),
        quoted_at: 1_700_000_000,
    };
    let mut mug = sample_link();
    mug.id = "pl_mug".into();
    mug.slug = "mug".into();
    mug.title = "Ceramic Mug".into();
    mug.currency = "USD".into();
    mug.fixed_amount = Some("19.99".into());
    mug.shipping_amount = Some("5.00".into());
    mug.allow_quantity = true;
    mug.max_quantity = 5;
    mug.require_contact = true;
    mug.kind = KIND_STORE.into();

    // Single-item checkout: flat shipping is charged ONCE regardless of quantity.
    let c1 =
        resolve_charge_with_qty(&mug, None, None, Some("1"), Some(&quote), 10_000_000).unwrap();
    assert_eq!(c1.fiat_amount.as_deref(), Some("24.99"));
    assert_eq!(c1.shipping_amount.as_deref(), Some("5.00"));
    assert_eq!(c1.amount_sats, 24_990);

    let c3 =
        resolve_charge_with_qty(&mug, None, None, Some("3"), Some(&quote), 10_000_000).unwrap();
    assert_eq!(c3.fiat_amount.as_deref(), Some("64.97")); // 3 * 19.99 + 5.00 exact!
    assert_eq!(c3.shipping_amount.as_deref(), Some("5.00"));
    assert_eq!(c3.amount_sats, 64_970);

    // Multi-item cart: highest configured flat shipping is charged ONCE across all items.
    let mut sticker = sample_link();
    sticker.id = "pl_st".into();
    sticker.slug = "sticker".into();
    sticker.title = "Sticker Pack".into();
    sticker.currency = "USD".into();
    sticker.fixed_amount = Some("4.00".into());
    sticker.shipping_amount = Some("2.00".into());
    sticker.allow_quantity = true;
    sticker.kind = KIND_STORE.into();

    let mut ebook = sample_link();
    ebook.id = "pl_eb".into();
    ebook.slug = "ebook".into();
    ebook.title = "Digital Guide".into();
    ebook.currency = "USD".into();
    ebook.fixed_amount = Some("10.00".into());
    ebook.shipping_amount = None;
    ebook.kind = KIND_STORE.into();

    let cart = resolve_cart_charge(
        &[(&mug, 2), (&sticker, 1), (&ebook, 1)],
        Some(&quote),
        10_000_000,
    )
    .unwrap();
    // Subtotal: 39.98 + 4.00 + 10.00 = 53.98; max shipping = 5.00; total = 58.98
    assert_eq!(cart.subtotal_display, "USD 53.98");
    assert_eq!(cart.shipping_amount.as_deref(), Some("5.00"));
    assert_eq!(cart.shipping_display.as_deref(), Some("USD 5.00"));
    assert_eq!(cart.total_display, "USD 58.98");
    assert_eq!(cart.fiat_amount.as_deref(), Some("58.98"));
    assert_eq!(cart.amount_sats, 58_980);

    // SATS single-item + cart shipping and single-item cart max_sats cap includes shipping.
    let mut sats_item = sample_link();
    sats_item.id = "pl_sats".into();
    sats_item.slug = "sats-mug".into();
    sats_item.title = "Sats Mug".into();
    sats_item.currency = "SATS".into();
    sats_item.fixed_amount = Some("20000".into());
    sats_item.shipping_amount = Some("5000".into());
    sats_item.allow_quantity = true;
    sats_item.max_sats = Some(46_000);
    sats_item.kind = KIND_STORE.into();

    let s2 = resolve_charge_with_qty(&sats_item, None, None, Some("2"), None, 10_000_000).unwrap();
    assert_eq!(s2.amount_sats, 45_000); // 2 * 20_000 + 5_000
    assert_eq!(s2.shipping_amount.as_deref(), Some("5000"));
    // 3 * 20_000 + 5_000 = 65_000 > 46_000 max_sats -> rejected.
    assert!(resolve_charge_with_qty(&sats_item, None, None, Some("3"), None, 10_000_000).is_err());

    // Single-item cart enforces max_sats INCLUDING flat shipping (45_000 ok, 44_000 cap rejected).
    let mut tight_sats = sats_item.clone();
    tight_sats.max_sats = Some(44_000);
    assert!(resolve_cart_charge(&[(&tight_sats, 2)], None, 10_000_000).is_err());

    // SSR HTML renders flat shipping clearly on /pay, /pay/{slug}, and /pay/cart.
    let dir_html = render_directory_html_full(
        "Shop",
        None,
        &[mug.clone(), sticker.clone()],
        false,
        false,
        Some(1_700_000_000),
        Some(10_000_000),
    );
    assert!(dir_html.contains("+ USD 5.00 flat shipping"));
    assert!(dir_html.contains("data-shipping=\"5.00\""));

    let item_html = render_link_html("Shop", None, &mug, false, false, None);
    assert!(item_html.contains("+ USD 5.00 flat shipping (once per order)"));
    assert!(item_html.contains("data-shipping=\"5.00\""));
    assert!(item_html.contains("coordinate shipping"));

    // Fixed-quantity=1 page shows SSR total including shipping directly on the Pay button.
    let mut one_mug = mug.clone();
    one_mug.allow_quantity = false;
    let one_html = render_link_html("Shop", None, &one_mug, false, false, None);
    assert!(one_html.contains("Total: USD 24.99"));
    assert!(one_html.contains("Pay USD 24.99 with Bitcoin"));

    let review = vec![
        CartReviewItem {
            link: mug,
            quantity: 2,
            max_quantity: 5,
            unit_display: "USD 19.99".into(),
            line_total_display: "USD 39.98".into(),
            unit_minor: 1999,
            shipping_minor: 500,
            shipping_display: Some("USD 5.00".into()),
        },
        CartReviewItem {
            link: ebook,
            quantity: 1,
            max_quantity: 1,
            unit_display: "USD 10.00".into(),
            line_total_display: "USD 10.00".into(),
            unit_minor: 1000,
            shipping_minor: 0,
            shipping_display: None,
        },
    ];
    let cart_html = render_cart_html("Shop", None, &review, &[], RenderCartOpts::default());
    assert!(cart_html.contains("class=\"cart-breakdown\" id=\"cart-breakdown\""));
    assert!(cart_html.contains("Items subtotal"));
    assert!(cart_html.contains("USD 49.98"));
    assert!(cart_html.contains("Flat shipping (once per order)"));
    assert!(cart_html.contains("USD 5.00"));
    assert!(cart_html.contains("Pay USD 54.98 with Bitcoin"));
    assert!(cart_html.contains("data-shipping=\"5.00\""));
}

#[tokio::test]
async fn flat_shipping_crud_orders_and_csv_roundtrip() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Ship Shop", None)?;
        let now = 1_700_000_000;

        // Variable-price page refuses flat shipping.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "tip-bad".into(),
                title: "Tip".into(),
                currency: "USD".into(),
                allow_custom: true,
                shipping_amount: Some("5.00".into()),
                ..Default::default()
            },
            now,
        )
        .is_err());

        // SATS item whose price + shipping exceeds max_sats is refused.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "sats-over".into(),
                title: "Over".into(),
                currency: "SATS".into(),
                fixed_amount: Some("40000".into()),
                max_sats: Some(45_000),
                shipping_amount: Some("6000".into()),
                ..Default::default()
            },
            now,
        )
        .is_err());

        // Creating with flat shipping promotes to store item & canonicalizes amount.
        let link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "poster".into(),
                title: "Signed Poster".into(),
                currency: "USD".into(),
                fixed_amount: Some("25".into()),
                shipping_amount: Some("7.5".into()),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(link.shipping_amount.as_deref(), Some("7.50"));
        assert_eq!(link.kind, KIND_STORE);
        assert!(link.is_store_item());

        // Cannot switch back to simple while flat shipping is set.
        assert!(update(
            conn,
            &s.id,
            &link.id,
            UpdatePayLink {
                kind: Some(KIND_SIMPLE.into()),
                ..Default::default()
            },
            now + 10,
        )
        .is_err());

        // Update shipping to a new value, then clear with "0.00" -> None.
        let edited = update(
            conn,
            &s.id,
            &link.id,
            UpdatePayLink {
                shipping_amount: Some(Some("9".into())),
                ..Default::default()
            },
            now + 20,
        )?
        .unwrap();
        assert_eq!(edited.shipping_amount.as_deref(), Some("9.00"));

        let cleared = update(
            conn,
            &s.id,
            &link.id,
            UpdatePayLink {
                shipping_amount: Some(Some("0.00".into())),
                ..Default::default()
            },
            now + 30,
        )?
        .unwrap();
        assert_eq!(cleared.shipping_amount, None);

        // Order listing + CSV include formatted shipping_amount when stamped in metadata.
        let meta = format!(
            r#"{{"pay_link_id":"{}","pay_link_slug":"poster","pay_link_title":"Signed Poster","pay_link_qty":2,"pay_link_track_order":true,"pay_link_shipping_amount":"9.00","pay_link_shipping_currency":"USD"}}"#,
            link.id
        );
        conn.execute(
            "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
             VALUES ('inv_ship_1', ?1, 'paid', 59000, 59000, 'USD', '59.00', 'ark_ship_1', '', ?2, ?3, ?3, 'pay_link', ?4, 'Signed Poster × 2')",
            params![s.id, now + 600, now + 40, meta],
        )?;
        let outcome = record_paid_sale_and_order(conn, &s.id, "inv_ship_1", &meta, now + 40)?;
        assert!(outcome.order_tracked);

        let orders = list_orders(conn, &s.id, 10)?;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].shipping_display.as_deref(), Some("USD 9.00"));

        let csv = export_orders_csv(conn, &s.id, false)?;
        assert!(csv.contains("inv_ship_1,USD 9.00,\r\n"));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn shipping_note_validation_crud_and_ssr_rendering() {
    // Validation trims ends, replaces control chars with spaces, returns None when blank,
    // and caps at MAX_SHIPPING_NOTE_LEN (160).
    assert_eq!(validate_shipping_note(None), None);
    assert_eq!(validate_shipping_note(Some("   \t\n  ")), None);
    assert_eq!(
        validate_shipping_note(Some(
            "  We only ship to\tthe continental 48 US states.\nEmail for elsewhere.  "
        )),
        Some("We only ship to the continental 48 US states. Email for elsewhere.".into())
    );
    let too_long = "a".repeat(MAX_SHIPPING_NOTE_LEN + 25);
    assert_eq!(
        validate_shipping_note(Some(&too_long))
            .unwrap()
            .chars()
            .count(),
        MAX_SHIPPING_NOTE_LEN
    );

    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Policy Shop", None)?;
        let now = 1_700_000_000;

        // Variable-price page rejects shipping_note on create.
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "tip-note-bad".into(),
                title: "Tip".into(),
                currency: "USD".into(),
                allow_custom: true,
                shipping_note: Some("US 48 states only".into()),
                ..Default::default()
            },
            now,
        )
        .is_err());

        // Fixed-price page with free shipping (shipping_amount: None) + shipping_note
        // is accepted and promoted to Store item.
        let free_ship = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "free-ship-tee".into(),
                title: "Bitcoin Tee".into(),
                currency: "USD".into(),
                fixed_amount: Some("30.00".into()),
                shipping_note: Some(
                    "Free shipping to the continental 48 US states — email for elsewhere.".into(),
                ),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(free_ship.shipping_amount, None);
        assert_eq!(
            free_ship.shipping_note.as_deref(),
            Some("Free shipping to the continental 48 US states — email for elsewhere.")
        );
        assert_eq!(free_ship.kind, KIND_STORE);
        assert!(free_ship.is_store_item());

        // Switching to Simple fails while shipping_note is still set.
        assert!(update(
            conn,
            &s.id,
            &free_ship.id,
            UpdatePayLink {
                kind: Some(KIND_SIMPLE.into()),
                ..Default::default()
            },
            now + 5,
        )
        .is_err());

        // Omitting shipping_note on PATCH preserves it; setting updates it; clearing removes it.
        let kept = update(
            conn,
            &s.id,
            &free_ship.id,
            UpdatePayLink {
                title: Some("Bitcoin Tee v2".into()),
                ..Default::default()
            },
            now + 10,
        )?
        .unwrap();
        assert_eq!(
            kept.shipping_note.as_deref(),
            Some("Free shipping to the continental 48 US states — email for elsewhere.")
        );

        let updated = update(
            conn,
            &s.id,
            &free_ship.id,
            UpdatePayLink {
                shipping_note: Some(Some("Ships to US & Canada only.".into())),
                ..Default::default()
            },
            now + 15,
        )?
        .unwrap();
        assert_eq!(
            updated.shipping_note.as_deref(),
            Some("Ships to US & Canada only.")
        );

        let cleared = update(
            conn,
            &s.id,
            &free_ship.id,
            UpdatePayLink {
                shipping_note: Some(Some("   ".into())),
                kind: Some(KIND_SIMPLE.into()),
                ..Default::default()
            },
            now + 20,
        )?
        .unwrap();
        assert_eq!(cleared.shipping_note, None);
        assert_eq!(cleared.kind, KIND_SIMPLE);

        // Variable-price page also rejects adding shipping_note via update().
        let tip = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "tip-jar".into(),
                title: "Tip Jar".into(),
                currency: "USD".into(),
                allow_custom: true,
                ..Default::default()
            },
            now + 25,
        )?;
        assert!(update(
            conn,
            &s.id,
            &tip.id,
            UpdatePayLink {
                shipping_note: Some(Some("US only".into())),
                ..Default::default()
            },
            now + 30,
        )
        .is_err());

        Ok(())
    })
    .await
    .unwrap();

    // Single-item SSR rendering across all 3 fixed-price branches + HTML escaping.
    let mut qty_item = sample_link();
    qty_item.slug = "poster".into();
    qty_item.title = "Signed Poster".into();
    qty_item.fixed_amount = Some("20.00".into());
    qty_item.shipping_amount = Some("5.00".into());
    qty_item.shipping_note = Some("US <48> states only & email for international.".into());
    qty_item.allow_quantity = true;
    qty_item.max_quantity = 5;
    qty_item.require_contact = true;

    let qty_html = render_link_html("Shop", None, &qty_item, false, false, None);
    assert!(qty_html.contains(
        "<div class=\"ship-reqs\">US &lt;48&gt; states only &amp; email for international.</div>"
    ));
    assert!(!qty_html.contains("<48>"));

    let mut single_ship = qty_item.clone();
    single_ship.allow_quantity = false;
    let single_ship_html = render_link_html("Shop", None, &single_ship, false, false, None);
    assert!(single_ship_html.contains(
        "<div class=\"ship-reqs\">US &lt;48&gt; states only &amp; email for international.</div>"
    ));

    let mut free_ship_item = single_ship.clone();
    free_ship_item.shipping_amount = None;
    let free_ship_html = render_link_html("Shop", None, &free_ship_item, false, false, None);
    assert!(free_ship_html.contains(
        "<div class=\"ship-reqs\">US &lt;48&gt; states only &amp; email for international.</div>"
    ));
    assert!(free_ship_html.contains("coordinate shipping"));

    // Cart SSR rendering: identical notes deduplicate to 1 clean line.
    let mut hoodie_same = qty_item.clone();
    hoodie_same.slug = "hoodie".into();
    hoodie_same.title = "Bitcoin Hoodie".into();
    hoodie_same.fixed_amount = Some("45.00".into());
    hoodie_same.shipping_amount = Some("8.00".into());
    let review_same = vec![
        CartReviewItem {
            link: qty_item.clone(),
            quantity: 1,
            max_quantity: 5,
            unit_display: "USD 20.00".into(),
            line_total_display: "USD 20.00".into(),
            unit_minor: 2000,
            shipping_minor: 500,
            shipping_display: Some("USD 5.00".into()),
        },
        CartReviewItem {
            link: hoodie_same.clone(),
            quantity: 1,
            max_quantity: 5,
            unit_display: "USD 45.00".into(),
            line_total_display: "USD 45.00".into(),
            unit_minor: 4500,
            shipping_minor: 800,
            shipping_display: Some("USD 8.00".into()),
        },
    ];
    let cart_same = render_cart_html("Shop", None, &review_same, &[], RenderCartOpts::default());
    assert!(cart_same.contains(
        "<div class=\"ship-reqs\" id=\"cart-ship-reqs\"><p>US &lt;48&gt; states only &amp; email for international.</p></div>"
    ));
    assert!(cart_same.contains(
        "data-shipping-note=\"US &lt;48&gt; states only &amp; email for international.\""
    ));

    // Distinct notes label each note with its item title(s).
    let mut hoodie_diff = hoodie_same;
    hoodie_diff.shipping_note = Some("Ships worldwide via tracked post.".into());
    let review_diff = vec![
        review_same[0].clone(),
        CartReviewItem {
            link: hoodie_diff,
            ..review_same[1].clone()
        },
    ];
    let cart_diff = render_cart_html("Shop", None, &review_diff, &[], RenderCartOpts::default());
    assert!(cart_diff.contains(
        "<p>Signed Poster: US &lt;48&gt; states only &amp; email for international.</p><p>Bitcoin Hoodie: Ships worldwide via tracked post.</p>"
    ));

    // Items without any shipping_note render a hidden #cart-ship-reqs container.
    let mut plain_item = qty_item;
    plain_item.shipping_amount = None;
    plain_item.shipping_note = None;
    let review_none = vec![CartReviewItem {
        link: plain_item,
        quantity: 1,
        max_quantity: 5,
        unit_display: "USD 20.00".into(),
        line_total_display: "USD 20.00".into(),
        unit_minor: 2000,
        shipping_minor: 0,
        shipping_display: None,
    }];
    let cart_none = render_cart_html("Shop", None, &review_none, &[], RenderCartOpts::default());
    assert!(cart_none.contains("<div class=\"ship-reqs hidden\" id=\"cart-ship-reqs\"></div>"));
}

#[test]
fn mutation_gap_boundaries_validators_math_and_formatting() {
    // validate_contact_handle (shard 4): nprofile vs nostr:nprofile, exact len 128 vs 129,
    // whitespace/control/non-ASCII rejection, and X profile URL character/length checks.
    let err_np = validate_contact_handle("nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p").unwrap_err();
    assert!(err_np.to_string().contains("not an nprofile1"));
    let err_nostr_np = validate_contact_handle("nostr:nprofile1abc").unwrap_err();
    assert!(err_nostr_np.to_string().contains("not an nprofile1"));

    let pad_128 = format!(
        "https://x.com/sat_1?{}",
        "a".repeat(MAX_CONTACT_HANDLE_LEN - 20)
    );
    assert_eq!(pad_128.len(), MAX_CONTACT_HANDLE_LEN);
    assert_eq!(validate_contact_handle(&pad_128).unwrap(), "@sat_1");
    let pad_129 = format!("{pad_128}a");
    assert_eq!(pad_129.len(), MAX_CONTACT_HANDLE_LEN + 1);
    assert!(validate_contact_handle(&pad_129).is_err());

    assert!(validate_contact_handle("@sat oshi").is_err());
    assert!(validate_contact_handle("@sat\x07oshi").is_err());
    assert!(validate_contact_handle("@satöshi").is_err());
    assert!(validate_contact_handle("https://x.com/bad-dash").is_err());
    assert_eq!(
        validate_contact_handle("https://x.com/user_name_12345").unwrap(),
        "@user_name_12345"
    );
    assert!(validate_contact_handle("https://x.com/user_name_123456").is_err());

    // validate_return_url (shard 4): leading slash, whitespace, backslash, and port bounds.
    assert!(validate_return_url(Some("/relative/thanks")).is_err());
    assert!(validate_return_url(Some("example.com/a b")).is_err());
    assert!(validate_return_url(Some("example.com\\thanks")).is_err());
    assert_eq!(
        validate_return_url(Some("example.com:8443/ok"))
            .unwrap()
            .as_deref(),
        Some("https://example.com:8443/ok")
    );
    assert!(validate_return_url(Some("example.com:/ok")).is_err());
    assert!(validate_return_url(Some("example.com:0/ok")).is_err());
    assert!(validate_return_url(Some("example.com:65536/ok")).is_err());
    assert!(validate_return_url(Some("example.com:12a/ok")).is_err());
    assert!(validate_return_url(Some("example.com:123456/ok")).is_err());

    // validate_slug (shard 5): exact MAX_SLUG_LEN (48) accepted, 49 rejected.
    let slug48 = "a".repeat(MAX_SLUG_LEN);
    assert_eq!(validate_slug(&slug48).unwrap(), slug48);
    assert!(validate_slug(&"a".repeat(MAX_SLUG_LEN + 1)).is_err());

    // strip_thousands_commas & validate_amount_str (shard 5): comma groups, len 24 vs 25, non-digit parts.
    assert_eq!(strip_thousands_commas("123,456").as_deref(), Some("123456"));
    assert_eq!(strip_thousands_commas("1234,567"), None);
    assert_eq!(strip_thousands_commas(",500"), None);
    assert_eq!(strip_thousands_commas("1a,500"), None);
    let fiat24 = format!("1{}", "0".repeat(20) + ".00");
    assert_eq!(fiat24.len(), 24);
    assert!(validate_amount_str(&fiat24, false).is_ok());
    assert!(validate_amount_str(&format!("0{fiat24}"), false).is_err());
    assert!(validate_amount_str("12a.50", false).is_err());
    assert!(validate_amount_str("12.", false).is_err());
    assert!(validate_amount_str("12.345", false).is_err());
    assert!(validate_amount_str("12.3a", false).is_err());

    // effective_max_quantity_with_cap & effective_cart_max_quantity (shards 6, 7): zero/negative guards.
    let now = 1_764_000_000;
    let mut sats_zero = sample_link();
    sats_zero.currency = "SATS".into();
    sats_zero.fixed_amount = Some("0".into());
    sats_zero.allow_quantity = true;
    sats_zero.max_quantity = 5;
    assert_eq!(
        effective_max_quantity_with_cap(&sats_zero, None, Some(100_000)),
        5
    );
    assert_eq!(
        effective_cart_max_quantity(&sats_zero, now, Some(100_000)),
        0
    );
    sats_zero.fixed_amount = Some("5000".into());
    assert_eq!(
        effective_max_quantity_with_cap(&sats_zero, None, Some(0)),
        5
    );
    assert_eq!(effective_cart_max_quantity(&sats_zero, now, Some(0)), 0);

    // multiply_fiat_amount & amount_to_minor_units & resolve_charge_with_qty exact floor (shards 6, 7).
    assert!(multiply_fiat_amount("JPY", "", 1).is_err());
    assert!(multiply_fiat_amount("JPY", "10a", 1).is_err());
    assert!(multiply_fiat_amount("USD", "0.00", 1).is_err());
    assert!(amount_to_minor_units("SATS", "").is_err());
    assert!(amount_to_minor_units("SATS", "12a").is_err());
    assert!(amount_to_minor_units("SATS", "0").is_err());
    assert_eq!(
        amount_to_minor_units("SATS", &crate::invoice::MAX_INVOICE_SATS.to_string()).unwrap(),
        i128::from(crate::invoice::MAX_INVOICE_SATS)
    );
    assert!(
        amount_to_minor_units("SATS", &(crate::invoice::MAX_INVOICE_SATS + 1).to_string()).is_err()
    );
    assert!(amount_to_minor_units("JPY", "").is_err());
    assert!(amount_to_minor_units("JPY", "10a").is_err());
    assert!(amount_to_minor_units("USD", "1.2.3").is_err());
    assert!(amount_to_minor_units("USD", ".50").is_err());
    assert!(amount_to_minor_units("USD", "1a.50").is_err());
    // Shard 8: 1-decimal fiat (* 10) and rejecting 3-digit fraction (`len == 2 && all_digit`).
    assert_eq!(amount_to_minor_units("USD", "12.5").unwrap(), 1250);
    assert!(amount_to_minor_units("USD", "12.123").is_err());

    // Shard 8: parse_cart_spec exact 2048 vs 2049 length and rejecting signed "+2".
    let spec_2048 = format!("{}a:1", ",".repeat(2045));
    assert_eq!(spec_2048.len(), 2048);
    assert_eq!(parse_cart_spec(&spec_2048).unwrap().len(), 1);
    let spec_2049 = format!("{}a:1", ",".repeat(2046));
    assert_eq!(spec_2049.len(), 2049);
    assert!(parse_cart_spec(&spec_2049).is_err());
    assert!(parse_cart_spec("coffee:+2").is_err());

    // Shard 8: bolt11_description_for_label exact 160-byte UTF-8 truncation boundary.
    let ascii_161 = "a".repeat(MAX_BOLT11_DESC_BYTES + 1);
    let trunc_ascii = bolt11_description_for_label(&ascii_161);
    assert_eq!(trunc_ascii.len(), MAX_BOLT11_DESC_BYTES);
    assert_eq!(trunc_ascii, format!("{}…", "a".repeat(157)));
    let emoji_162 = "☕".repeat(54); // 162 bytes (3 bytes each)
    let trunc_emoji = bolt11_description_for_label(&emoji_162);
    assert_eq!(trunc_emoji, format!("{}…", "☕".repeat(52)));

    // Shard 8: resolve_cart_charge exact MAX_CART_ITEMS (20) allowed, 21 rejected.
    let cart_links_21: Vec<PayLink> = (0..=MAX_CART_ITEMS)
        .map(|i| {
            let mut l = sample_link();
            l.id = format!("pl_cap_{i}");
            l.slug = format!("cap-{i}");
            l.title = format!("Cap {i}");
            l.currency = "SATS".into();
            l.fixed_amount = Some("1000".into());
            l.min_sats = 1000;
            l.kind = KIND_STORE.into();
            l
        })
        .collect();
    let pairs_20: Vec<(&PayLink, u32)> = cart_links_21[..MAX_CART_ITEMS]
        .iter()
        .map(|l| (l, 1))
        .collect();
    assert_eq!(
        resolve_cart_charge(&pairs_20, None, 10_000_000)
            .unwrap()
            .amount_sats,
        20_000
    );
    let pairs_21: Vec<(&PayLink, u32)> = cart_links_21.iter().map(|l| (l, 1)).collect();
    assert!(resolve_cart_charge(&pairs_21, None, 10_000_000).is_err());

    let mut floor_link = sample_link();
    floor_link.currency = "SATS".into();
    floor_link.fixed_amount = Some("2000".into());
    floor_link.min_sats = 2000;
    let exact_floor =
        resolve_charge_with_qty(&floor_link, None, None, None, None, 100_000).unwrap();
    assert_eq!(exact_floor.amount_sats, 2000);

    // format_fiat_amount & safe_image_src (shard 13).
    assert_eq!(format_fiat_amount("JPY", ""), "");
    assert_eq!(format_fiat_amount("JPY", "12a"), "12a");
    assert_eq!(format_fiat_amount("USD", "01.25"), "1.25");
    assert_eq!(format_fiat_amount("USD", "01.2a"), "01.2a");

    let mut img_link = sample_link();
    img_link.image_version = Some("a".repeat(32));
    assert!(safe_image_src(&img_link).is_some());
    img_link.image_version = Some("a".repeat(33));
    assert!(safe_image_src(&img_link).is_none());
    img_link.image_version = Some(String::new());
    assert!(safe_image_src(&img_link).is_none());
    img_link.image_version = Some("ABCDEF01".into());
    assert!(safe_image_src(&img_link).is_none());
}

#[tokio::test]
async fn mutation_gap_update_oversold_and_cart_settlement_boundaries() {
    let db = crate::db::Db::open(":memory:").unwrap();
    db.call(|conn| {
        let now = 1_764_000_000;
        let (s, _, _) = crate::store::create(conn, "Boundary Shop", None)?;

        // 1. SATS update accepts exact min_sats and exact max_sats (ceiling), rejects outside.
        let sats_link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "sats-bound".into(),
                title: "Sats Bound".into(),
                currency: "SATS".into(),
                fixed_amount: Some("5000".into()),
                min_sats: Some(2000),
                max_sats: Some(10_000),
                allow_custom: false,
                allow_quantity: true,
                stock_limit: Some(3),
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                fixed_amount: Some("2000".into()),
                ..Default::default()
            },
            now + 1
        )?
        .is_some());
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                fixed_amount: Some("10000".into()),
                ..Default::default()
            },
            now + 2
        )?
        .is_some());
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                fixed_amount: Some("1999".into()),
                ..Default::default()
            },
            now + 3
        )
        .is_err());
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                fixed_amount: Some("10001".into()),
                ..Default::default()
            },
            now + 4
        )
        .is_err());

        // 2. is_oversold_by_id & stock_limit == sold_count boundary.
        conn.execute(
            "UPDATE pay_links SET sold_count = 3 WHERE id = ?1",
            params![&sats_link.id],
        )?;
        assert!(!is_oversold_by_id(conn, &s.id, &sats_link.id)?);
        // Raising limit to 5 then lowering back to exact sold_count (3) succeeds; 2 fails.
        update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                stock_limit: Some(Some(5)),
                ..Default::default()
            },
            now + 5,
        )?;
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                stock_limit: Some(Some(3)),
                ..Default::default()
            },
            now + 6
        )?
        .is_some());
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                stock_limit: Some(Some(2)),
                ..Default::default()
            },
            now + 7
        )
        .is_err());

        // Switching to simple must fail when ONLY one store feature remains on.
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                kind: Some(KIND_SIMPLE.into()),
                stock_limit: Some(None),
                require_contact: Some(false),
                allow_quantity: Some(true),
                ..Default::default()
            },
            now + 8
        )
        .is_err());
        assert!(update(
            conn,
            &s.id,
            &sats_link.id,
            UpdatePayLink {
                kind: Some(KIND_SIMPLE.into()),
                stock_limit: Some(Some(5)),
                require_contact: Some(false),
                allow_quantity: Some(false),
                ..Default::default()
            },
            now + 9
        )
        .is_err());

        // 3. record_paid_sale_and_order with line_items (shard 11):
        //    - 1-item simple link (no store flags, no pay_link_track_order) -> NO fulfillment row!
        //    - 2-item simple links (no pay_link_track_order) -> line_items.len() > 1 forces fulfillment!
        //    - 1-item link with each individual store flag (kind=store, require_contact, stock_limit, allow_quantity)
        //      forces fulfillment, and sold_count == stock_limit is NOT oversold while sold_count > stock_limit IS.
        let simple_a = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "simple-a".into(),
                title: "Simple A".into(),
                currency: "USD".into(),
                fixed_amount: Some("5.00".into()),
                allow_custom: false,
                kind: KIND_SIMPLE.into(),
                ..Default::default()
            },
            now,
        )?;
        let simple_b = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "simple-b".into(),
                title: "Simple B".into(),
                currency: "USD".into(),
                fixed_amount: Some("6.00".into()),
                allow_custom: false,
                kind: KIND_SIMPLE.into(),
                ..Default::default()
            },
            now,
        )?;

        let make_inv = |c: &Connection, id: &str, ark: &str| -> Result<(), AppError> {
            crate::invoice::insert(
                c,
                &crate::invoice::NewInvoice {
                    id: id.into(),
                    store_id: s.id.clone(),
                    order_id: None,
                    amount_sats: 5_000,
                    fiat_currency: Some("USD".into()),
                    fiat_amount: Some("5.00".into()),
                    rate: Some("100000.00".into()),
                    rate_source: Some("test".into()),
                    rate_locked_at: Some(now),
                    ark_address: ark.into(),
                    expires_at: now + 900,
                    confs_required: 1,
                    metadata_json: "{}".into(),
                },
            )?;
            c.execute(
                "UPDATE invoices SET source = 'pay_link', status = 'paid', paid_sats = 5000, paid_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
            Ok(())
        };

        // 1-item simple link -> is_store_link stays false -> no fulfillment created.
        make_inv(conn, "inv_li_simple1", "tark1lisimple1")?;
        store_invoice_line_items(
            conn,
            &s.id,
            "inv_li_simple1",
            &[StoredLineItem {
                pay_link_id: Some(simple_a.id.clone()),
                slug: "simple-a".into(),
                title: "Simple A".into(),
                currency: "USD".into(),
                unit_amount: "5.00".into(),
                unit_amount_minor: 500,
                quantity: 1,
                line_total_display: "USD 5.00".into(),
            }],
        )?;
        let out_s1 = record_paid_sale_and_order(conn, &s.id, "inv_li_simple1", "{}", now)?;
        assert!(!out_s1.oversold);
        assert!(!out_s1.order_tracked);

        // 2-item cart of simple links -> line_items.len() > 1 -> order_tracked = true!
        make_inv(conn, "inv_li_simple2", "tark1lisimple2")?;
        store_invoice_line_items(
            conn,
            &s.id,
            "inv_li_simple2",
            &[
                StoredLineItem {
                    pay_link_id: Some(simple_a.id.clone()),
                    slug: "simple-a".into(),
                    title: "Simple A".into(),
                    currency: "USD".into(),
                    unit_amount: "5.00".into(),
                    unit_amount_minor: 500,
                    quantity: 1,
                    line_total_display: "USD 5.00".into(),
                },
                StoredLineItem {
                    pay_link_id: Some(simple_b.id.clone()),
                    slug: "simple-b".into(),
                    title: "Simple B".into(),
                    currency: "USD".into(),
                    unit_amount: "6.00".into(),
                    unit_amount_minor: 600,
                    quantity: 1,
                    line_total_display: "USD 6.00".into(),
                },
            ],
        )?;
        let out_s2 = record_paid_sale_and_order(conn, &s.id, "inv_li_simple2", "{}", now)?;
        assert!(!out_s2.oversold);
        assert!(out_s2.order_tracked);

        // Test each individual store flag on a 1-item line_items invoice (kind, require_contact, stock_limit, allow_quantity)
        // plus exact stock_limit == sold_count (not oversold) vs sold_count > stock_limit (oversold).
        for (idx, (kind_val, req_contact, stock_lim, allow_qty)) in [
            ("store", 0_i64, None::<i64>, 0_i64),
            ("simple", 1_i64, None::<i64>, 0_i64),
            ("simple", 0_i64, Some(1_i64), 0_i64),
            ("simple", 0_i64, None::<i64>, 1_i64),
        ]
        .into_iter()
        .enumerate()
        {
            let slug = format!("flag-{idx}");
            let lnk = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: slug.clone(),
                    title: format!("Flag {idx}"),
                    currency: "USD".into(),
                    fixed_amount: Some("5.00".into()),
                    allow_custom: false,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            conn.execute(
                "UPDATE pay_links
                 SET kind = ?1, require_contact = ?2, stock_limit = ?3, allow_quantity = ?4
                 WHERE id = ?5",
                params![kind_val, req_contact, stock_lim, allow_qty, &lnk.id],
            )?;
            let inv_id = format!("inv_flag_{idx}");
            make_inv(conn, &inv_id, &format!("tark1flag{idx}"))?;
            store_invoice_line_items(
                conn,
                &s.id,
                &inv_id,
                &[StoredLineItem {
                    pay_link_id: Some(lnk.id.clone()),
                    slug: slug.clone(),
                    title: format!("Flag {idx}"),
                    currency: "USD".into(),
                    unit_amount: "5.00".into(),
                    unit_amount_minor: 500,
                    quantity: 1,
                    line_total_display: "USD 5.00".into(),
                }],
            )?;
            let out = record_paid_sale_and_order(conn, &s.id, &inv_id, "{}", now)?;
            assert!(
                out.order_tracked,
                "flag {idx} (kind={kind_val}, contact={req_contact}, stock={stock_lim:?}, qty={allow_qty}) must create order"
            );
            assert!(
                !out.oversold,
                "exact sold_count == stock_limit (1) must not be oversold"
            );

            if idx == 2 {
                // Second sale pushes sold_count to 2 > stock_limit 1 -> oversold!
                make_inv(conn, "inv_flag_2_over", "tark1flag2over")?;
                store_invoice_line_items(
                    conn,
                    &s.id,
                    "inv_flag_2_over",
                    &[StoredLineItem {
                        pay_link_id: Some(lnk.id.clone()),
                        slug,
                        title: "Flag 2".into(),
                        currency: "USD".into(),
                        unit_amount: "5.00".into(),
                        unit_amount_minor: 500,
                        quantity: 1,
                        line_total_display: "USD 5.00".into(),
                    }],
                )?;
                let out_over =
                    record_paid_sale_and_order(conn, &s.id, "inv_flag_2_over", "{}", now)?;
                assert!(out_over.oversold);
                assert!(is_oversold_by_id(conn, &s.id, &lnk.id)?);
            }
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn mutation_gap_domain_escape_csv_create_and_cart_bounds() {
    // 1. valid_ascii_domain boundaries (shard 3).
    assert!(!valid_ascii_domain(""));
    assert!(!valid_ascii_domain("localhost"));
    assert!(!valid_ascii_domain(".example.com"));
    assert!(!valid_ascii_domain("example.com."));
    assert!(!valid_ascii_domain("a..example.com"));
    assert!(!valid_ascii_domain("-bad.example.com"));
    assert!(!valid_ascii_domain("bad-.example.com"));
    assert!(!valid_ascii_domain("bad_label.example.com"));
    assert!(!valid_ascii_domain("example.a"));
    assert!(!valid_ascii_domain("example.xn--a"));
    assert!(!valid_ascii_domain("example.xn--a-b"));
    // 3+ labels must be accepted (kills `<` -> `>` in `labels.len() < 2`).
    assert!(valid_ascii_domain("shop.sub.example.com"));
    assert!(valid_ascii_domain("example.io"));
    assert!(valid_ascii_domain("example.xn--p1ai"));
    // Exact label length boundary: 63 accepted, 64 rejected.
    let lbl63 = "a".repeat(63);
    let lbl64 = "a".repeat(64);
    assert!(valid_ascii_domain(&format!("{lbl63}.com")));
    assert!(!valid_ascii_domain(&format!("{lbl64}.com")));
    // Exact domain length boundary: 253 accepted, 254 rejected.
    // 63 + 1 + 63 + 1 + 63 + 1 + 57 + 1 + 3 = 253
    let d253 = format!("{lbl63}.{lbl63}.{lbl63}.{}.com", "b".repeat(57));
    assert_eq!(d253.len(), 253);
    assert!(valid_ascii_domain(&d253));
    let d254 = format!("{lbl63}.{lbl63}.{lbl63}.{}.com", "b".repeat(58));
    assert_eq!(d254.len(), 254);
    assert!(!valid_ascii_domain(&d254));

    // 2. escape_html escapes `&` as well as `< > " '` (shard 12).
    assert_eq!(
        escape_html("A & B <tag> \"q\" 's'"),
        "A &amp; B &lt;tag&gt; &quot;q&quot; &#39;s&#39;"
    );

    // 3. render_orders_csv exact boundaries (shard 12):
    //    - meta_qty == 1 uses plain `meta_title` as default_label (so a buyer note literally
    //      equal to `"Mug × 1"` is preserved, while `"Mug"` is stripped as default label).
    //    - `line_items.len() == 1` outputs `only.title` (not `"title × qty"`).
    //    - `raw_note` matching `default_label` (`"Mug × 2"`) is stripped, while a custom note
    //      is kept.
    let csv_rows = vec![
        OrdersCsvRow {
            invoice_id: "inv_q1".into(),
            handled_at: None,
            status: "paid".into(),
            amount_sats: 10_000,
            paid_sats: 10_000,
            fiat_currency: Some("USD".into()),
            fiat_amount: Some("10.00".into()),
            paid_at_ts: 1_700_000_000,
            meta_raw: r#"{"pay_link_slug":"mug","pay_link_title":"Mug","pay_link_qty":1}"#.into(),
            raw_note: Some("Mug × 1".into()),
            contact_enc: None,
            receipt_id: None,
            line_items: vec![OrdersCsvLineItem {
                title: "Mug".into(),
                slug: "mug".into(),
                quantity: 1,
            }],
        },
        OrdersCsvRow {
            invoice_id: "inv_q2_default".into(),
            handled_at: None,
            status: "paid".into(),
            amount_sats: 20_000,
            paid_sats: 20_000,
            fiat_currency: Some("USD".into()),
            fiat_amount: Some("20.00".into()),
            paid_at_ts: 1_700_000_010,
            meta_raw: r#"{"pay_link_slug":"mug","pay_link_title":"Mug","pay_link_qty":2}"#.into(),
            raw_note: Some("Mug × 2".into()),
            contact_enc: None,
            receipt_id: None,
            line_items: vec![],
        },
        OrdersCsvRow {
            invoice_id: "inv_q2_title".into(),
            handled_at: None,
            status: "paid".into(),
            amount_sats: 20_000,
            paid_sats: 20_000,
            fiat_currency: Some("USD".into()),
            fiat_amount: Some("20.00".into()),
            paid_at_ts: 1_700_000_020,
            meta_raw: r#"{"pay_link_slug":"mug","pay_link_title":"Mug","pay_link_qty":2}"#.into(),
            raw_note: Some("Mug".into()),
            contact_enc: None,
            receipt_id: None,
            line_items: vec![],
        },
    ];
    let csv_out = render_orders_csv("st_csv", &csv_rows);
    let csv_lines: Vec<&str> = csv_out
        .trim_start_matches('\u{feff}')
        .split("\r\n")
        .collect();
    // Row 1: single line item -> title is "Mug" (not "Mug × 1"), note "Mug × 1" is preserved!
    assert!(
        csv_lines[1].ends_with(",Mug,mug,1,paid,10000,10000,USD,10.00,,,Mug × 1,inv_q1,,"),
        "{}",
        csv_lines[1]
    );
    // Row 2: note == default_label ("Mug × 2") -> stripped to empty!
    assert!(
        csv_lines[2].ends_with(",,,inv_q2_default,,"),
        "{}",
        csv_lines[2]
    );
    // Row 3: note == meta_title ("Mug") -> stripped to empty!
    assert!(
        csv_lines[3].ends_with(",,,inv_q2_title,,"),
        "{}",
        csv_lines[3]
    );

    // 4. resolve_cart_charge exact min_floor and ceiling equality boundaries (shard 9).
    let mut exact_sats = sample_link();
    exact_sats.id = "pl_exact".into();
    exact_sats.slug = "exact".into();
    exact_sats.title = "Exact".into();
    exact_sats.currency = "SATS".into();
    exact_sats.fixed_amount = Some("5000".into());
    exact_sats.min_sats = 5_000;
    exact_sats.max_sats = Some(5_000);
    exact_sats.kind = KIND_STORE.into();
    let exact_res = resolve_cart_charge(&[(&exact_sats, 1)], None, 5_000).unwrap();
    assert_eq!(exact_res.amount_sats, 5_000);

    // 5. create() boundaries (shard 9):
    //    - whitespace-only fixed_amount treated as None when allow_custom = true
    //    - individual store-promotion flags (kind=store alone, stock_limit alone, allow_quantity alone)
    //    - min_sats == MAX_INVOICE_SATS allowed, MAX_INVOICE_SATS + 1 rejected
    //    - max_sats == min_sats allowed, max_sats < min_sats rejected
    //    - SATS fixed_amount == max_sats allowed, max_sats + 1 rejected
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let (s, _, _) = store::create(conn, "Create Bounds Shop", None)?;
        let now = 1_700_000_000;

        let ws_fixed = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "ws-fixed".into(),
                title: "WS Fixed".into(),
                currency: "USD".into(),
                fixed_amount: Some("   ".into()),
                allow_custom: true,
                kind: KIND_SIMPLE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(ws_fixed.fixed_amount, None);
        assert_eq!(ws_fixed.kind, KIND_SIMPLE);

        // Individual store-promotion flags (with all other store flags off):
        let by_kind = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "by-kind".into(),
                title: "By Kind".into(),
                currency: "USD".into(),
                fixed_amount: Some("10".into()),
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(by_kind.kind, KIND_STORE);

        let by_stock = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "by-stock".into(),
                title: "By Stock".into(),
                currency: "USD".into(),
                fixed_amount: Some("10".into()),
                stock_limit: Some(5),
                kind: KIND_SIMPLE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(by_stock.kind, KIND_STORE);

        let by_qty = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "by-qty".into(),
                title: "By Qty".into(),
                currency: "USD".into(),
                fixed_amount: Some("10".into()),
                allow_quantity: true,
                kind: KIND_SIMPLE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(by_qty.kind, KIND_STORE);

        // min_sats == MAX_INVOICE_SATS allowed; +1 rejected.
        let max_min = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "max-min".into(),
                title: "Max Min".into(),
                currency: "USD".into(),
                allow_custom: true,
                min_sats: Some(crate::invoice::MAX_INVOICE_SATS),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(max_min.min_sats, crate::invoice::MAX_INVOICE_SATS);
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "over-max-min".into(),
                title: "Over Max Min".into(),
                currency: "USD".into(),
                allow_custom: true,
                min_sats: Some(crate::invoice::MAX_INVOICE_SATS + 1),
                ..Default::default()
            },
            now,
        )
        .is_err());

        // max_sats == min_sats AND SATS fixed_amount == max_sats allowed; max_sats < min_sats rejected.
        let eq_bounds = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "eq-bounds".into(),
                title: "Eq Bounds".into(),
                currency: "SATS".into(),
                fixed_amount: Some("5000".into()),
                min_sats: Some(5_000),
                max_sats: Some(5_000),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(eq_bounds.min_sats, 5_000);
        assert_eq!(eq_bounds.max_sats, Some(5_000));
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "bad-max".into(),
                title: "Bad Max".into(),
                currency: "SATS".into(),
                allow_custom: true,
                min_sats: Some(5_000),
                max_sats: Some(4_999),
                ..Default::default()
            },
            now,
        )
        .is_err());
        assert!(create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "bad-sats-hi".into(),
                title: "Bad Sats Hi".into(),
                currency: "SATS".into(),
                fixed_amount: Some("5001".into()),
                min_sats: Some(5_000),
                max_sats: Some(5_000),
                ..Default::default()
            },
            now,
        )
        .is_err());
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn custom_questions_validation_answers_orders_and_ssr() {
    // Reject > 5 questions, blank labels, bad kind, and < 2 dropdown choices.
    let six: Vec<CustomQuestion> = (1..=6)
        .map(|i| CustomQuestion {
            id: String::new(),
            label: format!("Q{i}"),
            kind: "text".into(),
            options: vec![],
            required: false,
        })
        .collect();
    assert!(validate_custom_questions(&six).is_err());
    assert!(validate_custom_questions(&[CustomQuestion {
        id: String::new(),
        label: "   ".into(),
        kind: "text".into(),
        options: vec![],
        required: true,
    }])
    .is_err());
    assert!(validate_custom_questions(&[CustomQuestion {
        id: String::new(),
        label: "Size".into(),
        kind: "select".into(),
        options: vec!["Large".into(), "large".into()],
        required: true,
    }])
    .is_err());

    let valid = validate_custom_questions(&[
        CustomQuestion {
            id: String::new(),
            label: "T-shirt size".into(),
            kind: "select".into(),
            options: vec!["S".into(), "M".into(), "L".into()],
            required: true,
        },
        CustomQuestion {
            id: String::new(),
            label: "Engraving text".into(),
            kind: "text".into(),
            options: vec![],
            required: false,
        },
    ])
    .unwrap();
    assert!(valid[0].id.starts_with("q_") && is_valid_question_id(&valid[0].id));
    assert!(valid[1].id.starts_with("q_") && is_valid_question_id(&valid[1].id));
    assert_ne!(valid[0].id, valid[1].id);

    let db = Db::open(":memory:").unwrap();
    let now = 1_770_000_000;
    db.call(move |conn| {
        let (s, _, _) = store::create(conn, "Merch Shop", None)?;
        let link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "btc-tee".into(),
                title: "Bitcoin Tee".into(),
                currency: "USD".into(),
                fixed_amount: Some("30.00".into()),
                custom_questions: valid.clone(),
                ..Default::default()
            },
            now,
        )?;
        // Custom questions automatically promote to Store order tracking.
        assert_eq!(link.kind, KIND_STORE);
        assert_eq!(link.custom_questions.len(), 2);

        let q0 = &link.custom_questions[0].id;
        let q1 = &link.custom_questions[1].id;

        // Missing required answer fails; invalid dropdown choice fails; valid succeeds.
        let empty_map = HashMap::new();
        assert!(validate_question_answers(&link, &empty_map, false).is_err());
        let mut bad_opt = HashMap::new();
        bad_opt.insert(format!("q_{q0}"), "XXXL".into());
        assert!(validate_question_answers(&link, &bad_opt, false).is_err());

        let mut good = HashMap::new();
        good.insert(format!("q_{q0}"), "L".into());
        good.insert(format!("q_{q1}"), "21M".into());
        let answers = validate_question_answers(&link, &good, false)?;
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0].label, "T-shirt size");
        assert_eq!(answers[0].value, "L");
        assert_eq!(answers[1].value, "21M");

        // Cart-prefixed validation preserves item_slug and item_title.
        let mut cart_fields = HashMap::new();
        cart_fields.insert(format!("q_btc-tee__{q0}"), "M".into());
        let cart_answers = validate_question_answers(&link, &cart_fields, true)?;
        assert_eq!(cart_answers.len(), 1);
        assert_eq!(cart_answers[0].item_slug.as_deref(), Some("btc-tee"));
        assert_eq!(cart_answers[0].item_title.as_deref(), Some("Bitcoin Tee"));

        // Orders & CSV surface answers cleanly and neutralize formulas.
        let mut formula_answers = answers.clone();
        formula_answers[1].value = "=HYPERLINK(\"bad\")".into();
        let meta = serde_json::json!({
            "pay_link_id": link.id,
            "pay_link_slug": link.slug,
            "pay_link_title": link.title,
            "pay_link_qty": 1,
            "pay_link_track_order": true,
            "pay_link_answers": formula_answers,
        })
        .to_string();
        conn.execute(
            "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
             VALUES ('inv_q_ans', ?1, 'paid', 30000, 30000, 'USD', '30.00', 'ark_q1', '', ?2, ?3, ?3, 'pay_link', ?4, 'Bitcoin Tee')",
            params![s.id, now + 600, now, meta],
        )?;
        record_paid_sale_and_order(conn, &s.id, "inv_q_ans", &meta, now)?;
        let orders = list_orders(conn, &s.id, 10)?;
        assert_eq!(orders[0].answers.len(), 2);
        let csv = export_orders_csv(conn, &s.id, false)?;
        assert!(csv.contains("T-shirt size: L; Engraving text: =HYPERLINK"));

        // SSR renders question fields, q_ver fingerprint, and repopulates submitted values.
        let html = render_link_html_with_opts(
            "Merch Shop",
            None,
            &link,
            RenderLinkOpts {
                now: Some(now),
                answers: Some(&good),
                ..Default::default()
            },
        );
        assert!(html.contains(&format!(
            "name=\"q_ver\" value=\"{}\"",
            questions_fingerprint(&link.custom_questions)
        )));
        assert!(html.contains(&format!("name=\"q_{q0}\"")));
        assert!(html.contains("<option value=\"L\" selected>L</option>"));
        assert!(html.contains(&format!("name=\"q_{q1}\"")));
        assert!(html.contains("value=\"21M\""));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn scheduled_drops_and_encrypted_waitlist_lifecycle() {
    let db = Db::open(":memory:").unwrap();
    let now = 1_770_000_000;
    let opens = now + 7_200;
    let closes = now + 86_400;

    // opens_at >= closes_at is rejected.
    assert!(validate_opens_at(Some(closes), Some(closes)).is_err());
    assert!(validate_opens_at(Some(closes + 1), Some(closes)).is_err());
    assert_eq!(
        validate_opens_at(Some(opens), Some(closes)).unwrap(),
        Some(opens)
    );

    db.call(move |conn| {
        let (s, _, _) = store::create(conn, "Drop Shop", None)?;
        let drop_link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "limited-hat".into(),
                title: "Limited Hat".into(),
                currency: "USD".into(),
                fixed_amount: Some("40.00".into()),
                stock_limit: Some(10),
                opens_at: Some(opens),
                closes_at: Some(closes),
                allow_waitlist: true,
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(
            availability(&drop_link, now),
            LinkAvailability::Scheduled { opens_at: opens }
        );
        assert_eq!(
            check_availability(&drop_link, 1, now),
            Err(AvailabilityError::NotOpenYet { opens_at: opens })
        );
        assert!(!is_cart_eligible(&drop_link, now));
        assert!(!has_any_available_public(conn, &s.id, now)?);

        // Once clock reaches opens_at, drop opens for purchase and cart.
        assert_eq!(
            availability(&drop_link, opens),
            LinkAvailability::Available {
                remaining: Some(10)
            }
        );
        assert!(is_cart_eligible(&drop_link, opens));
        assert!(has_any_available_public(conn, &s.id, opens)?);

        // Waitlist: encrypted at rest, case-insensitive HMAC dedup, CSV export, clear.
        let c1 = BuyerContact {
            email: Some("Alice@Example.com".into()),
            handle: None,
        };
        assert_eq!(
            add_waitlist_entry(conn, &s.id, &drop_link.id, &c1, now)?,
            WaitlistJoinOutcome::Added
        );
        let c1_dup = BuyerContact {
            email: Some("alice@example.com".into()),
            handle: None,
        };
        assert_eq!(
            add_waitlist_entry(conn, &s.id, &drop_link.id, &c1_dup, now + 5)?,
            WaitlistJoinOutcome::AlreadyJoined
        );
        let c2 = BuyerContact {
            email: None,
            handle: Some("@satoshi".into()),
        };
        assert_eq!(
            add_waitlist_entry(conn, &s.id, &drop_link.id, &c2, now + 10)?,
            WaitlistJoinOutcome::Added
        );
        // Raw DB never stores plaintext email or handle.
        let raw_enc: String = conn.query_row(
            "SELECT contact_enc FROM pay_link_waitlist WHERE link_id = ?1 LIMIT 1",
            params![&drop_link.id],
            |r| r.get(0),
        )?;
        assert!(raw_enc.starts_with("enc:v1:"));
        assert!(!raw_enc.contains("example.com"));

        let reloaded = get_by_id(conn, &s.id, &drop_link.id)?.unwrap();
        assert_eq!(reloaded.waitlist_count, 2);
        let entries = list_waitlist_entries(conn, &s.id, &drop_link.id)?;
        assert_eq!(entries.len(), 2);
        let wl_csv = render_waitlist_csv(&entries);
        assert!(wl_csv.contains("signed_up_at,email,contact_handle"));
        assert!(wl_csv.contains("Alice@Example.com"));
        assert!(wl_csv.contains("'@satoshi"));

        // SSR shows countdown drop box + waitlist form + pay-page.js, and NO buy button.
        let drop_html = render_link_html_with_opts(
            "Drop Shop",
            None,
            &drop_link,
            RenderLinkOpts {
                now: Some(now),
                ..Default::default()
            },
        );
        assert!(drop_html.contains("data-drop-at="));
        assert!(drop_html.contains("/pay/limited-hat/waitlist"));
        assert!(drop_html.contains("/assets/pay-page.js"));
        assert!(!drop_html.contains("Pay USD 40.00 with Bitcoin"));

        assert_eq!(clear_waitlist(conn, &s.id, &drop_link.id)?, 2);
        assert!(list_waitlist_entries(conn, &s.id, &drop_link.id)?.is_empty());

        // Email validation rejects URL query/fragment/percent delimiters (`?`, `&`, `#`, `%`).
        for bad_email in [
            "user?subject=hi@example.com",
            "user&bcc=evil@example.com",
            "user#frag@example.com",
            "user%3f@example.com",
        ] {
            assert!(
                validate_buyer_contact(true, Some(bad_email), None).is_err(),
                "must reject mailto-injectable email: {bad_email}"
            );
        }

        // Atomic try_join_waitlist_tx handles disabled, missing, live, and open drops cleanly.
        set_enabled(conn, true)?;
        assert!(matches!(
            try_join_waitlist_tx(conn, "does-not-exist", &c1, now)?,
            WaitlistSubmitOutcome::NotFound
        ));
        assert!(matches!(
            try_join_waitlist_tx(conn, "limited-hat", &c1, now)?,
            WaitlistSubmitOutcome::Joined(WaitlistJoinOutcome::Added, _)
        ));
        assert!(matches!(
            try_join_waitlist_tx(conn, "limited-hat", &c1, opens)?,
            WaitlistSubmitOutcome::NotOpen(_)
        ));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn multi_photo_gallery_append_delete_compact_reorder_and_ssr() {
    let db = Db::open(":memory:").unwrap();
    let now = 1_770_000_000;
    let imgs: Vec<PayLinkImage> = (0..6)
        .map(|i| sanitize_item_image(&png_of_exact_size(100 + i * 10)).unwrap())
        .collect();

    db.call(move |conn| {
        let (s, _, _) = store::create(conn, "Gallery Shop", None)?;
        let link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "sneakers".into(),
                title: "Orange Sneakers".into(),
                currency: "USD".into(),
                fixed_amount: Some("95.00".into()),
                ..Default::default()
            },
            now,
        )?;

        // Append 5 photos -> succeeds; 6th append is rejected.
        let mut cur = link.clone();
        for img in imgs.iter().take(5) {
            cur = store_sanitized_image_slot(
                conn,
                &s.id,
                &link.id,
                ImageSlotTarget::Append,
                img,
                now,
            )?
            .unwrap();
        }
        assert_eq!(cur.image_versions.len(), 5);
        assert_eq!(cur.image_version.as_deref(), Some(imgs[0].version.as_str()));
        assert!(store_sanitized_image_slot(
            conn,
            &s.id,
            &link.id,
            ImageSlotTarget::Append,
            &imgs[5],
            now,
        )
        .is_err());

        // All 5 slots are listed in list_active_photo_slots and readable by slot.
        let slots = list_active_photo_slots(conn)?;
        for slot in 0u8..5 {
            assert!(slots.contains(&("sneakers".to_string(), slot)));
            let got = get_image_by_slug_slot(conn, "sneakers", slot)?.unwrap();
            assert_eq!(got.version, imgs[usize::from(slot)].version);
        }
        assert!(get_image_by_slug_slot(conn, "sneakers", 5)?.is_none());

        // Reorder: move slot 2 to cover (slot 0).
        cur = reorder_images(conn, &s.id, &link.id, &[2, 0, 1, 3, 4], now)?.unwrap();
        assert_eq!(cur.image_version.as_deref(), Some(imgs[2].version.as_str()));
        assert_eq!(cur.image_versions[1], imgs[0].version);
        // Invalid permutation rejected.
        assert!(reorder_images(conn, &s.id, &link.id, &[0, 0, 1, 2, 3], now).is_err());

        // SSR gallery renders thumbnails + counter + pay-page.js.
        let html = render_link_html_with_opts(
            "Gallery Shop",
            None,
            &cur,
            RenderLinkOpts {
                now: Some(now),
                ..Default::default()
            },
        );
        assert!(html.contains("data-gallery"));
        assert!(html.contains("1 / 5"));
        assert!(html.contains("/pay/sneakers/image?n=4&v="));
        assert!(html.contains("/assets/pay-page.js"));

        // Deleting cover (slot 0) promotes slot 1 -> cover and compacts to 4 photos.
        cur = delete_image_slot(conn, &s.id, &link.id, ImageDeleteTarget::Slot(0), now)?.unwrap();
        assert_eq!(cur.image_versions.len(), 4);
        assert_eq!(cur.image_version.as_deref(), Some(imgs[0].version.as_str()));

        // Delete all clears cover and gallery.
        cur = delete_image_slot(conn, &s.id, &link.id, ImageDeleteTarget::All, now)?.unwrap();
        assert!(cur.image_versions.is_empty());
        assert_eq!(cur.image_version, None);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn customer_ux_drop_availability_preview_directory_gallery_and_cart_questions() {
    let db = Db::open(":memory:").unwrap();
    let now = 1_770_000_000;
    let imgs: Vec<PayLinkImage> = (0..2)
        .map(|i| sanitize_item_image(&png_of_exact_size(100 + i * 10)).unwrap())
        .collect();

    db.call(move |conn| {
        let (s, _, _) = store::create(conn, "Drop & Craft", None)?;

        // 1. Exhausted stock takes priority over a future opens_at drop timestamp.
        let mut sold_drop = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "sold-drop".into(),
                title: "Sold Drop".into(),
                currency: "USD".into(),
                fixed_amount: Some("30.00".into()),
                stock_limit: Some(5),
                opens_at: Some(now + 3600),
                allow_waitlist: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        sold_drop.sold_count = 5;
        assert_eq!(availability(&sold_drop, now), LinkAvailability::SoldOut);

        // 2. Partial pre-sales on a scheduled drop show remaining stock, shipping note,
        //    data-server-now, and top-level directory nav + cart pill.
        let mut partial_drop = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "print-drop".into(),
                title: "Numbered Print".into(),
                currency: "USD".into(),
                fixed_amount: Some("45.00".into()),
                shipping_amount: Some("6.00".into()),
                shipping_note: Some("Ships in rigid mailer — US only.".into()),
                stock_limit: Some(10),
                opens_at: Some(now + 7200),
                allow_waitlist: true,
                show_in_directory: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        partial_drop.sold_count = 3;
        assert_eq!(
            availability(&partial_drop, now),
            LinkAvailability::Scheduled {
                opens_at: now + 7200
            }
        );
        let drop_html = render_link_html_with_opts(
            "Drop & Craft",
            None,
            &partial_drop,
            RenderLinkOpts {
                now: Some(now),
                storefront_href: Some("/pay"),
                storefront_cart_enabled: true,
                ..Default::default()
            },
        );
        assert!(drop_html.contains("Limited release: 7 available"));
        assert!(drop_html.contains("Ships in rigid mailer — US only."));
        assert!(drop_html.contains(&format!("data-server-now=\"{now}\"")));
        assert!(drop_html.contains("href=\"/pay\">← All items</a>"));
        assert!(drop_html.contains("id=\"cart-header-pill\""));
        assert!(drop_html.contains("/assets/pay-cart.js"));

        // 3. Directory /pay emits data-drop-date + UTC fallback and loads pay-page.js.
        let dir_html = render_directory_html_full(
            "Drop & Craft",
            None,
            &[partial_drop.clone()],
            false,
            false,
            Some(now),
            None,
        );
        assert!(dir_html.contains(&format!("data-drop-date=\"{}\"", now + 7200)));
        assert!(dir_html.contains("UTC</span>"));
        assert!(dir_html.contains("/assets/pay-page.js"));

        // 4. Multi-photo gallery uses role="group", required questions emit .req-mark,
        //    cart questions use <fieldset><legend class="sr-only">, and cart dropdown
        //    validation errors name the item.
        let mut jacket = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "craft-jacket".into(),
                title: "Craft Jacket".into(),
                currency: "USD".into(),
                fixed_amount: Some("90.00".into()),
                kind: KIND_STORE.into(),
                custom_questions: vec![CustomQuestion {
                    id: String::new(),
                    label: "Size".into(),
                    kind: "select".into(),
                    options: vec!["Small".into(), "Large".into()],
                    required: true,
                }],
                ..Default::default()
            },
            now,
        )?;
        for img in &imgs {
            jacket = store_sanitized_image_slot(
                conn,
                &s.id,
                &jacket.id,
                ImageSlotTarget::Append,
                img,
                now,
            )?
            .unwrap();
        }
        let jacket_html = render_link_html_with_opts(
            "Drop & Craft",
            None,
            &jacket,
            RenderLinkOpts {
                now: Some(now),
                ..Default::default()
            },
        );
        assert!(jacket_html.contains("role=\"group\" aria-label=\"Product photos\""));
        assert!(!jacket_html.contains("role=\"list\""));
        assert!(jacket_html.contains("class=\"req-mark\" aria-hidden=\"true\"> *</span>"));

        let cart_html = render_cart_html(
            "Drop & Craft",
            None,
            &[CartReviewItem {
                link: jacket.clone(),
                quantity: 1,
                max_quantity: 5,
                unit_display: "USD 90.00".into(),
                line_total_display: "USD 90.00".into(),
                unit_minor: 9000,
                shipping_minor: 0,
                shipping_display: None,
            }],
            &[],
            RenderCartOpts::default(),
        );
        assert!(cart_html.contains(
            "<fieldset class=\"cart-row-questions\" data-cart-row-questions><legend class=\"sr-only\">Craft Jacket details</legend>"
        ));

        let mut bad_fields = HashMap::new();
        bad_fields.insert(
            format!("q_craft-jacket__{}", jacket.custom_questions[0].id),
            "XXL".into(),
        );
        let err = validate_question_answers(&jacket, &bad_fields, true)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("Choose one of the listed options for \"Size\" for Craft Jacket."),
            "unexpected error: {err}"
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pre_rc_storefront_visibility_cart_guard_and_waitlist_privacy() {
    let db = Db::open(":memory:").unwrap();
    let now = 1_770_000_000;

    db.call(move |conn| {
        let (s, _, _) = store::create(conn, "Pre-RC Store", None)?;
        assert!(!has_any_visible_public(conn, &s.id, now)?);

        // 1. Unlisted and closed items do not make /pay visibly populated, and
        //    unlisted items never render "Add to cart" even if cart_enabled=true.
        let unlisted = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "secret-item".into(),
                title: "Secret Item".into(),
                currency: "SATS".into(),
                fixed_amount: Some("5000".into()),
                show_in_directory: false,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert!(!has_any_visible_public(conn, &s.id, now)?);
        let unlisted_html = render_link_html_with_opts(
            "Pre-RC Store",
            None,
            &unlisted,
            RenderLinkOpts {
                now: Some(now),
                cart_enabled: true,
                storefront_cart_enabled: true,
                ..Default::default()
            },
        );
        assert!(
            !unlisted_html.contains("id=\"item-add-cart-btn\""),
            "unlisted item must never show Add to cart: {unlisted_html}"
        );

        let _closed = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "past-event".into(),
                title: "Past Event".into(),
                currency: "SATS".into(),
                fixed_amount: Some("5000".into()),
                closes_at: Some(now - 60),
                show_in_directory: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert!(!has_any_visible_public(conn, &s.id, now)?);

        // 2. A scheduled public drop makes /pay visible (even while not yet buyable),
        //    and its footer uses waitlist privacy copy rather than checkout order copy.
        let drop_link = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "soon-drop".into(),
                title: "Soon Drop".into(),
                currency: "SATS".into(),
                fixed_amount: Some("8000".into()),
                opens_at: Some(now + 3600),
                allow_waitlist: true,
                require_contact: true,
                show_in_directory: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert!(has_any_visible_public(conn, &s.id, now)?);
        assert!(!has_any_available_public(conn, &s.id, now)?);

        let drop_html = render_link_html_with_opts(
            "Pre-RC Store",
            None,
            &drop_link,
            RenderLinkOpts {
                now: Some(now),
                ..Default::default()
            },
        );
        assert!(
            drop_html.contains("Waitlist contact is used only for this item."),
            "{drop_html}"
        );
        assert!(
            !drop_html.contains("Contact info is used only to fulfill your order."),
            "{drop_html}"
        );

        // 3. storefront_sibling_flags keeps cart chrome accurate for buyable,
        //    scheduled, and unlisted items.
        let item_a = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "item-a".into(),
                title: "Item A".into(),
                currency: "SATS".into(),
                fixed_amount: Some("5000".into()),
                show_in_directory: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        let item_b = create(
            conn,
            &s.id,
            CreatePayLink {
                slug: "item-b".into(),
                title: "Item B".into(),
                currency: "SATS".into(),
                fixed_amount: Some("6000".into()),
                show_in_directory: true,
                kind: KIND_STORE.into(),
                ..Default::default()
            },
            now,
        )?;
        assert_eq!(
            storefront_sibling_flags(conn, &s.id, &drop_link, now, 10_000_000)?,
            SiblingNavFlags {
                has_other_active: true,
                cart_enabled: false,
                storefront_cart: true,
            }
        );
        assert_eq!(
            storefront_sibling_flags(conn, &s.id, &item_a, now, 10_000_000)?,
            SiblingNavFlags {
                has_other_active: true,
                cart_enabled: true,
                storefront_cart: true,
            }
        );
        assert_eq!(
            storefront_sibling_flags(conn, &s.id, &item_b, now, 10_000_000)?,
            SiblingNavFlags {
                has_other_active: true,
                cart_enabled: true,
                storefront_cart: true,
            }
        );
        assert_eq!(
            storefront_sibling_flags(conn, &s.id, &unlisted, now, 10_000_000)?,
            SiblingNavFlags {
                has_other_active: false,
                cart_enabled: false,
                storefront_cart: false,
            }
        );

        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn cart_required_fields_attributes_and_item_button_placement() {
    let mut item_req = sample_link();
    item_req.id = "pl_sticker_a".into();
    item_req.slug = "sticker-a".into();
    item_req.title = "Sticker A".into();
    item_req.currency = "USD".into();
    item_req.fixed_amount = Some("1.99".into());
    item_req.require_contact = true;
    item_req.allow_note = true;
    item_req.allow_quantity = true;
    item_req.max_quantity = 5;
    item_req.custom_questions = vec![CustomQuestion {
        id: "q1".into(),
        label: "Sticker Size".into(),
        kind: "select".into(),
        required: true,
        options: vec!["Small 2 inch".into(), "Big 3 inch".into()],
    }];

    let mut item_opt = sample_link();
    item_opt.id = "pl_sticker_b".into();
    item_opt.slug = "sticker-b".into();
    item_opt.title = "Sticker B".into();
    item_opt.currency = "USD".into();
    item_opt.fixed_amount = Some("2.99".into());
    item_opt.require_contact = false;
    item_opt.custom_questions = vec![CustomQuestion {
        id: "q2".into(),
        label: "Gift note".into(),
        kind: "text".into(),
        required: false,
        options: Vec::new(),
    }];

    let dir_html = render_directory_html_full(
        "Sticker Shop",
        None,
        &[item_req.clone(), item_opt.clone()],
        false,
        false,
        None,
        None,
    );
    let card_a_start = dir_html.find("data-slug=\"sticker-a\"").unwrap();
    let card_a_end = dir_html[card_a_start..].find("</div>").unwrap() + card_a_start;
    let card_a = &dir_html[card_a_start..card_a_end];
    assert!(
        card_a.contains("data-has-req-questions=\"1\""),
        "required question item must emit data-has-req-questions: {card_a}"
    );
    assert!(
        card_a.contains("data-require-contact=\"1\""),
        "require_contact item must emit data-require-contact: {card_a}"
    );

    let card_b_start = dir_html.find("data-slug=\"sticker-b\"").unwrap();
    let card_b_end = dir_html[card_b_start..].find("</div>").unwrap() + card_b_start;
    let card_b = &dir_html[card_b_start..card_b_end];
    assert!(
        !card_b.contains("data-has-req-questions"),
        "optional-only question item must not emit data-has-req-questions: {card_b}"
    );
    assert!(
        !card_b.contains("data-require-contact"),
        "non-contact item must not emit data-require-contact: {card_b}"
    );

    let item_html = render_link_html_with_opts(
        "Sticker Shop",
        None,
        &item_req,
        RenderLinkOpts {
            storefront_href: Some("/pay"),
            cart_enabled: true,
            ..Default::default()
        },
    );
    let q_pos = item_html.find("class=\"questions-box\"").unwrap();
    let c_pos = item_html.find("class=\"contact-box\"").unwrap();
    let n_pos = item_html.find("id=\"note\"").unwrap();
    let cart_pos = item_html.find("id=\"item-cart-box\"").unwrap();
    let pay_pos = item_html.find("id=\"pay-submit-btn\"").unwrap();
    assert!(
        q_pos < c_pos && c_pos < n_pos && n_pos < cart_pos && cart_pos < pay_pos,
        "Add to cart must sit below questions, contact, and note, and above direct Pay button"
    );
    assert!(item_html.contains("id=\"item-cart-req-hint\""));
    assert!(item_html.contains("id=\"contact-saved-hint\""));
    assert!(item_html.contains("data-require-contact=\"1\""));
}
