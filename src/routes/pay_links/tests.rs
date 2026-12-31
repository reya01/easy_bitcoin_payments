use super::is_cross_site_post;
use axum::http::{header, HeaderMap, HeaderValue};

#[test]
fn rejects_non_same_origin_sec_fetch_site_and_bad_origins() {
    let base = "https://pay.example.com";

    for bad_sfs in ["cross-site", "same-site", "none", ""] {
        let mut h = HeaderMap::new();
        h.insert("sec-fetch-site", HeaderValue::from_str(bad_sfs).unwrap());
        assert!(
            is_cross_site_post(&h, base),
            "Sec-Fetch-Site: {bad_sfs:?} must be refused"
        );
    }

    for bad_origin in [
        "null",
        "not-a-url",
        "https://evil.example",
        "http://pay.example.com",
        "https://pay.example.com:8443",
        "https://sub.pay.example.com",
    ] {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
        h.insert(header::ORIGIN, HeaderValue::from_str(bad_origin).unwrap());
        assert!(
            is_cross_site_post(&h, base),
            "Origin: {bad_origin:?} must be refused"
        );
    }

    let mut ok = HeaderMap::new();
    ok.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    ok.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
    ok.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://pay.example.com"),
    );
    assert!(!is_cross_site_post(&ok, base));

    // Browsers send Origin: null + Sec-Fetch-Site: same-origin on HTML
    // form POSTs when Referrer-Policy: no-referrer is active (e.g. privacy
    // extensions or cached pages). Same-origin Sec-Fetch-Site vouches for
    // it, while cross-site + Origin: null is still rejected.
    let mut ok_null_same_origin = HeaderMap::new();
    ok_null_same_origin.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    ok_null_same_origin.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
    ok_null_same_origin.insert(header::ORIGIN, HeaderValue::from_static("null"));
    assert!(!is_cross_site_post(&ok_null_same_origin, base));

    let mut bad_null_cross_site = HeaderMap::new();
    bad_null_cross_site.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
    bad_null_cross_site.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
    bad_null_cross_site.insert(header::ORIGIN, HeaderValue::from_static("null"));
    assert!(is_cross_site_post(&bad_null_cross_site, base));

    // Loopback dev/test servers work over http with matching Host/Origin.
    let mut local = HeaderMap::new();
    local.insert(header::HOST, HeaderValue::from_static("localhost:3000"));
    local.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://localhost:3000"),
    );
    assert!(!is_cross_site_post(&local, "http://localhost:3000"));
}

#[test]
fn fuzz_is_cross_site_post() {
    use crate::fuzz::{cases, Rng};

    let sfs_seeds: &[&[u8]] = &[
        b"same-origin",
        b"cross-site",
        b"same-site",
        b"none",
        b"SAME-ORIGIN",
        b"",
    ];
    let origin_seeds: &[&[u8]] = &[
        b"https://pay.example.com",
        b"http://pay.example.com",
        b"https://evil.example",
        b"https://pay.example.com:8443",
        b"null",
        b"javascript:alert(1)",
        b"ftp://pay.example.com",
        b"http://localhost:3000",
    ];
    let host_seeds: &[&[u8]] = &[
        b"pay.example.com",
        b"pay.example.com:443",
        b"evil.example",
        b"pay.example.com@evil.example",
        b"pay.example.com/evil",
        b"localhost:3000",
    ];
    let bases = [
        "https://pay.example.com",
        "http://localhost:3000",
        "not-a-url",
    ];

    for case in 0..cases(600) {
        let mut rng = Rng::for_case(0xC055_517E, case);
        let base = bases[rng.below(bases.len() as u64) as usize];

        let mut h = HeaderMap::new();
        let sfs_bytes = if rng.below(3) == 0 {
            None
        } else if rng.below(2) == 0 {
            let seed = sfs_seeds[rng.below(sfs_seeds.len() as u64) as usize];
            Some(rng.mutate(seed))
        } else {
            Some(rng.bytes(32))
        };
        if let Some(ref b) = sfs_bytes {
            if let Ok(v) = HeaderValue::from_bytes(b) {
                h.insert("sec-fetch-site", v);
            }
        }
        if rng.below(3) != 0 {
            let ob = if rng.below(2) == 0 {
                let seed = origin_seeds[rng.below(origin_seeds.len() as u64) as usize];
                rng.mutate(seed)
            } else {
                rng.bytes(64)
            };
            if let Ok(v) = HeaderValue::from_bytes(&ob) {
                h.insert(header::ORIGIN, v);
            }
        }
        if rng.below(3) != 0 {
            let hb = if rng.below(2) == 0 {
                let seed = host_seeds[rng.below(host_seeds.len() as u64) as usize];
                rng.mutate(seed)
            } else {
                rng.bytes(48)
            };
            if let Ok(v) = HeaderValue::from_bytes(&hb) {
                h.insert(header::HOST, v);
            }
        }

        // Must never panic on arbitrary headers.
        let blocked = is_cross_site_post(&h, base);

        // Invariant 1: any present non-same-origin Sec-Fetch-Site MUST block.
        if let Some(v) = h.get("sec-fetch-site") {
            let is_same = v
                .to_str()
                .ok()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("same-origin"));
            if !is_same {
                assert!(
                    blocked,
                    "case {case}: bad Sec-Fetch-Site {v:?} was not blocked"
                );
            }
        }

        // Invariant 2: Origin: null without Sec-Fetch-Site: same-origin MUST block.
        if let Some(orig) = h.get(header::ORIGIN) {
            if orig
                .to_str()
                .ok()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("null"))
            {
                let has_sfs_same = h.get("sec-fetch-site").is_some_and(|v| {
                    v.to_str()
                        .ok()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case("same-origin"))
                });
                if !has_sfs_same {
                    assert!(
                        blocked,
                        "case {case}: Origin: null without same-origin SFS was not blocked"
                    );
                }
            }
        }

        // Invariant 3: HTTP downgrade against an HTTPS public_base_url MUST block
        // even if Host matches the Origin.
        let mut downgrade = HeaderMap::new();
        downgrade.insert(header::HOST, HeaderValue::from_static("pay.example.com"));
        downgrade.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://pay.example.com"),
        );
        assert!(
            is_cross_site_post(&downgrade, "https://pay.example.com"),
            "case {case}: HTTP downgrade must be blocked"
        );
    }
}

#[test]
fn plain_http_lan_pow_bypass_covers_lan_hosts_and_blocks_public_spoof() {
    let lan_cfg = crate::config::Config {
        public_base_url: "http://localhost:8080".into(),
        ..Default::default()
    };
    for (host, ip) in [
        ("192.168.1.50:8080", "192.168.1.10"),
        ("[fd00::1]:8080", "fd00:1:2:3::/64"),
        ("pay.local:8080", "192.168.1.10"),
        ("pay.lan:8080", "10.0.0.5"),
        ("ebp.home.arpa:8080", "192.168.1.10"),
        ("bitcoin.internal:8080", "192.168.1.10"),
        ("shopbox:8080", "192.168.1.10"),
    ] {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        assert!(
            super::is_plain_http_lan(&lan_cfg, &h, ip),
            "expected LAN bypass for host={host}, ip={ip}"
        );
    }

    // Loopback still runs PoW so local tests exercise the full flow.
    let mut lo = HeaderMap::new();
    lo.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
    assert!(!super::is_plain_http_lan(&lan_cfg, &lo, "127.0.0.1"));

    // Spoofing Host: 192.168.1.5 against a public-hostname server must NOT skip PoW.
    let pub_cfg = crate::config::Config {
        public_base_url: "http://pay.example.com".into(),
        ..Default::default()
    };
    let mut spoof = HeaderMap::new();
    spoof.insert(header::HOST, HeaderValue::from_static("192.168.1.5"));
    assert!(!super::is_plain_http_lan(&pub_cfg, &spoof, "172.17.0.1"));

    // Public IPv6 literals must NEVER be misclassified as LAN hostnames.
    let pub_v6_cfg = crate::config::Config {
        public_base_url: "http://[2001:db8::1]:8080".into(),
        ..Default::default()
    };
    assert!(!super::is_plain_http_lan(&pub_v6_cfg, &spoof, "172.17.0.1"));
    for bad_host in [
        "[2606:4700:4700::1111]:8080",
        "2606:4700:4700::1111",
        "3232235777",
    ] {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(bad_host).unwrap());
        assert!(
            !super::is_plain_http_lan(&lan_cfg, &h, "192.168.1.10"),
            "public IPv6 / decimal IPv4 host={bad_host} must not skip PoW"
        );
    }

    // Proxy headers or trust_proxy_headers must disable plain-HTTP LAN bypass.
    let proxy_cfg = crate::config::Config {
        public_base_url: "http://localhost:8080".into(),
        trust_proxy_headers: true,
        ..Default::default()
    };
    assert!(!super::is_plain_http_lan(
        &proxy_cfg,
        &spoof,
        "192.168.1.10"
    ));
    for hdr in [
        "x-forwarded-for",
        "x-forwarded-host",
        "x-real-ip",
        "forwarded",
        "x-forwarded-proto",
    ] {
        let mut h = spoof.clone();
        h.insert(
            axum::http::header::HeaderName::from_static(hdr),
            HeaderValue::from_static("pay.example.com"),
        );
        assert!(
            !super::is_plain_http_lan(&lan_cfg, &h, "192.168.1.10"),
            "proxy header {hdr} must disable plain-HTTP LAN bypass"
        );
    }

    let https_cfg = crate::config::Config {
        public_base_url: "https://localhost:8080".into(),
        ..Default::default()
    };
    assert!(!super::is_plain_http_lan(
        &https_cfg,
        &spoof,
        "192.168.1.10"
    ));
}

#[test]
fn lan_ip_and_hostname_helpers_enforce_exact_private_ranges() {
    for priv_ip in [
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.1.1",
        "169.254.1.1",
        "fc00::1",
        "fd00::1",
        "fdff::1",
        "fe80::1",
        "fe81::1",
        "febf::1",
        "[fe80::1]/64",
    ] {
        assert!(
            super::is_private_lan_ip(priv_ip),
            "{priv_ip} should be private LAN IP"
        );
    }
    for pub_ip in [
        "172.15.255.255",
        "172.32.0.1",
        "127.0.0.1",
        "8.8.8.8",
        "fbff::1",
        "fe00::1",
        "fec0::1",
        "2001:db8::1",
        "::1",
        "not-an-ip",
    ] {
        assert!(
            !super::is_private_lan_ip(pub_ip),
            "{pub_ip} must not be private LAN IP"
        );
    }

    for ok_host in [
        "my-shop.local",
        "my-box",
        "pay-1.lan",
        "fe80::1",
        "[fc00::1]",
    ] {
        assert!(
            super::is_lan_hostname(ok_host),
            "{ok_host} should be LAN hostname"
        );
    }
    for bad_host in [
        "",
        "localhost",
        "127.0.0.1",
        "[::1]",
        "pay.example.com",
        "my_box",
        "shop/1",
    ] {
        assert!(
            !super::is_lan_hostname(bad_host),
            "{bad_host} must not be LAN hostname"
        );
    }
}

#[test]
fn create_link_request_defaults_currency_to_sats_and_allow_custom_to_true() {
    let req: super::CreateLinkRequest =
        serde_json::from_str(r#"{"slug":"coffee","title":"Coffee"}"#).unwrap();
    assert_eq!(req.currency, "SATS");
    assert!(req.allow_custom);
    assert!(!req.allow_quantity);
    assert_eq!(req.max_quantity, None);
    assert_eq!(req.stock_limit, None);
    assert_eq!(req.closes_at, None);
    assert!(req.show_in_directory);
    assert!(!req.hide_when_sold_out);
    assert_eq!(req.sort_order, 0);
    assert!(!req.require_contact);
    assert_eq!(req.kind, crate::pay_links::KIND_SIMPLE);
    assert_eq!(req.shipping_amount, None);
    assert_eq!(req.shipping_note, None);
    assert!(req.custom_questions.is_empty());
    assert_eq!(req.opens_at, None);
    assert!(!req.allow_waitlist);
}

#[test]
fn update_link_request_distinguishes_omitted_from_explicit_null() {
    let omitted: super::UpdateLinkRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(omitted.fixed_amount, None);
    assert_eq!(omitted.stock_limit, None);
    assert_eq!(omitted.opens_at, None);
    assert_eq!(omitted.closes_at, None);
    assert_eq!(omitted.return_url, None);
    assert_eq!(omitted.require_contact, None);
    assert_eq!(omitted.kind, None);
    assert_eq!(omitted.shipping_amount, None);
    assert_eq!(omitted.shipping_note, None);
    assert_eq!(omitted.custom_questions, None);
    assert_eq!(omitted.allow_waitlist, None);

    let cleared: super::UpdateLinkRequest = serde_json::from_str(
        r#"{"stock_limit":null,"opens_at":null,"closes_at":null,"return_url":null,"shipping_amount":null,"shipping_note":null}"#,
    )
    .unwrap();
    assert_eq!(cleared.stock_limit, Some(None));
    assert_eq!(cleared.opens_at, Some(None));
    assert_eq!(cleared.closes_at, Some(None));
    assert_eq!(cleared.return_url, Some(None));
    assert_eq!(cleared.shipping_amount, Some(None));
    assert_eq!(cleared.shipping_note, Some(None));

    let set: super::UpdateLinkRequest = serde_json::from_str(
        r#"{"fixed_amount":"19.50","stock_limit":25,"opens_at":1790000000,"closes_at":1800000000,"return_url":"https://example.com/ok","sort_order":-5,"require_contact":true,"kind":"store","shipping_amount":"5.00","shipping_note":"US 48 states only","allow_waitlist":true,"custom_questions":[{"label":"Size","kind":"select","required":true,"options":["S","M","L"]}]}"#,
    )
    .unwrap();
    assert_eq!(set.fixed_amount.as_deref(), Some("19.50"));
    assert_eq!(set.stock_limit, Some(Some(25)));
    assert_eq!(set.opens_at, Some(Some(1_790_000_000)));
    assert_eq!(set.closes_at, Some(Some(1_800_000_000)));
    assert_eq!(
        set.return_url,
        Some(Some("https://example.com/ok".to_string()))
    );
    assert_eq!(set.sort_order, Some(-5));
    assert_eq!(set.require_contact, Some(true));
    assert_eq!(set.kind.as_deref(), Some("store"));
    assert_eq!(set.shipping_amount, Some(Some("5.00".to_string())));
    assert_eq!(
        set.shipping_note,
        Some(Some("US 48 states only".to_string()))
    );
    assert_eq!(set.allow_waitlist, Some(true));
    assert_eq!(set.custom_questions.as_ref().map(Vec::len), Some(1));
}

#[test]
fn pay_link_image_cache_generation_and_budget_bounds() {
    use std::collections::HashSet;
    use std::sync::Arc;

    assert_eq!(super::MAX_CACHED_IMAGE_BYTES, 8_388_608);

    let cache = super::PayLinkImageCache::new();
    let gen0 = match cache.lookup("coffee", 0) {
        super::ImageCacheLookup::Miss(g) => g,
        _ => panic!("cold cache must miss"),
    };
    let img = Arc::new(super::CachedPayLinkImage::new(
        "image/png",
        vec![0x89, b'P', b'N', b'G'],
    ));
    let mut slots = HashSet::new();
    slots.insert(("coffee".to_string(), 0u8));
    slots.insert(("coffee".to_string(), 1u8));
    cache.populate_if_unchanged(
        gen0,
        slots.clone(),
        Some((("coffee".to_string(), 0u8), img.clone())),
    );

    assert!(matches!(
        cache.lookup("coffee", 0),
        super::ImageCacheLookup::Hit(_)
    ));
    // Slot 1 is known active but not yet loaded -> Miss, not NotFound.
    assert!(matches!(
        cache.lookup("coffee", 1),
        super::ImageCacheLookup::Miss(g) if g == gen0
    ));
    // Slot 2 or unknown slug -> NotFound without touching SQLite.
    assert!(matches!(
        cache.lookup("coffee", 2),
        super::ImageCacheLookup::NotFound
    ));
    assert!(matches!(
        cache.lookup("unknown-slug", 0),
        super::ImageCacheLookup::NotFound
    ));

    // Invalidating bumps generation so stale cold reads cannot repopulate either enabled or disabled.
    cache.invalidate_all();
    let gen1 = match cache.lookup("coffee", 0) {
        super::ImageCacheLookup::Miss(g) => g,
        _ => panic!("invalidated cache must miss"),
    };
    assert_ne!(gen0, gen1);

    cache.populate_if_unchanged(gen0, slots, Some((("coffee".to_string(), 0u8), img)));
    assert!(matches!(
        cache.lookup("coffee", 0),
        super::ImageCacheLookup::Miss(g) if g == gen1
    ));

    cache.populate_disabled_if_unchanged(gen0);
    assert!(matches!(
        cache.lookup("coffee", 0),
        super::ImageCacheLookup::Miss(g) if g == gen1
    ));

    cache.populate_disabled_if_unchanged(gen1);
    assert!(matches!(
        cache.lookup("coffee", 0),
        super::ImageCacheLookup::NotFound
    ));
}

#[tokio::test]
async fn evaluate_cart_inputs_budget_boundaries() {
    use crate::pay_links::{self, CartItemInput, CreatePayLink, KIND_STORE};

    let db = crate::db::Db::open(":memory:").unwrap();
    db.call(|conn| {
        let now = 1_764_000_000;
        let (s, _, _) = crate::store::create(conn, "Budget Shop", None)?;
        for (slug, title, max_q) in [
            ("bulk-a", "Bulk A", 50u32),
            ("bulk-b", "Bulk B", 50u32),
            ("cap-five", "Cap Five", 5u32),
            ("cap-ten", "Cap Ten", 10u32),
        ] {
            pay_links::create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: slug.into(),
                    title: title.into(),
                    currency: "USD".into(),
                    fixed_amount: Some("1.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(max_q),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
        }

        // 1. budget (5) < max_qty (10) -> clamped by cart total budget.
        let eval_lt = super::evaluate_cart_inputs(
            conn,
            &s.id,
            &[
                CartItemInput {
                    slug: "bulk-a".into(),
                    quantity: 50,
                },
                CartItemInput {
                    slug: "bulk-b".into(),
                    quantity: 45,
                },
                CartItemInput {
                    slug: "cap-ten".into(),
                    quantity: 10,
                },
            ],
            now,
            10_000_000,
        )?;
        assert_eq!(eval_lt.review_items.len(), 3);
        assert_eq!(eval_lt.review_items[2].quantity, 5);
        assert!(eval_lt.notices.iter().any(|n| n.contains(
            "Quantity for Cap Ten was adjusted to 5 (cart is limited to 100 total units)."
        )));

        // 2. budget (5) == max_qty (5) -> clamped by item max_quantity, NOT cart total budget.
        let eval_eq = super::evaluate_cart_inputs(
            conn,
            &s.id,
            &[
                CartItemInput {
                    slug: "bulk-a".into(),
                    quantity: 50,
                },
                CartItemInput {
                    slug: "bulk-b".into(),
                    quantity: 45,
                },
                CartItemInput {
                    slug: "cap-five".into(),
                    quantity: 10,
                },
            ],
            now,
            10_000_000,
        )?;
        assert_eq!(eval_eq.review_items.len(), 3);
        assert_eq!(eval_eq.review_items[2].quantity, 5);
        assert!(eval_eq
            .notices
            .iter()
            .any(|n| n == "Quantity for Cap Five was adjusted to 5."));
        assert!(!eval_eq
            .notices
            .iter()
            .any(|n| n.contains("100 total units")));

        // 3. budget == 0 -> third item removed with budget-exhausted notice.
        let eval_zero = super::evaluate_cart_inputs(
            conn,
            &s.id,
            &[
                CartItemInput {
                    slug: "bulk-a".into(),
                    quantity: 50,
                },
                CartItemInput {
                    slug: "bulk-b".into(),
                    quantity: 50,
                },
                CartItemInput {
                    slug: "cap-five".into(),
                    quantity: 1,
                },
            ],
            now,
            10_000_000,
        )?;
        assert_eq!(eval_zero.review_items.len(), 2);
        assert!(eval_zero
            .notices
            .iter()
            .any(|n| n.contains("Cap Five was removed")));
        Ok(())
    })
    .await
    .unwrap();
}
