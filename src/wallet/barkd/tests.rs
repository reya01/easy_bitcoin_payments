use super::mock;
use super::*;

#[test]
fn btc_error_amounts_become_sats() {
    // Observed on mainnet (barkd 0.8.0 drill, F10).
    assert_eq!(
        btc_amounts_to_sats(
            "Insufficient money available. Needed 0.00999999 BTC but 0.00004000 BTC is available"
        ),
        "Insufficient money available. Needed 999999 sats but 4000 sats is available"
    );
    assert_eq!(
        btc_amounts_to_sats("Needed 0.00000900 BTC but 0 BTC is available"),
        "Needed 900 sats but 0 sats is available"
    );
    assert_eq!(
        btc_amounts_to_sats(
            "board amount is less than minimum board amount required by server (0.00050000 BTC)"
        ),
        "board amount is less than minimum board amount required by server (50000 sats)"
    );
}

#[test]
fn btc_rewriter_leaves_other_text_alone() {
    for text in [
        "",
        "HTTP 400: invalid destination",
        "missing field `destination` at line 1 column 2",
        "see BTC price",
        "-1 BTC",
        "1e3 BTC",
        "0.123456789 BTC",
        "x.5 BTC",
    ] {
        assert_eq!(btc_amounts_to_sats(text), text, "{text}");
    }
    assert_eq!(btc_amounts_to_sats("1 BTC"), "100000000 sats");
    assert_eq!(btc_decimal_to_sats("99999999999999999999"), None);
}

#[tokio::test]
async fn rejected_error_shows_sats_not_btc() {
    let (base, _) = mock::spawn(|_| {
        (
            500,
            r#"{"message": "Insufficient money available. Needed 0.00000900 BTC but 0 BTC is available"}"#.to_string(),
        )
    });
    let err = match client(&base).balances().await {
        Ok(_) => panic!("a 500 must be an error"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("Needed 900 sats but 0 sats"), "{err}");
    assert!(!err.contains("BTC"), "{err}");
}

fn client(base: &str) -> BarkdClient {
    BarkdClient::new(BarkdConfig::new(base, "test-token")).expect("client")
}

#[tokio::test]
async fn every_request_carries_the_bearer_token() {
    let (base, recorded) = mock::spawn(|_| (200, r#"{"spendable_sat": 2}"#.to_string()));
    client(&base).balances().await.expect("balances");
    let all = recorded.lock().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].authorization.as_deref(), Some("Bearer test-token"));
    assert_eq!(all[0].path, "/api/v1/wallet/balance");
}

#[tokio::test]
async fn money_in_a_refresh_counts_as_in_transit_not_spendable() {
    // The balance captured from the signet droplet while three coins
    // were being refreshed: spendable 0, 2,828 in a round.
    let (base, _rec) = mock::spawn(|_| {
        (
            200,
            r#"{"spendable_sat":0,"needs_refresh_sat":0,"pending_lightning_send_sat":0,
                "claimable_lightning_receive_sat":300,"pending_in_round_sat":2828,
                "pending_board_sat":0,"pending_arkoor_send_sat":0}"#
                .to_string(),
        )
    });
    let b = client(&base).balances().await.expect("balances");
    assert_eq!(
        b.offchain_sats, 0,
        "transfers still see only what is spendable"
    );
    assert_eq!(b.pending_in_round_sats, 2_828);
    assert_eq!(b.in_transit_sats(), 3_128);
}

#[tokio::test]
async fn connection_refused_maps_to_unavailable() {
    // Grab a loopback port that nothing listens on.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let err = client(&format!("http://{addr}/api/v1"))
        .balances()
        .await
        .unwrap_err();
    assert!(matches!(err, WalletError::Unavailable(_)), "got: {err:?}");
}

#[tokio::test]
async fn unauthorized_maps_to_rejected_without_echoing_the_body() {
    let (base, _) = mock::spawn(|_| (401, r#"{"error":"bad token test-token"}"#.to_string()));
    let err = client(&base).balances().await.unwrap_err();
    match err {
        WalletError::Rejected(msg) => {
            assert!(
                msg.contains("EBP_BARKD_TOKEN"),
                "message should point at the token: {msg}"
            );
            assert!(!msg.contains("test-token"), "must not echo the body: {msg}");
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[tokio::test]
async fn server_errors_map_to_unavailable() {
    let (base, _) = mock::spawn(|_| (500, "boom".to_string()));
    let err = client(&base).balances().await.unwrap_err();
    assert!(matches!(err, WalletError::Unavailable(_)), "got: {err:?}");
}

#[tokio::test]
async fn error_bodies_have_the_token_scrubbed() {
    let (base, _) = mock::spawn(|_| (400, "invalid request for test-token".to_string()));
    let err = client(&base).balances().await.unwrap_err();
    let msg = match err {
        WalletError::Rejected(m) | WalletError::Unavailable(m) => m,
    };
    assert!(msg.contains("<redacted>"), "scrubbed: {msg}");
    assert!(!msg.contains("test-token"), "scrubbed: {msg}");
}

#[tokio::test]
async fn parses_balances() {
    // VERIFIED live shape (barkd 0.8.0 signet): flat per-state map.
    let (base, _) = mock::spawn(|_| {
        (
            200,
            r#"{"spendable_sat": 21000, "needs_refresh_sat": 0, "claimable_lightning_receive_sat": 0, "pending_in_round_sat": 0}"#.to_string(),
        )
    });
    let b = client(&base).balances().await.unwrap();
    assert_eq!(b.offchain_sats, 21000);
    assert_eq!(b.claimable_lightning_sats, 0);
}

#[tokio::test]
async fn parses_balances_with_claimable_lightning() {
    // Claimable Lightning receives are added on request.
    let (base, _) = mock::spawn(|_| {
        (
            200,
            r#"{"spendable_sat": 100, "claimable_lightning_receive_sat": 50}"#.to_string(),
        )
    });
    let b = client(&base).balances().await.unwrap();
    assert_eq!(b.offchain_sats, 100);
    assert_eq!(b.claimable_lightning_sats, 50);
}

#[tokio::test]
async fn missing_balance_fields_fail_loudly() {
    let (base, _) = mock::spawn(|_| (200, r#"{"total": 7}"#.to_string()));
    let err = client(&base).balances().await.unwrap_err();
    assert!(matches!(err, WalletError::Rejected(_)), "got: {err:?}");
}

#[tokio::test]
async fn parses_onchain_balance() {
    let (base, _) = mock::spawn(|_| {
        (
            200,
            r#"{"total_sat": 30500, "trusted_spendable_sat": 30000, "confirmed_sat": 30000}"#
                .to_string(),
        )
    });
    let b = client(&base).onchain_balance().await.unwrap();
    assert_eq!(b.confirmed_sats, 30_000);
    assert_eq!(b.unconfirmed_sats, 500);
}

#[tokio::test]
async fn parses_vtxos_in_both_shapes() {
    let split = r#"[{"id": "a", "amount_sat": 100, "expires_at": 1750000000, "state": {"type": "spendable"}}, {"id": "b", "amount_sat": 50, "expiry_height": 900, "state": {"type": "locked", "movement_id": 1}}]"#;
    let (base, _) = mock::spawn(move |_| (200, split.to_string()));
    let set = client(&base).vtxos().await.unwrap();
    assert_eq!(set.spendable.len(), 1);
    assert_eq!(set.pending.len(), 1);
    assert_eq!(set.spendable[0].id, "a");
    assert_eq!(set.pending[0].expiry_height, Some(900));

    let flat = r#"[{"id": "c", "amount_sat": 7, "state": {"type": "spendable"}}]"#;
    let (base, _) = mock::spawn(move |_| (200, flat.to_string()));
    let set = client(&base).vtxos().await.unwrap();
    assert_eq!(set.spendable.len(), 1);
    assert_eq!(set.pending.len(), 0);
}

#[tokio::test]
async fn vtxo_queue_converts_expiry_heights_with_the_tip() {
    let (base, _) = mock::spawn(|req| match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[{"id": "v1", "amount_sats": 100, "expiry_height": 900}]"#.to_string(),
        ),
        "/api/v1/bitcoin/tip" => (200, r#"{"tip_height": 800}"#.to_string()),
        _ => (404, "{}".to_string()),
    });
    let queue = client(&base).vtxo_queue().await.unwrap();
    assert_eq!(queue.len(), 1);
    // barkd's tip carries no timestamp (pinned OpenAPI: only
    // `tip_height`), so the tip time is "now": expiry = now + 100 blocks
    // * 600s, within a few seconds of test runtime.
    let expected = crate::util::now_unix() + 100 * 600;
    assert!(
        (queue[0].expires_at - expected).abs() <= 5,
        "expires_at {} not within 5s of {expected}",
        queue[0].expires_at
    );
}

#[tokio::test]
async fn history_reads_the_current_endpoint_with_no_query() {
    // R14: GET /api/v1/history (not the deprecated /wallet/history),
    // bare array, and no speculative since/cursor/limit parameters.
    let page = r#"[{"id": 1, "status": "successful", "subsystem": {"name": "lightning", "kind": "receive"}, "received_on": [{"destination": {"type": "invoice", "value": "lnbc1"}, "amount_sat": 1000}], "metadata": {"htlc_vtxos": ["v1"]}, "time": {"created_at": "2026-11-01T13:50:21Z", "updated_at": "2026-11-01T13:50:21Z"}}]"#;
    let (base, recorded) = mock::spawn(move |_| (200, page.to_string()));
    let entries = client(&base).payments_since(99).await.unwrap();
    assert_eq!(entries.len(), 1);
    let all = recorded.lock().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].path, "/api/v1/history");
}

#[tokio::test]
async fn notifications_are_counted_and_the_mark_is_passed_back() {
    let body = r#"{"notifications": [{"type": "movement-created", "movement": {}}, {"type": "channel-lagging"}], "last_pushed_at": "2026-11-28T20:00:01Z"}"#;
    let (base, recorded) = mock::spawn(move |_| (200, body.to_string()));
    let c = client(&base);
    let (count, last) = c.wait_notifications(None).await.unwrap();
    assert_eq!(count, 2);
    assert_eq!(last.as_deref(), Some("2026-11-28T20:00:01Z"));
    c.wait_notifications(last.as_deref()).await.unwrap();
    let all = recorded.lock().unwrap();
    assert_eq!(
        all[0].path, "/api/v1/notifications/wait",
        "no since the first time"
    );
    assert_eq!(all[1].route(), "/api/v1/notifications/wait");
    assert!(
        all[1].path.contains("since=2026-11-28T20%3A00%3A01Z"),
        "{}",
        all[1].path
    );
}

#[tokio::test]
async fn an_empty_or_odd_notifications_answer_counts_as_nothing() {
    let (base, _) = mock::spawn(|_| (200, r#"{"notifications": []}"#.to_string()));
    assert_eq!(
        client(&base).wait_notifications(None).await.unwrap(),
        (0, None)
    );
    let (base, _) = mock::spawn(|_| (200, "{}".to_string()));
    assert_eq!(
        client(&base).wait_notifications(None).await.unwrap(),
        (0, None)
    );
    let (base, _) = mock::spawn(|_| (404, "not found".to_string()));
    assert!(client(&base).wait_notifications(None).await.is_err());
}

/// A random JSON value shaped roughly like a barkd history page, with the
/// field names the parser looks for and broken values in them.
fn random_history_json(rng: &mut crate::fuzz::Rng, depth: u32) -> Json {
    const KEYS: [&str; 22] = [
        "history",
        "id",
        "status",
        "subsystem",
        "name",
        "kind",
        "received_on",
        "destination",
        "type",
        "value",
        "amount_sat",
        "metadata",
        "htlc_vtxos",
        "time",
        "created_at",
        "updated_at",
        "address",
        "amount_sats",
        "vtxo_id",
        "txid",
        "detected_at",
        "direction",
    ];
    let leaf = |rng: &mut crate::fuzz::Rng| -> Json {
        match rng.below(9) {
            0 => Json::Null,
            1 => Json::Bool(rng.below(2) == 0),
            2 => Json::from(rng.next() as i64),
            3 => Json::from(-(rng.below(1_000_000) as i64)),
            4 => Json::from(rng.below(100_000_000) as i64),
            5 => Json::from("receive"),
            6 => Json::from("2026-11-28T20:00:01Z"),
            7 => Json::from(
                [
                    "ark1qx",
                    "lnbc1",
                    "successful",
                    "invoice",
                    "address",
                    "",
                    "lightning",
                ][rng.below(7) as usize],
            ),
            _ => Json::from(String::from_utf8_lossy(&rng.bytes(12)).to_string()),
        }
    };
    if depth == 0 {
        return leaf(rng);
    }
    match rng.below(4) {
        0 => {
            let n = rng.below(4);
            Json::Array(
                (0..n)
                    .map(|_| random_history_json(rng, depth - 1))
                    .collect(),
            )
        }
        1 | 2 => {
            let mut m = serde_json::Map::new();
            for _ in 0..rng.below(7) {
                let k = KEYS[rng.below(KEYS.len() as u64) as usize];
                m.insert(k.to_string(), random_history_json(rng, depth - 1));
            }
            Json::Object(m)
        }
        _ => leaf(rng),
    }
}

#[test]
fn fuzz_broken_wallet_history_never_crashes_and_never_yields_a_payment_without_a_key() {
    for case in 0..crate::fuzz::cases(5_000) {
        let mut rng = crate::fuzz::Rng::for_case(0x4157, case);
        let page = random_history_json(&mut rng, 5);
        let Ok(parsed) = parse_history_page(page.clone()) else {
            continue;
        };
        for entry in parsed.entries {
            for p in entry.into_wallet_payments().unwrap_or_default() {
                // Without a coin id or transaction id a payment could be counted twice.
                assert!(
                    p.vtxo_id.is_some() || p.txid.is_some(),
                    "case {case}: a payment without a key from {page}"
                );
            }
        }
    }
}

#[test]
fn history_entries_map_to_wallet_payments() {
    let entry = |json: &str| serde_json::from_str::<HistoryEntry>(json).unwrap();
    // POSITIVE receive evidence is REQUIRED (fail-closed): the credit
    // path accepts only entries barkd itself marks as receives —
    // subsystem.kind "receive" (verified live, LN drill), received_on
    // non-empty (verified live), or an explicit direction field.
    let ark = entry(
        r#"{"address": "ark1qinv", "amount_sats": 1000, "vtxo_id": "v1", "detected_at": 10, "status": "successful", "subsystem": {"name": "lightning", "kind": "receive"}}"#,
    )
    .into_wallet_payments()
    .unwrap();
    let ark = &ark[0];
    assert_eq!(ark.address, "ark1qinv");
    assert_eq!(ark.amount_sats, 1000);
    assert!(matches!(ark.rail, Rail::Ark));

    let onchain = entry(
        r#"{"address": "bc1qinv", "amount_sats": 5, "txid": "t", "created_at": 11, "status": "successful", "received_on": [{"destination": {"type": "address", "value": "bc1qinv"}, "amount_sat": 5}]}"#,
    )
    .into_wallet_payments()
    .unwrap();
    let onchain = &onchain[0];
    assert!(matches!(onchain.rail, Rail::Onchain));
    assert_eq!(onchain.detected_at, 11);

    let explicit = entry(
        r#"{"address": "a", "amount_sats": 7, "txid": "t2", "detected_at": 1, "status": "successful", "direction": "receive"}"#,
    )
    .into_wallet_payments()
    .unwrap();
    assert_eq!(explicit[0].amount_sats, 7);

    // NEVER credited (fail-closed), each for its own reason:
    // outbound send (verified live shape: subsystem.kind "send").
    assert!(entry(
        r#"{"address": "a", "amount_sats": 1, "vtxo_id": "v", "detected_at": 1, "subsystem": {"name": "wallet", "kind": "send"}}"#,
    )
    .into_wallet_payments()
    .is_none());
    // speculative top-level type/kind discriminators are NOT directions
    assert!(entry(
        r#"{"address": "a", "amount_sats": 1, "vtxo_id": "v", "detected_at": 1, "type": "vtxo"}"#,
    )
    .into_wallet_payments()
    .is_none());
    // no receive signal at all (round movements look exactly like this)
    assert!(
        entry(r#"{"amount_sats": 1, "vtxo_id": "v", "detected_at": 1}"#)
            .into_wallet_payments()
            .is_none()
    );
    // amount but no dedupe key / no address / non-positive amount
    assert!(
        entry(r#"{"address": "a", "amount_sats": 1, "detected_at": 1}"#)
            .into_wallet_payments()
            .is_none()
    );
    assert!(
        entry(
            r#"{"address": "a", "amount_sats": 0, "vtxo_id": "v", "detected_at": 1, "subsystem": {"kind": "receive"}}"#,
        )
        .into_wallet_payments()
        .is_none()
    );
    // a SEND entry wearing a positive amount and an invoice-like
    // address (the fake-payment vector) never credits
    assert!(entry(
        r#"{"address": "ark1qinv", "amount_sats": 1000, "vtxo_id": "v9", "detected_at": 10, "intended_balance_sat": -1000, "sent_to": ["ark1qother"]}"#,
    )
    .into_wallet_payments()
    .is_none());
}

#[tokio::test]
async fn ark_send_posts_destination_and_amount() {
    let (base, recorded) = mock::spawn(|_| (200, r#"{"sent": true}"#.to_string()));
    client(&base)
        .ark_send("ark1merchant", 50_000)
        .await
        .unwrap();
    let all = recorded.lock().unwrap();
    assert_eq!(all[0].method, "POST");
    assert_eq!(all[0].path, "/api/v1/wallet/send");
    let body: serde_json::Value = serde_json::from_str(&all[0].body).unwrap();
    assert_eq!(body["destination"], "ark1merchant");
    assert_eq!(body["amount_sat"], 50_000);
    // The rail is named, so a refused Ark send can never become a different kind of payment.
    assert_eq!(body["method"], "ark");
}

#[tokio::test]
async fn one_unreadable_coin_does_not_hide_the_others() {
    let (base, _r) = mock::spawn(|_| {
        (
            200,
            r#"[{"id": "bad", "amount_sat": "lots", "state": {"type": "spendable"}},
                {"id": "good", "amount_sat": 5000, "expires_at": 9999999999, "state": {"type": "spendable"}}]"#
                .to_string(),
        )
    });
    let set = client(&base).vtxos().await.unwrap();
    assert_eq!(set.spendable.len(), 1);
    assert_eq!(set.spendable[0].id, "good");
}

#[tokio::test]
async fn offboard_all_posts_the_address() {
    let (base, recorded) = mock::spawn(|_| (200, "{}".to_string()));
    client(&base).offboard_all("bc1qmerchant").await.unwrap();
    let all = recorded.lock().unwrap();
    assert_eq!(all[0].method, "POST");
    assert_eq!(all[0].path, "/api/v1/wallet/offboard/all");
    let body: serde_json::Value = serde_json::from_str(&all[0].body).unwrap();
    assert_eq!(body["address"], "bc1qmerchant");
}

#[tokio::test]
async fn ln_invoice_parses_the_bolt11() {
    let (base, recorded) = mock::spawn(|_| {
        (
            200,
            r#"{"invoice": "lnbc1...", "identifier": "rec_1"}"#.to_string(),
        )
    });
    let ln = client(&base).ln_invoice(21_000, "order 1").await.unwrap();
    assert_eq!(ln.bolt11, "lnbc1...");
    assert_eq!(ln.identifier.as_deref(), Some("rec_1"));
    let all = recorded.lock().unwrap();
    assert_eq!(all[0].path, "/api/v1/lightning/receives/invoice");
    let body: serde_json::Value = serde_json::from_str(&all[0].body).unwrap();
    assert_eq!(body["amount_sat"], 21_000);
    assert!(body.get("expiry_secs").is_none());
}

#[tokio::test]
async fn ln_invoice_can_expire_with_the_payment_request() {
    let (base, recorded) = mock::spawn(|_| (200, r#"{"invoice": "lnbc1..."}"#.to_string()));
    client(&base)
        .ln_invoice_with_expiry(21_003, "order 1", Some(1_200))
        .await
        .unwrap();
    let all = recorded.lock().unwrap();
    let body: serde_json::Value = serde_json::from_str(&all[0].body).unwrap();
    assert_eq!(body["expiry_secs"], 1_200);
}

#[tokio::test]
async fn live_history_page_credits_exactly_the_real_receive() {
    // VERBATIM /wallet/history capture (barkd 0.8.0, signet, till
    // wallet, 2026-11-03; identifiers genericized). This is the ground
    // truth the fail-closed credit path must satisfy: one creditable
    // receive (LN, 5000 sat, bolt11 destination), and NOT ONE round
    // movement, send, or board crediting anything.
    let page: &str = r#"[
 {
  "id": 6,
  "status": "successful",
  "subsystem": {
   "name": "bark.round",
   "kind": "refresh"
  },
  "metadata": {
   "funding_txid": "f897b21a5ea98a4a47a584136aab88ceeb27372ead90b29d32e28eb05513477b"
  },
  "intended_balance_sat": 0,
  "effective_balance_sat": 0,
  "offchain_fee_sat": 0,
  "sent_to": [],
  "received_on": [],
  "input_vtxos": [
   "3e09c14cedfe39f983fb0fb3fbd298487ac2cf9f6eec9ebddb766dc246d5ac30:0",
   "4055b76ff8b6a80996c90f92dcdcdf39ba3e39d23fc7125af021c8410b0a30a4:0",
   "e6e1f92ebea7467fa4b41c1dd75ffc9f309854052f7803b744a28edc5a2b5f1b:0"
  ],
  "output_vtxos": [
   "f046feb28d59eab17f3ee789763c2ff26d9ec7cea6a126e314deb4bced9809f6:0"
  ],
  "exited_vtxos": [],
  "time": {
   "created_at": "2026-11-02T23:05:17.727256603Z",
   "updated_at": "2026-11-02T23:38:20.304381817Z",
   "completed_at": "2026-11-02T23:38:20.304413147Z"
  }
 },
 {
  "id": 5,
  "status": "successful",
  "subsystem": {
   "name": "bark.arkoor",
   "kind": "send"
  },
  "intended_balance_sat": -100,
  "effective_balance_sat": -100,
  "offchain_fee_sat": 0,
  "sent_to": [
   {
"destination": {
 "type": "ark",
 "value": "tark1qfakefakefakefakefakefakefakefakefakefakefakefakefake01"
},
"amount_sat": 100
   }
  ],
  "received_on": [],
  "input_vtxos": [
   "92df110cb81559d0103d6dc6e0e96fcc929d36bdb498371a1490eba67e4829f7:0"
  ],
  "output_vtxos": [
   "3e09c14cedfe39f983fb0fb3fbd298487ac2cf9f6eec9ebddb766dc246d5ac30:0",
   "4055b76ff8b6a80996c90f92dcdcdf39ba3e39d23fc7125af021c8410b0a30a4:0",
   "e6e1f92ebea7467fa4b41c1dd75ffc9f309854052f7803b744a28edc5a2b5f1b:0"
  ],
  "exited_vtxos": [],
  "time": {
   "created_at": "2026-11-02T04:39:18.826066767Z",
   "updated_at": "2026-11-02T04:39:19.301089477Z",
   "completed_at": "2026-11-02T04:39:19.303103567Z"
  }
 },
 {
  "id": 4,
  "status": "successful",
  "subsystem": {
   "name": "bark.round",
   "kind": "refresh"
  },
  "metadata": {
   "funding_txid": "96da230e67cba7dd4fc568cd5803d7cbecd75b6e030b1ae1e37853efe40400a6"
  },
  "intended_balance_sat": 0,
  "effective_balance_sat": 0,
  "offchain_fee_sat": 0,
  "sent_to": [],
  "received_on": [],
  "input_vtxos": [
   "593e00f8f1a6fbd9c7f6c95f6b16ce32b8be45de023ef774d94babbbdd57937f:0"
  ],
  "output_vtxos": [
   "92df110cb81559d0103d6dc6e0e96fcc929d36bdb498371a1490eba67e4829f7:0"
  ],
  "exited_vtxos": [],
  "time": {
   "created_at": "2026-11-01T23:20:17.422331748Z",
   "updated_at": "2026-11-01T23:23:23.874179698Z",
   "completed_at": "2026-11-01T23:23:23.874206298Z"
  }
 },
 {
  "id": 3,
  "status": "successful",
  "subsystem": {
   "name": "bark.lightning_receive",
   "kind": "receive"
  },
  "metadata": {
   "htlc_vtxos": [
"6c5b7874d683bb81470f1fb0347f3e2ffef3c60e631dcccfad33639dc14845a8:0"
   ],
   "payment_hash": "e4eb9547e8ec588cc8da67a491858d74b4951ced632a2daefdaeeda4743ac975",
   "payment_preimage": "dd192d67869a1e31201c3f3312dbdeb1469a90fcb78add71cee566e9eac92044"
  },
  "intended_balance_sat": 5000,
  "effective_balance_sat": 5000,
  "offchain_fee_sat": 0,
  "sent_to": [],
  "received_on": [
   {
"destination": {
 "type": "invoice",
 "value": "lntbs50u1GENERICIZED-invoice-string-replace-me"
},
"amount_sat": 5000
   }
  ],
  "input_vtxos": [],
  "output_vtxos": [
   "593e00f8f1a6fbd9c7f6c95f6b16ce32b8be45de023ef774d94babbbdd57937f:0"
  ],
  "exited_vtxos": [],
  "time": {
   "created_at": "2026-11-01T20:42:10.928527754Z",
   "updated_at": "2026-11-01T20:42:11.695904825Z",
   "completed_at": "2026-11-01T20:42:11.695905935Z"
  }
 },
 {
  "id": 2,
  "status": "successful",
  "subsystem": {
   "name": "bark.arkoor",
   "kind": "send"
  },
  "intended_balance_sat": -29987,
  "effective_balance_sat": -29987,
  "offchain_fee_sat": 0,
  "sent_to": [
   {
"destination": {
 "type": "ark",
 "value": "tark1qfakefakefakefakefakefakefakefakefakefakefakefakefake02"
},
"amount_sat": 29987
   }
  ],
  "received_on": [],
  "input_vtxos": [
   "fbbda5bf2306aaaecb70093e8b59be4a81d054a8d417a0c0e5759b5873061650:0"
  ],
  "output_vtxos": [],
  "exited_vtxos": [],
  "time": {
   "created_at": "2026-11-01T18:31:34.211412168Z",
   "updated_at": "2026-11-01T18:31:34.211412168Z",
   "completed_at": "2026-11-01T18:31:34.520475478Z"
  }
 },
 {
  "id": 1,
  "status": "successful",
  "subsystem": {
   "name": "bark.board",
   "kind": "board"
  },
  "metadata": {
   "chain_anchor": "734cf3347d7c2bd73e93fc52487f1743a5239f04a7bae1926d06944743cc8367:0",
   "onchain_fee_sat": 13
  },
  "intended_balance_sat": 29987,
  "effective_balance_sat": 29987,
  "offchain_fee_sat": 0,
  "sent_to": [],
  "received_on": [],
  "input_vtxos": [],
  "output_vtxos": [
   "fbbda5bf2306aaaecb70093e8b59be4a81d054a8d417a0c0e5759b5873061650:0"
  ],
  "exited_vtxos": [],
  "time": {
   "created_at": "2026-11-01T13:50:21.463235443Z",
   "updated_at": "2026-11-01T13:50:21.467817643Z",
   "completed_at": "2026-11-01T14:15:51.255260130Z"
  }
 }
]"#;
    let (base, _) = mock::spawn(move |_| (200, page.to_string()));
    let entries = client(&base).payments_since(0).await.unwrap();
    let credited: Vec<WalletPayment> = entries
        .into_iter()
        .filter_map(HistoryEntry::into_wallet_payments)
        .flatten()
        .collect();
    assert_eq!(
        credited.len(),
        1,
        "exactly the real receive credits: {credited:?}"
    );
    let p = &credited[0];
    assert!(
        p.address.starts_with("lntbs"),
        "LN receive attributes by its BOLT11: {}",
        p.address
    );
    assert_eq!(p.amount_sats, 5000);
    assert!(
        matches!(p.rail, Rail::Lightning),
        "a Lightning receive is recorded as Lightning, not Ark"
    );
    assert!(
        p.vtxo_id.as_deref().unwrap_or("").contains(':'),
        "dedupe key is the HTLC outpoint"
    );
    assert!(
        p.detected_at > 1_700_000_000,
        "cursor timestamp parsed from time.completed_at"
    );
}

#[tokio::test]
async fn the_bridge_maps_history_to_wallet_payments() {
    let page = r#"[{"address": "ark1qinv", "amount_sats": 1000, "vtxo_id": "v1", "detected_at": 42, "status": "successful", "subsystem": {"name": "lightning", "kind": "receive"}}]"#;
    let (base, _) = mock::spawn(move |_| (200, page.to_string()));
    let wallet = BarkdWallet::new(BarkdConfig::new(base, "test-token")).unwrap();
    // Called from inside a tokio context on purpose: the bridge must
    // not panic the way a bare Runtime::block_on would.
    let payments = wallet.poll_payments(0).unwrap();
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].address, "ark1qinv");
    assert_eq!(payments[0].amount_sats, 1000);
    assert!(matches!(payments[0].rail, Rail::Ark));
}

#[tokio::test]
async fn rejects_pre_09_guessed_and_nested_wallet_shapes() {
    // Nested object must never satisfy a top-level balance read.
    let (base, _) = mock::spawn(|_| (200, r#"{"nested": {"spendable_sat": 999}}"#.to_string()));
    assert!(matches!(
        client(&base).balances().await,
        Err(WalletError::Rejected(_))
    ));

    // Legacy wrapper objects are refused for /wallet/vtxos and /history.
    let (base, _) = mock::spawn(|_| (200, r#"{"vtxos": []}"#.to_string()));
    assert!(matches!(
        client(&base).vtxos().await,
        Err(WalletError::Rejected(_))
    ));
    assert!(matches!(
        parse_history_page(serde_json::json!({"history": []})),
        Err(WalletError::Rejected(_))
    ));

    // Unconfirmed-only or bare-integer on-chain balances fail closed.
    assert!(matches!(
        parse_onchain_balance(serde_json::json!(50_000)),
        Err(WalletError::Rejected(_))
    ));
    assert!(matches!(
        parse_onchain_balance(serde_json::json!({"total_sat": 50_000})),
        Err(WalletError::Rejected(_))
    ));
    let confirmed = parse_onchain_balance(serde_json::json!({"confirmed_sat": 12_000})).unwrap();
    assert_eq!(confirmed.confirmed_sats, 12_000);
    assert_eq!(confirmed.unconfirmed_sats, 0);

    // Legacy field aliases for tip and lightning invoice fail closed.
    let (base, _) = mock::spawn(|_| (200, r#"{"height": 800}"#.to_string()));
    assert!(matches!(
        client(&base).bitcoin_tip().await,
        Err(WalletError::Rejected(_))
    ));
    let (base, _) = mock::spawn(|_| (200, r#"{"bolt11": "lnbc1..."}"#.to_string()));
    assert!(matches!(
        client(&base).ln_invoice(1000, "test").await,
        Err(WalletError::Rejected(_))
    ));
}

#[tokio::test]
async fn health_maps_the_asp_connection() {
    let (base, _) = mock::spawn(|_| {
        (
            200,
            r#"{"connected": true, "asp_url": "https://ark.example"}"#.to_string(),
        )
    });
    let wallet = BarkdWallet::new(BarkdConfig::new(base, "t")).unwrap();
    let health = wallet.health();
    assert!(health.reachable);
    assert_eq!(health.asp, AspStatus::Ok);
    assert_eq!(health.detail, "connected to the ASP");
    assert!(!health.detail.contains("ark.example"));
}

#[tokio::test]
async fn a_refused_invoice_expiry_falls_back_to_the_servers_default() {
    // An Ark server whose longest invoice lifetime is shorter than ours.
    let (base, recorded) = mock::spawn(|req| {
        if req.body.contains("expiry_secs") {
            (400, r#"{"message": "expiry too long"}"#.to_string())
        } else {
            (200, r#"{"invoice": "lnbc1fallback"}"#.to_string())
        }
    });
    let wallet = BarkdWallet::new(BarkdConfig::new(base, "t")).unwrap();
    let ln = wallet.lightning_invoice(21_000, "order 1", 1_200).unwrap();
    assert_eq!(ln.bolt11, "lnbc1fallback");
    assert_eq!(
        recorded.lock().unwrap().len(),
        2,
        "one refused try, one retry"
    );
}

#[tokio::test]
async fn unreachable_barkd_reports_down() {
    let wallet = BarkdWallet::new(BarkdConfig::new("http://127.0.0.1:9/api/v1", "t")).unwrap();
    let health = wallet.health();
    assert!(!health.reachable);
    assert_eq!(health.asp, AspStatus::Unknown);
}

#[test]
fn bridge_executes_concurrent_calls_in_parallel() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let cur = Arc::clone(&in_flight);
    let peak = Arc::clone(&max_in_flight);

    let (base, _) = mock::spawn(move |_| {
        let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(150));
        cur.fetch_sub(1, Ordering::SeqCst);
        (200, r#"{"address": "tark1qconcurrent"}"#.to_string())
    });

    let wallet = Arc::new(BarkdWallet::new(BarkdConfig::new(base, "t")).unwrap());
    let t0 = Instant::now();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let w = Arc::clone(&wallet);
            std::thread::spawn(move || w.receive_addresses(&format!("inv_{i}")))
        })
        .collect();
    for h in handles {
        let addr = h.join().unwrap().unwrap();
        assert_eq!(addr.ark_address, "tark1qconcurrent");
    }
    let elapsed = t0.elapsed();
    assert!(
        max_in_flight.load(Ordering::SeqCst) >= 4,
        "expected concurrent bridge execution, peak={}",
        max_in_flight.load(Ordering::SeqCst)
    );
    assert!(
        elapsed < Duration::from_millis(900),
        "8 x 150ms calls should run concurrently (<900ms), took {elapsed:?}"
    );
}

#[tokio::test]
async fn lightning_invoice_does_not_retry_unavailable_errors() {
    let (base, recorded) = mock::spawn(|_| (500, r#"{"message": "gateway down"}"#.to_string()));
    let wallet = BarkdWallet::new(BarkdConfig::new(base, "t")).unwrap();
    let err = wallet
        .lightning_invoice(21_000, "order 1", 1_200)
        .unwrap_err();
    assert!(matches!(err, WalletError::Unavailable(_)), "got: {err:?}");
    assert_eq!(
        recorded.lock().unwrap().len(),
        1,
        "generic HTTP 500 errors must never be retried"
    );
}

#[tokio::test]
async fn lightning_invoice_retries_http_500_expiry_rejection_once_without_expiry() {
    let (base, recorded) = mock::spawn(|req| {
        if req.body.contains("expiry_secs") {
            (
                500,
                r#"{"message": "ASP rejected invoice: expiry lifetime too long"}"#.to_string(),
            )
        } else {
            (200, r#"{"invoice": "lnbc1fallback500"}"#.to_string())
        }
    });
    let wallet = BarkdWallet::new(BarkdConfig::new(base, "t")).unwrap();
    let ln = wallet.lightning_invoice(21_000, "order 1", 86_400).unwrap();
    assert_eq!(ln.bolt11, "lnbc1fallback500");
    let calls = recorded.lock().unwrap();
    assert_eq!(
        calls.len(),
        2,
        "one HTTP 500 expiry refusal, one fallback retry"
    );
    assert!(calls[0].body.contains("expiry_secs"));
    assert!(!calls[1].body.contains("expiry_secs"));
}

#[tokio::test]
async fn lightning_invoice_does_not_retry_http_401_auth_errors() {
    let (base, recorded) = mock::spawn(|_| (401, r#"{"message": "unauthorized"}"#.to_string()));
    let wallet = BarkdWallet::new(BarkdConfig::new(base, "t")).unwrap();
    let err = wallet
        .lightning_invoice(21_000, "order 1", 1_200)
        .unwrap_err();
    assert!(matches!(err, WalletError::Rejected(_)), "got: {err:?}");
    assert_eq!(
        recorded.lock().unwrap().len(),
        1,
        "HTTP 401 auth errors must never be retried"
    );
}

#[test]
fn timed_out_health_and_lightning_cancel_hung_rpcs_without_blocking_other_calls() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let closed_hung = Arc::new(AtomicUsize::new(0));
    let closed_hung_srv = Arc::clone(&closed_hung);

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let closed = Arc::clone(&closed_hung_srv);
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if req.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let head = String::from_utf8_lossy(&req);
                if head.starts_with("POST /api/v1/wallet/addresses/next") {
                    let body = r#"{"address":"tark1qfast"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    return;
                }
                // Blackhole /wallet/connected and /lightning/receives/invoice:
                // never reply, and observe when the client drops the socket.
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => {
                            closed.fetch_add(1, Ordering::SeqCst);
                            break;
                        }
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::BrokenPipe
                                    | std::io::ErrorKind::UnexpectedEof
                            ) =>
                        {
                            closed.fetch_add(1, Ordering::SeqCst);
                            break;
                        }
                        Err(_) => break,
                    }
                }
            });
        }
    });

    let wallet =
        Arc::new(BarkdWallet::new(BarkdConfig::new(format!("http://{addr}/api/v1"), "t")).unwrap());

    // Start a hung health check (200ms timeout) and simultaneously run a fast address call.
    let w_health = Arc::clone(&wallet);
    let t0 = Instant::now();
    let health_thread =
        std::thread::spawn(move || w_health.health_with_timeout(Duration::from_millis(200)));

    // Give the health call a moment to open its socket, then make a healthy call.
    std::thread::sleep(Duration::from_millis(30));
    let t_addr = Instant::now();
    let addr_res = wallet.receive_addresses("inv_fast").unwrap();
    assert_eq!(addr_res.ark_address, "tark1qfast");
    assert!(
        t_addr.elapsed() < Duration::from_millis(150),
        "fast call must not wait behind hung health check: {:?}",
        t_addr.elapsed()
    );

    let health = health_thread.join().unwrap();
    assert!(!health.reachable);
    assert!(
        t0.elapsed() < Duration::from_millis(750),
        "hung health check must return near its 200ms timeout: {:?}",
        t0.elapsed()
    );

    // Hung lightning_invoice_with_timeout must fail once at 200ms without retrying.
    let t_ln = Instant::now();
    let ln_err = wallet
        .lightning_invoice_with_timeout(5_000, "order 1", 900, Duration::from_millis(200))
        .unwrap_err();
    assert!(
        matches!(ln_err, WalletError::Unavailable(_)),
        "got: {ln_err:?}"
    );
    assert!(
        t_ln.elapsed() < Duration::from_millis(750),
        "hung LN invoice must return near its 200ms timeout: {:?}",
        t_ln.elapsed()
    );

    // Both timed-out futures must have closed their sockets (zero zombie RPCs).
    for _ in 0..20 {
        if closed_hung.load(Ordering::SeqCst) >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        closed_hung.load(Ordering::SeqCst) >= 2,
        "expected timed-out RPCs to close sockets, closed={}",
        closed_hung.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn ark_info_raw_parses_exit_delta_and_network_in_one_call() {
    let (base, recorded) = mock::spawn(|_| {
        (
            200,
            r#"{"network":"Bitcoin","vtxo_exit_delta":144}"#.to_string(),
        )
    });
    let raw = client(&base).ark_info_raw().await.unwrap();
    assert_eq!(parse_ark_network(&raw).as_deref(), Some("bitcoin"));
    assert_eq!(parse_exit_delta_blocks(&raw), Some(144));
    assert_eq!(recorded.lock().unwrap().len(), 1);
}

#[test]
fn plain_ark_address_receive_is_credited_using_its_output_vtxo_as_the_dedupe_key() {
    // Spec shape of a plain Ark-address receive: no HTLC metadata and no
    // entry-level vtxo_id/txid. Before the output_vtxos fallback this
    // was silently NOT credited (fail closed on a missing dedupe key).
    let entry: HistoryEntry = serde_json::from_str(
        r#"{"id": 9, "status": "successful",
            "subsystem": {"name": "bark.arkoor", "kind": "receive"},
            "intended_balance_sat": 2500, "effective_balance_sat": 2500, "offchain_fee_sat": 0,
            "sent_to": [],
            "received_on": [{"destination": {"type": "ark", "value": "tark1qcustomer"}, "amount_sat": 2500}],
            "input_vtxos": [], "output_vtxos": ["aa11:0"], "exited_vtxos": [],
            "time": {"created_at": "2026-11-05T10:00:00Z", "updated_at": "2026-11-05T10:00:01Z", "completed_at": "2026-11-05T10:00:01Z"}}"#,
    )
    .unwrap();
    let payments = entry.into_wallet_payments().expect("must be credited");
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].address, "tark1qcustomer");
    assert_eq!(payments[0].amount_sats, 2500);
    assert!(matches!(payments[0].rail, Rail::Ark));
    assert_eq!(payments[0].vtxo_id.as_deref(), Some("aa11:0:0"));
}

#[test]
fn dedupe_keys_are_invariant_to_htlc_output_and_destination_reordering() {
    // Multi-HTLC Lightning receive (MPP): reversed htlc_vtxos must produce the
    // exact same dedupe key.
    let ln_a: HistoryEntry = serde_json::from_str(
        r#"{"id": 10, "status": "successful",
            "subsystem": {"name": "lightning", "kind": "receive"},
            "received_on": [{"destination": {"type": "invoice", "value": "lnbc1mpp"}, "amount_sat": 5000}],
            "metadata": {"htlc_vtxos": ["zz99:1", "aa11:0"]},
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let ln_b: HistoryEntry = serde_json::from_str(
        r#"{"id": 10, "status": "successful",
            "subsystem": {"name": "lightning", "kind": "receive"},
            "received_on": [{"destination": {"type": "invoice", "value": "lnbc1mpp"}, "amount_sat": 5000}],
            "metadata": {"htlc_vtxos": ["aa11:0", "zz99:1"]},
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let pa = ln_a.into_wallet_payments().unwrap();
    let pb = ln_b.into_wallet_payments().unwrap();
    assert_eq!(pa[0].vtxo_id.as_deref(), Some("aa11:0:0"));
    assert_eq!(pa[0].vtxo_id, pb[0].vtxo_id);

    // Multi-output Ark receive with multiple destinations: reordering either
    // output_vtxos or received_on must produce identical (address, amount, key)
    // entries.
    let ark_a: HistoryEntry = serde_json::from_str(
        r#"{"id": 11, "status": "successful",
            "subsystem": {"name": "bark.arkoor", "kind": "receive"},
            "received_on": [
                {"destination": {"type": "ark", "value": "tark1qsecond"}, "amount_sat": 3000},
                {"destination": {"type": "ark", "value": "tark1qfirst"}, "amount_sat": 1500}
            ],
            "output_vtxos": ["ff88:1", "bb22:0"],
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let ark_b: HistoryEntry = serde_json::from_str(
        r#"{"id": 11, "status": "successful",
            "subsystem": {"name": "bark.arkoor", "kind": "receive"},
            "received_on": [
                {"destination": {"type": "ark", "value": "tark1qfirst"}, "amount_sat": 1500},
                {"destination": {"type": "ark", "value": "tark1qsecond"}, "amount_sat": 3000}
            ],
            "output_vtxos": ["bb22:0", "ff88:1"],
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let qa = ark_a.into_wallet_payments().unwrap();
    let qb = ark_b.into_wallet_payments().unwrap();
    assert_eq!(qa.len(), 2);
    assert_eq!(qa[0].address, "tark1qfirst");
    assert_eq!(qa[0].vtxo_id.as_deref(), Some("bb22:0:0"));
    assert_eq!(qa[1].address, "tark1qsecond");
    assert_eq!(qa[1].vtxo_id.as_deref(), Some("bb22:0:1"));
    assert_eq!(
        qa.iter()
            .map(|p| (&p.address, p.amount_sats, &p.vtxo_id))
            .collect::<Vec<_>>(),
        qb.iter()
            .map(|p| (&p.address, p.amount_sats, &p.vtxo_id))
            .collect::<Vec<_>>()
    );
}

/// Golden persisted-key contract for `HistoryEntry::into_wallet_payments`.
///
/// Existing upgraded servers already store these exact `vtxo_id` / `txid`
/// strings in SQLite (`payments` and `unmatched_payments`). Never change an
/// existing key format here without preserving every previously emitted key in
/// `legacy_vtxo_ids` and verifying cross-release replay in `tests/upgrade/run_upgrade.py`.
#[test]
fn golden_dedupe_key_contract_preserves_backwards_compatibility() {
    // 1. Single-VTXO Ark receive: byte-identical `{vtxo}:0`, no legacy variants needed.
    let single_ark: HistoryEntry = serde_json::from_str(
        r#"{"id": 101, "status": "successful",
            "subsystem": {"name": "bark.arkoor", "kind": "receive"},
            "received_on": [{"destination": {"type": "ark", "value": "tark1qsingle"}, "amount_sat": 1000}],
            "output_vtxos": ["aa11:0"],
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let p = single_ark.into_wallet_payments().unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].address, "tark1qsingle");
    assert_eq!(p[0].rail, Rail::Ark);
    assert_eq!(p[0].vtxo_id.as_deref(), Some("aa11:0:0"));
    assert_eq!(p[0].txid, None);
    assert!(p[0].legacy_vtxo_ids.is_empty());

    // 2. Unsorted multi-VTXO Ark receive: canonical min key + pre-#750 first-element legacy key.
    let multi_vtxo_ark: HistoryEntry = serde_json::from_str(
        r#"{"id": 102, "status": "successful",
            "subsystem": {"name": "bark.arkoor", "kind": "receive"},
            "received_on": [{"destination": {"type": "ark", "value": "tark1qmultivtxo"}, "amount_sat": 4000}],
            "output_vtxos": ["zz99:1", "aa11:0"],
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let p = multi_vtxo_ark.into_wallet_payments().unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].vtxo_id.as_deref(), Some("aa11:0:0"));
    assert_eq!(p[0].legacy_vtxo_ids, vec!["zz99:1:0"]);

    // 3. Unsorted multi-destination + multi-VTXO Ark receive: canonical sorted index
    //    plus every pre-#750 base/index combination for address-scoped matching.
    let multi_dest_ark: HistoryEntry = serde_json::from_str(
        r#"{"id": 103, "status": "successful",
            "subsystem": {"name": "bark.arkoor", "kind": "receive"},
            "received_on": [
                {"destination": {"type": "ark", "value": "tark1qsecond"}, "amount_sat": 3000},
                {"destination": {"type": "ark", "value": "tark1qfirst"}, "amount_sat": 1500}
            ],
            "output_vtxos": ["ff88:1", "bb22:0"],
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let p = multi_dest_ark.into_wallet_payments().unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].address, "tark1qfirst");
    assert_eq!(p[0].vtxo_id.as_deref(), Some("bb22:0:0"));
    assert_eq!(
        p[0].legacy_vtxo_ids,
        vec!["bb22:0:1", "ff88:1:0", "ff88:1:1"]
    );
    assert_eq!(p[1].address, "tark1qsecond");
    assert_eq!(p[1].vtxo_id.as_deref(), Some("bb22:0:1"));
    assert_eq!(
        p[1].legacy_vtxo_ids,
        vec!["bb22:0:0", "ff88:1:0", "ff88:1:1"]
    );

    // 4. Single-HTLC Lightning receive: byte-identical `{htlc}:0`, no legacy variants.
    let single_ln: HistoryEntry = serde_json::from_str(
        r#"{"id": 104, "status": "successful",
            "subsystem": {"name": "bark.lightning_receive", "kind": "receive"},
            "received_on": [{"destination": {"type": "invoice", "value": "lnbc1single"}, "amount_sat": 2000}],
            "metadata": {"htlc_vtxos": ["cc33:0"]},
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let p = single_ln.into_wallet_payments().unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].rail, Rail::Lightning);
    assert_eq!(p[0].vtxo_id.as_deref(), Some("cc33:0:0"));
    assert!(p[0].legacy_vtxo_ids.is_empty());

    // 5. Unsorted multi-HTLC Lightning receive (MPP): canonical min + legacy first-element key.
    let multi_ln: HistoryEntry = serde_json::from_str(
        r#"{"id": 105, "status": "successful",
            "subsystem": {"name": "bark.lightning_receive", "kind": "receive"},
            "received_on": [{"destination": {"type": "invoice", "value": "lnbc1mpp"}, "amount_sat": 5000}],
            "metadata": {"htlc_vtxos": ["zz88:1", "aa22:0"]},
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let p = multi_ln.into_wallet_payments().unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].rail, Rail::Lightning);
    assert_eq!(p[0].vtxo_id.as_deref(), Some("aa22:0:0"));
    assert_eq!(p[0].legacy_vtxo_ids, vec!["zz88:1:0"]);

    // 6. Legacy entry-level on-chain txid fallback shape.
    let legacy_onchain: HistoryEntry = serde_json::from_str(
        r#"{"id": 106, "status": "successful",
            "direction": "receive",
            "address": "tb1qlegacyonchain",
            "amount_sats": 9000,
            "txid": "tx_legacy_abc",
            "detected_at": 1762000000}"#,
    )
    .unwrap();
    let p = legacy_onchain.into_wallet_payments().unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].rail, Rail::Onchain);
    assert_eq!(p[0].vtxo_id, None);
    assert_eq!(p[0].txid.as_deref(), Some("tx_legacy_abc"));
    assert!(p[0].legacy_vtxo_ids.is_empty());
}

#[tokio::test]
async fn http_408_maps_to_wallet_unavailable() {
    let (base, _) = mock::spawn(|_| (408, "request timeout".to_string()));
    let err = client(&base).balances().await.unwrap_err();
    assert!(
        matches!(&err, WalletError::Unavailable(m) if m.contains("HTTP 408")),
        "expected Unavailable with HTTP 408, got {err:?}"
    );
}

#[test]
fn loopback_url_detection_checks_host_strictly() {
    for ok in [
        "http://localhost:3000",
        "http://127.0.0.1:3000",
        "http://127.0.0.2:3000",
        "http://[::1]:3000",
        "https://127.0.0.1:3000",
        "https://localhost",
    ] {
        assert!(is_loopback_url(ok), "{ok} should be loopback");
    }
    for bad in [
        "http://example.com:3000",
        "http://127.0.0.1.evil.tld",
        "http://10.0.0.1:3000",
        "not a url",
    ] {
        assert!(!is_loopback_url(bad), "{bad} must not be loopback");
    }
}

#[tokio::test]
async fn ark_and_onchain_addresses_return_exact_barkd_values() {
    let (base, _) = mock::spawn(|req| match req.route() {
        "/api/v1/wallet/addresses/next" => {
            (200, r#"{"address":"tark1qexactarkaddr000"}"#.to_string())
        }
        "/api/v1/onchain/addresses/next" => {
            (200, r#"{"address":"tb1qexactonchainaddr0"}"#.to_string())
        }
        _ => (404, "{}".to_string()),
    });
    let c = client(&base);
    assert_eq!(c.ark_address().await.unwrap(), "tark1qexactarkaddr000");
    assert_eq!(c.onchain_address().await.unwrap(), "tb1qexactonchainaddr0");
}

#[tokio::test]
async fn vtxos_excludes_spent_coins_and_vtxo_queue_skips_tip_when_timestamp_present() {
    let (base, recorded) = mock::spawn(|req| {
        match req.route() {
        "/api/v1/wallet/vtxos" => (
            200,
            r#"[
                {"id":"live:0","amount_sat":5000,"expires_at":1900000000,"expiry_height":900100,"state":{"type":"spendable"}},
                {"id":"old:0","amount_sat":4000,"expires_at":1900000000,"state":{"type":"spent"}},
                {"id":"pend:0","amount_sat":3000,"expires_at":1900000000,"state":{"type":"locked"}}
            ]"#
            .to_string(),
        ),
        "/api/v1/bitcoin/tip" => (200, r#"{"tip_height":900000}"#.to_string()),
        _ => (404, "{}".to_string()),
    }
    });
    let c = client(&base);
    let set = c.vtxos().await.unwrap();
    assert_eq!(set.spendable.len(), 1);
    assert_eq!(set.spendable[0].id, "live:0");
    assert_eq!(set.pending.len(), 1);
    assert_eq!(set.pending[0].id, "pend:0");

    recorded.lock().unwrap().clear();
    let queue = c.vtxo_queue().await.unwrap();
    assert_eq!(queue.len(), 2);
    assert!(queue.iter().all(|v| v.id != "old:0"));
    assert!(
        recorded
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.route() != "/api/v1/bitcoin/tip"),
        "vtxo_queue must not query /bitcoin/tip when every VTXO already has expires_at"
    );
}

#[test]
fn shared_client_pool_retains_multiple_clients_below_eviction_cap() {
    let cfg1 = crate::config::Config {
        barkd_url: "http://127.0.0.1:41001/api/v1".to_string(),
        barkd_token: Some("pool-test-token-1".to_string()),
        ..Default::default()
    };
    let cfg2 = crate::config::Config {
        barkd_url: "http://127.0.0.1:41002/api/v1".to_string(),
        barkd_token: Some("pool-test-token-2".to_string()),
        ..Default::default()
    };
    let c1 = BarkdClient::shared_from_app_config(&cfg1).unwrap();
    let _c2 = BarkdClient::shared_from_app_config(&cfg2).unwrap();
    let c1_again = BarkdClient::shared_from_app_config(&cfg1).unwrap();
    assert!(Arc::ptr_eq(&c1, &c1_again));
}

mod ark_terms_tests {
    use super::super::*;

    /// The relevant part of the real answer captured from Second's signet
    /// Ark server during the 8 Nov 2026 droplet test.
    const SIGNET: &str = r#"{"network":"signet","round_interval":"5m","vtxo_exit_delta":12,
        "vtxo_lifetime":144,"vtxo_expiry_delta":144,
        "fees":{"refresh":{"base_fee_sat":0,"ppm_expiry_table":[
            {"expiry_blocks_threshold":0,"ppm":0},
            {"expiry_blocks_threshold":288,"ppm":2000},
            {"expiry_blocks_threshold":1008,"ppm":4000},
            {"expiry_blocks_threshold":2016,"ppm":5000}]}}}"#;

    #[test]
    fn real_signet_answer_gives_a_one_day_lifetime_and_a_288_block_free_window() {
        let v: Json = serde_json::from_str(SIGNET).unwrap();
        assert_eq!(
            parse_ark_terms(&v),
            ArkTerms {
                vtxo_lifetime_blocks: Some(144),
                free_refresh_below_blocks: Some(288),
                round_interval_secs: Some(300),
                ..ArkTerms::default()
            }
        );
    }

    /// The full real answer from Second's MAINNET Ark server
    /// (`ark.second.tech`), read by the pinned barkd 0.8.0 for a throwaway
    /// empty wallet in the `mainnet-compat-check` workflow (run 43126312755,
    /// 12 Nov 2026 UTC). Note `network` is `"bitcoin"`, not `"mainnet"`.
    const MAINNET: &str = r#"{"network":"bitcoin","server_pubkey":"0375b2e4f6abe5b00736359de211c35d9e72b615e5fd424d8ad1e68a8b300b97b5","mailbox_pubkey":"037bb26bfe7a819c2285f4cfdba63e1d806cb37d04915f17447c76140c34cf73a9","round_interval":"1h","nb_round_nonces":10,"vtxo_exit_delta":144,"vtxo_lifetime":4032,"htlc_send_expiry_delta":1008,"htlc_expiry_delta":12,"max_vtxo_amount":10000000,"required_board_confirmations":2,"max_user_invoice_cltv_delta":250,"min_board_amount_sat":50000,"offboard_feerate_sat_per_kvb":124,"ln_receive_anti_dos_required":false,"fees":{"board":{"min_fee_sat":0,"base_fee_sat":0,"ppm":0},"offboard":{"base_fee_sat":0,"fixed_additional_vb":389,"ppm_expiry_table":[{"expiry_blocks_threshold":0,"ppm":2000},{"expiry_blocks_threshold":1008,"ppm":4000},{"expiry_blocks_threshold":2016,"ppm":5000}]},"refresh":{"base_fee_sat":0,"ppm_expiry_table":[{"expiry_blocks_threshold":0,"ppm":0},{"expiry_blocks_threshold":288,"ppm":2000},{"expiry_blocks_threshold":1008,"ppm":4000},{"expiry_blocks_threshold":2016,"ppm":5000}]},"lightning_receive":{"base_fee_sat":0,"ppm":0},"lightning_send":{"min_fee_sat":20,"base_fee_sat":0,"ppm_expiry_table":[{"expiry_blocks_threshold":0,"ppm":2000},{"expiry_blocks_threshold":1008,"ppm":4000},{"expiry_blocks_threshold":2016,"ppm":5000}]}},"max_vtxo_exit_depth":100,"tos_link":"https://second.tech/terms","max_offboard_inputs":100,"vtxo_expiry_delta":4032}"#;

    #[test]
    fn real_mainnet_answer_gives_28_day_coins_a_288_block_free_window_and_says_bitcoin() {
        let v: Json = serde_json::from_str(MAINNET).unwrap();
        assert_eq!(
            parse_ark_terms(&v),
            ArkTerms {
                vtxo_lifetime_blocks: Some(4032),
                free_refresh_below_blocks: Some(288),
                round_interval_secs: Some(3600),
                ..ArkTerms::default()
            }
        );
        let net = v["network"].as_str().unwrap();
        assert!(is_mainnet_network(net));
        let signet: Json = serde_json::from_str(SIGNET).unwrap();
        assert!(!is_mainnet_network(signet["network"].as_str().unwrap()));
        assert!(!is_mainnet_network("regtest"));
    }

    #[test]
    fn bark_0_9_1_round_limits_and_rounds_disabled_are_parsed() {
        let v: Json = serde_json::from_str(
            r#"{"vtxo_lifetime":4032,"max_round_participation_inputs":250,"max_round_amount":5000000}"#,
        )
        .unwrap();
        let t = parse_ark_terms(&v);
        assert_eq!(t.max_round_participation_inputs, Some(250));
        assert_eq!(t.max_round_amount, Some(5_000_000));
        assert!(!t.rounds_disabled());

        let disabled: Json =
            serde_json::from_str(r#"{"max_round_amount":0,"max_round_participation_inputs":0}"#)
                .unwrap();
        let td = parse_ark_terms(&disabled);
        assert_eq!(td.max_round_participation_inputs, None);
        assert_eq!(td.max_round_amount, Some(0));
        assert!(td.rounds_disabled());

        let garbage: Json = serde_json::from_str(
            r#"{"max_round_amount":-10,"max_round_participation_inputs":"x"}"#,
        )
        .unwrap();
        let tg = parse_ark_terms(&garbage);
        assert_eq!(tg.max_round_participation_inputs, None);
        assert_eq!(tg.max_round_amount, None);
        assert!(!tg.rounds_disabled());
    }

    #[test]
    fn the_next_round_time_is_read_and_odd_answers_are_ignored() {
        let v: Json = serde_json::from_str(r#"{"start_time":"2026-11-21T22:00:00Z"}"#).unwrap();
        assert_eq!(parse_next_round(&v), Some(1_795_298_400));
        let off: Json =
            serde_json::from_str(r#"{"start_time":"2026-11-21T23:00:00+01:00"}"#).unwrap();
        assert_eq!(parse_next_round(&off), Some(1_795_298_400));
        for bad in [r#"{}"#, r#"{"start_time":5}"#, r#"{"start_time":"soon"}"#] {
            let b: Json = serde_json::from_str(bad).unwrap();
            assert_eq!(parse_next_round(&b), None);
        }
    }

    #[test]
    fn round_intervals_are_read_in_the_servers_format() {
        assert_eq!(parse_duration_secs("5m"), Some(300));
        assert_eq!(parse_duration_secs("1h"), Some(3_600));
        assert_eq!(parse_duration_secs("1h30m"), Some(5_400));
        assert_eq!(parse_duration_secs("30s"), Some(30));
        assert_eq!(parse_duration_secs("2d"), Some(172_800));
        assert_eq!(parse_duration_secs("90"), Some(90));
        for bad in ["", "h", "5x", "-5m", "0", "0m", "m5", "5m3"] {
            assert_eq!(parse_duration_secs(bad), None, "{bad}");
        }
    }

    #[test]
    fn round_participations_distinguish_locking_from_scheduled_delegated() {
        let v: Json = serde_json::from_str(
            r#"[
              {"id": 7, "status": {"status": "pending"}, "state": "pending",
               "participation": {"inputs": ["a:0", "b:1"], "outputs": []},
               "scheduled_height": null, "unlock_hash": null, "funding_txid": null},
              {"id": 6, "status": {"status": "failed", "error": "x"}, "state": "failed",
               "participation": {"inputs": ["c:0"], "outputs": []},
               "scheduled_height": null, "unlock_hash": null, "funding_txid": null},
              {"id": 5, "state": "awaiting-confirmations",
               "participation": {"inputs": ["d:0"], "outputs": []}},
              {"id": 4, "state": "delegated-pending", "scheduled_height": 900123,
               "participation": {"inputs": ["e:0"], "outputs": []}},
              {"id": 3, "state": "delegated-pending", "scheduled_height": null,
               "participation": {"inputs": ["f:0"], "outputs": []}}
            ]"#,
        )
        .unwrap();
        let r = parse_round_participations(&v).expect("valid rounds array parses");
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].inputs, vec!["a:0", "b:1"]);
        assert!(r[0].is_locking());
        assert!(!r[0].is_scheduled_delegated());
        assert!(r[0].is_covering_expiry());

        assert!(r[1].is_failed_or_canceled());
        assert!(!r[1].is_locking());
        assert!(!r[1].is_covering_expiry());

        assert!(r[2].is_locking());

        // Future scheduled delegated refresh (barkd 0.9.1+): NOT locking, IS covering expiry.
        assert_eq!(r[3].scheduled_height, Some(900_123));
        assert!(r[3].is_scheduled_delegated());
        assert!(!r[3].is_locking());
        assert!(r[3].is_covering_expiry());

        // Next-round delegated refresh (scheduled_height == None): treated as locking.
        assert_eq!(r[4].scheduled_height, None);
        assert!(!r[4].is_scheduled_delegated());
        assert!(r[4].is_locking());
        assert!(r[4].is_covering_expiry());

        // Fail closed on non-array JSON, missing state, missing participation, or malformed inputs.
        assert!(parse_round_participations(&serde_json::json!({"x": 1})).is_err());
        assert!(parse_round_participations(&serde_json::Value::Null).is_err());
        assert!(parse_round_participations(&serde_json::json!([{"no": "state"}])).is_err());
        assert!(parse_round_participations(&serde_json::json!([{"state": "pending"}])).is_err());
        assert!(parse_round_participations(&serde_json::json!([
            {"state": "pending", "participation": null}
        ]))
        .is_err());
        assert!(parse_round_participations(&serde_json::json!([
            {"state": "pending", "participation": {}}
        ]))
        .is_err());
        assert!(parse_round_participations(&serde_json::json!([
            {"state": "pending", "participation": {"inputs": "not-an-array"}}
        ]))
        .is_err());
        assert!(parse_round_participations(&serde_json::json!([
            {"state": "pending", "participation": {"inputs": [123]}}
        ]))
        .is_err());
    }

    #[test]
    fn same_address_multi_destination_entry_excludes_sibling_primary_keys_from_legacy_aliases() {
        // Two destinations to the same Ark address in one movement with unsorted VTXOs.
        let entry: HistoryEntry = serde_json::from_str(
            r#"{"id": 99, "status": "successful",
                "subsystem": {"name": "bark.arkoor", "kind": "receive"},
                "received_on": [
                    {"destination": {"type": "ark", "value": "tark1qsame"}, "amount_sat": 600},
                    {"destination": {"type": "ark", "value": "tark1qsame"}, "amount_sat": 400}
                ],
                "output_vtxos": ["zzz_vtxo:1", "aaa_vtxo:0"],
                "time": {"created_at": "2026-04-01T12:00:00Z"}}"#,
        )
        .unwrap();
        let payments = entry.into_wallet_payments().unwrap();
        assert_eq!(payments.len(), 2);
        let k0 = payments[0].vtxo_id.as_deref().expect("primary key 0");
        let k1 = payments[1].vtxo_id.as_deref().expect("primary key 1");
        assert_eq!(k0, "aaa_vtxo:0:0");
        assert_eq!(k1, "aaa_vtxo:0:1");
        assert!(
            !payments[0].legacy_vtxo_ids.iter().any(|k| k == k1),
            "first destination legacy aliases must not contain sibling primary key {k1}"
        );
        assert!(
            !payments[1].legacy_vtxo_ids.iter().any(|k| k == k0),
            "second destination legacy aliases must not contain sibling primary key {k0}"
        );
        // Non-canonical VTXO IDs remain in legacy_vtxo_ids for pre-#750 upgrade dedupe.
        assert_eq!(
            payments[0].legacy_vtxo_ids,
            vec!["zzz_vtxo:1:0", "zzz_vtxo:1:1"]
        );
        assert_eq!(
            payments[1].legacy_vtxo_ids,
            vec!["zzz_vtxo:1:0", "zzz_vtxo:1:1"]
        );
    }

    #[test]
    fn free_window_edge_cases() {
        // Unsorted input is fine.
        assert_eq!(
            free_refresh_boundary(&[(1008, 4000), (0, 0), (288, 2000)]),
            Some(288)
        );
        // The cheapest tier already costs money: no free window.
        assert_eq!(free_refresh_boundary(&[(0, 500), (288, 2000)]), None);
        // Everything is free: nothing to wait for.
        assert_eq!(free_refresh_boundary(&[(0, 0), (288, 0)]), None);
        // Empty or missing table.
        assert_eq!(free_refresh_boundary(&[]), None);
    }

    #[test]
    fn a_flat_fee_or_missing_fields_never_invent_a_free_window() {
        let flat: Json = serde_json::from_str(
            r#"{"vtxo_lifetime":4320,"fees":{"refresh":{"base_fee_sat":5,"ppm_expiry_table":[
                {"expiry_blocks_threshold":0,"ppm":0},{"expiry_blocks_threshold":288,"ppm":2000}]}}}"#,
        )
        .unwrap();
        let t = parse_ark_terms(&flat);
        assert_eq!(t.vtxo_lifetime_blocks, Some(4320));
        assert_eq!(t.free_refresh_below_blocks, None);

        let empty: Json = serde_json::from_str("{}").unwrap();
        assert_eq!(parse_ark_terms(&empty), ArkTerms::default());
        // Garbage values are ignored, not trusted.
        let bad: Json = serde_json::from_str(r#"{"vtxo_lifetime":-5,"fees":"nope"}"#).unwrap();
        assert_eq!(parse_ark_terms(&bad).vtxo_lifetime_blocks, None);
    }
}
