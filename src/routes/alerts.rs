//! Phone alert endpoints (see `crate::alerts`). All need a signed-in admin
//! session; the topic name is only ever returned here.
//!
//! * `POST /admin/alerts/status`   — state, topic and server (POST so the CSRF check applies)
//! * `POST /admin/alerts/enable`   — turn on (optional own `server`; a code is
//!   needed only for an own server, and only when two-step sign-in is on)
//! * `POST /admin/alerts/disable`  — opt out (a code is needed only to turn off
//!   alerts that are working, and only when two-step sign-in is on)
//! * `POST /admin/alerts/activity` — how to hear about payments: daily (default), each or off
//! * `POST /admin/alerts/weekly` — the Monday summary on (default) or off
//! * `POST /admin/alerts/new-topic` — replace the topic name (needs the admin password, and a code
//!   or passkey when two-step sign-in is on; the old topic is told that alerts moved; the phone
//!   must subscribe again)
//! * `POST /admin/alerts/test`     — send a test alert

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::alerts as al;
use crate::error::AppError;
use crate::routes::admin_session::{
    check_second_step, require_password_and_second_step, AdminSession,
};
use crate::routes::AppState;

async fn view(state: &AppState) -> Result<Json<Value>, AppError> {
    let v = state
        .db
        .call(|c| {
            let st = al::state(c)?;
            let topic = al::topic(c)?;
            let server = al::server(c)?;
            Ok(json!({
                "state": st.as_str(),
                "topic": if st == al::State::On { topic } else { None },
                "server": server,
                "default_server": al::DEFAULT_SERVER,
                "activity": al::activity(c)?.as_str(),
                "weekly": if al::weekly_on(c)? { "on" } else { "off" },
            }))
        })
        .await?;
    Ok(Json(v))
}

pub async fn get(
    State(state): State<AppState>,
    _session: AdminSession,
) -> Result<Json<Value>, AppError> {
    view(&state).await
}

#[derive(Deserialize, Default)]
pub struct EnableRequest {
    pub server: Option<String>,
    /// Authenticator code, needed only to use an own server.
    #[serde(default)]
    pub code: Option<String>,
}

pub async fn enable(
    State(state): State<AppState>,
    _session: AdminSession,
    headers: HeaderMap,
    Json(req): Json<EnableRequest>,
) -> Result<Json<Value>, AppError> {
    // Changing the alerts server (including resetting a custom server back to
    // the default) could redirect or hide alerts from the owner, so it asks for
    // the second step. Turning alerts on without changing the server never does.
    let current_server: String = state
        .db
        .call(|c| Ok(crate::settings::get(c, "alerts_server")?.unwrap_or_default()))
        .await?;
    let server_changing = match req.server.as_deref() {
        None => false,
        Some(raw) => raw.trim() != current_server.trim(),
    };
    if server_changing {
        check_second_step(&state, &headers, req.code.clone()).await?;
    }
    let server = req.server;
    state
        .db
        .call(move |c| al::enable(c, server.as_deref()))
        .await?;
    view(&state).await
}

#[derive(Deserialize)]
pub struct ActivityRequest {
    pub mode: String,
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/alerts/activity` — `daily`, `each` or `off`.
pub async fn activity(
    State(state): State<AppState>,
    _session: AdminSession,
    headers: HeaderMap,
    Json(req): Json<ActivityRequest>,
) -> Result<Json<Value>, AppError> {
    let turning_off = req.mode.trim().eq_ignore_ascii_case("off");
    if turning_off {
        let working = state
            .db
            .call(|c| Ok(al::state(c)? == al::State::On))
            .await?;
        if working {
            check_second_step(&state, &headers, req.code.clone()).await?;
        }
    }
    state
        .db
        .call(move |c| al::set_activity(c, &req.mode))
        .await?;
    view(&state).await
}

#[derive(Deserialize)]
pub struct WeeklyRequest {
    pub on: bool,
    #[serde(default)]
    pub code: Option<String>,
}

/// `POST /admin/alerts/weekly` — `{"on": true}` or `{"on": false}`: the Monday summary.
pub async fn weekly(
    State(state): State<AppState>,
    _session: AdminSession,
    headers: HeaderMap,
    Json(req): Json<WeeklyRequest>,
) -> Result<Json<Value>, AppError> {
    if !req.on {
        let working = state
            .db
            .call(|c| Ok(al::state(c)? == al::State::On))
            .await?;
        if working {
            check_second_step(&state, &headers, req.code.clone()).await?;
        }
    }
    state.db.call(move |c| al::set_weekly(c, req.on)).await?;
    view(&state).await
}

#[derive(Deserialize, Default)]
pub struct DisableRequest {
    /// Authenticator code, needed only to turn off alerts that are working.
    #[serde(default)]
    pub code: Option<String>,
}

pub async fn disable(
    State(state): State<AppState>,
    _session: AdminSession,
    headers: HeaderMap,
    Json(req): Json<DisableRequest>,
) -> Result<Json<Value>, AppError> {
    // Saying "no thanks" to the first question, or turning off alerts that were
    // already off, needs nothing. Switching off alerts that work asks for the
    // second step (when it is on), because silence is what an attacker wants.
    let working = state
        .db
        .call(|c| Ok(al::state(c)? == al::State::On))
        .await?;
    if working {
        check_second_step(&state, &headers, req.code).await?;
    }
    state.db.call(|c| al::disable(c)).await?;
    view(&state).await
}

#[derive(Deserialize)]
pub struct NewTopicRequest {
    /// The admin password, asked for like every other action that can hide trouble or move money.
    #[serde(default)]
    pub admin_password: String,
    /// Authenticator code, backup code or passkey approval; needed only when two-step sign-in is on.
    #[serde(default)]
    pub code: Option<String>,
}

pub async fn new_topic(
    State(state): State<AppState>,
    _session: AdminSession,
    headers: HeaderMap,
    Json(req): Json<NewTopicRequest>,
) -> Result<Json<Value>, AppError> {
    // Moving alerts to a name the owner's phone is not on would silence them, which is what an
    // attacker wants. So, like the payout address, it needs the admin password and, when two-step
    // sign-in is on, the second step (or a passkey-first approval).
    require_password_and_second_step(&state, &headers, req.admin_password, req.code).await?;
    al::move_to_new_topic(&state.db).await?;
    view(&state).await
}

pub async fn test(
    State(state): State<AppState>,
    _session: AdminSession,
) -> Result<Json<Value>, AppError> {
    al::send_test(&state.db).await?;
    Ok(Json(json!({ "sent": true })))
}
