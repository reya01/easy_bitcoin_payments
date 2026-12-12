//! HTTP routes for opt-in public Payment Links (`/pay`, `/pay/{slug}`) and
//! their owner-authenticated admin API (`/api/v1/admin/pay-links/...`).

use axum::extract::{Form, Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::invoice::{self, NewInvoice};
use crate::pay_links::{self, CreatePayLink, PayLink};
use crate::routes::manual_invoices::issue_lightning;
use crate::routes::AppState;
use crate::store;
use crate::util::{new_id, now_unix};

#[derive(Debug, Deserialize)]
pub struct PaySubmit {
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub amount: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SetEnabledRequest {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct ToggleRequest {
    pub active: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateLinkRequest {
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default)]
    pub fixed_amount: Option<String>,
    #[serde(default)]
    pub presets: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_custom: bool,
    #[serde(default)]
    pub min_sats: Option<i64>,
    #[serde(default)]
    pub max_sats: Option<i64>,
    #[serde(default)]
    pub allow_note: bool,
    #[serde(default)]
    pub return_url: Option<String>,
}

fn default_currency() -> String {
    "SATS".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct AdminListResponse {
    pub enabled: bool,
    pub public_base: String,
    pub links: Vec<PayLink>,
}

/// `GET /pay` — public directory of active payment links for this server's store.
pub async fn public_directory(State(state): State<AppState>) -> Result<Response, AppError> {
    let (enabled, store_opt, links, brand) = state
        .db
        .call(|conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((false, None, Vec::new(), serde_json::Value::Null));
            }
            let Some(s) = store::first(conn)? else {
                return Ok((true, None, Vec::new(), serde_json::Value::Null));
            };
            let links = pay_links::list_active_public(conn, &s.id)?;
            let brand = crate::brand::view(conn)?;
            Ok((true, Some(s), links, brand))
        })
        .await?;

    if !enabled {
        return Err(AppError::NotFound);
    }
    let Some(s) = store_opt else {
        return Err(AppError::NotFound);
    };
    let html = pay_links::render_directory_html(
        &s.name,
        brand["logo"].as_str(),
        &links,
        state.config.mode == "test",
    );
    Ok(Html(html).into_response())
}

/// `GET /pay/{slug}` — public payment link form (zero JS, strict CSP).
pub async fn public_link(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Response, AppError> {
    let (enabled, store_opt, link_opt, brand, paused) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((false, None, None, serde_json::Value::Null, false));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let Some(link) = link.filter(|l| l.active) else {
                return Ok((true, None, None, serde_json::Value::Null, false));
            };
            let s = store::get(conn, &link.store_id)?;
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            Ok((true, s, Some(link), brand, paused))
        })
        .await?;

    if !enabled {
        return Err(AppError::NotFound);
    }
    let (Some(s), Some(link)) = (store_opt, link_opt) else {
        return Err(AppError::NotFound);
    };
    let html = pay_links::render_link_html(
        &s.name,
        brand["logo"].as_str(),
        &link,
        state.config.mode == "test",
        paused,
        None,
    );
    Ok(Html(html).into_response())
}

/// Block drive-by cross-site POSTs (e.g. a hidden form on an attacker's page
/// trying to burn our rate limit or open invoices). Normal visitors clicking a
/// link land on `GET /pay/{slug}` first and submit from our own origin.
fn is_cross_site_post(headers: &axum::http::HeaderMap, public_base_url: &str) -> bool {
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if sfs.eq_ignore_ascii_case("cross-site") {
            return true;
        }
    }
    if let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        let origin_host = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"))
            .map(|rest| rest.split('/').next().unwrap_or(rest));
        if let Some(oh) = origin_host {
            let req_host = headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok());
            let base_host = public_base_url
                .strip_prefix("https://")
                .or_else(|| public_base_url.strip_prefix("http://"))
                .map(|rest| rest.split('/').next().unwrap_or(rest));
            let matches_req = req_host.is_some_and(|h| h.eq_ignore_ascii_case(oh));
            let matches_base = base_host.is_some_and(|h| h.eq_ignore_ascii_case(oh));
            if !matches_req && !matches_base {
                return true;
            }
        }
    }
    false
}

/// `POST /pay/{slug}` — validate submission in Rust, create a fresh single-use
/// invoice, and redirect (`303 See Other`) to `/i/{invoice_id}`.
pub async fn public_submit(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(slug): Path<String>,
    Form(form): Form<PaySubmit>,
) -> Result<Response, AppError> {
    if is_cross_site_post(&headers, &state.config.public_base_url) {
        return Ok((
            StatusCode::FORBIDDEN,
            "Cross-site payment submissions are not allowed. Please open this payment link directly.",
        )
            .into_response());
    }
    let now = now_unix();
    let (enabled, store_opt, link_opt, brand, paused, open_count) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((false, None, None, serde_json::Value::Null, false, 0));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let Some(link) = link.filter(|l| l.active) else {
                return Ok((true, None, None, serde_json::Value::Null, false, 0));
            };
            let s = store::get(conn, &link.store_id)?;
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let open = pay_links::count_open_invoices(conn, now)?;
            Ok((true, s, Some(link), brand, paused, open))
        })
        .await?;

    if !enabled {
        return Err(AppError::NotFound);
    }
    let (Some(s), Some(link)) = (store_opt, link_opt) else {
        return Err(AppError::NotFound);
    };
    let is_test = state.config.mode == "test";

    let render_err = |status: StatusCode, msg: &str| {
        let html = pay_links::render_link_html(
            &s.name,
            brand["logo"].as_str(),
            &link,
            is_test,
            paused,
            Some(msg),
        );
        (status, Html(html)).into_response()
    };

    if paused {
        return Ok(render_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "Payments are paused right now. Please try again later.",
        ));
    }
    if open_count >= pay_links::MAX_OPEN_INVOICES {
        return Ok(render_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many open payments right now. Please try again in a few minutes.",
        ));
    }

    let quote = if link.currency == "SATS" {
        None
    } else {
        match state.rates.quote(&link.currency) {
            Ok(q) => Some(q),
            Err(_) => {
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Bitcoin price is temporarily unavailable. Please try again in a minute.",
                ));
            }
        }
    };

    let charge = match pay_links::resolve_charge(
        &link,
        form.preset.as_deref(),
        form.amount.as_deref(),
        quote.as_ref(),
        state.config.max_invoice_sats,
    ) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => return Ok(render_err(StatusCode::BAD_REQUEST, &msg)),
        Err(AppError::Unavailable(msg)) => {
            return Ok(render_err(StatusCode::SERVICE_UNAVAILABLE, &msg));
        }
        Err(e) => return Err(e),
    };

    let note = pay_links::clean_note(&link, form.note.as_deref());
    let invoice_id = new_id("inv");

    let fresh_address = || {
        let wallet = state.wallet.clone();
        let id = invoice_id.clone();
        async move {
            tokio::task::spawn_blocking(move || wallet.receive_addresses(&id))
                .await
                .map_err(|e| AppError::Internal(format!("wallet task failed: {e}")))?
                .map_err(|e| AppError::Internal(format!("wallet unavailable: {e}")))
        }
    };
    let mut addresses = fresh_address().await?;
    for attempt in 0..2 {
        let ark = addresses.ark_address.clone();
        let taken = state
            .db
            .call(move |conn| invoice::ark_address_in_use(conn, &ark))
            .await?;
        if !taken {
            break;
        }
        if attempt == 1 {
            return Ok(render_err(
                StatusCode::SERVICE_UNAVAILABLE,
                "The wallet could not give a new payment address just now. Please try again in a moment.",
            ));
        }
        addresses = fresh_address().await?;
    }

    let mut metadata = serde_json::Map::new();
    metadata.insert(
        "pay_link_id".into(),
        serde_json::Value::String(link.id.clone()),
    );
    metadata.insert(
        "pay_link_slug".into(),
        serde_json::Value::String(link.slug.clone()),
    );
    metadata.insert(
        "pay_link_title".into(),
        serde_json::Value::String(link.title.clone()),
    );
    let return_url = link.return_url.clone().unwrap_or_else(|| {
        format!(
            "{}/pay/{}",
            state.config.public_base_url.trim_end_matches('/'),
            link.slug
        )
    });
    if crate::routes::invoices::valid_return_url(&return_url) {
        metadata.insert("return_url".into(), serde_json::Value::String(return_url));
    }
    if is_test {
        metadata.insert("test".into(), serde_json::Value::Bool(true));
    }
    if charge.fiat_currency.is_none() {
        if let Ok(q) = state.rates.quote("USD") {
            metadata.insert(
                "est_price".into(),
                serde_json::json!({
                    "currency": "USD",
                    "rate": format!("{:.2}", q.fiat_per_btc),
                    "source": q.source,
                    "at": q.quoted_at,
                }),
            );
        }
    }

    let new_invoice = NewInvoice {
        id: invoice_id.clone(),
        store_id: s.id.clone(),
        order_id: None,
        amount_sats: charge.amount_sats,
        fiat_currency: charge.fiat_currency,
        fiat_amount: charge.fiat_amount,
        rate: charge.rate,
        rate_source: charge.rate_source,
        rate_locked_at: charge.rate_locked_at,
        ark_address: addresses.ark_address,
        expires_at: now + pay_links::OPEN_SECS,
        confs_required: 1,
        metadata_json: serde_json::Value::Object(metadata).to_string(),
    };

    let store_id = s.id.clone();
    let note_for_db = note.or_else(|| Some(link.title.clone()));
    state
        .db
        .call(move |conn| {
            // Re-check open cap atomically inside the DB lock before inserting.
            if pay_links::count_open_invoices(conn, now)? >= pay_links::MAX_OPEN_INVOICES {
                return Err(AppError::TooManyRequests(
                    "Too many open payments right now. Please try again in a few minutes.".into(),
                ));
            }
            invoice::insert_with_cap(
                conn,
                &new_invoice,
                invoice::MAX_OPEN_INVOICES,
                invoice::MAX_OPEN_INVOICES_PER_STORE,
            )?;
            pay_links::finish_new_invoice(conn, &store_id, &new_invoice.id, note_for_db.as_deref())
        })
        .await?;

    let _ = issue_lightning(
        &state,
        &invoice_id,
        charge.amount_sats,
        &link.title,
        pay_links::OPEN_SECS,
    )
    .await;

    Ok(Redirect::to(&format!("/i/{invoice_id}")).into_response())
}

/// `GET /api/v1/admin/pay-links` — list payment links and feature toggle state.
pub async fn admin_list(
    State(state): State<AppState>,
    auth: OwnerAuth,
) -> Result<Json<AdminListResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let (enabled, links) = state
        .db
        .call(move |conn| {
            Ok((
                pay_links::is_enabled(conn)?,
                pay_links::list(conn, &store_id)?,
            ))
        })
        .await?;
    Ok(Json(AdminListResponse {
        enabled,
        public_base: state
            .config
            .public_base_url
            .trim_end_matches('/')
            .to_string(),
        links,
    }))
}

/// `POST /api/v1/admin/pay-links/enabled` — turn public Payment Links on or off.
pub async fn admin_set_enabled(
    State(state): State<AppState>,
    _auth: OwnerAuth,
    Json(req): Json<SetEnabledRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let enabled = req.enabled;
    state
        .db
        .call(move |conn| pay_links::set_enabled(conn, enabled))
        .await?;
    Ok(Json(serde_json::json!({ "enabled": enabled })))
}

/// `POST /api/v1/admin/pay-links` — create a new payment link.
pub async fn admin_create(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Json(req): Json<CreateLinkRequest>,
) -> Result<(StatusCode, Json<PayLink>), AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let input = CreatePayLink {
        slug: req.slug,
        title: req.title,
        description: req.description,
        currency: req.currency,
        fixed_amount: req.fixed_amount,
        presets: req.presets,
        allow_custom: req.allow_custom,
        min_sats: req.min_sats,
        max_sats: req.max_sats,
        allow_note: req.allow_note,
        return_url: req.return_url,
    };
    let created = state
        .db
        .call(move |conn| pay_links::create(conn, &store_id, input, now))
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `POST /api/v1/admin/pay-links/{id}/toggle` — pause or resume one payment link.
pub async fn admin_toggle(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<ToggleRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let active = req.active;
    let found = state
        .db
        .call(move |conn| pay_links::set_active(conn, &store_id, &id, active, now))
        .await?;
    if !found {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "active": active })))
}

/// `DELETE /api/v1/admin/pay-links/{id}` — delete a payment link (paid history stays).
pub async fn admin_delete(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let store_id = auth.store.id.clone();
    let found = state
        .db
        .call(move |conn| pay_links::delete(conn, &store_id, &id))
        .await?;
    if !found {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}
