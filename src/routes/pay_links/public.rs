use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};

use crate::error::AppError;
use crate::invoice::{self, NewInvoice};
use crate::pay_links::{self, PayLink};
use crate::routes::AppState;
use crate::store;
use crate::util::{new_id, now_unix};

use super::*;

/// `GET /pay` — public directory of active payment links for this server's store.
pub async fn public_directory(State(state): State<AppState>) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    let (enabled, paused, store_opt, links, brand) = state
        .db
        .call(|conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((false, false, None, Vec::new(), serde_json::Value::Null));
            }
            let Some(s) = store::first(conn)? else {
                return Ok((true, false, None, Vec::new(), serde_json::Value::Null));
            };
            let paused = crate::shopkey::is_paused(conn)?;
            let links = pay_links::list_active_public(conn, &s.id)?;
            let brand = crate::brand::view(conn)?;
            Ok((true, paused, Some(s), links, brand))
        })
        .await?;

    if !enabled {
        return Ok(notice_disabled(is_test, false));
    }
    let Some(s) = store_opt else {
        return Ok(notice_not_ready(is_test, false));
    };
    let html = pay_links::render_directory_html_full(
        &s.name,
        brand["logo"].as_str(),
        &links,
        is_test,
        paused,
        Some(now_unix()),
        Some(state.config.max_invoice_sats),
    );
    Ok(html_response(StatusCode::OK, html))
}

/// `GET /pay/{slug}` — public payment link form (zero JS unless PoW triggers, strict CSP).
pub async fn public_link(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<PublicLinkQuery>,
    headers: HeaderMap,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    let now = now_unix();
    let max_sats = state.config.max_invoice_sats;
    let (
        enabled,
        store_opt,
        link_opt,
        brand,
        paused,
        has_other_active,
        cart_enabled,
        storefront_cart_enabled,
        open_count,
        open_for_link,
        wl_link,
        wl_total,
    ) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    None,
                    serde_json::Value::Null,
                    false,
                    false,
                    false,
                    false,
                    0,
                    0,
                    0,
                    0,
                ));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let s = match &link {
                Some(l) => store::get(conn, &l.store_id)?,
                None => store::first(conn)?,
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let open_count = pay_links::count_open_invoices(conn, now)?;
            let open_for_link = match &link {
                Some(l) => pay_links::count_open_invoices_for_link(conn, &l.id, now)?,
                None => 0,
            };
            let (wl_link, wl_total) =
                pay_links::count_waitlist_counts(conn, link.as_ref().map(|l| l.id.as_str()))?;
            let (has_other_active, cart_enabled, storefront_cart) = if paused {
                (false, false, false)
            } else {
                match (&s, &link) {
                    (Some(st), None) => (
                        pay_links::has_any_available_public(conn, &st.id, now)?,
                        false,
                        false,
                    ),
                    (Some(st), Some(l)) => {
                        let flags =
                            pay_links::storefront_sibling_flags(conn, &st.id, l, now, max_sats)?;
                        (
                            flags.has_other_active,
                            flags.cart_enabled,
                            flags.storefront_cart,
                        )
                    }
                    _ => (false, false, false),
                }
            };
            Ok((
                true,
                s,
                link,
                brand,
                paused,
                has_other_active,
                cart_enabled,
                storefront_cart,
                open_count,
                open_for_link,
                wl_link,
                wl_total,
            ))
        })
        .await?;

    if !enabled {
        return Ok(notice_disabled(is_test, false));
    }
    let (action_href, action_label) = if has_other_active {
        (Some("/pay"), Some("Browse available items"))
    } else {
        (None, None)
    };
    let store_name = store_opt.as_ref().map(|s| s.name.as_str());
    let Some(link) = link_opt else {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page. It may have been removed or the link may have a typo.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    };
    if !link.active {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                &format!("{} is paused", link.title),
                "This payment page is paused right now. Please check back later.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment page not found",
                "We couldn't find that payment page.",
                None,
                None,
                is_test,
            ),
        ));
    };
    let avail = pay_links::availability(&link, now);
    let waitlist_status = match q.waitlist.as_deref().map(str::trim) {
        Some("joined") => Some("joined"),
        Some("already") => Some("already"),
        Some("full") => Some("full"),
        _ => None,
    };
    let is_waitlist_open = !paused
        && link.allow_waitlist
        && matches!(
            avail,
            pay_links::LinkAvailability::Scheduled { .. } | pay_links::LinkAvailability::SoldOut
        );
    let challenge = if !paused && !is_plain_http_lan(&state.config, &headers, &ip) {
        if matches!(avail, pay_links::LinkAvailability::Available { .. }) {
            state
                .pow
                .difficulty_for_link(&ip, open_count, open_for_link, now)
                .map(|bits| crate::pow::issue_for_client(&link.slug, &ip, now, bits))
        } else if is_waitlist_open && waitlist_status.is_none() {
            state
                .pow
                .difficulty_for_waitlist(&ip, wl_link, wl_total, now)
                .map(|bits| {
                    crate::pow::issue_for_client(&format!("wl:{}", link.slug), &ip, now, bits)
                })
        } else {
            None
        }
    } else {
        None
    };
    let html = pay_links::render_link_html_with_opts(
        &s.name,
        brand["logo"].as_str(),
        &link,
        pay_links::RenderLinkOpts {
            is_test_mode: is_test,
            paused,
            error_msg: None,
            pow: challenge.as_ref(),
            now: Some(now),
            server_max_sats: Some(state.config.max_invoice_sats),
            storefront_href: has_other_active.then_some("/pay"),
            cart_enabled,
            storefront_cart_enabled,
            waitlist_status,
            ..Default::default()
        },
    );
    if challenge.is_some() || waitlist_status.is_some() {
        Ok(html_no_store_response(StatusCode::OK, html))
    } else {
        Ok(html_response(StatusCode::OK, html))
    }
}

/// `GET /pay/{slug}/waitlist` — redirect cleanly to `/pay/{slug}` (or `/pay` if
/// the slug is invalid) so refreshing or navigating back to a waitlist POST URL
/// never lands on a raw HTTP 405 page.
pub async fn public_waitlist_get(Path(slug): Path<String>) -> Response {
    match pay_links::validate_slug(&slug) {
        Ok(clean) => Redirect::to(&format!("/pay/{clean}")).into_response(),
        Err(_) => Redirect::to("/pay").into_response(),
    }
}

/// `POST /pay/{slug}/waitlist` — add a validated email or X/Nostr handle to a
/// scheduled drop or sold-out Pay Page's encrypted waitlist (PRG 303 redirect).
pub async fn public_waitlist_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Form(form): Form<WaitlistSubmit>,
) -> Result<Response, AppError> {
    let is_test = state.config.mode == "test";
    if is_cross_site_post(&headers, &state.config.public_base_url) {
        let path = format!("/pay/{slug}");
        return Ok(cross_site_forbidden_response(&path, is_test));
    }
    let now = now_unix();
    let max_sats = state.config.max_invoice_sats;
    let (
        enabled,
        store_opt,
        link_opt,
        brand,
        paused,
        has_other_active,
        storefront_cart_enabled,
        wl_link,
        wl_total,
    ) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    None,
                    serde_json::Value::Null,
                    false,
                    false,
                    false,
                    0,
                    0,
                ));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let s = match &link {
                Some(l) => store::get(conn, &l.store_id)?,
                None => store::first(conn)?,
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let (wl_link, wl_total) =
                pay_links::count_waitlist_counts(conn, link.as_ref().map(|l| l.id.as_str()))?;
            let (other_avail, storefront_cart) = match (&s, &link, paused) {
                (Some(st), Some(l), false) => {
                    let nav = pay_links::storefront_sibling_flags(conn, &st.id, l, now, max_sats)?;
                    (nav.has_other_active, nav.storefront_cart)
                }
                (Some(st), None, false) => (
                    pay_links::has_any_available_public(conn, &st.id, now)?,
                    false,
                ),
                _ => (false, false),
            };
            Ok((
                true,
                s,
                link,
                brand,
                paused,
                other_avail,
                storefront_cart,
                wl_link,
                wl_total,
            ))
        })
        .await?;

    if !enabled {
        return Ok(notice_disabled(is_test, true));
    }
    let (action_href, action_label) = if has_other_active {
        (Some("/pay"), Some("Browse available items"))
    } else {
        (None, None)
    };
    let store_name = store_opt.as_ref().map(|s| s.name.as_str());
    let Some(link) = link_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    };
    if !link.active {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                &format!("{} is paused", link.title),
                "This payment page is paused right now. Please check back later.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment page not found",
                "We couldn't find that payment page.",
                None,
                None,
                is_test,
            ),
        ));
    };

    let avail = pay_links::availability(&link, now);
    if !paused && matches!(avail, pay_links::LinkAvailability::Available { .. }) {
        // Item is already live / back in stock — redirect directly so the buyer can purchase.
        return Ok(Redirect::to(&format!("/pay/{}", link.slug)).into_response());
    }

    let plain_lan = is_plain_http_lan(&state.config, &headers, &ip);
    let render_wl_err_for =
        |current: &PayLink, status: StatusCode, msg: Option<&str>, override_paused: bool| {
            let eff_paused = paused || override_paused;
            let eval_now = now_unix();
            let challenge = if !eff_paused
                && current.allow_waitlist
                && matches!(
                    pay_links::availability(current, eval_now),
                    pay_links::LinkAvailability::Scheduled { .. }
                        | pay_links::LinkAvailability::SoldOut
                )
                && !plain_lan
            {
                state
                    .pow
                    .difficulty_for_waitlist(&ip, wl_link, wl_total, eval_now)
                    .map(|bits| {
                        crate::pow::issue_for_client(
                            &format!("wl:{}", current.slug),
                            &ip,
                            eval_now,
                            bits,
                        )
                    })
            } else {
                None
            };
            let html = pay_links::render_link_html_with_opts(
                &s.name,
                brand["logo"].as_str(),
                current,
                pay_links::RenderLinkOpts {
                    is_test_mode: is_test,
                    paused: eff_paused,
                    error_msg: msg,
                    pow: challenge.as_ref(),
                    now: Some(eval_now),
                    contact_email: form.contact_email.as_deref(),
                    contact_handle: form.contact_handle.as_deref(),
                    server_max_sats: Some(state.config.max_invoice_sats),
                    storefront_href: (!eff_paused && has_other_active).then_some("/pay"),
                    storefront_cart_enabled: !eff_paused && storefront_cart_enabled,
                    ..Default::default()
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
    let render_wl_err =
        |status: StatusCode, msg: &str| render_wl_err_for(&link, status, Some(msg), false);

    if paused {
        return Ok(render_wl_err_for(
            &link,
            StatusCode::SERVICE_UNAVAILABLE,
            None,
            true,
        ));
    }
    if !link.allow_waitlist
        || !matches!(
            avail,
            pay_links::LinkAvailability::Scheduled { .. } | pay_links::LinkAvailability::SoldOut
        )
    {
        return Ok(render_wl_err(
            StatusCode::CONFLICT,
            "The waitlist is not open for this item right now.",
        ));
    }

    let contact = match pay_links::validate_buyer_contact(
        true,
        form.contact_email.as_deref(),
        form.contact_handle.as_deref(),
    ) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Ok(render_wl_err(
                StatusCode::BAD_REQUEST,
                "Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle to join the waitlist.",
            ));
        }
        Err(AppError::BadRequest(msg)) => return Ok(render_wl_err(StatusCode::BAD_REQUEST, &msg)),
        Err(e) => return Err(e),
    };

    let required_bits = state
        .pow
        .check_and_note_waitlist_attempt(&ip, wl_link, wl_total, now);
    let pow_scope = format!("wl:{}", link.slug);
    if let Some(msg) = verify_pow_error(
        required_bits.filter(|_| !plain_lan),
        &pow_scope,
        &ip,
        form.pow_challenge.as_deref(),
        form.pow_nonce.as_deref(),
        now,
        "The quick anti-spam check expired while this page was open. Please wait a moment and try again.",
    ) {
        return Ok(render_wl_err(StatusCode::BAD_REQUEST, msg));
    }

    // Charge global waitlist quota ONLY after valid slug, availability, contact,
    // and PoW checks succeed so junk probes cannot starve real waitlist signups.
    if !state.pow.allow_global_waitlist() {
        return Ok(render_wl_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many waitlist requests right now. Please wait a moment and try again.",
        ));
    }

    let slug_clean = link.slug.clone();
    let outcome = state
        .db
        .call(move |conn| pay_links::try_join_waitlist_tx(conn, &slug_clean, &contact, now))
        .await?;
    match outcome {
        pay_links::WaitlistSubmitOutcome::Joined(join_res, final_slug) => {
            // Return the same observable redirect for new and already-joined
            // contacts so external callers cannot probe waitlist membership (L5).
            let param = match join_res {
                pay_links::WaitlistJoinOutcome::Added
                | pay_links::WaitlistJoinOutcome::AlreadyJoined => "joined",
                pay_links::WaitlistJoinOutcome::Full => "full",
            };
            Ok(Redirect::to(&format!("/pay/{final_slug}?waitlist={param}")).into_response())
        }
        pay_links::WaitlistSubmitOutcome::Disabled => Ok(notice_disabled(is_test, true)),
        pay_links::WaitlistSubmitOutcome::Paused => Ok(render_wl_err_for(
            &link,
            StatusCode::SERVICE_UNAVAILABLE,
            None,
            true,
        )),
        pay_links::WaitlistSubmitOutcome::NotFound => Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                Some(&s.name),
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page. It may have been paused or removed.",
                action_href,
                action_label,
                is_test,
            ),
        )),
        pay_links::WaitlistSubmitOutcome::NotOpen(fresh_link) => {
            if matches!(
                pay_links::availability(&fresh_link, now_unix()),
                pay_links::LinkAvailability::Available { .. }
            ) {
                Ok(Redirect::to(&format!("/pay/{}", fresh_link.slug)).into_response())
            } else {
                Ok(render_wl_err_for(
                    &fresh_link,
                    StatusCode::CONFLICT,
                    Some("The waitlist is not open for this item right now."),
                    false,
                ))
            }
        }
    }
}

/// `POST /pay/{slug}` — validate submission in Rust, create a fresh single-use
/// invoice, and redirect (`303 See Other`) to `/i/{invoice_id}`.
pub async fn public_submit(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(slug): Path<String>,
    axum::Extension(ClientIp(ip)): axum::Extension<ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let form = parse_pay_submit_pairs(pairs);
    let is_test = state.config.mode == "test";
    if is_cross_site_post(&headers, &state.config.public_base_url) {
        let path = format!("/pay/{slug}");
        return Ok(cross_site_forbidden_response(&path, is_test));
    }
    let now = now_unix();
    let max_sats = state.config.max_invoice_sats;
    let candidate_ip_open = state.pow.candidate_open_invoice_ids(&ip, now);
    let candidate_ip_open_db = candidate_ip_open.clone();
    let (
        enabled,
        store_opt,
        link_opt,
        brand,
        paused,
        open_count,
        has_other_active,
        cart_enabled,
        storefront_cart_enabled,
        open_for_link,
        still_open_for_ip,
        oldest_open_exp,
        (wl_link, wl_total),
    ) = state
        .db
        .call(move |conn| {
            let enabled = pay_links::is_enabled(conn)?;
            if !enabled {
                return Ok((
                    false,
                    None,
                    None,
                    serde_json::Value::Null,
                    false,
                    0,
                    false,
                    false,
                    false,
                    0,
                    Vec::new(),
                    None,
                    (0, 0),
                ));
            }
            let link = pay_links::get_by_slug(conn, &slug)?;
            let s = match &link {
                Some(l) => store::get(conn, &l.store_id)?,
                None => store::first(conn)?,
            };
            let brand = crate::brand::view(conn)?;
            let paused = crate::shopkey::is_paused(conn)?;
            let open = pay_links::count_open_invoices(conn, now)?;
            let open_for_link = match &link {
                Some(l) => pay_links::count_open_invoices_for_link(conn, &l.id, now)?,
                None => 0,
            };
            let wl_counts = if link.as_ref().is_some_and(|l| l.allow_waitlist) {
                pay_links::count_waitlist_counts(conn, link.as_ref().map(|l| l.id.as_str()))?
            } else {
                (0, 0)
            };
            let still_open_for_ip =
                pay_links::filter_still_open_invoice_ids(conn, &candidate_ip_open_db, now)?;
            let oldest_open_exp = if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP
            {
                pay_links::oldest_open_invoice_expires_at(conn, &still_open_for_ip, now)?
            } else {
                None
            };
            let (has_other_active, cart_enabled, storefront_cart) = if paused {
                (false, false, false)
            } else {
                match (&s, &link) {
                    (Some(st), None) => (
                        pay_links::has_any_available_public(conn, &st.id, now)?,
                        false,
                        false,
                    ),
                    (Some(st), Some(l)) => {
                        let flags =
                            pay_links::storefront_sibling_flags(conn, &st.id, l, now, max_sats)?;
                        (
                            flags.has_other_active,
                            flags.cart_enabled,
                            flags.storefront_cart,
                        )
                    }
                    _ => (false, false, false),
                }
            };
            Ok((
                true,
                s,
                link,
                brand,
                paused,
                open,
                has_other_active,
                cart_enabled,
                storefront_cart,
                open_for_link,
                still_open_for_ip,
                oldest_open_exp,
                wl_counts,
            ))
        })
        .await?;
    if enabled {
        state
            .pow
            .reconcile_open_invoice_ids(&ip, &candidate_ip_open, &still_open_for_ip, now);
    }

    if !enabled {
        return Ok(notice_disabled(is_test, true));
    }
    let (action_href, action_label) = if has_other_active {
        (Some("/pay"), Some("Browse available items"))
    } else {
        (None, None)
    };
    let store_name = store_opt.as_ref().map(|s| s.name.as_str());
    let Some(link) = link_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                "Payment page not found",
                "We couldn't find that payment page. It may have been removed or the link may have a typo.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    };
    if !link.active {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                store_name,
                brand["logo"].as_str(),
                &format!("{} is paused", link.title),
                "This payment page is paused right now. Please check back later.",
                action_href,
                action_label,
                is_test,
            ),
        ));
    }
    let Some(s) = store_opt else {
        return Ok(html_no_store_response(
            StatusCode::NOT_FOUND,
            pay_links::render_notice_html(
                None,
                None,
                "Payment page not found",
                "We couldn't find that payment page.",
                None,
                None,
                is_test,
            ),
        ));
    };

    let plain_lan = is_plain_http_lan(&state.config, &headers, &ip);
    let submitted_qty = form
        .quantity
        .as_deref()
        .and_then(|s| s.trim().parse::<u32>().ok());

    let render_err_opts =
        |current: &PayLink, status: StatusCode, msg: Option<&str>, open_limit_hit: bool| {
            let eval_now = now_unix();
            let avail_cur = pay_links::availability(current, eval_now);
            let challenge = if !paused
                && matches!(avail_cur, pay_links::LinkAvailability::Available { .. })
                && !plain_lan
            {
                state
                    .pow
                    .difficulty_for_link(&ip, open_count, open_for_link, eval_now)
                    .map(|bits| crate::pow::issue_for_client(&current.slug, &ip, eval_now, bits))
            } else if !paused
                && current.allow_waitlist
                && matches!(
                    avail_cur,
                    pay_links::LinkAvailability::Scheduled { .. }
                        | pay_links::LinkAvailability::SoldOut
                )
                && !plain_lan
            {
                state
                    .pow
                    .difficulty_for_waitlist(&ip, wl_link, wl_total, eval_now)
                    .map(|bits| {
                        crate::pow::issue_for_client(
                            &format!("wl:{}", current.slug),
                            &ip,
                            eval_now,
                            bits,
                        )
                    })
            } else {
                None
            };
            let html = pay_links::render_link_html_with_opts(
                &s.name,
                brand["logo"].as_str(),
                current,
                pay_links::RenderLinkOpts {
                    is_test_mode: is_test,
                    paused,
                    error_msg: msg,
                    pow: challenge.as_ref(),
                    now: Some(eval_now),
                    contact_email: form.contact_email.as_deref(),
                    contact_handle: form.contact_handle.as_deref(),
                    note: form.note.as_deref(),
                    answers: Some(&form.answers),
                    amount: form.amount.as_deref(),
                    preset: form.preset.as_deref(),
                    quantity: submitted_qty,
                    server_max_sats: Some(state.config.max_invoice_sats),
                    storefront_href: has_other_active.then_some("/pay"),
                    cart_enabled,
                    storefront_cart_enabled,
                    open_limit_hit,
                    waitlist_status: None,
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
    let render_err_for = |current: &PayLink, status: StatusCode, msg: Option<&str>| {
        render_err_opts(current, status, msg, false)
    };
    let render_err = |status: StatusCode, msg: &str| render_err_for(&link, status, Some(msg));
    let render_avail_err = |current: &PayLink, err: pay_links::AvailabilityError| {
        let msg = match err {
            pay_links::AvailabilityError::Closed
            | pay_links::AvailabilityError::SoldOut
            | pay_links::AvailabilityError::NotOpenYet { .. } => None,
            pay_links::AvailabilityError::InsufficientStock { .. } => Some(err.message()),
        };
        render_err_for(current, StatusCode::CONFLICT, msg.as_deref())
    };

    if paused {
        // `render_link_html_with_opts` already renders the paused `.err` box when `paused: true`.
        return Ok(render_err_for(&link, StatusCode::SERVICE_UNAVAILABLE, None));
    }
    if let Err(err) = pay_links::check_availability(&link, 1, now) {
        return Ok(render_avail_err(&link, err));
    }
    if still_open_for_ip.len() >= pay_links::MAX_OPEN_INVOICES_PER_IP {
        let msg = open_limit_message(oldest_open_exp, now);
        return Ok(render_err_opts(
            &link,
            StatusCode::TOO_MANY_REQUESTS,
            Some(&msg),
            true,
        ));
    }
    if open_count >= pay_links::MAX_OPEN_INVOICES {
        return Ok(render_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many open payments right now. Please try again in a few minutes.",
        ));
    }
    if open_for_link >= pay_links::MAX_OPEN_INVOICES_PER_LINK {
        return Ok(render_err(
            StatusCode::TOO_MANY_REQUESTS,
            "This payment page has too many open payments right now. Please try again in a few minutes.",
        ));
    }

    let buyer_contact = match pay_links::validate_buyer_contact(
        link.require_contact,
        form.contact_email.as_deref(),
        form.contact_handle.as_deref(),
    ) {
        Ok(c) => c,
        Err(AppError::BadRequest(msg)) => return Ok(render_err(StatusCode::BAD_REQUEST, &msg)),
        Err(e) => return Err(e),
    };
    if let Some(ref submitted_ver) = form.q_ver {
        let expected_ver = pay_links::questions_fingerprint(&link.custom_questions);
        if submitted_ver.trim() != expected_ver {
            let msg = if link.custom_questions.is_empty() {
                "The checkout questions for this item were removed — please review the form below and try again."
            } else {
                "The checkout questions for this item were updated — please review and answer them below."
            };
            return Ok(render_err(StatusCode::CONFLICT, msg));
        }
    }
    if let Err(err) = pay_links::validate_question_answers(&link, &form.answers, false) {
        match err {
            AppError::BadRequest(msg) => return Ok(render_err(StatusCode::BAD_REQUEST, &msg)),
            other => return Err(other),
        }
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

    let charge = match pay_links::resolve_charge_with_qty(
        &link,
        form.preset.as_deref(),
        form.amount.as_deref(),
        form.quantity.as_deref(),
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

    if let Err(err) = pay_links::check_availability(&link, charge.quantity, now) {
        return Ok(render_avail_err(&link, err));
    }

    let (_slot, in_flight_guard) = match claim_create_gate(
        &state,
        plain_lan,
        &link.slug,
        &ip,
        still_open_for_ip.len(),
        oldest_open_exp,
        open_count,
        open_for_link,
        form.pow_challenge.as_deref(),
        form.pow_nonce.as_deref(),
        now,
    )
    .await
    {
        Ok(g) => g,
        Err(CreateGateErr::Busy(msg)) => {
            return Ok(render_err(StatusCode::SERVICE_UNAVAILABLE, msg))
        }
        Err(CreateGateErr::OpenLimit(msg)) => {
            return Ok(render_err_opts(
                &link,
                StatusCode::TOO_MANY_REQUESTS,
                Some(&msg),
                true,
            ));
        }
        Err(CreateGateErr::Pow(msg)) => return Ok(render_err(StatusCode::BAD_REQUEST, msg)),
        Err(CreateGateErr::GlobalRate(msg)) => {
            return Ok(render_err(StatusCode::TOO_MANY_REQUESTS, msg));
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

    enum InsertOutcome {
        Created {
            label: String,
            ark_address: String,
            expires_at: i64,
        },
        AddressInUse,
        Disabled,
        GlobalPaused,
        Deleted(bool),
        Paused(String, bool),
        PriceChanged(Box<PayLink>),
        ContactRequired(Box<PayLink>),
        QuestionsChanged(Box<PayLink>, String),
        QuantityPolicyChanged(Box<PayLink>),
        Unavailable(Box<PayLink>, pay_links::AvailabilityError),
    }

    // Fetch a fresh address and atomically re-check global toggles, link
    // state, price/currency, contact requirement, custom questions, quantity
    // policy, availability, open caps, address uniqueness, insert, and source
    // tagging inside one SQLite transaction. Retry once if an address collides
    // concurrently.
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
                tracing::warn!(error = %err, "pay_links: wallet unavailable while creating invoice");
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The wallet is temporarily unavailable. Please try again in a moment.",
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
        let link_id_for_cap = link.id.clone();
        let expected_fixed_for_tx = link.fixed_amount.clone();
        let expected_shipping_for_tx = link.shipping_amount.clone();
        let expected_currency_for_tx = link.currency.clone();
        let expected_questions_for_tx = link.custom_questions.clone();
        let shipping_amount_for_tx = charge.shipping_amount.clone();
        let qty_for_tx = charge.quantity;
        let contact_for_tx = buyer_contact.clone();
        let est_price_for_tx = est_price_meta.clone();
        let public_base_for_tx = public_base_trimmed.clone();
        let res = state
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let tx_now = now_unix();
                if !pay_links::is_enabled(&tx)? {
                    return Ok(InsertOutcome::Disabled);
                }
                if crate::shopkey::is_paused(&tx)? {
                    return Ok(InsertOutcome::GlobalPaused);
                }
                let Some(fresh) = pay_links::get_by_id(&tx, &store_id, &link_id_for_cap)? else {
                    let other = pay_links::has_any_available_public(&tx, &store_id, tx_now)?;
                    return Ok(InsertOutcome::Deleted(other));
                };
                if !fresh.active {
                    let other = pay_links::has_any_available_public(&tx, &store_id, tx_now)?;
                    return Ok(InsertOutcome::Paused(fresh.title, other));
                }
                if fresh.fixed_amount != expected_fixed_for_tx
                    || fresh.shipping_amount != expected_shipping_for_tx
                    || !fresh
                        .currency
                        .eq_ignore_ascii_case(&expected_currency_for_tx)
                {
                    return Ok(InsertOutcome::PriceChanged(Box::new(fresh)));
                }
                if fresh.require_contact && contact_for_tx.is_none() {
                    return Ok(InsertOutcome::ContactRequired(Box::new(fresh)));
                }
                if fresh.custom_questions != expected_questions_for_tx {
                    let msg = if fresh.custom_questions.is_empty() {
                        "The checkout questions for this item were removed while you were checking out — please review the form below and try again."
                    } else {
                        "The checkout questions for this item were updated while you were checking out — please review and answer them below."
                    };
                    return Ok(InsertOutcome::QuestionsChanged(
                        Box::new(fresh),
                        msg.to_string(),
                    ));
                }
                let fresh_answers =
                    match pay_links::validate_question_answers(&fresh, &raw_answers_for_tx, false) {
                        Ok(a) => a,
                        Err(AppError::BadRequest(msg)) => {
                            return Ok(InsertOutcome::QuestionsChanged(Box::new(fresh), msg));
                        }
                        Err(e) => return Err(e),
                    };
                let qty_allowed = qty_for_tx == 1
                    || (fresh.fixed_amount.is_some()
                        && fresh.allow_quantity
                        && qty_for_tx
                            <= fresh
                                .max_quantity
                                .clamp(1, pay_links::MAX_QUANTITY_HARD_CAP));
                if !qty_allowed {
                    return Ok(InsertOutcome::QuantityPolicyChanged(Box::new(fresh)));
                }
                if let Err(err) = pay_links::check_availability(&fresh, qty_for_tx, tx_now) {
                    return Ok(InsertOutcome::Unavailable(Box::new(fresh), err));
                }
                if pay_links::count_open_invoices(&tx, tx_now)? >= pay_links::MAX_OPEN_INVOICES {
                    return Err(AppError::TooManyRequests(
                        "Too many open payments right now. Please try again in a few minutes."
                            .into(),
                    ));
                }
                if pay_links::count_open_invoices_for_link(&tx, &link_id_for_cap, tx_now)?
                    >= pay_links::MAX_OPEN_INVOICES_PER_LINK
                {
                    return Err(AppError::TooManyRequests(
                        "This payment page has too many open payments right now. Please try again in a few minutes."
                            .into(),
                    ));
                }
                if invoice::ark_address_in_use(&tx, &new_invoice.ark_address)? {
                    return Ok(InsertOutcome::AddressInUse);
                }
                // Build invoice metadata and note from the freshly read PayLink so
                // concurrent title/return_url/allow_note edits or later Pay Page
                // deletions cannot desync checkout metadata or drop order tracking.
                let mut metadata = serde_json::Map::new();
                metadata.insert(
                    "pay_link_id".into(),
                    serde_json::Value::String(fresh.id.clone()),
                );
                metadata.insert(
                    "pay_link_slug".into(),
                    serde_json::Value::String(fresh.slug.clone()),
                );
                metadata.insert(
                    "pay_link_title".into(),
                    serde_json::Value::String(fresh.title.clone()),
                );
                metadata.insert(
                    "pay_link_qty".into(),
                    serde_json::Value::Number(serde_json::Number::from(qty_for_tx)),
                );
                if let Some(ref ship_amt) = shipping_amount_for_tx {
                    metadata.insert(
                        "pay_link_shipping_amount".into(),
                        serde_json::Value::String(ship_amt.clone()),
                    );
                    metadata.insert(
                        "pay_link_shipping_currency".into(),
                        serde_json::Value::String(fresh.currency.clone()),
                    );
                }
                if !fresh_answers.is_empty() {
                    if let Ok(val) = serde_json::to_value(&fresh_answers) {
                        metadata.insert("pay_link_answers".into(), val);
                    }
                }
                if fresh.is_store_item() {
                    metadata.insert("pay_link_track_order".into(), serde_json::Value::Bool(true));
                }
                if fresh.require_contact && contact_for_tx.is_some() {
                    metadata.insert("pay_link_had_contact".into(), serde_json::Value::Bool(true));
                }
                let has_custom_return = fresh.return_url.is_some();
                let ret_url = fresh
                    .return_url
                    .clone()
                    .unwrap_or_else(|| format!("{public_base_for_tx}/pay/{}", fresh.slug));
                if crate::routes::invoices::valid_return_url(&ret_url) {
                    metadata.insert("return_url".into(), serde_json::Value::String(ret_url));
                    if has_custom_return {
                        metadata.insert(
                            "pay_link_custom_return".into(),
                            serde_json::Value::Bool(true),
                        );
                    }
                }
                if is_test {
                    metadata.insert("test".into(), serde_json::Value::Bool(true));
                }
                if let Some(ep) = est_price_for_tx {
                    metadata.insert("est_price".into(), ep);
                }
                new_invoice.metadata_json = serde_json::Value::Object(metadata).to_string();
                let default_label = if qty_for_tx > 1 {
                    format!("{} × {}", fresh.title, qty_for_tx)
                } else {
                    fresh.title.clone()
                };
                let note_for_db = pay_links::clean_note(&fresh, raw_note_for_tx.as_deref())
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
                if fresh.require_contact {
                    if let Some(ref contact) = contact_for_tx {
                        pay_links::store_invoice_contact(
                            &tx,
                            &store_id,
                            &new_invoice.id,
                            contact,
                            tx_now,
                        )?;
                    }
                }
                tx.commit()?;
                Ok(InsertOutcome::Created {
                    label: default_label,
                    ark_address: new_invoice.ark_address,
                    expires_at: new_invoice.expires_at,
                })
            })
            .await;

        match res {
            Ok(InsertOutcome::Created {
                label,
                ark_address,
                expires_at,
            }) => {
                created = Some((label, ark_address, expires_at));
                break;
            }
            Ok(InsertOutcome::Disabled) => {
                return Ok(notice_disabled(is_test, true));
            }
            Ok(InsertOutcome::GlobalPaused) => {
                let html = pay_links::render_link_html_with_opts(
                    &s.name,
                    brand["logo"].as_str(),
                    &link,
                    pay_links::RenderLinkOpts {
                        is_test_mode: is_test,
                        paused: true,
                        error_msg: None,
                        pow: None,
                        now: Some(now_unix()),
                        storefront_href: None,
                        ..Default::default()
                    },
                );
                return Ok(html_no_store_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    html,
                ));
            }
            Ok(InsertOutcome::Deleted(other_active)) => {
                let (href, lbl) = if other_active {
                    (Some("/pay"), Some("Browse available items"))
                } else {
                    (None, None)
                };
                return Ok(html_no_store_response(
                    StatusCode::NOT_FOUND,
                    pay_links::render_notice_html(
                        Some(&s.name),
                        brand["logo"].as_str(),
                        "Payment page not found",
                        "We couldn't find that payment page. It may have been removed or the link may have a typo.",
                        href,
                        lbl,
                        is_test,
                    ),
                ));
            }
            Ok(InsertOutcome::Paused(title, other_active)) => {
                let (href, lbl) = if other_active {
                    (Some("/pay"), Some("Browse available items"))
                } else {
                    (None, None)
                };
                return Ok(html_no_store_response(
                    StatusCode::NOT_FOUND,
                    pay_links::render_notice_html(
                        Some(&s.name),
                        brand["logo"].as_str(),
                        &format!("{title} is paused"),
                        "This payment page is paused right now. Please check back later.",
                        href,
                        lbl,
                        is_test,
                    ),
                ));
            }
            Ok(InsertOutcome::PriceChanged(fresh)) => {
                return Ok(render_err_for(
                    &fresh,
                    StatusCode::CONFLICT,
                    Some(
                        "The price updated while you were checking out — please review the new amount below.",
                    ),
                ));
            }
            Ok(InsertOutcome::ContactRequired(fresh)) => {
                return Ok(render_err_for(
                    &fresh,
                    StatusCode::BAD_REQUEST,
                    Some("Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle so the seller can reach you."),
                ));
            }
            Ok(InsertOutcome::QuestionsChanged(fresh, msg)) => {
                return Ok(render_err_for(&fresh, StatusCode::CONFLICT, Some(&msg)));
            }
            Ok(InsertOutcome::QuantityPolicyChanged(fresh)) => {
                let msg = if fresh.allow_quantity {
                    "This page's quantity limit changed. Please choose a quantity and try again."
                } else {
                    "This page now accepts 1 unit per checkout. Please try again."
                };
                return Ok(render_err_for(&fresh, StatusCode::CONFLICT, Some(msg)));
            }
            Ok(InsertOutcome::Unavailable(fresh, err)) => {
                return Ok(render_avail_err(&fresh, err));
            }
            Ok(InsertOutcome::AddressInUse) if attempt == 0 => continue,
            Ok(InsertOutcome::AddressInUse) => {
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The wallet could not give a new payment address just now. Please try again in a moment.",
                ));
            }
            Err(AppError::TooManyRequests(msg)) => {
                return Ok(render_err(StatusCode::TOO_MANY_REQUESTS, &msg));
            }
            Err(AppError::Conflict(_)) if attempt == 0 => continue,
            Err(AppError::Conflict(_)) => {
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The wallet could not give a new payment address just now. Please try again in a moment.",
                ));
            }
            Err(err) => {
                tracing::warn!(error = %err, "pay_links: failed to save invoice");
                return Ok(render_err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Could not start this payment just now. Please try again in a moment.",
                ));
            }
        }
    }
    let Some((default_label, ark_address, expires_at)) = created else {
        return Ok(render_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "The wallet could not give a new payment address just now. Please try again in a moment.",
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
