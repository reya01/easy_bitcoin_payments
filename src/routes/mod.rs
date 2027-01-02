pub mod admin;
pub mod admin_session;
pub mod alerts;
pub mod backup;
pub mod brand;
pub mod branta;
pub mod checkout;
pub mod checkout_rails;
pub mod dashboard;
pub mod deliveries;
pub mod display_currency;
pub mod doctor;
pub mod exit;
pub mod exports;
pub mod health;
pub mod help;
pub mod invoices;
pub mod manual_invoices;
pub mod own_domain;
pub mod page_assets;
pub mod passkeys;
pub mod pay_links;
pub mod payout;
pub mod reconcile;
pub mod setup;
pub mod shopkey;
pub mod stores;
pub mod twofa;
pub mod unmatched;
pub mod update_helper;
pub mod webhook_endpoints;

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use axum::Router;
use tower_http::trace::TraceLayer;

use crate::config::Config;
use crate::db::Db;
use crate::rates::RateService;
use crate::wallet::WalletAdapter;
use crate::webhook::WebhookEmitter;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub config: Arc<Config>,
    /// The stored Bitcoin price (refreshed in the background; reading it never waits).
    pub rates: Arc<RateService>,
    pub wallet: Arc<dyn WalletAdapter>,
    pub webhooks: Arc<WebhookEmitter>,
    /// Per-server progressive PoW attempt tracking for public Pay Pages.
    pub pow: crate::pow::PowTracker,
    /// Per-server in-memory cache for `GET /brand/logo` (invalidated on logo upload/removal).
    pub logo_cache: crate::routes::brand::LogoCache,
    /// Per-server bounded cache for `GET /pay/{slug}/image` (invalidated on photo/link mutations).
    pub pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache,
}

impl AppState {
    /// Dollars per bitcoin for "(about $0.40)" labels, or `None` when no price is known.
    pub fn usd_per_btc(&self) -> Option<f64> {
        self.rates.usd_per_btc()
    }
}

/// Crate-private request extension stamped by `tag_brake_session` once the
/// session cookie has been looked up in SQLite, so downstream `signed_in_only`
/// verifies CSRF in memory without a second DB query.
#[derive(Clone)]
pub(crate) struct LookedUpSession {
    pub(crate) token: String,
    pub(crate) csrf: String,
}

fn is_unauth_braked_login_path(path: &str) -> bool {
    matches!(
        path,
        "/admin/login"
            | "/admin/login/passkey"
            | "/admin/login/passkey/begin"
            | "/admin/login/passkey/finish"
    )
}

async fn lookup_session_from_token(
    state: &AppState,
    token: Option<String>,
) -> Option<(String, String)> {
    let token = token?;
    let t2 = token.clone();
    let csrf = state
        .db
        .call(move |c| crate::admin_auth::lookup_session(c, &t2))
        .await
        .ok()
        .flatten()?;
    Some((token, csrf))
}

/// The overall cap on the sign-in style routes (it does not depend on
/// trusting any client address). A signed-in owner is never counted against
/// it: otherwise a few machines sending junk sign-ins could keep the owner
/// from changing the payout address or downloading a backup during an
/// attack. Unauthenticated callers hitting session-only admin routes are
/// turned away immediately with 401 without burning the global login budget.
/// CPU is protected separately (two slow password checks at once).
async fn overall_brake(
    axum::extract::State((state, password_limiter, passkey_limiter)): axum::extract::State<(
        AppState,
        Arc<crate::ratelimit::RateLimiter>,
        Arc<crate::ratelimit::RateLimiter>,
    )>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    ) {
        return next.run(request).await;
    }
    let signed_in = match request.extensions().get::<crate::ratelimit::BrakeSession>() {
        Some(s) => s.0,
        None => {
            let token = crate::admin_auth::token_from_headers(
                request.headers(),
                crate::admin_auth::is_secure(&state.config.public_base_url),
            );
            lookup_session_from_token(&state, token).await.is_some()
        }
    };
    if signed_in {
        return next.run(request).await;
    }
    let path = request.uri().path();
    let (limiter, is_begin_challenge) = match path {
        "/admin/login" => (&password_limiter, false),
        "/admin/login/passkey/begin" => (&passkey_limiter, true),
        "/admin/login/passkey" | "/admin/login/passkey/finish" => (&passkey_limiter, false),
        _ => return crate::error::AppError::Unauthorized.into_response(),
    };
    let now = crate::util::now_unix();
    if is_begin_challenge {
        // Challenge minting does not verify any credential, so charge before
        // calling the handler and never refund on 200 (L7).
        if !limiter.allow("global", now) {
            return (
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                [(axum::http::header::RETRY_AFTER, "60")],
                "rate limit exceeded",
            )
                .into_response();
        }
        return next.run(request).await;
    }
    // M6: Do not hard-reject unverified login requests BEFORE running the
    // handler — per-IP brakes (5/min, 30/hr) and the 2-slot Argon2 concurrency
    // cap already bound per-IP guesses and CPU. Running the handler first lets
    // the legitimate owner sign in even during a distributed multi-IP flood,
    // while failed attempts still charge the global failure bucket.
    let resp = next.run(request).await;
    if resp.status().is_success() {
        return resp;
    }
    if !limiter.allow("global", now) {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, "60")],
            "rate limit exceeded",
        )
            .into_response();
    }
    resp
}

/// Tag braked-group requests once with whether they carry a valid admin session,
/// so per-IP password brakes isolate signed-in owners (`session:<ip>`) from
/// unauthenticated floods (`anon:<ip>`) on a shared NAT or reverse-proxy IP.
/// Rejects unauthenticated callers hitting session-only braked routes immediately
/// with `401` before `limit_failed_tries` runs, so forged-credential floods
/// always trip `forged_per_ip` and refund `cred_global` instead of returning 429.
async fn tag_brake_session(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    ) {
        let token = crate::admin_auth::token_from_headers(
            request.headers(),
            crate::admin_auth::is_secure(&state.config.public_base_url),
        );
        let found = lookup_session_from_token(&state, token).await;
        let signed_in = found.is_some();
        if !signed_in && !is_unauth_braked_login_path(request.uri().path()) {
            return crate::error::AppError::Unauthorized.into_response();
        }
        request
            .extensions_mut()
            .insert(crate::ratelimit::BrakeSession(signed_in));
        if let Some((token, csrf)) = found {
            request
                .extensions_mut()
                .insert(LookedUpSession { token, csrf });
        }
    }
    next.run(request).await
}

/// Session and CSRF check BEFORE the request body is read. Prevents
/// unauthenticated slow-body POSTs from holding global admission slots or
/// buffering upload payloads in memory.
async fn signed_in_only(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let supplied_csrf = request
        .headers()
        .get(crate::admin_auth::CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let verified_token = if let Some(looked) = request.extensions().get::<LookedUpSession>() {
        if crate::auth::ct_eq(&looked.csrf, &supplied_csrf) {
            Ok(looked.token.clone())
        } else {
            Err(crate::error::AppError::Unauthorized)
        }
    } else if matches!(
        request.extensions().get::<crate::ratelimit::BrakeSession>(),
        Some(crate::ratelimit::BrakeSession(false))
    ) {
        Err(crate::error::AppError::Unauthorized)
    } else {
        let token = crate::admin_auth::token_from_headers(
            request.headers(),
            crate::admin_auth::is_secure(&state.config.public_base_url),
        );
        admin_session::require_session_parts(&state, token, &supplied_csrf).await
    };
    match verified_token {
        Ok(token) => {
            request
                .extensions_mut()
                .insert(crate::auth::VerifiedSession(token));
            next.run(request).await
        }
        Err(err) => err.into_response(),
    }
}

/// Hard cap on concurrent requests being handled at once. Keeps a flood from
/// piling up unbounded tasks; excess callers get a fast 503 with Retry-After.
const MAX_CONCURRENT_REQUESTS: usize = 128;
/// Upload routes and backup checks may legitimately take longer than normal
/// requests; everything else is bounded too.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
static REQUEST_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_REQUESTS)));

/// Holds the global admission permit so long-poll handlers can release it
/// before parking in a sleep/watch loop (preventing idle checkout waiters from
/// saturating global request slots and 503-ing admin/API routes).
#[derive(Clone)]
pub struct AdmissionSlot(Arc<std::sync::Mutex<Option<tokio::sync::OwnedSemaphorePermit>>>);

impl AdmissionSlot {
    pub(crate) fn release(&self) {
        let _ = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

fn request_timeout(path: &str) -> Duration {
    if matches!(
        path,
        "/setup/wallet"
            | "/setup/wallet/mnemonic"
            | "/setup/wallet/verify-backup"
            | "/setup/restore-backup"
            | "/admin/backup"
            | "/admin/backup/check"
            | "/admin/payout/pool/upload"
            | "/admin/brand/logo"
    ) || (path.starts_with("/api/v1/admin/pay-links/") && path.ends_with("/image"))
    {
        UPLOAD_REQUEST_TIMEOUT
    } else {
        DEFAULT_REQUEST_TIMEOUT
    }
}

/// Global admission control: bounded concurrency plus a wall-clock timeout
/// around the whole request (headers and body reads included).
async fn admission(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;

    let Ok(slot) = REQUEST_SLOTS.clone().try_acquire_owned() else {
        if crate::ratelimit::prefers_html(request.headers()) {
            return crate::ratelimit::html_wait_response(
                StatusCode::SERVICE_UNAVAILABLE,
                2,
                "The store is busy right now",
                "Please wait a couple of seconds and try again.",
                request.uri().path(),
                "Try again",
            );
        }
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            "the server is busy; please try again in a moment",
        )
            .into_response();
    };
    let slot_handle = AdmissionSlot(Arc::new(std::sync::Mutex::new(Some(slot))));
    request.extensions_mut().insert(slot_handle.clone());
    let timeout = request_timeout(request.uri().path());
    let response = match tokio::time::timeout(timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_) => (
            StatusCode::REQUEST_TIMEOUT,
            "the request took too long and was cancelled",
        )
            .into_response(),
    };
    drop(slot_handle);
    response
}

pub fn router(state: AppState) -> Router {
    use axum::middleware;

    // Setup wizard: reachable while setup is incomplete (the wizard guards
    // itself; see setup::ensure_wizard_open). Status stays readable after.
    let setup = Router::new()
        .route("/setup", get(setup::page))
        .route("/setup/status", get(setup::status))
        .route("/setup/wallet", post(setup::create_wallet))
        // The backup file is read inside the handler, after its own checks.
        .route(
            "/setup/restore-backup",
            post(setup::restore_backup).layer(DefaultBodyLimit::max(backup::MAX_CHECK_BYTES)),
        )
        .route("/setup/wallet/confirm-backup", post(setup::confirm_backup))
        .route("/setup/wallet/mnemonic", post(setup::wallet_mnemonic))
        .route("/setup/wallet/verify-backup", post(setup::verify_backup))
        .route("/setup/verify-code", post(setup::verify_code))
        .route("/setup/token", post(setup::set_token))
        .route("/setup/store", post(setup::create_store))
        .route("/setup/check-payout", post(setup::check_payout))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            setup::setup_token_guard,
        ))
        // Whole-wizard cap runs INSIDE the per-IP brake so one noisy IP cannot
        // exhaust SETUP_GLOBAL_PER_MINUTE for the legitimate owner setting up.
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::RateLimiter::new_global(
                crate::ratelimit::SETUP_GLOBAL_PER_MINUTE,
            )),
            crate::ratelimit::limit,
        ))
        // Brute-force brake on the setup code (outermost): per-client request cap
        // on the whole wizard (60/min is far above real use and far below guessing
        // a 59-bit code).
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::new(
                60,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth,
        ))
        .with_state(state.clone());

    // Public checkout routes (unauthenticated) get a per-client rate limit
    // (beta hardening; see ratelimit.rs). Merged into `gated` below so they
    // still sit behind the setup gate.
    let limiter = Arc::new(crate::ratelimit::SmoothLimiter::new(
        state.config.public_rate_limit_per_min,
        state.config.trust_proxy_headers,
    ));
    let public_checkout = Router::new()
        .route("/i/{id}", get(checkout::page))
        .route("/i/{id}/qr/{rail}", get(checkout::qr_svg))
        // The checkout page's own first data fetch (assets/checkout.html
        // calls /i/{id}/json before polling /status) — this route existed
        // only inside a never-merged router() until the overnight review
        // caught the 404.
        .route("/i/{id}/json", get(checkout::invoice_json))
        .route("/i/{id}/status", get(checkout::status))
        .route("/i/{id}/rails", get(checkout_rails::rails))
        // Permanent unguessable buyer receipt page (paid invoices only).
        .route("/r/{token}", get(checkout::receipt))
        // Opt-in public Payment Links (read-only pages).
        .route("/pay", get(pay_links::public_directory))
        .route("/pay/cart", get(pay_links::public_cart_get))
        .route("/pay/{slug}", get(pay_links::public_link))
        .route("/pay/{slug}/waitlist", get(pay_links::public_waitlist_get))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            pay_links::stamp_client_ip,
        ))
        // Axum applies layers outside-in (last `.layer` runs first): enforce
        // per-IP caps outside global caps so one noisy IP cannot drain the
        // global bucket for every legitimate visitor.
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::RateLimiter::new_global(
                crate::ratelimit::PUBLIC_CHECKOUT_GLOBAL_PER_MINUTE,
            )),
            crate::ratelimit::limit,
        ))
        .layer(middleware::from_fn_with_state(
            limiter,
            crate::ratelimit::limit_smooth,
        ));

    // Public static media (shop logo + Pay Page item photos) gets its own
    // SmoothLimiter budgets so a 50-item `/pay` storefront fan-out can never
    // starve live `/i/{id}` checkouts. Per-IP runs outside global.
    let public_media = Router::new()
        .route("/brand/logo", get(brand::logo))
        .route("/pay/{slug}/image", get(pay_links::public_link_image))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::new_global(
                crate::ratelimit::PUBLIC_MEDIA_GLOBAL_PER_MINUTE,
            )),
            crate::ratelimit::limit_smooth,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::new(
                crate::ratelimit::PUBLIC_MEDIA_PER_IP_PER_MINUTE,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth,
        ));

    // Public probes: health and own-domain verification. Cache-friendly health
    // plus per-client/global caps keeps a flood away from barkd and SQLite.
    // Per-IP runs outside global.
    let probes = Router::new()
        .route("/api/v1/health", get(health::health))
        .route(
            "/.well-known/ebp-check/{token}",
            get(own_domain::check_page),
        )
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::RateLimiter::new_global(
                crate::ratelimit::PROBE_GLOBAL_PER_MINUTE,
            )),
            crate::ratelimit::limit,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::RateLimiter::new(
                crate::ratelimit::PROBE_PER_IP_PER_MINUTE,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit,
        ));

    // Public Payment Link invoice creation (POST /pay/cart and POST /pay/{slug}):
    // reject cross-site POSTs FIRST (outermost layer), then enforce per-IP caps.
    // The shared CREATE_GLOBAL_PER_MINUTE cap runs inside the handlers ONLY after
    // valid active slug/cart resolution and PoW verification so unauthenticated
    // junk probes cannot burn global quota.
    let public_pay_submit = Router::new()
        .route(
            "/pay/cart",
            post(pay_links::public_cart_submit).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/pay/{slug}",
            post(pay_links::public_submit).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            pay_links::stamp_client_ip,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::with_window(
                crate::pay_links::CREATE_PER_IP_PER_HOUR,
                3_600,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth_html,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::with_window(
                crate::pay_links::CREATE_PER_IP_PER_WINDOW,
                crate::pay_links::OPEN_SECS as u64,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth_html,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::new(
                crate::pay_links::CREATE_PER_IP_PER_MINUTE,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth_html,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            pay_links::reject_cross_site_post,
        ));

    // Public Pay Page waitlist signup (POST /pay/{slug}/waitlist): isolated
    // per-IP rate limits, cross-site POST guard, small body limit, and PoW.
    let public_waitlist_submit = Router::new()
        .route(
            "/pay/{slug}/waitlist",
            post(pay_links::public_waitlist_submit),
        )
        .layer(DefaultBodyLimit::max(4 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            pay_links::stamp_client_ip,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::with_window(
                crate::pay_links::WAITLIST_PER_IP_PER_HOUR,
                3_600,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth_html,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::new(
                crate::pay_links::WAITLIST_PER_IP_PER_MINUTE,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth_html,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            pay_links::reject_cross_site_post,
        ));

    // Invoice API + the rate-limited checkout routes sit behind the setup gate.
    let gated = Router::new()
        .merge(public_checkout)
        .merge(public_media)
        .merge(public_pay_submit)
        .merge(public_waitlist_submit)
        .route(
            "/api/v1/invoices",
            post(invoices::create).get(invoices::list),
        )
        .route("/api/v1/invoices.csv", get(invoices::export_csv))
        .route("/api/v1/invoices/{id}", get(invoices::get_one))
        .route("/api/v1/invoices/{id}/cancel", post(invoices::cancel))
        // The Invoices tab (owner-only, in testing; docs/dev/INVOICES.md).
        .route(
            "/api/v1/admin/invoices",
            post(manual_invoices::create).get(manual_invoices::list),
        )
        .route(
            "/api/v1/admin/invoices.csv",
            get(manual_invoices::export_csv),
        )
        .route(
            "/api/v1/admin/invoices/settings",
            get(manual_invoices::settings),
        )
        .route(
            "/api/v1/admin/invoices/enabled",
            post(manual_invoices::set_enabled),
        )
        .route("/api/v1/admin/address", get(own_domain::get_address))
        .route(
            "/api/v1/admin/address/enabled",
            post(own_domain::set_enabled),
        )
        .route("/api/v1/admin/address/check", post(own_domain::check))
        .route("/api/v1/admin/address/serve", post(own_domain::serve))
        .route(
            "/api/v1/admin/address/make-main",
            post(own_domain::make_main),
        )
        .route("/api/v1/admin/address/go-back", post(own_domain::go_back))
        .route(
            "/api/v1/admin/address/keep-backup",
            post(own_domain::keep_backup),
        )
        .route("/api/v1/admin/address/cancel", post(own_domain::cancel))
        .route("/api/v1/admin/invoices/{id}", get(manual_invoices::get_one))
        .route(
            "/api/v1/admin/invoices/{id}/print",
            get(manual_invoices::print_view),
        )
        .route(
            "/api/v1/admin/invoices/{id}/lightning",
            post(manual_invoices::fresh_lightning),
        )
        .route(
            "/api/v1/admin/invoices/{id}/cancel",
            post(manual_invoices::cancel),
        )
        .route(
            "/api/v1/admin/invoices/{id}/contact",
            axum::routing::delete(invoices::clear_contact),
        )
        .route(
            "/api/v1/admin/pay-links",
            get(pay_links::admin_list).post(pay_links::admin_create),
        )
        .route(
            "/api/v1/admin/pay-links/orders",
            get(pay_links::admin_list_orders),
        )
        .route(
            "/api/v1/admin/pay-links/orders.csv",
            get(pay_links::admin_export_orders_csv),
        )
        .route(
            "/api/v1/admin/pay-links/orders/{id}/handle",
            post(pay_links::admin_handle_order),
        )
        .route(
            "/api/v1/admin/pay-links/enabled",
            post(pay_links::admin_set_enabled),
        )
        .route(
            "/api/v1/admin/pay-links/{id}/toggle",
            post(pay_links::admin_toggle),
        )
        .route(
            "/api/v1/admin/pay-links/{id}",
            axum::routing::patch(pay_links::admin_update).delete(pay_links::admin_delete),
        )
        .route(
            "/api/v1/admin/pay-links/{id}/image",
            get(pay_links::admin_get_image)
                .post(pay_links::admin_set_image)
                .delete(pay_links::admin_delete_image)
                .layer(DefaultBodyLimit::max(
                    crate::pay_links::MAX_IMAGE_BYTES + 1024,
                )),
        )
        .route(
            "/api/v1/admin/pay-links/{id}/images/reorder",
            post(pay_links::admin_reorder_images),
        )
        .route(
            "/api/v1/admin/pay-links/{id}/waitlist",
            get(pay_links::admin_list_waitlist).delete(pay_links::admin_clear_waitlist),
        )
        .route(
            "/api/v1/admin/pay-links/{id}/waitlist.csv",
            get(pay_links::admin_export_waitlist_csv),
        )
        .route("/api/v1/admin/status", get(admin::status))
        .route("/api/v1/admin/settlements", get(admin::settlements))
        .route("/api/v1/admin/settlements.csv", get(admin::settlements_csv))
        .route("/api/v1/admin/doctor", get(doctor::report))
        .route("/api/v1/admin/help", get(help::get))
        .route("/api/v1/admin/exports/summary", get(exports::summary))
        .route("/api/v1/admin/exports/{kind}", get(exports::file))
        .route("/api/v1/admin/version", get(stores::version))
        .route("/api/v1/payout", get(payout::get))
        .route("/api/v1/stores/webhook/test", post(stores::test_webhook))
        .route("/api/v1/webhook-deliveries", get(deliveries::list))
        .route(
            "/api/v1/webhook-deliveries/{id}/resend",
            post(deliveries::resend),
        )
        .route(
            "/api/v1/admin/webhook-endpoints/{id}/toggle",
            post(webhook_endpoints::toggle),
        )
        .route(
            "/api/v1/admin/webhook-endpoints/{id}/test",
            post(webhook_endpoints::test),
        )
        .route(
            "/api/v1/admin/webhook-endpoints/{id}",
            axum::routing::delete(webhook_endpoints::delete),
        )
        .route("/api/v1/audit-log", get(deliveries::audit))
        .route("/api/v1/unmatched-payments", get(unmatched::list))
        .route(
            "/api/v1/unmatched-payments/{id}/resolve",
            post(unmatched::resolve),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            setup::setup_gate,
        ))
        .with_state(state.clone());

    // Session-authenticated `/admin/*` POST routes: verify session + CSRF
    // BEFORE reading any request body so unauthenticated slow-body POSTs cannot
    // hold the global concurrency slots.
    let signed_in_admin = Router::new()
        .route("/admin/logout", post(admin_session::logout))
        .route("/admin/payout/cancel", post(payout::cancel))
        .route("/admin/payout/pool/cancel", post(payout::cancel_pool))
        .route("/admin/sweep", post(payout::sweep_now))
        .route("/admin/transfer-outcome", post(payout::transfer_outcome))
        .route("/admin/exit/status", post(exit::status))
        .route("/admin/exit/deposit-address", post(exit::deposit_address))
        .route("/admin/exit/prepare", post(exit::prepare))
        .route("/admin/alerts/status", post(alerts::get))
        .route("/admin/alerts/enable", post(alerts::enable))
        .route("/admin/alerts/disable", post(alerts::disable))
        .route("/admin/alerts/test", post(alerts::test))
        .route("/admin/alerts/activity", post(alerts::activity))
        .route("/admin/alerts/weekly", post(alerts::weekly))
        .route("/admin/branta/status", post(branta::get))
        .route("/admin/brand/status", post(brand::get))
        .route("/admin/brand/name", post(brand::set_name))
        .route("/admin/brand/accent", post(brand::set_accent))
        .route("/admin/display-currency", post(display_currency::set))
        .route("/admin/price-sources", post(admin::set_price_sources))
        .route("/admin/brand/logo/remove", post(brand::remove_logo))
        // The logo picture: a larger upload than the 64 KB default, read only once signed in.
        .route(
            "/admin/brand/logo",
            post(brand::set_logo).layer(DefaultBodyLimit::max(crate::brand::MAX_LOGO_BYTES + 1024)),
        )
        .route("/admin/reconcile/status", post(reconcile::status))
        .route("/admin/reconcile/done", post(reconcile::done))
        .route("/admin/2fa/status", post(twofa::status))
        .route("/admin/2fa/skip", post(twofa::skip))
        .route("/admin/passkeys/status", post(passkeys::status))
        // Approving one protected action with a passkey: needs a signed-in session and a
        // fresh passkey touch and checks no password, so it sits outside the brake.
        .route("/admin/passkeys/stepup/begin", post(passkeys::stepup_begin))
        .route(
            "/admin/passkeys/stepup/finish",
            post(passkeys::stepup_finish),
        )
        .route("/admin/pause", post(shopkey::pause))
        .route("/admin/keylock/status", post(shopkey::status))
        .route("/admin/keylock/save", post(shopkey::save))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            signed_in_only,
        ))
        .with_state(state.clone());

    // Static shell pages (`/`, `/dashboard`, `/admin`) and embedded `/assets/*`:
    // rate-limited per-IP outside global so repeated uncached fetches of large
    // bundles like `dashboard.js` cannot pin Caddy CPU or saturate `admission`.
    let static_pages_and_assets = Router::new()
        .route("/", get(dashboard::root))
        .route("/dashboard", get(dashboard::dashboard))
        .route("/admin", get(dashboard::dashboard))
        .route("/assets/qr.js", get(checkout::qr_js))
        .route("/assets/checkout.js", get(page_assets::checkout_js))
        .route("/assets/checkout.css", get(page_assets::checkout_css))
        .route("/assets/dashboard.js", get(page_assets::dashboard_js))
        .route("/assets/dashboard.css", get(page_assets::dashboard_css))
        .route(
            "/assets/invoice-print.css",
            get(page_assets::invoice_print_css),
        )
        .route("/assets/pay.css", get(page_assets::pay_css))
        .route("/assets/pay-pow.js", get(page_assets::pay_pow_js))
        .route("/assets/pay-qty.js", get(page_assets::pay_qty_js))
        .route("/assets/pay-cart.js", get(page_assets::pay_cart_js))
        .route("/assets/pay-page.js", get(page_assets::pay_page_js))
        .route("/assets/embed.js", get(page_assets::embed_js))
        .route("/assets/setup.js", get(page_assets::setup_js))
        .route("/assets/setup.css", get(page_assets::setup_css))
        .route("/assets/mascot/{name}", get(checkout::mascot))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::new_global(
                crate::ratelimit::PUBLIC_ASSETS_GLOBAL_PER_MINUTE,
            )),
            crate::ratelimit::limit_smooth,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::new(crate::ratelimit::SmoothLimiter::new(
                crate::ratelimit::PUBLIC_ASSETS_PER_IP_PER_MINUTE,
                state.config.trust_proxy_headers,
            )),
            crate::ratelimit::limit_smooth,
        ))
        .with_state(state.clone());

    Router::new()
        .merge(static_pages_and_assets)
        .route("/admin/session", get(admin_session::session))
        .merge(signed_in_admin)
        .merge(
            Router::new()
                // BRAKED-GROUP-START (tests/password_brake_guard.rs reads this marker:
                // every route that checks the admin password must be listed in here)
                .route("/admin/login", post(admin_session::login))
                // Finishes a sign-in with a passkey; the challenge only exists after the
                // password was right, and the route shares the brake all the same.
                .route("/admin/login/passkey", post(admin_session::login_passkey))
                // Passkey-first sign-in (one-tap passkey without password, UV required).
                .route(
                    "/admin/login/passkey/begin",
                    post(admin_session::login_passkey_begin),
                )
                .route(
                    "/admin/login/passkey/finish",
                    post(admin_session::login_passkey_finish),
                )
                // Checks the admin password again, so it shares the brake.
                .route("/admin/backup", post(backup::download))
                // Opens a downloaded backup to say what is inside; takes a
                // larger upload than the 64 KB default.
                .route(
                    "/admin/backup/check",
                    post(backup::check)
                        .layer(DefaultBodyLimit::max(backup::MAX_CHECK_BYTES))
                        .layer(middleware::from_fn(backup::limit_check_upload))
                        // Outermost: runs before any of the upload is read.
                        .layer(middleware::from_fn_with_state(
                            state.clone(),
                            signed_in_only,
                        )),
                )
                // Also checks the admin password.
                .route("/admin/payout", post(payout::change))
                // Also checks the admin password (the smallest amount that is sent on).
                .route("/admin/payout/min", post(payout::change_min))
                // Advanced CSV on-chain address list: checks the admin password too.
                .route(
                    "/admin/payout/pool/upload",
                    post(payout::upload_pool)
                        .layer(DefaultBodyLimit::max(
                            crate::payout_pool::MAX_CSV_BYTES + 4096,
                        ))
                        .layer(middleware::from_fn_with_state(
                            state.clone(),
                            signed_in_only,
                        )),
                )
                .route("/admin/payout/pool/clear", post(payout::clear_pool))
                // Emergency withdrawal: admin password and two-step code.
                .route("/admin/exit/optin", post(exit::set_opt_in))
                .route("/admin/exit/start", post(exit::start))
                .route("/admin/exit/cancel", post(exit::cancel))
                .route("/admin/exit/claim", post(exit::claim))
                .route("/admin/exit/leftover", post(exit::leftover))
                // These check the admin password or a code, so they share the brake.
                .route("/admin/2fa/start", post(twofa::start))
                .route("/admin/2fa/confirm", post(twofa::confirm))
                .route("/admin/2fa/disable", post(twofa::disable))
                // Passkeys: adding one checks the password and a code; removing one
                // does too; "finish" completes an adding that was started above.
                .route("/admin/passkeys/begin", post(passkeys::begin))
                .route("/admin/passkeys/finish", post(passkeys::finish))
                .route("/admin/passkeys/remove", post(passkeys::remove))
                .route("/admin/passkeys/disable", post(passkeys::disable))
                .route("/admin/passkeys/mode", post(passkeys::set_mode))
                // Checks the current password, so it shares the brake too.
                .route("/admin/password", post(admin_session::change_password))
                // Update from the Home tab: "apply" checks the admin password and a
                // code, so it shares the brake; "check" makes the helper do network
                // work as root, so it shares it too.
                .route("/admin/update/check", post(update_helper::check))
                .route("/admin/update/apply", post(update_helper::apply))
                .route("/admin/update/verify", post(update_helper::verify))
                // A new phone-alert topic name checks the admin password and a code too.
                .route("/admin/alerts/new-topic", post(alerts::new_topic))
                // Branta Guardrail settings & key changes require admin password + 2FA (L3).
                .route("/admin/branta/save", post(branta::save))
                .route("/admin/branta/disable", post(branta::disable))
                // Adding or rotating a custom webhook requires admin password + 2FA (M6).
                // Keep GET on the same route entry so Axum has no overlapping path.
                .route(
                    "/api/v1/admin/webhook-endpoints",
                    post(webhook_endpoints::create).get(webhook_endpoints::list),
                )
                .route(
                    "/api/v1/admin/webhook-endpoints/{id}/rotate",
                    post(webhook_endpoints::rotate),
                )
                // Changing the shop webhook URL or rotating the shop API key requires
                // admin password + 2FA (or passkey-only approval if enabled).
                .route(
                    "/api/v1/stores/webhook",
                    axum::routing::put(stores::set_webhook),
                )
                .route("/api/v1/stores/rotate-key", post(stores::rotate_key))
                // BRAKED-GROUP-END
                // An overall cap that does not depend on trusting any client
                // address (covers a misconfigured proxy setup). Added first so
                // it runs AFTER the per-client brake: one noisy client is
                // refused before it can use up everyone else's share. Password
                // and passkey login use separate global buckets so flooding one
                // cannot lock the owner out of the other.
                .layer(middleware::from_fn_with_state(
                    (
                        state.clone(),
                        Arc::new(crate::ratelimit::RateLimiter::new_global(
                            crate::ratelimit::PASSWORD_TRIES_ALL_CLIENTS_PER_MINUTE,
                        )),
                        Arc::new(crate::ratelimit::RateLimiter::new_global(
                            crate::ratelimit::PASSWORD_TRIES_ALL_CLIENTS_PER_MINUTE,
                        )),
                    ),
                    overall_brake,
                ))
                // A slow guesser (a few tries every few minutes) is held by the hour
                // limit; it runs after the minute brake below, so refused tries do
                // not use it up.
                .layer(middleware::from_fn_with_state(
                    Arc::new(crate::ratelimit::RateLimiter::with_window(
                        crate::ratelimit::PASSWORD_TRIES_PER_HOUR,
                        3_600,
                        state.config.trust_proxy_headers,
                    )),
                    crate::ratelimit::limit_failed_tries,
                ))
                // Password-guessing brake (runs first): a few wrong tries a minute per client. A try
                // that succeeds is given back (see limit_failed_tries).
                .layer(middleware::from_fn_with_state(
                    Arc::new(crate::ratelimit::RateLimiter::new(
                        crate::ratelimit::PASSWORD_TRIES_PER_MINUTE,
                        state.config.trust_proxy_headers,
                    )),
                    crate::ratelimit::limit_failed_tries,
                ))
                // Outermost on the braked group: stamp whether the caller has a valid
                // owner session so per-IP brakes isolate signed-in owners from anon floods.
                .layer(middleware::from_fn_with_state(
                    state.clone(),
                    tag_brake_session,
                ))
                .with_state(state.clone()),
        )
        .merge(probes)
        .merge(setup)
        .merge(gated)
        .layer(middleware::from_fn(admission))
        // Caps `/admin` and `/api/` families (fake keys/cookies included); the
        // stricter password and public limiters run inside this one.
        .layer(middleware::from_fn_with_state(
            crate::ratelimit::AdminApiLimiters::new(state.config.trust_proxy_headers),
            crate::ratelimit::limit_admin_and_api,
        ))
        // A panic inside a handler must become a clean 500, not a dropped
        // connection or a poisoned worker; security headers are applied outside.
        .layer(tower_http::catch_panic::CatchPanicLayer::new())
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(TraceLayer::new_for_http())
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// Baseline browser-hardening headers on EVERY response (found missing in
/// the beta review). Matters most for `/setup` (shows the recovery words
/// and the API key) and the dashboard: `frame-ancestors 'none'` +
/// `X-Frame-Options: DENY` stop clickjacking, `nosniff` stops content
/// sniffing, `no-referrer` keeps invoice/setup URLs out of Referer headers.
/// The CSP allows scripts and styles only as files from this server (no
/// inline code, no third-party resources; see `page_assets`), so a script
/// injected into a page would not run. If a page ever loads an external asset,
/// widen this deliberately. Handlers that set their
/// own value for a header keep it (we only fill gaps).
async fn security_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::HeaderValue;
    // Owner pages and the APIs can carry secrets (API keys, recovery codes,
    // the setup answers): no browser or proxy may keep a copy. A handler
    // that sets its own Cache-Control keeps it.
    let private = {
        let p = request.uri().path();
        p == "/dashboard"
            || p.starts_with("/admin")
            || p.starts_with("/api/")
            || p.starts_with("/setup")
    };
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    if private {
        headers
            .entry(axum::http::header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
    }
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        // Nobody else's page may keep a handle on ours after opening it (a popup or a
        // link), and nobody else's page may embed our files or read them through
        // browser side channels. EBP opens no popups and is embedded nowhere: the shop
        // plugin sends the customer here by a plain redirect, and the server-to-server
        // calls are not browsers. Gap-filling like the others: a handler's own value wins.
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "permissions-policy",
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
        ),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; \
             style-src 'self'; img-src 'self' data:; \
             connect-src 'self'; base-uri 'none'; form-action 'self'; \
             frame-ancestors 'none'",
        ),
    ] {
        headers
            .entry(axum::http::HeaderName::from_static(name))
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_running_wallet_restore_and_backup_routes_get_upload_timeout() {
        for p in [
            "/setup/wallet",
            "/setup/restore-backup",
            "/admin/backup",
            "/admin/backup/check",
            "/admin/payout/pool/upload",
            "/admin/brand/logo",
        ] {
            assert_eq!(request_timeout(p), UPLOAD_REQUEST_TIMEOUT, "path {p}");
        }
        assert_eq!(request_timeout("/api/v1/health"), DEFAULT_REQUEST_TIMEOUT);
        assert_eq!(request_timeout("/i/inv_1/status"), DEFAULT_REQUEST_TIMEOUT);
    }
}
