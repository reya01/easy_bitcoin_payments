use super::*;
use crate::invoice::NewInvoice;
use crate::models::Rail;
use crate::wallet::{AspStatus, ReceiveAddresses, WalletError, WalletHealth};

struct FakeWallet {
    payments: Vec<WalletPayment>,
    vtxos: Vec<WalletVtxo>,
}

impl WalletAdapter for FakeWallet {
    fn receive_addresses(&self, invoice_id: &str) -> Result<ReceiveAddresses, WalletError> {
        Ok(ReceiveAddresses {
            ark_address: format!("ark1q{invoice_id}"),
        })
    }

    fn balance_sats(&self) -> Result<i64, WalletError> {
        Ok(0)
    }

    fn poll_payments(&self, _since: i64) -> Result<Vec<WalletPayment>, WalletError> {
        Ok(self.payments.clone())
    }

    fn health(&self) -> WalletHealth {
        WalletHealth {
            reachable: true,
            balance_sats: Some(0),
            asp: AspStatus::Ok,
            detail: "fake".into(),
        }
    }

    fn vtxos(&self) -> Result<Vec<WalletVtxo>, WalletError> {
        Ok(self.vtxos.clone())
    }
}

async fn setup(_payments: Vec<WalletPayment>) -> (Db, String) {
    let db = Db::open(":memory:").unwrap();
    let (store, _, _) = db
        .call(|conn| store::create(conn, "Shop", None))
        .await
        .unwrap();

    let store_id = store.id.clone();
    db.call(move |conn| {
        invoice::insert(
            conn,
            &NewInvoice {
                id: "inv_1".to_string(),
                store_id,
                order_id: Some("wc-1".to_string()),
                amount_sats: 1000,
                fiat_currency: None,
                fiat_amount: None,
                rate: None,
                rate_source: None,
                rate_locked_at: None,
                ark_address: "ark1qinv_1".to_string(),
                expires_at: now_unix() + 1200,
                confs_required: 1,
                metadata_json: "{}".to_string(),
            },
        )
    })
    .await
    .unwrap();

    (db, store.id)
}

#[tokio::test]
async fn tick_applies_matching_payment() {
    let payment = WalletPayment {
        address: "ark1qinv_1".to_string(),
        rail: Rail::Ark,
        amount_sats: 1000,
        vtxo_id: Some("vtxo_1".to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    };
    let (db, store_id) = setup(vec![payment]).await;

    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![WalletPayment {
                address: "ark1qinv_1".to_string(),
                rail: Rail::Ark,
                amount_sats: 1000,
                vtxo_id: Some("vtxo_1".to_string()),
                legacy_vtxo_ids: Vec::new(),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: None,
            }],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );

    let applied = watcher.tick().await.unwrap();
    assert_eq!(applied, 1);

    let invoice = db
        .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoice.status, InvoiceStatus::Paid);
    assert_eq!(invoice.paid_sats, 1000);
}

#[tokio::test]
async fn a_payment_to_a_replaced_lightning_invoice_still_finds_its_order() {
    // A fresh Lightning invoice replaced the first one, but the customer
    // paid the first: the Ark server can accept it a while after its
    // written end. It must count toward the same order, not go missing.
    let (db, store_id) = setup(vec![]).await;
    db.call(|c| {
        invoice::set_lightning_invoice(c, "inv_1", "lntbs10030n1pold", None)?;
        invoice::set_lightning_invoice(c, "inv_1", "lntbs10030n1pnew", None)
    })
    .await
    .unwrap();
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![WalletPayment {
                address: "lntbs10030n1pold".to_string(),
                rail: Rail::Ark,
                amount_sats: 1000,
                vtxo_id: Some("ln_old:0".to_string()),
                legacy_vtxo_ids: Vec::new(),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: None,
            }],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    assert_eq!(watcher.tick().await.unwrap(), 1, "credited to its order");
    let invoice = db
        .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoice.status, InvoiceStatus::Paid);
}

#[tokio::test]
async fn a_lightning_payment_of_our_own_invoice_pays_the_order_in_full() {
    // The Ark server keeps its receive fee: 1003 asked (1000 + fee),
    // 998 arrived after rounding. The order is still paid, not underpaid.
    let (db, store_id) = setup(vec![]).await;
    db.call(|c| invoice::set_lightning_invoice(c, "inv_1", "lntbs10030n1pfake", None))
        .await
        .unwrap();
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![WalletPayment {
                address: "lntbs10030n1pfake".to_string(),
                rail: Rail::Ark,
                amount_sats: 998,
                vtxo_id: Some("ln_1:0".to_string()),
                legacy_vtxo_ids: Vec::new(),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: None,
            }],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    assert_eq!(watcher.tick().await.unwrap(), 1);
    let invoice = db
        .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoice.status, InvoiceStatus::Paid);
    assert_eq!(invoice.paid_sats, 1000);
}

#[tokio::test]
async fn an_address_counts_as_in_use_only_while_its_request_can_still_be_paid() {
    let (db, store_id) = setup(vec![]).await;
    let in_use = |db: Db, a: &'static str| async move {
        db.call(move |c| invoice::ark_address_in_use(c, a))
            .await
            .unwrap()
    };
    assert!(in_use(db.clone(), "ark1qinv_1").await);
    assert!(!in_use(db.clone(), "ark1qsomething_else").await);
    db.call(move |c| invoice::cancel(c, &store_id, "inv_1"))
        .await
        .unwrap();
    assert!(
        !in_use(db.clone(), "ark1qinv_1").await,
        "cancelled: free again"
    );
}

fn test_invoice() -> crate::models::Invoice {
    crate::models::Invoice {
        id: "inv_t".into(),
        store_id: "store_t".into(),
        order_id: None,
        status: InvoiceStatus::Pending,
        amount_sats: 0,
        fiat_currency: None,
        fiat_amount: None,
        rate: None,
        rate_source: None,
        rate_locked_at: None,
        ark_address: String::new(),
        expires_at: 0,
        paid_at: None,
        paid_sats: 0,
        confs_required: 1,
        metadata_json: "{}".into(),
        created_at: 0,
    }
}

#[test]
fn a_lightning_amount_far_from_the_order_is_counted_as_what_arrived() {
    let ln = |sats: i64| WalletPayment {
        address: "lntbs1fake".to_string(),
        rail: Rail::Ark,
        amount_sats: sats,
        vtxo_id: None,
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: 0,
        confirmed_at: None,
    };
    let invoice = |meta: &str| crate::models::Invoice {
        amount_sats: 100_000,
        metadata_json: meta.to_string(),
        ..test_invoice()
    };
    let plain = invoice("{}");
    // Within 1% (no fee quoted): the order is paid exactly.
    assert_eq!(credited_amount(&ln(99_500), &plain), 100_000);
    assert_eq!(credited_amount(&ln(100_400), &plain), 100_000);
    // Far off: never rounded up to "paid".
    assert_eq!(credited_amount(&ln(1), &plain), 1);
    assert_eq!(credited_amount(&ln(50_000), &plain), 50_000);
    assert_eq!(credited_amount(&ln(150_000), &plain), 150_000);
    // A quoted fee widens the margin by that fee.
    let with_fee = invoice(r#"{"lightning_fee_estimate_sat": 2000}"#);
    assert_eq!(credited_amount(&ln(102_000), &with_fee), 100_000);
    assert_eq!(credited_amount(&ln(97_500), &with_fee), 100_000);
    assert_eq!(credited_amount(&ln(96_000), &with_fee), 96_000);
    // Zero/negative or below half of a tiny invoice must never snap up to full credit (M5).
    assert_eq!(credited_amount_for_sats(0, true, 10, 50), 0);
    assert_eq!(credited_amount_for_sats(-5, true, 10, 50), -5);
    assert_eq!(credited_amount_for_sats(1, true, 10, 50), 1);
    assert_eq!(credited_amount_for_sats(4, true, 10, 50), 4);
    assert_eq!(credited_amount_for_sats(5, true, 10, 50), 10);
    // Not Lightning: always what arrived.
    let mut ark = ln(99_999);
    ark.address = "tark1qqq".to_string();
    assert_eq!(credited_amount(&ark, &plain), 99_999);
}

fn onchain_payment() -> WalletPayment {
    WalletPayment {
        address: "bc1qinv_1".to_string(),
        rail: Rail::Onchain,
        amount_sats: 1000,
        vtxo_id: None,
        legacy_vtxo_ids: Vec::new(),
        txid: Some("tx_onchain_1".to_string()),
        detected_at: now_unix(),
        confirmed_at: Some(now_unix()),
    }
}

#[tokio::test]
async fn money_that_arrives_on_chain_is_parked_never_credited() {
    // EBP takes no on-chain payments. An old invoice may still hold the
    // on-chain address it was given earlier; money sent there must be shown
    // to the merchant, not credited.
    let (db, store_id) = setup(vec![]).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET onchain_address = 'bc1qinv_1' WHERE id = 'inv_1'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![onchain_payment()],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );

    assert_eq!(watcher.tick().await.unwrap(), 0, "must not credit");

    let invoice = db
        .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoice.status, InvoiceStatus::Pending);

    let parked: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'onchain_rail_disabled'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(parked, 1);
}

#[tokio::test]
async fn on_chain_money_to_an_address_no_invoice_owns_is_written_down_not_credited() {
    // For example money sent to an address of this server outside any
    // invoice: nothing is credited, and it is written down once as money
    // from elsewhere so the owner can see where it came from.
    let (db, store_id) = setup(vec![]).await;
    let mut stray = onchain_payment();
    stray.address = "bc1qsomeoneelse".to_string();
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![stray],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    assert_eq!(watcher.tick().await.unwrap(), 0);
    let invoice = db
        .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoice.status, InvoiceStatus::Pending);
    let parked: (i64, String) = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*), MAX(reason) FROM unmatched_payments WHERE invoice_id IS NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(parked, (1, "unknown_address".to_string()));
}

#[tokio::test]
async fn repeated_ticks_do_not_report_a_credited_payment_as_unmatched() {
    // The wallet keeps returning the same history entry on every poll.
    let (db, _) = setup(vec![]).await;
    let payment = WalletPayment {
        address: "ark1qinv_1".to_string(),
        rail: Rail::Ark,
        amount_sats: 1000,
        vtxo_id: Some("vtxo_1".to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    };
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![payment],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    assert_eq!(watcher.tick().await.unwrap(), 1);
    assert_eq!(watcher.tick().await.unwrap(), 0);
    assert_eq!(watcher.tick().await.unwrap(), 0);

    let unmatched: i64 = db
        .call(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM unmatched_payments", [], |r| r.get(0))?)
        })
        .await
        .unwrap();
    assert_eq!(unmatched, 0, "credited payments are never 'late'");
}

#[tokio::test]
async fn payment_completed_after_the_deadline_is_parked_even_if_still_pending() {
    // R6: the invoice has not been flipped to expired yet (same tick),
    // but the wallet says the payment completed long after expires_at.
    let (db, _) = setup(vec![]).await;
    let payment = WalletPayment {
        address: "ark1qinv_1".to_string(),
        rail: Rail::Ark,
        amount_sats: 1000,
        vtxo_id: Some("vtxo_late".to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix() + 30 * 86_400,
        confirmed_at: None,
    };
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![payment],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    assert_eq!(watcher.tick().await.unwrap(), 0, "must not be credited");
    let reason: String = db
        .call(|conn| Ok(conn.query_row("SELECT reason FROM unmatched_payments", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(reason, "paid_after_expiry");
}

async fn queued_notices(db: &Db) -> String {
    db.call(|c| Ok(crate::settings::get(c, "alert_notices")?.unwrap_or_default()))
        .await
        .unwrap()
}

async fn trouble_showing(db: &Db) -> bool {
    db.call(|c| Ok(save_trouble_showing(c, now_unix())))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_payment_that_cannot_be_saved_shows_trouble_alerts_once_and_clears_when_saved() {
    let (db, store_id) = setup(vec![]).await;
    let watcher = late_watcher(&db, vec![ark_payment("vtxo_a", 1000)]);
    // Make the invoice update change nothing, as a lost race would.
    db.call(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER no_update BEFORE UPDATE ON invoices BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();

    // First failure: trouble shows on Home, but no phone alert yet.
    assert!(watcher.tick().await.is_err());
    assert!(trouble_showing(&db).await);
    assert_eq!(queued_notices(&db).await, "");

    // Still failing after five minutes: exactly one phone alert.
    db.call(|c| crate::settings::set(c, SAVE_TROUBLE_KEY, &(now_unix() - 400).to_string()))
        .await
        .unwrap();
    assert!(watcher.tick().await.is_err());
    assert!(watcher.tick().await.is_err());
    assert_eq!(queued_notices(&db).await, "payment_not_saved");
    db.call(|c| crate::settings::set(c, "alert_notices", ""))
        .await
        .unwrap();
    assert!(watcher.tick().await.is_err());
    assert_eq!(queued_notices(&db).await, "", "no repeat alert");

    // The cause goes away: the payment is saved and the trouble clears.
    db.call(|conn| {
        conn.execute_batch("DROP TRIGGER no_update;")?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(watcher.tick().await.unwrap(), 1);
    assert!(!trouble_showing(&db).await);
    let invoice = db
        .call(move |conn| invoice::get(conn, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoice.status, InvoiceStatus::Paid);
}

fn extra_invoice(store_id: &str, id: &str, expires_in: i64) -> NewInvoice {
    NewInvoice {
        id: id.to_string(),
        store_id: store_id.to_string(),
        order_id: Some(format!("wc-{id}")),
        amount_sats: 1000,
        fiat_currency: None,
        fiat_amount: None,
        rate: None,
        rate_source: None,
        rate_locked_at: None,
        ark_address: format!("ark1q{id}"),
        expires_at: now_unix() + expires_in,
        confs_required: 1,
        metadata_json: "{}".to_string(),
    }
}

async fn status_of(db: &Db, store_id: &str, id: &str) -> InvoiceStatus {
    let (store_id, id) = (store_id.to_string(), id.to_string());
    db.call(move |conn| invoice::get(conn, &store_id, &id))
        .await
        .unwrap()
        .unwrap()
        .status
}

#[tokio::test]
async fn one_payment_that_cannot_be_saved_does_not_hold_up_the_others() {
    let (db, store_id) = setup(vec![]).await;
    let sid = store_id.clone();
    db.call(move |conn| {
        invoice::insert(conn, &extra_invoice(&sid, "inv_2", 1200))?;
        invoice::insert(conn, &extra_invoice(&sid, "inv_3", -10))
    })
    .await
    .unwrap();
    let mut second = ark_payment("vtxo_b", 1000);
    second.address = "ark1qinv_2".to_string();
    let watcher = late_watcher(&db, vec![ark_payment("vtxo_a", 1000), second]);
    // Only inv_1's update fails (as a lost race would).
    db.call(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER no_update_1 BEFORE UPDATE ON invoices WHEN NEW.id = 'inv_1' BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();

    assert!(
        watcher.tick().await.is_err(),
        "the unsaved payment is still reported"
    );
    assert_eq!(
        status_of(&db, &store_id, "inv_2").await,
        InvoiceStatus::Paid
    );
    assert_eq!(
        status_of(&db, &store_id, "inv_1").await,
        InvoiceStatus::Pending
    );
    // Expiry still ran in the same check.
    assert_eq!(
        status_of(&db, &store_id, "inv_3").await,
        InvoiceStatus::Expired
    );
    assert!(trouble_showing(&db).await);
    // The cursor did not move past the unsaved payment.
    let cursor = db
        .call(|c| crate::db::get_setting(c, HISTORY_CURSOR_KEY))
        .await
        .unwrap();
    assert!(
        cursor.is_none(),
        "cursor stays put while a payment is unsaved"
    );

    // The cause goes away: the unsaved one is saved, the saved one is not doubled.
    db.call(|conn| {
        conn.execute_batch("DROP TRIGGER no_update_1;")?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(watcher.tick().await.unwrap(), 1);
    assert_eq!(
        status_of(&db, &store_id, "inv_1").await,
        InvoiceStatus::Paid
    );
    let paid: i64 = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT paid_sats FROM invoices WHERE id = 'inv_2'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(paid, 1000, "not credited twice");
    assert!(!trouble_showing(&db).await);
}

#[tokio::test]
async fn the_unsaved_payment_line_stays_for_as_long_as_the_trouble_does() {
    let (db, _) = setup(vec![]).await;
    // The trouble began two days ago and is still happening now.
    db.call(|c| {
        crate::settings::set(c, SAVE_TROUBLE_KEY, &(now_unix() - 172_800).to_string())?;
        note_save_trouble(c, now_unix())
    })
    .await
    .unwrap();
    assert!(trouble_showing(&db).await);
    // If it stopped being refreshed (the watcher itself is gone) it expires.
    db.call(|c| {
        crate::settings::set(
            c,
            SAVE_TROUBLE_SEEN_KEY,
            &(now_unix() - 172_800).to_string(),
        )
    })
    .await
    .unwrap();
    assert!(!trouble_showing(&db).await);
}

#[tokio::test]
async fn a_short_hiccup_clears_without_any_phone_alert() {
    let (db, _) = setup(vec![]).await;
    let watcher = late_watcher(&db, vec![ark_payment("vtxo_a", 1000)]);
    db.call(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER no_update BEFORE UPDATE ON invoices BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(watcher.tick().await.is_err());
    db.call(|conn| {
        conn.execute_batch("DROP TRIGGER no_update;")?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(watcher.tick().await.unwrap(), 1);
    assert!(!trouble_showing(&db).await);
    assert_eq!(queued_notices(&db).await, "");
}

#[tokio::test]
async fn a_payment_that_can_never_be_counted_is_parked_under_alerts_not_skipped() {
    let (db, _) = setup(vec![]).await;
    // A zero-sat entry on an open invoice's address is refused for good.
    let watcher = late_watcher(&db, vec![ark_payment("vtxo_zero", 0)]);
    assert_eq!(watcher.tick().await.unwrap(), 0);
    let reason: String = db
        .call(|conn| Ok(conn.query_row("SELECT reason FROM unmatched_payments", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(reason, "could_not_be_recorded");
    assert!(!trouble_showing(&db).await, "a verdict is not trouble");
}

/// Expire `inv_1` as if its 20-minute countdown ended `ago` seconds back.
async fn expire_inv_1(db: &Db, ago: i64) {
    db.call(move |c| {
        c.execute(
            "UPDATE invoices SET status = 'expired', expires_at = ?1 WHERE id = 'inv_1'",
            [now_unix() - ago],
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

fn late_watcher(db: &Db, payments: Vec<WalletPayment>) -> PollingWatcher {
    PollingWatcher::new(
        Arc::new(FakeWallet {
            payments,
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    )
}

fn ark_payment(vtxo: &str, sats: i64) -> WalletPayment {
    WalletPayment {
        address: "ark1qinv_1".to_string(),
        rail: Rail::Ark,
        amount_sats: sats,
        vtxo_id: Some(vtxo.to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    }
}

async fn count(db: &Db, sql: &'static str) -> i64 {
    db.call(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .await
        .unwrap()
}

/// Fuzz: random streams of wallet history, as the watcher really sees it, across
/// several invoices at once. Payments to each invoice (part, exact, over), money to
/// addresses nobody issued, the same coin reported again (with the same or a
/// different amount or address), entries in a new order on every read, and server
/// restarts between reads. Whatever happens:
/// - a coin is counted at most once, anywhere;
/// - it is counted only to the invoice whose address it was sent to, and only with an
///   amount the wallet reported for it;
/// - no coin is lost: each one is either counted or written down for the owner;
/// - each invoice's received total is exactly the sum of what was counted to it, and
///   its status follows that total.
#[tokio::test]
async fn fuzz_payment_streams_are_counted_once_and_only_to_their_own_invoice() {
    // Each case runs a whole little shop, so the long run is capped.
    for case in 0..crate::fuzz::cases(60).min(5_000) {
        let mut rng = crate::fuzz::Rng::for_case(0x9E37_79B9_7F4A_7C15, case);
        let db = Db::open(":memory:").unwrap();
        let (store, _, _) = db
            .call(|conn| store::create(conn, "Shop", None))
            .await
            .unwrap();
        let n_inv = 2 + rng.below(4) as usize;
        let mut amounts = Vec::new();
        for i in 0..n_inv {
            let amount = 1_000 + rng.below(49_000) as i64;
            amounts.push(amount);
            let store_id = store.id.clone();
            db.call(move |conn| {
                invoice::insert(
                    conn,
                    &NewInvoice {
                        id: format!("inv_{i}"),
                        store_id,
                        order_id: Some(format!("wc-{i}")),
                        amount_sats: amount,
                        fiat_currency: None,
                        fiat_amount: None,
                        rate: None,
                        rate_source: None,
                        rate_locked_at: None,
                        ark_address: format!("ark1qinv_{i}"),
                        expires_at: now_unix() + 1200,
                        confs_required: 1,
                        metadata_json: "{}".to_string(),
                    },
                )
            })
            .await
            .unwrap();
        }
        let mut history: Vec<WalletPayment> = Vec::new();
        let mut watcher = late_watcher(&db, vec![]);
        let steps = 3 + rng.below(25);
        for step in 0..steps {
            let pick = rng.below(10);
            let entry = if pick < 5 || history.is_empty() {
                // A payment to one of the invoices: part, exact or over.
                let i = rng.below(n_inv as u64) as usize;
                let sats = match rng.below(3) {
                    0 => 1 + rng.below(amounts[i] as u64) as i64,
                    1 => amounts[i],
                    _ => amounts[i] + 1 + rng.below(5_000) as i64,
                };
                WalletPayment {
                    address: format!("ark1qinv_{i}"),
                    rail: Rail::Ark,
                    amount_sats: sats,
                    vtxo_id: Some(format!("v{case}_{step}")),
                    legacy_vtxo_ids: Vec::new(),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: None,
                }
            } else if pick < 7 {
                // Money to an address no invoice has.
                WalletPayment {
                    address: format!("ark1qstranger{}", rng.below(3)),
                    rail: Rail::Ark,
                    amount_sats: 1 + rng.below(10_000) as i64,
                    vtxo_id: Some(format!("v{case}_{step}")),
                    legacy_vtxo_ids: Vec::new(),
                    txid: None,
                    detected_at: now_unix(),
                    confirmed_at: None,
                }
            } else {
                // The same coin reported again, maybe with a changed amount or address.
                let mut again = history[rng.below(history.len() as u64) as usize].clone();
                if rng.below(2) == 0 {
                    again.amount_sats = 1 + rng.below(60_000) as i64;
                }
                if rng.below(3) == 0 {
                    again.address = format!("ark1qinv_{}", rng.below(n_inv as u64));
                }
                again
            };
            history.push(entry);
            // Every read may list the history in another order.
            for k in (1..history.len()).rev() {
                history.swap(k, rng.below(k as u64 + 1) as usize);
            }
            if rng.below(4) == 0 {
                // A restart: a new watcher on the same database.
                watcher = late_watcher(&db, history.clone());
            } else {
                watcher = PollingWatcher {
                    wallet: Arc::new(FakeWallet {
                        payments: history.clone(),
                        vtxos: vec![],
                    }),
                    ..watcher
                };
            }
            let _ = watcher.tick().await;
        }

        let rows: Vec<(String, String, i64)> = db
            .call(|c| {
                let mut st = c.prepare(
                    "SELECT p.vtxo_id, i.ark_address, p.amount_sats
                     FROM payments p JOIN invoices i ON i.id = p.invoice_id",
                )?;
                let v = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(v)
            })
            .await
            .unwrap();
        let parked: Vec<String> = db
            .call(|c| {
                let mut st =
                    c.prepare("SELECT vtxo_id FROM unmatched_payments WHERE vtxo_id IS NOT NULL")?;
                let v = st
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(v)
            })
            .await
            .unwrap();
        let ctx = format!("case {case} (EBP_FUZZ_CASES to repeat), history {history:?}");
        let mut counted = std::collections::HashSet::new();
        for (vtxo, addr, sats) in &rows {
            assert!(
                counted.insert(vtxo.clone()),
                "coin {vtxo} counted twice: {ctx}"
            );
            assert!(
                history.iter().any(|h| h.vtxo_id.as_deref() == Some(vtxo.as_str())
                    && &h.address == addr
                    && h.amount_sats == *sats),
                "coin {vtxo} counted to {addr} with {sats} sats, which the wallet never reported: {ctx}"
            );
            assert!(
                !addr.contains("stranger"),
                "a stranger's coin was counted: {ctx}"
            );
            assert!(
                !parked.contains(vtxo),
                "coin {vtxo} was both counted and written down as not counted: {ctx}"
            );
        }
        for h in &history {
            let v = h.vtxo_id.clone().unwrap();
            assert!(
                counted.contains(&v) || parked.contains(&v),
                "coin {v} was neither counted nor written down: {ctx}"
            );
        }
        for (i, amount) in amounts.iter().enumerate() {
            let id = format!("inv_{i}");
            let (paid, status): (i64, String) = db
                .call(move |c| {
                    Ok(c.query_row(
                        "SELECT paid_sats, status FROM invoices WHERE id = ?1",
                        [&id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?)
                })
                .await
                .unwrap();
            let addr = format!("ark1qinv_{i}");
            let sum: i64 = rows.iter().filter(|r| r.1 == addr).map(|r| r.2).sum();
            assert_eq!(
                paid, sum,
                "invoice {i}: received total vs counted coins: {ctx}"
            );
            let want = if sum == 0 {
                "pending"
            } else {
                invoice::status_after_payment(sum, *amount).as_str()
            };
            assert_eq!(
                status, want,
                "invoice {i} status for {sum} of {amount}: {ctx}"
            );
        }
    }
}

#[tokio::test]
async fn an_event_missed_earlier_is_queued_once_by_the_next_check() {
    let (db, store_id) = setup(vec![]).await;
    db.call(move |c| {
        store::set_webhook(c, &store_id, Some("https://shop.example.com/hook"), true).map(|_| ())
    })
    .await
    .unwrap();
    // Expired by a page view (no event queued), as `expire_if_due` does.
    expire_inv_1(&db, 600).await;
    let watcher = late_watcher(&db, vec![]);
    watcher.tick().await.unwrap();
    watcher.tick().await.unwrap();
    let sql = "SELECT COUNT(*) FROM webhook_deliveries WHERE event = 'invoice.expired'";
    assert_eq!(count(&db, sql).await, 1, "queued once, never twice");
}

async fn status_and_paid(db: &Db) -> (String, i64) {
    db.call(|c| {
        Ok(c.query_row(
            "SELECT status, paid_sats FROM invoices WHERE id = 'inv_1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_part_payment_reaching_an_invoice_that_just_expired_is_written_down() {
    // Found by review (26 November 2026): a part payment seen inside the
    // 2-minute grace, or even before the deadline, on an invoice that had
    // already been flipped to expired, was refused by record_payment and
    // then dropped without a trace, every tick, forever.
    let (db, _) = setup(vec![]).await;
    expire_inv_1(&db, 30).await;
    let mut before_deadline = ark_payment("v_part_a", 300);
    before_deadline.detected_at = now_unix() - 60;
    let in_grace = ark_payment("v_part_b", 400);
    let watcher = late_watcher(&db, vec![before_deadline, in_grace]);
    assert_eq!(
        watcher.tick().await.unwrap(),
        0,
        "a part payment never revives an expired invoice"
    );
    let parked = "SELECT COUNT(*) FROM unmatched_payments WHERE invoice_id = 'inv_1' AND reason = 'paid_after_expiry'";
    assert_eq!(
        count(&db, parked).await,
        2,
        "both are written down with their invoice"
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM payments").await,
        0,
        "and not counted"
    );
    // Remembered: written once, and the next check skips them.
    watcher.tick().await.unwrap();
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        2
    );
    assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 0));
}

/// `inv_1` (1,000 sats) got a first part payment of 400 sats 20 minutes ago.
async fn part_paid_20_minutes_ago(db: &Db) {
    db.call(|c| {
        let first = invoice::ObservedPayment {
            invoice_id: "inv_1".into(),
            rail: "ark".into(),
            amount_sats: 400,
            received_sats: Some(400),
            vtxo_id: Some("v_first".into()),
            txid: None,
            detected_at: now_unix() - 1_200,
            confirmed_at: None,
        };
        invoice::record_payment(c, &first)?.expect("counted");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_top_up_written_down_as_too_late_is_never_also_counted_after_expiry() {
    // Found by review (26 November 2026): after the invoice expired and the
    // hourly full pass (or a restart) looked at the parked top-up again, it
    // counted as a "full late payment" too: the same money in two places.
    let (db, _) = setup(vec![]).await;
    part_paid_20_minutes_ago(&db).await;
    let mut top_up = ark_payment("v_rest", 600);
    top_up.detected_at = now_unix() - 120; // 18 minutes after the first: window closed
    let watcher = late_watcher(&db, vec![top_up]);
    assert_eq!(watcher.tick().await.unwrap(), 0);
    let parked = "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'topup_window_closed'";
    assert_eq!(count(&db, parked).await, 1);
    // The invoice expires; then everything is looked at again.
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET status = 'expired', expires_at = ?1 WHERE id = 'inv_1'",
            [now_unix() - 30],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    watcher.handled.lock().unwrap().last_full_pass = 1;
    assert_eq!(
        watcher.tick().await.unwrap(),
        0,
        "not counted on the second look"
    );
    assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 400));
    assert_eq!(count(&db, "SELECT COUNT(*) FROM payments").await, 1);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        1
    );
}

#[tokio::test]
async fn a_late_top_up_first_seen_after_expiry_still_respects_the_window() {
    let (db, _) = setup(vec![]).await;
    part_paid_20_minutes_ago(&db).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET status = 'expired', expires_at = ?1 WHERE id = 'inv_1'",
            [now_unix() - 30],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let mut top_up = ark_payment("v_rest", 600);
    top_up.detected_at = now_unix() - 120;
    let watcher = late_watcher(&db, vec![top_up]);
    assert_eq!(
        watcher.tick().await.unwrap(),
        0,
        "the top-up window applies after expiry too"
    );
    let parked = "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'topup_window_closed'";
    assert_eq!(count(&db, parked).await, 1);
    assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 400));
}

#[tokio::test]
async fn a_full_payment_just_after_the_deadline_still_completes_the_order() {
    // The fixes above must not stop the rule that a full payment inside
    // the late window completes an expired invoice.
    let (db, _) = setup(vec![]).await;
    expire_inv_1(&db, 30).await;
    let watcher = late_watcher(&db, vec![ark_payment("v_full", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 1);
    assert_eq!(status_and_paid(&db).await, ("paid".to_string(), 1000));
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        0
    );
}

// Found by mutation testing (26 November 2026): the exact lengths of the
// late window, the top-up window and the clock-skew grace.
#[tokio::test]
async fn a_full_payment_two_hours_late_still_completes_the_order() {
    let (db, _) = setup(vec![]).await;
    expire_inv_1(&db, 2 * 3_600).await;
    let watcher = late_watcher(&db, vec![ark_payment("v_2h", 1000)]);
    assert_eq!(
        watcher.tick().await.unwrap(),
        1,
        "the late window is 3 hours"
    );
    assert_eq!(status_and_paid(&db).await, ("paid".to_string(), 1000));
}

#[tokio::test]
async fn a_top_up_five_minutes_after_the_first_payment_is_counted() {
    let (db, _) = setup(vec![]).await;
    db.call(|c| {
        let first = invoice::ObservedPayment {
            invoice_id: "inv_1".into(),
            rail: "ark".into(),
            amount_sats: 400,
            received_sats: Some(400),
            vtxo_id: Some("v_first".into()),
            txid: None,
            detected_at: now_unix() - 300,
            confirmed_at: None,
        };
        invoice::record_payment(c, &first)?.expect("counted");
        Ok(())
    })
    .await
    .unwrap();
    let watcher = late_watcher(&db, vec![ark_payment("v_rest", 600)]);
    assert_eq!(
        watcher.tick().await.unwrap(),
        1,
        "the top-up window is 15 minutes"
    );
    assert_eq!(status_and_paid(&db).await, ("paid".to_string(), 1000));
}

#[tokio::test]
async fn a_part_payment_a_minute_after_the_deadline_counts_while_the_invoice_is_open() {
    // Inside the 2-minute clock-skew grace, before the sweep marked it expired.
    let (db, _) = setup(vec![]).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET expires_at = ?1 WHERE id = 'inv_1'",
            [now_unix() - 60],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let watcher = late_watcher(&db, vec![ark_payment("v_skew", 400)]);
    assert_eq!(watcher.tick().await.unwrap(), 1, "counted on the invoice");
    // The same check then expires it (its time has run out); the 400 sats stay counted.
    assert_eq!(status_and_paid(&db).await, ("expired".to_string(), 400));
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        0
    );
    assert_eq!(
        queued_notices(&db).await,
        "part_paid_expired",
        "expiring a part-paid invoice alerts the owner"
    );
}

#[tokio::test]
async fn the_late_invoice_notice_is_not_repeated_when_everything_is_looked_at_again() {
    let (db, _) = setup(vec![]).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    expire_inv_1(&db, crate::invoice::LATE_FULL_PAYMENT_SECS + 3_600).await;
    let watcher = late_watcher(&db, vec![ark_payment("v_late2", 1000)]);
    watcher.tick().await.unwrap();
    db.call(|c| crate::settings::set(c, "alert_notices", ""))
        .await
        .unwrap();
    watcher.handled.lock().unwrap().last_full_pass = 1; // the hourly full pass
    watcher.tick().await.unwrap();
    let notices = db
        .call(|c| crate::settings::get(c, "alert_notices"))
        .await
        .unwrap()
        .unwrap_or_default();
    assert_eq!(notices, "", "one notice per payment, ever");
}

#[tokio::test]
async fn a_late_payment_for_an_invoice_from_the_invoices_tab_notifies_once() {
    let (db, _store_id) = setup(vec![]).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    // Long past the late window: parked under Alerts, not counted.
    expire_inv_1(&db, crate::invoice::LATE_FULL_PAYMENT_SECS + 3_600).await;
    let watcher = late_watcher(&db, vec![ark_payment("v_late", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 0, "not counted");
    let notices = || {
        let db = db.clone();
        async move {
            db.call(|c| crate::settings::get(c, "alert_notices"))
                .await
                .unwrap()
                .unwrap_or_default()
        }
    };
    assert_eq!(notices().await, "invoice_paid_late");
    let sql = "SELECT COUNT(*) FROM unmatched_payments WHERE invoice_id = 'inv_1'";
    assert_eq!(count(&db, sql).await, 1, "written down with the invoice");
    db.call(|c| crate::settings::set(c, "alert_notices", ""))
        .await
        .unwrap();
    for _ in 0..3 {
        watcher.tick().await.unwrap();
    }
    assert_eq!(notices().await, "", "never queued again");
}

#[tokio::test]
async fn a_full_payment_within_the_late_window_completes_an_invoice_from_the_invoices_tab() {
    // Owner decision, 28 November 2026: up to 3 hours after the deadline a
    // payment that covers the whole amount still counts, as for shop orders.
    let (db, _store_id) = setup(vec![]).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    expire_inv_1(&db, crate::invoice::LATE_FULL_PAYMENT_SECS - 600).await;
    let watcher = late_watcher(&db, vec![ark_payment("v_inwindow", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 1, "counted");
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM invoices WHERE id = 'inv_1' AND status = 'paid'"
        )
        .await,
        1,
        "the invoice is paid"
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM unmatched_payments WHERE invoice_id = 'inv_1'"
        )
        .await,
        0,
        "nothing parked under Alerts"
    );
}

#[tokio::test]
async fn a_paid_invoice_from_the_invoices_tab_notifies_the_phone_once() {
    let (db, _store_id) = setup(vec![]).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let notices = |db: Db| async move {
        db.call(|c| crate::settings::get(c, "alert_notices"))
            .await
            .unwrap()
            .unwrap_or_default()
    };
    let watcher = late_watcher(&db, vec![ark_payment("v_inv", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 1, "credited");
    assert_eq!(
        notices(db.clone()).await,
        "",
        "paid manual invoices follow the payment-activity schedule, no separate immediate notice"
    );
    let paid_count = db.call(|c| crate::alerts::paid_since(c, 0)).await.unwrap();
    assert_eq!(
        paid_count, 1,
        "paid manual invoice is counted by the unified payment-activity alert"
    );
    for _ in 0..3 {
        watcher.tick().await.unwrap();
    }
    assert_eq!(notices(db.clone()).await, "", "never queued later either");
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM webhook_deliveries").await,
        0,
        "no shop event for an invoice made by hand"
    );
}

async fn make_manual(db: &Db) {
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET source = 'manual' WHERE id = 'inv_1'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

async fn written_down(db: &Db) -> Vec<(Option<String>, i64)> {
    db.call(|c| {
        let mut st =
            c.prepare("SELECT invoice_id, amount_sats FROM unmatched_payments ORDER BY id")?;
        let rows: Vec<(Option<String>, i64)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
    .unwrap()
}

/// Invoice drill 5.1: an invoice from the Invoices tab paid twice before its
/// deadline. The first payment pays it; the second is written down against the
/// same invoice (shown there as "Paid again" and under Alerts), never added to it.
#[tokio::test]
async fn an_invoice_paid_twice_on_time_counts_the_first_and_writes_down_the_second() {
    let (db, store_id) = setup(vec![]).await;
    make_manual(&db).await;
    let watcher = late_watcher(
        &db,
        vec![ark_payment("v_first", 1000), ark_payment("v_second", 1000)],
    );
    assert_eq!(watcher.tick().await.unwrap(), 1, "only the first counts");
    for _ in 0..2 {
        assert_eq!(watcher.tick().await.unwrap(), 0, "and never later");
    }
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Paid);
    assert_eq!(inv.paid_sats, 1000, "never credited twice");
    assert_eq!(
        written_down(&db).await,
        vec![(Some("inv_1".to_string()), 1000)],
        "the second payment is written down once, against this invoice"
    );
}

/// Invoice drill 4.2: money sent to a cancelled invoice from the Invoices tab.
/// It stays cancelled and unpaid, and the payment is written down against that
/// invoice, so it shows there ("Paid after cancelling") and under Alerts.
#[tokio::test]
async fn a_payment_to_a_cancelled_invoice_is_written_down_against_it_and_not_counted() {
    let (db, store_id) = setup(vec![]).await;
    make_manual(&db).await;
    let sid = store_id.clone();
    db.call(move |c| invoice::cancel(c, &sid, "inv_1"))
        .await
        .unwrap();
    let watcher = late_watcher(&db, vec![ark_payment("v_after_cancel", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 0, "nothing counted");
    watcher.tick().await.unwrap();
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Cancelled);
    assert_eq!(inv.paid_sats, 0);
    assert_eq!(
        written_down(&db).await,
        vec![(Some("inv_1".to_string()), 1000)]
    );
}

/// Invoice drill 7.4: turning the Invoices tab off hides it, but an invoice that
/// is already out still takes its payment.
#[tokio::test]
async fn an_invoice_still_counts_its_payment_after_the_invoices_tab_is_turned_off() {
    let (db, store_id) = setup(vec![]).await;
    make_manual(&db).await;
    db.call(|c| crate::manual_invoice::set_enabled(c, false))
        .await
        .unwrap();
    let watcher = late_watcher(&db, vec![ark_payment("v_tab_off", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 1, "counted");
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Paid);
    assert_eq!(inv.paid_sats, 1000);
    assert!(written_down(&db).await.is_empty());
}

#[tokio::test]
async fn full_payment_after_expiry_completes_the_order() {
    let (db, store_id) = setup(vec![]).await;
    expire_inv_1(&db, 600).await;
    let watcher = late_watcher(&db, vec![ark_payment("v_late", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 1, "credited");
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Paid);
    assert_eq!(inv.paid_sats, 1000);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM audit_log WHERE action = 'invoice.paid_late'"
        )
        .await,
        1
    );
    // Polling the same history again changes nothing.
    assert_eq!(watcher.tick().await.unwrap(), 0);
}

#[tokio::test]
async fn part_payment_after_expiry_is_still_parked() {
    let (db, store_id) = setup(vec![]).await;
    expire_inv_1(&db, 600).await;
    let watcher = late_watcher(&db, vec![ark_payment("v_part", 400)]);
    assert_eq!(watcher.tick().await.unwrap(), 0);
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Expired);
    assert_eq!(inv.paid_sats, 0);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        1
    );
}

#[tokio::test]
async fn full_payment_long_after_expiry_is_parked() {
    let (db, store_id) = setup(vec![]).await;
    expire_inv_1(&db, 4 * 3600).await; // past the 3-hour late window
    let watcher = late_watcher(&db, vec![ark_payment("v_vlate", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 0);
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Expired);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        1
    );
}

#[tokio::test]
async fn second_full_payment_after_a_late_completion_is_parked_as_extra() {
    let (db, store_id) = setup(vec![]).await;
    expire_inv_1(&db, 600).await;
    let watcher = late_watcher(
        &db,
        vec![ark_payment("v_one", 1000), ark_payment("v_two", 1000)],
    );
    assert_eq!(watcher.tick().await.unwrap(), 1, "only the first counts");
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Paid);
    assert_eq!(inv.paid_sats, 1000, "never credited twice");
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        1
    );
}

#[tokio::test]
async fn cancelled_invoice_is_never_revived() {
    let (db, store_id) = setup(vec![]).await;
    db.call(|c| {
        c.execute(
            "UPDATE invoices SET status = 'cancelled' WHERE id = 'inv_1'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let watcher = late_watcher(&db, vec![ark_payment("v_c", 1000)]);
    assert_eq!(watcher.tick().await.unwrap(), 0);
    let inv = db
        .call(move |c| invoice::get(c, &store_id, "inv_1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Cancelled);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        1
    );
}

#[tokio::test]
async fn tick_records_money_from_elsewhere_without_crediting() {
    let (db, _) = setup(vec![]).await;
    let db2 = db.clone();
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![WalletPayment {
                address: "ark1qsomeone_else".to_string(),
                rail: Rail::Ark,
                amount_sats: 5000,
                vtxo_id: Some("vtxo_x".to_string()),
                legacy_vtxo_ids: Vec::new(),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: None,
            }],
            vtxos: vec![],
        }),
        db,
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );

    assert_eq!(watcher.tick().await.unwrap(), 0, "credits nothing");
    watcher.tick().await.unwrap();
    let sql = "SELECT COUNT(*) FROM unmatched_payments
               WHERE invoice_id IS NULL AND reason = 'unknown_address'";
    assert_eq!(count(&db2, sql).await, 1, "written down once, under Alerts");
}

#[tokio::test]
async fn tick_is_idempotent_for_repeated_polls() {
    let payment = WalletPayment {
        address: "ark1qinv_1".to_string(),
        rail: Rail::Ark,
        amount_sats: 1000,
        vtxo_id: Some("vtxo_1".to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    };
    let (db, _) = setup(vec![]).await;

    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![payment.clone()],
            vtxos: vec![],
        }),
        db,
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );

    assert_eq!(watcher.tick().await.unwrap(), 1);
    assert_eq!(watcher.tick().await.unwrap(), 0);
}

fn quiet_watcher(db: Db, payments: Vec<WalletPayment>) -> PollingWatcher {
    PollingWatcher::new(
        Arc::new(FakeWallet {
            payments,
            vtxos: vec![],
        }),
        db,
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    )
}

fn remembered(w: &PollingWatcher) -> usize {
    w.handled.lock().unwrap().len()
}

#[tokio::test]
async fn an_entry_the_database_holds_is_remembered_and_then_skipped() {
    let (db, _) = setup(vec![]).await;
    let payment = WalletPayment {
        address: "ark1qinv_1".to_string(),
        rail: Rail::Ark,
        amount_sats: 1000,
        vtxo_id: Some("vtxo_1".to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    };
    let watcher = quiet_watcher(db.clone(), vec![payment]);
    assert_eq!(remembered(&watcher), 0);
    assert_eq!(watcher.tick().await.unwrap(), 1);
    assert_eq!(remembered(&watcher), 1, "recorded, so remembered");
    assert_eq!(watcher.tick().await.unwrap(), 0);
    assert_eq!(remembered(&watcher), 1);
}

#[tokio::test]
async fn an_entry_the_database_does_not_hold_is_never_remembered() {
    let (db, _) = setup(vec![]).await;
    // Money at an address of no payment request with no VTXO id or txid:
    // it cannot be written down safely (it would repeat), so it is not.
    let stranger = WalletPayment {
        address: "ark1qsomeone_else".to_string(),
        rail: Rail::Ark,
        amount_sats: 5000,
        vtxo_id: None,
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    };
    let watcher = quiet_watcher(db, vec![stranger]);
    for _ in 0..3 {
        assert_eq!(watcher.tick().await.unwrap(), 0);
    }
    assert_eq!(
        remembered(&watcher),
        0,
        "entries not in the database are looked at every time"
    );
}

#[tokio::test]
async fn money_from_elsewhere_is_written_down_and_then_remembered() {
    let (db, _) = setup(vec![]).await;
    let stranger = WalletPayment {
        address: "ark1qsomeone_else".to_string(),
        rail: Rail::Ark,
        amount_sats: 5000,
        vtxo_id: Some("vtxo_x".to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    };
    let watcher = quiet_watcher(db.clone(), vec![stranger]);
    for _ in 0..3 {
        assert_eq!(watcher.tick().await.unwrap(), 0, "never credited");
    }
    assert_eq!(
        remembered(&watcher),
        1,
        "held in the database, so skipped next time"
    );
    let sql = "SELECT COUNT(*) FROM unmatched_payments WHERE reason = 'unknown_address'";
    assert_eq!(count(&db, sql).await, 1);
}

#[tokio::test]
async fn the_remembered_set_is_emptied_for_a_full_pass_after_an_hour() {
    let (db, _) = setup(vec![]).await;
    let payment = WalletPayment {
        address: "ark1qinv_1".to_string(),
        rail: Rail::Ark,
        amount_sats: 1000,
        vtxo_id: Some("vtxo_1".to_string()),
        legacy_vtxo_ids: Vec::new(),
        txid: None,
        detected_at: now_unix(),
        confirmed_at: None,
    };
    let watcher = quiet_watcher(db, vec![payment]);
    watcher.tick().await.unwrap();
    assert_eq!(remembered(&watcher), 1);
    // Pretend the last full pass was long ago: the next tick forgets,
    // reads everything again (a harmless no-op) and remembers it afresh.
    watcher.handled.lock().unwrap().last_full_pass = 1;
    assert_eq!(watcher.tick().await.unwrap(), 0);
    assert_eq!(remembered(&watcher), 1);
    assert!(watcher.handled.lock().unwrap().last_full_pass > 1_000_000);
}

#[tokio::test]
async fn tick_persists_the_history_cursor() {
    let (db, _) = setup(vec![]).await;
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![WalletPayment {
                address: "ark1qinv_1".to_string(),
                rail: Rail::Ark,
                amount_sats: 1000,
                vtxo_id: Some("vtxo_1".to_string()),
                legacy_vtxo_ids: Vec::new(),
                txid: None,
                detected_at: now_unix(),
                confirmed_at: None,
            }],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    watcher.tick().await.unwrap();

    let saved = db
        .call(|conn| crate::db::get_setting(conn, HISTORY_CURSOR_KEY))
        .await
        .unwrap()
        .expect("cursor persisted");
    assert_eq!(
        saved.parse::<i64>().unwrap(),
        *watcher.cursor.lock().unwrap()
    );
}

#[tokio::test]
async fn tick_builds_and_prunes_the_vtxo_expiry_queue() {
    let (db, _) = setup(vec![]).await;
    let now = now_unix();
    let v1 = WalletVtxo {
        id: "v1".into(),
        amount_sats: 50_000,
        expires_at: now + 28 * 86_400,
        likely_lightning: false,
    };
    let v2 = WalletVtxo {
        id: "v2".into(),
        amount_sats: 2_100,
        expires_at: now + 2 * 86_400,
        likely_lightning: true,
    };

    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![],
            vtxos: vec![v1.clone(), v2.clone()],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    watcher.tick().await.unwrap();

    let rows: Vec<(String, i64, i64, String)> = db
        .call(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, renew_by, likely_lightning, status FROM vtxo_expiry ORDER BY id",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);

    // The Lightning-received VTXO (1-3 day lifetime) is flagged and its
    // renew_by is already past: urgent.
    let (id, renew_by, likely_ln, status) = rows.last().unwrap().clone();
    assert_eq!(id, "v2");
    assert_eq!(likely_ln, 1);
    assert_eq!(status, "live");
    assert!(renew_by < now);
    // The 28-day VTXO renews three weeks out.
    assert!(rows[0].1 > now);

    // A VTXO the wallet no longer reports leaves the live queue.
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![],
            vtxos: vec![v2],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );
    watcher.tick().await.unwrap();
    let v1_status: String = db
        .call(|conn| {
            Ok(
                conn.query_row("SELECT status FROM vtxo_expiry WHERE id = 'v1'", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(v1_status, "gone");
}

#[test]
fn idle_watcher_stretches_safety_net_only_when_notifications_are_healthy_and_idle() {
    let base = Duration::from_secs(10);
    // Only stretches 3x when notifications are healthy, no invoice is open, and last tick succeeded.
    assert_eq!(
        next_poll_wait(base, true, false, true),
        Duration::from_secs(30)
    );
    // Any open invoice, unhealthy notifications, or failed tick keeps the base interval.
    assert_eq!(next_poll_wait(base, true, true, true), base);
    assert_eq!(next_poll_wait(base, false, false, true), base);
    assert_eq!(next_poll_wait(base, true, false, false), base);
    assert_eq!(next_poll_wait(base, false, true, true), base);
    assert_eq!(next_poll_wait(base, false, false, false), base);
    assert_eq!(next_poll_wait(base, true, true, false), base);
    assert_eq!(next_poll_wait(base, false, true, false), base);
}

#[tokio::test]
async fn has_open_invoice_distinguishes_open_from_finished_invoices() {
    let db = Db::open(":memory:").unwrap();
    assert!(!db.call(|c| has_open_invoice(c)).await.unwrap());

    db.call(|conn| {
        let (store, _, _) = crate::store::create(conn, "Idle Shop", None)?;
        for (id, status) in [
            ("inv_paid", "paid"),
            ("inv_over", "overpaid"),
            ("inv_exp", "expired"),
            ("inv_can", "cancelled"),
        ] {
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, ark_address, onchain_address, expires_at, created_at)
                 VALUES (?1, ?2, ?3, 1000, 'tark1a', 'tb1a', 100, 100)",
                rusqlite::params![id, store.id, status],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        !db.call(|c| has_open_invoice(c)).await.unwrap(),
        "terminal invoices do not count as open"
    );

    db.call(|conn| {
        let store_id: String =
            conn.query_row("SELECT id FROM stores LIMIT 1", [], |r| r.get(0))?;
        conn.execute(
            "INSERT INTO invoices (id, store_id, status, amount_sats, ark_address, onchain_address, expires_at, created_at)
             VALUES ('inv_under', ?1, 'underpaid', 1000, 'tark1u', 'tb1u', 100, 100)",
            rusqlite::params![store_id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        db.call(|c| has_open_invoice(c)).await.unwrap(),
        "underpaid invoices keep the short poll interval"
    );

    db.call(|conn| {
        conn.execute(
            "UPDATE invoices SET status = 'pending' WHERE id = 'inv_under'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        db.call(|c| has_open_invoice(c)).await.unwrap(),
        "pending invoices keep the short poll interval"
    );
}

#[test]
fn credited_amount_for_sats_enforces_odd_half_floor_and_positive_bounds() {
    // Odd invoice amount (101 sats): min_downside = 50 + 1 = 51.
    // With a generous quoted fee margin (60 sats), 51 credits 101 while 50 must not.
    assert_eq!(credited_amount_for_sats(51, true, 101, 60), 101);
    assert_eq!(credited_amount_for_sats(50, true, 101, 60), 50);

    // Non-positive received or invoice amounts never snap to invoice_amount_sats.
    assert_eq!(credited_amount_for_sats(0, true, 10, 5), 0);
    assert_eq!(credited_amount_for_sats(-5, true, 10, 5), -5);
    assert_eq!(credited_amount_for_sats(5, true, 0, 5), 5);
    assert_eq!(credited_amount_for_sats(5, false, 10, 5), 5);
}

#[tokio::test]
async fn emit_invoice_event_uses_status_specific_timestamps_for_custom_webhooks() {
    let db = Db::open(":memory:").unwrap();
    let watcher = PollingWatcher::new(
        Arc::new(FakeWallet {
            payments: vec![],
            vtxos: vec![],
        }),
        db.clone(),
        Arc::new(WebhookEmitter::new(1)),
        Duration::from_secs(1),
        604_800,
    );

    let (store_id, paid_inv, exp_inv, under_inv) = db
        .call(|conn| {
            let (store, _, _) = crate::store::create(conn, "Hook Shop", None)?;
            let events: Vec<String> = vec![
                "invoice.paid".into(),
                "invoice.expired".into(),
                "invoice.underpaid".into(),
            ];
            // Endpoint created at t=1500: AFTER created_at (1000), BEFORE paid_at/expires_at/detected_at (2000).
            crate::webhook_endpoints::create(
                conn,
                &store.id,
                "After Create",
                "https://hooks.example.com/ebp",
                Some(&events),
                false,
                1_500,
            )?;
            for (id, status, paid_sats, paid_at, expires_at) in [
                ("inv_ts_paid", "paid", 1_000, Some(2_000i64), 3_000i64),
                ("inv_ts_exp", "expired", 0, None, 2_000i64),
                ("inv_ts_under", "underpaid", 400, None, 3_000i64),
            ] {
                conn.execute(
                    "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address, expires_at, created_at, paid_at)
                     VALUES (?1, ?2, ?3, 1000, ?4, ?5, 'tb1x', ?6, 1000, ?7)",
                    rusqlite::params![id, store.id, status, paid_sats, format!("tark1{id}"), expires_at, paid_at],
                )?;
            }
            conn.execute(
                "INSERT INTO payments (id, invoice_id, amount_sats, rail, detected_at)
                 VALUES ('pay_u1', 'inv_ts_under', 400, 'ark', 2000)",
                [],
            )?;
            Ok((
                store.id.clone(),
                crate::invoice::get(conn, &store.id, "inv_ts_paid")?.unwrap(),
                crate::invoice::get(conn, &store.id, "inv_ts_exp")?.unwrap(),
                crate::invoice::get(conn, &store.id, "inv_ts_under")?.unwrap(),
            ))
        })
        .await
        .unwrap();

    watcher
        .emit_invoice_event(&store_id, &paid_inv, InvoiceStatus::Paid, false)
        .await;
    watcher
        .emit_invoice_event(&store_id, &exp_inv, InvoiceStatus::Expired, false)
        .await;
    watcher
        .emit_invoice_event(&store_id, &under_inv, InvoiceStatus::Underpaid, false)
        .await;

    let events: Vec<String> = db
        .call(|conn| {
            let mut stmt = conn.prepare(
                "SELECT event FROM webhook_deliveries WHERE endpoint_id IS NOT NULL ORDER BY event ASC",
            )?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert_eq!(
        events,
        vec![
            "invoice.expired".to_string(),
            "invoice.paid".to_string(),
            "invoice.underpaid".to_string(),
        ],
        "each event must evaluate custom-endpoint eligibility at its own status timestamp, not created_at"
    );
}

#[test]
fn handled_cache_evicts_oldest_without_wiping_above_limit() {
    let mut cache = HandledCache::new(4);
    cache.last_full_pass = 1_000;
    for i in 0..6 {
        cache.insert(format!("k_{i}"));
    }
    assert_eq!(cache.len(), 4, "cache size stays strictly bounded at max");
    assert!(!cache.contains("k_0"), "oldest entry evicted first");
    assert!(!cache.contains("k_1"), "second-oldest entry evicted");
    for i in 2..6 {
        assert!(
            cache.contains(&format!("k_{i}")),
            "recent entry k_{i} retained"
        );
    }
    // Re-inserting an already-present key is a no-op and does not evict anything.
    cache.insert("k_3".to_string());
    assert_eq!(cache.len(), 4);
    assert!(cache.contains("k_2"));
    // Crossing the cap must never trigger full_pass_due before HANDLED_FULL_PASS_SECS.
    assert!(!full_pass_due(
        1_000 + HANDLED_FULL_PASS_SECS - 1,
        cache.last_full_pass
    ));
    assert!(full_pass_due(
        1_000 + HANDLED_FULL_PASS_SECS,
        cache.last_full_pass
    ));
}

#[tokio::test]
async fn watcher_above_handled_max_does_not_clear_entire_cache_every_tick() {
    let (db, _) = setup(vec![]).await;
    let now = now_unix();
    // Record 5 payments (3 above a tiny test cap of 2) to verify incremental FIFO
    // retention keeps recent entries cached across ticks instead of wiping everything.
    let mut payments = Vec::new();
    for i in 0..5 {
        payments.push(WalletPayment {
            address: "ark1qsomeone_else".to_string(),
            rail: Rail::Ark,
            amount_sats: 1000 + i,
            vtxo_id: Some(format!("vtxo_cap_{i}")),
            legacy_vtxo_ids: Vec::new(),
            txid: None,
            detected_at: now + i,
            confirmed_at: None,
        });
    }
    let watcher = quiet_watcher(db.clone(), payments);
    watcher.handled.lock().unwrap().max_entries = 3;

    watcher.tick().await.unwrap();
    assert_eq!(remembered(&watcher), 3, "bounded at max_entries=3");
    let pass_ts = watcher.handled.lock().unwrap().last_full_pass;
    assert!(pass_ts > 0);

    // Next tick immediately after must NOT trigger a full-pass wipe.
    watcher.tick().await.unwrap();
    assert_eq!(remembered(&watcher), 3);
    assert_eq!(watcher.handled.lock().unwrap().last_full_pass, pass_ts);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        5,
        "every payment is recorded exactly once"
    );
}

#[tokio::test]
async fn recorded_keys_batches_vtxo_and_txid_lookups_across_both_tables() {
    let (db, _) = setup(vec![]).await;
    let now = now_unix();
    db.call(move |conn| {
        conn.execute(
            "INSERT INTO payments (id, invoice_id, rail, amount_sats, vtxo_id, txid, detected_at)
             VALUES ('pay_v', 'inv_1', 'ark', 500, 'vtxo_in_payments', NULL, ?1)",
            params![now],
        )?;
        conn.execute(
            "INSERT INTO unmatched_payments
                (id, address, invoice_id, rail, amount_sats, vtxo_id, txid, reason, detected_at, created_at)
             VALUES ('unm_t', 'bc1q', NULL, 'onchain', 700, NULL, 'txid_in_unmatched', 'unknown_address', ?1, ?1)",
            params![now],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let held = db
        .call(|conn| {
            recorded_keys(
                conn,
                &[
                    HandledCandidate {
                        key: "k_vtxo".to_string(),
                        address: "ark1test".to_string(),
                        vtxo_id: Some("vtxo_in_payments".to_string()),
                        txid: None,
                        legacy_vtxo_ids: Vec::new(),
                    },
                    HandledCandidate {
                        key: "k_txid".to_string(),
                        address: "bc1q".to_string(),
                        vtxo_id: None,
                        txid: Some("txid_in_unmatched".to_string()),
                        legacy_vtxo_ids: Vec::new(),
                    },
                    HandledCandidate {
                        key: "k_missing".to_string(),
                        address: "ark1test".to_string(),
                        vtxo_id: Some("vtxo_nope".to_string()),
                        txid: Some("txid_nope".to_string()),
                        legacy_vtxo_ids: Vec::new(),
                    },
                    HandledCandidate {
                        key: "k_empty".to_string(),
                        address: "ark1test".to_string(),
                        vtxo_id: None,
                        txid: None,
                        legacy_vtxo_ids: Vec::new(),
                    },
                ],
            )
        })
        .await
        .unwrap();
    assert_eq!(held, vec!["k_vtxo".to_string(), "k_txid".to_string()]);
}

#[tokio::test]
async fn upgrade_legacy_dedupe_key_does_not_recredit_or_park() {
    let (db, _store_id) = setup(vec![]).await;
    let now = now_unix();
    let ark_addr = "tark1qlegacyupgradeinvoice000000000000000000000000000000000000";
    // Seed an underpaid invoice (5_000 / 10_000 paid) whose pre-#750 payment
    // row was recorded under the old array-first key `zz99:1:0` (not the new
    // canonical minimum `aa11:0:0`).
    db.call(move |conn| {
        conn.execute(
            "UPDATE invoices SET status = 'underpaid', amount_sats = 10000, paid_sats = 5000,
                    ark_address = ?1, expires_at = ?2 WHERE id = 'inv_1'",
            params![ark_addr, now + 3600],
        )?;
        conn.execute(
            "INSERT INTO payments (id, invoice_id, rail, amount_sats, received_sats, vtxo_id, txid, detected_at)
             VALUES ('pay_pre750', 'inv_1', 'ark', 5000, 5000, 'zz99:1:0', NULL, ?1)",
            params![now - 10],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    // Replay the exact barkd history entry through HistoryEntry so we
    // exercise both canonical key derivation and legacy_vtxo_ids generation.
    let entry: crate::wallet::barkd::HistoryEntry = serde_json::from_value(serde_json::json!({
        "id": 10,
        "status": "successful",
        "subsystem": {"name": "bark.arkoor", "kind": "receive"},
        "received_on": [{"destination": {"type": "ark", "value": ark_addr}, "amount_sat": 5000}],
        "output_vtxos": ["zz99:1", "aa11:0"],
        "time": {"created_at": "2026-11-05T10:00:00Z"}
    }))
    .unwrap();
    let payments = entry.into_wallet_payments().unwrap();
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].vtxo_id.as_deref(), Some("aa11:0:0"));
    assert_eq!(payments[0].legacy_vtxo_ids, vec!["zz99:1:0".to_string()]);

    let watcher = quiet_watcher(db.clone(), payments);
    let applied = watcher.tick().await.unwrap();
    assert_eq!(applied, 0, "legacy-recorded receive must not re-credit");
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM payments").await,
        1,
        "no duplicate payment row may be inserted"
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        0,
        "no false unmatched_payments alert row may be inserted"
    );
    let paid_sats: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT paid_sats FROM invoices WHERE id = 'inv_1'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(paid_sats, 5000, "paid_sats must remain unchanged");
    assert_eq!(
        remembered(&watcher),
        1,
        "legacy-matched entry should be cached as handled after first pass"
    );
}

#[tokio::test]
async fn gap_fill_recent_events_enqueues_only_missing_shop_and_custom_deliveries() {
    let db = Db::open(":memory:").unwrap();
    let now = now_unix();
    let store_id = db
        .call(move |conn| {
            let (store, _, _) =
                store::create(conn, "Gap Shop", Some("https://shop.example/hook"))?;
            // Two finalized shop invoices: inv_done already has its delivery, inv_missing does not.
            for (id, status, paid_sats, paid_at) in [
                ("inv_done", "paid", 1000i64, Some(now - 60)),
                ("inv_missing", "paid", 2000i64, Some(now - 30)),
            ] {
                conn.execute(
                    "INSERT INTO invoices
                        (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                         expires_at, created_at, paid_at, source)
                     VALUES (?1, ?2, ?3, ?4, ?4, ?5, '', ?6, ?7, ?8, 'shop')",
                    params![id, store.id, status, paid_sats, format!("ark1{id}"), now + 600, now - 120, paid_at],
                )?;
            }
            crate::webhook_outbox::enqueue(
                conn,
                &store.id,
                "inv_done",
                "invoice.paid",
                "inv_done:invoice.paid:1000",
                &serde_json::json!({"event": "invoice.paid"}),
            )?;
            // Fast path (no custom endpoints): queues only inv_missing.
            assert_eq!(gap_fill_recent_events(conn, 2 * 86_400, 200)?, 1);
            let shop_keys: Vec<String> = {
                let mut st = conn.prepare(
                    "SELECT idempotency_key FROM webhook_deliveries ORDER BY idempotency_key",
                )?;
                let out = st
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                out
            };
            assert_eq!(
                shop_keys,
                vec![
                    "inv_done:invoice.paid:1000".to_string(),
                    "inv_missing:invoice.paid:2000".to_string(),
                ]
            );

            // General path (with a custom endpoint subscribed to invoice.paid + pay_link.paid):
            let events: Vec<String> = vec!["invoice.paid".into(), "pay_link.paid".into()];
            let (ep, _) = crate::webhook_endpoints::create(
                conn,
                &store.id,
                "Custom",
                "https://hooks.example.com/ebp",
                Some(&events),
                false,
                now - 100,
            )?;
            conn.execute(
                "INSERT INTO invoices
                    (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                     expires_at, created_at, paid_at, source, note)
                 VALUES ('inv_pl', ?1, 'paid', 3000, 3000, 'ark1pl', '', ?2, ?3, ?4, 'pay_link', 'hi')",
                params![store.id, now + 600, now - 50, now - 10],
            )?;
            assert_eq!(gap_fill_recent_events(conn, 2 * 86_400, 200)?, 3);
            // Second pass must be a complete no-op.
            assert_eq!(gap_fill_recent_events(conn, 2 * 86_400, 200)?, 0);

            let custom_keys: Vec<String> = {
                let mut st = conn.prepare(
                    "SELECT idempotency_key FROM webhook_deliveries
                     WHERE endpoint_id = ?1 ORDER BY idempotency_key",
                )?;
                let out = st
                    .query_map(params![ep.id], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                out
            };
            assert_eq!(
                custom_keys,
                vec![
                    format!("inv_done:invoice.paid:1000:{}", ep.id),
                    format!("inv_missing:invoice.paid:2000:{}", ep.id),
                    format!("inv_pl:pay_link.paid:3000:{}", ep.id),
                ]
            );
            // Pay Page invoice must never get a shop webhook delivery.
            let pl_shop: i64 = conn.query_row(
                "SELECT COUNT(*) FROM webhook_deliveries WHERE invoice_id = 'inv_pl' AND endpoint_id IS NULL",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(pl_shop, 0);

            // Verify additive pay_link.oversold field (false by default, true when sold_count > stock_limit).
            let pl_body_raw: String = conn.query_row(
                "SELECT payload_json FROM webhook_deliveries WHERE invoice_id = 'inv_pl' AND endpoint_id = ?1",
                params![ep.id],
                |r| r.get(0),
            )?;
            let pl_body: serde_json::Value = serde_json::from_str(&pl_body_raw).unwrap();
            assert_eq!(pl_body["pay_link"]["oversold"], false);
            assert!(pl_body["pay_link"]["contact"].is_null());

            let oversold_link = crate::pay_links::create(
                conn,
                &store.id,
                crate::pay_links::CreatePayLink {
                    slug: "oversold-cap".into(),
                    title: "Oversold Cap".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("3000".into()),
                    allow_custom: false,
                    stock_limit: Some(1),
                    require_contact: true,
                    ..Default::default()
                },
                now - 100,
            )?;
            let meta_over = format!(
                r#"{{"pay_link_id":"{}","pay_link_slug":"oversold-cap","pay_link_title":"Oversold Cap","pay_link_qty":2}}"#,
                oversold_link.id
            );
            assert!(crate::pay_links::record_paid_sale(
                conn,
                &store.id,
                &meta_over,
                now - 20
            )?);
            conn.execute(
                "INSERT INTO invoices
                    (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                     expires_at, created_at, paid_at, source, metadata_json)
                 VALUES ('inv_pl_over', ?1, 'paid', 6000, 6000, 'ark1pl_over', '', ?2, ?3, ?4, 'pay_link', ?5)",
                params![store.id, now + 600, now - 40, now - 5, meta_over],
            )?;
            crate::pay_links::store_invoice_contact(
                conn,
                &store.id,
                "inv_pl_over",
                &crate::pay_links::BuyerContact {
                    email: Some("buyer@example.com".into()),
                    handle: Some("@buyer_btc".into()),
                },
                now - 40,
            )?;
            assert_eq!(gap_fill_recent_events(conn, 2 * 86_400, 200)?, 1);
            let over_body_raw: String = conn.query_row(
                "SELECT payload_json FROM webhook_deliveries WHERE invoice_id = 'inv_pl_over' AND endpoint_id = ?1",
                params![ep.id],
                |r| r.get(0),
            )?;
            assert!(
                !over_body_raw.contains("buyer@example.com")
                    && !over_body_raw.contains("@buyer_btc"),
                "webhook_deliveries.payload_json must never store plaintext buyer contact"
            );
            let mut over_body: serde_json::Value = serde_json::from_str(&over_body_raw).unwrap();
            assert_eq!(over_body["pay_link"]["oversold"], true);
            assert_eq!(over_body["pay_link"]["quantity"], 2);
            assert!(over_body["pay_link"]["contact"].is_null());

            // At delivery time, webhook_outbox dynamically hydrates encrypted contact.
            crate::webhook_outbox::hydrate_pay_link_contact(
                conn,
                &store.id,
                "inv_pl_over",
                "pay_link.paid",
                &mut over_body,
            );
            assert_eq!(over_body["pay_link"]["contact"]["email"], "buyer@example.com");
            assert_eq!(over_body["pay_link"]["contact"]["handle"], "@buyer_btc");

            // Once cleared, hydration overwrites contact back to null (preventing resend leaks).
            assert!(crate::pay_links::clear_invoice_contact(conn, &store.id, "inv_pl_over")?);
            crate::webhook_outbox::hydrate_pay_link_contact(
                conn,
                &store.id,
                "inv_pl_over",
                "pay_link.paid",
                &mut over_body,
            );
            assert!(over_body["pay_link"]["contact"].is_null());
            Ok(store.id)
        })
        .await
        .unwrap();
    assert!(!store_id.is_empty());
}

#[tokio::test]
async fn upsert_vtxo_expiry_is_idempotent_and_skips_rewriting_unchanged_rows() {
    let db = Db::open(":memory:").unwrap();
    let now = now_unix();
    let v1 = WalletVtxo {
        id: "v_batch_1".into(),
        amount_sats: 10_000,
        expires_at: now + 20 * 86_400,
        likely_lightning: false,
    };
    let v2 = WalletVtxo {
        id: "v_batch_2".into(),
        amount_sats: 2_500,
        expires_at: 0, // unknown expiry -> urgent
        likely_lightning: true,
    };

    db.call(move |conn| {
        upsert_vtxo_expiry(conn, &[v1.clone(), v2.clone()], 604_800)?;
        // Stamp an older updated_at on both rows so we can prove an unchanged
        // re-sync does not rewrite them at all.
        conn.execute("UPDATE vtxo_expiry SET updated_at = 12345", [])?;

        let changes_before: i64 = conn.query_row("SELECT total_changes()", [], |r| r.get(0))?;
        upsert_vtxo_expiry(conn, &[v1.clone(), v2.clone()], 604_800)?;
        let changes_after: i64 = conn.query_row("SELECT total_changes()", [], |r| r.get(0))?;
        assert_eq!(
            changes_after, changes_before,
            "unchanged VTXOs must trigger zero SQLite row writes"
        );
        let ts: i64 =
            conn.query_row("SELECT MAX(updated_at) FROM vtxo_expiry", [], |r| r.get(0))?;
        assert_eq!(ts, 12345);

        // Removing v2 marks only v2 gone; v1 stays untouched.
        upsert_vtxo_expiry(conn, std::slice::from_ref(&v1), 604_800)?;
        let (s1, u1): (String, i64) = conn.query_row(
            "SELECT status, updated_at FROM vtxo_expiry WHERE id = 'v_batch_1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (s2, u2): (String, i64) = conn.query_row(
            "SELECT status, updated_at FROM vtxo_expiry WHERE id = 'v_batch_2'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!((s1.as_str(), u1), ("live", 12345));
        assert_eq!(s2, "gone");
        assert!(u2 > 12345);

        // Re-appearing v2 is revived back to live.
        upsert_vtxo_expiry(conn, &[v1, v2], 604_800)?;
        let s2_revived: String = conn.query_row(
            "SELECT status FROM vtxo_expiry WHERE id = 'v_batch_2'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(s2_revived, "live");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn legacy_dedupe_matches_replaced_lightning_bolt11_in_history() {
    let (db, _) = setup(vec![]).await;
    let bolt11_old = "lnbc10u1poldreplacedbolt11";
    let bolt11_new = "lnbc10u1pnewreplacementbolt11";
    db.call(move |conn| {
        crate::invoice::set_lightning_invoice(conn, "inv_1", bolt11_old, None)?;
        // Replacing the BOLT11 rotates ln_invoices while retaining bolt11_old in ln_invoice_history.
        crate::invoice::set_lightning_invoice(conn, "inv_1", bolt11_new, None)?;
        // Simulate a pre-#750 payment recorded under the unsorted legacy HTLC key.
        crate::invoice::record_payment(
            conn,
            &crate::invoice::ObservedPayment {
                invoice_id: "inv_1".to_string(),
                rail: "lightning".to_string(),
                amount_sats: 500,
                received_sats: Some(500),
                vtxo_id: Some("htlc_zzz:1:0".to_string()),
                txid: None,
                detected_at: now_unix() - 60,
                confirmed_at: None,
            },
        )?;
        Ok(())
    })
    .await
    .unwrap();

    // Post-upgrade watcher sees canonical min key `htlc_aaa:0:0` with legacy alias `htlc_zzz:1:0`
    // paid against the replaced BOLT11 (`bolt11_old`).
    let replayed = WalletPayment {
        address: bolt11_old.to_string(),
        rail: Rail::Lightning,
        amount_sats: 500,
        vtxo_id: Some("htlc_aaa:0:0".to_string()),
        legacy_vtxo_ids: vec!["htlc_zzz:1:0".to_string()],
        txid: None,
        detected_at: now_unix() - 60,
        confirmed_at: None,
    };
    let watcher = quiet_watcher(db.clone(), vec![replayed]);
    assert_eq!(
        watcher.tick().await.unwrap(),
        0,
        "legacy key on replaced BOLT11 must be recognized as already recorded"
    );
    assert_eq!(count(&db, "SELECT COUNT(*) FROM payments").await, 1);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        0
    );
}

#[tokio::test]
async fn fresh_same_address_multi_destination_credits_both_outputs_across_restart_and_replay() {
    let (db, _) = setup(vec![]).await;
    // Parse a real barkd HistoryEntry with two received_on outputs to the same invoice address
    // (`ark1qinv_1`, total 1000 sats = 400 + 600) and unsorted multi-VTXOs.
    let entry: crate::wallet::barkd::HistoryEntry = serde_json::from_str(
        r#"{"id": 501, "status": "successful",
            "subsystem": {"name": "bark.arkoor", "kind": "receive"},
            "received_on": [
                {"destination": {"type": "ark", "value": "ark1qinv_1"}, "amount_sat": 600},
                {"destination": {"type": "ark", "value": "ark1qinv_1"}, "amount_sat": 400}
            ],
            "output_vtxos": ["zzz_out:1", "aaa_out:0"],
            "time": {"created_at": "2026-11-05T10:00:00Z"}}"#,
    )
    .unwrap();
    let mut payments = entry.into_wallet_payments().unwrap();
    assert_eq!(payments.len(), 2);
    for p in &mut payments {
        p.detected_at = now_unix();
    }

    // Simulate a crash right after crediting the first destination: only payments[0] ran first.
    let first_watcher = quiet_watcher(db.clone(), vec![payments[0].clone()]);
    assert_eq!(first_watcher.tick().await.unwrap(), 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM payments").await, 1);

    // After restart, a fresh watcher replays both destinations from barkd history.
    // Destination 0 is deduped by primary key, and destination 1 MUST be credited (not dropped).
    let restarted = quiet_watcher(db.clone(), payments.clone());
    assert_eq!(
        restarted.tick().await.unwrap(),
        1,
        "second same-address destination must still credit after restart"
    );
    let (status, paid_sats): (String, i64) = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT status, amount_paid_sats FROM invoices WHERE id = 'inv_1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(status, "paid");
    assert_eq!(paid_sats, 1000);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM payments").await, 2);

    // Subsequent full replay on a brand-new watcher is a complete no-op.
    let replay_watcher = quiet_watcher(db.clone(), payments);
    assert_eq!(replay_watcher.tick().await.unwrap(), 0);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM payments").await, 2);
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM unmatched_payments").await,
        0
    );
}
