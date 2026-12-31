use crate::common::{owner_session, serve_with, serve_with_rates};
use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::invoice;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::util::now_unix;

#[tokio::test]
async fn accounting_exports_value_payments_by_their_kept_price_and_leave_the_old_files_alone() {
    let client = reqwest::Client::new();
    let (base, state, store_id, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    let at = 1_795_000_000_i64; // 18 November 2026
    state
        .db
        .call(move |c| {
            for (id, sats, paid, fiat) in [
                ("inv_a", 25_000_i64, 25_000_i64, Some(("USD", "16.75", "67000.00"))),
                ("inv_b", 25_000, 10_000, Some(("USD", "16.75", "67000.00"))),
                ("inv_c", 30_000, 30_000, Some(("EUR", "18.60", "62000.00"))),
                ("inv_d", 5_000, 5_000, None),
                ("inv_e", 5_000, 0, Some(("USD", "3.35", "67000.00"))),
            ] {
                invoice::insert(
                    c,
                    &invoice::NewInvoice {
                        id: id.to_string(),
                        store_id: store_id.clone(),
                        order_id: Some(format!("wc-{id}")),
                        amount_sats: sats,
                        fiat_currency: fiat.map(|f| f.0.to_string()),
                        fiat_amount: fiat.map(|f| f.1.to_string()),
                        rate: fiat.map(|f| f.2.to_string()),
                        rate_source: None,
                        rate_locked_at: None,
                        ark_address: format!("ark1q{id}"),
                        expires_at: at + 1200,
                        confs_required: 1,
                        metadata_json: "{}".to_string(),
                    },
                )?;
                c.execute(
                    "UPDATE invoices SET paid_sats = ?1, paid_at = ?2, created_at = ?2 WHERE id = ?3",
                    rusqlite::params![paid, at, id],
                )?;
            }
            c.execute(
                "INSERT INTO settlements (id, kind, amount_sats, destination, status, created_at)
                 VALUES ('t1', 'sweep_ark', 40000, 'ark1testdestination', 'broadcast', ?1)",
                [at + 60],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let get = |path: &str, token: &str| {
        client
            .get(format!("{base}{path}"))
            .header("host", "localhost")
            .bearer_auth(token)
            .send()
    };

    assert_eq!(
        get("/api/v1/admin/exports/summary", "wrong")
            .await
            .unwrap()
            .status(),
        401
    );
    let summary: serde_json::Value = get("/api/v1/admin/exports/summary", "adm1n")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(summary["payments"], 4);
    assert_eq!(summary["without_price"], 1);
    assert_eq!(summary["currencies"][0]["code"], "USD");
    // In dollars the euro payment and the one made in sats would be estimates.
    assert_eq!(summary["currencies"][0]["estimated"], 2);
    assert_eq!(summary["currencies"][0]["not_valued"], 0);

    let qb = get(
        "/api/v1/admin/exports/quickbooks.csv?dates=us&tz=0",
        "adm1n",
    )
    .await
    .unwrap();
    assert_eq!(qb.status(), 200);
    // Every payment is in the file: two at the price they were made at, and two
    // (the euro one and the one made in sats) as labelled estimates.
    assert_eq!(qb.headers()["x-ebp-included"], "4");
    assert_eq!(qb.headers()["x-ebp-estimated"], "2");
    assert_eq!(qb.headers()["x-ebp-without-price"], "0");
    assert!(qb.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains("ebp-quickbooks-usd.csv"));
    let text = qb.text().await.unwrap();
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows[0], "Date,Description,Amount");
    assert!(
        rows.iter()
            .any(|r| r.starts_with("11/18/2026,") && r.ends_with(",16.75")),
        "{text}"
    );
    assert!(
        rows.iter().any(|r| r.ends_with(",6.70")),
        "part paid at the kept price: {text}"
    );
    // 30,000 sats at the 67,000 on record, and 5,000 sats made in sats.
    assert!(
        rows.iter()
            .any(|r| r.ends_with(",20.10") && r.contains("estimated value: please check")),
        "{text}"
    );
    assert!(
        rows.iter()
            .any(|r| r.ends_with(",3.35") && r.contains("estimated value: please check")),
        "{text}"
    );
    assert_eq!(
        text.matches("estimated value: please check").count(),
        2,
        "only the guesses are labelled: {text}"
    );
    assert!(
        text.contains("67000.00 USD per bitcoin"),
        "an estimate says which price it used: {text}"
    );

    let xero = get("/api/v1/admin/exports/xero.csv?currency=eur", "adm1n")
        .await
        .unwrap();
    assert_eq!(xero.headers()["x-ebp-included"], "4");
    assert_eq!(xero.headers()["x-ebp-estimated"], "3");
    let text = xero.text().await.unwrap();
    assert!(text.starts_with("Date,Amount,Payee,Description,Reference"));
    assert!(text.contains("2026-11-18,18.60,"), "{text}");
    assert!(
        text.contains("2026-11-18,15.50,"),
        "25,000 sats at 62,000: {text}"
    );

    // No pound price is on record anywhere: every payment is still in the file,
    // with the amount left blank and a note to look the price up.
    let gbp = get("/api/v1/admin/exports/quickbooks.csv?currency=GBP", "adm1n")
        .await
        .unwrap();
    assert_eq!(gbp.headers()["x-ebp-included"], "4");
    assert_eq!(gbp.headers()["x-ebp-estimated"], "0");
    assert_eq!(gbp.headers()["x-ebp-without-price"], "4");
    let text = gbp.text().await.unwrap();
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows.len(), 5, "{text}");
    assert!(
        rows[1..]
            .iter()
            .all(|r| r.contains("value not found: please look up the price") && r.ends_with(',')),
        "{text}"
    );

    // The older "estimates to check" file is gone: each estimate says which price
    // it used in the file itself.
    assert_eq!(
        get("/api/v1/admin/exports/estimates.csv", "adm1n")
            .await
            .unwrap()
            .status(),
        404
    );

    let monthly = get("/api/v1/admin/exports/monthly.csv?currency=USD", "adm1n")
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        monthly.contains("2026-11,4,70000,23.45,USD,1,1,5000,1,40000,2,23.45,46.90,0,0"),
        "{monthly}"
    );

    // Limits and mistakes.
    let none = get(
        "/api/v1/admin/exports/quickbooks.csv?from=2026-12-01",
        "adm1n",
    )
    .await
    .unwrap()
    .text()
    .await
    .unwrap();
    assert_eq!(none.trim(), "Date,Description,Amount");
    for bad in [
        "quickbooks.csv?currency=dollars",
        "quickbooks.csv?from=yesterday",
    ] {
        let r = get(&format!("/api/v1/admin/exports/{bad}"), "adm1n")
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{bad}");
    }
    assert_eq!(
        get("/api/v1/admin/exports/other.csv", "adm1n")
            .await
            .unwrap()
            .status(),
        404
    );

    // The older payments file keeps its exact columns.
    let old = get("/api/v1/admin/settlements.csv", "adm1n")
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(old.starts_with("\u{feff}date,type,group,amount_sats,status,destination,txid,fiat_currency,fiat_amount,rate,rate_source,note"));
}

#[tokio::test]
async fn a_held_back_transfer_shows_as_sent_once_a_later_transfer_went_out() {
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    state
        .db
        .call(|c| {
            for (id, kind, sats, status, at) in [
                ("w1", "sweep_ark", 168_i64, "waiting", 1_000_i64),
                ("s1", "sweep_ark", 16_339, "broadcast", 2_000),
                ("w2", "sweep_onchain", 900, "waiting", 3_000),
                ("f1", "sweep_ark", 500, "failed", 4_000),
            ] {
                c.execute(
                    "INSERT INTO settlements (id, kind, amount_sats, destination, status, created_at)
                     VALUES (?1,?2,?3,'ark1testdestination',?4,?5)",
                    rusqlite::params![id, kind, sats, status, at],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let list: Vec<serde_json::Value> = client
        .get(format!("{base}/api/v1/admin/settlements?group=transfers"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let later = |sats: i64| {
        list.iter()
            .find(|x| x["amount_sats"] == sats)
            .map(|x| {
                (
                    x["status"].as_str().unwrap().to_string(),
                    x["sent_later"].as_bool().unwrap(),
                )
            })
            .unwrap()
    };
    assert_eq!(
        later(168),
        ("waiting".into(), true),
        "a later transfer went out"
    );
    assert_eq!(
        later(900),
        ("waiting".into(), false),
        "nothing has gone out since (a failure does not count)"
    );
    assert_eq!(later(16_339), ("broadcast".into(), false));
    assert_eq!(later(500), ("failed".into(), false));

    // Home's status answer (which the doctor report is made from) says it too.
    let status: serde_json::Value = client
        .get(format!("{base}/api/v1/admin/status"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let held = |sats: i64| {
        status["recent_settlements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["amount_sats"] == sats)
            .map(|x| x["sent_later"].as_bool().unwrap())
            .unwrap()
    };
    assert!(held(168), "{status}");
    assert!(!held(900) && !held(16_339), "{status}");

    // The transfers file says the same, in a new last column; `status` is as it was.
    let csv = client
        .get(format!("{base}/api/v1/admin/settlements.csv"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let row = |sats: &str| {
        csv.lines()
            .find(|l| l.contains(&format!(",{sats},")))
            .unwrap_or_else(|| panic!("no row for {sats}: {csv}"))
            .to_string()
    };
    assert!(csv.lines().next().unwrap().ends_with(",note,sent_later"));
    assert!(
        row("168").contains(",waiting,") && row("168").ends_with(",Sent later"),
        "{csv}"
    );
    assert!(row("900").ends_with(','), "still waiting: {csv}");
    assert!(row("16339").ends_with(','), "{csv}");
    assert!(row("500").ends_with(','), "{csv}");
}

#[tokio::test]
async fn the_transfers_file_lists_transfers_and_upkeep_oldest_first_and_needs_the_admin() {
    let client = reqwest::Client::new();
    let (base, state, _store, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    state
        .db
        .call(|c| {
            for (id, kind, sats, dest, status, detail, at) in [
                ("t2", "sweep_ark", 150_000_i64, "ark1testdestination", "broadcast", None, 2_000_i64),
                ("t1", "renew", 4_000, "ark1testdestination", "broadcast", None, 1_000),
                ("t3", "sweep_onchain", 60_000, "bc1qtestdestination", "failed", Some("=HYPERLINK(\"x\")"), 3_000),
            ] {
                c.execute(
                    "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    rusqlite::params![id, kind, sats, dest, status, detail, at],
                )?;
            }
            c.execute(
                "UPDATE settlements SET fiat_currency='USD', fiat_amount='90.00', rate='60000.00', rate_source='median(a)' WHERE id='t2'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let no = client
        .get(format!("{base}/api/v1/admin/settlements.csv"))
        .header("host", "localhost")
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(no.status(), 401);

    let res = client
        .get(format!("{base}/api/v1/admin/settlements.csv"))
        .header("host", "localhost")
        .bearer_auth("adm1n")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/csv"));
    assert_eq!(res.headers()["cache-control"], "no-store");
    let csv = res.text().await.unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert!(lines[0].ends_with("date,type,group,amount_sats,status,destination,txid,fiat_currency,fiat_amount,rate,rate_source,note,sent_later"));
    assert_eq!(lines.len(), 4, "a header and three rows: {csv}");
    assert!(lines[1].contains("Routine wallet upkeep,routine upkeep,4000,broadcast"));
    assert!(
        lines[2].contains("Transfer to your wallet (Ark),transfer to your wallet,150000,broadcast")
    );
    // The line that was written with a price carries it; older lines are blank.
    assert!(
        lines[2].contains(",ark1testdestination,,USD,90.00,60000.00,median(a),"),
        "{csv}"
    );
    assert!(lines[1].contains(",ark1testdestination,,,,,,"), "{csv}");
    assert!(lines[3].contains("Transfer to your wallet (on-chain)"));
    assert!(
        !csv.contains(",=HYPERLINK") && !csv.contains("\"=HYPERLINK"),
        "a formula in a note is defused: {csv}"
    );
}

/// An invoice made in sats keeps the day's USD price next to it, so the bookkeeping
/// files can show a labelled estimate later; with no price on hand it keeps nothing
/// and the invoice is made all the same. One priced in a currency needs no estimate.
#[tokio::test]
async fn a_sats_invoice_keeps_the_days_usd_price_for_the_bookkeeping_files() {
    async fn made_with(rates: RateService, body: serde_json::Value) -> Option<serde_json::Value> {
        let client = reqwest::Client::new();
        let (base, state, _store, _key) = serve_with_rates(Config::default(), rates).await;
        let (cookie, csrf) = owner_session(&base, &state).await;
        let post = |path: &str, body: serde_json::Value| {
            client
                .post(format!("{base}{path}"))
                .header("host", "localhost")
                .header("cookie", &cookie)
                .header("x-ebp-csrf", &csrf)
                .json(&body)
        };
        let on = post(
            "/api/v1/admin/invoices/enabled",
            serde_json::json!({"enabled": true}),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(on.status(), 200);
        let res = post("/api/v1/admin/invoices", body).send().await.unwrap();
        assert_eq!(res.status(), 201);
        let made: serde_json::Value = res.json().await.unwrap();
        let id = made["id"].as_str().unwrap().to_string();
        let meta: String = state
            .db
            .call(move |c| {
                Ok(c.query_row(
                    "SELECT metadata_json FROM invoices WHERE id = ?1",
                    rusqlite::params![id],
                    |r| r.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&meta)
            .unwrap()
            .get("est_price")
            .cloned()
    }

    // In sats, with a price on hand: the USD price is kept.
    let kept = made_with(
        RateService::seeded_for_tests(&[("USD", 40_000.0)]),
        serde_json::json!({"sats": 25_000}),
    )
    .await
    .expect("the price should be kept");
    assert_eq!(kept["currency"], "USD");
    assert_eq!(kept["rate"], "40000.00");
    assert!(kept["at"].as_i64().is_some_and(|t| t > 0), "{kept}");

    // In sats, with no price: nothing is kept, and the invoice still works.
    assert!(
        made_with(RateService::new(), serde_json::json!({"sats": 25_000}))
            .await
            .is_none()
    );

    // Priced in euros: the invoice itself holds the price, so nothing extra is kept.
    assert!(made_with(
        RateService::seeded_for_tests(&[("USD", 40_000.0), ("EUR", 36_000.0)]),
        serde_json::json!({"fiat": {"amount": "10.00", "currency": "EUR"}}),
    )
    .await
    .is_none());
}

/// Home shows how much this server has received: every payment counted to an order or
/// invoice, added up by the server. Money that could not be counted is not in it.
#[tokio::test]
async fn home_gets_the_total_received_from_counted_payments_only() {
    let client = reqwest::Client::new();
    let (base, state, store_id, _key) = serve_with(Config {
        admin_token: Some("adm1n".to_string()),
        ..Config::default()
    })
    .await;
    let status = || async {
        client
            .get(format!("{base}/api/v1/admin/status"))
            .header("host", "localhost")
            .bearer_auth("adm1n")
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let st = status().await;
    assert_eq!(st["counters"]["received_sats_total"], 0);
    assert_eq!(st["counters"]["payments_counted"], 0);
    assert_eq!(
        st["counters"]["milestone_sats"], 0,
        "no milestone before the first payment"
    );

    state
        .db
        .call(move |conn| {
            invoice::insert(
                conn,
                &invoice::NewInvoice {
                    id: "inv_total".to_string(),
                    store_id,
                    order_id: Some("wc-total".to_string()),
                    amount_sats: 30_000,
                    fiat_currency: None,
                    fiat_amount: None,
                    rate: None,
                    rate_source: None,
                    rate_locked_at: None,
                    ark_address: "ark1qtotal".to_string(),
                    expires_at: now_unix() + 600,
                    confs_required: 1,
                    metadata_json: "{}".to_string(),
                },
            )?;
            for (id, sats) in [("p1", 10_000_i64), ("p2", 20_000)] {
                conn.execute(
                    "INSERT INTO payments (id, invoice_id, rail, amount_sats, vtxo_id, detected_at)
                     VALUES (?1, 'inv_total', 'ark', ?2, ?1, 1)",
                    rusqlite::params![id, sats],
                )?;
            }
            conn.execute(
                "INSERT INTO unmatched_payments (id, address, rail, amount_sats, reason, detected_at, created_at)
                 VALUES ('u1', 'ark1qnowhere', 'ark', 5000, 'unknown_address', 1, 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let st = status().await;
    assert_eq!(
        st["counters"]["received_sats_total"], 30_000,
        "the uncounted 5,000 is not in it"
    );
    assert_eq!(st["counters"]["payments_counted"], 2);
    assert_eq!(
        st["counters"]["milestone_sats"], 1,
        "the first payment is the first milestone"
    );
}
