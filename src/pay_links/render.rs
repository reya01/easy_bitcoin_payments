use std::collections::HashMap;

use crate::display::{escape_html, format_commas as format_sats};

use super::*;

/// Shared SSR document shell for `/pay`, `/pay/{slug}`, `/pay/cart`, and
/// `/pay/*` notice pages (zero inline scripts or styles, strict CSP).
struct PayShell<'a> {
    page_title: &'a str,
    main_open: &'a str,
    is_test_mode: bool,
    logo_html: &'a str,
    safe_store: &'a str,
    subtitle: &'a str,
    footer_left: &'a str,
    footer_right: &'a str,
    scripts: &'a str,
}

fn render_pay_shell(shell: PayShell<'_>, sheet_body: &str) -> String {
    let pay_css_v = crate::routes::page_assets::pay_css_etag_hex();
    let test_banner = if shell.is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
<meta name=\"color-scheme\" content=\"light dark\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>{}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css?v={}\">\n\
</head>\n\
<body>\n\
{}\n\
{}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{}<div><h1>{}</h1><div class=\"sub\">{}</div></div></div></header>\n\
{}\
<footer><span>{}</span><span>{}</span></footer>\n\
</article>\n\
</main>\n\
{}\
</body>\n\
</html>",
        shell.page_title,
        pay_css_v,
        shell.main_open,
        test_banner,
        shell.logo_html,
        shell.safe_store,
        shell.subtitle,
        sheet_body,
        shell.footer_left,
        shell.footer_right,
        shell.scripts,
    )
}

/// Normalize a merchant-chosen button label for the copy-paste website button.
/// Strips control characters, collapses whitespace runs to single spaces, caps
/// at [`MAX_BUTTON_LABEL_LEN`] characters, and falls back to
/// [`DEFAULT_BUTTON_LABEL`] when blank.
pub fn clean_button_label(raw: &str) -> String {
    let mut out = String::new();
    let mut in_space = true;
    for c in raw.chars() {
        if c.is_control() {
            continue;
        }
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return DEFAULT_BUTTON_LABEL.to_string();
    }
    trimmed.chars().take(MAX_BUTTON_LABEL_LEN).collect()
}

fn build_pay_link_url(public_base: &str, slug: &str) -> Option<String> {
    let clean_slug = validate_slug(slug).ok()?;
    let base = public_base.trim().trim_end_matches('/');
    let url = format!("{base}/pay/{clean_slug}");
    if !crate::routes::invoices::valid_return_url(&url) {
        return None;
    }
    Some(url)
}

/// Build a zero-JavaScript, plain HTML `<a>` button snippet for a Pay Page.
///
/// Works on any static website, blog, newsletter, or profile page with no
/// third-party scripts or plugins. Carries an inert `data-ebp-pay="<slug>"`
/// attribute so future opt-in embeds (v1.1) can enhance the same pasted HTML
/// without breaking existing buttons.
pub fn website_button_html(
    public_base: &str,
    slug: &str,
    label: &str,
    accent: Option<&str>,
) -> Option<String> {
    let clean_slug = validate_slug(slug).ok()?;
    let url = build_pay_link_url(public_base, &clean_slug)?;
    let bg = accent
        .and_then(crate::brand::valid_accent)
        .unwrap_or_else(|| DEFAULT_BUTTON_ACCENT.to_string());
    let fg = crate::brand::on_accent(&bg);
    let text = escape_html(&clean_button_label(label));
    let safe_url = escape_html(&url);
    Some(format!(
        "<a href=\"{safe_url}\" target=\"_blank\" rel=\"noopener noreferrer\" data-ebp-pay=\"{clean_slug}\" style=\"display:inline-block;padding:12px 20px;background:{bg};color:{fg};font-family:system-ui,-apple-system,sans-serif;font-weight:600;font-size:16px;line-height:1.2;border-radius:10px;text-decoration:none\">{text}</a>"
    ))
}

/// Build a plain Markdown link snippet for a Pay Page (for newsletters, docs,
/// GitHub, Notion, or Substack).
pub fn website_button_markdown(public_base: &str, slug: &str, label: &str) -> Option<String> {
    let url = build_pay_link_url(public_base, slug)?;
    let cleaned = clean_button_label(label);
    let mut escaped = String::with_capacity(cleaned.len());
    for c in cleaned.chars() {
        match c {
            '\\' | '[' | ']' => {
                escaped.push('\\');
                escaped.push(c);
            }
            _ => escaped.push(c),
        }
    }
    Some(format!("[{escaped}]({url})"))
}

/// Format a fiat amount string with two decimal places for standard fiat
/// currencies (`"1"` → `"1.00"`, `"1.5"` → `"1.50"`, `"1.25"` → `"1.25"`),
/// while keeping zero-decimal `JPY` whole (`"500"` → `"500"`).
/// Uses pure string manipulation so there is zero floating-point rounding drift.
pub fn format_fiat_amount(currency: &str, amt: &str) -> String {
    let t = amt.trim();
    if currency.eq_ignore_ascii_case("JPY") {
        if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
            let trimmed = t.trim_start_matches('0');
            return if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            };
        }
        return t.to_string();
    }
    let mut parts = t.split('.');
    let whole_raw = parts.next().unwrap_or("");
    let frac_opt = parts.next();
    if parts.next().is_some()
        || whole_raw.is_empty()
        || !whole_raw.bytes().all(|b| b.is_ascii_digit())
    {
        return t.to_string();
    }
    let whole = whole_raw.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    match frac_opt {
        None => format!("{whole}.00"),
        Some(f) if f.len() == 1 && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{whole}.{f}0")
        }
        Some(f) if f.len() == 2 && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{whole}.{f}")
        }
        Some(_) => t.to_string(),
    }
}

pub(super) fn format_display_amount(currency: &str, amt: &str) -> String {
    if currency == "SATS" {
        if let Ok(n) = amt.parse::<i64>() {
            return format!("{} sats", format_sats(n));
        }
        format!("{amt} sats")
    } else {
        format!("{currency} {}", format_fiat_amount(currency, amt))
    }
}

fn logo_markup(logo_url: Option<&str>) -> String {
    match logo_url.filter(|u| u.starts_with("/brand/logo")) {
        Some(u) => format!("<img class=\"logo\" src=\"{}\" alt=\"\">", escape_html(u)),
        None => "<span class=\"dot\" aria-hidden=\"true\"></span>".to_string(),
    }
}

fn is_safe_version(ver: &str) -> bool {
    !ver.is_empty()
        && ver.len() <= 32
        && ver
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Build strictly validated same-origin item photo paths (`/pay/{slug}/image?v=...`
/// for slot 0, `/pay/{slug}/image?n={slot}&v=...` for slots `1..=4`).
fn safe_image_srcs(link: &PayLink) -> Vec<String> {
    let Ok(clean_slug) = validate_slug(&link.slug) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if !link.image_versions.is_empty() {
        for (idx, raw) in link
            .image_versions
            .iter()
            .take(MAX_PHOTOS_PER_LINK)
            .enumerate()
        {
            let ver = raw.trim();
            if !is_safe_version(ver) {
                continue;
            }
            if idx == 0 {
                out.push(format!("/pay/{clean_slug}/image?v={ver}"));
            } else {
                out.push(format!("/pay/{clean_slug}/image?n={idx}&v={ver}"));
            }
        }
    } else if let Some(ver) = link
        .image_version
        .as_deref()
        .map(str::trim)
        .filter(|v| is_safe_version(v))
    {
        out.push(format!("/pay/{clean_slug}/image?v={ver}"));
    }
    out
}

/// Build a strictly validated same-origin cover photo path (`/pay/{slug}/image?v={ver}`).
pub(super) fn safe_image_src(link: &PayLink) -> Option<String> {
    safe_image_srcs(link).into_iter().next()
}

/// Render either the single hero photo (unchanged markup) or an accessible
/// multi-photo gallery (up to 5 photos, works with JS off via `<a href>`).
fn render_gallery_html(srcs: &[String]) -> String {
    if srcs.is_empty() {
        return String::new();
    }
    if srcs.len() == 1 {
        return format!("<img class=\"item-hero\" src=\"{}\" alt=\"\">\n", srcs[0]);
    }
    let total = srcs.len();
    let mut out = format!(
        "<div class=\"gallery\" data-gallery data-total=\"{total}\">\n\
<div class=\"gallery-stage\">\n\
<img class=\"item-hero\" id=\"item-hero-img\" src=\"{}\" alt=\"\">\n\
<button type=\"button\" class=\"gallery-nav gallery-prev hidden\" data-gallery-prev aria-label=\"Previous photo\">‹</button>\n\
<button type=\"button\" class=\"gallery-nav gallery-next hidden\" data-gallery-next aria-label=\"Next photo\">›</button>\n\
<span class=\"gallery-count\" id=\"gallery-count\" aria-live=\"polite\">1 / {total}</span>\n\
</div>\n\
<div class=\"gallery-thumbs\" role=\"group\" aria-label=\"Product photos\">\n",
        srcs[0]
    );
    for (idx, src) in srcs.iter().enumerate() {
        let active_cls = if idx == 0 { " is-active" } else { "" };
        let aria_cur = if idx == 0 {
            " aria-current=\"true\""
        } else {
            ""
        };
        let num = idx + 1;
        out.push_str(&format!(
            "<a class=\"gallery-thumb{active_cls}\" href=\"{src}\" data-gallery-thumb=\"{idx}\" data-src=\"{src}\" aria-label=\"Photo {num} of {total}\"{aria_cur}><img src=\"{src}\" alt=\"\" loading=\"lazy\"></a>\n"
        ));
    }
    out.push_str("</div>\n</div>\n");
    out
}

/// Render custom checkout form questions for one Pay Page (`prefix = None` on
/// `/pay/{slug}` -> `q_{id}`, or `prefix = Some(slug)` on `/pay/cart` -> `q_{slug}__{id}`).
fn render_questions_fields(
    questions: &[CustomQuestion],
    slug_prefix: Option<&str>,
    saved: Option<&HashMap<String, String>>,
) -> String {
    if questions.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let fp = questions_fingerprint(questions);
    let ver_name = match slug_prefix {
        Some(slug) => format!("q_ver_{}", escape_html(slug)),
        None => "q_ver".to_string(),
    };
    out.push_str(&format!(
        "<input type=\"hidden\" name=\"{ver_name}\" value=\"{fp}\">\n"
    ));
    for q in questions {
        let field_name = match slug_prefix {
            Some(slug) => format!("q_{}__{}", escape_html(slug), escape_html(&q.id)),
            None => format!("q_{}", escape_html(&q.id)),
        };
        let safe_label = escape_html(&q.label);
        let req_attr = if q.required { " required" } else { "" };
        let req_marker = if q.required {
            "<span class=\"req-mark\" aria-hidden=\"true\"> *</span>"
        } else {
            " (optional)"
        };
        let prev_val = saved
            .and_then(|map| map.get(&field_name))
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        out.push_str(&format!(
            "<label class=\"lbl\" for=\"{field_name}\">{safe_label}{req_marker}</label>\n"
        ));
        if q.kind == "select" {
            out.push_str(&format!(
                "<select id=\"{field_name}\" name=\"{field_name}\"{req_attr}>\n<option value=\"\">Choose one…</option>\n"
            ));
            for opt in &q.options {
                let safe_opt = escape_html(opt);
                let sel = if prev_val == Some(opt.as_str()) {
                    " selected"
                } else {
                    ""
                };
                out.push_str(&format!(
                    "<option value=\"{safe_opt}\"{sel}>{safe_opt}</option>\n"
                ));
            }
            out.push_str("</select>\n");
        } else {
            let val_attr = prev_val
                .map(|s| {
                    let cut: String = s.chars().take(MAX_QUESTION_ANSWER_LEN).collect();
                    format!(" value=\"{}\"", escape_html(&cut))
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "<input id=\"{field_name}\" name=\"{field_name}\" type=\"text\" maxlength=\"{MAX_QUESTION_ANSWER_LEN}\" autocomplete=\"off\"{val_attr}{req_attr}>\n"
            ));
        }
    }
    out
}

/// Render the waitlist signup box shown on Scheduled drops or Sold-out items
/// when `link.allow_waitlist` is enabled.
fn render_waitlist_section(safe_slug: &str, is_drop: bool, opts: &RenderLinkOpts<'_>) -> String {
    if let Some(status) = opts.waitlist_status {
        let msg = match status {
            "already" => "You're already on the waitlist — we'll notify you when it's available.",
            "full" => "This waitlist is full right now. Please check back later.",
            _ => "You're on the waitlist! The seller will notify you when this item is available.",
        };
        let cls = if status == "full" {
            "cart-notice"
        } else {
            "waitlist-ok"
        };
        return format!("<div class=\"{cls}\" role=\"status\">{msg}</div>\n");
    }
    let pow_attr = match opts.pow {
        Some(c) => format!(" data-pow-bits=\"{}\"", c.difficulty),
        None => String::new(),
    };
    let pow_disabled = if opts.pow.is_some() { " disabled" } else { "" };
    let pow_hidden = match opts.pow {
        Some(c) => format!(
            "<input type=\"hidden\" name=\"pow_challenge\" value=\"{}\" autocomplete=\"off\">\n\
<input type=\"hidden\" name=\"pow_nonce\" id=\"pow-nonce\" value=\"\" autocomplete=\"off\">\n\
<noscript><div class=\"err\" role=\"alert\">This waitlist form needs JavaScript for a quick anti-spam check. Enable JavaScript and reload.</div></noscript>\n",
            escape_html(&c.token)
        ),
        None => String::new(),
    };
    let pow_status = if opts.pow.is_some() {
        "<p class=\"muted\" id=\"pow-status\" role=\"status\" aria-live=\"polite\">Quick anti-spam check…</p>\n"
    } else {
        ""
    };
    let email_val = opts
        .contact_email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let cut: String = s.chars().take(MAX_CONTACT_EMAIL_LEN).collect();
            format!(" value=\"{}\"", escape_html(&cut))
        })
        .unwrap_or_default();
    let handle_val = opts
        .contact_handle
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let cut: String = s.chars().take(MAX_CONTACT_HANDLE_LEN).collect();
            format!(" value=\"{}\"", escape_html(&cut))
        })
        .unwrap_or_default();
    let heading = if is_drop {
        "Get notified when this drop opens"
    } else {
        "Get notified if this restocks"
    };
    let btn_label = if is_drop {
        "Notify me when it drops"
    } else {
        "Join restock waitlist"
    };
    format!(
        "<form method=\"post\" action=\"/pay/{safe_slug}/waitlist\" class=\"waitlist-form\"{pow_attr}>\n\
{pow_hidden}\
<fieldset class=\"contact-box\">\n\
<legend class=\"contact-legend\">{heading} (enter email or handle)</legend>\n\
<label class=\"lbl\" for=\"contact_email\">Email address</label>\n\
<input id=\"contact_email\" name=\"contact_email\" type=\"email\" maxlength=\"{MAX_CONTACT_EMAIL_LEN}\" autocomplete=\"email\" autocapitalize=\"none\" autocorrect=\"off\" placeholder=\"you@example.com\"{email_val}>\n\
<div class=\"contact-or\" aria-hidden=\"true\"><span>or</span></div>\n\
<label class=\"lbl\" for=\"contact_handle\">Or X @handle / Nostr npub for White Noise chat</label>\n\
<input id=\"contact_handle\" name=\"contact_handle\" type=\"text\" maxlength=\"{MAX_CONTACT_HANDLE_LEN}\" autocomplete=\"off\" autocapitalize=\"none\" autocorrect=\"off\" spellcheck=\"false\" placeholder=\"@yourhandle or npub1…\"{handle_val}>\n\
<p class=\"contact-hint\">Encrypted at rest, used only for this item's notification, and automatically deleted after {CONTACT_RETENTION_DAYS} days.</p>\n\
</fieldset>\n\
{pow_status}\
<button class=\"btn primary\" type=\"submit\"{pow_disabled}>{btn_label}</button>\n\
</form>\n"
    )
}

/// Server-side rendered HTML for `GET /pay` (directory of active payment links).
/// Strict CSP-compliant: zero inline `<style>`, `<script>`, or `style=""`.
pub fn render_directory_html(
    store_name: &str,
    logo_url: Option<&str>,
    links: &[PayLink],
    is_test_mode: bool,
) -> String {
    render_directory_html_at(store_name, logo_url, links, is_test_mode, None)
}

/// Server-side rendered storefront catalog grid for `GET /pay`, evaluating
/// optional `opens_at` / `closes_at` timestamps against `now` when supplied.
/// Strict CSP-compliant: zero inline `<style>`, `<script>`, or `style=""`.
pub fn render_directory_html_at(
    store_name: &str,
    logo_url: Option<&str>,
    links: &[PayLink],
    is_test_mode: bool,
    now: Option<i64>,
) -> String {
    render_directory_html_with_opts(store_name, logo_url, links, is_test_mode, false, now)
}

/// Server-side rendered storefront catalog grid for `GET /pay` with full runtime
/// options (including global pause state and availability clock).
/// Strict CSP-compliant: zero inline `<style>`, `<script>`, or `style=""`.
pub fn render_directory_html_with_opts(
    store_name: &str,
    logo_url: Option<&str>,
    links: &[PayLink],
    is_test_mode: bool,
    paused: bool,
    now: Option<i64>,
) -> String {
    render_directory_html_full(store_name, logo_url, links, is_test_mode, paused, now, None)
}

/// Server-side rendered storefront catalog grid for `GET /pay` with full runtime
/// options including `server_max_sats` for fixed-SATS cart quantity caps.
/// Strict CSP-compliant: zero inline `<style>`, `<script>`, or `style=""`.
pub fn render_directory_html_full(
    store_name: &str,
    logo_url: Option<&str>,
    links: &[PayLink],
    is_test_mode: bool,
    paused: bool,
    now: Option<i64>,
    server_max_sats: Option<i64>,
) -> String {
    let safe_store = escape_html(store_name);
    let logo = logo_markup(logo_url);
    let paused_html = if paused {
        "<div class=\"err\" role=\"alert\">Payments are paused right now. Please try again later.</div>\n"
    } else {
        ""
    };
    let main_open = if links.len() <= 1 {
        "<main>"
    } else {
        "<main class=\"store-main\">"
    };
    let clock = now.unwrap_or(0);
    // Keep single-item stores, tip jars, and mixed single-currency items
    // uncluttered: only enable cart controls when at least 2 buyable
    // fixed-price items share the same currency and the server is not paused.
    let mut eligible_by_currency: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    if !paused {
        for l in links {
            if is_cart_eligible(l, clock)
                && effective_cart_max_quantity(l, clock, server_max_sats) > 0
            {
                *eligible_by_currency
                    .entry(l.currency.to_ascii_uppercase())
                    .or_insert(0) += 1;
            }
        }
    }
    let cart_enabled = eligible_by_currency.values().any(|&n| n >= 2);

    let all_sats = !links.is_empty()
        && links
            .iter()
            .all(|l| l.currency.eq_ignore_ascii_case("SATS"));
    let sats_note_html = if all_sats {
        "<p class=\"muted\">Prices are in sats (100 million sats = 1 bitcoin), paid via Lightning or Ark.</p>\n"
    } else {
        ""
    };

    let items_html = if links.is_empty() {
        "<p class=\"muted\">No items are available right now.</p>".to_string()
    } else {
        let mut buf = if cart_enabled {
            format!(
                "<div class=\"catalog-grid\" data-cart-catalog=\"1\" data-max-items=\"{MAX_CART_ITEMS}\" data-max-units=\"{MAX_CART_TOTAL_UNITS}\">\n"
            )
        } else {
            String::from("<div class=\"catalog-grid\">\n")
        };
        for l in links {
            let safe_slug = escape_html(&l.slug);
            let safe_title = escape_html(&l.title);
            let safe_desc = if l.description.is_empty() {
                String::new()
            } else {
                format!(
                    "<span class=\"item-desc\">{}</span>",
                    escape_html(&l.description)
                )
            };
            let photo_srcs = safe_image_srcs(l);
            let card_img = match photo_srcs.first() {
                Some(src) => {
                    format!("<img class=\"card-img\" src=\"{src}\" alt=\"\" loading=\"lazy\">")
                }
                None => String::new(),
            };
            let photo_pill = if photo_srcs.len() > 1 {
                format!(
                    "<span class=\"pill pill-muted\">{} photos</span>",
                    photo_srcs.len()
                )
            } else {
                String::new()
            };
            let price_pill = match &l.fixed_amount {
                Some(a) => format!(
                    "<span class=\"pill\">{}</span>",
                    escape_html(&format_display_amount(&l.currency, a))
                ),
                None => "<span class=\"pill\">Choose amount</span>".to_string(),
            };
            let avail = availability(l, clock);
            let mut meta_html = match avail {
                LinkAvailability::Closed => {
                    if l.fixed_amount.is_some() {
                        format!("{price_pill}<span class=\"pill pill-muted\">Closed</span>")
                    } else {
                        "<span class=\"pill pill-muted\">Closed</span>".to_string()
                    }
                }
                LinkAvailability::Scheduled { opens_at } => {
                    let drop_date = crate::util::to_rfc3339(opens_at);
                    let short = drop_date.get(..10).unwrap_or(&drop_date);
                    format!(
                        "{price_pill}<span class=\"pill pill-drop\" data-drop-date=\"{opens_at}\">Drops {} UTC</span>",
                        escape_html(short)
                    )
                }
                LinkAvailability::SoldOut => {
                    if l.fixed_amount.is_some() {
                        format!("{price_pill}<span class=\"pill pill-sold\">Sold out</span>")
                    } else {
                        "<span class=\"pill pill-sold\">Sold out</span>".to_string()
                    }
                }
                LinkAvailability::Available { remaining } => match remaining {
                    Some(1) => {
                        format!("{price_pill}<span class=\"pill pill-stock\">Only 1 left</span>")
                    }
                    Some(rem) => {
                        format!("{price_pill}<span class=\"pill pill-stock\">{rem} left</span>")
                    }
                    None => price_pill,
                },
            };
            meta_html.push_str(&photo_pill);
            let ship_line = match (&l.fixed_amount, &l.shipping_amount) {
                (Some(_), Some(ship)) => format!(
                    "<span class=\"card-ship\">+ {} flat shipping</span>",
                    escape_html(&format_display_amount(&l.currency, ship))
                ),
                _ => String::new(),
            };
            if cart_enabled {
                let currency_has_pair = eligible_by_currency
                    .get(&l.currency.to_ascii_uppercase())
                    .copied()
                    .unwrap_or(0)
                    >= 2;
                let actions_html = if currency_has_pair {
                    if let Some(ref fixed) = l.fixed_amount {
                        let max_qty = effective_cart_max_quantity(l, clock, server_max_sats);
                        if is_cart_eligible(l, clock) && max_qty > 0 {
                            let safe_unit = escape_html(fixed);
                            let safe_cur = escape_html(&l.currency);
                            let ship_attr = match &l.shipping_amount {
                                Some(ship) => format!(" data-shipping=\"{}\"", escape_html(ship)),
                                None => String::new(),
                            };
                            let req_q_attr = if l.custom_questions.iter().any(|q| q.required) {
                                " data-has-req-questions=\"1\""
                            } else {
                                ""
                            };
                            let req_c_attr = if l.require_contact {
                                " data-require-contact=\"1\""
                            } else {
                                ""
                            };
                            format!(
                                "<div class=\"card-actions hidden\" data-cart-item data-slug=\"{safe_slug}\" data-title=\"{safe_title}\" data-unit=\"{safe_unit}\" data-currency=\"{safe_cur}\"{ship_attr} data-max-qty=\"{max_qty}\"{req_q_attr}{req_c_attr} data-href=\"/pay/{safe_slug}\"><button type=\"button\" class=\"btn cart-add-btn\">+ Add to cart</button></div>"
                            )
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                buf.push_str(&format!(
                    "<article class=\"catalog-card catalog-card-rich\"><a class=\"card-link\" href=\"/pay/{safe_slug}\">{card_img}<div class=\"card-body\"><strong>{safe_title}</strong>{safe_desc}<div class=\"card-meta\">{meta_html}</div>{ship_line}</div></a>{actions_html}</article>\n"
                ));
            } else {
                buf.push_str(&format!(
                    "<a class=\"catalog-card\" href=\"/pay/{safe_slug}\">{card_img}<div class=\"card-body\"><strong>{safe_title}</strong>{safe_desc}<div class=\"card-meta\">{meta_html}</div>{ship_line}</div></a>\n"
                ));
            }
        }
        buf.push_str("</div>");
        buf
    };

    let has_scheduled_drop = links
        .iter()
        .any(|l| matches!(availability(l, clock), LinkAvailability::Scheduled { .. }));
    let drop_date_script = if has_scheduled_drop {
        format!(
            "<script src=\"/assets/pay-page.js?v={}\" defer></script>\n",
            crate::routes::page_assets::pay_page_js_etag_hex()
        )
    } else {
        String::new()
    };
    let cart_bar_and_script = if cart_enabled {
        format!(
            "<div id=\"cart-bar\" class=\"cart-bar hidden\" role=\"region\" aria-label=\"Shopping cart\">\n\
<div class=\"cart-bar-inner\">\n\
<div class=\"cart-bar-summary\" aria-live=\"polite\" aria-atomic=\"true\"><strong id=\"cart-bar-count\">0 items</strong><span id=\"cart-bar-total\" class=\"cart-bar-total\"></span></div>\n\
<div class=\"cart-bar-actions\"><button type=\"button\" id=\"cart-bar-clear\" class=\"cart-clear-link\">Clear</button><a id=\"cart-bar-go\" class=\"btn primary cart-go-btn\" href=\"/pay/cart\">Review &amp; pay →</a></div>\n\
</div>\n\
</div>\n\
<script src=\"/assets/pay-cart.js?v={}\" defer></script>\n",
            crate::routes::page_assets::pay_cart_js_etag_hex()
        )
    } else {
        String::new()
    };

    let page_title = format!("Pay {safe_store}");
    let sheet_body = format!("{paused_html}{sats_note_html}{items_html}\n");
    let scripts = format!("{drop_date_script}{cart_bar_and_script}");
    render_pay_shell(
        PayShell {
            page_title: &page_title,
            main_open,
            is_test_mode,
            logo_html: &logo,
            safe_store: &safe_store,
            subtitle: "Pay with Bitcoin (Lightning or Ark)",
            footer_left: "Bitcoin payments cannot be reversed.",
            footer_right: "Powered by Easy Bitcoin Payments",
            scripts: &scripts,
        },
        &sheet_body,
    )
}

/// Display options for [`render_link_html_with_opts`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderLinkOpts<'a> {
    pub is_test_mode: bool,
    pub paused: bool,
    pub error_msg: Option<&'a str>,
    pub pow: Option<&'a crate::pow::PowChallenge>,
    /// Current Unix timestamp for evaluating `opens_at` / `closes_at` (`None`
    /// skips clock checks so callers without a clock still evaluate stock availability).
    pub now: Option<i64>,
    /// Previously submitted buyer email to repopulate on validation error.
    pub contact_email: Option<&'a str>,
    /// Previously submitted buyer Nostr/X handle to repopulate on validation error.
    pub contact_handle: Option<&'a str>,
    /// Previously submitted optional visitor note to repopulate on validation error.
    pub note: Option<&'a str>,
    /// Previously submitted custom question answers (`q_{id}` -> value) to repopulate on error.
    pub answers: Option<&'a HashMap<String, String>>,
    /// Previously submitted custom amount to repopulate on validation error.
    pub amount: Option<&'a str>,
    /// Previously selected preset amount to preserve on validation error
    /// (used for radio-selectable presets-only pages).
    pub preset: Option<&'a str>,
    /// Previously selected quantity to preserve on validation error.
    pub quantity: Option<u32>,
    /// Server-wide `EBP_MAX_INVOICE_SATS` cap for fixed-SATS quantity dropdowns.
    pub server_max_sats: Option<i64>,
    /// Optional same-origin storefront link (e.g. `Some("/pay")`) shown as a
    /// back link on paused/closed/sold-out states and as a subtle breadcrumb
    /// when other public items exist.
    pub storefront_href: Option<&'a str>,
    /// True when the storefront has at least one other buyable fixed-price item,
    /// enabling progressive "Add to cart" + "Cart (N)" controls on this page.
    pub cart_enabled: bool,
    /// True when the storefront as a whole has multi-item cart enabled, so the
    /// "Cart (N)" header pill stays visible even while viewing a non-cart item.
    pub storefront_cart_enabled: bool,
    /// True when the rendered error banner is the per-IP open-invoice cap, so
    /// client JS can offer a link back to the buyer's last open checkout.
    pub open_limit_hit: bool,
    /// Waitlist confirmation banner state (`"joined"`, `"already"`, or `"full"`).
    pub waitlist_status: Option<&'a str>,
}

/// Server-side rendered HTML for `GET /pay/{slug}` (and validation errors on `POST`).
/// Zero inline scripts or styles, 100% CSP-compliant.
pub fn render_link_html(
    store_name: &str,
    logo_url: Option<&str>,
    link: &PayLink,
    is_test_mode: bool,
    paused: bool,
    error_msg: Option<&str>,
) -> String {
    render_link_html_with_opts(
        store_name,
        logo_url,
        link,
        RenderLinkOpts {
            is_test_mode,
            paused,
            error_msg,
            pow: None,
            now: None,
            ..Default::default()
        },
    )
}

/// Render a public Pay Page with full runtime options (availability clock, PoW, errors).
pub fn render_link_html_with_opts(
    store_name: &str,
    logo_url: Option<&str>,
    link: &PayLink,
    opts: RenderLinkOpts<'_>,
) -> String {
    let safe_store = escape_html(store_name);
    let safe_slug = escape_html(&link.slug);
    let safe_title = escape_html(&link.title);
    let logo = logo_markup(logo_url);
    let safe_storefront = opts
        .storefront_href
        .filter(|h| h.starts_with('/') && !h.starts_with("//"));
    let image_srcs = safe_image_srcs(link);
    let hero_html = render_gallery_html(&image_srcs);
    let desc_html = if link.description.is_empty() {
        String::new()
    } else {
        format!("<p class=\"desc\">{}</p>\n", escape_html(&link.description))
    };
    let err_html = match opts.error_msg {
        Some(e) if opts.open_limit_hit => format!(
            "<div class=\"err\" id=\"pay-open-limit-err\" data-open-limit=\"1\" role=\"alert\">{}</div>\n",
            escape_html(e)
        ),
        Some(e) => format!(
            "<div class=\"err\" role=\"alert\">{}</div>\n",
            escape_html(e)
        ),
        None => String::new(),
    };
    let clock = opts.now.unwrap_or(0);
    let avail = availability(link, clock);
    let is_available = !opts.paused && matches!(avail, LinkAvailability::Available { .. });
    let is_scheduled = !opts.paused && matches!(avail, LinkAvailability::Scheduled { .. });
    let waitlist_active = !opts.paused
        && link.allow_waitlist
        && matches!(
            avail,
            LinkAvailability::Scheduled { .. } | LinkAvailability::SoldOut
        );
    let cart_max_qty = if opts.cart_enabled
        && link.show_in_directory
        && is_available
        && link.fixed_amount.is_some()
    {
        effective_cart_max_quantity(link, clock, opts.server_max_sats)
    } else {
        0
    };
    let show_item_cart = cart_max_qty > 0;
    let show_dir_top_nav = !opts.paused
        && link.show_in_directory
        && matches!(
            avail,
            LinkAvailability::Available { .. }
                | LinkAvailability::Scheduled { .. }
                | LinkAvailability::SoldOut
        );
    let show_cart_pill = show_dir_top_nav && (show_item_cart || opts.storefront_cart_enabled);
    let back_catalog_html = if show_dir_top_nav {
        match safe_storefront {
            Some(href) if show_cart_pill => format!(
                "<div class=\"back-catalog-wrap cart-top-row\"><a class=\"back-catalog\" href=\"{}\">← All items</a><a id=\"cart-header-pill\" class=\"cart-pill hidden\" href=\"/pay/cart\">Cart (0)</a></div>\n",
                escape_html(href)
            ),
            Some(href) => format!(
                "<p class=\"back-catalog-wrap\"><a class=\"back-catalog\" href=\"{}\">← All items</a></p>\n",
                escape_html(href)
            ),
            None if show_cart_pill => {
                "<div class=\"back-catalog-wrap cart-top-row\"><a id=\"cart-header-pill\" class=\"cart-pill hidden\" href=\"/pay/cart\">Cart (0)</a></div>\n"
                    .to_string()
            }
            None => String::new(),
        }
    } else {
        String::new()
    };
    let unavail_back_html = match safe_storefront {
        Some(href) => format!(
            "\n<p><a class=\"btn\" href=\"{}\">Browse available items</a></p>",
            escape_html(href)
        ),
        None => String::new(),
    };

    let item_cart_html = if show_item_cart {
        let safe_fixed = escape_html(link.fixed_amount.as_deref().unwrap_or(""));
        let safe_currency = escape_html(&link.currency);
        let req_c_attr = if link.require_contact {
            " data-require-contact=\"1\""
        } else {
            ""
        };
        format!(
            "<div id=\"item-cart-box\" class=\"item-cart-box hidden\" data-cart-single data-slug=\"{safe_slug}\" data-title=\"{safe_title}\" data-unit=\"{safe_fixed}\" data-currency=\"{safe_currency}\" data-max-qty=\"{cart_max_qty}\" data-max-items=\"{MAX_CART_ITEMS}\" data-max-units=\"{MAX_CART_TOTAL_UNITS}\"{req_c_attr}>\n\
<button type=\"button\" class=\"btn cart-secondary-btn\" id=\"item-add-cart-btn\">Add to cart</button>\n\
<p id=\"item-cart-req-hint\" class=\"cart-cap-hint hidden\" role=\"status\" aria-live=\"polite\"></p>\n\
<div id=\"item-cart-feedback\" class=\"cart-added-box hidden\" role=\"status\" aria-live=\"polite\"></div>\n\
</div>\n\
<div id=\"item-solo-divider\" class=\"contact-or hidden\" aria-hidden=\"true\"><span>or buy just this item now</span></div>\n"
        )
    } else {
        String::new()
    };

    let mut load_qty_script = false;
    let form_html = if opts.paused {
        format!(
            "<div class=\"err\" role=\"alert\">Payments are paused right now. Please try again later.</div>{unavail_back_html}"
        )
    } else if avail == LinkAvailability::Closed {
        format!(
            "<div class=\"err\" role=\"alert\">This payment page is closed and no longer accepting payments.</div>{unavail_back_html}"
        )
    } else if let LinkAvailability::Scheduled { opens_at } = avail {
        let price_preview = match &link.fixed_amount {
            Some(fixed) => {
                let amt_label = escape_html(&format_display_amount(&link.currency, fixed));
                let ship_line = match link
                    .shipping_amount
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(ship) => format!(
                        "<div class=\"ship-note\">+ {} flat shipping (once per order)</div>",
                        escape_html(&format_display_amount(&link.currency, ship))
                    ),
                    None => String::new(),
                };
                let ship_reqs = match link
                    .shipping_note
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(note) => format!(
                        "<div class=\"ship-reqs\"><p>{}</p></div>",
                        escape_html(note)
                    ),
                    None => String::new(),
                };
                let stock_line = match link.remaining_stock() {
                    Some(rem) if rem > 0 => {
                        format!("<div class=\"stock-note\">Limited release: {rem} available</div>")
                    }
                    _ => String::new(),
                };
                format!(
                    "<div class=\"amt-box\"><div class=\"amt-lbl\">Drop price</div><div class=\"amt\">{amt_label}</div>{ship_line}{ship_reqs}{stock_line}</div>\n"
                )
            }
            None => String::new(),
        };
        let utc_str = escape_html(&format_utc_timestamp(opens_at));
        let server_now_attr = if clock > 0 {
            format!(" data-server-now=\"{clock}\"")
        } else {
            String::new()
        };
        let drop_box = format!(
            "<div class=\"drop-box\" data-drop-at=\"{opens_at}\"{server_now_attr} role=\"status\">\n\
<div class=\"drop-title\">Scheduled drop</div>\n\
<div class=\"drop-time\">Opens <strong data-drop-time>{utc_str}</strong></div>\n\
<div class=\"drop-countdown muted\" data-drop-countdown aria-live=\"polite\"></div>\n\
<div class=\"drop-ready hidden\" data-drop-ready><a class=\"btn primary\" href=\"/pay/{safe_slug}\">Drop is live — reload to buy</a></div>\n\
</div>\n"
        );
        let waitlist_html = if link.allow_waitlist {
            render_waitlist_section(&safe_slug, true, &opts)
        } else {
            String::new()
        };
        format!("{price_preview}{drop_box}{waitlist_html}{unavail_back_html}")
    } else if avail == LinkAvailability::SoldOut {
        let waitlist_html = if link.allow_waitlist {
            render_waitlist_section(&safe_slug, false, &opts)
        } else {
            String::new()
        };
        format!(
            "<div class=\"err\" role=\"alert\">Sold out. No more units are available right now.</div>\n{waitlist_html}{unavail_back_html}"
        )
    } else {
        let remaining = match avail {
            LinkAvailability::Available { remaining } => remaining,
            _ => None,
        };
        let stock_html = match remaining {
            Some(1) => "<div class=\"stock-note\">Only 1 left</div>".to_string(),
            Some(rem) => format!("<div class=\"stock-note\">{rem} left</div>"),
            None => String::new(),
        };
        let pow_attr = match opts.pow {
            Some(c) => format!(" data-pow-bits=\"{}\"", c.difficulty),
            None => String::new(),
        };
        // Render submit buttons disabled in SSR whenever PoW is required so a
        // tap on a slow mobile connection (or with JS off) cannot submit an
        // empty nonce and burn rate-limit budget before pay-pow.js runs.
        let pow_disabled = if opts.pow.is_some() { " disabled" } else { "" };
        let pow_status_html = if opts.pow.is_some() {
            "<p class=\"muted\" id=\"pow-status\" role=\"status\" aria-live=\"polite\">Quick anti-spam check…</p>\n"
        } else {
            ""
        };
        let mut body = format!("<form method=\"post\" action=\"/pay/{safe_slug}\"{pow_attr}>\n");
        if let Some(c) = opts.pow {
            body.push_str(&format!(
                "<input type=\"hidden\" name=\"pow_challenge\" value=\"{}\" autocomplete=\"off\">\n\
<input type=\"hidden\" name=\"pow_nonce\" id=\"pow-nonce\" value=\"\" autocomplete=\"off\">\n\
<noscript><div class=\"err\" role=\"alert\">This payment page needs JavaScript for a quick anti-spam check. Enable JavaScript and reload.</div></noscript>\n",
                escape_html(&c.token)
            ));
        }
        let presets_only_with_inputs = link.fixed_amount.is_none()
            && !link.presets.is_empty()
            && !link.allow_custom
            && (link.require_contact || link.allow_note || !link.custom_questions.is_empty());
        if link.fixed_amount.is_none() && link.allow_custom && !link.presets.is_empty() {
            // HTML forms submit via their first submit button on Enter; put a
            // visually-hidden default button first when both presets and custom
            // amount exist so pressing Enter in contact/amount/note never
            // accidentally picks preset #1.
            body.push_str(&format!(
                "<button class=\"sr-only\" type=\"submit\" tabindex=\"-1\" aria-hidden=\"true\"{pow_disabled}>Continue to Bitcoin checkout</button>\n"
            ));
        }

        let has_shipping = link.fixed_amount.is_some()
            && (link.shipping_amount.is_some() || link.shipping_note.is_some());
        let build_contact_and_note = || -> String {
            let mut fields = String::new();
            if !link.custom_questions.is_empty() {
                fields.push_str("<fieldset class=\"questions-box\">\n<legend class=\"contact-legend\">Order details</legend>\n");
                fields.push_str(&render_questions_fields(
                    &link.custom_questions,
                    None,
                    opts.answers,
                ));
                fields.push_str("</fieldset>\n");
            }
            if link.require_contact {
                let email_val = opts
                    .contact_email
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let cut: String = s.chars().take(MAX_CONTACT_EMAIL_LEN).collect();
                        format!(" value=\"{}\"", escape_html(&cut))
                    })
                    .unwrap_or_default();
                let handle_val = opts
                    .contact_handle
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let cut: String = s.chars().take(MAX_CONTACT_HANDLE_LEN).collect();
                        format!(" value=\"{}\"", escape_html(&cut))
                    })
                    .unwrap_or_default();
                let contact_purpose = if has_shipping {
                    format!(
                        "The seller will use this to coordinate shipping and fulfill your order; automatically deleted after {CONTACT_RETENTION_DAYS} days."
                    )
                } else {
                    format!(
                        "Used only to fulfill your order and automatically deleted after {CONTACT_RETENTION_DAYS} days."
                    )
                };
                fields.push_str(&format!(
                    "<fieldset class=\"contact-box\">\n\
<legend class=\"contact-legend\">How should the seller reach you? (enter at least one)</legend>\n\
<p id=\"contact-saved-hint\" class=\"cart-saved-hint hidden\" role=\"status\"></p>\n\
<label class=\"lbl\" for=\"contact_email\">Email address</label>\n\
<input id=\"contact_email\" name=\"contact_email\" type=\"email\" maxlength=\"{MAX_CONTACT_EMAIL_LEN}\" autocomplete=\"email\" autocapitalize=\"none\" autocorrect=\"off\" placeholder=\"you@example.com\"{email_val}>\n\
<div class=\"contact-or\" aria-hidden=\"true\"><span>or</span></div>\n\
<label class=\"lbl\" for=\"contact_handle\">Or X @handle / Nostr npub for White Noise chat (optional if email entered)</label>\n\
<input id=\"contact_handle\" name=\"contact_handle\" type=\"text\" maxlength=\"{MAX_CONTACT_HANDLE_LEN}\" autocomplete=\"off\" autocapitalize=\"none\" autocorrect=\"off\" spellcheck=\"false\" placeholder=\"@yourhandle or npub1…\"{handle_val}>\n\
<p class=\"contact-hint\">For X, enter your @handle. For Nostr, enter your npub1… that can be contacted via White Noise chat. {contact_purpose}</p>\n\
</fieldset>\n"
                ));
            }
            if link.allow_note {
                let note_val = opts
                    .note
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let cut: String = s.chars().take(MAX_NOTE_LEN).collect();
                        format!(" value=\"{}\"", escape_html(&cut))
                    })
                    .unwrap_or_default();
                let ship_note_hint = if has_shipping {
                    "<p class=\"note-hint\" id=\"note-ship-hint\">No need to put your shipping address here — the seller will ask you directly after payment.</p>\n"
                } else {
                    ""
                };
                fields.push_str(&format!(
                    "<label class=\"lbl\" for=\"note\">Note (optional)</label>\n\
<input id=\"note\" name=\"note\" type=\"text\" maxlength=\"{MAX_NOTE_LEN}\" autocomplete=\"off\" placeholder=\"For example, your order or message\"{note_val}>\n\
{ship_note_hint}"
                ));
            }
            fields
        };

        if let Some(fixed) = &link.fixed_amount {
            // Fixed-price Store items show Price, Shipping, Stock, Quantity,
            // Order details (custom questions), Contact & Note BEFORE Add to
            // cart so buyers fill in any required fields before adding to cart
            // and never wonder whether those fields apply to cart checkout.
            let amt_label = escape_html(&format_display_amount(&link.currency, fixed));
            let ship_opt = link
                .shipping_amount
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let ship_html = match ship_opt {
                Some(ship) => format!(
                    "<div class=\"ship-note\">+ {} flat shipping (once per order)</div>",
                    escape_html(&format_display_amount(&link.currency, ship))
                ),
                None => String::new(),
            };
            let ship_reqs_html = match link
                .shipping_note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(note) => format!("<div class=\"ship-reqs\">{}</div>", escape_html(note)),
                None => String::new(),
            };
            let max_qty = if link.allow_quantity {
                effective_max_quantity_with_cap(link, remaining, opts.server_max_sats)
            } else {
                1
            };
            if link.allow_quantity && max_qty > 1 {
                load_qty_script = true;
                let selected_qty = opts.quantity.unwrap_or(1).clamp(1, max_qty);
                let safe_fixed = escape_html(fixed);
                let safe_currency = escape_html(&link.currency);
                let ship_attr = match ship_opt {
                    Some(ship) => format!(" data-shipping=\"{}\"", escape_html(ship)),
                    None => String::new(),
                };
                body.push_str(&format!(
                    "<div class=\"amt-box\" data-unit=\"{safe_fixed}\" data-currency=\"{safe_currency}\"{ship_attr}><div class=\"amt-lbl\">Price each</div><div class=\"amt\">{amt_label}</div>{ship_html}{ship_reqs_html}<div class=\"amt-total\" id=\"qty-total\" aria-live=\"polite\"></div>{stock_html}</div>\n\
<label class=\"lbl\" for=\"quantity\">Quantity</label>\n\
<select id=\"quantity\" name=\"quantity\">\n"
                ));
                for q in 1..=max_qty {
                    let sel = if selected_qty > 1 && q == selected_qty {
                        " selected"
                    } else {
                        ""
                    };
                    body.push_str(&format!("<option value=\"{q}\"{sel}>{q}</option>\n"));
                }
                body.push_str("</select>\n");
                body.push_str(&build_contact_and_note());
                body.push_str(&item_cart_html);
                body.push_str(pow_status_html);
                // Neutral SSR label avoids showing a stale 1-unit total when JS is disabled;
                // pay-qty.js upgrades it to "Pay <total> with Bitcoin" immediately on load.
                body.push_str(&format!(
                    "<button class=\"btn primary\" id=\"pay-submit-btn\" type=\"submit\"{pow_disabled}>Pay with Bitcoin</button>\n"
                ));
            } else if let Some(ship) = ship_opt {
                let total_1_label = match (
                    amount_to_minor_units(&link.currency, fixed),
                    amount_to_minor_units(&link.currency, ship),
                ) {
                    (Ok(u), Ok(s)) => {
                        escape_html(&format_minor_display(&link.currency, u.saturating_add(s)))
                    }
                    _ => amt_label.clone(),
                };
                body.push_str(&format!(
                    "<div class=\"amt-box\"><div class=\"amt-lbl\">Price</div><div class=\"amt\">{amt_label}</div>{ship_html}{ship_reqs_html}<div class=\"amt-total\">Total: {total_1_label}</div>{stock_html}</div>\n"
                ));
                body.push_str(&build_contact_and_note());
                body.push_str(&item_cart_html);
                body.push_str(pow_status_html);
                body.push_str(&format!(
                    "<button class=\"btn primary\" id=\"pay-submit-btn\" type=\"submit\"{pow_disabled}>Pay {total_1_label} with Bitcoin</button>\n"
                ));
            } else {
                body.push_str(&format!(
                    "<div class=\"amt-box\"><div class=\"amt-lbl\">Amount</div><div class=\"amt\">{amt_label}</div>{ship_reqs_html}{stock_html}</div>\n"
                ));
                body.push_str(&build_contact_and_note());
                body.push_str(&item_cart_html);
                body.push_str(pow_status_html);
                body.push_str(&format!(
                    "<button class=\"btn primary\" id=\"pay-submit-btn\" type=\"submit\"{pow_disabled}>Pay {amt_label} with Bitcoin</button>\n"
                ));
            }
        } else if presets_only_with_inputs {
            // Presets-only with contact/note/question fields: render selectable radio
            // pills before inputs + a single primary submit button so picking an
            // amount never triggers an instant 400 and pressing Enter works cleanly.
            if !stock_html.is_empty() {
                body.push_str(&stock_html);
                body.push('\n');
            }
            let selected_preset = opts.preset.map(str::trim).filter(|s| !s.is_empty());
            body.push_str("<fieldset class=\"preset-group\">\n<legend class=\"lbl\">Pick an amount</legend>\n<div class=\"presets\">\n");
            for (idx, p) in link.presets.iter().enumerate() {
                let safe_p = escape_html(p);
                let label = escape_html(&format_display_amount(&link.currency, p));
                let is_checked = selected_preset == Some(p.as_str())
                    || (selected_preset.is_none() && link.presets.len() == 1 && idx == 0);
                let chk = if is_checked { " checked" } else { "" };
                let req = if idx == 0 { " required" } else { "" };
                body.push_str(&format!(
                    "<label class=\"preset-opt\"><input type=\"radio\" name=\"preset\" value=\"{safe_p}\"{chk}{req}><span class=\"btn preset\">{label}</span></label>\n"
                ));
            }
            body.push_str("</div>\n</fieldset>\n");
            body.push_str(&build_contact_and_note());
            body.push_str(pow_status_html);
            body.push_str(&format!(
                "<button class=\"btn primary\" type=\"submit\"{pow_disabled}>Continue to Bitcoin checkout</button>\n"
            ));
        } else {
            if !stock_html.is_empty() {
                body.push_str(&stock_html);
                body.push('\n');
            }
            body.push_str(&build_contact_and_note());
            body.push_str(pow_status_html);
            if !link.presets.is_empty() {
                let preset_heading = if link.require_contact {
                    "Fill in your contact above, then tap an amount to pay"
                } else if !link.custom_questions.is_empty() {
                    "Fill in the details above, then tap an amount to pay"
                } else {
                    "Pick an amount"
                };
                body.push_str(&format!(
                    "<div class=\"lbl\">{preset_heading}</div>\n<div class=\"presets\">\n"
                ));
                for p in &link.presets {
                    let safe_p = escape_html(p);
                    let label = escape_html(&format_display_amount(&link.currency, p));
                    body.push_str(&format!(
                        "<button class=\"btn preset\" type=\"submit\" name=\"preset\" value=\"{safe_p}\"{pow_disabled}>{label}</button>\n"
                    ));
                }
                body.push_str("</div>\n");
            }
            if link.allow_custom {
                let unit = if link.currency == "SATS" {
                    "sats".to_string()
                } else {
                    escape_html(&link.currency)
                };
                let ph = if link.currency == "SATS" {
                    link.min_sats.max(5000).to_string()
                } else if link.currency == "JPY" {
                    "1000".to_string()
                } else {
                    "10.00".to_string()
                };
                let input_mode = if link.currency == "SATS" || link.currency == "JPY" {
                    "numeric"
                } else {
                    "decimal"
                };
                let amt_lbl = if link.presets.is_empty() {
                    format!("Enter an amount ({unit})")
                } else {
                    format!("Or enter an amount ({unit})")
                };
                let amt_val = opts
                    .amount
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let cut: String = s.chars().take(32).collect();
                        format!(" value=\"{}\"", escape_html(&cut))
                    })
                    .unwrap_or_default();
                body.push_str(&format!(
                    "<div class=\"custom\">\n\
<label class=\"lbl\" for=\"amount\">{amt_lbl}</label>\n\
<input id=\"amount\" name=\"amount\" type=\"text\" inputmode=\"{input_mode}\" autocomplete=\"off\" placeholder=\"{ph}\"{amt_val}>\n\
<button class=\"btn primary\" type=\"submit\"{pow_disabled}>Continue to Bitcoin checkout</button>\n\
</div>\n"
                ));
            }
        }
        body.push_str("</form>");
        body
    };

    let page_script = if image_srcs.len() > 1 || is_scheduled {
        format!(
            "<script src=\"/assets/pay-page.js?v={}\" defer></script>\n",
            crate::routes::page_assets::pay_page_js_etag_hex()
        )
    } else {
        String::new()
    };
    let qty_script = if load_qty_script {
        format!(
            "<script src=\"/assets/pay-qty.js?v={}\" defer></script>\n",
            crate::routes::page_assets::pay_qty_js_etag_hex()
        )
    } else {
        String::new()
    };
    let cart_script = if show_item_cart || show_cart_pill || opts.open_limit_hit {
        format!(
            "<script src=\"/assets/pay-cart.js?v={}\" defer></script>\n",
            crate::routes::page_assets::pay_cart_js_etag_hex()
        )
    } else {
        String::new()
    };
    let pow_script = if (is_available || (waitlist_active && opts.waitlist_status.is_none()))
        && opts.pow.is_some()
    {
        format!(
            "<script src=\"/assets/pay-pow.js?v={}\" defer></script>\n",
            crate::routes::page_assets::pay_pow_js_etag_hex()
        )
    } else {
        String::new()
    };
    let footer_privacy = if waitlist_active {
        "Bitcoin payments cannot be reversed. Waitlist contact is used only for this item."
    } else if link.require_contact && is_available {
        "Bitcoin payments cannot be reversed. Contact info is used only to fulfill your order."
    } else {
        "Bitcoin payments cannot be reversed. No account or tracking."
    };
    let page_title = format!("{safe_title} — {safe_store}");
    let sheet_body = format!(
        "{back_catalog_html}{hero_html}<h2 class=\"title\">{safe_title}</h2>\n{desc_html}{err_html}{form_html}\n"
    );
    let scripts = format!("{page_script}{qty_script}{cart_script}{pow_script}");
    render_pay_shell(
        PayShell {
            page_title: &page_title,
            main_open: "<main>",
            is_test_mode: opts.is_test_mode,
            logo_html: &logo,
            safe_store: &safe_store,
            subtitle: "Bitcoin payment (Lightning or Ark)",
            footer_left: footer_privacy,
            footer_right: "Easy Bitcoin Payments",
            scripts: &scripts,
        },
        &sheet_body,
    )
}

/// Display options for [`render_cart_html`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderCartOpts<'a> {
    pub is_test_mode: bool,
    pub paused: bool,
    pub error_msg: Option<&'a str>,
    pub pow: Option<&'a crate::pow::PowChallenge>,
    pub contact_email: Option<&'a str>,
    pub contact_handle: Option<&'a str>,
    pub note: Option<&'a str>,
    /// Previously submitted per-item custom question answers (`q_{slug}__{id}` -> value).
    pub answers: Option<&'a HashMap<String, String>>,
    /// True when the request explicitly carried `?i=` or form `items=`, telling
    /// `pay-cart.js` to sync `sessionStorage` to the server-cleaned items
    /// (including clearing it when all items became unavailable) rather than
    /// re-redirecting from stale `sessionStorage`.
    pub had_query_items: bool,
    /// True when the rendered error banner is the per-IP open-invoice cap, so
    /// client JS can offer a link back to the buyer's last open checkout.
    pub open_limit_hit: bool,
}

/// Collect unique non-empty shipping requirements notes across cart `items`,
/// preserving order. When only one distinct note exists, returns that note
/// verbatim; when multiple distinct notes exist, prefixes each with the
/// matching item title(s) so buyers see clearly which rule applies where.
fn collect_cart_shipping_notes(items: &[CartReviewItem]) -> Vec<String> {
    let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
    for it in items {
        let Some(note) = it
            .link
            .shipping_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some((_, titles)) = groups.iter_mut().find(|(n, _)| n.as_str() == note) {
            titles.push(it.link.title.as_str());
        } else {
            groups.push((note.to_string(), vec![it.link.title.as_str()]));
        }
    }
    if groups.len() <= 1 {
        groups.into_iter().map(|(note, _)| note).collect()
    } else {
        groups
            .into_iter()
            .map(|(note, titles)| format!("{}: {note}", titles.join(", ")))
            .collect()
    }
}

/// Server-side rendered multi-item cart review and checkout page (`GET`/`POST /pay/cart`).
/// Zero inline scripts or styles, 100% CSP-compliant, progressive enhancement.
pub fn render_cart_html(
    store_name: &str,
    logo_url: Option<&str>,
    items: &[CartReviewItem],
    notices: &[String],
    opts: RenderCartOpts<'_>,
) -> String {
    let safe_store = escape_html(store_name);
    let logo = logo_markup(logo_url);
    let paused_html = if opts.paused {
        "<div class=\"err\" role=\"alert\">Payments are paused right now. Please try again later.</div>\n"
    } else {
        ""
    };
    let notices_html = if notices.is_empty() {
        String::new()
    } else {
        let mut nb = String::from("<div class=\"cart-notice\" role=\"status\">\n");
        for n in notices {
            nb.push_str(&format!("<p>{}</p>\n", escape_html(n)));
        }
        nb.push_str("</div>\n");
        nb
    };
    let err_html = match opts.error_msg {
        Some(e) if opts.open_limit_hit => format!(
            "<div class=\"err\" id=\"pay-open-limit-err\" data-open-limit=\"1\" role=\"alert\">{}</div>\n",
            escape_html(e)
        ),
        Some(e) => format!(
            "<div class=\"err\" role=\"alert\">{}</div>\n",
            escape_html(e)
        ),
        None => String::new(),
    };

    let currency = items
        .first()
        .map(|it| it.link.currency.as_str())
        .unwrap_or("");
    let safe_currency = escape_html(currency);
    let had_query_attr = if opts.had_query_items { "1" } else { "0" };
    let paused_attr = if opts.paused { "1" } else { "0" };

    let require_contact = items.iter().any(|it| it.link.require_contact);
    let allow_note = items.iter().any(|it| it.link.allow_note);
    let shipping_notes = collect_cart_shipping_notes(items);
    let total_units: u32 = items
        .iter()
        .fold(0u32, |acc, it| acc.saturating_add(it.quantity));
    let subtotal_minor: i128 = items.iter().fold(0i128, |acc, it| {
        acc.saturating_add(i128::from(it.unit_minor).saturating_mul(i128::from(it.quantity)))
    });
    let max_shipping_minor: i128 = items
        .iter()
        .map(|it| i128::from(it.shipping_minor.max(0)))
        .max()
        .unwrap_or(0);
    let grand_minor = subtotal_minor.saturating_add(max_shipping_minor);
    let subtotal_display = if items.is_empty() {
        String::new()
    } else {
        format_minor_display(currency, subtotal_minor)
    };
    let shipping_display = if !items.is_empty() && max_shipping_minor > 0 {
        format_minor_display(currency, max_shipping_minor)
    } else {
        String::new()
    };
    let total_display = if items.is_empty() {
        String::new()
    } else {
        format_minor_display(currency, grand_minor)
    };
    let safe_subtotal_display = escape_html(&subtotal_display);
    let safe_shipping_display = escape_html(&shipping_display);
    let safe_total_display = escape_html(&total_display);

    let spec_pairs: Vec<(String, u32)> = items
        .iter()
        .map(|it| (it.link.slug.clone(), it.quantity))
        .collect();
    let encoded_spec = escape_html(&encode_cart_spec(&spec_pairs));

    let form_html = if opts.paused || items.is_empty() {
        String::new()
    } else {
        let pow_attr = match opts.pow {
            Some(c) => format!(" data-pow-bits=\"{}\"", c.difficulty),
            None => String::new(),
        };
        let pow_disabled = if opts.pow.is_some() { " disabled" } else { "" };
        let pow_status_html = if opts.pow.is_some() {
            "<p class=\"muted\" id=\"pow-status\" role=\"status\" aria-live=\"polite\">Quick anti-spam check…</p>\n"
        } else {
            ""
        };
        let mut body = format!(
            "<form method=\"post\" action=\"/pay/cart\" id=\"cart-checkout-form\"{pow_attr}>\n\
<input type=\"hidden\" name=\"items\" id=\"cart-items-input\" value=\"{encoded_spec}\">\n"
        );
        if let Some(c) = opts.pow {
            body.push_str(&format!(
                "<input type=\"hidden\" name=\"pow_challenge\" value=\"{}\" autocomplete=\"off\">\n\
<input type=\"hidden\" name=\"pow_nonce\" id=\"pow-nonce\" value=\"\" autocomplete=\"off\">\n\
<noscript><div class=\"err\" role=\"alert\">This checkout page needs JavaScript for a quick anti-spam check. Enable JavaScript and reload.</div></noscript>\n",
                escape_html(&c.token)
            ));
        }

        body.push_str("<div class=\"cart-list\" id=\"cart-list\">\n");
        for it in items {
            let safe_slug = escape_html(&it.link.slug);
            let safe_title = escape_html(&it.link.title);
            let safe_unit = escape_html(it.link.fixed_amount.as_deref().unwrap_or(""));
            let safe_cur = escape_html(&it.link.currency);
            let safe_unit_disp = escape_html(&it.unit_display);
            let safe_line_disp = escape_html(&it.line_total_display);
            let ship_attr = match &it.link.shipping_amount {
                Some(ship) if it.shipping_minor > 0 => {
                    format!(" data-shipping=\"{}\"", escape_html(ship))
                }
                _ => String::new(),
            };
            let ship_note_attr = match it
                .link
                .shipping_note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(note) => format!(" data-shipping-note=\"{}\"", escape_html(note)),
                None => String::new(),
            };
            let ship_meta_suffix = match &it.shipping_display {
                Some(sd) => format!(" · +{} flat shipping", escape_html(sd)),
                None => String::new(),
            };
            let thumb_html = match safe_image_src(&it.link) {
                Some(src) => format!("<img class=\"cart-thumb\" src=\"{src}\" alt=\"\">"),
                None => String::new(),
            };
            let stock_suffix = match it.link.remaining_stock() {
                Some(1) => " · Only 1 left".to_string(),
                Some(rem) if rem > 1 => format!(" · {rem} left"),
                _ => String::new(),
            };
            let req_attr = if it.link.require_contact { "1" } else { "0" };
            let note_attr = if it.link.allow_note { "1" } else { "0" };
            let dec_disabled = if it.quantity <= 1 { " disabled" } else { "" };
            let inc_disabled = if it.quantity >= it.max_quantity {
                " disabled"
            } else {
                ""
            };
            let step_html = if it.max_quantity > 1 {
                format!(
                    "<div class=\"cart-step hidden\" data-cart-step>\
<button type=\"button\" class=\"cart-step-btn\" data-cart-dec aria-label=\"Decrease quantity of {safe_title}\"{dec_disabled}>−</button>\
<span class=\"cart-step-qty\" data-cart-qty>{}</span>\
<button type=\"button\" class=\"cart-step-btn\" data-cart-inc aria-label=\"Increase quantity of {safe_title}\"{inc_disabled}>+</button>\
</div>",
                    it.quantity
                )
            } else {
                String::new()
            };
            let row_questions_html = if it.link.custom_questions.is_empty() {
                String::new()
            } else {
                format!(
                    "<fieldset class=\"cart-row-questions\" data-cart-row-questions><legend class=\"sr-only\">{safe_title} details</legend>\n{}</fieldset>\n",
                    render_questions_fields(
                        &it.link.custom_questions,
                        Some(&it.link.slug),
                        opts.answers
                    )
                )
            };
            body.push_str(&format!(
                "<div class=\"cart-row\" data-cart-row data-slug=\"{safe_slug}\" data-title=\"{safe_title}\" data-unit=\"{safe_unit}\" data-currency=\"{safe_cur}\"{ship_attr}{ship_note_attr} data-qty=\"{}\" data-max-qty=\"{}\" data-require-contact=\"{req_attr}\" data-allow-note=\"{note_attr}\">\n\
{thumb_html}\
<div class=\"cart-row-info\">\
<a class=\"cart-row-title\" href=\"/pay/{safe_slug}\">{safe_title}</a>\
<div class=\"cart-row-meta\">{safe_unit_disp} each{ship_meta_suffix}{stock_suffix}</div>\
</div>\n\
<div class=\"cart-row-ctrl\">\
<span class=\"cart-static-qty\" data-cart-static-qty>Qty {}</span>\
{step_html}\
<div class=\"cart-row-total\" data-cart-line-total>{safe_line_disp}</div>\
<button type=\"button\" class=\"cart-remove-btn hidden\" data-cart-remove aria-label=\"Remove {safe_title}\">Remove</button>\
</div>\n\
{row_questions_html}\
</div>\n",
                it.quantity, it.max_quantity, it.quantity
            ));
        }
        body.push_str("</div>\n");

        let unit_word = if total_units == 1 { "item" } else { "items" };
        let bd_hidden = if max_shipping_minor > 0 {
            ""
        } else {
            " hidden"
        };
        let reqs_hidden = if shipping_notes.is_empty() {
            " hidden"
        } else {
            ""
        };
        let mut reqs_inner = String::new();
        for line in &shipping_notes {
            reqs_inner.push_str(&format!("<p>{}</p>", escape_html(line)));
        }
        body.push_str(&format!(
            "<div class=\"amt-box cart-total-box\" aria-live=\"polite\" aria-atomic=\"true\">\n\
<div class=\"cart-breakdown{bd_hidden}\" id=\"cart-breakdown\">\n\
<div class=\"cart-bd-row\"><span>Items subtotal</span><span id=\"cart-subtotal\">{safe_subtotal_display}</span></div>\n\
<div class=\"cart-bd-row\"><span>Flat shipping (once per order)</span><span id=\"cart-shipping\">{safe_shipping_display}</span></div>\n\
</div>\n\
<div class=\"amt-lbl\">Total (<span id=\"cart-unit-count\">{total_units} {unit_word}</span>)</div>\n\
<div class=\"amt\" id=\"cart-grand-total\">{safe_total_display}</div>\n\
<div class=\"ship-reqs{reqs_hidden}\" id=\"cart-ship-reqs\">{reqs_inner}</div>\n\
</div>\n"
        ));

        let has_shipping = max_shipping_minor > 0 || !shipping_notes.is_empty();
        if require_contact {
            let email_val = opts
                .contact_email
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let cut: String = s.chars().take(MAX_CONTACT_EMAIL_LEN).collect();
                    format!(" value=\"{}\"", escape_html(&cut))
                })
                .unwrap_or_default();
            let handle_val = opts
                .contact_handle
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let cut: String = s.chars().take(MAX_CONTACT_HANDLE_LEN).collect();
                    format!(" value=\"{}\"", escape_html(&cut))
                })
                .unwrap_or_default();
            let contact_purpose = if has_shipping {
                format!(
                    "The seller will use this to coordinate shipping and fulfill your order; automatically deleted after {CONTACT_RETENTION_DAYS} days."
                )
            } else {
                format!(
                    "Used only to fulfill your order and automatically deleted after {CONTACT_RETENTION_DAYS} days."
                )
            };
            body.push_str(&format!(
                "<fieldset class=\"contact-box\" id=\"cart-contact-box\">\n\
<legend class=\"contact-legend\">How should the seller reach you? (enter at least one)</legend>\n\
<label class=\"lbl\" for=\"contact_email\">Email address</label>\n\
<input id=\"contact_email\" name=\"contact_email\" type=\"email\" maxlength=\"{MAX_CONTACT_EMAIL_LEN}\" autocomplete=\"email\" autocapitalize=\"none\" autocorrect=\"off\" placeholder=\"you@example.com\"{email_val}>\n\
<div class=\"contact-or\" aria-hidden=\"true\"><span>or</span></div>\n\
<label class=\"lbl\" for=\"contact_handle\">Or X @handle / Nostr npub for White Noise chat (optional if email entered)</label>\n\
<input id=\"contact_handle\" name=\"contact_handle\" type=\"text\" maxlength=\"{MAX_CONTACT_HANDLE_LEN}\" autocomplete=\"off\" autocapitalize=\"none\" autocorrect=\"off\" spellcheck=\"false\" placeholder=\"@yourhandle or npub1…\"{handle_val}>\n\
<p class=\"contact-hint\" id=\"cart-contact-hint\">For X, enter your @handle. For Nostr, enter your npub1… that can be contacted via White Noise chat. {contact_purpose}</p>\n\
</fieldset>\n"
            ));
        }

        if allow_note {
            let note_val = opts
                .note
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let cut: String = s.chars().take(MAX_NOTE_LEN).collect();
                    format!(" value=\"{}\"", escape_html(&cut))
                })
                .unwrap_or_default();
            let ship_hint_cls = if has_shipping {
                "note-hint"
            } else {
                "note-hint hidden"
            };
            body.push_str(&format!(
                "<div id=\"cart-note-wrap\">\n\
<label class=\"lbl\" for=\"note\">Note (optional)</label>\n\
<input id=\"note\" name=\"note\" type=\"text\" maxlength=\"{MAX_NOTE_LEN}\" autocomplete=\"off\" placeholder=\"For example, your order or message\"{note_val}>\n\
<p class=\"{ship_hint_cls}\" id=\"note-ship-hint\">No need to put your shipping address here — the seller will ask you directly after payment.</p>\n\
</div>\n"
            ));
        }

        body.push_str(&format!(
            "<p class=\"muted cart-cap-note hidden\" id=\"cart-cap-note\" role=\"status\" aria-live=\"polite\"></p>\n\
{pow_status_html}\
<button class=\"btn primary\" id=\"cart-submit-btn\" type=\"submit\"{pow_disabled}>Pay {safe_total_display} with Bitcoin</button>\n\
</form>\n"
        ));
        body
    };

    let empty_class = if !opts.paused && items.is_empty() {
        "cart-empty"
    } else {
        "cart-empty hidden"
    };
    let empty_html = format!(
        "<div id=\"cart-empty-state\" class=\"{empty_class}\">\n\
<p class=\"desc\">Your cart is empty. Pick items from the storefront to pay for them together in one Bitcoin payment.</p>\n\
<p><a class=\"btn primary\" href=\"/pay\">Browse items</a></p>\n\
</div>\n"
    );

    let pay_cart_v = crate::routes::page_assets::pay_cart_js_etag_hex();
    let pow_script = if !opts.paused && !items.is_empty() && opts.pow.is_some() {
        format!(
            "<script src=\"/assets/pay-pow.js?v={}\" defer></script>\n",
            crate::routes::page_assets::pay_pow_js_etag_hex()
        )
    } else {
        String::new()
    };
    let footer_privacy = if require_contact {
        "Bitcoin payments cannot be reversed. Contact info is used only to fulfill your order."
    } else {
        "Bitcoin payments cannot be reversed. No account or tracking."
    };

    let page_title = format!("Your cart — {safe_store}");
    let main_open = format!(
        "<main data-cart-page=\"1\" data-had-query=\"{had_query_attr}\" data-paused=\"{paused_attr}\" data-currency=\"{safe_currency}\" data-max-items=\"{MAX_CART_ITEMS}\" data-max-units=\"{MAX_CART_TOTAL_UNITS}\">"
    );
    let sheet_body = format!(
        "<p class=\"back-catalog-wrap\"><a class=\"back-catalog\" href=\"/pay\">← All items</a></p>\n\
<h2 class=\"title\">Review your cart</h2>\n\
{paused_html}{notices_html}{err_html}{form_html}{empty_html}"
    );
    let scripts =
        format!("<script src=\"/assets/pay-cart.js?v={pay_cart_v}\" defer></script>\n{pow_script}");
    render_pay_shell(
        PayShell {
            page_title: &page_title,
            main_open: &main_open,
            is_test_mode: opts.is_test_mode,
            logo_html: &logo,
            safe_store: &safe_store,
            subtitle: "Your cart · Bitcoin checkout",
            footer_left: footer_privacy,
            footer_right: "Easy Bitcoin Payments",
            scripts: &scripts,
        },
        &sheet_body,
    )
}

/// Server-side rendered friendly HTML notice for paused, removed, or unavailable
/// Pay Pages (so visitors never hit raw JSON errors). Zero JS, strict CSP.
pub fn render_notice_html(
    store_name: Option<&str>,
    logo_url: Option<&str>,
    heading: &str,
    message: &str,
    action_href: Option<&str>,
    action_label: Option<&str>,
    is_test_mode: bool,
) -> String {
    let safe_store = escape_html(store_name.unwrap_or("Easy Bitcoin Payments"));
    let safe_heading = escape_html(heading);
    let safe_message = escape_html(message);
    let logo = logo_markup(logo_url);
    let action_html = match (action_href, action_label) {
        (Some(href), Some(label)) if href.starts_with('/') && !href.starts_with("//") => {
            format!(
                "<p><a class=\"btn\" href=\"{}\">{}</a></p>\n",
                escape_html(href),
                escape_html(label)
            )
        }
        _ => String::new(),
    };
    let page_title = format!("{safe_heading} — {safe_store}");
    let sheet_body = format!(
        "<h2 class=\"title\">{safe_heading}</h2>\n<p class=\"desc\">{safe_message}</p>\n{action_html}"
    );
    render_pay_shell(
        PayShell {
            page_title: &page_title,
            main_open: "<main>",
            is_test_mode,
            logo_html: &logo,
            safe_store: &safe_store,
            subtitle: "Bitcoin payments (Lightning or Ark)",
            footer_left: "No account or tracking.",
            footer_right: "Easy Bitcoin Payments",
            scripts: "",
        },
        &sheet_body,
    )
}
