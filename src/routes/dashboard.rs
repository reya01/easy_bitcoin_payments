use std::sync::LazyLock;

use axum::response::{Html, Redirect};

use crate::routes::{
    checkout::qr_js_etag_hex,
    page_assets::{dashboard_css_etag_hex, dashboard_js_etag_hex},
};

const DASHBOARD_HTML: &str = include_str!("../../assets/dashboard.html");

static VERSIONED_DASHBOARD_HTML: LazyLock<String> = LazyLock::new(|| {
    DASHBOARD_HTML
        .replacen(
            "href=\"/assets/dashboard.css\"",
            &format!(
                "href=\"/assets/dashboard.css?v={}\"",
                dashboard_css_etag_hex()
            ),
            1,
        )
        .replacen(
            "src=\"/assets/qr.js\"",
            &format!("src=\"/assets/qr.js?v={}\"", qr_js_etag_hex()),
            1,
        )
        .replacen(
            "src=\"/assets/dashboard.js\"",
            &format!("src=\"/assets/dashboard.js?v={}\"", dashboard_js_etag_hex()),
            1,
        )
});

pub async fn root() -> Redirect {
    Redirect::to("/dashboard")
}

/// Merchant dashboard shell. Keeps `Cache-Control: no-store` (from
/// `security_headers`), while stamping `?v=<etag>` on JS/CSS assets so browsers
/// cache those subresources immutably across visits.
pub async fn dashboard() -> Html<&'static str> {
    Html(VERSIONED_DASHBOARD_HTML.as_str())
}
