use std::collections::HashMap;

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;

use crate::error::AppError;
use crate::invoice::{self, NewInvoice};
use crate::pay_links::{self, PayLink};
use crate::routes::AppState;
use crate::store;
use crate::util::{new_id, now_unix};

use super::*;

fn parse_cart_spec_lenient(raw: &str) -> (Vec<pay_links::CartItemInput>, bool) {
    if let Ok(parsed) = pay_links::parse_cart_spec(raw) {
        return (parsed, false);
    }
    let mut out: Vec<pay_links::CartItemInput> = Vec::new();
    let mut idx_by_slug: HashMap<String, usize> = HashMap::new();
    let mut total_units: u32 = 0;
    let mut skipped = false;

    for part in raw.trim().split(',').take(64) {
        let seg = part.trim();
        if seg.is_empty() {
            continue;
        }
        let (raw_slug, raw_qty) = match seg.split_once(':') {
            Some((s, q)) => (s.trim(), q.trim()),
            None => (seg, "1"),
        };
        let Ok(slug) = pay_links::validate_slug(raw_slug) else {
            skipped = true;
            continue;
        };
        let Some(qty) = (!raw_qty.is_empty() && raw_qty.bytes().all(|b| b.is_ascii_digit()))
            .then(|| raw_qty.parse::<u32>().ok())
            .flatten()
            .filter(|q| (1..=pay_links::MAX_QUANTITY_HARD_CAP).contains(q))
        else {
            skipped = true;
            continue;
        };
        let avail = pay_links::MAX_CART_TOTAL_UNITS.saturating_sub(total_units);
        if avail == 0 {
            skipped = true;
            continue;
        }
        let add = qty.min(avail);
        if add < qty {
            skipped = true;
        }
        if let Some(&pos) = idx_by_slug.get(&slug) {
            let next = out[pos]
                .quantity
                .saturating_add(add)
                .min(pay_links::MAX_QUANTITY_HARD_CAP);
            let actual_add = next.saturating_sub(out[pos].quantity);
            if actual_add < add {
                skipped = true;
            }
            out[pos].quantity = next;
            total_units = total_units.saturating_add(actual_add);
        } else if out.len() < pay_links::MAX_CART_ITEMS {
            idx_by_slug.insert(slug.clone(), out.len());
            out.push(pay_links::CartItemInput {
                slug,
                quantity: add,
            });
            total_units = total_units.saturating_add(add);
        } else {
            skipped = true;
        }
    }
    (out, skipped)
}

pub(super) struct EvaluatedCart {
    pub(super) review_items: Vec<pay_links::CartReviewItem>,
    pub(super) notices: Vec<String>,
    pub(super) strict_error: Option<(StatusCode, String)>,
    pub(super) open_scope_count: i64,
}

pub(super) fn evaluate_cart_inputs(
    conn: &rusqlite::Connection,
    store_id: &str,
    inputs: &[pay_links::CartItemInput],
    now: i64,
    server_max_sats: i64,
) -> Result<EvaluatedCart, AppError> {
    let mut review_items: Vec<pay_links::CartReviewItem> = Vec::with_capacity(inputs.len());
    let mut notices: Vec<String> = Vec::new();
    let mut strict_error: Option<(StatusCode, String)> = None;
    let mut cart_currency: Option<String> = None;
    let mut running_units: u32 = 0;

    let all_slugs: Vec<String> = inputs.iter().map(|i| i.slug.clone()).collect();
    let links_by_slug = pay_links::get_by_slugs(conn, store_id, &all_slugs)?;

    for inp in inputs {
        let Some(link) = links_by_slug.get(&inp.slug).cloned() else {
            notices.push(format!(
                "An item in your cart ({}) is no longer available and was removed.",
                inp.slug
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::CONFLICT,
                    "One or more items in your cart are no longer available. Review your updated cart below."
                        .to_string(),
                )
            });
            continue;
        };
        if !link.active {
            notices.push(format!(
                "{} is paused right now and was removed from your cart.",
                link.title
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::CONFLICT,
                    "Your cart changed while you were checking out — review the updated items below."
                        .to_string(),
                )
            });
            continue;
        }
        if !link.show_in_directory {
            notices.push(format!(
                "{} must be paid on its own page and was removed from your cart.",
                link.title
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("{} must be paid on its own page.", link.title),
                )
            });
            continue;
        }
        let Some(ref fixed) = link.fixed_amount else {
            notices.push(format!(
                "{} does not have a fixed price — please pay for it on its own page.",
                link.title
            ));
            strict_error.get_or_insert_with(|| {
                (
                    StatusCode::BAD_REQUEST,
                    format!(
                        "{} does not have a fixed price and must be paid on its own page.",
                        link.title
                    ),
                )
            });
            continue;
        };
        match pay_links::availability(&link, now) {
            pay_links::LinkAvailability::Closed => {
                notices.push(format!(
                    "{} is closed and was removed from your cart.",
                    link.title
                ));
                strict_error.get_or_insert_with(|| {
                    (
                        StatusCode::CONFLICT,
                        "Your cart changed while you were checking out — review the updated items below."
                            .to_string(),
                    )
                });
                continue;
            }
            pay_links::LinkAvailability::Scheduled { opens_at } => {
                notices.push(format!(
                    "{} opens on {} and was removed from your cart.",
                    link.title,
                    pay_links::format_utc_timestamp(opens_at)
                ));
                strict_error.get_or_insert_with(|| {
                    (
                        StatusCode::CONFLICT,
                        "Your cart changed while you were checking out — review the updated items below."
                            .to_string(),
                    )
                });
                continue;
            }
            pay_links::LinkAvailability::SoldOut => {
                notices.push(format!(
                    "{} is sold out and was removed from your cart.",
                    link.title
                ));
                strict_error.get_or_insert_with(|| {
                    (
                        StatusCode::CONFLICT,
                        "Your cart changed while you were checking out — review the updated items below."
                            .to_string(),
                    )
                });
                continue;
            }
            pay_links::LinkAvailability::Available { remaining } => {
                if let Some(cur) = cart_currency
                    .as_deref()
                    .filter(|c| !c.eq_ignore_ascii_case(&link.currency))
                {
                    notices.push(format!(
                        "{} is priced in {} and cannot be combined with {} items. Pay for it separately.",
                        link.title, link.currency, cur
                    ));
                    strict_error.get_or_insert_with(|| {
                        (
                            StatusCode::BAD_REQUEST,
                            "All items in a cart must use the same currency. Please pay for items in other currencies separately."
                                .to_string(),
                        )
                    });
                    continue;
                }
                let max_qty =
                    pay_links::effective_cart_max_quantity(&link, now, Some(server_max_sats));
                if max_qty == 0 {
                    notices.push(format!(
                        "{} is currently unavailable and was removed from your cart.",
                        link.title
                    ));
                    strict_error.get_or_insert_with(|| {
                        (
                            StatusCode::CONFLICT,
                            "Your cart changed while you were checking out — review the updated items below."
                                .to_string(),
                        )
                    });
                    continue;
                }
                let budget = pay_links::MAX_CART_TOTAL_UNITS.saturating_sub(running_units);
                if budget == 0 {
                    notices.push(format!(
                        "Cart is limited to {} total units; {} was removed.",
                        pay_links::MAX_CART_TOTAL_UNITS,
                        link.title
                    ));
                    strict_error.get_or_insert_with(|| {
                        (
                            StatusCode::BAD_REQUEST,
                            format!(
                                "Cart is limited to {} total units per checkout.",
                                pay_links::MAX_CART_TOTAL_UNITS
                            ),
                        )
                    });
                    continue;
                }
                let eff_cap = max_qty.min(budget);
                let final_qty = inp.quantity.clamp(1, eff_cap);
                if final_qty < inp.quantity {
                    let stock_clamped =
                        link.allow_quantity && remaining.is_some_and(|r| i64::from(final_qty) == r);
                    if !link.allow_quantity {
                        notices.push(format!(
                            "{} is limited to 1 per order (adjusted to 1).",
                            link.title
                        ));
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                format!("{} is limited to 1 per order.", link.title),
                            )
                        });
                    } else if stock_clamped {
                        let rem = remaining.unwrap_or(i64::from(final_qty));
                        notices.push(if rem == 1 {
                            format!(
                                "Quantity for {} was adjusted to 1 (only 1 left).",
                                link.title
                            )
                        } else {
                            format!(
                                "Quantity for {} was adjusted to {final_qty} (only {rem} left).",
                                link.title
                            )
                        });
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::CONFLICT,
                                format!(
                                    "Only {rem} left in stock for {}. Review your updated cart below.",
                                    link.title
                                ),
                            )
                        });
                    } else if budget < max_qty {
                        notices.push(format!(
                            "Quantity for {} was adjusted to {final_qty} (cart is limited to {} total units).",
                            link.title,
                            pay_links::MAX_CART_TOTAL_UNITS
                        ));
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                format!(
                                    "Cart is limited to {} total units per checkout.",
                                    pay_links::MAX_CART_TOTAL_UNITS
                                ),
                            )
                        });
                    } else {
                        notices.push(format!(
                            "Quantity for {} was adjusted to {final_qty}.",
                            link.title
                        ));
                        strict_error.get_or_insert_with(|| {
                            (
                                StatusCode::BAD_REQUEST,
                                if max_qty == 1 {
                                    format!("{} is limited to 1 per order.", link.title)
                                } else {
                                    format!(
                                        "{} allows a quantity between 1 and {max_qty}.",
                                        link.title
                                    )
                                },
                            )
                        });
                    }
                }
                let (clean_str, _) =
                    pay_links::validate_amount_for_currency(fixed, &link.currency)?;
                let unit_minor = pay_links::amount_to_minor_units(&link.currency, &clean_str)?;
                let line_minor = unit_minor.saturating_mul(i128::from(final_qty));
                let unit_display = pay_links::format_minor_display(&link.currency, unit_minor);
                let line_total_display =
                    pay_links::format_minor_display(&link.currency, line_minor);
                let shipping_minor = pay_links::shipping_minor_for_link(&link)?;
                let shipping_display = if shipping_minor > 0 {
                    Some(pay_links::format_minor_display(
                        &link.currency,
                        shipping_minor,
                    ))
                } else {
                    None
                };
                cart_currency.get_or_insert_with(|| link.currency.clone());
                running_units = running_units.saturating_add(final_qty);
                review_items.push(pay_links::CartReviewItem {
                    link,
                    quantity: final_qty,
                    max_quantity: max_qty,
                    unit_display,
                    line_total_display,
                    unit_minor: i64::try_from(unit_minor).unwrap_or(i64::MAX),
                    shipping_minor: i64::try_from(shipping_minor).unwrap_or(i64::MAX),
                    shipping_display,
                });
            }
        }
    }

    let open_scope_count = match review_items.len() {
        0 => 0,
        1 => pay_links::count_open_invoices_for_link(conn, &review_items[0].link.id, now)?,
        _ => pay_links::count_open_cart_invoices(conn, now)?,
    };

    Ok(EvaluatedCart {
        review_items,
        notices,
        strict_error,
        open_scope_count,
    })
}

/// `GET /pay/cart` — stateless SSR review & checkout page for a multi-item storefront cart.
/// Reads `?i=slug1:2,slug2:1` (or lets `pay-cart.js` hydrate from `sessionStorage`).
pub async fn public_cart_get(
    State(state): State<AppState>,
    Query(query): Query<CartQuery>,
    headers: HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    let now = now_unix();
    let raw_spec = query.i.unwrap_or_default();
    let had_query_items = !raw_spec.trim().is_empty();
    let (parsed_inputs, skipped_invalid) = parse_cart_spec_lenient(&raw_spec);
    let max_sats = state.config.max_invoice_sats;

    let (enabled, store_opt, brand, paused, open_count, eval) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    serde_json::Value::Null,
                    false,
                    0,
                    EvaluatedCart {
                        review_items: Vec::new(),
                        notices: Vec::new(),
                        strict_error: None,
                        open_scope_count: 0,
                    },
                ));
            }
            let Some(s) = store::first(conn)? else {
                return Ok((
                    true,
                    None,
                    serde_json::Value::Null,
                    false,
                    0,
                    EvaluatedCart {
                        review_items: Vec::new(),
                        notices: Vec::new(),
                        strict_error: None,
                        open_scope_count: 0,
                    },
                ));
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let open_count = pay_links::count_open_invoices(conn, now)?;
            let mut eval = evaluate_cart_inputs(conn, &s.id, &parsed_inputs, now, max_sats)?;
            if skipped_invalid {
                eval.notices.insert(
                    0,
                    "Some items in that cart link were invalid and were skipped.".into(),
                );
            }
            Ok((true, Some(s), brand, paused, open_count, eval))
        })
        .await?;

    if !enabled {
        return Ok(notice_disabled(is_test, true));
    }
    let Some(s) = store_opt else {
        return Ok(notice_not_ready(is_test, true));
    };

    let challenge = if !paused
        && !eval.review_items.is_empty()
        && !is_plain_http_lan(&state.config, &headers, &ip)
    {
        state
            .pow
            .difficulty_for_link(&ip, open_count, eval.open_scope_count, now)
            .map(|bits| crate::pow::issue_for_client("cart", &ip, now, bits))
    } else {
        None
    };

    let html = pay_links::render_cart_html(
        &s.name,
        brand["logo"].as_str(),
        &eval.review_items,
        &eval.notices,
        pay_links::RenderCartOpts {
            is_test_mode: is_test,
            paused,
            error_msg: None,
            pow: challenge.as_ref(),
            had_query_items,
            ..Default::default()
        },
    );
    Ok(html_no_store_response(StatusCode::OK, html))
}

/// `POST /pay/cart` — validate all cart items in Rust, create one combined
/// single-use Bitcoin invoice with immutable line items, and redirect (`303 See Other`)
/// to `/i/{invoice_id}`.
pub async fn public_cart_submit(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let form = parse_cart_submit_pairs(pairs);
    let is_test = state.config.mode == "test";
    if is_cross_site_post(&headers, &state.config.public_base_url) {
        return Ok(cross_site_forbidden_response("/pay/cart", is_test));
    }
    let now = now_unix();
    let max_sats = state.config.max_invoice_sats;
    let candidate_ip_open = state.pow.candidate_open_invoice_ids(&ip, now);
    let candidate_ip_open_db = candidate_ip_open.clone();

    let strict_parsed = pay_links::parse_cart_spec(&form.items);
    let (lenient_inputs, _) = match &strict_parsed {
        Ok(items) => (items.clone(), false),
        Err(_) => parse_cart_spec_lenient(&form.items),
    };
    let inputs_for_db = lenient_inputs.clone();

    let (enabled, store_opt, brand, paused, open_count, eval, still_open_for_ip, oldest_open_exp) =
        state
            .db
            .call(move |conn| {
                let enabled = pay_links::is_enabled(conn)?;
                if !enabled {
                    return Ok((
                        false,
                        None,
                        serde_json::Value::Null,
                        false,
                        0,
                        EvaluatedCart {
                            review_items: Vec::new(),
                            notices: Vec::new(),
                            strict_error: None,
                            open_scope_count: 0,
                        },
                        Vec::new(),
                        None,
                    ));
                }
                let Some(s) = store::first(conn)? else {
                    return Ok((
                        true,
                        None,
                        serde_json::Value::Null,
                        false,
                        0,
                        EvaluatedCart {
                            review_items: Vec::new(),
                            notices: Vec::new(),
                            strict_error: None,
                            open_scope_count: 0,
                        },
                        Vec::new(),
                        None,
                    ));
                };
                let brand = crate::brand::view(conn)?;
                let paused = crate::shopkey::is_paused(conn)?;
                let open_count = pay_links::count_open_invoices(conn, now)?;
                let eval = evaluate_cart_inputs(conn, &s.id, &inputs_for_db, now, max_sats)?;
                let still_open_for_ip =
                    pay_links::filter_still_open_invoice_ids(conn, &candidate_ip_open_db, now)?;
                let oldest_open_exp =
                    if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP {
                        pay_links::oldest_open_invoice_expires_at(conn, &still_open_for_ip, now)?
                    } else {
                        None
                    };
                Ok((
                    true,
                    Some(s),
                    brand,
                    paused,
                    open_count,
                    eval,
                    still_open_for_ip,
                    oldest_open_exp,
                ))
            })
            .await?;
    if enabled && store_opt.is_some() {
        state
            .pow
            .reconcile_open_invoice_ids(&ip, &candidate_ip_open, &still_open_for_ip, now);
    }

    if !enabled {
        return Ok(notice_disabled(is_test, true));
    }
    let Some(s) = store_opt else {
        return Ok(notice_not_ready(is_test, true));
    };

    let plain_lan = is_plain_http_lan(&state.config, &headers, &ip);

    let render_cart_err_opts = |items: &[pay_links::CartReviewItem],
                                notices: &[String],
                                status: StatusCode,
                                msg: Option<&str>,
                                override_paused: bool,
                                open_scope: i64,
                                open_limit_hit: bool| {
        let eval_now = now_unix();
        let eff_paused = paused || override_paused;
        let challenge = if !eff_paused && !items.is_empty() && !plain_lan {
            state
                .pow
                .difficulty_for_link(&ip, open_count, open_scope, eval_now)
                .map(|bits| crate::pow::issue_for_client("cart", &ip, eval_now, bits))
        } else {
            None
        };
        let html = pay_links::render_cart_html(
            &s.name,
            brand["logo"].as_str(),
            items,
            notices,
            pay_links::RenderCartOpts {
                is_test_mode: is_test,
                paused: eff_paused,
                error_msg: msg,
                pow: challenge.as_ref(),
                contact_email: form.contact_email.as_deref(),
                contact_handle: form.contact_handle.as_deref(),
                note: form.note.as_deref(),
                answers: Some(&form.answers),
                had_query_items: true,
                open_limit_hit,
            },
        );
        let mut resp = html_no_store_response(status, html);
        if status == StatusCode::TOO_MANY_REQUESTS {
            resp.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                HeaderValue::from_static("60"),
            );
        }
        resp
    };
    let render_cart_err_with_scope = |items: &[pay_links::CartReviewItem],
                                      notices: &[String],
                                      status: StatusCode,
                                      msg: Option<&str>,
                                      override_paused: bool,
                                      open_scope: i64| {
        render_cart_err_opts(
            items,
            notices,
            status,
            msg,
            override_paused,
            open_scope,
            false,
        )
    };
    let render_cart_err = |items: &[pay_links::CartReviewItem],
                           notices: &[String],
                           status: StatusCode,
                           msg: Option<&str>,
                           override_paused: bool| {
        render_cart_err_with_scope(
            items,
            notices,
            status,
            msg,
            override_paused,
            eval.open_scope_count,
        )
    };

    if paused {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::SERVICE_UNAVAILABLE,
            None,
            true,
        ));
    }

    let parsed_inputs = match strict_parsed {
        Ok(items) => items,
        Err(AppError::BadRequest(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::BAD_REQUEST,
                Some(&msg),
                false,
            ));
        }
        Err(e) => return Err(e),
    };
    if parsed_inputs.is_empty() {
        return Ok(render_cart_err(
            &[],
            &[],
            StatusCode::BAD_REQUEST,
            Some("Your cart is empty."),
            false,
        ));
    }
    if eval.review_items.is_empty() {
        let status = eval
            .strict_error
            .as_ref()
            .map(|(st, _)| *st)
            .unwrap_or(StatusCode::CONFLICT);
        return Ok(render_cart_err(
            &[],
            &eval.notices,
            status,
            Some("The items in your cart are no longer available."),
            false,
        ));
    }
    if let Some((status, msg)) = &eval.strict_error {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            *status,
            Some(msg),
            false,
        ));
    }
    if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP {
        let msg = open_limit_message(oldest_open_exp, now);
        return Ok(render_cart_err_opts(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some(&msg),
            false,
            eval.open_scope_count,
            true,
        ));
    }
    if open_count >= pay_links::MAX_OPEN_INVOICES {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some("Too many open payments right now. Please try again in a few minutes."),
            false,
        ));
    }
    if eval.review_items.len() > 1 {
        if eval.open_scope_count >= pay_links::MAX_OPEN_CART_INVOICES {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::TOO_MANY_REQUESTS,
                Some("Too many open cart checkouts right now. Please try again in a few minutes."),
                false,
            ));
        }
    } else if eval.open_scope_count >= pay_links::MAX_OPEN_INVOICES_PER_LINK {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::TOO_MANY_REQUESTS,
            Some("This payment page has too many open payments right now. Please try again in a few minutes."),
            false,
        ));
    }

    let any_require_contact = eval.review_items.iter().any(|it| it.link.require_contact);
    let buyer_contact = match pay_links::validate_buyer_contact(
        any_require_contact,
        form.contact_email.as_deref(),
        form.contact_handle.as_deref(),
    ) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::BAD_REQUEST,
                Some(&msg),
                false,
            ));
        }
        Err(e) => return Err(e),
    };
    for it in &eval.review_items {
        if let Some(submitted_ver) = form.q_vers.get(&it.link.slug) {
            let expected_ver = pay_links::questions_fingerprint(&it.link.custom_questions);
            if submitted_ver.trim() != expected_ver {
                let msg = if it.link.custom_questions.is_empty() {
                    format!(
                        "The checkout questions for {} were removed — please review your cart below and try again.",
                        it.link.title
                    )
                } else {
                    format!(
                        "The checkout questions for {} were updated — please review and answer them below.",
                        it.link.title
                    )
                };
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::CONFLICT,
                    Some(&msg),
                    false,
                ));
            }
        }
        if let Err(err) = pay_links::validate_question_answers(&it.link, &form.answers, true) {
            match err {
                AppError::BadRequest(msg) => {
                    return Ok(render_cart_err(
                        &eval.review_items,
                        &eval.notices,
                        StatusCode::BAD_REQUEST,
                        Some(&msg),
                        false,
                    ));
                }
                other => return Err(other),
            }
        }
    }

    let cart_currency = eval.review_items[0].link.currency.clone();
    let quote = if cart_currency == "SATS" {
        None
    } else {
        match state.rates.quote(&cart_currency) {
            Ok(q) => Some(q),
            Err(_) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("Bitcoin price is temporarily unavailable. Please try again in a minute."),
                    false,
                ));
            }
        }
    };

    let charge_pairs: Vec<(&PayLink, u32)> = eval
        .review_items
        .iter()
        .map(|it| (&it.link, it.quantity))
        .collect();
    let charge = match pay_links::resolve_cart_charge(&charge_pairs, quote.as_ref(), max_sats) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::BAD_REQUEST,
                Some(&msg),
                false,
            ));
        }
        Err(AppError::Unavailable(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::SERVICE_UNAVAILABLE,
                Some(&msg),
                false,
            ));
        }
        Err(e) => return Err(e),
    };

    let (_slot, in_flight_guard) = match claim_create_gate(
        &state,
        plain_lan,
        "cart",
        &ip,
        still_open_for_ip.len(),
        oldest_open_exp,
        open_count,
        eval.open_scope_count,
        form.pow_challenge.as_deref(),
        form.pow_nonce.as_deref(),
        now,
    )
    .await
    {
        Ok(g) => g,
        Err(CreateGateErr::Busy(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::SERVICE_UNAVAILABLE,
                Some(msg),
                false,
            ));
        }
        Err(CreateGateErr::OpenLimit(msg)) => {
            return Ok(render_cart_err_opts(
                &eval.review_items,
                &eval.notices,
                StatusCode::TOO_MANY_REQUESTS,
                Some(&msg),
                false,
                eval.open_scope_count,
                true,
            ));
        }
        Err(CreateGateErr::Pow(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::BAD_REQUEST,
                Some(msg),
                false,
            ));
        }
        Err(CreateGateErr::GlobalRate(msg)) => {
            return Ok(render_cart_err(
                &eval.review_items,
                &eval.notices,
                StatusCode::TOO_MANY_REQUESTS,
                Some(msg),
                false,
            ));
        }
    };

    let invoice_id = new_id("inv");
    let est_price_meta = est_usd_price_meta(&state, charge.fiat_currency.is_none());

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

    #[derive(Clone)]
    struct ExpectedCartItem {
        link_id: String,
        fixed_amount: String,
        shipping_amount: Option<String>,
        currency: String,
        quantity: u32,
        custom_questions: Vec<pay_links::CustomQuestion>,
    }

    // Snapshot expected per-item pricing, shipping, quantity, and questions
    // so the atomic SQLite transaction aborts with 409 if any item's price,
    // flat shipping, questions, availability, or policy changed between quote
    // and insert (TOCTOU guard).
    let expected_specs: Vec<ExpectedCartItem> = eval
        .review_items
        .iter()
        .map(|it| ExpectedCartItem {
            link_id: it.link.id.clone(),
            fixed_amount: it.link.fixed_amount.clone().unwrap_or_default(),
            shipping_amount: it.link.shipping_amount.clone(),
            currency: it.link.currency.clone(),
            quantity: it.quantity,
            custom_questions: it.link.custom_questions.clone(),
        })
        .collect();

    enum CartInsertOutcome {
        Created {
            label: String,
            ark_address: String,
            expires_at: i64,
        },
        AddressInUse,
        Disabled,
        GlobalPaused,
        ContactRequired(Vec<pay_links::CartReviewItem>, Vec<String>, i64),
        PriceChanged(Vec<pay_links::CartReviewItem>, Vec<String>, i64),
        CartChanged(String, Vec<pay_links::CartReviewItem>, Vec<String>, i64),
    }

    let mut created: Option<(String, String, i64)> = None;
    let public_base_trimmed = state
        .config
        .public_base_url
        .trim_end_matches('/')
        .to_string();

    for attempt in 0..2 {
        let addresses = match fresh_address().await {
            Ok(a) => a,
            Err(err) => {
                tracing::warn!(error = %err, "pay_links cart: wallet unavailable while creating invoice");
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("The wallet is temporarily unavailable. Please try again in a moment."),
                    false,
                ));
            }
        };
        let mut new_invoice = NewInvoice {
            id: invoice_id.clone(),
            store_id: s.id.clone(),
            order_id: None,
            amount_sats: charge.amount_sats,
            fiat_currency: charge.fiat_currency.clone(),
            fiat_amount: charge.fiat_amount.clone(),
            rate: charge.rate.clone(),
            rate_source: charge.rate_source.clone(),
            rate_locked_at: charge.rate_locked_at,
            ark_address: addresses.ark_address,
            // Stamped from `tx_now` inside the insert transaction right before commit.
            expires_at: 0,
            confs_required: 1,
            metadata_json: "{}".to_string(),
        };
        let store_id = s.id.clone();
        let raw_note_for_tx = form.note.clone();
        let raw_answers_for_tx = form.answers.clone();
        let contact_for_tx = buyer_contact.clone();
        let est_price_for_tx = est_price_meta.clone();
        let public_base_for_tx = public_base_trimmed.clone();
        let expected_for_tx = expected_specs.clone();
        let parsed_for_tx = parsed_inputs.clone();
        let stored_template = charge.items.clone();
        let shipping_amount_for_tx = charge.shipping_amount.clone();

        let res = state
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let tx_now = now_unix();
                if !pay_links::is_enabled(&tx)? {
                    return Ok(CartInsertOutcome::Disabled);
                }
                if crate::shopkey::is_paused(&tx)? {
                    return Ok(CartInsertOutcome::GlobalPaused);
                }

                let mut fresh_links: Vec<(PayLink, u32)> = Vec::with_capacity(expected_for_tx.len());
                let mut fresh_answers: Vec<pay_links::QuestionAnswer> = Vec::new();
                let mut any_fresh_contact = false;
                let mut any_fresh_note = false;
                let mut any_fresh_store = expected_for_tx.len() > 1;

                let expected_ids: Vec<&str> =
                    expected_for_tx.iter().map(|e| e.link_id.as_str()).collect();
                let mut fresh_by_id = pay_links::get_by_ids(&tx, &store_id, &expected_ids)?;

                for exp in &expected_for_tx {
                    let Some(fresh) = fresh_by_id.remove(&exp.link_id) else {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            "One or more items in your cart are no longer available. Review your updated cart below."
                                .to_string(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    };
                    if !fresh.active || !fresh.show_in_directory {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            "Your cart changed while you were checking out — review the updated items below."
                                .to_string(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    if fresh.fixed_amount.as_deref() != Some(exp.fixed_amount.as_str())
                        || fresh.shipping_amount != exp.shipping_amount
                        || !fresh.currency.eq_ignore_ascii_case(&exp.currency)
                    {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::PriceChanged(
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    let qty_allowed = exp.quantity == 1
                        || (fresh.allow_quantity
                            && exp.quantity
                                <= fresh
                                    .max_quantity
                                    .clamp(1, pay_links::MAX_QUANTITY_HARD_CAP));
                    if !qty_allowed {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            "Quantity limits changed while you were checking out — review your updated cart below."
                                .to_string(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    if let Err(err) = pay_links::check_availability(&fresh, exp.quantity, tx_now) {
                        let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                        return Ok(CartInsertOutcome::CartChanged(
                            err.message(),
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    if fresh.custom_questions != exp.custom_questions {
                        let updated = evaluate_cart_inputs(
                            &tx,
                            &store_id,
                            &parsed_for_tx,
                            tx_now,
                            max_sats,
                        )?;
                        let msg = if fresh.custom_questions.is_empty() {
                            format!(
                                "The checkout questions for {} were removed while you were checking out — please review your cart below and try again.",
                                fresh.title
                            )
                        } else {
                            format!(
                                "The checkout questions for {} were updated while you were checking out — please review and answer them below.",
                                fresh.title
                            )
                        };
                        return Ok(CartInsertOutcome::CartChanged(
                            msg,
                            updated.review_items,
                            updated.notices,
                            updated.open_scope_count,
                        ));
                    }
                    match pay_links::validate_question_answers(&fresh, &raw_answers_for_tx, true) {
                        Ok(mut item_answers) => fresh_answers.append(&mut item_answers),
                        Err(AppError::BadRequest(msg)) => {
                            let updated = evaluate_cart_inputs(
                                &tx,
                                &store_id,
                                &parsed_for_tx,
                                tx_now,
                                max_sats,
                            )?;
                            return Ok(CartInsertOutcome::CartChanged(
                                msg,
                                updated.review_items,
                                updated.notices,
                                updated.open_scope_count,
                            ));
                        }
                        Err(e) => return Err(e),
                    }
                    any_fresh_contact |= fresh.require_contact;
                    any_fresh_note |= fresh.allow_note;
                    any_fresh_store |= fresh.is_store_item();
                    fresh_links.push((fresh, exp.quantity));
                }

                if any_fresh_contact && contact_for_tx.is_none() {
                    let updated = evaluate_cart_inputs(&tx, &store_id, &parsed_for_tx, tx_now, max_sats)?;
                    return Ok(CartInsertOutcome::ContactRequired(
                        updated.review_items,
                        updated.notices,
                        updated.open_scope_count,
                    ));
                }
                if pay_links::count_open_invoices(&tx, tx_now)? >= pay_links::MAX_OPEN_INVOICES {
                    return Err(AppError::TooManyRequests(
                        "Too many open payments right now. Please try again in a few minutes."
                            .into(),
                    ));
                }
                if fresh_links.len() > 1 {
                    if pay_links::count_open_cart_invoices(&tx, tx_now)?
                        >= pay_links::MAX_OPEN_CART_INVOICES
                    {
                        return Err(AppError::TooManyRequests(
                            "Too many open cart checkouts right now. Please try again in a few minutes."
                                .into(),
                        ));
                    }
                } else if let Some((only, _)) = fresh_links.first() {
                    if pay_links::count_open_invoices_for_link(&tx, &only.id, tx_now)?
                        >= pay_links::MAX_OPEN_INVOICES_PER_LINK
                    {
                        return Err(AppError::TooManyRequests(
                            "This payment page has too many open payments right now. Please try again in a few minutes."
                                .into(),
                        ));
                    }
                }
                if invoice::ark_address_in_use(&tx, &new_invoice.ark_address)? {
                    return Ok(CartInsertOutcome::AddressInUse);
                }

                // Refresh line-item titles/slugs from freshly locked PayLinks.
                let mut stored_items = stored_template;
                for (item, (fresh, _)) in stored_items.iter_mut().zip(fresh_links.iter()) {
                    item.title = fresh.title.clone();
                    item.slug = fresh.slug.clone();
                }

                let mut metadata = serde_json::Map::new();
                metadata.insert("pay_link_cart".into(), serde_json::Value::Bool(true));

                let default_label = if fresh_links.len() == 1 {
                    let (ref only, qty) = fresh_links[0];
                    metadata.insert(
                        "pay_link_id".into(),
                        serde_json::Value::String(only.id.clone()),
                    );
                    metadata.insert(
                        "pay_link_slug".into(),
                        serde_json::Value::String(only.slug.clone()),
                    );
                    metadata.insert(
                        "pay_link_title".into(),
                        serde_json::Value::String(only.title.clone()),
                    );
                    metadata.insert(
                        "pay_link_qty".into(),
                        serde_json::Value::Number(serde_json::Number::from(qty)),
                    );
                    if qty > 1 {
                        format!("{} × {qty}", only.title)
                    } else {
                        only.title.clone()
                    }
                } else {
                    let summary = pay_links::format_cart_summary(&stored_items);
                    metadata.insert(
                        "pay_link_title".into(),
                        serde_json::Value::String(summary.clone()),
                    );
                    // Keep pay_link_qty = 1 so legacy single-item display consumers never
                    // double-multiply the already itemized summary label.
                    metadata.insert(
                        "pay_link_qty".into(),
                        serde_json::Value::Number(serde_json::Number::from(1u64)),
                    );
                    summary
                };

                if let (Some(ref ship_amt), Some((first_fresh, _))) =
                    (&shipping_amount_for_tx, fresh_links.first())
                {
                    metadata.insert(
                        "pay_link_shipping_amount".into(),
                        serde_json::Value::String(ship_amt.clone()),
                    );
                    metadata.insert(
                        "pay_link_shipping_currency".into(),
                        serde_json::Value::String(first_fresh.currency.clone()),
                    );
                }
                if !fresh_answers.is_empty() {
                    if let Ok(val) = serde_json::to_value(&fresh_answers) {
                        metadata.insert("pay_link_answers".into(), val);
                    }
                }

                if any_fresh_store {
                    metadata.insert("pay_link_track_order".into(), serde_json::Value::Bool(true));
                }
                if any_fresh_contact && contact_for_tx.is_some() {
                    metadata.insert("pay_link_had_contact".into(), serde_json::Value::Bool(true));
                }

                // Use a custom return URL only when every item in the cart shares the
                // exact same custom return URL; otherwise return cleanly to `/pay`.
                let shared_custom_return: Option<String> = fresh_links
                    .first()
                    .and_then(|(first, _)| first.return_url.as_ref())
                    .filter(|first_url| {
                        fresh_links
                            .iter()
                            .all(|(l, _)| l.return_url.as_deref() == Some(first_url.as_str()))
                    })
                    .cloned();
                let has_custom_return = shared_custom_return.is_some();
                let ret_url = shared_custom_return
                    .unwrap_or_else(|| format!("{public_base_for_tx}/pay"));
                if crate::routes::invoices::valid_return_url(&ret_url) {
                    metadata.insert("return_url".into(), serde_json::Value::String(ret_url));
                    metadata.insert(
                        "pay_link_custom_return".into(),
                        serde_json::Value::Bool(has_custom_return),
                    );
                }
                if is_test {
                    metadata.insert("test".into(), serde_json::Value::Bool(true));
                }
                if let Some(ep) = est_price_for_tx {
                    metadata.insert("est_price".into(), ep);
                }
                new_invoice.metadata_json = serde_json::Value::Object(metadata).to_string();

                let note_for_db =
                    pay_links::clean_cart_note(any_fresh_note, raw_note_for_tx.as_deref())
                        .or_else(|| Some(default_label.clone()));

                new_invoice.expires_at = tx_now + pay_links::OPEN_SECS;
                invoice::insert_with_cap(
                    &tx,
                    &new_invoice,
                    invoice::MAX_OPEN_INVOICES,
                    invoice::MAX_OPEN_INVOICES_PER_STORE,
                )?;
                pay_links::finish_new_invoice(
                    &tx,
                    &store_id,
                    &new_invoice.id,
                    note_for_db.as_deref(),
                )?;
                pay_links::store_invoice_line_items(
                    &tx,
                    &store_id,
                    &new_invoice.id,
                    &stored_items,
                )?;
                if let Some(contact) = contact_for_tx.as_ref().filter(|_| any_fresh_contact) {
                    pay_links::store_invoice_contact(
                        &tx,
                        &store_id,
                        &new_invoice.id,
                        contact,
                        tx_now,
                    )?;
                }
                tx.commit()?;
                Ok(CartInsertOutcome::Created {
                    label: default_label,
                    ark_address: new_invoice.ark_address,
                    expires_at: new_invoice.expires_at,
                })
            })
            .await;

        match res {
            Ok(CartInsertOutcome::Created {
                label,
                ark_address,
                expires_at,
            }) => {
                created = Some((label, ark_address, expires_at));
                break;
            }
            Ok(CartInsertOutcome::Disabled) => {
                return Ok(notice_disabled(is_test, true));
            }
            Ok(CartInsertOutcome::GlobalPaused) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    None,
                    true,
                ));
            }
            Ok(CartInsertOutcome::ContactRequired(
                updated_items,
                updated_notices,
                updated_scope,
            )) => {
                return Ok(render_cart_err_with_scope(
                    &updated_items,
                    &updated_notices,
                    StatusCode::BAD_REQUEST,
                    Some("Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle so the seller can reach you."),
                    false,
                    updated_scope,
                ));
            }
            Ok(CartInsertOutcome::PriceChanged(updated_items, updated_notices, updated_scope)) => {
                return Ok(render_cart_err_with_scope(
                    &updated_items,
                    &updated_notices,
                    StatusCode::CONFLICT,
                    Some("Prices updated while you were checking out — please review the new total below."),
                    false,
                    updated_scope,
                ));
            }
            Ok(CartInsertOutcome::CartChanged(
                msg,
                updated_items,
                updated_notices,
                updated_scope,
            )) => {
                let err_msg = if updated_items.is_empty() {
                    "The items in your cart are no longer available."
                } else {
                    msg.as_str()
                };
                return Ok(render_cart_err_with_scope(
                    &updated_items,
                    &updated_notices,
                    StatusCode::CONFLICT,
                    Some(err_msg),
                    false,
                    updated_scope,
                ));
            }
            Ok(CartInsertOutcome::AddressInUse) if attempt == 0 => continue,
            Ok(CartInsertOutcome::AddressInUse) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("The wallet could not give a new payment address just now. Please try again in a moment."),
                    false,
                ));
            }
            Err(AppError::TooManyRequests(msg)) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::TOO_MANY_REQUESTS,
                    Some(&msg),
                    false,
                ));
            }
            Err(AppError::Conflict(_)) if attempt == 0 => continue,
            Err(AppError::Conflict(_)) => {
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("The wallet could not give a new payment address just now. Please try again in a moment."),
                    false,
                ));
            }
            Err(err) => {
                tracing::warn!(error = %err, "pay_links cart: failed to save invoice");
                return Ok(render_cart_err(
                    &eval.review_items,
                    &eval.notices,
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("Could not start this payment just now. Please try again in a moment."),
                    false,
                ));
            }
        }
    }

    let Some((default_label, ark_address, expires_at)) = created else {
        return Ok(render_cart_err(
            &eval.review_items,
            &eval.notices,
            StatusCode::SERVICE_UNAVAILABLE,
            Some("The wallet could not give a new payment address just now. Please try again in a moment."),
            false,
        ));
    };

    Ok(finalize_pay_link_invoice(
        &state,
        &ip,
        invoice_id,
        &default_label,
        ark_address,
        expires_at,
        charge.amount_sats,
        in_flight_guard,
        _slot,
    )
    .await)
}
