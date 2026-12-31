use easy_bitcoin_payments::config::Config;
use easy_bitcoin_payments::db::Db;
use easy_bitcoin_payments::rates::RateService;
use easy_bitcoin_payments::routes::router;
use easy_bitcoin_payments::routes::AppState;
use easy_bitcoin_payments::store;
use easy_bitcoin_payments::wallet::StubWallet;
use easy_bitcoin_payments::webhook::WebhookEmitter;
use std::sync::Arc;
use tokio::net::TcpListener;

/// Sign in as the shop owner (admin page) and return (cookie, csrf). Owner-only
/// actions (webhook settings, key rotation, marking payments handled) need this;
/// the shop's API key is deliberately not enough.
pub async fn owner_session(base: &str, state: &AppState) -> (String, String) {
    state
        .db
        .call(|c| easy_bitcoin_payments::admin_auth::set_password(c, "a good long password", 1_000))
        .await
        .unwrap();
    let login = reqwest::Client::new()
        .post(format!("{base}/admin/login"))
        .header("host", "localhost")
        .json(&serde_json::json!({"password": "a good long password"}))
        .send()
        .await
        .unwrap();
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = login.json::<serde_json::Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    (cookie, csrf)
}

/// Serve the router with setup marked complete; returns (base url, state,
/// store id, api key).
pub async fn serve() -> (String, AppState, String, String) {
    serve_with(Config::default()).await
}

pub async fn serve_with(config: Config) -> (String, AppState, String, String) {
    serve_with_rates(config, RateService::new()).await
}

/// Like `serve_with`, with a Bitcoin price already in place (as a refresh would leave it).
pub async fn serve_with_rates(
    config: Config,
    rates: RateService,
) -> (String, AppState, String, String) {
    let config = Arc::new(config);
    let db = Db::open(":memory:").unwrap();
    let (shop, api_key, _) = db
        .call(|conn| store::create(conn, "Flow Shop", None))
        .await
        .unwrap();
    db.call(|conn| {
        easy_bitcoin_payments::settings::set(conn, "setup_wallet_created", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_backup_confirmed", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_token_verified", "true")?;
        easy_bitcoin_payments::settings::set(conn, "setup_complete", "true")
    })
    .await
    .unwrap();
    let state = AppState {
        db,
        config,
        rates: Arc::new(rates),
        wallet: Arc::new(StubWallet::new()),
        webhooks: Arc::new(WebhookEmitter::new(5)),
        pow: easy_bitcoin_payments::pow::PowTracker::new(),
        logo_cache: easy_bitcoin_payments::routes::brand::LogoCache::new(),
        pay_link_image_cache: easy_bitcoin_payments::routes::pay_links::PayLinkImageCache::new(),
    };
    let app = router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base, state, shop.id, api_key)
}

pub async fn create(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    order: &str,
    sats: i64,
) -> (u16, serde_json::Value) {
    let resp = client
        .post(format!("{base}/api/v1/invoices"))
        .header("host", "localhost")
        .bearer_auth(key)
        .json(&serde_json::json!({ "order_id": order, "sats": sats }))
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap())
}

/// The server prepares one backup at a time (process-wide), so tests that
/// download one must not overlap.
pub static BACKUP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
