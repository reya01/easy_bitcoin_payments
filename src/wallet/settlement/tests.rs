use super::*;
use crate::wallet::barkd::mock;

/// Most tests only mock the calls their scenario needs; an unmocked
/// `/wallet/rounds` or `/exits/status/live` answers 200 `[]` (no active rounds
/// or exits), while any test that mocks it explicitly (including an error) is
/// untouched.
fn spawn_settlement<F>(
    respond: F,
) -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<mock::Recorded>>>,
)
where
    F: Fn(&mock::Recorded) -> (u16, String) + Send + Sync + 'static,
{
    mock::spawn(move |req| {
        let answer = respond(req);
        if matches!(
            req.route(),
            "/api/v1/wallet/rounds" | "/api/v1/exits/status/live"
        ) && answer.0 == 404
        {
            (200, "[]".to_string())
        } else {
            answer
        }
    })
}

fn test_config(destination: Option<&str>) -> Arc<Config> {
    Arc::new(Config {
        settlement_destination: destination.map(str::to_string),
        renewal_lead_time_secs: 604_800,
        ..Config::default()
    })
}

/// An engine that sends to `destination` (none: sweeping stays off).
fn test_engine(
    client: crate::wallet::barkd::BarkdClient,
    db: Db,
    destination: Option<&str>,
) -> SettlementEngine {
    SettlementEngine::new(client, db, test_config(destination))
}

#[tokio::test]
async fn sweeps_to_the_payout_address_saved_in_settings() {
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#.to_string()),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 150000}"#.to_string()),
        "/api/v1/wallet/send" => (200, r#"{"sent": true}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    // No address in the server configuration; one saved through the page.
    db.call(|c| {
        crate::payout::set_initial(
            c,
            "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh",
            "test",
        )
    })
    .await
    .unwrap();
    let engine = test_engine(client, db.clone(), None);
    let report = engine.tick().await.unwrap();
    assert_eq!(report.swept_sats, Some(150_000));
    let destination = {
        let requests = recorded.lock().unwrap();
        let send = requests
            .iter()
            .find(|r| r.route() == "/api/v1/wallet/send")
            .expect("send recorded");
        let body: serde_json::Value = serde_json::from_str(&send.body).unwrap();
        body["destination"].clone()
    };
    assert_eq!(
        destination,
        "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"
    );
}

#[tokio::test]
async fn sweeps_the_whole_till_via_ark_send() {
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#.to_string()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 150000}"#.to_string(),
        ),
        "/api/v1/wallet/send" => (200, r#"{"sent": true}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(
        client,
        db.clone(),
        Some("tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"),
    );
    let report = engine.tick().await.unwrap();
    assert_eq!(report.swept_sats, Some(150_000));

    // Scope the guard so it is dropped before the awaited DB call below
    // (clippy::await_holding_lock; also just correct hygiene).
    let (send_is_post, destination, amount_sats) = {
        let requests = recorded.lock().unwrap();
        let send = requests
            .iter()
            .find(|r| r.route() == "/api/v1/wallet/send")
            .expect("send recorded");
        let body: serde_json::Value = serde_json::from_str(&send.body).unwrap();
        (
            send.method == "POST",
            body["destination"].clone(),
            body["amount_sat"].clone(),
        )
    };
    assert!(send_is_post);
    assert_eq!(
        destination,
        "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"
    );
    assert_eq!(amount_sats, 150_000);

    let rows: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM settlements WHERE kind = 'sweep_ark' AND status = 'broadcast' AND amount_sats = 150000",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn an_address_for_the_wrong_network_is_refused_and_nothing_is_sent() {
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#.to_string()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 150000}"#.to_string(),
        ),
        "/api/v1/wallet/send" => (200, r#"{"sent": true}"#.to_string()),
        "/api/v1/wallet/offboard/vtxos" => (200, r#"{"ok": true}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    // A real-money (mainnet) address on a test-mode server.
    let engine = test_engine(
        client,
        db.clone(),
        Some("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"),
    );
    let report = engine.tick().await.unwrap();
    assert_eq!(report.swept_sats, None);
    assert!(report
        .sweep_refused
        .as_deref()
        .unwrap_or("")
        .contains("test mode"));
    {
        let requests = recorded.lock().unwrap();
        assert!(
            !requests
                .iter()
                .any(|r| r.route().contains("send") || r.route().contains("offboard")),
            "nothing may be sent to a refused address"
        );
    }
    let rows: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM settlements WHERE kind = 'sweep_refused' AND status = 'failed'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(rows, 1);
    // A second tick does not pile up identical rows.
    engine.tick().await.unwrap();
    let rows: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM settlements WHERE kind = 'sweep_refused'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

/// A refusal that stopped mattering (nothing left to send) and then comes
/// back is recorded again: Home and the alerts must not miss the second one.
#[tokio::test]
async fn a_refusal_that_comes_back_after_a_quiet_spell_is_recorded_again() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let high = Arc::new(AtomicBool::new(true));
    let high_in_mock = high.clone();
    let (base, _recorded) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#.to_string()),
        "/api/v1/wallet/balance" => {
            let sats = if high_in_mock.load(Ordering::SeqCst) { 150_000 } else { 1_000 };
            (200, format!(r#"{{"spendable_sat": {sats}}}"#))
        }
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    // A real-money address on a test-mode server: always refused.
    let engine = test_engine(
        client,
        db.clone(),
        Some("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"),
    );
    let count = |db: Db| async move {
        db.call(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM settlements WHERE kind = 'sweep_refused'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap()
    };
    engine.tick().await.unwrap();
    engine.tick().await.unwrap();
    assert_eq!(count(db.clone()).await, 1, "the same refusal is one line");
    // The balance falls under the minimum: nothing to send for a while.
    high.store(false, Ordering::SeqCst);
    engine.tick().await.unwrap();
    // Money arrives again and the same address is refused again.
    high.store(true, Ordering::SeqCst);
    engine.tick().await.unwrap();
    assert_eq!(
        count(db.clone()).await,
        2,
        "the returning refusal is recorded"
    );
}

/// A send that keeps failing is one line that stays fresh, not a new line
/// every cycle; a new reason or a success in between starts a new line.
#[tokio::test]
async fn a_send_that_keeps_failing_is_one_line_that_stays_fresh() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // 0 = error A, 1 = error B, 2 = the send works.
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_in_mock = mode.clone();
    let (base, _recorded) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#.to_string()),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 150000}"#.to_string()),
        "/api/v1/wallet/send" => match mode_in_mock.load(Ordering::SeqCst) {
            0 => (500, "problem A".to_string()),
            1 => (500, "problem B".to_string()),
            _ => (200, r#"{"sent": true}"#.to_string()),
        },
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(
        client,
        db.clone(),
        Some("tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"),
    );
    let count = |status: &'static str| {
        let db = db.clone();
        async move {
            db.call(move |conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM settlements WHERE kind = 'sweep_ark' AND status = ?1",
                    params![status],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap()
        }
    };

    // The same failure three times in a row: one line.
    for _ in 0..3 {
        let report = engine.tick().await.unwrap();
        assert_eq!(report.swept_sats, None);
    }
    assert_eq!(count("failed").await, 1);

    // Make that line old, then fail again: still one line, and it is
    // fresh again (so Home still shows the failure as the latest event).
    db.call(|conn| {
        conn.execute("UPDATE settlements SET created_at = created_at - 1000", [])?;
        Ok(())
    })
    .await
    .unwrap();
    engine.tick().await.unwrap();
    assert_eq!(count("failed").await, 1);
    let newest: i64 = db
        .call(|conn| {
            Ok(conn.query_row("SELECT MAX(created_at) FROM settlements", [], |r| r.get(0))?)
        })
        .await
        .unwrap();
    assert!(
        newest >= now_unix() - 100,
        "the repeated failure was not refreshed"
    );

    // A different reason is a new line.
    mode.store(1, Ordering::SeqCst);
    engine.tick().await.unwrap();
    assert_eq!(count("failed").await, 2);

    // The send works: a sent line. Failing again with the first reason is
    // a new line, because something else happened in between.
    mode.store(2, Ordering::SeqCst);
    let report = engine.tick().await.unwrap();
    assert_eq!(report.swept_sats, Some(150_000));
    assert_eq!(count("broadcast").await, 1);
    mode.store(0, Ordering::SeqCst);
    engine.tick().await.unwrap();
    assert_eq!(count("failed").await, 3);
}

#[tokio::test]
async fn onchain_destinations_offboard_only_the_excess_vtxos() {
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#.to_string()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 150000}"#.to_string(),
        ),
        "/api/v1/fees/onchain" => (200, r#"{"fast_sat_per_vb": 20, "regular_sat_per_vb": 10, "slow_sat_per_vb": 5}"#.to_string()),
        "/api/v1/wallet/offboard/vtxos" => (200, "{}".to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(
        client,
        db.clone(),
        Some("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"),
    );
    let report = engine.tick().await.unwrap();
    assert_eq!(report.swept_sats, Some(150_000));

    let requests = recorded.lock().unwrap();
    let offboard = requests
        .iter()
        .find(|r| r.route() == "/api/v1/wallet/offboard/vtxos")
        .expect("offboard recorded");
    assert_eq!(offboard.method, "POST");
    let body: serde_json::Value = serde_json::from_str(&offboard.body).unwrap();
    assert_eq!(
        body["address"],
        "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"
    );
    assert_eq!(body["vtxos"][0], "v1");
    assert!(
        !requests
            .iter()
            .any(|r| r.route() == "/api/v1/wallet/offboard/all"),
        "must not offboard the whole till"
    );
}

#[tokio::test]
async fn money_on_the_server_for_emergency_fees_is_never_moved_by_a_sweep() {
    // 20,000 sats of regular Bitcoin sit on the server (the money an
    // emergency withdrawal would pay its fees from). A sweep, manual or
    // automatic, may only offboard Ark coins: nothing may touch that balance.
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#.to_string()),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 150000}"#.to_string()),
        "/api/v1/fees/onchain" => (200, r#"{"fast_sat_per_vb": 20, "regular_sat_per_vb": 10, "slow_sat_per_vb": 5}"#.to_string()),
        "/api/v1/wallet/offboard/vtxos" => (200, "{}".to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(
        client,
        db.clone(),
        Some("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"),
    );
    engine.tick().await.unwrap();
    engine.sweep_now().await.unwrap();

    let requests = recorded.lock().unwrap();
    let moving: Vec<String> = requests
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| r.route().to_string())
        .filter(|r| r != "/api/v1/onchain/sync")
        .collect();
    assert!(
        moving.iter().all(|r| r == "/api/v1/wallet/offboard/vtxos"),
        "a sweep may only offboard Ark coins, saw {moving:?}"
    );
    for banned in [
        "/onchain/drain",
        "/onchain/send",
        "/wallet/offboard/all",
        "/exits/",
    ] {
        assert!(
            !requests
                .iter()
                .any(|r| r.method != "GET" && r.route().contains(banned)),
            "a sweep must never POST to {banned}"
        );
    }
}

// ---- the journal for sends whose outcome is unknown ----

const JOURNAL_ARK: &str =
    "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";

/// A wallet holding 50,000 sats in one Ark coin. `send_mode`: 0 = the send
/// answer cannot be read (outcome unknown), 1 = refused (a clear no), 2 = ok.
/// `in_history` puts a matching send in the wallet's history.
fn journal_mock(
    send_mode: Arc<std::sync::atomic::AtomicUsize>,
    in_history: Arc<std::sync::atomic::AtomicBool>,
) -> (
    String,
    Arc<std::sync::Mutex<Vec<crate::wallet::barkd::mock::Recorded>>>,
) {
    use std::sync::atomic::Ordering;
    spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 50000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (
            200,
            r#"{"total_sat": 0, "trusted_spendable_sat": 0}"#.to_string(),
        ),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 50000}"#.to_string()),
        "/api/v1/wallet/rounds" => (200, "[]".to_string()),
        "/api/v1/wallet/send" => match send_mode.load(Ordering::SeqCst) {
            0 => (200, "this is not json".to_string()),
            1 => (400, r#"{"message": "bad destination"}"#.to_string()),
            _ => (200, r#"{"message": "ok"}"#.to_string()),
        },
        r if r.contains("history") => {
            if in_history.load(Ordering::SeqCst) {
                let now = chrono::Utc::now().to_rfc3339();
                (
                    200,
                    format!(
                        r#"[{{"intended_balance_sat": -50000, "status": "successful", "subsystem": {{"kind": "send"}}, "sent_to": [{{"destination": {{"type": "ark", "value": "{JOURNAL_ARK}"}}, "amount_sat": 50000}}], "time": {{"completed_at": "{now}"}}}}]"#
                    ),
                )
            } else {
                (200, "[]".to_string())
            }
        }
        _ => (404, "{}".to_string()),
    }
    })
}

fn sends(rec: &Arc<std::sync::Mutex<Vec<crate::wallet::barkd::mock::Recorded>>>) -> usize {
    rec.lock()
        .unwrap()
        .iter()
        .filter(|r| r.route() == "/api/v1/wallet/send")
        .count()
}

async fn journal_status(db: &Db) -> Vec<String> {
    db.call(|c| {
        let mut st = c.prepare("SELECT status FROM settlements ORDER BY created_at, rowid")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn an_unreadable_send_answer_is_unknown_pauses_every_send_and_alerts_once() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(0));
    let hist = Arc::new(AtomicBool::new(false));
    let (base, rec) = journal_mock(mode.clone(), hist);
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, JOURNAL_ARK);
    let report = engine.tick().await.unwrap();
    assert!(report.swept_sats.is_none());
    assert!(report
        .sweep_refused
        .as_deref()
        .unwrap()
        .contains("may or may not"));
    assert_eq!(journal_status(&db).await, vec!["unknown"]);
    assert_eq!(sends(&rec), 1);
    // The send would work now, but nothing is sent while the outcome is unclear:
    // not by the timer, not by the button.
    mode.store(2, Ordering::SeqCst);
    engine.tick().await.unwrap();
    let report = engine.sweep_now().await.unwrap();
    assert!(report
        .sweep_refused
        .as_deref()
        .unwrap()
        .contains("may or may not"));
    assert_eq!(sends(&rec), 1, "an unknown send is never retried");
    assert!(db.call(|c| Ok(transfer_unknown_showing(c))).await.unwrap());
    let notices = db
        .call(|c| Ok(crate::settings::get(c, "alert_notices")?.unwrap_or_default()))
        .await
        .unwrap();
    assert_eq!(notices, "transfer_unknown");
}

#[tokio::test]
async fn the_owner_saying_it_did_not_arrive_lets_sending_resume() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(0));
    let (base, rec) = journal_mock(mode.clone(), Arc::new(AtomicBool::new(false)));
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, JOURNAL_ARK);
    engine.tick().await.unwrap();
    mode.store(2, Ordering::SeqCst);
    assert!(db.call(|c| resolve_unsettled(c, false)).await.unwrap());
    assert!(
        !db.call(|c| resolve_unsettled(c, false)).await.unwrap(),
        "nothing left to settle"
    );
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(50_000));
    assert_eq!(sends(&rec), 2);
    assert_eq!(journal_status(&db).await, vec!["failed", "broadcast"]);
}

#[tokio::test]
async fn the_owner_saying_it_arrived_settles_it_as_sent() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    let mode = Arc::new(AtomicUsize::new(0));
    let (base, _rec) = journal_mock(mode, Arc::new(AtomicBool::new(false)));
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, JOURNAL_ARK);
    engine.tick().await.unwrap();
    assert!(db.call(|c| resolve_unsettled(c, true)).await.unwrap());
    assert_eq!(journal_status(&db).await, vec!["broadcast"]);
    assert!(!db.call(|c| Ok(transfer_unknown_showing(c))).await.unwrap());
}

#[tokio::test]
async fn one_matching_movement_in_the_wallet_history_settles_it_without_the_owner() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(0));
    let hist = Arc::new(AtomicBool::new(false));
    let (base, rec) = journal_mock(mode.clone(), hist.clone());
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, JOURNAL_ARK);
    engine.tick().await.unwrap();
    assert_eq!(journal_status(&db).await, vec!["unknown"]);
    assert_eq!(sends(&rec), 1);
    // The wallet's history now shows the send going out.
    hist.store(true, Ordering::SeqCst);
    mode.store(1, Ordering::SeqCst); // any new send would be refused: only the settling is under test
    engine.tick().await.unwrap();
    // Settling ends this check: the coin list and balance were read before the history,
    // so nothing is sent from them (the next check reads everything fresh).
    assert_eq!(sends(&rec), 1, "no send in the same check that settled");
    let first: (String, String) = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT status, detail FROM settlements ORDER BY created_at, rowid LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(first.0, "broadcast");
    assert!(first.1.contains("wallet history"), "{}", first.1);
    assert!(!db.call(|c| Ok(transfer_unknown_showing(c))).await.unwrap());
}

#[tokio::test]
async fn a_clear_refusal_is_a_plain_failure_and_leaves_no_unclear_line() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    let mode = Arc::new(AtomicUsize::new(1));
    let (base, rec) = journal_mock(mode, Arc::new(AtomicBool::new(false)));
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, JOURNAL_ARK);
    engine.tick().await.unwrap();
    engine.tick().await.unwrap();
    assert_eq!(
        journal_status(&db).await,
        vec!["failed"],
        "one line, no leftovers"
    );
    assert_eq!(sends(&rec), 2, "a clear no is retried as before");
    assert!(!db.call(|c| Ok(transfer_unknown_showing(c))).await.unwrap());
}

#[tokio::test]
async fn a_sending_line_left_by_a_restart_pauses_sends_until_settled() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    let mode = Arc::new(AtomicUsize::new(2));
    let (base, rec) = journal_mock(mode, Arc::new(AtomicBool::new(false)));
    let db = Db::open(":memory:").unwrap();
    db.call(|c| record_id(c, "sweep_ark", 50_000, JOURNAL_ARK, "sending", Some("{}")).map(|_| ()))
        .await
        .unwrap();
    let engine = engine_for(&base, &db, JOURNAL_ARK);
    let report = engine.tick().await.unwrap();
    assert!(report
        .sweep_refused
        .as_deref()
        .unwrap()
        .contains("may or may not"));
    assert_eq!(sends(&rec), 0);
    assert_eq!(journal_status(&db).await, vec!["unknown"]);
}

#[tokio::test]
async fn a_timeout_note_keeps_the_coin_list_readable() {
    let db = Db::open(":memory:").unwrap();
    let (coins, detail, n) = db
        .call(|conn| {
            let id = record_id(
                conn,
                "sweep_onchain",
                50_000,
                "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
                "sending",
                Some(r#"{"vtxos": ["v1", "v2"]}"#),
            )?;
            mark_unknown(conn, &id, "request timed out after 30s")?;
            let coins = unsettled_send(conn)?.map(|u| u.vtxos).unwrap_or_default();
            let detail: String = conn.query_row(
                "SELECT detail FROM settlements WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            // A line whose detail was never JSON (or was empty) still gets its note.
            let odd = record_id(conn, "sweep_ark", 1_000, "x", "sending", Some("plain words"))?;
            mark_unknown(conn, &odd, "no answer")?;
            let empty = record_id(conn, "sweep_ark", 1_000, "x", "sending", None)?;
            mark_unknown(conn, &empty, "no answer")?;
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM settlements WHERE status = 'unknown' AND detail LIKE '%no answer%'",
                [],
                |r| r.get(0),
            )?;
            Ok((coins, detail, n))
        })
        .await
        .unwrap();
    assert_eq!(coins, vec!["v1".to_string(), "v2".to_string()]);
    assert!(detail.contains("timed out"), "{detail}");
    assert_eq!(n, 2);
}

#[tokio::test]
async fn an_onchain_send_whose_coins_are_all_still_free_is_settled_as_not_sent() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    let mode = Arc::new(AtomicUsize::new(2));
    let (base, _rec) = journal_mock(mode, Arc::new(AtomicBool::new(false)));
    let db = Db::open(":memory:").unwrap();
    // An attempt over 2 hours ago that named coin v1, which is still free.
    db.call(|c| {
        let id = record_id(
            c,
            "sweep_onchain",
            50_000,
            "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
            "unknown",
            Some(r#"{"vtxos": ["v1"]}"#),
        )?;
        c.execute(
            "UPDATE settlements SET created_at = ?1 WHERE id = ?2",
            params![now_unix() - 8_000, id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let engine = engine_for(&base, &db, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx");
    engine.tick().await.unwrap();
    let first: (String, String) = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT status, detail FROM settlements ORDER BY created_at, rowid LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(first.0, "failed");
    assert!(first.1.contains("still in the wallet"), "{}", first.1);
}

/// An old on-chain attempt that named coin v1, which is still free, against a
/// wallet whose rounds list and history answer as given.
async fn old_onchain_attempt_settles_to(
    rounds: (u16, &'static str),
    history: &'static str,
) -> String {
    let (base, _rec) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 50000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 0, "trusted_spendable_sat": 0}"#.to_string()),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 50000}"#.to_string()),
        "/api/v1/wallet/rounds" => (rounds.0, rounds.1.to_string()),
        r if r.contains("history") => (200, history.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let db = Db::open(":memory:").unwrap();
    db.call(|c| {
        let id = record_id(
            c,
            "sweep_onchain",
            50_000,
            "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx",
            "unknown",
            Some(r#"{"vtxos": ["v1"]}"#),
        )?;
        c.execute(
            "UPDATE settlements SET created_at = ?1 WHERE id = ?2",
            params![now_unix() - 8_000, id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let engine = engine_for(&base, &db, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx");
    engine.tick().await.unwrap();
    db.call(|c| {
        Ok(c.query_row(
            "SELECT status FROM settlements ORDER BY created_at, rowid LIMIT 1",
            [],
            |r| r.get(0),
        )?)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn not_sent_is_never_concluded_without_proof_from_the_wallet() {
    let empty = "[]";
    // Proof: rounds readable and empty, no trace in the history.
    assert_eq!(
        old_onchain_attempt_settles_to((200, "[]"), empty).await,
        "failed"
    );
    // The rounds list cannot be read: stays unclear for the owner.
    assert_eq!(
        old_onchain_attempt_settles_to((500, "{}"), empty).await,
        "unknown"
    );
    // The coin is still waiting in a round: stays unclear.
    assert_eq!(
        old_onchain_attempt_settles_to(
            (
                200,
                r#"[{"state": "pending", "participation": {"inputs": ["v1"]}}]"#
            ),
            empty
        )
        .await,
        "unknown"
    );
    // An active participation whose coins cannot be read: stays unclear.
    assert_eq!(
        old_onchain_attempt_settles_to((200, r#"[{"state": "ongoing"}]"#), empty).await,
        "unknown"
    );
    // A pending movement to the address in the history: stays unclear.
    assert_eq!(
        old_onchain_attempt_settles_to(
            (200, "[]"),
            r#"[{"intended_balance_sat": -50000, "status": "pending", "sent_to": [{"destination": {"type": "bitcoin", "value": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"}, "amount_sat": 50000}]}]"#
        )
        .await,
        "unknown"
    );
}

#[test]
fn a_destination_matches_only_as_a_whole_address() {
    let e = history_entry(serde_json::json!({
        "sent_to": [{"destination": {"type": "bitcoin", "value": "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"}, "amount_sat": 1}]
    }));
    assert!(e.sent_to_contains("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"));
    assert!(e.sent_to_contains("TB1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KXPJZSX"));
    assert!(!e.sent_to_contains("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzs"));
    assert!(!e.sent_to_contains("bitcoin"));
    assert!(!e.sent_to_contains(""));
}

fn history_entry(json: serde_json::Value) -> crate::wallet::barkd::HistoryEntry {
    serde_json::from_value(json).unwrap()
}

#[test]
fn a_history_entry_that_belongs_to_an_earlier_transfer_does_not_confirm_another() {
    let now = now_unix();
    let unclear = UnsettledSend {
        id: "stl_b".into(),
        kind: "sweep_ark".into(),
        amount_sats: 5_000,
        destination: "tark1dest".into(),
        created_at: now - 60,
        vtxos: vec![],
    };
    let entry = |amount: i64, at: i64| {
        history_entry(serde_json::json!({
            "intended_balance_sat": -amount,
            "status": "successful",
            "sent_to": [{"destination": {"type": "ark", "value": "tark1dest"}, "amount_sat": amount}],
            "time": {"completed_at": chrono::DateTime::from_timestamp(at, 0).unwrap().to_rfc3339()},
        }))
    };
    // Transfer A (12,000 sats) went out a minute before B and is marked sent.
    let a_entry = entry(12_000, now - 120);
    let earlier_a: [SentTransfer; 1] = [(12_000, now - 120)];
    assert_eq!(
        count_history_matches(&unclear, std::slice::from_ref(&a_entry), now),
        1
    );
    assert_eq!(
        count_unclaimed_history_matches(&unclear, std::slice::from_ref(&a_entry), now, &earlier_a),
        0,
        "A's own entry must not confirm B"
    );
    // B's own entry (5,000 cannot be A's 12,000) still confirms B.
    let b_entry = entry(5_000, now - 50);
    assert_eq!(
        count_unclaimed_history_matches(&unclear, &[a_entry, b_entry.clone()], now, &earlier_a),
        1
    );
    // With nothing else marked sent, behaviour is as before.
    assert_eq!(
        count_unclaimed_history_matches(&unclear, &[b_entry], now, &[]),
        1
    );
}

#[test]
fn history_matching_wants_a_successful_recent_send_to_the_same_address() {
    let now = now_unix();
    let u = UnsettledSend {
        id: "stl_1".into(),
        kind: "sweep_ark".into(),
        amount_sats: 50_000,
        destination: "tark1dest".into(),
        created_at: now - 60,
        vtxos: vec![],
    };
    let entry = |status: &str, amount: i64, dest: &str, at: i64| {
        history_entry(serde_json::json!({
            "intended_balance_sat": -amount,
            "status": status,
            "sent_to": [{"destination": {"type": "ark", "value": dest}, "amount_sat": amount}],
            "time": {"completed_at": chrono::DateTime::from_timestamp(at, 0).unwrap().to_rfc3339()},
        }))
    };
    let good = entry("successful", 50_000, "tark1dest", now - 30);
    assert_eq!(
        count_history_matches(&u, std::slice::from_ref(&good), now),
        1
    );
    // A failed or cancelled movement is not our send.
    assert_eq!(
        count_history_matches(&u, &[entry("failed", 50_000, "tark1dest", now - 30)], now),
        0
    );
    // Another address, another amount, or an older send does not match.
    assert_eq!(
        count_history_matches(
            &u,
            &[entry("successful", 50_000, "tark1other", now - 30)],
            now
        ),
        0
    );
    assert_eq!(
        count_history_matches(
            &u,
            &[entry("successful", 20_000, "tark1dest", now - 30)],
            now
        ),
        0
    );
    assert_eq!(
        count_history_matches(
            &u,
            &[entry("successful", 50_000, "tark1dest", now - 4_000)],
            now
        ),
        0
    );
    // Two matches cannot be told apart: not settled by itself.
    assert_eq!(count_history_matches(&u, &[good.clone(), good], now), 2);
}

#[tokio::test]
async fn an_unsettled_send_is_noticed_even_when_the_till_is_now_empty() {
    // The send took everything before the restart: the balance is 0, and the
    // line must still be shown as unclear and alerted, not forgotten.
    let (engine, db) = ark_engine_holding(0).await;
    db.call(|c| record_id(c, "sweep_ark", 50_000, JOURNAL_ARK, "sending", Some("{}")).map(|_| ()))
        .await
        .unwrap();
    let report = engine.tick().await.unwrap();
    assert!(report
        .sweep_refused
        .as_deref()
        .unwrap()
        .contains("may or may not"));
    assert_eq!(journal_status(&db).await, vec!["unknown"]);
    let notices = db
        .call(|c| Ok(crate::settings::get(c, "alert_notices")?.unwrap_or_default()))
        .await
        .unwrap();
    assert_eq!(notices, "transfer_unknown");
}

/// The journal query and the rule the Kani proofs check (`payout_rule::Journal`) say the
/// same thing: an unknown line always stops sending, a "sending" one once it is old
/// enough, and a sent or failed one never does. (A removed line is a deleted row.)
#[tokio::test]
async fn the_journal_query_agrees_with_the_proved_rule() {
    use crate::payout_rule::Journal;
    let lines = [
        ("sending", Journal::Sending),
        ("unknown", Journal::Unknown),
        ("broadcast", Journal::Sent),
        ("failed", Journal::Failed),
    ];
    // Ages stay clear of the exact boundary, so a clock tick cannot flip a result.
    for (status, state) in lines {
        for age in [0_i64, 30, 3_600] {
            for min_age in [0_i64, 120] {
                let db = Db::open(":memory:").unwrap();
                db.call(move |c| {
                    record_id(c, "sweep_ark", 5_000, JOURNAL_ARK, status, Some("{}"))?;
                    c.execute("UPDATE settlements SET created_at = created_at - ?1", [age])?;
                    Ok(())
                })
                .await
                .unwrap();
                let found = db
                    .call(move |c| Ok(unsettled_send_older_than(c, min_age)?.is_some()))
                    .await
                    .unwrap();
                assert_eq!(
                    found,
                    state.blocks_sending(age, min_age),
                    "status {status}, age {age}, asked age {min_age}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_send_still_in_flight_is_not_shown_to_the_owner_as_unclear() {
    let db = Db::open(":memory:").unwrap();
    db.call(|c| record_id(c, "sweep_ark", 5_000, JOURNAL_ARK, "sending", Some("{}")).map(|_| ()))
        .await
        .unwrap();
    assert!(!db.call(|c| Ok(transfer_unknown_showing(c))).await.unwrap());
    assert!(!db.call(|c| resolve_unsettled(c, false)).await.unwrap());
    db.call(|c| {
        c.execute("UPDATE settlements SET created_at = created_at - 300", [])?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(db.call(|c| Ok(transfer_unknown_showing(c))).await.unwrap());
}

#[tokio::test]
async fn did_not_arrive_is_checked_against_the_wallet_history() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(0));
    let hist = Arc::new(AtomicBool::new(false));
    let (base, _rec) = journal_mock(mode, hist.clone());
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    // Nothing unclear: nothing to check.
    assert_eq!(
        unsettled_shows_in_history(&client, &db).await.unwrap(),
        None
    );
    // An unclear transfer, and the history does not show it.
    let engine = engine_for(&base, &db, JOURNAL_ARK);
    engine.tick().await.unwrap();
    assert_eq!(
        unsettled_shows_in_history(&client, &db).await.unwrap(),
        Some(false)
    );
    // The history shows it: "did not arrive" would be wrong.
    hist.store(true, Ordering::SeqCst);
    assert_eq!(
        unsettled_shows_in_history(&client, &db).await.unwrap(),
        Some(true)
    );
    // History that cannot be read is an error, never "not shown".
    let (broken, _r) = spawn_settlement(|_| (500, "{}".to_string()));
    let broken_client = crate::wallet::barkd::BarkdClient::new(
        crate::wallet::barkd::BarkdConfig::new(&broken, "t"),
    )
    .unwrap();
    assert!(unsettled_shows_in_history(&broken_client, &db)
        .await
        .is_err());
}

#[test]
fn did_not_arrive_is_refused_for_a_pending_or_odd_amount_send() {
    let now = now_unix();
    let u = UnsettledSend {
        id: "stl_1".into(),
        kind: "sweep_onchain".into(),
        amount_sats: 50_000,
        destination: "tark1dest".into(),
        created_at: now - 60,
        vtxos: vec![],
    };
    let entry = |status: &str, amount: i64, dest: &str, at: i64| {
        history_entry(serde_json::json!({
            "intended_balance_sat": -amount,
            "status": status,
            "sent_to": [{"destination": {"type": "ark", "value": dest}, "amount_sat": amount}],
            "time": {"created_at": chrono::DateTime::from_timestamp(at, 0).unwrap().to_rfc3339()},
        }))
    };
    // Still on its way: shows.
    assert!(history_may_show_send(
        &u,
        &[entry("pending", 50_000, "tark1dest", now - 30)]
    ));
    // Sent, but for a different amount than expected (fees): shows.
    assert!(history_may_show_send(
        &u,
        &[entry("successful", 31_000, "tark1dest", now - 30)]
    ));
    assert!(history_may_show_send(
        &u,
        &[entry("successful", 50_000, "tark1dest", now - 30)]
    ));
    // A status we do not know yet: shows (never assume it did not go out).
    assert!(history_may_show_send(
        &u,
        &[entry("something_new", 50_000, "tark1dest", now - 30)]
    ));
    // Definitely ended without sending: does not show.
    assert!(!history_may_show_send(
        &u,
        &[entry("failed", 50_000, "tark1dest", now - 30)]
    ));
    assert!(!history_may_show_send(
        &u,
        &[entry("canceled", 50_000, "tark1dest", now - 30)]
    ));
    // Another address, or a send from well before this attempt: does not show.
    assert!(!history_may_show_send(
        &u,
        &[entry("pending", 50_000, "tark1other", now - 30)]
    ));
    assert!(!history_may_show_send(
        &u,
        &[entry("successful", 50_000, "tark1dest", now - 3_600)]
    ));

    // An earlier already-recorded broadcast send to the same destination within
    // the 5-minute slack window must not block clearing a later unclear send
    // that never went out — but if TWO matching entries exist, the second still
    // blocks clearing so a real send is never dismissed.
    let prior_entry = entry("successful", 50_000, "tark1dest", now - 120);
    let already_sent = vec![(50_000, now - 120)];
    assert!(!history_may_show_send_unclaimed(
        &u,
        std::slice::from_ref(&prior_entry),
        &already_sent
    ));
    assert!(!any_history_trace(
        &u,
        std::slice::from_ref(&prior_entry),
        &already_sent
    ));
    let second_entry = entry("successful", 50_000, "tark1dest", now - 20);
    assert!(history_may_show_send_unclaimed(
        &u,
        &[prior_entry.clone(), second_entry.clone()],
        &already_sent
    ));
    assert!(any_history_trace(
        &u,
        &[prior_entry.clone(), second_entry.clone()],
        &already_sent
    ));
    // Newest-first ordering (as returned by barkd /api/v1/history) must produce
    // the exact same fail-closed result.
    assert!(history_may_show_send_unclaimed(
        &u,
        &[second_entry.clone(), prior_entry.clone()],
        &already_sent
    ));
    assert!(any_history_trace(
        &u,
        &[second_entry.clone(), prior_entry],
        &already_sent
    ));

    // A much earlier broadcast send (e.g. 1 hour before the unclear send) must
    // NEVER greedily claim the newer real send, even in newest-first order or
    // when the older history entry is absent.
    let hour_ago_entry = entry("successful", 50_000, "tark1dest", now - 3_600);
    let hour_ago_sent = vec![(50_000, now - 3_600)];
    assert!(history_may_show_send_unclaimed(
        &u,
        &[second_entry.clone(), hour_ago_entry.clone()],
        &hour_ago_sent
    ));
    assert!(any_history_trace(
        &u,
        &[second_entry.clone(), hour_ago_entry.clone()],
        &hour_ago_sent
    ));
    assert!(history_may_show_send_unclaimed(
        &u,
        std::slice::from_ref(&second_entry),
        &hour_ago_sent
    ));
    assert_eq!(
        count_unclaimed_history_matches(
            &u,
            &[second_entry.clone(), hour_ago_entry],
            now,
            &hour_ago_sent
        ),
        1
    );

    // H4: a prior broadcast send inside [u_floor, u.created_at) whose own
    // history row is absent must NEVER claim a history entry at/after
    // u.created_at or strictly closer to u.created_at than to itself.
    assert!(history_may_show_send_unclaimed(
        &u,
        std::slice::from_ref(&second_entry),
        &already_sent
    ));
    assert!(any_history_trace(
        &u,
        std::slice::from_ref(&second_entry),
        &already_sent
    ));
    let near_u_entry = entry("successful", 50_000, "tark1dest", now - 70);
    assert!(history_may_show_send_unclaimed(
        &u,
        std::slice::from_ref(&near_u_entry),
        &already_sent
    ));
    assert!(any_history_trace(
        &u,
        std::slice::from_ref(&near_u_entry),
        &already_sent
    ));
}

#[tokio::test]
async fn load_already_sent_excludes_manually_confirmed_rows() {
    let db = Db::open(":memory:").unwrap();
    let now = now_unix();
    let u = UnsettledSend {
        id: "unclear-1".into(),
        kind: "sweep_ark".into(),
        amount_sats: 50_000,
        destination: "tark1dest".into(),
        created_at: now - 30,
        vtxos: vec![],
    };
    db.call(move |conn| {
        conn.execute(
            "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
             VALUES (?1, 'sweep_ark', 50000, 'tark1dest', 'broadcast', 'You confirmed it arrived.', ?2)",
            rusqlite::params!["manual-confirm-1", now - 120],
        )?;
        conn.execute(
            "INSERT INTO settlements (id, kind, amount_sats, destination, status, detail, created_at)
             VALUES (?1, 'sweep_ark', 50000, 'tark1dest', 'broadcast', 'txid abc', ?2)",
            rusqlite::params!["real-send-1", now - 200],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let sent = load_already_sent(&db, &u).await.unwrap();
    assert_eq!(sent, vec![(50_000, now - 200)]);
}

#[test]
fn only_a_possibly_delivered_request_counts_as_unknown() {
    use crate::wallet::WalletError;
    assert!(send_outcome_unknown(&WalletError::Unavailable(
        "barkd request timed out: x".into()
    )));
    assert!(send_outcome_unknown(&WalletError::Unavailable(
        "barkd request failed: reset".into()
    )));
    assert!(send_outcome_unknown(&WalletError::Rejected(
        "unparseable response from barkd: eof".into()
    )));
    assert!(!send_outcome_unknown(&WalletError::Unavailable(
        "barkd connection failed: refused".into()
    )));
    // Plain HTTP 500 stays non-unknown per AGENTS.md.
    assert!(!send_outcome_unknown(&WalletError::Unavailable(
        "barkd returned HTTP 500".into()
    )));
    // Request timeout or gateway/overload errors say nothing about the send behind it.
    assert!(send_outcome_unknown(&WalletError::Unavailable(
        "barkd returned HTTP 408: request timeout".into()
    )));
    assert!(send_outcome_unknown(&WalletError::Rejected(
        "barkd rejected the request (HTTP 408)".into()
    )));
    assert!(send_outcome_unknown(&WalletError::Unavailable(
        "barkd returned HTTP 502: bad gateway".into()
    )));
    assert!(send_outcome_unknown(&WalletError::Unavailable(
        "barkd returned HTTP 503: service unavailable".into()
    )));
    assert!(send_outcome_unknown(&WalletError::Unavailable(
        "barkd returned HTTP 504".into()
    )));
    assert!(!send_outcome_unknown(&WalletError::Rejected(
        "barkd rejected the request (HTTP 400)".into()
    )));
}

/// A mock holding several coins; returns the base URL and the requests.
fn coins_mock(
    coins: &[(&str, i64)],
) -> (
    String,
    Arc<std::sync::Mutex<Vec<crate::wallet::barkd::mock::Recorded>>>,
) {
    let list = coins
        .iter()
        .map(|(id, amt)| {
            format!(
                r#"{{"id": "{id}", "amount_sat": {amt}, "expires_at": 9999999999, "state": {{"type": "spendable"}}}}"#
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let total: i64 = coins.iter().map(|(_, a)| a).sum();
    spawn_settlement(move |req| match req.route() {
        "/api/v1/wallet/vtxos" => (200, format!("[{list}]")),
        "/api/v1/onchain/balance" => (
            200,
            r#"{"total_sat": 20000, "trusted_spendable_sat": 20000, "confirmed_sat": 20000}"#
                .to_string(),
        ),
        "/api/v1/wallet/balance" => (200, format!(r#"{{"spendable_sat": {total}}}"#)),
        "/api/v1/fees/onchain" => (
            200,
            r#"{"fast_sat_per_vb": 20, "regular_sat_per_vb": 10, "slow_sat_per_vb": 5}"#
                .to_string(),
        ),
        "/api/v1/wallet/offboard/vtxos" => (200, "{}".to_string()),
        _ => (404, "{}".to_string()),
    })
}

const KEEP_ONCHAIN: &str = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";

#[tokio::test]
async fn an_onchain_payout_sends_the_whole_coin() {
    let (base, _recorded) = coins_mock(&[("big", 150_000)]);
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, KEEP_ONCHAIN);
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(150_000));
}

#[test]
fn vtxo_selection_covers_the_excess_largest_first() {
    use crate::wallet::barkd::Vtxo;
    let v = |id: &str, amt: i64| Vtxo {
        id: id.into(),
        amount_sats: amt,
        expiry_height: None,
        expires_at: None,
    };
    let set = vec![v("a", 10), v("b", 70), v("c", 30)];
    assert_eq!(select_vtxos_covering(&set, 60), (vec!["b".to_string()], 70));
    assert_eq!(
        select_vtxos_covering(&set, 90),
        (vec!["b".to_string(), "c".to_string()], 100)
    );
    // Less spendable than asked: take everything, caller sees the total.
    assert_eq!(select_vtxos_covering(&set, 500).1, 110);
    assert!(select_vtxos_covering(&[], 5).0.is_empty());
}

/// Mock for the fee tests: one 150,000-sat VTXO, NO on-chain reserve,
/// and a network fee rate of `regular` sat/vB.
fn fee_mock(
    regular: i64,
    till: i64,
) -> (
    String,
    Arc<std::sync::Mutex<Vec<crate::wallet::barkd::mock::Recorded>>>,
) {
    spawn_settlement(move |req| match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            format!(
                r#"[{{"id": "v1", "amount_sat": {till}, "expires_at": 9999999999, "state": {{"type": "spendable"}}}}]"#
            ),
        ),
        "/api/v1/wallet/balance" => (200, format!(r#"{{"spendable_sat": {till}}}"#)),
        "/api/v1/fees/onchain" => (
            200,
            format!(
                r#"{{"fast_sat_per_vb": {}, "regular_sat_per_vb": {regular}, "slow_sat_per_vb": 1}}"#,
                regular + 10
            ),
        ),
        "/api/v1/wallet/offboard/vtxos" => (200, "{}".to_string()),
        _ => (404, "{}".to_string()),
    })
}

fn engine_for(base: &str, db: &Db, destination: &str) -> SettlementEngine {
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(base, "t"))
            .unwrap();
    test_engine(client, db.clone(), Some(destination))
}

#[tokio::test]
async fn an_automatic_sweep_waits_for_a_minimum_excess_but_the_button_does_not() {
    const ARK: &str = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    // With 1,499 held the automatic sweep waits (under the 1,500 minimum).
    // With 1,500 held it sends. "Move my money now" always sends.
    let engine_holding = |held: i64| async move {
        let (base, _recorded) = spawn_settlement(move |req| match req.route() {
            "/api/v1/wallet/vtxos" => (
                200,
                format!(
                    r#"[{{"id": "v1", "amount_sat": {held}, "expires_at": 9999999999, "state": {{"type": "spendable"}}}}]"#
                ),
            ),
            "/api/v1/onchain/balance" => (
                200,
                r#"{"total_sat": 0, "trusted_spendable_sat": 0}"#.to_string(),
            ),
            "/api/v1/wallet/balance" => (200, format!(r#"{{"spendable_sat": {held}}}"#)),
            "/api/v1/wallet/send" => (200, r#"{"message": "ok"}"#.to_string()),
            _ => (404, "{}".to_string()),
        });
        let db = Db::open(":memory:").unwrap();
        (engine_for(&base, &db, ARK), base)
    };

    let (engine, _base) = engine_holding(1_499).await;
    assert!(engine.tick().await.unwrap().swept_sats.is_none());
    assert_eq!(engine.sweep_now().await.unwrap().swept_sats, Some(1_499));

    let (engine, _base) = engine_holding(1_500).await;
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(1_500));
}

#[tokio::test]
async fn automatic_onchain_sweep_waits_for_low_fees() {
    // No on-chain reserve at all, fees 80 > the 50 limit: nothing is sent,
    // one calm "waiting" row is written (not one per tick).
    let (base, recorded) = fee_mock(80, 150_000);
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx");
    for _ in 0..3 {
        let report = engine.tick().await.unwrap();
        assert!(report.swept_sats.is_none());
        assert!(report.sweep_refused.unwrap().contains("fees"));
    }
    assert!(!recorded
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/offboard/vtxos"));
    let rows: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM settlements WHERE status = 'waiting' AND kind = 'sweep_onchain'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn an_automatic_onchain_sweep_waits_for_50_000_to_send() {
    const ONCHAIN: &str = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    // Nothing kept, fees low. Held 49,999: nothing is sent (and nothing is
    // recorded as a refusal). Held 50,000: sent.
    let (base, recorded) = fee_mock(10, 49_999);
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, ONCHAIN);
    let report = engine.tick().await.unwrap();
    assert!(report.swept_sats.is_none());
    assert!(report.sweep_refused.is_none());
    assert!(!recorded
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/offboard/vtxos"));
    // The button still moves whatever is there.
    assert_eq!(engine.sweep_now().await.unwrap().swept_sats, Some(49_999));

    let (base, _recorded) = fee_mock(10, 50_000);
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, ONCHAIN);
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(50_000));
}

#[tokio::test]
async fn the_owners_onchain_minimum_replaces_the_default() {
    const ONCHAIN: &str = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
    // A chosen minimum of 80,000: held 79,999 waits, held 80,000 goes.
    let (base, _recorded) = fee_mock(10, 79_999);
    let db = Db::open(":memory:").unwrap();
    db.call(|c| crate::payout::set_min(c, crate::payout::Rail::Onchain, 80_000))
        .await
        .unwrap();
    let engine = engine_for(&base, &db, ONCHAIN);
    assert!(engine.tick().await.unwrap().swept_sats.is_none());

    let (base, _recorded) = fee_mock(10, 80_000);
    let db = Db::open(":memory:").unwrap();
    db.call(|c| crate::payout::set_min(c, crate::payout::Rail::Onchain, 80_000))
        .await
        .unwrap();
    let engine = engine_for(&base, &db, ONCHAIN);
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(80_000));
}

/// An engine holding `held` sats in one Ark coin, paying out to an Ark
/// address.
async fn ark_engine_holding(held: i64) -> (SettlementEngine, Db) {
    const ARK: &str = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let (base, _recorded) = spawn_settlement(move |req| match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            format!(
                r#"[{{"id": "v1", "amount_sat": {held}, "expires_at": 9999999999, "state": {{"type": "spendable"}}}}]"#
            ),
        ),
        "/api/v1/onchain/balance" => (
            200,
            r#"{"total_sat": 0, "trusted_spendable_sat": 0}"#.to_string(),
        ),
        "/api/v1/wallet/balance" => (200, format!(r#"{{"spendable_sat": {held}}}"#)),
        "/api/v1/wallet/send" => (200, r#"{"message": "ok"}"#.to_string()),
        _ => (404, "{}".to_string()),
    });
    let db = Db::open(":memory:").unwrap();
    (engine_for(&base, &db, ARK), db)
}

#[tokio::test]
async fn an_ark_sweep_sends_the_whole_balance_once_the_minimum_is_reached() {
    // Keeps nothing: 1,499 waits, 1,500 sends all 1,500, 2,345 sends all 2,345.
    let (engine, _db) = ark_engine_holding(1_499).await;
    assert!(engine.tick().await.unwrap().swept_sats.is_none());
    let (engine, _db) = ark_engine_holding(1_500).await;
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(1_500));
    let (engine, _db) = ark_engine_holding(2_345).await;
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(2_345));
}

#[tokio::test]
async fn the_owners_ark_minimum_replaces_the_default() {
    let (engine, db) = ark_engine_holding(2_999).await;
    db.call(|c| crate::payout::set_min(c, crate::payout::Rail::Ark, 3_000))
        .await
        .unwrap();
    assert!(engine.tick().await.unwrap().swept_sats.is_none());
    let (engine, db) = ark_engine_holding(3_000).await;
    db.call(|c| crate::payout::set_min(c, crate::payout::Rail::Ark, 3_000))
        .await
        .unwrap();
    assert_eq!(engine.tick().await.unwrap().swept_sats, Some(3_000));
}

#[tokio::test]
async fn coins_locked_in_a_renewal_round_are_never_swept() {
    // Two coins: "held" is in a round the wallet is still working on (barkd
    // can still list it as spendable), "free" is not. Both far from expiry.
    const ARK: &str = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let later = now_unix() + 20 * 86_400;
    let vtxos = format!(
        r#"[{{"id": "held", "amount_sat": 5000, "expires_at": {later}, "state": {{"type": "spendable"}}}},
            {{"id": "free", "amount_sat": 3000, "expires_at": {later}, "state": {{"type": "spendable"}}}}]"#
    );
    let (base, recorded) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (200, vtxos.clone()),
        "/api/v1/wallet/rounds" => (
            200,
            r#"[{"id": 9, "state": "ongoing", "participation": {"inputs": ["held"], "outputs": []}}]"#
                .to_string(),
        ),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 8000}"#.to_string()),
        "/api/v1/wallet/send" => (200, r#"{"message": "ok"}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(client, db.clone(), Some(ARK));
    // Automatic: waits for the round, quietly (nothing sent, nothing failed).
    let report = engine.tick().await.unwrap();
    assert!(report.swept_sats.is_none());
    assert!(report.sweep_refused.is_none());
    let failed: i64 = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM settlements WHERE status = 'failed'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(failed, 0);
    // The owner's button sends only the free coins' worth.
    assert_eq!(engine.sweep_now().await.unwrap().swept_sats, Some(3_000));
    let sent: Vec<serde_json::Value> = recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.route() == "/api/v1/wallet/send")
        .map(|r| serde_json::from_str(&r.body).unwrap())
        .collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["amount_sat"], 3_000);
}

#[tokio::test]
async fn automatic_onchain_sweep_goes_when_fees_are_low_even_without_a_reserve() {
    let (base, recorded) = fee_mock(50, 150_000); // exactly at the limit
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx");
    let report = engine.tick().await.unwrap();
    assert_eq!(report.swept_sats, Some(150_000));
    assert!(recorded
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/offboard/vtxos"));
}

#[tokio::test]
async fn manual_sweep_ignores_the_fee_limit() {
    // Fees 200 (over the 50 limit) and a till of 120,000: the automatic path
    // waits, the button moves everything (the fee, about 80,000, still leaves plenty).
    let (base, recorded) = fee_mock(200, 120_000);
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx");
    assert!(engine.tick().await.unwrap().swept_sats.is_none());
    let report = engine.sweep_now().await.unwrap();
    assert_eq!(report.swept_sats, Some(120_000));
    let body = {
        let requests = recorded.lock().unwrap();
        let offboard = requests
            .iter()
            .find(|r| r.route() == "/api/v1/wallet/offboard/vtxos")
            .expect("manual sweep must offboard");
        serde_json::from_str::<serde_json::Value>(&offboard.body).unwrap()
    };
    assert_eq!(
        body["address"],
        "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx"
    );
}

#[test]
fn onchain_arrival_check_holds_back_sends_the_fee_would_eat() {
    // 10 sat/vB x 400 vB = 4,000 sats of estimated fee.
    assert!(onchain_arrival_problem(150_000, 10).is_none());
    assert!(
        onchain_arrival_problem(5_000, 10).is_none(),
        "exactly 1,000 arrives"
    );
    let low = onchain_arrival_problem(4_999, 10).expect("999 would arrive");
    assert!(low.contains("Only about 999 sats would arrive"), "{low}");
    assert!(low.contains("nothing was sent"), "{low}");
    let eaten = onchain_arrival_problem(5_000, 200).expect("fee is more than the amount");
    assert!(eaten.contains("is more than the 5000 sats"), "{eaten}");
    assert!(
        onchain_arrival_problem(0, 0).is_some(),
        "nothing is not worth sending"
    );
}

#[tokio::test]
async fn the_button_holds_back_an_onchain_send_the_fee_would_eat() {
    // 4,000 sats in the till, fees 10 sat/vB (about 4,000 sats estimated):
    // nothing would arrive, so nothing is sent and the reason is shown.
    let (base, recorded) = fee_mock(10, 4_000);
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx");
    for _ in 0..2 {
        let report = engine.sweep_now().await.unwrap();
        assert!(report.swept_sats.is_none());
        let why = report.sweep_refused.expect("a plain reason");
        assert!(why.contains("nothing was sent"), "{why}");
    }
    assert!(!recorded
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/offboard/vtxos"));
    // Written once, not once per press.
    let rows: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM settlements WHERE status = 'waiting' AND kind = 'sweep_onchain'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn the_button_holds_back_an_ark_send_under_330_sats() {
    const ARK: &str = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 300, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (
            200,
            r#"{"total_sat": 0, "trusted_spendable_sat": 0}"#.to_string(),
        ),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 300}"#.to_string()),
        "/api/v1/wallet/send" => (200, r#"{"message": "ok"}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, ARK);
    let report = engine.sweep_now().await.unwrap();
    assert!(report.swept_sats.is_none());
    let why = report.sweep_refused.expect("a plain reason");
    assert!(why.contains("too small to send"), "{why}");
    assert!(!recorded
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/send"));
}

#[test]
fn upgrade_errors_are_recognised_and_ordinary_ones_are_not() {
    assert!(is_update_needed_error(
        "barkd rejected the request (HTTP 400: Please upgrade your wallet to spend this coin)"
    ));
    assert!(is_update_needed_error("client version is too old"));
    assert!(!is_update_needed_error("insufficient funds"));
    assert!(!is_update_needed_error(
        "barkd returned HTTP 500: problem A"
    ));
}

#[tokio::test]
async fn a_refusal_for_old_wallet_software_pauses_the_automatic_transfer_with_one_alert() {
    const ARK: &str = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 5000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (
            200,
            r#"{"total_sat": 0, "trusted_spendable_sat": 0}"#.to_string(),
        ),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 5000}"#.to_string()),
        "/api/v1/wallet/send" => (
            400,
            r#"{"message": "Please upgrade your wallet to spend this coin"}"#.to_string(),
        ),
        _ => (404, "{}".to_string()),
    }
    });
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, ARK);
    let sends = || {
        recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.route() == "/api/v1/wallet/send")
            .count()
    };
    // The first (automatic) try is refused as too old.
    engine.tick().await.unwrap();
    assert_eq!(sends(), 1);
    let (showing, paused, notices) = db
        .call(|c| {
            Ok((
                update_needed_showing(c, now_unix()),
                update_needed_paused(c, now_unix()),
                crate::settings::get(c, "alert_notices")?.unwrap_or_default(),
            ))
        })
        .await
        .unwrap();
    assert!(showing && paused);
    assert_eq!(notices, "wallet_update_needed");
    // The next automatic checks do not ask again.
    engine.tick().await.unwrap();
    engine.tick().await.unwrap();
    assert_eq!(sends(), 1, "the automatic transfer must stop asking");
    // The button still tries (and is refused again, with no second alert).
    engine.sweep_now().await.unwrap();
    assert_eq!(sends(), 2);
    let notices = db
        .call(|c| Ok(crate::settings::get(c, "alert_notices")?.unwrap_or_default()))
        .await
        .unwrap();
    assert_eq!(notices, "wallet_update_needed");
    // The failed line says what is wrong in plain words.
    let detail: String = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT detail FROM settlements WHERE status = 'failed' LIMIT 1",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        detail.starts_with("Your wallet software is too old"),
        "{detail}"
    );
}

#[tokio::test]
async fn unreadable_fee_rates_postpone_an_automatic_onchain_sweep() {
    let (base, _recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 150000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 150000}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let db = Db::open(":memory:").unwrap();
    let engine = engine_for(&base, &db, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx");
    let report = engine.tick().await.unwrap();
    assert!(report.swept_sats.is_none());
    assert!(report.sweep_refused.unwrap().contains("fee rates"));
}

#[tokio::test]
async fn ark_sweep_does_not_need_the_exit_reserve() {
    // Same shape as the refused on-chain case (two VTXOs, 0 on-chain
    // sats) but the payout is an Ark address: it must go through.
    let (base, recorded) = spawn_settlement(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sat": 200000, "expires_at": 9999999999, "state": {"type": "spendable"}}, {"id": "v2", "amount_sat": 1, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#.to_string(),
        ),
        "/api/v1/onchain/balance" => (200, r#"{"total_sat": 0, "trusted_spendable_sat": 0}"#.to_string()),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 200001}"#.to_string()),
        "/api/v1/wallet/send" => (200, r#"{"message": "ok"}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(
        client,
        db.clone(),
        Some("tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"),
    );
    let report = engine.tick().await.unwrap();
    assert_eq!(report.swept_sats, Some(200_001));
    assert!(report.sweep_refused.is_none());
    let sent = recorded
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/send");
    assert!(sent, "the Ark send must be made");
}

fn coins(list: &[(&str, i64, i64)]) -> String {
    let items: Vec<String> = list
        .iter()
        .map(|(id, sats, exp)| {
            format!(
                r#"{{"id": "{id}", "amount_sat": {sats}, "expires_at": {exp}, "state": {{"type": "spendable"}}}}"#
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

async fn renew_rows(db: &Db) -> Vec<(String, i64)> {
    db.call(|c| {
        let mut s = c
            .prepare(
                "SELECT status, amount_sats FROM settlements WHERE kind = 'renew' ORDER BY rowid",
            )
            .unwrap();
        Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn renewals_are_delegated_to_barkd_and_settlement_never_calls_refresh_vtxos() {
    let soon = now_unix() + 3_600;
    let vtxos_body = coins(&[("v1", 50_000, soon)]);
    let (base, recorded) = spawn_settlement(move |req| match req.route() {
        "/api/v1/wallet/vtxos" => (200, vtxos_body.clone()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 50000, "needs_refresh_sat": 50000}"#.to_string(),
        ),
        "/api/v1/wallet/rounds" => (200, "[]".to_string()),
        "/api/v1/exits/status/live" => (200, "[]".to_string()),
        _ => (200, "{}".to_string()),
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(client, db.clone(), None);
    let report = engine.tick().await.unwrap();
    assert!(report.swept_sats.is_none());
    assert!(report.sweep_refused.is_none());
    assert!(renew_rows(&db).await.is_empty());
    let reqs = recorded.lock().unwrap();
    assert!(
        !reqs.iter().any(|r| r.route().contains("/refresh/")),
        "barkd 0.9.1 owns renewals; EBP must never call /refresh/ in settlement ticks"
    );
}

#[tokio::test]
async fn legacy_requested_and_waiting_renewals_are_retired_on_upgrade() {
    let (base, _) = spawn_settlement(|req| match req.route() {
        "/api/v1/wallet/vtxos" => (200, "[]".to_string()),
        "/api/v1/exits/status/live" => (200, "[]".to_string()),
        _ => (200, "{}".to_string()),
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    db.call(|c| {
        record(
            c,
            "renew",
            4_000,
            "",
            "requested",
            Some("old pre-0.3.7 row"),
        )?;
        record(c, "renew", 2_000, "", "waiting", Some("old waiting row"))?;
        record(c, "renew", 1_000, "", "failed", Some("historic failure"))?;
        crate::settings::set(c, LEGACY_REQUESTED_RENEWALS_KEY, "[{\"row\":\"r1\"}]")?;
        crate::settings::set(c, LEGACY_RENEWAL_TRIGGER_KEY, "172200")?;
        Ok(())
    })
    .await
    .unwrap();

    let engine = test_engine(client, db.clone(), None);
    engine.tick().await.unwrap();

    assert_eq!(
        renew_rows(&db).await,
        vec![
            ("renewed".to_string(), 4_000),
            ("renewed".to_string(), 2_000),
            ("failed".to_string(), 1_000),
        ]
    );
    let (req_key, trig_key) = db
        .call(|c| {
            Ok((
                crate::settings::get(c, LEGACY_REQUESTED_RENEWALS_KEY)?,
                crate::settings::get(c, LEGACY_RENEWAL_TRIGGER_KEY)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((req_key, trig_key), (None, None));
}

#[tokio::test]
async fn a_new_line_carries_the_saved_dollar_price_and_stays_blank_without_one() {
    let db = Db::open(":memory:").unwrap();
    db.call(|conn| {
        let fiat = |id: &str| -> Result<Vec<Option<String>>, AppError> {
            Ok(conn.query_row(
                "SELECT fiat_currency, fiat_amount, rate, rate_source FROM settlements WHERE id = ?1",
                [id],
                |r| Ok(vec![r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
            )?)
        };
        // No saved price: blank, not guessed.
        let a = record_id(conn, "sweep_ark", 150_000, "d", "broadcast", None)?;
        assert_eq!(fiat(&a)?, vec![None, None, None, None]);
        // A recent saved price: 150,000 sats at 60,000 USD/BTC = 90.00.
        let json = format!(
            r#"{{"USD":{{"rate":60000.0,"at":{},"sources":["a","b"]}}}}"#,
            now_unix() - 30
        );
        crate::settings::set(conn, "btc_price", &json)?;
        let b = record_id(conn, "sweep_ark", 150_000, "d", "broadcast", None)?;
        assert_eq!(
            fiat(&b)?,
            vec![
                Some("USD".to_string()),
                Some("90.00".to_string()),
                Some("60000.00".to_string()),
                Some("median(a,b)".to_string())
            ]
        );
        // An old saved price is not used.
        let old = format!(
            r#"{{"USD":{{"rate":60000.0,"at":{},"sources":["a"]}}}}"#,
            now_unix() - crate::rates::MAX_AGE_SECS - 10
        );
        crate::settings::set(conn, "btc_price", &old)?;
        let c = record_id(conn, "sweep_ark", 1_000, "", "broadcast", None)?;
        assert_eq!(fiat(&c)?, vec![None, None, None, None]);
        Ok(())
    })
    .await
    .unwrap();
}

#[test]
fn held_back_parts_lists_each_reason_once_and_skips_zeros() {
    use crate::wallet::barkd::Balances;
    let none = Balances::default();
    assert!(held_back_parts(0, &none).is_empty());
    // Locked coins the wallet still counts as spendable.
    assert_eq!(
        held_back_parts(900, &none),
        vec![HeldBack {
            kind: "renewing",
            sats: 900
        }]
    );
    // A renewal is not counted twice when the wallet reports it as well.
    let b = Balances {
        pending_in_round_sats: 900,
        ..Default::default()
    };
    assert_eq!(
        held_back_parts(900, &b),
        vec![HeldBack {
            kind: "renewing",
            sats: 900
        }]
    );
    let all = Balances {
        pending_in_round_sats: 0,
        claimable_lightning_sats: 300,
        pending_board_sats: 50,
        ..Default::default()
    };
    assert_eq!(
        held_back_parts(0, &all),
        vec![
            HeldBack {
                kind: "collecting",
                sats: 300
            },
            HeldBack {
                kind: "confirming",
                sats: 50
            },
        ]
    );
}

#[tokio::test]
async fn coins_too_small_to_renew_are_noted_quietly_and_cleared_when_above_dust() {
    let soon = now_unix() + 86_400;
    let vtxos = Arc::new(std::sync::Mutex::new(coins(&[("tiny", 136, soon)])));
    let v2 = vtxos.clone();
    let (base, _) = spawn_settlement(move |req| match req.route() {
        "/api/v1/wallet/vtxos" => (200, v2.lock().unwrap().clone()),
        "/api/v1/exits/status/live" => (200, "[]".to_string()),
        _ => (200, "{}".to_string()),
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(client, db.clone(), None);

    engine.tick().await.unwrap();
    assert!(renew_rows(&db).await.is_empty());
    let (sats, lapse) = db
        .call(|c| {
            Ok((
                crate::settings::get(c, TOO_SMALL_SATS_KEY)?,
                crate::settings::get(c, TOO_SMALL_LAPSE_AT_KEY)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(sats.as_deref(), Some("136"));
    assert_eq!(lapse, Some(soon.to_string()));

    // Once total reaches MIN_RENEW_SATS (330), the quiet note clears.
    *vtxos.lock().unwrap() = coins(&[("tiny", 136, soon), ("more", 500, soon + 10_000)]);
    engine.tick().await.unwrap();
    let (sats, lapse) = db
        .call(|c| {
            Ok((
                crate::settings::get(c, TOO_SMALL_SATS_KEY)?,
                crate::settings::get(c, TOO_SMALL_LAPSE_AT_KEY)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((sats, lapse), (None, None));
}

#[test]
fn locked_in_rounds_counts_only_coins_an_active_round_holds() {
    use crate::wallet::barkd::{RoundParticipation, Vtxo};
    let coin = |id: &str, sats: i64| Vtxo {
        id: id.to_string(),
        amount_sats: sats,
        expiry_height: None,
        expires_at: None,
    };
    let p = |state: &str, ids: &[&str], scheduled_height: Option<u64>| RoundParticipation {
        state: state.to_string(),
        inputs: ids.iter().map(|s| s.to_string()).collect(),
        scheduled_height,
    };
    let coins = [coin("a", 100), coin("b", 200), coin("c", 400)];
    assert_eq!(locked_in_rounds(&coins, &[]), (0, 0));
    assert_eq!(
        locked_in_rounds(&coins, &[p("pending", &["a", "b"], None)]),
        (300, 2)
    );
    // A failed or canceled round holds nothing; a coin in two rounds counts once.
    assert_eq!(
        locked_in_rounds(
            &coins,
            &[
                p("failed", &["c"], None),
                p("ongoing", &["a"], None),
                p("pending", &["a"], None)
            ]
        ),
        (100, 1)
    );
    // A future scheduled delegated refresh (barkd 0.9.1+) does NOT lock its coins.
    assert_eq!(
        locked_in_rounds(
            &coins,
            &[p("delegated-pending", &["a", "b", "c"], Some(900_000))]
        ),
        (0, 0)
    );
    // A next-round delegated refresh (no future scheduled_height) counts as locking.
    assert_eq!(
        locked_in_rounds(&coins, &[p("delegated-pending", &["b"], None)]),
        (200, 1)
    );
    // An unknown state counts as locking.
    assert_eq!(
        locked_in_rounds(&coins, &[p("mystery", &["c"], None)]),
        (400, 1)
    );
}

#[tokio::test]
async fn bark_0_9_1_scheduled_delegated_refresh_never_blocks_automatic_or_manual_sweeps() {
    let later = now_unix() + 20 * 86_400;
    let vtxos_body = coins(&[("c1", 25_000, later)]);
    let rounds_body = r#"[{"id": 11, "state": "delegated-pending", "scheduled_height": 900100, "status": {"status": "pending"}, "participation": {"inputs": ["c1"], "outputs": []}, "unlock_hash": null, "funding_txid": null}]"#;
    let (base, rec) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (200, vtxos_body.clone()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 25000, "needs_refresh_sat": 0, "pending_in_round_sat": 0, "claimable_lightning_receive_sat": 0, "pending_board_sat": 0}"#
                .to_string(),
        ),
        "/api/v1/wallet/rounds" => (200, rounds_body.to_string()),
        "/api/v1/wallet/send" => (200, r#"{"message": "sent"}"#.to_string()),
        "/api/v1/exits/status/live" => (200, "[]".to_string()),
        _ => (200, "{}".to_string()),
    }
    });
    let dest = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(client, db.clone(), Some(dest));

    // Automatic sweep goes straight through with nothing held back and no bogus renew rows.
    let rep = engine.tick().await.unwrap();
    assert_eq!(rep.swept_sats, Some(25_000));
    assert!(rep.held_back.is_empty(), "held_back={:?}", rep.held_back);
    assert!(renew_rows(&db).await.is_empty());
    assert!(rec
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/send"));

    // Manual "Move my money now" also goes straight through with nothing held back.
    let manual = engine.sweep_now().await.unwrap();
    assert_eq!(manual.swept_sats, Some(25_000));
    assert!(manual.sweep_refused.is_none());
    assert!(manual.held_back.is_empty());
}

#[tokio::test]
async fn actively_locking_round_still_holds_automatic_sweep_and_reports_held_back_on_manual() {
    let later = now_unix() + 20 * 86_400;
    let vtxos_body = coins(&[("locked", 20_000, later), ("free", 5_000, later)]);
    let rounds_body = r#"[{"id": 12, "state": "ongoing", "scheduled_height": null, "status": {"status": "pending"}, "participation": {"inputs": ["locked"], "outputs": []}, "unlock_hash": null, "funding_txid": null}]"#;
    let (base, rec) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (200, vtxos_body.clone()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 25000, "needs_refresh_sat": 0, "pending_in_round_sat": 0, "claimable_lightning_receive_sat": 0, "pending_board_sat": 0}"#
                .to_string(),
        ),
        "/api/v1/wallet/rounds" => (200, rounds_body.to_string()),
        "/api/v1/wallet/send" => (200, r#"{"message": "sent"}"#.to_string()),
        "/api/v1/exits/status/live" => (200, "[]".to_string()),
        _ => (200, "{}".to_string()),
    }
    });
    let dest = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(client, db.clone(), Some(dest));

    // Automatic sweep waits while a locking round runs.
    let auto = engine.tick().await.unwrap();
    assert!(auto.swept_sats.is_none());
    assert_eq!(
        auto.held_back,
        vec![HeldBack {
            kind: "renewing",
            sats: 20_000
        }]
    );
    assert!(!rec
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.route() == "/api/v1/wallet/send"));

    // Manual "Move my money now" sends the 5,000 free sats and names the 20,000 held back.
    let manual = engine.sweep_now().await.unwrap();
    assert_eq!(manual.swept_sats, Some(5_000));
    assert_eq!(
        manual.held_back,
        vec![HeldBack {
            kind: "renewing",
            sats: 20_000
        }]
    );
}

#[tokio::test]
async fn rounds_list_error_fails_closed_and_sends_nothing() {
    let later = now_unix() + 20 * 86_400;
    let vtxos_body = coins(&[("c1", 25_000, later)]);
    let (base, rec) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (200, vtxos_body.clone()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 25000, "needs_refresh_sat": 0, "pending_in_round_sat": 0, "claimable_lightning_receive_sat": 0, "pending_board_sat": 0}"#
                .to_string(),
        ),
        "/api/v1/wallet/rounds" => (500, "{}".to_string()),
        "/api/v1/wallet/send" => (200, r#"{"message": "sent"}"#.to_string()),
        "/api/v1/exits/status/live" => (200, "[]".to_string()),
        _ => (200, "{}".to_string()),
    }
    });
    let dest = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(client, db.clone(), Some(dest));

    let auto = engine.tick().await.unwrap();
    assert!(auto.swept_sats.is_none());
    assert!(auto
        .sweep_refused
        .as_deref()
        .is_some_and(|m| m.contains("Could not check whether your coins are being renewed")));

    let manual = engine.sweep_now().await.unwrap();
    assert!(manual.swept_sats.is_none());
    assert!(manual
        .sweep_refused
        .as_deref()
        .is_some_and(|m| m.contains("Could not check whether your coins are being renewed")));
    assert!(
        !rec.lock()
            .unwrap()
            .iter()
            .any(|r| r.route() == "/api/v1/wallet/send"),
        "no send may be attempted when the round list could not be read"
    );
}

#[tokio::test]
async fn an_emergency_withdrawal_pauses_sweeps() {
    let soon = now_unix() + 86_400;
    let (base, recorded) = spawn_settlement(move |req| match req.route() {
        "/api/v1/exits/status/live" => (
            200,
            r#"[{"vtxo_id": "v1", "state": {"type": "processing"}}]"#.to_string(),
        ),
        "/api/v1/wallet/vtxos" => (
            200,
            format!(
                r#"[{{"id": "v1", "amount_sat": 150000, "expires_at": {soon}, "state": {{"type": "spendable"}}}}]"#
            ),
        ),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 150000}"#.to_string()),
        _ => (200, "{}".to_string()),
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(
        client,
        db.clone(),
        Some("tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh"),
    );
    let report = engine.tick().await.unwrap();
    assert!(report.swept_sats.is_none());
    let report = engine.sweep_now().await.unwrap();
    assert!(report.swept_sats.is_none());
    assert!(report
        .sweep_refused
        .unwrap()
        .contains("emergency withdrawal"));
    assert!(!recorded.lock().unwrap().iter().any(|r| {
        r.route() == "/api/v1/wallet/refresh/vtxos" || r.route() == "/api/v1/wallet/send"
    }));
}

#[tokio::test]
async fn a_started_withdrawal_stays_paused_when_barkd_cannot_say_and_flags_claimable() {
    let state = Arc::new(std::sync::Mutex::new((404u16, "{}".to_string())));
    let s2 = state.clone();
    // Use mock::spawn directly so our explicit 404 on /exits/status/live is not
    // rewritten to 200 [] by spawn_settlement's default-route helper.
    let (base, recorded) = mock::spawn(move |req| match req.route() {
        "/api/v1/exits/status/live" => s2.lock().unwrap().clone(),
        "/api/v1/wallet/vtxos" => (200, "[]".to_string()),
        "/api/v1/wallet/balance" => (200, r#"{"spendable_sat": 0}"#.to_string()),
        _ => (404, "{}".to_string()),
    });
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let started = (now_unix() - 600).to_string();
    db.call(move |c| crate::settings::set(c, crate::emergency_exit::EXIT_STARTED_AT_KEY, &started))
        .await
        .unwrap();
    let engine = test_engine(client, db.clone(), None);
    engine.tick().await.unwrap();
    assert!(
        !recorded
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.route() == "/api/v1/wallet/vtxos"),
        "paused before reading coins"
    );
    // Ready to claim: the flag Home and the phone alert read.
    *state.lock().unwrap() = (
        200,
        r#"[{"vtxo_id": "v1", "state": {"type": "claimable"}}]"#.to_string(),
    );
    engine.tick().await.unwrap();
    let flag = db
        .call(|c| crate::settings::get(c, crate::emergency_exit::EXIT_CLAIMABLE_KEY))
        .await
        .unwrap();
    assert_eq!(flag.as_deref(), Some("true"));
    // Claimed and gone: the pause ends by itself.
    *state.lock().unwrap() = (200, "[]".to_string());
    engine.tick().await.unwrap();
    let (started, flag) = db
        .call(|c| {
            Ok((
                crate::settings::get(c, crate::emergency_exit::EXIT_STARTED_AT_KEY)?,
                crate::settings::get(c, crate::emergency_exit::EXIT_CLAIMABLE_KEY)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((started, flag), (None, None));
    assert!(
        recorded
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.route() == "/api/v1/wallet/vtxos"),
        "running normally again"
    );
}

#[test]
fn expiry_conversion_handles_heights_and_unknowns() {
    use crate::wallet::barkd::{Tip, Vtxo};
    let tip = Tip {
        height: 800,
        timestamp: 1_000_000,
    };
    let mk = |h: Option<u64>, t: Option<i64>| Vtxo {
        id: "v".into(),
        amount_sats: 1,
        expiry_height: h,
        expires_at: t,
    };
    assert_eq!(vtxo_expiry_unix(&mk(None, Some(5)), Some(&tip)), Some(5));
    assert_eq!(
        vtxo_expiry_unix(&mk(Some(900), None), Some(&tip)),
        Some(1_060_000)
    );
    assert_eq!(vtxo_expiry_unix(&mk(Some(700), None), Some(&tip)), Some(0));
    assert_eq!(vtxo_expiry_unix(&mk(Some(900), None), None), None);
    assert_eq!(vtxo_expiry_unix(&mk(None, None), Some(&tip)), None);
}

#[tokio::test]
async fn malformed_200_exits_and_rounds_json_fail_closed() {
    let later = now_unix() + 20 * 86_400;
    let vtxos_body = coins(&[("c1", 25_000, later)]);
    let exits_body = Arc::new(std::sync::Mutex::new("{}".to_string()));
    let exits_body_2 = exits_body.clone();
    let (base, rec) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/exits/status/live" => (200, exits_body_2.lock().unwrap().clone()),
        "/api/v1/wallet/vtxos" => (200, vtxos_body.clone()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 25000, "needs_refresh_sat": 0, "pending_in_round_sat": 0, "claimable_lightning_receive_sat": 0, "pending_board_sat": 0}"#
                .to_string(),
        ),
        "/api/v1/wallet/rounds" => (200, "{}".to_string()),
        "/api/v1/wallet/send" => (200, r#"{"message": "sent"}"#.to_string()),
        _ => (200, "{}".to_string()),
    }
    });
    let dest = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    let db = Db::open(":memory:").unwrap();
    let started = (now_unix() - 600).to_string();
    db.call(move |c| {
        crate::settings::set(c, crate::emergency_exit::EXIT_STARTED_AT_KEY, &started)?;
        crate::settings::set(c, crate::emergency_exit::EXIT_DESTINATION_KEY, "tb1qexit")
    })
    .await
    .unwrap();
    let engine = test_engine(client, db.clone(), Some(dest));

    // HTTP 200 `{}` from exits/status/live must NOT clear exit markers or unpause sweeps.
    let rep = engine.sweep_now().await.unwrap();
    assert!(rep.swept_sats.is_none());
    assert!(rep
        .sweep_refused
        .as_deref()
        .is_some_and(|m| m.contains("emergency withdrawal")));
    let kept = db
        .call(|c| crate::settings::get(c, crate::emergency_exit::EXIT_STARTED_AT_KEY))
        .await
        .unwrap();
    assert!(
        kept.is_some(),
        "malformed 200 exits_live must not clear exit_started_at"
    );

    // Once exits_live returns an empty array, exit markers clear — then HTTP 200 `{}`
    // from /wallet/rounds must still fail closed and refuse to send.
    *exits_body.lock().unwrap() = "[]".to_string();
    let rep2 = engine.sweep_now().await.unwrap();
    assert!(rep2.swept_sats.is_none());
    assert!(rep2
        .sweep_refused
        .as_deref()
        .is_some_and(|m| m.contains("Could not check whether your coins are being renewed")));
    assert!(
        !rec.lock()
            .unwrap()
            .iter()
            .any(|r| r.route() == "/api/v1/wallet/send"),
        "malformed 200 /wallet/rounds must never permit a send"
    );
}

#[tokio::test]
async fn unreadable_exits_live_without_exit_marker_and_missing_round_inputs_fail_closed() {
    let later = now_unix() + 20 * 86_400;
    let vtxos_body = coins(&[("c1", 25_000, later)]);
    let exits_resp = Arc::new(std::sync::Mutex::new((200u16, "{}".to_string())));
    let exits_resp_2 = exits_resp.clone();
    let rounds_resp = Arc::new(std::sync::Mutex::new((
        200u16,
        r#"[{"state": "pending"}]"#.to_string(),
    )));
    let rounds_resp_2 = rounds_resp.clone();
    let (base, rec) = spawn_settlement(move |req| {
        match req.route() {
        "/api/v1/exits/status/live" => exits_resp_2.lock().unwrap().clone(),
        "/api/v1/wallet/vtxos" => (200, vtxos_body.clone()),
        "/api/v1/wallet/balance" => (
            200,
            r#"{"spendable_sat": 25000, "needs_refresh_sat": 0, "pending_in_round_sat": 0, "claimable_lightning_receive_sat": 0, "pending_board_sat": 0}"#
                .to_string(),
        ),
        "/api/v1/wallet/rounds" => rounds_resp_2.lock().unwrap().clone(),
        "/api/v1/wallet/send" => (200, r#"{"message": "sent"}"#.to_string()),
        _ => (200, "{}".to_string()),
    }
    });
    let dest = "tark1pe2tczy3pqflsjdvj46amgam8k4j4dxwd4wxgd39jfawf8caj9g7z2wy9d6dlzqq209rjh";
    let client =
        crate::wallet::barkd::BarkdClient::new(crate::wallet::barkd::BarkdConfig::new(&base, "t"))
            .unwrap();
    // Fresh DB with NO exit_started_at marker: unreadable exits/status/live must still pause.
    let db = Db::open(":memory:").unwrap();
    let engine = test_engine(client, db, Some(dest));

    // 1. Malformed HTTP 200 `{}` on /exits/status/live pauses automatic and manual sweeps.
    let auto1 = engine.tick().await.unwrap();
    assert!(auto1.swept_sats.is_none());
    let man1 = engine.sweep_now().await.unwrap();
    assert!(man1.swept_sats.is_none());
    assert!(man1
        .sweep_refused
        .as_deref()
        .is_some_and(|m| m.contains("emergency withdrawal")));

    // 2. HTTP 500 on /exits/status/live also pauses sweeps with no exit marker.
    *exits_resp.lock().unwrap() = (500, "internal error".to_string());
    let man2 = engine.sweep_now().await.unwrap();
    assert!(man2.swept_sats.is_none());
    assert!(man2
        .sweep_refused
        .as_deref()
        .is_some_and(|m| m.contains("emergency withdrawal")));

    // 3. Once /exits/status/live returns [], /wallet/rounds missing `participation` fails closed.
    *exits_resp.lock().unwrap() = (200, "[]".to_string());
    let man3 = engine.sweep_now().await.unwrap();
    assert!(man3.swept_sats.is_none());
    assert!(man3
        .sweep_refused
        .as_deref()
        .is_some_and(|m| m.contains("Could not check whether your coins are being renewed")));

    assert!(
        !rec.lock()
            .unwrap()
            .iter()
            .any(|r| r.route() == "/api/v1/wallet/send"),
        "none of the fail-closed conditions may broadcast a sweep"
    );
}
