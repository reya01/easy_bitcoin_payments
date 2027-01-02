//! Public checkout routes (unauthenticated). The checkout offers two ways to
//! pay: Lightning (the default) and Ark. EBP takes no regular (on-chain)
//! Bitcoin payments and shows no combined "one code" link.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue},
    response::Response,
    Json,
};
use rusqlite::OptionalExtension;

use crate::{
    error::AppError,
    invoice,
    routes::{
        page_assets::{
            checkout_css_etag_hex, checkout_js_etag_hex, etag_header, if_none_match, static_asset,
            StaticAsset, VersionQuery,
        },
        AppState,
    },
};

const PNG: &str = "image/png";
const WEBP: &str = "image/webp";
const MASCOT_CACHE: &str = "public, max-age=86400";

static_asset!(
    QR_JS,
    "application/javascript; charset=utf-8",
    "public, max-age=3600",
    include_bytes!("../../assets/qr.js")
);
static_asset!(
    CHECKOUT_HTML,
    "text/html; charset=utf-8",
    "no-cache",
    include_bytes!("../../assets/checkout.html")
);

static CHECKOUT_HTML_VERSIONED: LazyLock<String> = LazyLock::new(|| {
    std::str::from_utf8(CHECKOUT_HTML.body())
        .expect("checkout.html is valid UTF-8")
        .replacen(
            "href=\"/assets/checkout.css\"",
            &format!(
                "href=\"/assets/checkout.css?v={}\"",
                checkout_css_etag_hex()
            ),
            1,
        )
        .replacen(
            "src=\"/assets/checkout.js\"",
            &format!("src=\"/assets/checkout.js?v={}\"", checkout_js_etag_hex()),
            1,
        )
});

static CHECKOUT_HTML_VERSIONED_ETAG: LazyLock<HeaderValue> =
    LazyLock::new(|| etag_header(CHECKOUT_HTML_VERSIONED.as_bytes()));

fn respond_versioned_checkout_html(headers: &HeaderMap) -> Response {
    use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    let etag: &HeaderValue = &CHECKOUT_HTML_VERSIONED_ETAG;
    let etag_str = etag.to_str().expect("hex etag is ASCII");
    if if_none_match(headers, etag_str) {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (CACHE_CONTROL, HeaderValue::from_static("no-cache")),
                (ETAG, etag.clone()),
            ],
            (),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (ETAG, etag.clone()),
        ],
        CHECKOUT_HTML_VERSIONED.as_str(),
    )
        .into_response()
}

pub(crate) fn qr_js_etag_hex() -> &'static str {
    QR_JS.etag_hex()
}

static_asset!(
    MASCOT_SIR_BODY,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/sir-body.png")
);
static_asset!(
    MASCOT_SIR_ARM,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/sir-arm.png")
);
static_asset!(
    MASCOT_UFO_TOP,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/ufo-top.png")
);
static_asset!(
    MASCOT_UFO_BEAM,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/ufo-beam.png")
);
static_asset!(
    MASCOT_FANCY_BODY,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/fancy-body.png")
);
static_asset!(
    MASCOT_FANCY_HAT,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/fancy-hat.png")
);
static_asset!(
    MASCOT_ACRO,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/acro.png")
);
static_asset!(
    MASCOT_SURFER,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/surfer.png")
);
static_asset!(
    MASCOT_LIFTER,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/lifter.png")
);
static_asset!(
    MASCOT_DJ,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/dj.png")
);
static_asset!(
    MASCOT_COZY,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/cozy.png")
);
static_asset!(
    MASCOT_DRUMS,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/drums.png")
);
static_asset!(
    MASCOT_PLANET,
    PNG,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/planet.png")
);
static_asset!(
    MASCOT_EBP_SURFER,
    WEBP,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/ebp-surfer.webp")
);
static_asset!(
    MASCOT_EBP_COOL,
    WEBP,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/ebp-cool.webp")
);
static_asset!(
    MASCOT_REGISTER_CAT,
    WEBP,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/register-cat.webp")
);
static_asset!(
    MASCOT_DA_BOY_BITCOIN,
    WEBP,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/da-boy-bitcoin.webp")
);
static_asset!(
    MASCOT_JUDGE,
    WEBP,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/judge.webp")
);
static_asset!(
    MASCOT_DAD,
    WEBP,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/dad.webp")
);
static_asset!(
    MASCOT_SATOSHI,
    WEBP,
    MASCOT_CACHE,
    include_bytes!("../../assets/mascot/satoshi.webp")
);

/// The vendored QR generator (`assets/qr.js`), served same-origin so the
/// page CSP (`script-src 'self'`) holds without a CDN. Public, cacheable.
pub async fn qr_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    QR_JS.respond_versioned(&headers, q.v.as_deref())
}

/// The success-screen and task-celebration mascot art (`assets/mascot/*.{png,webp}`). The pictures
/// are compiled into the program and served from this fixed list only: there is deliberately no
/// way to add, replace or upload an image while the server runs, and any other name is a plain
/// 404. GET only (the router answers every other method with 405). Public, cacheable.
pub async fn mascot(
    Path(name): Path<String>,
    Query(q): Query<VersionQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let asset: &'static StaticAsset = match name.as_str() {
        "sir-body.png" => &MASCOT_SIR_BODY,
        "sir-arm.png" => &MASCOT_SIR_ARM,
        "ufo-top.png" => &MASCOT_UFO_TOP,
        "ufo-beam.png" => &MASCOT_UFO_BEAM,
        "fancy-body.png" => &MASCOT_FANCY_BODY,
        "fancy-hat.png" => &MASCOT_FANCY_HAT,
        "acro.png" => &MASCOT_ACRO,
        "surfer.png" => &MASCOT_SURFER,
        "lifter.png" => &MASCOT_LIFTER,
        "dj.png" => &MASCOT_DJ,
        "cozy.png" => &MASCOT_COZY,
        "drums.png" => &MASCOT_DRUMS,
        "planet.png" => &MASCOT_PLANET,
        "ebp-surfer.webp" => &MASCOT_EBP_SURFER,
        "ebp-cool.webp" => &MASCOT_EBP_COOL,
        "register-cat.webp" => &MASCOT_REGISTER_CAT,
        "da-boy-bitcoin.webp" => &MASCOT_DA_BOY_BITCOIN,
        "judge.webp" => &MASCOT_JUDGE,
        "dad.webp" => &MASCOT_DAD,
        "satoshi.webp" => &MASCOT_SATOSHI,
        _ => return Err(AppError::NotFound),
    };
    Ok(asset.respond_versioned(&headers, q.v.as_deref()))
}

use crate::display::{escape_html, format_sats as format_sats_plain};

fn respond_dynamic(
    headers: &HeaderMap,
    content_type: &'static str,
    cache_control: &'static str,
    body: Vec<u8>,
) -> Response {
    use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    let etag = etag_header(&body);
    let etag_str = etag.to_str().unwrap_or("");
    if if_none_match(headers, etag_str) {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
                (ETAG, etag),
            ],
            (),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [
            (CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
            (ETAG, etag),
        ],
        body,
    )
        .into_response()
}

struct CheckoutMeta {
    fee: Option<i64>,
    return_url: Option<String>,
    retry_url: Option<String>,
    auto_return: bool,
    item_label: Option<String>,
    is_store_order: bool,
    had_contact: bool,
}

fn is_cart_retry_url(u: &str) -> bool {
    u == "/pay/cart" || u.starts_with("/pay/cart?")
}

fn load_cart_retry_spec(
    c: &rusqlite::Connection,
    inv: &crate::models::Invoice,
    is_pay_link: bool,
) -> Option<String> {
    if !is_pay_link || !inv.metadata_json.contains("\"pay_link_cart\"") {
        return None;
    }
    let items = crate::pay_links::get_invoice_line_items(c, &inv.id).ok()?;
    if items.is_empty() {
        return None;
    }
    let pairs: Vec<(String, u32)> = items
        .into_iter()
        .filter(|it| crate::pay_links::validate_slug(&it.slug).is_ok() && it.quantity > 0)
        .map(|it| (it.slug, it.quantity))
        .collect();
    if pairs.is_empty() {
        return None;
    }
    let spec = crate::pay_links::encode_cart_spec(&pairs);
    (!spec.is_empty() && spec.len() <= 460).then_some(spec)
}

fn parse_checkout_meta(
    inv: &crate::models::Invoice,
    is_pay_link: bool,
    db_has_contact: bool,
    cart_retry_spec: Option<String>,
) -> CheckoutMeta {
    let meta = serde_json::from_str::<serde_json::Value>(&inv.metadata_json).ok();
    let fee = meta
        .as_ref()
        .and_then(|m| m.get("lightning_fee_estimate_sat").and_then(|v| v.as_i64()));
    let return_url = meta
        .as_ref()
        .and_then(|m| {
            m.get("return_url")
                .and_then(|v| v.as_str().map(str::to_owned))
        })
        .filter(|u| crate::routes::invoices::valid_return_url(u));
    let is_cart = is_pay_link
        && meta
            .as_ref()
            .and_then(|m| m.get("pay_link_cart").and_then(|v| v.as_bool()))
            .unwrap_or(false);
    let retry_url = if is_cart {
        Some(match cart_retry_spec {
            Some(spec) => format!("/pay/cart?i={spec}"),
            None => "/pay/cart".to_string(),
        })
    } else if is_pay_link {
        meta.as_ref()
            .and_then(|m| m.get("pay_link_slug").and_then(|v| v.as_str()))
            .and_then(|s| crate::pay_links::validate_slug(s).ok())
            .map(|slug| format!("/pay/{slug}"))
    } else {
        None
    };
    let custom_return = meta
        .as_ref()
        .and_then(|m| m.get("pay_link_custom_return").and_then(|v| v.as_bool()));
    let auto_return = if is_pay_link {
        match custom_return {
            Some(v) => v && return_url.is_some(),
            None if is_cart => false,
            None => match (return_url.as_deref(), retry_url.as_deref()) {
                (Some(ret), Some(retry)) => !ret.ends_with(retry),
                (Some(_), None) => true,
                _ => false,
            },
        }
    } else {
        return_url.is_some()
    };
    let item_label = if is_pay_link {
        let ship_suffix = meta
            .as_ref()
            .and_then(crate::pay_links::format_metadata_shipping)
            .map(|s| format!(" · includes {s} shipping"))
            .unwrap_or_default();
        meta.as_ref()
            .and_then(|m| m.get("pay_link_title").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|title| {
                let qty = meta
                    .as_ref()
                    .and_then(|m| m.get("pay_link_qty").and_then(|v| v.as_u64()))
                    .unwrap_or(1);
                if qty > 1 {
                    format!("{title} × {qty}{ship_suffix}")
                } else {
                    format!("{title}{ship_suffix}")
                }
            })
    } else {
        None
    };
    let track_order = meta
        .as_ref()
        .and_then(|m| m.get("pay_link_track_order").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    let meta_had_contact = meta
        .as_ref()
        .and_then(|m| m.get("pay_link_had_contact").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    let had_contact = db_has_contact || meta_had_contact;
    let is_store_order = is_pay_link && (track_order || had_contact);
    CheckoutMeta {
        fee,
        return_url,
        retry_url,
        auto_return,
        item_label,
        is_store_order,
        had_contact,
    }
}

/// Server-rendered checkout page (`/i/{id}`): hydrates the initial store name,
/// amount, sats, test/real banner, address, and pure-Rust QR `<img src="/i/{id}/qr/...">`
/// directly in Rust on first paint (still works with JS off), while keeping ETag/304
/// and graceful fallback for unknown IDs.
pub async fn page(
    Path(id): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let lookup_id = id.clone();
    let now = crate::util::now_unix();
    let found = app
        .db
        .call(move |c| {
            let Some(pub_inv) = invoice::get_public_with_flags(c, &lookup_id)? else {
                return Ok(None);
            };
            let inv = invoice::with_display_expiry(pub_inv.invoice, now);
            let bolt11 = ln_bolt11(c, &inv.id)?;
            let topup_open = if inv.status == crate::models::InvoiceStatus::Underpaid {
                invoice::topup_closes_at(c, &inv)?.is_some_and(|t| now <= t)
            } else {
                false
            };
            let receipt_url = best_effort_receipt_url(c, &inv);
            let is_pay_link = pub_inv.source == "pay_link";
            let cart_retry_spec = load_cart_retry_spec(c, &inv, is_pay_link);
            Ok(Some((
                inv,
                pub_inv.store_name,
                bolt11,
                topup_open,
                receipt_url,
                is_pay_link,
                pub_inv.has_contact,
                cart_retry_spec,
            )))
        })
        .await
        .ok()
        .flatten();
    let Some((
        inv,
        store_name,
        bolt11,
        topup_open,
        receipt_url,
        is_pay_link,
        db_has_contact,
        cart_retry_spec,
    )) = found
    else {
        return respond_versioned_checkout_html(&headers);
    };
    let meta = parse_checkout_meta(&inv, is_pay_link, db_has_contact, cart_retry_spec);

    let mut html = CHECKOUT_HTML_VERSIONED.clone();
    let banner_html = if app.config.mode == "test" {
        "<div class=\"test-banner\" id=\"test-banner\" role=\"note\" title=\"Signet is a practice version of Bitcoin whose coins have no value.\">TEST MODE: play money (signet). Nothing here is real.</div>"
    } else {
        "<div class=\"test-banner\" id=\"test-banner\" role=\"note\">REAL MONEY. Experimental: keep amounts small.</div>"
    };
    html = html.replacen(
        "<div class=\"test-banner hidden\" id=\"test-banner\" role=\"note\" title=\"Signet is a practice version of Bitcoin whose coins have no value.\">TEST MODE: play money (signet). Nothing here is real.</div>",
        banner_html,
        1,
    );
    html = html.replacen(
        "<span class=\"store\" id=\"store-name\">Loading…</span>",
        &format!(
            "<span class=\"store\" id=\"store-name\">{}</span>",
            escape_html(&store_name)
        ),
        1,
    );
    if let Some(ref label) = meta.item_label {
        html = html.replacen(
            "<div class=\"item-label hidden\" id=\"item-label\"></div>",
            &format!(
                "<div class=\"item-label\" id=\"item-label\">{}</div>",
                escape_html(label)
            ),
            1,
        );
    }
    if meta.had_contact {
        html = html.replacen(
            "<p id=\"checkout-footer\">Bitcoin payments cannot be reversed, so refunds are up to the store. We do not ask for an account or email, and we do not track you.</p>",
            "<p id=\"checkout-footer\">Bitcoin payments cannot be reversed, so refunds are up to the store. Your contact info is used only to fulfill your order and auto-deleted after 90 days. We do not track you.</p>",
            1,
        );
    }
    let is_underpaid = inv.status == crate::models::InvoiceStatus::Underpaid;
    let remaining_sats = (inv.amount_sats - inv.paid_sats).max(0);
    let payable = inv.status == crate::models::InvoiceStatus::Pending
        || (is_underpaid && topup_open && remaining_sats > 0);
    let sats_label = format_sats_plain(inv.amount_sats);
    let (big_amount, sub_sats) = if payable && is_underpaid {
        (
            format!("{} to go", format_sats_plain(remaining_sats)),
            format!(
                "{} of {sats_label} received",
                format_sats_plain(inv.paid_sats)
            ),
        )
    } else {
        match (inv.fiat_currency.as_deref(), inv.fiat_amount.as_deref()) {
            (Some(cur), Some(amt)) => (
                format!("{} {}", escape_html(cur), escape_html(amt)),
                format!("about {sats_label}"),
            ),
            _ => (sats_label, String::new()),
        }
    };
    html = html.replacen(
        "<div class=\"amount\" id=\"amount\">—</div>",
        &format!("<div class=\"amount\" id=\"amount\">{big_amount}</div>"),
        1,
    );
    html = html.replacen(
        "<div class=\"sats\" id=\"sats\"></div>",
        &format!("<div class=\"sats\" id=\"sats\">{sub_sats}</div>"),
        1,
    );
    let is_cart_retry = meta.retry_url.as_deref().is_some_and(is_cart_retry_url);
    let mut ssr_back: Option<(&str, String, bool)> = None;
    if payable {
        if let Some(href) = meta.retry_url.as_deref().or(meta.return_url.as_deref()) {
            let back_lbl = if is_cart_retry {
                "Back to your cart".to_string()
            } else {
                format!("Back to {store_name}")
            };
            ssr_back = Some((href, back_lbl, false));
        }
        let (rail_file, shown_code) = if is_underpaid {
            // A part-paid top-up can only be paid over Ark (Lightning carries the full amount).
            ("ark.svg", inv.ark_address.as_str())
        } else {
            match bolt11.as_deref() {
                Some(b) if !b.is_empty() => ("ln.svg", b),
                _ => ("ark.svg", inv.ark_address.as_str()),
            }
        };
        if is_underpaid {
            let rem_label = format_sats_plain(remaining_sats);
            html = html.replacen(
                "<div class=\"status\" id=\"status\" role=\"status\" aria-live=\"polite\">Waiting for your payment. This page updates by itself.</div>",
                &format!(
                    "<div class=\"status warn\" id=\"status\" role=\"status\" aria-live=\"polite\">Part paid: {rem_label} to go. Send the rest with Ark before the timer runs out.</div>"
                ),
                1,
            );
        }
        if rail_file == "ln.svg" && !shown_code.is_empty() {
            html = html.replacen(
                "<a class=\"btn primary hidden\" id=\"open-wallet\" href=\"#\">Open in my wallet app</a>",
                &format!(
                    "<a class=\"btn primary\" id=\"open-wallet\" href=\"lightning:{}\">Open in my wallet app</a>",
                    escape_html(shown_code)
                ),
                1,
            );
        }
        if rail_file == "ark.svg" && !shown_code.is_empty() {
            let due_label = format_sats_plain(if is_underpaid {
                remaining_sats
            } else {
                inv.amount_sats
            });
            html = html.replacen(
                "<div class=\"ark-amount hidden\" id=\"ark-amount\" role=\"note\">",
                "<div class=\"ark-amount\" id=\"ark-amount\" role=\"note\">",
                1,
            );
            html = html.replacen(
                "<p class=\"aa-num\" id=\"ark-sats\"></p>",
                &format!("<p class=\"aa-num\" id=\"ark-sats\">{due_label}</p>"),
                1,
            );
            html = html.replacen(
                "<button class=\"btn\" id=\"copy-btn\" type=\"button\">Copy invoice</button>",
                "<button class=\"btn primary\" id=\"copy-btn\" type=\"button\">Copy address</button>",
                1,
            );
        }
        if !shown_code.is_empty() {
            let qr_src = format!(
                "/i/{}/qr/{rail_file}?v={}",
                escape_html(&inv.id),
                qr_content_version(shown_code)
            );
            html = html.replacen(
                "<div class=\"qr\" id=\"qr\">Use the copy button below to pay.</div>",
                &format!(
                    "<div class=\"qr on\" id=\"qr\"><img alt=\"QR code for this payment\" src=\"{qr_src}\"></div>"
                ),
                1,
            );
            html = html.replacen(
                "<button class=\"address\" id=\"address\" type=\"button\" title=\"Tap to copy\">—</button>",
                &format!(
                    "<button class=\"address\" id=\"address\" type=\"button\" title=\"Tap to copy\">{}</button>",
                    escape_html(shown_code)
                ),
                1,
            );
        }
    } else {
        let (status_cls, status_msg): (&str, String) = match inv.status {
            crate::models::InvoiceStatus::Paid | crate::models::InvoiceStatus::Overpaid => {
                if meta.auto_return {
                    if let Some(href) = meta.return_url.as_deref() {
                        ssr_back = Some((href, format!("Done: return to {store_name}"), true));
                    }
                } else if let Some(href) = if is_cart_retry {
                    meta.return_url.as_deref().or(Some("/pay"))
                } else {
                    meta.retry_url.as_deref().or(meta.return_url.as_deref())
                } {
                    ssr_back = Some((href, format!("Back to {store_name}"), false));
                }
                let is_overpaid = inv.status == crate::models::InvoiceStatus::Overpaid;
                let contact_tail = if meta.is_store_order && meta.had_contact {
                    " They'll reach out using the contact info you provided."
                } else {
                    ""
                };
                let msg = match (is_overpaid, meta.is_store_order) {
                    (true, true) => format!(
                        "Payment received (you sent a little extra — please contact the store about the difference). The seller has been notified to fulfill your order — save your receipt below for your records.{contact_tail}"
                    ),
                    (true, false) => {
                        "Payment received (you sent a little extra — please contact the store about the difference).".to_string()
                    }
                    (false, true) => format!(
                        "Payment received. Thank you! The seller has been notified to fulfill your order — save your receipt below for your records.{contact_tail}"
                    ),
                    (false, false) => "Payment received. Thank you!".to_string(),
                };
                (" ok", msg)
            }
            crate::models::InvoiceStatus::Expired => {
                if inv.paid_sats > 0 {
                    if let Some(href) = meta.retry_url.as_deref().or(meta.return_url.as_deref()) {
                        let back_lbl = if is_cart_retry {
                            "Back to your cart".to_string()
                        } else {
                            format!("Back to {store_name}")
                        };
                        ssr_back = Some((href, back_lbl, false));
                    }
                    (
                        " warn",
                        format!(
                            "Part of your payment ({} of {}) arrived, but the payment window ran out before the rest arrived. Don't send more money here — contact the store and quote reference {} so they can refund what you sent or take it off your order.",
                            format_sats_plain(inv.paid_sats),
                            format_sats_plain(inv.amount_sats),
                            escape_html(&inv.id),
                        ),
                    )
                } else {
                    if let Some(href) = meta.retry_url.as_deref().or(meta.return_url.as_deref()) {
                        let retry_lbl = if is_cart_retry {
                            "Back to your cart to try again".to_string()
                        } else {
                            format!("Back to {store_name} to try again")
                        };
                        ssr_back = Some((href, retry_lbl, true));
                    }
                    if is_cart_retry {
                        (
                            " err",
                            "This payment request expired. Go back to your cart to start a new one."
                                .to_string(),
                        )
                    } else if meta.retry_url.is_some() {
                        (
                            " err",
                            "This payment request expired. Go back to the payment page to start a new one."
                                .to_string(),
                        )
                    } else {
                        (
                            " err",
                            "This payment request expired. Please start a new payment from the shop."
                                .to_string(),
                        )
                    }
                }
            }
            crate::models::InvoiceStatus::Cancelled => {
                if let Some(href) = meta.retry_url.as_deref().or(meta.return_url.as_deref()) {
                    let retry_lbl = if is_cart_retry {
                        "Back to your cart to try again".to_string()
                    } else {
                        format!("Back to {store_name} to try again")
                    };
                    ssr_back = Some((href, retry_lbl, true));
                }
                (" err", "This payment was cancelled.".to_string())
            }
            crate::models::InvoiceStatus::Underpaid => {
                if let Some(href) = meta.retry_url.as_deref().or(meta.return_url.as_deref()) {
                    let back_lbl = if is_cart_retry {
                        "Back to your cart".to_string()
                    } else {
                        format!("Back to {store_name}")
                    };
                    ssr_back = Some((href, back_lbl, false));
                }
                (
                    " warn",
                    format!(
                        "Part of your payment ({} of {}) arrived, but the rest did not arrive in time. Contact the store and quote reference {}. They can refund what you sent or take it off your order.",
                        format_sats_plain(inv.paid_sats),
                        format_sats_plain(inv.amount_sats),
                        escape_html(&inv.id),
                    ),
                )
            }
            crate::models::InvoiceStatus::Pending => unreachable!(),
        };
        html = html.replacen(
            "<section class=\"card\" id=\"pay-card\">",
            "<section class=\"card hidden\" id=\"pay-card\">",
            1,
        );
        html = html.replacen(
            "<div class=\"qr\" id=\"qr\">Use the copy button below to pay.</div>",
            "<div class=\"qr\" id=\"qr\"></div>",
            1,
        );
        html = html.replacen(
            "<div class=\"status\" id=\"status\" role=\"status\" aria-live=\"polite\">Waiting for your payment. This page updates by itself.</div>",
            &format!(
                "<div class=\"status{status_cls}\" id=\"status\" role=\"status\" aria-live=\"polite\">{status_msg}</div>"
            ),
            1,
        );
        if let Some(ref rurl) = receipt_url {
            let rcpt_cls = if meta.auto_return {
                "btn"
            } else {
                "btn primary"
            };
            html = html.replacen(
                "<p class=\"receipt-wrap hidden\" id=\"receipt-wrap\"><a class=\"btn\" id=\"receipt-link\" href=\"#\" target=\"_blank\" rel=\"noopener noreferrer\">View / save receipt</a></p>",
                &format!(
                    "<p class=\"receipt-wrap\" id=\"receipt-wrap\"><a class=\"{rcpt_cls}\" id=\"receipt-link\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">View / save receipt</a></p>",
                    escape_html(rurl)
                ),
                1,
            );
        }
    }
    if let Some((href, label, done)) = ssr_back {
        let cls = if done { " class=\"done\"" } else { "" };
        html = html.replacen(
            "<p class=\"back hidden\" id=\"back\"><a id=\"back-link\" href=\"#\"></a></p>",
            &format!(
                "<p class=\"back\" id=\"back\"><a id=\"back-link\"{cls} href=\"{}\">{}</a></p>",
                escape_html(href),
                escape_html(&label)
            ),
            1,
        );
    }

    respond_dynamic(
        &headers,
        "text/html; charset=utf-8",
        "private, no-store",
        html.into_bytes(),
    )
}

/// Bounded cache of generated QR SVGs keyed by the exact payload string.
/// Stores `Bytes` + precomputed `ETag` so cache hits neither copy SVG bytes
/// nor re-hash them, and cache misses generate off the async worker pool via
/// `spawn_blocking`.
struct CachedQr {
    at: Instant,
    svg: Bytes,
    etag: HeaderValue,
}

const QR_CACHE_MAX: usize = 512;
const QR_CACHE_TTL: Duration = Duration::from_secs(300);
static QR_CACHE: LazyLock<Mutex<HashMap<String, CachedQr>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

async fn qr_svg_cached(payload: String) -> Result<(Bytes, HeaderValue), AppError> {
    {
        let cache = QR_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(payload.as_str()) {
            if entry.at.elapsed() < QR_CACHE_TTL {
                return Ok((entry.svg.clone(), entry.etag.clone()));
            }
        }
    }
    let payload_for_task = payload.clone();
    let (svg, etag) = tokio::task::spawn_blocking(move || {
        let svg = crate::qr::svg(&payload_for_task)?;
        let etag = etag_header(svg.as_bytes());
        Ok::<_, &'static str>((Bytes::from(svg.into_bytes()), etag))
    })
    .await
    .map_err(|e| AppError::Internal(format!("qr task failed: {e}")))?
    .map_err(|e| AppError::Internal(e.into()))?;
    let mut cache = QR_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, entry| entry.at.elapsed() < QR_CACHE_TTL);
    if cache.len() >= QR_CACHE_MAX {
        cache.clear();
    }
    cache.insert(
        payload,
        CachedQr {
            at: Instant::now(),
            svg: svg.clone(),
            etag: etag.clone(),
        },
    );
    Ok((svg, etag))
}

/// Short deterministic cache-busting fingerprint (FNV-1a 32-bit, 8 hex chars)
/// for a payment string so refreshed BOLT11 invoices get a distinct
/// `/i/{id}/qr/{rail}.svg?v=<hash>` URL and SSR matches `assets/checkout.js`.
fn qr_content_version(payload: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for &b in payload.as_bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

/// Pure-Rust SVG QR endpoint (`GET /i/{id}/qr/ln.svg` or `/i/{id}/qr/ark.svg`).
/// Only serves QR codes while the invoice is actively payable, and refuses
/// Lightning QRs during a part-paid top-up (where paying BOLT11 would overpay).
pub async fn qr_svg(
    method: axum::http::Method,
    Path((id, rail)): Path<(String, String)>,
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    let allow_lazy_branta = method != axum::http::Method::HEAD
        && headers
            .get("sec-fetch-dest")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_none_or(|d| d.eq_ignore_ascii_case("image") || d.eq_ignore_ascii_case("empty"));

    let lookup_id = id.clone();
    let rail_for_db = rail.clone();
    let now = crate::util::now_unix();
    let found = app
        .db
        .call(move |c| {
            let Some(pub_inv) = invoice::get_public_with_flags(c, &lookup_id)? else {
                return Ok(None);
            };
            let inv = invoice::with_display_expiry(pub_inv.invoice, now);
            let is_underpaid = inv.status == crate::models::InvoiceStatus::Underpaid;
            let topup_closes = if is_underpaid {
                invoice::topup_closes_at(c, &inv)?
            } else {
                None
            };
            let topup_open = topup_closes.is_some_and(|t| now <= t);
            let payable = inv.status == crate::models::InvoiceStatus::Pending
                || (is_underpaid && topup_open && inv.amount_sats > inv.paid_sats);
            let bolt11 = if payable && rail_for_db == "ln.svg" {
                ln_bolt11(c, &inv.id)?
            } else {
                None
            };
            // Lazy per-rail Branta registration: invoices with Lightning only
            // register BOLT11 at creation, so viewing the Ark QR registers the
            // Ark address on demand (deduped in `branta_outbox`, pure SQLite,
            // zero network I/O, never fails QR rendering). Skip on `HEAD` probes
            // and skip when Branta is off.
            if allow_lazy_branta
                && payable
                && rail_for_db == "ark.svg"
                && !inv.ark_address.is_empty()
                && crate::branta::is_enabled(c).unwrap_or(false)
            {
                let branta_source = crate::branta::source_for_invoice_source(&pub_inv.source);
                let ark_exp = if is_underpaid {
                    topup_closes.unwrap_or(inv.expires_at).min(inv.expires_at)
                } else {
                    inv.expires_at
                };
                if let Err(err) = crate::branta::enqueue_for_invoice(
                    c,
                    &inv.id,
                    branta_source,
                    inv.amount_sats,
                    Some(&inv.ark_address),
                    None,
                    (ark_exp - now).max(60),
                    ark_exp,
                ) {
                    tracing::warn!(error = %err, "branta: failed lazy Ark enqueue");
                }
            }
            Ok(Some((inv, payable, is_underpaid, bolt11)))
        })
        .await?
        .ok_or(AppError::NotFound)?;

    let (inv, payable, is_underpaid, bolt11) = found;
    if !payable {
        return Err(AppError::NotFound);
    }

    let payload = match rail.as_str() {
        "ln.svg" => {
            if is_underpaid {
                return Err(AppError::NotFound);
            }
            bolt11.ok_or(AppError::NotFound)?
        }
        "ark.svg" => inv.ark_address,
        _ => return Err(AppError::NotFound),
    };
    if payload.is_empty() {
        return Err(AppError::NotFound);
    }
    let (svg, etag) = qr_svg_cached(payload).await?;
    let etag_str = etag.to_str().unwrap_or("");
    if if_none_match(&headers, etag_str) {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
                (ETAG, etag),
            ],
            (),
        )
            .into_response());
    }
    Ok((
        StatusCode::OK,
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("image/svg+xml; charset=utf-8"),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
            (ETAG, etag),
        ],
        svg,
    )
        .into_response())
}

/// Optional query parameters for `GET /i/{id}/json`.
#[derive(Debug, Default, serde::Deserialize)]
pub struct InvoiceJsonQuery {
    /// When `qr=0`, omit the inline SVG strings (`ark_qr_svg` and
    /// `lightning.qr_svg`) because the checkout page renders
    /// `/i/{id}/qr/{rail}.svg` directly. Absent or any other value keeps the
    /// full backwards-compatible payload.
    qr: Option<String>,
}

/// One payload for everything the page renders once.
pub async fn invoice_json(
    Path(id): Path<String>,
    Query(q): Query<InvoiceJsonQuery>,
    State(app): State<AppState>,
) -> Result<Response, AppError> {
    use axum::http::header::CACHE_CONTROL;
    use axum::response::IntoResponse;
    let now = crate::util::now_unix();
    let (
        inv,
        store_name,
        bolt11,
        topup_open,
        brand,
        receipt_url,
        is_pay_link,
        db_has_contact,
        cart_retry_spec,
    ) = app
        .db
        .call(move |c| {
            let Some(pub_inv) = invoice::get_public_with_flags(c, &id)? else {
                return Ok(None);
            };
            let inv = invoice::with_display_expiry(pub_inv.invoice, now);
            let bolt11 = ln_bolt11(c, &inv.id)?;
            let topup_open = if inv.status == crate::models::InvoiceStatus::Underpaid {
                invoice::topup_closes_at(c, &inv)?.is_some_and(|t| now <= t)
            } else {
                false
            };
            let brand = crate::brand::view(c)?;
            let receipt_url = best_effort_receipt_url(c, &inv);
            let is_pay_link = pub_inv.source == "pay_link";
            let cart_retry_spec = load_cart_retry_spec(c, &inv, is_pay_link);
            Ok(Some((
                inv,
                pub_inv.store_name,
                bolt11,
                topup_open,
                brand,
                receipt_url,
                is_pay_link,
                pub_inv.has_contact,
                cart_retry_spec,
            )))
        })
        .await?
        .ok_or(AppError::NotFound)?;

    let meta = parse_checkout_meta(&inv, is_pay_link, db_has_contact, cart_retry_spec);
    let usd_per_btc = app.usd_per_btc();

    let is_underpaid = inv.status == crate::models::InvoiceStatus::Underpaid;
    let payable = inv.status == crate::models::InvoiceStatus::Pending
        || (is_underpaid && topup_open && inv.amount_sats > inv.paid_sats);
    let ark_address = if payable {
        inv.ark_address.as_str()
    } else {
        ""
    };
    let include_qr = q.qr.as_deref() != Some("0");
    let ark_qr_svg = if include_qr && payable && !inv.ark_address.is_empty() {
        qr_svg_cached(inv.ark_address.clone())
            .await
            .ok()
            .map(|(svg, _)| svg)
    } else {
        None
    };
    let lightning = if payable && !is_underpaid {
        match bolt11 {
            Some(b) => {
                let qr_svg = if include_qr {
                    qr_svg_cached(b.clone()).await.ok().map(|(svg, _)| svg)
                } else {
                    None
                };
                Some(serde_json::json!({
                    "bolt11": b,
                    "fee_estimate_sat": meta.fee,
                    "qr_svg": qr_svg.as_deref().and_then(|s| std::str::from_utf8(s).ok()),
                }))
            }
            None => None,
        }
    } else {
        None
    };

    let remaining_sats = is_underpaid.then(|| inv.amount_sats.saturating_sub(inv.paid_sats).max(0));
    let topup_window_open = is_underpaid.then_some(topup_open && inv.amount_sats > inv.paid_sats);

    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("private, no-store"))],
        Json(serde_json::json!({
            "return_url": meta.return_url,
            "auto_return": meta.auto_return,
            "retry_url": meta.retry_url,
            "item_label": meta.item_label,
            "is_store_order": meta.is_store_order,
            "has_contact": meta.had_contact,
            "payable": payable,
            "store_name": store_name, "status": inv.status.as_str(), "amount_sats": inv.amount_sats,
            "paid_sats": inv.paid_sats,
            "remaining_sats": remaining_sats,
            "topup_window_open": topup_window_open,
            "fiat_currency": inv.fiat_currency, "fiat_amount": inv.fiat_amount,
            "ark_address": ark_address,
            "ark_qr_svg": ark_qr_svg.as_deref().and_then(|s| std::str::from_utf8(s).ok()),
            "expires_at_unix": inv.expires_at,
            "lightning": lightning,
            "test_mode": app.config.mode == "test",
            // For showing "(about $0.40)" next to sats; null when no price is known.
            "usd_per_btc": usd_per_btc,
            // The shop's own logo and accent colour, if the owner set them.
            "brand": brand,
            // Permanent unguessable buyer receipt link, present only once paid/overpaid (additive).
            "receipt_url": receipt_url,
        })),
    )
        .into_response())
}

/// What a checkout page may add to `/i/{id}/status` to be told the moment the
/// invoice changes instead of asking again every second.
#[derive(Debug, Default, serde::Deserialize)]
pub struct StatusWait {
    /// Hold the answer up to this many seconds (at most [`MAX_WAIT_SECS`]) while
    /// nothing has changed. Absent or 0: answer at once, as before.
    wait: Option<u64>,
    /// The status the page shows now (`pending`, `underpaid`, …).
    seen: Option<String>,
    /// The received sats the page shows now.
    got: Option<i64>,
}

/// The longest a status request is held open.
const MAX_WAIT_SECS: u64 = 25;
/// At most this many requests are held at once; beyond that they are answered
/// immediately with a `poll_after_ms` backoff hint.
const MAX_WAITERS: usize = 128;
/// At most this many concurrent long-poll waiters per client IP (prevents 1–2
/// IPs from saturating the shared 128-waiter pool).
const MAX_WAITERS_PER_IP: usize = 8;
/// At most this many concurrent long-poll waiters on one invoice (prevents
/// multi-IP flooding on a single unpaid invoice from saturating global waiters).
const MAX_WAITERS_PER_INVOICE: usize = 6;
/// Backoff hint (ms) returned when a long-poll slot is unavailable so checkout
/// pages poll every ~4 s instead of amplifying into 1 req/s bursts.
const WAITERS_FULL_POLL_AFTER_MS: u64 = 4_000;

pub(crate) static WAITERS: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_WAITERS)));

#[derive(Default)]
struct WaiterCounts {
    per_ip: std::collections::HashMap<String, usize>,
    per_invoice: std::collections::HashMap<String, usize>,
}

static WAITER_COUNTS: std::sync::LazyLock<std::sync::Mutex<WaiterCounts>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(WaiterCounts::default()));

struct WaiterGuard {
    _global: tokio::sync::OwnedSemaphorePermit,
    ip: String,
    invoice_id: String,
}

impl WaiterGuard {
    fn try_acquire(ip: String, invoice_id: String) -> Option<Self> {
        let mut counts = WAITER_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        if counts.per_ip.get(&ip).copied().unwrap_or(0) >= MAX_WAITERS_PER_IP
            || counts.per_invoice.get(&invoice_id).copied().unwrap_or(0) >= MAX_WAITERS_PER_INVOICE
        {
            return None;
        }
        let global = WAITERS.clone().try_acquire_owned().ok()?;
        *counts.per_ip.entry(ip.clone()).or_insert(0) += 1;
        *counts.per_invoice.entry(invoice_id.clone()).or_insert(0) += 1;
        Some(Self {
            _global: global,
            ip,
            invoice_id,
        })
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut counts = WAITER_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = counts.per_ip.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                counts.per_ip.remove(&self.ip);
            }
        }
        if let Some(n) = counts.per_invoice.get_mut(&self.invoice_id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                counts.per_invoice.remove(&self.invoice_id);
            }
        }
    }
}

/// Does the answer still say what the page already shows?
fn unchanged(body: &serde_json::Value, q: &StatusWait) -> bool {
    q.seen.is_some()
        && q.seen.as_deref() == body["status"].as_str()
        && q.got
            .is_none_or(|g| Some(g) == body["received_sats"].as_i64())
}

/// The invoice's status for the checkout page. Asked with `?wait=25&seen=pending&got=0`
/// it is held until the invoice changes (a payment is credited: see
/// [`crate::wake::invoice_changed`]) or the wait runs out, so the page hears about a
/// payment at once. Without `wait` it answers at once (older pages poll ~1/s).
pub async fn status(
    Path(id): Path<String>,
    Query(q): Query<StatusWait>,
    State(app): State<AppState>,
    headers: HeaderMap,
    admission: Option<axum::Extension<crate::routes::AdmissionSlot>>,
    extensions: axum::http::Extensions,
) -> Result<Response, AppError> {
    use axum::http::header::CACHE_CONTROL;
    use axum::response::IntoResponse;

    let ip_key = crate::ratelimit::client_ip(&headers, &extensions, app.config.trust_proxy_headers);
    drop(extensions);

    let reply = |body: serde_json::Value| {
        (
            [(CACHE_CONTROL, HeaderValue::from_static("private, no-store"))],
            Json(body),
        )
            .into_response()
    };
    // Listen before the first read, so a change in between is not missed.
    let mut changes = crate::wake::invoice_watch(&id);
    // The all-invoices signal is kept for older callers/tests that call
    // wake::invoice_changed(); normal watcher updates use the per-invoice one.
    let mut all_changes = crate::wake::invoices();
    let mut stopping = crate::wake::shutdown();
    let mut body = status_body(&app, id.clone()).await?;
    // Terminal invoices can never change again: answer immediately without
    // occupying a long-poll waiter slot. An underpaid invoice whose top-up
    // window has already closed is terminal too.
    let terminal = match body["status"].as_str() {
        Some("pending") => false,
        Some("underpaid") => body["topup_window_open"].as_bool() == Some(false),
        _ => true,
    };
    let mut wait = q.wait.unwrap_or(0).min(MAX_WAIT_SECS);
    // Answer just after the invoice (or its top-up window) runs out, so the page
    // shows "expired" on time rather than at the end of the wait.
    let now = crate::util::now_unix();
    for key in ["expires_at_unix", "topup_closes_at_unix"] {
        if let Some(t) = body[key].as_i64().filter(|t| *t >= now) {
            wait = wait.min(u64::try_from(t - now + 1).unwrap_or(1));
        }
    }
    if terminal || wait == 0 || !unchanged(&body, &q) || *stopping.borrow() {
        return Ok(reply(body));
    }
    let Some(_slot) = WaiterGuard::try_acquire(ip_key, id.clone()) else {
        body["poll_after_ms"] = serde_json::json!(WAITERS_FULL_POLL_AFTER_MS);
        return Ok(reply(body));
    };
    // Release the global request admission slot before parking so idle
    // long-poll waiters (bounded separately by `WAITERS`) cannot 503 admin or
    // checkout routes.
    if let Some(axum::Extension(slot)) = admission {
        slot.release();
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(wait);
    loop {
        let changed = tokio::select! {
            changed = tokio::time::timeout_at(deadline, changes.changed()) => changed,
            changed = tokio::time::timeout_at(deadline, all_changes.changed()) => changed,
            _ = stopping.changed() => break,
        };
        body = status_body(&app, id.clone()).await?;
        // Timed out, or this invoice changed: answer.
        if !matches!(changed, Ok(Ok(()))) || !unchanged(&body, &q) {
            break;
        }
    }
    Ok(reply(body))
}

async fn status_body(app: &AppState, id: String) -> Result<serde_json::Value, AppError> {
    let now = crate::util::now_unix();
    let (inv, receipt_url, topup_closes_at) = app
        .db
        .call(move |c| {
            let Some(inv) = invoice::get_by_id(c, &id)? else {
                return Ok(None);
            };
            let inv = invoice::with_display_expiry(inv, now);
            let receipt_url = best_effort_receipt_url(c, &inv);
            let topup_closes_at = if inv.status == crate::models::InvoiceStatus::Underpaid {
                invoice::topup_closes_at(c, &inv)?
            } else {
                None
            };
            Ok(Some((inv, receipt_url, topup_closes_at)))
        })
        .await?
        .ok_or(AppError::NotFound)?;
    // Part-paid invoices: how much has arrived, how much is still missing and
    // whether a top-up is still accepted, so the page can say so honestly.
    // Additive: older pages ignore these fields.
    let underpaid = inv.status == crate::models::InvoiceStatus::Underpaid;
    let now = crate::util::now_unix();
    Ok(serde_json::json!({
        "status": inv.status.as_str(),
        "amount_sats": inv.amount_sats,
        "received_sats": inv.paid_sats,
        "remaining_sats": underpaid.then(|| (inv.amount_sats - inv.paid_sats).max(0)),
        "topup_window_open": underpaid.then(|| topup_closes_at.is_some_and(|t| now <= t)),
        "topup_closes_at_unix": topup_closes_at,
        "expires_at_unix": inv.expires_at,
        "receipt_url": receipt_url,
    }))
}

fn best_effort_receipt_url(
    conn: &rusqlite::Connection,
    inv: &crate::models::Invoice,
) -> Option<String> {
    match crate::receipts::get_or_create_for_paid(conn, inv) {
        Ok(Some(token)) => Some(crate::receipts::receipt_path(&token)),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(error = %err, "could not load or mint buyer receipt token");
            None
        }
    }
}

/// Public, unauthenticated buyer receipt page (`GET /r/{token}`).
/// Only serves non-revoked receipts for paid/overpaid invoices; never cached
/// and never indexed by search engines.
pub async fn receipt(
    Path(token): Path<String>,
    State(app): State<AppState>,
) -> Result<Response, AppError> {
    use axum::http::{
        header::{CACHE_CONTROL, CONTENT_TYPE, REFERRER_POLICY},
        HeaderName, StatusCode,
    };
    use axum::response::IntoResponse;

    if !crate::receipts::looks_like_token(&token) {
        return Ok(receipt_unavailable_response());
    }
    let found = app
        .db
        .call(move |c| {
            let Some(view) = crate::receipts::lookup_by_token(c, &token)? else {
                return Ok(None);
            };
            let brand = crate::brand::view(c)?;
            let show_store_link = if view.is_pay_link && crate::pay_links::is_enabled(c)? {
                match crate::store::first(c)? {
                    Some(st) => crate::pay_links::has_any_visible_public(
                        c,
                        &st.id,
                        crate::util::now_unix(),
                    )?,
                    None => false,
                }
            } else {
                false
            };
            Ok(Some((view, brand, show_store_link)))
        })
        .await?;
    let Some((view, brand, show_store_link)) = found else {
        return Ok(receipt_unavailable_response());
    };

    let html = crate::receipts::render_receipt_html_with_store_link(
        &view,
        app.config.mode == "test",
        brand["logo"].as_str(),
        show_store_link,
    );
    Ok((
        StatusCode::OK,
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
            (REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
            (
                HeaderName::from_static("x-robots-tag"),
                HeaderValue::from_static("noindex, nofollow"),
            ),
        ],
        html,
    )
        .into_response())
}

/// Friendly HTML 404 for `/r/{token}` (same answer for malformed, unknown,
/// revoked, or unpaid links; no-store and never indexed).
fn receipt_unavailable_response() -> Response {
    use axum::http::{
        header::{CACHE_CONTROL, CONTENT_TYPE, REFERRER_POLICY},
        HeaderName, StatusCode,
    };
    use axum::response::IntoResponse;

    (
        StatusCode::NOT_FOUND,
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
            (REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
            (
                HeaderName::from_static("x-robots-tag"),
                HeaderValue::from_static("noindex, nofollow"),
            ),
        ],
        crate::receipts::render_receipt_unavailable_html(),
    )
        .into_response()
}

/// The BOLT11 issued for this invoice, if any. (The Byte Store correlates
/// LN payments by payment_hash, and barkd's history metadata carries ours
/// too — a future option for LN-native attribution. No change now: EBP
/// attributes by till-issued addresses/VTXOs.)
fn ln_bolt11(conn: &rusqlite::Connection, invoice_id: &str) -> Result<Option<String>, AppError> {
    let now = crate::util::now_unix();
    let raw: Option<String> = conn
        .query_row(
            "SELECT bolt11 FROM ln_invoices WHERE invoice_id = ?1",
            [invoice_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.filter(|b| crate::manual_invoice::bolt11_expires_at(b).is_none_or(|exp| exp > now)))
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

    #[test]
    fn escape_html_encodes_all_five_special_characters() {
        assert_eq!(
            escape_html(r#"<script>alert("a&b's")</script>"#),
            "&lt;script&gt;alert(&quot;a&amp;b&#39;s&quot;)&lt;/script&gt;"
        );
        assert_eq!(escape_html("plain text 123"), "plain text 123");
    }

    #[tokio::test]
    async fn qr_svg_cached_reuses_bytes_and_etag_on_hit() {
        let payload = "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqcachetest".to_string();
        let (svg1, etag1) = qr_svg_cached(payload.clone()).await.unwrap();
        let (svg2, etag2) = qr_svg_cached(payload).await.unwrap();
        assert_eq!(
            svg1.as_ptr(),
            svg2.as_ptr(),
            "cache hit must share the Bytes buffer without copying the SVG"
        );
        assert_eq!(etag1, etag2);
        assert!(svg1.starts_with(b"<svg "));
    }

    #[tokio::test]
    async fn invoice_json_omits_inline_qr_svg_only_when_qr_zero() {
        let db = Db::open(":memory:").unwrap();
        let inv_id = db
            .call(|c| {
                let (s, _, _) = crate::store::create(c, "QR Test Shop", None)?;
                let now = crate::util::now_unix();
                invoice::insert(
                    c,
                    &invoice::NewInvoice {
                        id: "inv_qr_optout".into(),
                        store_id: s.id,
                        order_id: Some("ord-qr".into()),
                        amount_sats: 2_500,
                        fiat_currency: None,
                        fiat_amount: None,
                        rate: None,
                        rate_source: None,
                        rate_locked_at: None,
                        ark_address: "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq".into(),
                        expires_at: now + 600,
                        confs_required: 1,
                        metadata_json: "{}".into(),
                    },
                )?;
                invoice::set_lightning_invoice(
                    c,
                    "inv_qr_optout",
                    "lntbs2500n1pqrtestinvoiceqrtestinvoice",
                    None,
                )?;
                Ok("inv_qr_optout".to_string())
            })
            .await
            .unwrap();

        let state = AppState {
            db,
            config: Arc::new(Config::default()),
            rates: Arc::new(RateService::new()),
            wallet: Arc::new(StubWallet::new()),
            webhooks: Arc::new(WebhookEmitter::new(5)),
            pow: crate::pow::PowTracker::new(),
            logo_cache: crate::routes::brand::LogoCache::new(),
            pay_link_image_cache: crate::routes::pay_links::PayLinkImageCache::new(),
        };

        let parse_json = |resp: Response| async move {
            let bytes = axum::body::to_bytes(resp.into_body(), 256 * 1024)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        };

        // Default (no `?qr=`): exact legacy payload with both inline SVGs.
        let default_resp = invoice_json(
            Path(inv_id.clone()),
            Query(InvoiceJsonQuery::default()),
            State(state.clone()),
        )
        .await
        .unwrap();
        let default_body = parse_json(default_resp).await;
        assert!(default_body["ark_qr_svg"]
            .as_str()
            .is_some_and(|s| s.starts_with("<svg ")));
        assert!(default_body["lightning"]["qr_svg"]
            .as_str()
            .is_some_and(|s| s.starts_with("<svg ")));

        // `?qr=1`: also includes both inline SVGs.
        let explicit_one = invoice_json(
            Path(inv_id.clone()),
            Query(InvoiceJsonQuery {
                qr: Some("1".into()),
            }),
            State(state.clone()),
        )
        .await
        .unwrap();
        let one_body = parse_json(explicit_one).await;
        assert!(one_body["ark_qr_svg"]
            .as_str()
            .is_some_and(|s| s.starts_with("<svg ")));
        assert!(one_body["lightning"]["qr_svg"]
            .as_str()
            .is_some_and(|s| s.starts_with("<svg ")));

        // `?qr=0`: omits inline SVG strings while preserving addresses & BOLT11.
        let optout_resp = invoice_json(
            Path(inv_id),
            Query(InvoiceJsonQuery {
                qr: Some("0".into()),
            }),
            State(state),
        )
        .await
        .unwrap();
        let optout_body = parse_json(optout_resp).await;
        assert!(optout_body["ark_qr_svg"].is_null());
        assert!(optout_body["lightning"]["qr_svg"].is_null());
        assert_eq!(
            optout_body["ark_address"],
            "ark1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"
        );
        assert_eq!(
            optout_body["lightning"]["bolt11"],
            "lntbs2500n1pqrtestinvoiceqrtestinvoice"
        );
    }

    #[test]
    fn qr_content_version_matches_checkout_js_fnv1a() {
        assert_eq!(qr_content_version(""), "811c9dc5");
        assert_eq!(
            qr_content_version("lntbs2500n1pqrtestinvoiceqrtestinvoice"),
            "5825079e"
        );
        assert_ne!(
            qr_content_version("lntbs2500n1pqrtestinvoiceqrtestinvoice"),
            qr_content_version("lntbs2500n1pqrtestinvoiceqrtestinvoicf")
        );
    }
}
