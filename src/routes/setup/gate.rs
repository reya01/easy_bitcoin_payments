//! First-run security boundary for the setup wizard and gated payment routes.
//!
//! - [`setup_gate`] / [`gate_response`]: closes invoice and checkout routes
//!   with `503 SetupIncomplete` until the first-run wizard completes.
//! - [`setup_token_guard`]: refuses non-GET wizard requests over plain HTTP on
//!   non-loopback hosts, and requires the constant-time-matched
//!   `X-EBP-Setup-Token` header whenever `config.setup_token` is set.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::routes::AppState;
use crate::settings;

/// The canonical setup gate: `503 SetupIncomplete` until the wizard
/// completes. Wire as middleware over the invoice and checkout routes:
///
/// ```ignore
/// use axum::middleware;
/// let gated = Router::new()
///     .route("/api/v1/invoices", post(invoices::create).get(invoices::list))
///     // ...
///     .layer(middleware::from_fn_with_state(state.clone(), setup::setup_gate));
/// ```
pub async fn setup_gate(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if let Some(response) = gate_response(&state).await {
        return response;
    }
    next.run(request).await
}

/// Setup-token guard for the wizard router (beta hardening).
///
/// Active only when `config.setup_token` is set. GET requests (the wizard
/// page, `/setup/status`) pass; every other method needs the matching
/// `X-EBP-Setup-Token` header, compared in constant time. Without this, the
/// wizard is open to anyone who can reach an unfinished instance.
pub async fn setup_token_guard(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // Plain HTTP on a public address would expose the setup code, API keys
    // and recovery words to anyone on the path: refuse every setup write.
    if request.method() != axum::http::Method::GET && !state.config.setup_transport_ok() {
        let body = serde_json::json!({
            "error": "https_required",
            "message": "Setup needs a secure (https://) address. Deploy with a host that \
                        provides HTTPS and set your public address to it, or open the setup \
                        page on the server itself (http://localhost:8080).",
        });
        return (StatusCode::FORBIDDEN, Json(body)).into_response();
    }
    if let Some(expected) = state.config.setup_token.as_deref() {
        if request.method() != axum::http::Method::GET {
            let supplied = request
                .headers()
                .get("x-ebp-setup-token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let matches = if state.config.setup_token_generated {
                crate::auth::ct_eq(
                    &crate::auth::normalize_setup_code(expected),
                    &crate::auth::normalize_setup_code(supplied),
                )
            } else {
                crate::auth::ct_eq(expected, supplied)
            };
            if !matches {
                let body = serde_json::json!({
                    "error": "setup_token_required",
                    "message": "A setup code is needed. It is shown on the screen where you \
                                started the server (or is your EBP_SETUP_TOKEN). Send it in the \
                                X-EBP-Setup-Token header.",
                });
                return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
            }
        }
    }
    next.run(request).await
}

/// The gate as a helper: `Some(503 response)` while setup is incomplete,
/// `None` when setup is complete. Also usable directly inside handlers:
/// `if let Some(response) = gate_response(&state).await { return Ok(response); }`.
pub async fn gate_response(state: &AppState) -> Option<Response> {
    // Fast path: `setup_complete` transitions monotonically `false -> true`
    // once the wizard closes, so after observing `true` on this DB handle we
    // avoid a `spawn_blocking` hop + SQLite mutex lock on every gated request.
    if state.db.is_setup_complete_cached() {
        return None;
    }
    let complete = state
        .db
        .call(|conn| settings::get_bool(conn, "setup_complete"))
        .await
        .unwrap_or(false);
    if complete {
        state.db.mark_setup_complete();
        return None;
    }
    Some(setup_incomplete_response())
}

/// The 503 body every gated route returns while setup is incomplete.
pub fn setup_incomplete_response() -> Response {
    let body = serde_json::json!({
        "error": "SetupIncomplete",
        "message": "Setup is not finished. Complete the first-run wizard; invoice and checkout \
                    endpoints stay closed until then.",
        "setup_url": "/setup",
    });
    (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::Config;
    use crate::db::Db;
    use crate::rates::RateService;
    use crate::wallet::StubWallet;
    use crate::webhook::WebhookEmitter;

    fn fresh_state() -> AppState {
        AppState {
            db: Db::open(":memory:").unwrap(),
            config: Arc::new(Config::default()),
            rates: Arc::new(RateService::new()),
            wallet: Arc::new(StubWallet::new()),
            webhooks: Arc::new(WebhookEmitter::new(5)),
            pow: crate::pow::PowTracker::new(),
            logo_cache: crate::routes::brand::LogoCache::new(),
            pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache::new(),
        }
    }

    #[tokio::test]
    async fn gate_caches_setup_complete_per_db_without_leaking_across_states() {
        let state = fresh_state();
        let other = fresh_state();

        // Pre-setup: gated with 503 and latch stays false.
        let pre = gate_response(&state).await.expect("pre-setup must gate");
        assert_eq!(pre.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!state.db.is_setup_complete_cached());

        // Mark setup complete in SQLite: first check reads DB and latches true.
        state
            .db
            .call(|conn| settings::set(conn, "setup_complete", "true"))
            .await
            .unwrap();
        assert!(gate_response(&state).await.is_none());
        assert!(state.db.is_setup_complete_cached());

        // Per-instance isolation: a second AppState with its own Db is unaffected.
        assert!(!other.db.is_setup_complete_cached());
        let other_pre = gate_response(&other)
            .await
            .expect("independent AppState must still gate");
        assert_eq!(other_pre.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Prove subsequent calls hit the AtomicBool fast path without reading SQLite.
        state
            .db
            .call(|conn| settings::set(conn, "setup_complete", "false"))
            .await
            .unwrap();
        assert!(
            gate_response(&state).await.is_none(),
            "latched gate should skip SQLite on steady-state requests"
        );

        // Explicit invalidation forces a fresh SQLite read.
        state.db.invalidate_setup_complete_cache();
        assert!(!state.db.is_setup_complete_cached());
        let re_gated = gate_response(&state)
            .await
            .expect("invalidated cache must re-read SQLite");
        assert_eq!(re_gated.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
