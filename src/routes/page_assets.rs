//! The scripts and stylesheets of the three pages (checkout, admin, setup).
//!
//! They used to sit inside the HTML, which forced the Content-Security-Policy
//! to allow inline code (`'unsafe-inline'`). Served as separate files from the
//! same server, the policy can be `script-src 'self'; style-src 'self'`: a
//! script that somehow got injected into a page would not run. The files are
//! compiled into the program and served from this fixed list only.
//!
//! `no-cache` paired with a content `ETag` makes the browser check for a newer
//! copy on every page load without re-downloading unchanged files: an upgrade
//! takes effect on the very first load, while repeat visits answer `304 Not
//! Modified` with an empty body.

use std::sync::LazyLock;

use axum::body::Bytes;
use axum::extract::Query;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use sha2::{Digest, Sha256};

const JS: &str = "application/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const NO_CACHE: &str = "no-cache";
pub(crate) const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";

/// Optional cache-busting query string (`?v=<etag>`). When the value matches
/// the asset's current content fingerprint, the response is served with
/// `public, max-age=31536000, immutable`; otherwise it falls back to the
/// asset's default `Cache-Control` (e.g. `no-cache`).
#[derive(Debug, Default, Deserialize)]
pub struct VersionQuery {
    pub v: Option<String>,
}

/// True when `version` matches `etag` (either bare hex or quoted strong ETag).
pub(crate) fn etag_matches_version(etag: &str, version: Option<&str>) -> bool {
    let Some(v) = version.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let bare = etag.trim_matches('"');
    v == bare || v == etag
}

/// In-memory decoded image (shop logo or Pay Page item photo) with precomputed
/// strong `ETag` and 12-char hex version prefix so repeat `GET` and `304`
/// requests never touch SQLite or re-hash image bytes.
#[derive(Clone, Debug)]
pub struct CachedImage {
    pub content_type: &'static str,
    pub bytes: Bytes,
    pub etag: HeaderValue,
    /// 12-char hex SHA-256 prefix emitted in `?v=<version>` URLs.
    pub version: String,
}

impl CachedImage {
    pub(crate) fn new(content_type: &'static str, bytes: Vec<u8>) -> Self {
        let etag = etag_header(&bytes);
        // `etag_header` is `"<24-char-hex>"` (first 12 bytes of SHA-256); its
        // first 12 hex chars (6 bytes) match `brand::logo_version` and
        // `pay_links::sanitize_item_image`.
        let version = etag
            .to_str()
            .expect("hex etag is ASCII")
            .trim_matches('"')
            .chars()
            .take(12)
            .collect();
        Self {
            content_type,
            bytes: Bytes::from(bytes),
            etag,
            version,
        }
    }

    pub(crate) fn matches_version(&self, version: Option<&str>) -> bool {
        let Some(v) = version.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        if v == self.version {
            return true;
        }
        let etag_str = self.etag.to_str().unwrap_or("");
        etag_matches_version(etag_str, Some(v))
    }

    pub(crate) fn respond(
        &self,
        headers: &HeaderMap,
        version: Option<&str>,
        immutable_cc: &'static str,
        fallback_cc: &'static str,
    ) -> Response {
        let cache_control = if self.matches_version(version) {
            immutable_cc
        } else {
            fallback_cc
        };
        let etag_str = self.etag.to_str().unwrap_or("");
        if if_none_match(headers, etag_str) {
            return (
                StatusCode::NOT_MODIFIED,
                [
                    (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
                    (ETAG, self.etag.clone()),
                ],
            )
                .into_response();
        }
        (
            [
                (CONTENT_TYPE, HeaderValue::from_static(self.content_type)),
                (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
                (ETAG, self.etag.clone()),
            ],
            self.bytes.clone(),
        )
            .into_response()
    }
}

/// A compiled-in static file served with a content-derived strong `ETag`
/// (computed once on first request) and `304 Not Modified` support.
pub(crate) struct StaticAsset {
    content_type: &'static str,
    cache_control: &'static str,
    body: &'static [u8],
    etag: LazyLock<HeaderValue>,
}

impl StaticAsset {
    pub(crate) const fn new(
        content_type: &'static str,
        cache_control: &'static str,
        body: &'static [u8],
        etag: fn() -> HeaderValue,
    ) -> Self {
        Self {
            content_type,
            cache_control,
            body,
            etag: LazyLock::new(etag),
        }
    }

    pub(crate) fn body(&'static self) -> &'static [u8] {
        self.body
    }

    pub(crate) fn etag_hex(&'static self) -> &'static str {
        self.etag
            .to_str()
            .expect("hex etag is ASCII")
            .trim_matches('"')
    }

    #[cfg(test)]
    pub(crate) fn respond(&'static self, headers: &HeaderMap) -> Response {
        self.respond_versioned(headers, None)
    }

    pub(crate) fn respond_versioned(
        &'static self,
        headers: &HeaderMap,
        version: Option<&str>,
    ) -> Response {
        let etag: &HeaderValue = &self.etag;
        let etag_str = etag.to_str().expect("hex etag is ASCII");
        let cache_control = if etag_matches_version(etag_str, version) {
            IMMUTABLE_CACHE
        } else {
            self.cache_control
        };
        if if_none_match(headers, etag_str) {
            return (
                StatusCode::NOT_MODIFIED,
                [
                    (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
                    (ETAG, etag.clone()),
                ],
                (),
            )
                .into_response();
        }
        (
            StatusCode::OK,
            [
                (CONTENT_TYPE, HeaderValue::from_static(self.content_type)),
                (CACHE_CONTROL, HeaderValue::from_static(cache_control)),
                (ETAG, etag.clone()),
            ],
            self.body,
        )
            .into_response()
    }
}

/// Strong quoted ETag from the first 12 bytes (96 bits) of SHA-256.
pub(crate) fn etag_header(bytes: &[u8]) -> HeaderValue {
    let hex = hex::encode(&Sha256::digest(bytes)[..12]);
    HeaderValue::from_str(&format!("\"{hex}\"")).expect("hex etag is a valid header value")
}

/// RFC 9110 §13.1.2 weak-comparison check for `If-None-Match` against `etag`.
pub(crate) fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

macro_rules! static_asset {
    ($name:ident, $ct:expr, $cc:expr, $bytes:expr) => {
        static $name: $crate::routes::page_assets::StaticAsset = {
            const BODY: &[u8] = $bytes;
            fn etag() -> axum::http::HeaderValue {
                $crate::routes::page_assets::etag_header(BODY)
            }
            $crate::routes::page_assets::StaticAsset::new($ct, $cc, BODY, etag)
        };
    };
}
pub(crate) use static_asset;

static_asset!(
    CHECKOUT_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/checkout.js")
);
static_asset!(
    CHECKOUT_CSS,
    CSS,
    NO_CACHE,
    include_bytes!("../../assets/checkout.css")
);
static_asset!(
    DASHBOARD_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/dashboard.js")
);
static_asset!(
    DASHBOARD_CSS,
    CSS,
    NO_CACHE,
    include_bytes!("../../assets/dashboard.css")
);
static_asset!(
    SETUP_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/setup.js")
);
static_asset!(
    SETUP_CSS,
    CSS,
    NO_CACHE,
    include_bytes!("../../assets/setup.css")
);
static_asset!(
    INVOICE_PRINT_CSS,
    CSS,
    NO_CACHE,
    include_bytes!("../../assets/invoice-print.css")
);
static_asset!(
    PAY_CSS,
    CSS,
    NO_CACHE,
    include_bytes!("../../assets/pay.css")
);
static_asset!(
    PAY_POW_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/pay-pow.js")
);
static_asset!(
    PAY_QTY_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/pay-qty.js")
);
static_asset!(
    PAY_CART_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/pay-cart.js")
);
static_asset!(
    PAY_PAGE_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/pay-page.js")
);
static_asset!(
    EMBED_JS,
    JS,
    NO_CACHE,
    include_bytes!("../../assets/embed.js")
);

pub(crate) fn checkout_js_etag_hex() -> &'static str {
    CHECKOUT_JS.etag_hex()
}

pub(crate) fn checkout_css_etag_hex() -> &'static str {
    CHECKOUT_CSS.etag_hex()
}

pub(crate) fn dashboard_js_etag_hex() -> &'static str {
    DASHBOARD_JS.etag_hex()
}

pub(crate) fn dashboard_css_etag_hex() -> &'static str {
    DASHBOARD_CSS.etag_hex()
}

pub(crate) fn setup_js_etag_hex() -> &'static str {
    SETUP_JS.etag_hex()
}

pub(crate) fn setup_css_etag_hex() -> &'static str {
    SETUP_CSS.etag_hex()
}

pub(crate) fn invoice_print_css_etag_hex() -> &'static str {
    INVOICE_PRINT_CSS.etag_hex()
}

pub(crate) fn pay_css_etag_hex() -> &'static str {
    PAY_CSS.etag_hex()
}

pub(crate) fn pay_pow_js_etag_hex() -> &'static str {
    PAY_POW_JS.etag_hex()
}

pub(crate) fn pay_qty_js_etag_hex() -> &'static str {
    PAY_QTY_JS.etag_hex()
}

pub(crate) fn pay_cart_js_etag_hex() -> &'static str {
    PAY_CART_JS.etag_hex()
}

pub(crate) fn pay_page_js_etag_hex() -> &'static str {
    PAY_PAGE_JS.etag_hex()
}

pub async fn checkout_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    CHECKOUT_JS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn checkout_css(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    CHECKOUT_CSS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn dashboard_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    DASHBOARD_JS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn dashboard_css(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    DASHBOARD_CSS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn setup_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    SETUP_JS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn setup_css(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    SETUP_CSS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn invoice_print_css(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    INVOICE_PRINT_CSS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn pay_css(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    PAY_CSS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn pay_pow_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    PAY_POW_JS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn pay_qty_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    PAY_QTY_JS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn pay_cart_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    PAY_CART_JS.respond_versioned(&headers, q.v.as_deref())
}

pub async fn pay_page_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    PAY_PAGE_JS.respond_versioned(&headers, q.v.as_deref())
}

/// Optional self-hosted Pay Page button embed script (`/assets/embed.js`).
/// Explicitly allows cross-origin `<script>` inclusion (`Cross-Origin-Resource-Policy:
/// cross-origin`) so merchants can embed it on their own website while every other
/// EBP asset stays `same-origin` and every EBP page keeps `frame-ancestors 'none'`.
pub async fn embed_js(Query(q): Query<VersionQuery>, headers: HeaderMap) -> Response {
    let mut resp = EMBED_JS.respond_versioned(&headers, q.v.as_deref());
    resp.headers_mut().insert(
        axum::http::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    static SAMPLE: StaticAsset = {
        const BODY: &[u8] = b"console.log('ebp');";
        fn etag() -> HeaderValue {
            etag_header(BODY)
        }
        StaticAsset::new(JS, NO_CACHE, BODY, etag)
    };

    #[test]
    fn if_none_match_handles_exact_weak_list_wildcard_and_mismatch() {
        let tag = "\"aabbccddeeff001122334455\"";
        let headers_with = |values: &[&str]| {
            let mut h = HeaderMap::new();
            for v in values {
                h.append(IF_NONE_MATCH, HeaderValue::from_str(v).unwrap());
            }
            h
        };
        assert!(!if_none_match(&HeaderMap::new(), tag));
        assert!(if_none_match(&headers_with(&[tag]), tag));
        assert!(if_none_match(&headers_with(&[&format!("W/{tag}")]), tag));
        assert!(if_none_match(
            &headers_with(&[&format!("\"other\", {tag}")]),
            tag
        ));
        assert!(if_none_match(&headers_with(&["\"first\"", tag]), tag));
        assert!(if_none_match(&headers_with(&["*"]), tag));
        assert!(!if_none_match(&headers_with(&["\"stale\""]), tag));
    }

    #[test]
    fn static_asset_answers_200_with_etag_and_304_on_matching_if_none_match() {
        let fresh = SAMPLE.respond(&HeaderMap::new());
        assert_eq!(fresh.status(), StatusCode::OK);
        assert_eq!(fresh.headers()[CONTENT_TYPE], JS);
        assert_eq!(fresh.headers()[CACHE_CONTROL], NO_CACHE);
        let etag = fresh.headers()[ETAG].clone();
        assert!(etag.to_str().unwrap().starts_with('"'));
        assert!(etag.to_str().unwrap().ends_with('"'));

        let mut conditional = HeaderMap::new();
        conditional.insert(IF_NONE_MATCH, etag.clone());
        let cached = SAMPLE.respond(&conditional);
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cached.headers()[ETAG], etag);
        assert_eq!(cached.headers()[CACHE_CONTROL], NO_CACHE);

        let mut stale = HeaderMap::new();
        stale.insert(IF_NONE_MATCH, HeaderValue::from_static("\"old-release\""));
        let upgraded = SAMPLE.respond(&stale);
        assert_eq!(upgraded.status(), StatusCode::OK);
        assert_eq!(upgraded.headers()[ETAG], etag);
    }

    #[test]
    fn static_asset_uses_immutable_cache_only_when_version_matches_etag() {
        let hex = SAMPLE.etag_hex();
        let quoted = format!("\"{hex}\"");

        // Matching bare hex ETag -> immutable on both 200 and 304.
        let hit = SAMPLE.respond_versioned(&HeaderMap::new(), Some(hex));
        assert_eq!(hit.status(), StatusCode::OK);
        assert_eq!(hit.headers()[CACHE_CONTROL], IMMUTABLE_CACHE);

        let mut cond = HeaderMap::new();
        cond.insert(IF_NONE_MATCH, HeaderValue::from_str(&quoted).unwrap());
        let hit_304 = SAMPLE.respond_versioned(&cond, Some(hex));
        assert_eq!(hit_304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(hit_304.headers()[CACHE_CONTROL], IMMUTABLE_CACHE);

        // Matching quoted ETag -> immutable.
        let hit_quoted = SAMPLE.respond_versioned(&HeaderMap::new(), Some(&quoted));
        assert_eq!(hit_quoted.headers()[CACHE_CONTROL], IMMUTABLE_CACHE);

        // Missing, empty, or mismatched `?v=` -> safe `no-cache` fallback.
        for v in [None, Some(""), Some("   "), Some("stale-etag")] {
            let resp = SAMPLE.respond_versioned(&HeaderMap::new(), v);
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(
                resp.headers()[CACHE_CONTROL],
                NO_CACHE,
                "unexpected Cache-Control for v={v:?}"
            );
        }
    }

    #[tokio::test]
    async fn embed_js_allows_cross_origin_script_inclusion_only() {
        let embed = embed_js(Query(VersionQuery::default()), HeaderMap::new()).await;
        assert_eq!(embed.status(), StatusCode::OK);
        assert_eq!(embed.headers()[CONTENT_TYPE], JS);
        assert_eq!(
            embed
                .headers()
                .get("cross-origin-resource-policy")
                .and_then(|v| v.to_str().ok()),
            Some("cross-origin")
        );

        let checkout = checkout_js(Query(VersionQuery::default()), HeaderMap::new()).await;
        assert!(
            checkout
                .headers()
                .get("cross-origin-resource-policy")
                .is_none(),
            "checkout_js must defer to security_headers same-origin default"
        );
        assert_eq!(checkout.headers()[CACHE_CONTROL], NO_CACHE);

        let immutable = checkout_js(
            Query(VersionQuery {
                v: Some(checkout_js_etag_hex().to_string()),
            }),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(immutable.status(), StatusCode::OK);
        assert_eq!(immutable.headers()[CACHE_CONTROL], IMMUTABLE_CACHE);
    }
}
