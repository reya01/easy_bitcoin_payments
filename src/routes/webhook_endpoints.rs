//! Owner-only admin routes for custom webhook endpoints (`/api/v1/admin/webhook-endpoints`).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::routes::admin_session::require_password_and_second_step;
use crate::routes::AppState;
use crate::util::{now_unix, random_hex};
use crate::webhook::allow_private_from_env;
use crate::webhook_endpoints;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateEndpointRequest {
    #[serde(default)]
    pub label: String,
    pub url: String,
    #[serde(default)]
    pub events: Option<Vec<String>>,
    #[serde(default)]
    pub admin_password: String,
    #[serde(default)]
    pub code: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RotateEndpointRequest {
    #[serde(default)]
    pub admin_password: String,
    #[serde(default)]
    pub code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToggleEndpointRequest {
    pub active: bool,
}

/// `GET /api/v1/admin/webhook-endpoints` — list saved custom endpoints (no secrets).
pub async fn list(
    State(state): State<AppState>,
    auth: OwnerAuth,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let endpoints = state
        .db
        .call(move |conn| webhook_endpoints::list(conn, &store_id))
        .await?;
    Ok(Json(serde_json::json!({
        "endpoints": endpoints,
        "allowed_events": webhook_endpoints::ALLOWED_EVENTS,
        "max_endpoints": webhook_endpoints::MAX_ENDPOINTS_PER_STORE,
    })))
}

/// `POST /api/v1/admin/webhook-endpoints` — create a custom webhook endpoint.
/// Requires admin password + second step (or passkey-only step-up).
/// Returns the signing secret once.
pub async fn create(
    State(state): State<AppState>,
    auth: OwnerAuth,
    headers: HeaderMap,
    Json(req): Json<CreateEndpointRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;
    let store_id = auth.store.id.clone();
    let allow_private = allow_private_from_env();
    let now = now_unix();
    let (endpoint, secret) = state
        .db
        .call(move |conn| {
            webhook_endpoints::create(
                conn,
                &store_id,
                &req.label,
                &req.url,
                req.events.as_deref(),
                allow_private,
                now,
            )
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "endpoint": endpoint,
            "webhook_secret": secret,
        })),
    ))
}

/// `POST /api/v1/admin/webhook-endpoints/{id}/toggle` — pause or resume an endpoint.
pub async fn toggle(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<ToggleEndpointRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let active = req.active;
    let now = now_unix();
    let found = state
        .db
        .call(move |conn| {
            let ok = webhook_endpoints::set_active(conn, &store_id, &id, active, now)?;
            if ok && active {
                crate::webhook_outbox::release_paused_endpoint(conn, &store_id, &id, now)?;
            }
            Ok(ok)
        })
        .await?;
    if !found {
        return Err(AppError::NotFound);
    }
    if active {
        // Wake the outbox right away so any deliveries queued while paused go out immediately.
        crate::wake::outbox().notify_one();
    }
    Ok(Json(serde_json::json!({ "active": active })))
}

/// `POST /api/v1/admin/webhook-endpoints/{id}/rotate` — rotate signing secret (shown once).
/// Requires admin password + second step (or passkey-only step-up).
pub async fn rotate(
    State(state): State<AppState>,
    auth: OwnerAuth,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<RotateEndpointRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let secret = state
        .db
        .call(move |conn| webhook_endpoints::rotate_secret(conn, &store_id, &id, now))
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(serde_json::json!({ "webhook_secret": secret })))
}

/// `POST /api/v1/admin/webhook-endpoints/{id}/test` — queue a harmless `webhook.test` delivery.
pub async fn test(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let delivery_id = state
        .db
        .call(move |conn| {
            let active = webhook_endpoints::exists_for_store(conn, &store_id, &id)?
                .ok_or(AppError::NotFound)?;
            if !active {
                return Err(AppError::BadRequest(
                    "Resume this webhook endpoint before sending a test.".into(),
                ));
            }
            let delivery_id = crate::webhook_outbox::enqueue_for_endpoint_returning_id(
                conn,
                &store_id,
                "test",
                Some(&id),
                "webhook.test",
                &format!("webhook.test:{}:{}", id, random_hex(8)),
                &serde_json::json!({
                    "test": true,
                    "endpoint_id": id,
                    "message": "Test notification from your payments server. No payment happened."
                }),
            )?;
            crate::audit::record(conn, &store_id, "webhook_endpoint.test", Some(&id))?;
            Ok(delivery_id)
        })
        .await?;
    crate::wake::outbox().notify_one();
    Ok(Json(serde_json::json!({
        "queued": true,
        "delivery_id": delivery_id,
    })))
}

/// `DELETE /api/v1/admin/webhook-endpoints/{id}` — remove an endpoint.
pub async fn delete(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let found = state
        .db
        .call(move |conn| webhook_endpoints::delete(conn, &store_id, &id))
        .await?;
    if !found {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "deleted": true })))
}
