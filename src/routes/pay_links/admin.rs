use axum::extract::{Path, Query, State};
use axum::http::{
    header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
    HeaderValue, StatusCode,
};
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::auth::OwnerAuth;
use crate::error::AppError;
use crate::pay_links::{self, CreatePayLink, PayLink};
use crate::routes::AppState;
use crate::util::now_unix;

use super::*;

/// `GET /api/v1/admin/pay-links` — list payment links and feature toggle state.
pub async fn admin_list(
    State(state): State<AppState>,
    auth: OwnerAuth,
) -> Result<Json<AdminListResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let (enabled, links, accent) = state
        .db
        .call(move |conn| {
            Ok((
                pay_links::is_enabled(conn)?,
                pay_links::list(conn, &store_id)?,
                crate::brand::accent(conn)?,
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
        accent,
    }))
}

/// `POST /api/v1/admin/pay-links/enabled` — turn public Payment Links on or off.
pub async fn admin_set_enabled(
    State(state): State<AppState>,
    _auth: OwnerAuth,
    Json(req): Json<SetEnabledRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let enabled = req.enabled;
    let img_cache = state.pay_link_image_cache.clone();
    state
        .db
        .call(move |conn| {
            pay_links::set_enabled(conn, enabled)?;
            img_cache.invalidate_all();
            Ok(())
        })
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
        shipping_amount: req.shipping_amount,
        shipping_note: req.shipping_note,
        presets: req.presets,
        allow_custom: req.allow_custom,
        min_sats: req.min_sats,
        max_sats: req.max_sats,
        allow_note: req.allow_note,
        return_url: req.return_url,
        allow_quantity: req.allow_quantity,
        max_quantity: req.max_quantity,
        stock_limit: req.stock_limit,
        closes_at: req.closes_at,
        show_in_directory: req.show_in_directory,
        hide_when_sold_out: req.hide_when_sold_out,
        sort_order: req.sort_order,
        require_contact: req.require_contact,
        kind: req.kind,
        custom_questions: req.custom_questions,
        opens_at: req.opens_at,
        allow_waitlist: req.allow_waitlist,
    };
    let created = state
        .db
        .call(move |conn| pay_links::create(conn, &store_id, input, now))
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `PATCH /api/v1/admin/pay-links/{id}` — update copy, price, flat shipping,
/// custom questions, scheduled drop, waitlist, return page, quantity, stock cap /
/// restock, close date, storefront visibility, or sort order.
pub async fn admin_update(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<UpdateLinkRequest>,
) -> Result<Json<PayLink>, AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let patch = pay_links::UpdatePayLink {
        title: req.title,
        description: req.description,
        fixed_amount: req.fixed_amount,
        shipping_amount: req.shipping_amount,
        shipping_note: req.shipping_note,
        allow_note: req.allow_note,
        return_url: req.return_url,
        allow_quantity: req.allow_quantity,
        max_quantity: req.max_quantity,
        stock_limit: req.stock_limit,
        closes_at: req.closes_at,
        show_in_directory: req.show_in_directory,
        hide_when_sold_out: req.hide_when_sold_out,
        sort_order: req.sort_order,
        require_contact: req.require_contact,
        kind: req.kind,
        custom_questions: req.custom_questions,
        opens_at: req.opens_at,
        allow_waitlist: req.allow_waitlist,
    };
    let updated = state
        .db
        .call(move |conn| pay_links::update(conn, &store_id, &id, patch, now))
        .await?;
    let Some(link) = updated else {
        return Err(AppError::NotFound);
    };
    Ok(Json(link))
}

/// `GET /api/v1/admin/pay-links/orders` — list Store item Pay Page orders
/// (unprocessed first, then processed newest first) for the owner checklist.
pub async fn admin_list_orders(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Query(q): Query<OrdersQuery>,
) -> Result<Json<AdminOrdersResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let limit = q.limit.unwrap_or(200);
    let (orders, open_count) = state
        .db
        .call(move |conn| {
            let orders = pay_links::list_orders(conn, &store_id, limit)?;
            let open_count = pay_links::count_open_orders(conn, &store_id)?;
            Ok((orders, open_count))
        })
        .await?;
    Ok(Json(AdminOrdersResponse { orders, open_count }))
}

/// `GET /api/v1/admin/pay-links/orders.csv` — export Store Pay Page fulfillment
/// orders as UTF-8 CSV (including decrypted buyer contact and notes for
/// external fulfillment). Accepts `?scope=all` (default) or `?scope=open`.
pub async fn admin_export_orders_csv(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Query(q): Query<OrdersCsvQuery>,
) -> Result<Response, AppError> {
    use axum::http::header::CONTENT_DISPOSITION;

    let (open_only, scope_label, filename) = match q.scope.as_deref().map(str::trim) {
        None | Some("") | Some("all") => (
            false,
            "all",
            "attachment; filename=\"ebp-store-orders.csv\"",
        ),
        Some("open") => (
            true,
            "open",
            "attachment; filename=\"ebp-store-orders-open.csv\"",
        ),
        Some(_) => {
            return Err(AppError::BadRequest(
                "scope must be 'all' or 'open'.".into(),
            ));
        }
    };

    let store_id = auth.store.id.clone();
    let rows = state
        .db
        .call(move |conn| {
            let rows = pay_links::load_orders_csv_rows(conn, &store_id, open_only)?;
            crate::audit::record(
                conn,
                &store_id,
                "pay_link.orders_csv_exported",
                Some(scope_label),
            )?;
            Ok(rows)
        })
        .await?;
    let store_id_for_render = auth.store.id.clone();
    let csv = tokio::task::spawn_blocking(move || {
        pay_links::render_orders_csv(&store_id_for_render, &rows)
    })
    .await
    .map_err(|e| AppError::Internal(format!("orders CSV export task failed: {e}")))?;

    Ok((
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8"),
            (CONTENT_DISPOSITION, filename),
            (CACHE_CONTROL, "no-store"),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        csv,
    )
        .into_response())
}

/// `POST /api/v1/admin/pay-links/orders/{id}/handle` — mark a Store item order
/// processed (or reopen it), optionally clearing the buyer's stored contact.
pub async fn admin_handle_order(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
    Json(req): Json<HandleOrderRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let now = now_unix();
    let handled = req.handled;
    let clear_contact = req.clear_contact;
    if clear_contact && !handled {
        return Err(AppError::BadRequest(
            "Mark the order as processed before clearing buyer contact, or clear the contact directly."
                .into(),
        ));
    }
    let (contact_cleared, open_count) = state
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            if !pay_links::set_order_handled(&tx, &store_id, &id, handled, now)? {
                return Err(AppError::NotFound);
            }
            let action = if handled {
                "pay_link.order_handled"
            } else {
                "pay_link.order_reopened"
            };
            crate::audit::record(&tx, &store_id, action, Some(&id))?;
            let mut cleared = false;
            if clear_contact {
                cleared = pay_links::clear_invoice_contact(&tx, &store_id, &id)?;
                if cleared {
                    crate::audit::record(&tx, &store_id, "invoice.contact_cleared", Some(&id))?;
                }
            }
            let open_count = pay_links::count_open_orders(&tx, &store_id)?;
            tx.commit()?;
            Ok((cleared, open_count))
        })
        .await?;
    Ok(Json(serde_json::json!({
        "handled": handled,
        "contact_cleared": contact_cleared,
        "open_count": open_count,
    })))
}

/// `GET /api/v1/admin/pay-links/{id}/waitlist` — list decrypted waitlist signups
/// for one Pay Page (owner only).
pub async fn admin_list_waitlist(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<AdminWaitlistResponse>, AppError> {
    let store_id = auth.store.id.clone();
    let entries = state
        .db
        .call(move |conn| {
            if pay_links::get_by_id(conn, &store_id, &id)?.is_none() {
                return Err(AppError::NotFound);
            }
            pay_links::list_waitlist_entries(conn, &store_id, &id)
        })
        .await?;
    let count = entries.len();
    Ok(Json(AdminWaitlistResponse { entries, count }))
}

/// `GET /api/v1/admin/pay-links/{id}/waitlist.csv` — export decrypted waitlist
/// contacts as UTF-8 CSV (owner only, audited, `Cache-Control: no-store`).
pub async fn admin_export_waitlist_csv(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    use axum::http::header::CONTENT_DISPOSITION;

    let store_id = auth.store.id.clone();
    let (slug, entries) = state
        .db
        .call(move |conn| {
            let Some(link) = pay_links::get_by_id(conn, &store_id, &id)? else {
                return Err(AppError::NotFound);
            };
            let entries = pay_links::list_waitlist_entries(conn, &store_id, &id)?;
            crate::audit::record(
                conn,
                &store_id,
                "pay_link.waitlist_csv_exported",
                Some(&link.slug),
            )?;
            Ok((link.slug, entries))
        })
        .await?;
    let csv = pay_links::render_waitlist_csv(&entries);
    let safe_slug: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let disp = format!(
        "attachment; filename=\"ebp-waitlist-{}.csv\"",
        if safe_slug.is_empty() {
            "item"
        } else {
            &safe_slug
        }
    );
    Ok((
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                CONTENT_DISPOSITION,
                HeaderValue::from_str(&disp).unwrap_or_else(|_| {
                    HeaderValue::from_static("attachment; filename=\"ebp-waitlist.csv\"")
                }),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        ],
        csv,
    )
        .into_response())
}

/// `DELETE /api/v1/admin/pay-links/{id}/waitlist` — clear all waitlist signups
/// for one Pay Page after notifying interested buyers (owner only, audited).
pub async fn admin_clear_waitlist(
    State(state): State<AppState>,
    auth: OwnerAuth,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let store_id = auth.store.id.clone();
    let removed = state
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            let Some(link) = pay_links::get_by_id(&tx, &store_id, &id)? else {
                return Err(AppError::NotFound);
            };
            let removed = pay_links::clear_waitlist(&tx, &store_id, &id)?;
            crate::audit::record(
                &tx,
                &store_id,
                "pay_link.waitlist_cleared",
                Some(&link.slug),
            )?;
            tx.commit()?;
            Ok(removed)
        })
        .await?;
    Ok(Json(serde_json::json!({ "removed": removed })))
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
    let img_cache = state.pay_link_image_cache.clone();
    let found = state
        .db
        .call(move |conn| {
            let ok = pay_links::set_active(conn, &store_id, &id, active, now)?;
            if ok {
                img_cache.invalidate_all();
            }
            Ok(ok)
        })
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
    let img_cache = state.pay_link_image_cache.clone();
    let found = state
        .db
        .call(move |conn| {
            let ok = pay_links::delete(conn, &store_id, &id)?;
            if ok {
                img_cache.invalidate_all();
            }
            Ok(ok)
        })
        .await?;
    if !found {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}
