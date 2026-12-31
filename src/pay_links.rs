//! Opt-in public Payment Links (`/pay` and `/pay/{slug}`).
//!
//! Off by default until the merchant turns it on in the Get Paid tab. Every visitor
//! submission creates a fresh, single-use invoice in `invoices` with
//! `source = 'pay_link'` (no address reuse, 15-minute expiry, strict per-IP,
//! global, and open-invoice caps). All validation, money conversion, bounds
//! enforcement, SQLite queries, and HTML rendering live here in Rust.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::error::AppError;
use crate::rates::{fiat_to_sats, RateQuote};
use crate::settings;
use crate::util::new_id;

/// Settings key controlling whether public `/pay` endpoints are live.
pub const ENABLED_KEY: &str = "pay_links_enabled";
/// Maximum payment links one store may create.
pub const MAX_LINKS_PER_STORE: i64 = 50;
/// Maximum open (`pending`, unexpired) invoices created via public payment
/// links across the entire server. Checked before calling `barkd` so a
/// distributed flood cannot exhaust wallet resources or fill SQLite.
pub const MAX_OPEN_INVOICES: i64 = 100;
/// Public payment-link invoices stay open for 15 minutes (short expiry so
/// unpaid spam clears out of `MAX_OPEN_INVOICES` quickly).
pub const OPEN_SECS: i64 = 15 * 60;
/// Minimum charge allowed on any public payment link (avoids dust spam).
pub const MIN_AMOUNT_SATS: i64 = 1_000;
/// Per-IP rate limit for `POST /pay/{slug}` (invoice creation).
pub const CREATE_PER_IP_PER_MINUTE: u32 = 5;
/// Per-IP hourly rate limit for `POST /pay/{slug}`.
pub const CREATE_PER_IP_PER_HOUR: u32 = 20;
/// Per-IP cap for invoice creations in one open-invoice window (15 minutes):
/// stays above `pow::IP_ATTEMPTS_BEFORE_POW` (3) so progressive PoW can gate
/// repeat attempts before hard-blocking, while capping one client well below
/// the per-link and global open-invoice pools.
pub const CREATE_PER_IP_PER_WINDOW: u32 = 10;
/// Global rate limit across ALL visitors combined for `POST /pay/{slug}`.
pub const CREATE_GLOBAL_PER_MINUTE: u32 = 30;
/// One payment link may hold at most this many open invoices at once; it keeps
/// a single link from consuming the shared open-invoice pool.
pub const MAX_OPEN_INVOICES_PER_LINK: i64 = 20;
/// Multi-item cart checkouts share their own open-invoice ceiling so a single
/// flood of 20-item carts cannot lock out individual `/pay/{slug}` checkouts
/// across the entire catalog.
pub const MAX_OPEN_CART_INVOICES: i64 = 20;
/// Maximum concurrent unpaid (`pending`/`underpaid`, unexpired) Pay Page
/// invoices one client IP may hold open at once. Paying an order frees the
/// slot immediately, so legitimate repeat buyers are unaffected while a few
/// IPs cannot starve the 20-slot per-link or 100-slot global pools.
pub const MAX_OPEN_INVOICES_PER_IP: usize = 3;

const MAX_SLUG_LEN: usize = 48;
const MAX_TITLE_LEN: usize = 80;
const MAX_DESC_LEN: usize = 240;
const MAX_NOTE_LEN: usize = 120;
/// Maximum length of an optional buyer-facing shipping requirements note.
pub const MAX_SHIPPING_NOTE_LEN: usize = 160;
const MAX_PRESETS: usize = 6;

/// Maximum length of an optional buyer email address on contact-enabled Pay Pages.
pub const MAX_CONTACT_EMAIL_LEN: usize = 254;
/// Maximum length of an optional buyer Nostr or X handle on contact-enabled Pay Pages.
pub const MAX_CONTACT_HANDLE_LEN: usize = 120;
/// Hard retention cap (days) for encrypted buyer contact records before automatic deletion.
pub const CONTACT_RETENTION_DAYS: i64 = 90;

/// Default per-order quantity cap when `allow_quantity` is enabled.
pub const DEFAULT_MAX_QUANTITY: u32 = 10;
/// Hard server ceiling on per-order quantity (cannot be exceeded by merchant or buyer).
pub const MAX_QUANTITY_HARD_CAP: u32 = 50;
/// Maximum distinct Pay Page items allowed in one multi-item cart checkout.
pub const MAX_CART_ITEMS: usize = 20;
/// Maximum total units summed across all items in one multi-item cart checkout.
pub const MAX_CART_TOTAL_UNITS: u32 = 100;
/// Maximum configurable stock cap on a single Pay Page.
pub const MAX_STOCK_LIMIT: i64 = 1_000_000;
/// Maximum accepted close timestamp (`2100-01-01T00:00:00Z`).
pub const MAX_CLOSES_AT: i64 = 4_102_444_800;
/// Allowed storefront ordering range.
pub const MIN_SORT_ORDER: i64 = -10_000;
/// Maximum storefront ordering value.
pub const MAX_SORT_ORDER: i64 = 10_000;
/// Maximum item photo size accepted per Pay Page (250 KB, sanitized PNG/JPEG/WebP).
pub const MAX_IMAGE_BYTES: usize = 250 * 1024;
/// Maximum photos stored per Pay Page (slot 0 cover + slots 1..=4 gallery).
pub const MAX_PHOTOS_PER_LINK: usize = 5;
/// Maximum custom checkout questions per Pay Page.
pub const MAX_CUSTOM_QUESTIONS: usize = 5;
/// Maximum length of a custom checkout question label.
pub const MAX_QUESTION_LABEL_LEN: usize = 60;
/// Maximum length of a buyer's answer to a custom checkout question.
pub const MAX_QUESTION_ANSWER_LEN: usize = 120;
/// Maximum choices on a dropdown (`select`) custom checkout question.
pub const MAX_QUESTION_OPTIONS: usize = 12;
/// Maximum length of one dropdown choice label.
pub const MAX_QUESTION_OPTION_LEN: usize = 40;
/// Maximum encrypted waitlist contacts stored per Pay Page.
pub const MAX_WAITLIST_PER_LINK: i64 = 500;
/// Maximum encrypted waitlist contacts stored across the whole server.
pub const MAX_WAITLIST_TOTAL: i64 = 5_000;
/// Per-IP waitlist signup limit per minute.
pub const WAITLIST_PER_IP_PER_MINUTE: u32 = 5;
/// Per-IP waitlist signup limit per hour.
pub const WAITLIST_PER_IP_PER_HOUR: u32 = 20;
/// Global waitlist signup limit per minute (checked post-validation & post-PoW).
pub const WAITLIST_GLOBAL_PER_MINUTE: u32 = 60;

/// Default label for the copy-paste "Pay with Bitcoin" website button.
pub const DEFAULT_BUTTON_LABEL: &str = "Pay with Bitcoin";
/// Maximum character length of a custom website button label.
pub const MAX_BUTTON_LABEL_LEN: usize = 60;
/// Default accent colour used when the store has not set a custom brand colour.
const DEFAULT_BUTTON_ACCENT: &str = "#ff8a00";

const SUPPORTED_FIAT: &[&str] = &["USD", "EUR", "GBP", "CAD", "AUD", "CHF", "JPY"];
const RESERVED_SLUGS: &[&str] = &[
    "api",
    "admin",
    "assets",
    "brand",
    "cart",
    "checkout",
    "edit",
    "health",
    "new",
    "pay",
    "setup",
    "well-known",
];

fn default_question_kind() -> String {
    "text".to_string()
}

/// One merchant-configured custom checkout form question on a Pay Page
/// (e.g. "T-shirt size", "Engraving text", "Attendee name", "Local pickup day").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomQuestion {
    #[serde(default)]
    pub id: String,
    pub label: String,
    /// `"text"` (short text input) or `"select"` (dropdown choices).
    #[serde(default = "default_question_kind")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default)]
    pub required: bool,
}

/// One validated buyer answer to a [`CustomQuestion`], persisted inside
/// `invoices.metadata_json` (`"pay_link_answers"`) for owner orders, CSV, and webhooks
/// (never shown on shareable `/r/{token}` receipts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_title: Option<String>,
    pub label: String,
    pub value: String,
}

/// One decrypted waitlist signup entry returned to the signed-in owner dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaitlistEntry {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub created_at: String,
}

/// Outcome of a public `POST /pay/{slug}/waitlist` signup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitlistJoinOutcome {
    Added,
    AlreadyJoined,
    Full,
}

/// Validated buyer contact details for Pay Pages with `require_contact = true`.
/// Encrypted at rest in `invoice_contacts` via `SecretBox`, never logged, and
/// auto-deleted after 90 days (or after unpaid expiry once the late window ends).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuyerContact {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PayLink {
    pub id: String,
    pub store_id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    /// `"SATS"` or one of [`SUPPORTED_FIAT`].
    pub currency: String,
    /// Fixed charge string in `currency` (e.g. `"25"` or `"10000"`). When set,
    /// client-submitted amounts are ignored completely.
    pub fixed_amount: Option<String>,
    /// Quick-pick preset amount strings in `currency` (e.g. `["5", "10", "25"]`).
    pub presets: Vec<String>,
    /// Whether visitors may type their own amount (ignored when `fixed_amount` is set).
    pub allow_custom: bool,
    pub min_sats: i64,
    pub max_sats: Option<i64>,
    pub allow_note: bool,
    pub return_url: Option<String>,
    pub active: bool,
    pub created_at: i64,
    pub updated_at: i64,
    /// Whether visitors may pick a quantity (`1..=max_quantity`) on a fixed-price link.
    pub allow_quantity: bool,
    /// Per-order quantity cap (`1..=MAX_QUANTITY_HARD_CAP`).
    pub max_quantity: u32,
    /// Optional total units available across all paid orders (`None` = unlimited).
    pub stock_limit: Option<i64>,
    /// Total units paid across settled (`paid` / `overpaid`) orders.
    pub sold_count: i64,
    /// Optional Unix timestamp after which new payments are refused.
    pub closes_at: Option<i64>,
    /// Whether this active link appears in the public `/pay` directory.
    pub show_in_directory: bool,
    /// Whether this link hides from `/pay` once sold out (direct `/pay/{slug}` still shows Sold out).
    pub hide_when_sold_out: bool,
    /// Storefront display order (lower values appear first).
    pub sort_order: i64,
    /// Content version tag of the optional cover photo (slot 0), if uploaded.
    pub image_version: Option<String>,
    /// Content version tags of all uploaded photos in display order (`0..5`, slot 0 first).
    pub image_versions: Vec<String>,
    /// Whether buyers must enter an email address or a Nostr / X handle before checkout.
    pub require_contact: bool,
    /// `"simple"` (tips/donations/quick payments) or `"store"` (one-page store item with order tracking).
    pub kind: String,
    /// Optional flat shipping amount in `currency`, charged once per order (only on fixed-price pages).
    pub shipping_amount: Option<String>,
    /// Optional short buyer-facing shipping requirements note (e.g. regions shipped to; max 160 chars).
    pub shipping_note: Option<String>,
    /// Optional structured buyer questions shown before paying (up to 5).
    pub custom_questions: Vec<CustomQuestion>,
    /// Optional Unix timestamp before which this item is a scheduled drop (not yet buyable).
    pub opens_at: Option<i64>,
    /// Whether visitors can leave a contact on the waitlist when sold out or before a scheduled drop.
    pub allow_waitlist: bool,
    /// Number of stored encrypted waitlist signups for this Pay Page.
    pub waitlist_count: i64,
}

/// Simple Pay Page kind (tips, donations, quick payments).
pub const KIND_SIMPLE: &str = "simple";
/// Rich one-page Store item kind (early testing; tracks orders for fulfillment & alerts).
pub const KIND_STORE: &str = "store";

pub fn validate_kind(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "" | KIND_SIMPLE => Ok(KIND_SIMPLE.to_string()),
        KIND_STORE => Ok(KIND_STORE.to_string()),
        _ => Err(AppError::BadRequest(
            "Pay page type must be 'simple' or 'store'.".into(),
        )),
    }
}

/// Outcome returned when a settled Pay Page invoice is recorded inside `invoice::record_payment`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaidSaleOutcome {
    /// True if `sold_count` now exceeds `stock_limit` (triggers high-priority oversold alert).
    pub oversold: bool,
    /// True if this Pay Page tracks fulfillment orders (triggers `pay_link_order_paid` alert).
    pub order_tracked: bool,
}

/// Immutable snapshot of one line item inside a multi-item cart invoice
/// (stored in `invoice_line_items`, surfaced in owner orders, receipts, and webhooks).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct StoredLineItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_link_id: Option<String>,
    pub slug: String,
    pub title: String,
    pub currency: String,
    pub unit_amount: String,
    pub unit_amount_minor: i64,
    pub quantity: u32,
    pub line_total_display: String,
}

/// Parsed `(slug, quantity)` item requested in a cart query or form submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CartItemInput {
    pub slug: String,
    pub quantity: u32,
}

/// Server-resolved charge for a multi-item cart checkout (all totals computed in Rust).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCartCharge {
    pub amount_sats: i64,
    pub currency: String,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub subtotal_display: String,
    pub shipping_amount: Option<String>,
    pub shipping_display: Option<String>,
    pub total_display: String,
    pub rate: Option<String>,
    pub rate_source: Option<String>,
    pub rate_locked_at: Option<i64>,
    pub items: Vec<StoredLineItem>,
    pub require_contact: bool,
    pub allow_note: bool,
    pub track_order: bool,
    pub summary_label: String,
}

/// One validated item shown on the `/pay/cart` review & checkout page.
#[derive(Debug, Clone)]
pub struct CartReviewItem {
    pub link: PayLink,
    pub quantity: u32,
    pub max_quantity: u32,
    pub unit_display: String,
    pub line_total_display: String,
    pub unit_minor: i64,
    pub shipping_minor: i64,
    pub shipping_display: Option<String>,
}

/// Owner-only view of a settled Pay Page store order for the Get Paid fulfillment checklist.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PayLinkOrder {
    pub invoice_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_link_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_link_slug: Option<String>,
    pub pay_link_title: String,
    pub quantity: u32,
    /// Itemized line items for multi-item cart orders (omitted on legacy single-item orders).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<StoredLineItem>,
    /// Invoice payment status (`"paid"` or `"overpaid"`). Future multi-stage
    /// fulfillment workflows (`packed` / `shipped`) must add a separate
    /// `fulfillment_status` field rather than repurposing `status`.
    pub status: String,
    pub amount_sats: i64,
    pub paid_sats: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fiat_currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fiat_amount: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shipping_display: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Buyer's answers to any custom checkout form questions (omitted when none).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<QuestionAnswer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buyer_contact: Option<BuyerContact>,
    pub paid_at: String,
    pub handled_at: Option<String>,
}

impl PayLink {
    /// True when a finite stock limit was exceeded (e.g. simultaneous payment for the last unit).
    pub fn is_oversold(&self) -> bool {
        self.stock_limit.is_some_and(|cap| self.sold_count > cap)
    }

    /// True when this Pay Page is a Store item (or uses store fulfillment features).
    pub fn is_store_item(&self) -> bool {
        self.kind == KIND_STORE
            || self.require_contact
            || self.stock_limit.is_some()
            || self.allow_quantity
            || self.shipping_amount.is_some()
            || self.shipping_note.is_some()
            || !self.custom_questions.is_empty()
            || self.opens_at.is_some()
            || self.allow_waitlist
    }

    /// Units still available (`Some(0)` when sold out or oversold, `None` when unlimited).
    pub fn remaining_stock(&self) -> Option<i64> {
        self.stock_limit
            .map(|cap| cap.saturating_sub(self.sold_count).max(0))
    }
}

/// Live availability of an active Pay Page at a given Unix timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkAvailability {
    /// Accepting payments; `remaining` is `Some(n)` (`n >= 1`) when stock-capped.
    Available { remaining: Option<i64> },
    /// Before `opens_at` (scheduled product drop / timed event ticket release).
    Scheduled { opens_at: i64 },
    /// Past `closes_at`.
    Closed,
    /// `stock_limit` reached or exceeded.
    SoldOut,
}

/// Reason a Pay Page cannot accept a checkout right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvailabilityError {
    NotOpenYet { opens_at: i64 },
    Closed,
    SoldOut,
    InsufficientStock { remaining: i64 },
}

/// Format a Unix timestamp into human-readable UTC (`YYYY-MM-DD HH:MM UTC`).
pub fn format_utc_timestamp(ts: i64) -> String {
    let iso = crate::util::to_rfc3339(ts);
    if iso.len() >= 16 {
        let date = &iso[..10];
        let hm = &iso[11..16];
        format!("{date} {hm} UTC")
    } else {
        iso
    }
}

impl AvailabilityError {
    pub fn message(self) -> String {
        match self {
            Self::NotOpenYet { opens_at } => format!(
                "This item is not open for purchase yet. Opens on {}.",
                format_utc_timestamp(opens_at)
            ),
            Self::Closed => "This payment page is closed and no longer accepting payments.".into(),
            Self::SoldOut => "This item is sold out.".into(),
            Self::InsufficientStock { remaining: 1 } => {
                "Only 1 left in stock — try again to pay for 1.".into()
            }
            Self::InsufficientStock { remaining } => {
                format!("Only {remaining} left in stock. Choose a smaller quantity.")
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreatePayLink {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub currency: String,
    pub fixed_amount: Option<String>,
    pub presets: Vec<String>,
    pub allow_custom: bool,
    pub min_sats: Option<i64>,
    pub max_sats: Option<i64>,
    pub allow_note: bool,
    pub return_url: Option<String>,
    pub allow_quantity: bool,
    pub max_quantity: Option<u32>,
    pub stock_limit: Option<i64>,
    pub closes_at: Option<i64>,
    pub show_in_directory: bool,
    pub hide_when_sold_out: bool,
    pub sort_order: i64,
    pub require_contact: bool,
    pub kind: String,
    pub shipping_amount: Option<String>,
    pub shipping_note: Option<String>,
    pub custom_questions: Vec<CustomQuestion>,
    pub opens_at: Option<i64>,
    pub allow_waitlist: bool,
}

impl Default for CreatePayLink {
    fn default() -> Self {
        Self {
            slug: String::new(),
            title: String::new(),
            description: String::new(),
            currency: "SATS".to_string(),
            fixed_amount: None,
            presets: Vec::new(),
            allow_custom: true,
            min_sats: None,
            max_sats: None,
            allow_note: false,
            return_url: None,
            allow_quantity: false,
            max_quantity: None,
            stock_limit: None,
            closes_at: None,
            show_in_directory: true,
            hide_when_sold_out: false,
            sort_order: 0,
            require_contact: false,
            kind: KIND_SIMPLE.to_string(),
            shipping_amount: None,
            shipping_note: None,
            custom_questions: Vec::new(),
            opens_at: None,
            allow_waitlist: false,
        }
    }
}

/// Partial owner update for an existing Pay Page (price, flat shipping, store options,
/// custom questions, scheduled drop, waitlist, restock, visibility, ordering).
#[derive(Debug, Clone, Default)]
pub struct UpdatePayLink {
    pub title: Option<String>,
    pub description: Option<String>,
    pub fixed_amount: Option<String>,
    pub allow_note: Option<bool>,
    pub return_url: Option<Option<String>>,
    pub allow_quantity: Option<bool>,
    pub max_quantity: Option<u32>,
    pub stock_limit: Option<Option<i64>>,
    pub closes_at: Option<Option<i64>>,
    pub show_in_directory: Option<bool>,
    pub hide_when_sold_out: Option<bool>,
    pub sort_order: Option<i64>,
    pub require_contact: Option<bool>,
    pub kind: Option<String>,
    pub shipping_amount: Option<Option<String>>,
    pub shipping_note: Option<Option<String>>,
    pub custom_questions: Option<Vec<CustomQuestion>>,
    pub opens_at: Option<Option<i64>>,
    pub allow_waitlist: Option<bool>,
}

fn valid_ascii_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return false;
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    let tld = labels[labels.len() - 1];
    let is_alpha_tld = tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic());
    let is_punycode_tld = tld.len() >= 6
        && tld[..4].eq_ignore_ascii_case("xn--")
        && tld[4..].bytes().all(|b| b.is_ascii_alphanumeric());
    is_alpha_tld || is_punycode_tld
}

/// Basic RFC-aligned email format check (single `@`, clean local part, valid
/// domain with dot + alphabetic TLD, no whitespace or control characters).
pub fn validate_contact_email(raw: &str) -> Result<String, AppError> {
    if raw.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CONTACT_EMAIL_LEN {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || !c.is_ascii())
    {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    let mut parts = trimmed.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    };
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(
                    b,
                    b'<' | b'>'
                        | b'('
                        | b')'
                        | b'['
                        | b']'
                        | b'\\'
                        | b','
                        | b';'
                        | b':'
                        | b'"'
                        | b'@'
                        | b'?'
                        | b'&'
                        | b'#'
                        | b'%'
                )
        })
        || !valid_ascii_domain(domain)
    {
        return Err(AppError::BadRequest(
            "Enter a valid email address (for example, you@example.com).".into(),
        ));
    }
    Ok(format!("{local}@{}", domain.to_ascii_lowercase()))
}

/// Verify a 63-character NIP-19 Nostr `npub1…` using the standard BIP-173
/// Bech32 error-detecting checksum (catches truncated or mistyped npubs).
fn valid_bech32_npub(lower: &str) -> bool {
    const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    const GEN: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    if lower.len() != 63 || !lower.starts_with("npub1") {
        return false;
    }
    // HRP expansion for "npub": [b >> 5 for b in "npub"] + [0] + [b & 31 for b in "npub"].
    let mut chk: u32 = 1;
    let step = |chk: &mut u32, v: u32| {
        let b = *chk >> 25;
        *chk = ((*chk & 0x01ff_ffff) << 5) ^ v;
        for (i, &g) in GEN.iter().enumerate() {
            if ((b >> i) & 1) != 0 {
                *chk ^= g;
            }
        }
    };
    for &b in b"npub" {
        step(&mut chk, u32::from(b >> 5));
    }
    step(&mut chk, 0);
    for &b in b"npub" {
        step(&mut chk, u32::from(b & 31));
    }
    for (idx, &ch) in lower.as_bytes()[5..].iter().enumerate() {
        let Some(pos) = CHARSET.iter().position(|&c| c == ch) else {
            return false;
        };
        // A 32-byte (256-bit) pubkey encodes into 52 5-bit groups (260 bits);
        // BIP-173 / NIP-19 mandates the 4 trailing padding bits of group 51 be 0.
        if idx == 51 && (pos & 0x0f) != 0 {
            return false;
        }
        step(&mut chk, pos as u32);
    }
    chk == 1
}

/// Validate a Nostr `npub1…` (contactable via White Noise chat) or an X `@handle`
/// (`@` followed by 1–15 letters, numbers, or underscores).
///
/// Friendly normalization: strips a leading `nostr:` URI prefix before `npub1…`
/// and converts `https://x.com/<handle>` / `x.com/<handle>` / `twitter.com/<handle>`
/// profile URLs into `@<handle>`.
pub fn validate_contact_handle(raw: &str) -> Result<String, AppError> {
    if raw.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    let head = trimmed
        .chars()
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    if head.starts_with("nprofile") || head.starts_with("nostr:nprofile") {
        return Err(AppError::BadRequest(
            "Please paste your Nostr npub1… public key (not an nprofile1… link) so the seller can reach you on White Noise chat."
                .into(),
        ));
    }
    if trimmed.len() > MAX_CONTACT_HANDLE_LEN {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || !c.is_ascii())
    {
        return Err(AppError::BadRequest(
            "Enter a Nostr npub1… (for White Noise chat) or an X @handle (for example, @satoshi)."
                .into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let nostr_candidate = lower.strip_prefix("nostr:").unwrap_or(&lower);
    if nostr_candidate.starts_with("npub") {
        if valid_bech32_npub(nostr_candidate) {
            return Ok(nostr_candidate.to_string());
        }
        return Err(AppError::BadRequest(
            "That does not look like a valid Nostr npub1… (check for typos or missing characters)."
                .into(),
        ));
    }
    // Normalize common X / Twitter profile URLs (e.g. from mobile "Share profile"
    // or iOS auto-capitalized "Https://...").
    let x_url_tail = if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        &trimmed[8..]
    } else if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        &trimmed[7..]
    } else {
        trimmed
    };
    let x_url_lower = x_url_tail.to_ascii_lowercase();
    let x_path_offset = [
        "www.x.com/",
        "mobile.x.com/",
        "x.com/",
        "www.twitter.com/",
        "mobile.twitter.com/",
        "twitter.com/",
    ]
    .iter()
    .find(|prefix| x_url_lower.starts_with(**prefix))
    .map(|prefix| prefix.len());
    if let Some(off) = x_path_offset {
        let rest = x_url_tail[off..]
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        let bare = rest.strip_prefix('@').unwrap_or(rest);
        if !bare.is_empty()
            && bare.len() <= 15
            && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Ok(format!("@{bare}"));
        }
        return Err(AppError::BadRequest(
            "Enter a valid X handle starting with @ (1–15 letters, numbers, or underscores)."
                .into(),
        ));
    }
    if let Some(bare) = trimmed.strip_prefix('@') {
        if !bare.is_empty()
            && bare.len() <= 15
            && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Ok(trimmed.to_string());
        }
        return Err(AppError::BadRequest(
            "Enter a valid X handle starting with @ (1–15 letters, numbers, or underscores)."
                .into(),
        ));
    }
    Err(AppError::BadRequest(
        "Enter a Nostr npub1… (for White Noise chat) or an X @handle starting with @ (for example, @satoshi)."
            .into(),
    ))
}

/// Validate buyer contact inputs for a Pay Page submission.
///
/// When `required` is `false`, returns `Ok(None)` and discards any submitted
/// values so contact-off Pay Pages never store buyer data.
/// When `required` is `true`, requires at least one of `email` or `handle`
/// (both allowed) and validates whichever field(s) are filled.
pub fn validate_buyer_contact(
    required: bool,
    raw_email: Option<&str>,
    raw_handle: Option<&str>,
) -> Result<Option<BuyerContact>, AppError> {
    if !required {
        return Ok(None);
    }
    let email_in = raw_email.filter(|s| !s.trim().is_empty());
    let handle_in = raw_handle.filter(|s| !s.trim().is_empty());
    if email_in.is_none() && handle_in.is_none() {
        return Err(AppError::BadRequest(
            "Enter an email address, a Nostr npub1… (White Noise chat), or an X @handle so the seller can reach you.".into(),
        ));
    }
    let email = match email_in {
        Some(v) => Some(validate_contact_email(v)?),
        None => None,
    };
    let handle = match handle_in {
        Some(v) => Some(validate_contact_handle(v)?),
        None => None,
    };
    Ok(Some(BuyerContact { email, handle }))
}

/// Normalize and validate an optional owner-configured return page URL.
///
/// Blank / whitespace-only values mean "no custom return page" (paid checkouts
/// automatically return to this link's own `/pay/{slug}` page).
///
/// Beginner-friendly: if the owner omits `https://` (e.g. `yoursite.com/thanks`
/// or `easybitcoinpayments.xyz`), `https://` is added automatically as long as
/// no other scheme (`javascript:`, `data:`, `ftp://`, etc.) is present and the
/// host is a dot-separated domain. Explicit `http://` and `https://` prefixes
/// are also accepted (case-insensitively normalized to lowercase).
///
/// Final URLs must pass [`crate::routes::invoices::valid_return_url`] and be
/// at most 512 bytes, with no whitespace, control characters, backslashes, or
/// embedded `@` userinfo in the authority.
pub fn validate_return_url(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    if raw_str.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Return page must not contain control characters or line breaks.".into(),
        ));
    }
    let s = raw_str.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let err = || {
        AppError::BadRequest(
            "Return page must be a valid web address (for example, yoursite.com/thanks).".into(),
        )
    };
    if s.starts_with('/') || s.chars().any(|c| c.is_whitespace() || c == '\\') {
        return Err(err());
    }

    let lower = s.to_ascii_lowercase();
    let candidate = if lower.starts_with("https://") {
        format!("https://{}", &s[8..])
    } else if lower.starts_with("http://") {
        format!("http://{}", &s[7..])
    } else {
        // Reject any other explicit scheme (`ftp://`, `javascript:`, `data:`,
        // `mailto:`, etc.) before ever prepending `https://`.
        let authority = s.split(['/', '?', '#']).next().unwrap_or(s);
        if authority.contains("://") {
            return Err(err());
        }
        // Without a scheme, `:` is only valid before a numeric port
        // (e.g. `example.com:8443`), never as a scheme separator.
        let host = match authority.split_once(':') {
            Some((h, port)) => {
                if port.is_empty()
                    || port.len() > 5
                    || !port.bytes().all(|b| b.is_ascii_digit())
                    || !matches!(port.parse::<u16>(), Ok(1..))
                {
                    return Err(err());
                }
                h
            }
            None => authority,
        };
        if host.is_empty()
            || !host.contains('.')
            || host.starts_with('.')
            || host.ends_with('.')
            || host.contains("..")
        {
            return Err(err());
        }
        format!("https://{s}")
    };

    if candidate.len() > 512 || !crate::routes::invoices::valid_return_url(&candidate) {
        return Err(err());
    }
    Ok(Some(candidate))
}

/// Validated, Rust-computed charge for a single public payment-link submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCharge {
    pub amount_sats: i64,
    pub quantity: u32,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub shipping_amount: Option<String>,
    pub rate: Option<String>,
    pub rate_source: Option<String>,
    pub rate_locked_at: Option<i64>,
}

/// Strip ASCII control characters, UTF-8 BOM, and zero-width/bidi format chars,
/// trim whitespace, and cap length at `max_chars`.
pub fn clean_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{feff}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
            )
        })
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    trimmed.chars().take(max_chars).collect()
}

/// Validate a URL slug: 1..=48 lowercase ASCII `[a-z0-9-]`, no leading/trailing
/// `-`, no `--`, and not a reserved path name.
pub fn validate_slug(raw: &str) -> Result<String, AppError> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > MAX_SLUG_LEN {
        return Err(AppError::BadRequest(format!(
            "Link address must be 1 to {MAX_SLUG_LEN} characters (letters, numbers, and hyphens)."
        )));
    }
    if s.starts_with('-') || s.ends_with('-') || s.contains("--") {
        return Err(AppError::BadRequest(
            "Link address cannot start or end with a hyphen or contain '--'.".into(),
        ));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(AppError::BadRequest(
            "Link address may only use lowercase letters, numbers, and hyphens.".into(),
        ));
    }
    if RESERVED_SLUGS.contains(&s.as_str()) {
        return Err(AppError::BadRequest(
            "That link address is reserved. Please pick another name.".into(),
        ));
    }
    Ok(s)
}

/// Validate currency: `"SATS"` or one of the 7 supported fiat currencies.
pub fn validate_currency(raw: &str) -> Result<String, AppError> {
    let c = raw.trim().to_ascii_uppercase();
    if c == "SATS" || SUPPORTED_FIAT.contains(&c.as_str()) {
        Ok(c)
    } else {
        Err(AppError::BadRequest(format!(
            "Unsupported currency '{c}'. Choose SATS or one of: {}.",
            SUPPORTED_FIAT.join(", ")
        )))
    }
}

/// Strip US/UK thousands commas (`"5,000"` → `"5000"`, `"1,250"` → `"1250"`).
/// Refuses ambiguous European decimal commas like `"10,50"` (every group after
/// the first comma must be exactly 3 digits) so a visitor can never accidentally
/// pay 100x what they meant.
fn strip_thousands_commas(whole: &str) -> Option<String> {
    if whole.is_empty() {
        return None;
    }
    if !whole.contains(',') {
        return whole
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| whole.to_string());
    }
    let mut groups = whole.split(',');
    let first = groups.next()?;
    if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut out = String::with_capacity(whole.len());
    out.push_str(first);
    for g in groups {
        if g.len() != 3 || !g.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push_str(g);
    }
    Some(out)
}

/// Validate a positive decimal (fiat) or integer (sats) amount string.
/// Accepts beginner-friendly formatting (`$5`, `€10.50`, `.50`), leading
/// decimals (`.50`), and thousands commas on sats (`5,000`); fiat commas are
/// refused because `1,500` means 1.50 in many countries and 1,500 in others.
/// Rejects `NaN`, `Inf`, scientific notation (`1e5`), negative, or zero.
pub fn validate_amount_str(raw: &str, is_sats: bool) -> Result<(String, f64), AppError> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 24 {
        return Err(AppError::BadRequest("Enter a valid amount.".into()));
    }
    if is_sats {
        let Some(clean) = strip_thousands_commas(t) else {
            return Err(AppError::BadRequest(
                "Enter a whole number of sats (for example 5000).".into(),
            ));
        };
        let n: i64 = clean
            .parse()
            .map_err(|_| AppError::BadRequest("That amount in sats is too large.".into()))?;
        if n <= 0 {
            return Err(AppError::BadRequest(
                "Enter an amount greater than zero.".into(),
            ));
        }
        return Ok((n.to_string(), n as f64));
    }
    // Fiat: allow a single optional leading currency symbol (`$5`, `€10.50`, `£25`, `¥1000`).
    let t = t
        .strip_prefix(['$', '€', '£', '¥'])
        .map(str::trim_start)
        .unwrap_or(t);
    if t.is_empty() {
        return Err(AppError::BadRequest(
            "Enter the amount as a number, like 10 or 10.50.".into(),
        ));
    }
    // Normalize leading decimal like `.50` -> `0.50`.
    let owned;
    let t = if t.starts_with('.') {
        owned = format!("0{t}");
        owned.as_str()
    } else {
        t
    };
    // Fiat: digits, at most one dot, and 1–2 decimals. Commas are refused for
    // fiat on purpose: `1,500` is read as 1.50 by a European visitor and as
    // 1,500 by a US visitor, so accepting it can charge 1,000x too much.
    if t.contains(',') {
        return Err(AppError::BadRequest(
            "Enter the amount with a dot for cents and no commas, like 10.50.".into(),
        ));
    }
    let mut parts = t.split('.');
    let whole = parts.next().unwrap_or("");
    let frac = parts.next();
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || frac
            .is_some_and(|f| f.is_empty() || f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(AppError::BadRequest(
            "Enter the amount as a number, like 10 or 10.50.".into(),
        ));
    }
    let clean_whole = whole.to_string();
    let normalized = match frac {
        Some(f) => format!("{clean_whole}.{f}"),
        None => clean_whole,
    };
    let parsed: f64 = normalized
        .parse()
        .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
    if !(parsed.is_finite() && parsed > 0.0) {
        return Err(AppError::BadRequest(
            "Enter an amount greater than zero.".into(),
        ));
    }
    Ok((normalized, parsed))
}

/// Does a leading currency symbol belong to `currency`?
fn symbol_matches_currency(symbol: char, currency: &str) -> bool {
    match symbol {
        '$' => matches!(currency, "USD" | "CAD" | "AUD"),
        '€' => currency == "EUR",
        '£' => currency == "GBP",
        '¥' => currency == "JPY",
        _ => false,
    }
}

/// Validate an amount string for a specific currency (enforcing whole numbers
/// on `JPY` and refusing a leading symbol that belongs to a different currency).
pub fn validate_amount_for_currency(raw: &str, currency: &str) -> Result<(String, f64), AppError> {
    let is_sats = currency.eq_ignore_ascii_case("SATS");
    if !is_sats {
        if let Some(symbol) = raw
            .trim()
            .chars()
            .next()
            .filter(|c| matches!(c, '$' | '€' | '£' | '¥'))
        {
            if !symbol_matches_currency(symbol, currency) {
                return Err(AppError::BadRequest(format!(
                    "Enter the amount in {currency} without a different currency symbol (for example 10.50)."
                )));
            }
        }
    }
    let (clean, parsed) = validate_amount_str(raw, is_sats)?;
    if currency.eq_ignore_ascii_case("JPY") && clean.contains('.') {
        return Err(AppError::BadRequest(
            "Enter a whole number for JPY (for example 1000).".into(),
        ));
    }
    Ok((clean, parsed))
}

/// True when `raw` represents an explicit zero amount for `currency` (e.g.
/// `"0"`, `"0.00"`, `"$0.00"`, `"0,000"` for SATS) after refusing mismatched
/// currency symbols and non-whole JPY decimals.
fn is_explicit_zero_for_currency(raw: &str, currency: &str) -> Result<bool, AppError> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 24 {
        return Ok(false);
    }
    let is_sats = currency.eq_ignore_ascii_case("SATS");
    if is_sats {
        let Some(clean) = strip_thousands_commas(t) else {
            return Ok(false);
        };
        return Ok(!clean.is_empty() && clean.bytes().all(|b| b == b'0'));
    }
    if let Some(symbol) = t
        .chars()
        .next()
        .filter(|c| matches!(c, '$' | '€' | '£' | '¥'))
    {
        if !symbol_matches_currency(symbol, currency) {
            return Err(AppError::BadRequest(format!(
                "Enter the flat shipping amount in {currency} without a different currency symbol (for example 5.00)."
            )));
        }
    }
    let t = t
        .strip_prefix(['$', '€', '£', '¥'])
        .map(str::trim_start)
        .unwrap_or(t);
    if t.is_empty() || t.contains(',') {
        return Ok(false);
    }
    let owned;
    let t = if t.starts_with('.') {
        owned = format!("0{t}");
        owned.as_str()
    } else {
        t
    };
    if currency.eq_ignore_ascii_case("JPY") {
        if t.contains('.') {
            return Ok(false);
        }
        return Ok(!t.is_empty() && t.bytes().all(|b| b == b'0'));
    }
    let mut parts = t.split('.');
    let whole = parts.next().unwrap_or("");
    let frac = parts.next();
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || frac
            .is_some_and(|f| f.is_empty() || f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return Ok(false);
    }
    let whole_zero = whole.bytes().all(|b| b == b'0');
    let frac_zero = frac.is_none_or(|f| f.bytes().all(|b| b == b'0'));
    Ok(whole_zero && frac_zero)
}

/// Validate and canonicalize an optional flat-rate shipping amount in `currency`.
///
/// Blank or explicit zero (`"0"`, `"0.00"`, `"$0"`) normalizes to `Ok(None)`
/// (no flat shipping). Positive values are canonicalized (`"5"` → `"5.00"` for
/// 2-decimal fiat, whole integers for `JPY` and `SATS`) and bounded by
/// `ceiling_sats` (for `SATS`) or [`MAX_SCALED_FIAT_MINOR`] (for fiat).
pub fn validate_shipping_amount(
    raw: Option<&str>,
    currency: &str,
    ceiling_sats: i64,
) -> Result<Option<String>, AppError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if is_explicit_zero_for_currency(trimmed, currency)? {
        return Ok(None);
    }
    let (clean, _) = validate_amount_for_currency(trimmed, currency)?;
    let minor = amount_to_minor_units(currency, &clean)?;
    if currency.eq_ignore_ascii_case("SATS") {
        let cap = ceiling_sats.min(crate::invoice::MAX_INVOICE_SATS);
        if minor > i128::from(cap) {
            return Err(AppError::BadRequest(format!(
                "Flat shipping cannot exceed {} sats.",
                format_sats(cap)
            )));
        }
    }
    Ok(Some(format_minor_plain(currency, minor)))
}

/// Clean an optional buyer-facing shipping requirements note (replaces control
/// characters with spaces, trims ends, caps at [`MAX_SHIPPING_NOTE_LEN`]).
/// Blank or whitespace-only inputs normalize to `None`.
pub fn validate_shipping_note(raw: Option<&str>) -> Option<String> {
    let clean = clean_text(raw?, MAX_SHIPPING_NOTE_LEN);
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Maximum scaled minor-unit total accepted for quantity multiplication
/// (9 trillion major units in 2-decimal fiat or 900 trillion JPY; fits
/// exactly inside IEEE-754 `f64` integer mantissa without rounding drift).
const MAX_SCALED_FIAT_MINOR: i128 = 900_000_000_000_000;

/// Validate optional per-order quantity cap (`1..=MAX_QUANTITY_HARD_CAP`).
pub fn validate_max_quantity(raw: Option<u32>) -> Result<u32, AppError> {
    let n = raw.unwrap_or(DEFAULT_MAX_QUANTITY);
    if !(1..=MAX_QUANTITY_HARD_CAP).contains(&n) {
        return Err(AppError::BadRequest(format!(
            "Max quantity per order must be between 1 and {MAX_QUANTITY_HARD_CAP}."
        )));
    }
    Ok(n)
}

/// Validate optional total stock cap (`1..=MAX_STOCK_LIMIT`).
pub fn validate_stock_limit(raw: Option<i64>) -> Result<Option<i64>, AppError> {
    match raw {
        None => Ok(None),
        Some(n) if (1..=MAX_STOCK_LIMIT).contains(&n) => Ok(Some(n)),
        Some(_) => Err(AppError::BadRequest(format!(
            "Stock limit must be between 1 and {}.",
            format_sats(MAX_STOCK_LIMIT)
        ))),
    }
}

/// Validate optional close date Unix timestamp (`1..=MAX_CLOSES_AT`).
pub fn validate_closes_at(raw: Option<i64>) -> Result<Option<i64>, AppError> {
    match raw {
        None => Ok(None),
        Some(ts) if (1..=MAX_CLOSES_AT).contains(&ts) => Ok(Some(ts)),
        Some(_) => Err(AppError::BadRequest(
            "Close date must be a valid timestamp before year 2100.".into(),
        )),
    }
}

/// Validate optional scheduled drop open timestamp (`1..=MAX_CLOSES_AT`),
/// ensuring `opens_at < closes_at` when both are configured.
pub fn validate_opens_at(
    raw: Option<i64>,
    closes_at: Option<i64>,
) -> Result<Option<i64>, AppError> {
    let opens = match raw {
        None => None,
        Some(ts) if (1..=MAX_CLOSES_AT).contains(&ts) => Some(ts),
        Some(_) => {
            return Err(AppError::BadRequest(
                "Drop open date must be a valid timestamp before year 2100.".into(),
            ));
        }
    };
    if let (Some(o), Some(c)) = (opens, closes_at) {
        if o >= c {
            return Err(AppError::BadRequest(
                "Drop open date must be earlier than the close date.".into(),
            ));
        }
    }
    Ok(opens)
}

fn is_valid_question_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 16
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && id.as_bytes()[0].is_ascii_lowercase()
}

/// Validate and normalize up to [`MAX_CUSTOM_QUESTIONS`] custom checkout form questions.
/// Assigns stable short random IDs (`q_<6hex>`) when omitted and enforces safe text & option limits.
pub fn validate_custom_questions(raw: &[CustomQuestion]) -> Result<Vec<CustomQuestion>, AppError> {
    if raw.len() > MAX_CUSTOM_QUESTIONS {
        return Err(AppError::BadRequest(format!(
            "You can add up to {MAX_CUSTOM_QUESTIONS} custom questions per pay page."
        )));
    }
    let mut used_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for q in raw {
        let label = clean_text(&q.label, MAX_QUESTION_LABEL_LEN);
        if label.is_empty() {
            return Err(AppError::BadRequest(
                "Enter a label for each custom question (or remove blank rows).".into(),
            ));
        }
        let kind = match q.kind.trim().to_ascii_lowercase().as_str() {
            "" | "text" => "text".to_string(),
            "select" => "select".to_string(),
            _ => {
                return Err(AppError::BadRequest(
                    "Question type must be 'text' or 'select'.".into(),
                ));
            }
        };
        let options = if kind == "select" {
            let mut opts: Vec<String> = Vec::new();
            let mut seen_lower: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for opt in &q.options {
                let clean = clean_text(opt, MAX_QUESTION_OPTION_LEN);
                if clean.is_empty() {
                    continue;
                }
                let lower = clean.to_ascii_lowercase();
                if seen_lower.insert(lower) {
                    opts.push(clean);
                }
            }
            if opts.len() < 2 || opts.len() > MAX_QUESTION_OPTIONS {
                return Err(AppError::BadRequest(format!(
                    "Dropdown question \"{label}\" needs between 2 and {MAX_QUESTION_OPTIONS} unique choices."
                )));
            }
            opts
        } else {
            Vec::new()
        };
        let candidate_id = q.id.trim().to_ascii_lowercase();
        let id = if is_valid_question_id(&candidate_id) && !used_ids.contains(&candidate_id) {
            candidate_id
        } else {
            loop {
                let next = format!("q_{}", crate::util::random_hex(3));
                if !used_ids.contains(&next) {
                    break next;
                }
            }
        };
        used_ids.insert(id.clone());
        out.push(CustomQuestion {
            id,
            label,
            kind,
            options,
            required: q.required,
        });
    }
    Ok(out)
}

/// Short deterministic SHA-256 fingerprint of a Pay Page's custom questions
/// (`id`, `label`, `kind`, `options`, `required`) used as a hidden `q_ver`
/// snapshot field so mid-checkout question edits fail cleanly with `409 Conflict`
/// instead of silently attaching a buyer's answer to a changed question label.
pub fn questions_fingerprint(questions: &[CustomQuestion]) -> String {
    if questions.is_empty() {
        return String::new();
    }
    let json = serde_json::to_string(questions).unwrap_or_default();
    let hash = Sha256::digest(json.as_bytes());
    hex::encode(&hash[..8])
}

/// Validate buyer-submitted answers for one Pay Page's custom questions.
///
/// Field keys are `q_{id}` on single-item `/pay/{slug}` forms (`include_item_prefix = false`)
/// and `q_{slug}__{id}` on multi-item `/pay/cart` forms (`include_item_prefix = true`).
pub fn validate_question_answers(
    link: &PayLink,
    raw_fields: &HashMap<String, String>,
    include_item_prefix: bool,
) -> Result<Vec<QuestionAnswer>, AppError> {
    let mut answers = Vec::new();
    for q in &link.custom_questions {
        let key = if include_item_prefix {
            format!("q_{}__{}", link.slug, q.id)
        } else {
            format!("q_{}", q.id)
        };
        let raw_val = raw_fields.get(&key).map(String::as_str).unwrap_or("");
        let cleaned = clean_text(raw_val, MAX_QUESTION_ANSWER_LEN);
        if cleaned.is_empty() {
            if q.required {
                let suffix = if include_item_prefix {
                    format!(" for {}", link.title)
                } else {
                    String::new()
                };
                return Err(AppError::BadRequest(format!(
                    "Please answer \"{}\"{suffix}.",
                    q.label
                )));
            }
            continue;
        }
        if q.kind == "select" && !q.options.iter().any(|opt| opt == &cleaned) {
            let suffix = if include_item_prefix {
                format!(" for {}", link.title)
            } else {
                String::new()
            };
            return Err(AppError::BadRequest(format!(
                "Choose one of the listed options for \"{}\"{suffix}.",
                q.label
            )));
        }
        answers.push(QuestionAnswer {
            item_slug: include_item_prefix.then(|| link.slug.clone()),
            item_title: include_item_prefix.then(|| link.title.clone()),
            label: q.label.clone(),
            value: cleaned,
        });
    }
    Ok(answers)
}

/// Parse validated `pay_link_answers` stored inside an invoice's `metadata_json`.
pub fn parse_metadata_answers(meta: &serde_json::Value) -> Vec<QuestionAnswer> {
    let Some(arr) = meta.get("pay_link_answers").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_CART_ITEMS * MAX_CUSTOM_QUESTIONS) {
        let Ok(mut parsed) = serde_json::from_value::<QuestionAnswer>(item.clone()) else {
            continue;
        };
        parsed.label = clean_text(&parsed.label, MAX_QUESTION_LABEL_LEN);
        parsed.value = clean_text(&parsed.value, MAX_QUESTION_ANSWER_LEN);
        if parsed.label.is_empty() || parsed.value.is_empty() {
            continue;
        }
        parsed.item_title = parsed
            .item_title
            .map(|t| clean_text(&t, MAX_TITLE_LEN))
            .filter(|t| !t.is_empty());
        parsed.item_slug = parsed.item_slug.and_then(|s| validate_slug(&s).ok());
        out.push(parsed);
    }
    out
}

/// Format custom checkout question answers as one compact string for CSV exports.
pub fn format_answers_for_csv(answers: &[QuestionAnswer]) -> String {
    answers
        .iter()
        .map(|a| match a.item_title.as_deref() {
            Some(title) if !title.is_empty() => format!("{title} — {}: {}", a.label, a.value),
            _ => format!("{}: {}", a.label, a.value),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Validate storefront sort order (`MIN_SORT_ORDER..=MAX_SORT_ORDER`).
pub fn validate_sort_order(raw: i64) -> Result<i64, AppError> {
    if !(MIN_SORT_ORDER..=MAX_SORT_ORDER).contains(&raw) {
        return Err(AppError::BadRequest(format!(
            "Sort order must be between {MIN_SORT_ORDER} and {MAX_SORT_ORDER}."
        )));
    }
    Ok(raw)
}

/// Parse and bound a visitor-submitted quantity for `link`.
///
/// Security invariants:
/// - Variable-price links or links with `allow_quantity == false` **always**
///   resolve to `1` (ignoring tampered form fields).
/// - Fixed-price links with `allow_quantity == true` default omitted/blank
///   quantity to `1` and strictly require ASCII digits in `1..=cap`.
pub fn parse_quantity(link: &PayLink, raw: Option<&str>) -> Result<u32, AppError> {
    if link.fixed_amount.is_none() || !link.allow_quantity {
        return Ok(1);
    }
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(1);
    };
    let cap = link.max_quantity.clamp(1, MAX_QUANTITY_HARD_CAP);
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::BadRequest(format!(
            "Choose a quantity between 1 and {cap}."
        )));
    }
    let qty = s
        .parse::<u32>()
        .ok()
        .filter(|q| (1..=cap).contains(q))
        .ok_or_else(|| AppError::BadRequest(format!("Choose a quantity between 1 and {cap}.")))?;
    Ok(qty)
}

fn parse_quantity_from_meta(meta: &serde_json::Value) -> u32 {
    meta.get("pay_link_qty")
        .and_then(|q| q.as_u64())
        .filter(|&n| (1..=u64::from(MAX_QUANTITY_HARD_CAP)).contains(&n))
        .map(|n| n as u32)
        .unwrap_or(1)
}

/// Read the validated `pay_link_qty` stored inside an invoice's `metadata_json`,
/// defaulting safely to `1` for legacy invoices or missing/invalid values.
pub fn parse_metadata_quantity(metadata_json: &str) -> u32 {
    serde_json::from_str::<serde_json::Value>(metadata_json)
        .ok()
        .map(|v| parse_quantity_from_meta(&v))
        .unwrap_or(1)
}

/// Parse validated `(canonical_amount, currency)` flat shipping details from a
/// parsed invoice `metadata_json` object, returning `None` if absent or invalid.
pub fn parse_metadata_shipping_parts(meta: &serde_json::Value) -> Option<(String, String)> {
    let raw_amt = meta.get("pay_link_shipping_amount")?.as_str()?.trim();
    let raw_cur = meta.get("pay_link_shipping_currency")?.as_str()?.trim();
    if raw_amt.is_empty() || raw_cur.is_empty() {
        return None;
    }
    let cur = validate_currency(raw_cur).ok()?;
    let (clean, _) = validate_amount_for_currency(raw_amt, &cur).ok()?;
    let minor = amount_to_minor_units(&cur, &clean).ok()?;
    Some((format_minor_plain(&cur, minor), cur))
}

/// Format flat shipping from a parsed invoice `metadata_json` object for display
/// (e.g. `"USD 5.00"`, `"JPY 500"`, or `"2,000 sats"`), or `None` when absent.
pub fn format_metadata_shipping(meta: &serde_json::Value) -> Option<String> {
    let (amt, cur) = parse_metadata_shipping_parts(meta)?;
    Some(format_display_amount(&cur, &amt))
}

/// Parse a Pay Page's optional flat shipping into exact `i128` minor units
/// (`0` for non-fixed pages or pages without flat shipping).
pub fn shipping_minor_for_link(link: &PayLink) -> Result<i128, AppError> {
    if link.fixed_amount.is_none() {
        return Ok(0);
    }
    let Some(ref raw) = link.shipping_amount else {
        return Ok(0);
    };
    let (clean, _) = validate_amount_for_currency(raw, &link.currency)?;
    amount_to_minor_units(&link.currency, &clean)
}

/// Compute live availability of an active Pay Page at Unix timestamp `now`.
pub fn availability(link: &PayLink, now: i64) -> LinkAvailability {
    if link.closes_at.is_some_and(|t| now >= t) {
        return LinkAvailability::Closed;
    }
    if let Some(limit) = link.stock_limit {
        let rem = limit.saturating_sub(link.sold_count);
        if rem <= 0 {
            return LinkAvailability::SoldOut;
        }
        if let Some(opens_at) = link.opens_at {
            if now > 0 && now < opens_at {
                return LinkAvailability::Scheduled { opens_at };
            }
        }
        return LinkAvailability::Available {
            remaining: Some(rem),
        };
    }
    if let Some(opens_at) = link.opens_at {
        if now > 0 && now < opens_at {
            return LinkAvailability::Scheduled { opens_at };
        }
    }
    LinkAvailability::Available { remaining: None }
}

/// Verify that `link` can accept an order of `qty` units at Unix timestamp `now`.
pub fn check_availability(link: &PayLink, qty: u32, now: i64) -> Result<(), AvailabilityError> {
    match availability(link, now) {
        LinkAvailability::Closed => Err(AvailabilityError::Closed),
        LinkAvailability::Scheduled { opens_at } => Err(AvailabilityError::NotOpenYet { opens_at }),
        LinkAvailability::SoldOut => Err(AvailabilityError::SoldOut),
        LinkAvailability::Available {
            remaining: Some(rem),
        } if i64::from(qty) > rem => Err(AvailabilityError::InsufficientStock { remaining: rem }),
        LinkAvailability::Available { .. } => Ok(()),
    }
}

/// Effective maximum selectable quantity in the public `<select>`, capped by
/// `link.max_quantity` (within [`MAX_QUANTITY_HARD_CAP`]), remaining stock, and
/// (for fixed SATS links) `min(link.max_sats, server_max_sats) / unit_sats`.
pub fn effective_max_quantity(link: &PayLink, remaining: Option<i64>) -> u32 {
    effective_max_quantity_with_cap(link, remaining, None)
}

/// Same as [`effective_max_quantity`], also honoring the server's configured
/// `max_invoice_sats` (`EBP_MAX_INVOICE_SATS`) and any flat shipping in sats so
/// fixed-SATS `<select>` options never offer quantities that `POST /pay/{slug}` will reject.
pub fn effective_max_quantity_with_cap(
    link: &PayLink,
    remaining: Option<i64>,
    server_max_sats: Option<i64>,
) -> u32 {
    let mut cap = link.max_quantity.clamp(1, MAX_QUANTITY_HARD_CAP);
    if link.currency.eq_ignore_ascii_case("SATS") {
        let effective_sats_cap = match (link.max_sats, server_max_sats) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let (Some(max_sats), Some(fixed)) = (effective_sats_cap, link.fixed_amount.as_deref()) {
            if let Ok(unit) = fixed.trim().parse::<i64>() {
                let ship_sats = link
                    .shipping_amount
                    .as_deref()
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(0);
                if unit > 0 && max_sats > 0 {
                    let units_budget = max_sats.saturating_sub(ship_sats).max(0);
                    let by_sats = u32::try_from(units_budget / unit)
                        .unwrap_or(u32::MAX)
                        .max(1);
                    cap = cap.min(by_sats);
                }
            }
        }
    }
    match remaining {
        Some(rem) if rem <= 0 => 0,
        Some(rem) => cap.min(u32::try_from(rem).unwrap_or(u32::MAX)),
        None => cap,
    }
}

/// Multiply a validated fiat unit amount by `qty` using exact `i128` minor units
/// (cents for 2-decimal fiat, whole yen for `JPY`), eliminating IEEE-754 float
/// accumulation drift like `19.99 * 3 = 59.970000000000006`.
pub fn multiply_fiat_amount(
    currency: &str,
    unit_clean: &str,
    qty: u32,
) -> Result<(String, f64), AppError> {
    if !(1..=MAX_QUANTITY_HARD_CAP).contains(&qty) {
        return Err(AppError::BadRequest(format!(
            "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
        )));
    }
    let q = i128::from(qty);
    let trimmed = unit_clean.trim();
    if currency.eq_ignore_ascii_case("JPY") {
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest("Enter a valid amount.".into()));
        }
        let whole: i128 = trimmed
            .parse()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
        let total = whole
            .checked_mul(q)
            .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        return Ok((total.to_string(), total as f64));
    }
    let mut parts = trimmed.split('.');
    let whole_str = parts.next().unwrap_or("");
    let frac_opt = parts.next();
    if parts.next().is_some()
        || whole_str.is_empty()
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(AppError::BadRequest("Enter a valid amount.".into()));
    }
    let whole: i128 = whole_str
        .parse()
        .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
    let frac: i128 = match frac_opt {
        None => 0,
        Some(f) if f.len() == 1 && f.bytes().all(|b| b.is_ascii_digit()) => {
            f.parse::<i128>()
                .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?
                * 10
        }
        Some(f) if f.len() == 2 && f.bytes().all(|b| b.is_ascii_digit()) => f
            .parse::<i128>()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?,
        Some(_) => return Err(AppError::BadRequest("Enter a valid amount.".into())),
    };
    let unit_minor = whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .filter(|&v| v > 0)
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
    let total_minor = unit_minor
        .checked_mul(q)
        .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
    let formatted = format!("{}.{:02}", total_minor / 100, total_minor % 100);
    Ok((formatted, (total_minor as f64) / 100.0))
}

/// Resolve the exact charge in sats for a public submission (default quantity 1).
///
/// Security invariants:
/// - Fixed-amount links **always** ignore client-submitted amounts (prevents tampering).
/// - Non-custom links only accept one of the link's own configured presets.
/// - All fiat-to-sats arithmetic happens in Rust via [`fiat_to_sats`].
/// - Enforces both the link's `min_sats`/`max_sats` and the server's `server_max_sats`.
pub fn resolve_charge(
    link: &PayLink,
    submitted_preset: Option<&str>,
    submitted_custom: Option<&str>,
    quote: Option<&RateQuote>,
    server_max_sats: i64,
) -> Result<ResolvedCharge, AppError> {
    resolve_charge_with_qty(
        link,
        submitted_preset,
        submitted_custom,
        None,
        quote,
        server_max_sats,
    )
}

/// Resolve the exact charge in sats for a public submission, including optional
/// server-validated quantity multiplication and flat shipping (charged once per
/// order) for fixed-price Pay Pages.
pub fn resolve_charge_with_qty(
    link: &PayLink,
    submitted_preset: Option<&str>,
    submitted_custom: Option<&str>,
    submitted_quantity: Option<&str>,
    quote: Option<&RateQuote>,
    server_max_sats: i64,
) -> Result<ResolvedCharge, AppError> {
    let quantity = parse_quantity(link, submitted_quantity)?;
    let is_sats = link.currency == "SATS";
    let chosen_raw: String = if let Some(fixed) = &link.fixed_amount {
        fixed.clone()
    } else if let Some(p) = submitted_preset.map(str::trim).filter(|s| !s.is_empty()) {
        if !link.presets.iter().any(|x| x == p) {
            return Err(AppError::BadRequest(
                "Please choose one of the listed amounts.".into(),
            ));
        }
        p.to_string()
    } else if link.allow_custom {
        let c = submitted_custom
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("Please enter or pick an amount.".into()))?;
        c.to_string()
    } else {
        return Err(AppError::BadRequest(
            "Please pick one of the listed amounts.".into(),
        ));
    };

    let (clean_str, _parsed) = validate_amount_for_currency(&chosen_raw, &link.currency)?;
    let shipping_minor = shipping_minor_for_link(link)?;
    let shipping_amount =
        (shipping_minor > 0).then(|| format_minor_plain(&link.currency, shipping_minor));

    let (amount_sats, fiat_currency, fiat_amount, rate, rate_source, rate_locked_at) = if is_sats {
        let unit_sats: i64 = clean_str
            .parse()
            .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
        let ship_sats: i64 = i64::try_from(shipping_minor)
            .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?;
        let total_sats = unit_sats
            .checked_mul(i64::from(quantity))
            .and_then(|sub| sub.checked_add(ship_sats))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        (total_sats, None, None, None, None, None)
    } else {
        let q = quote.ok_or_else(|| {
            AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            )
        })?;
        if !q.currency.eq_ignore_ascii_case(&link.currency) {
            return Err(AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            ));
        }
        let unit_minor = amount_to_minor_units(&link.currency, &clean_str)?;
        let total_minor = unit_minor
            .checked_mul(i128::from(quantity))
            .and_then(|sub| sub.checked_add(shipping_minor))
            .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        let total_fiat_str = format_minor_plain(&link.currency, total_minor);
        let total_fiat_val = if link.currency.eq_ignore_ascii_case("JPY") {
            total_minor as f64
        } else {
            (total_minor as f64) / 100.0
        };
        let sats = fiat_to_sats(total_fiat_val, q.fiat_per_btc)?;
        (
            sats,
            Some(q.currency.clone()),
            Some(total_fiat_str),
            Some(format!("{:.2}", q.fiat_per_btc)),
            Some(q.source.clone()),
            Some(q.quoted_at),
        )
    };

    let floor = link.min_sats.max(MIN_AMOUNT_SATS);
    if amount_sats < floor {
        return Err(AppError::BadRequest(format!(
            "Minimum payment for this link is {} sats.",
            format_sats(floor)
        )));
    }
    let ceiling = link
        .max_sats
        .map(|m| m.min(server_max_sats))
        .unwrap_or(server_max_sats)
        .min(crate::invoice::MAX_INVOICE_SATS);
    if amount_sats > ceiling {
        return Err(AppError::BadRequest(format!(
            "Maximum payment for this link is {} sats.",
            format_sats(ceiling)
        )));
    }

    Ok(ResolvedCharge {
        amount_sats,
        quantity,
        fiat_currency,
        fiat_amount,
        shipping_amount,
        rate,
        rate_source,
        rate_locked_at,
    })
}

/// Sanitize an optional customer note for a payment link.
pub fn clean_note(link: &PayLink, raw: Option<&str>) -> Option<String> {
    if !link.allow_note {
        return None;
    }
    let s = clean_text(raw.unwrap_or(""), MAX_NOTE_LEN);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Sanitize an optional customer note for a multi-item cart (when any item allows notes).
pub fn clean_cart_note(allow_note: bool, raw: Option<&str>) -> Option<String> {
    if !allow_note {
        return None;
    }
    let s = clean_text(raw.unwrap_or(""), MAX_NOTE_LEN);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// True when a Pay Page can be added to a storefront cart right now: active,
/// fixed-price, and currently available (not closed or sold out).
pub fn is_cart_eligible(link: &PayLink, now: i64) -> bool {
    link.active
        && link.fixed_amount.is_some()
        && matches!(availability(link, now), LinkAvailability::Available { .. })
}

/// Maximum quantity a buyer may place in a cart for `link` right now, honoring
/// `allow_quantity`, `max_quantity`, remaining `stock_limit`, and for fixed-SATS
/// items the server's `server_max_sats` cap (including any flat shipping).
pub fn effective_cart_max_quantity(link: &PayLink, now: i64, server_max_sats: Option<i64>) -> u32 {
    let remaining = match availability(link, now) {
        LinkAvailability::Available { remaining } => remaining,
        _ => return 0,
    };
    if link.currency.eq_ignore_ascii_case("SATS") {
        let effective_sats_cap = match (link.max_sats, server_max_sats) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let (Some(max_sats), Some(fixed)) = (effective_sats_cap, link.fixed_amount.as_deref()) {
            if let Ok(unit) = fixed.trim().parse::<i64>() {
                let ship_sats = link
                    .shipping_amount
                    .as_deref()
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(0);
                let min_total = unit.checked_add(ship_sats);
                if unit <= 0 || max_sats <= 0 || min_total.is_none_or(|t| t > max_sats) {
                    return 0;
                }
            }
        }
    }
    if !link.allow_quantity {
        return if remaining == Some(0) { 0 } else { 1 };
    }
    effective_max_quantity_with_cap(link, remaining, server_max_sats).min(MAX_CART_TOTAL_UNITS)
}

/// Parse a validated amount string for `currency` into exact `i128` minor units
/// (sats for `SATS`, whole yen for `JPY`, cents for 2-decimal fiat).
pub fn amount_to_minor_units(currency: &str, clean_str: &str) -> Result<i128, AppError> {
    let trimmed = clean_str.trim();
    if currency.eq_ignore_ascii_case("SATS") {
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest("Invalid sats amount.".into()));
        }
        let sats: i128 = trimmed
            .parse()
            .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
        if sats <= 0 || sats > i128::from(crate::invoice::MAX_INVOICE_SATS) {
            return Err(AppError::BadRequest("Total amount is too large.".into()));
        }
        return Ok(sats);
    }
    if currency.eq_ignore_ascii_case("JPY") {
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest("Enter a valid amount.".into()));
        }
        let yen: i128 = trimmed
            .parse()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
        if !(1..=MAX_SCALED_FIAT_MINOR).contains(&yen) {
            return Err(AppError::BadRequest("Total amount is too large.".into()));
        }
        return Ok(yen);
    }
    let mut parts = trimmed.split('.');
    let whole_str = parts.next().unwrap_or("");
    let frac_opt = parts.next();
    if parts.next().is_some()
        || whole_str.is_empty()
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(AppError::BadRequest("Enter a valid amount.".into()));
    }
    let whole: i128 = whole_str
        .parse()
        .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?;
    let frac: i128 = match frac_opt {
        None => 0,
        Some(f) if f.len() == 1 && f.bytes().all(|b| b.is_ascii_digit()) => {
            f.parse::<i128>()
                .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?
                * 10
        }
        Some(f) if f.len() == 2 && f.bytes().all(|b| b.is_ascii_digit()) => f
            .parse::<i128>()
            .map_err(|_| AppError::BadRequest("Enter a valid amount.".into()))?,
        Some(_) => return Err(AppError::BadRequest("Enter a valid amount.".into())),
    };
    whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .filter(|v| (1..=MAX_SCALED_FIAT_MINOR).contains(v))
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))
}

/// Format an exact `i128` minor-unit total as a display string (e.g. `"USD 55.00"`,
/// `"JPY 1500"`, or `"15,000 sats"`).
pub fn format_minor_display(currency: &str, minor: i128) -> String {
    if currency.eq_ignore_ascii_case("SATS") {
        format!("{} sats", format_sats(minor as i64))
    } else if currency.eq_ignore_ascii_case("JPY") {
        format!("JPY {minor}")
    } else {
        format!("{currency} {}.{:02}", minor / 100, (minor % 100).abs())
    }
}

/// Format an exact `i128` minor-unit fiat total as a plain amount string (`"55.00"` or `"1500"`).
pub fn format_minor_plain(currency: &str, minor: i128) -> String {
    if currency.eq_ignore_ascii_case("SATS") || currency.eq_ignore_ascii_case("JPY") {
        minor.to_string()
    } else {
        format!("{}.{:02}", minor / 100, (minor % 100).abs())
    }
}

/// Parse a compact cart spec string (`"slug1:2,slug2:1"`) into deduplicated
/// `(slug, quantity)` entries in first-seen order.
///
/// Enforces slug syntax, per-item hard cap (`MAX_QUANTITY_HARD_CAP`), distinct
/// item cap (`MAX_CART_ITEMS`), and total unit cap (`MAX_CART_TOTAL_UNITS`).
pub fn parse_cart_spec(raw: &str) -> Result<Vec<CartItemInput>, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.len() > 2048 {
        return Err(AppError::BadRequest(
            "Too many items in cart. Please remove a few items and try again.".into(),
        ));
    }
    let mut out: Vec<CartItemInput> = Vec::new();
    let mut idx_by_slug: HashMap<String, usize> = HashMap::new();
    let mut total_units: u32 = 0;

    for part in trimmed.split(',') {
        let seg = part.trim();
        if seg.is_empty() {
            continue;
        }
        let (raw_slug, raw_qty) = match seg.split_once(':') {
            Some((s, q)) => (s.trim(), q.trim()),
            None => (seg, "1"),
        };
        let slug = validate_slug(raw_slug)?;
        if raw_qty.is_empty() || !raw_qty.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::BadRequest(format!(
                "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
            )));
        }
        let qty: u32 = raw_qty
            .parse()
            .ok()
            .filter(|q| (1..=MAX_QUANTITY_HARD_CAP).contains(q))
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
                ))
            })?;
        total_units = total_units
            .checked_add(qty)
            .filter(|&u| u <= MAX_CART_TOTAL_UNITS)
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Cart is limited to {MAX_CART_TOTAL_UNITS} total units per checkout."
                ))
            })?;

        if let Some(&pos) = idx_by_slug.get(&slug) {
            let merged = out[pos]
                .quantity
                .checked_add(qty)
                .filter(|&q| q <= MAX_QUANTITY_HARD_CAP)
                .ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Choose a quantity between 1 and {MAX_QUANTITY_HARD_CAP}."
                    ))
                })?;
            out[pos].quantity = merged;
        } else {
            if out.len() >= MAX_CART_ITEMS {
                return Err(AppError::BadRequest(format!(
                    "Cart is limited to {MAX_CART_ITEMS} different items per checkout."
                )));
            }
            idx_by_slug.insert(slug.clone(), out.len());
            out.push(CartItemInput {
                slug,
                quantity: qty,
            });
        }
    }
    Ok(out)
}

/// Encode `(slug, quantity)` entries back into a canonical cart query/form value.
pub fn encode_cart_spec(items: &[(String, u32)]) -> String {
    items
        .iter()
        .filter(|(_, q)| *q > 0)
        .map(|(slug, qty)| format!("{slug}:{qty}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Short human-readable summary label for a cart's line items (e.g.
/// `"Coffee Beans × 2, Bitcoin Mug"` or `"Item A × 2, Item B, Item C, +2 more"`).
pub fn format_cart_summary(items: &[StoredLineItem]) -> String {
    let fmt_one = |it: &StoredLineItem| {
        if it.quantity > 1 {
            format!("{} × {}", it.title, it.quantity)
        } else {
            it.title.clone()
        }
    };
    if items.is_empty() {
        return "Store order".to_string();
    }
    if items.len() <= 4 {
        items.iter().map(fmt_one).collect::<Vec<_>>().join(", ")
    } else {
        let head = items
            .iter()
            .take(3)
            .map(fmt_one)
            .collect::<Vec<_>>()
            .join(", ");
        format!("{head}, +{} more", items.len() - 3)
    }
}

/// Maximum UTF-8 byte length sent as a Lightning BOLT11 description (`d` tag).
/// BOLT11 caps descriptions at 639 bytes; staying at <= 160 bytes ensures
/// Lightning invoice creation never fails on multi-byte Unicode / emoji cart
/// titles and keeps Lightning QR codes easy to scan.
pub const MAX_BOLT11_DESC_BYTES: usize = 160;

/// Cap a Pay Page or cart label to a valid UTF-8 BOLT11 description within
/// [`MAX_BOLT11_DESC_BYTES`] bytes (truncating cleanly on a character boundary
/// with an ellipsis when longer).
pub fn bolt11_description_for_label(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.len() <= MAX_BOLT11_DESC_BYTES {
        return trimmed.to_string();
    }
    let ellipsis = "…";
    let budget = MAX_BOLT11_DESC_BYTES.saturating_sub(ellipsis.len());
    let mut end = 0;
    for (idx, ch) in trimmed.char_indices() {
        let next = idx + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let mut out = trimmed[..end].trim_end().to_string();
    out.push_str(ellipsis);
    out
}

/// Resolve the exact charge in sats for a multi-item cart checkout in Rust.
///
/// Security invariants:
/// - Every item must be fixed-price (`fixed_amount.is_some()`); client prices are never trusted.
/// - All items must share one currency (no ambiguous cross-currency mixing).
/// - Exact `i128` minor-unit multiplication, summation, and once-per-order max flat
///   shipping before a single `fiat_to_sats` conversion (zero float rounding drift).
/// - Enforces per-item quantity rules (`allow_quantity` / `max_quantity`), per-link
///   `max_sats` caps, cart caps, `MIN_AMOUNT_SATS`, and `server_max_sats`.
pub fn resolve_cart_charge(
    items: &[(&PayLink, u32)],
    quote: Option<&RateQuote>,
    server_max_sats: i64,
) -> Result<ResolvedCartCharge, AppError> {
    if items.is_empty() {
        return Err(AppError::BadRequest("Your cart is empty.".into()));
    }
    if items.len() > MAX_CART_ITEMS {
        return Err(AppError::BadRequest(format!(
            "Cart is limited to {MAX_CART_ITEMS} different items per checkout."
        )));
    }

    let currency = items[0].0.currency.clone();
    let is_sats = currency == "SATS";
    let limit_minor = if is_sats {
        i128::from(crate::invoice::MAX_INVOICE_SATS)
    } else {
        MAX_SCALED_FIAT_MINOR
    };
    let mut seen_ids = std::collections::HashSet::with_capacity(items.len());
    let mut total_units: u32 = 0;
    let mut subtotal_minor: i128 = 0;
    let mut max_shipping_minor: i128 = 0;
    let mut min_floor: i64 = MIN_AMOUNT_SATS;
    let mut require_contact = false;
    let mut allow_note = false;
    let mut any_store = items.len() > 1;
    let mut stored_items: Vec<StoredLineItem> = Vec::with_capacity(items.len());
    let mut line_caps: Vec<(&PayLink, i128)> = Vec::with_capacity(items.len());

    for (link, qty) in items {
        if !seen_ids.insert(link.id.as_str()) {
            return Err(AppError::BadRequest(
                "Duplicate item in cart. Refresh the cart and try again.".into(),
            ));
        }
        if !link.currency.eq_ignore_ascii_case(&currency) {
            return Err(AppError::BadRequest(
                "All items in a cart must use the same currency. Please pay for items in other currencies separately."
                    .into(),
            ));
        }
        let Some(ref fixed) = link.fixed_amount else {
            return Err(AppError::BadRequest(format!(
                "{} does not have a fixed price and must be paid on its own page.",
                link.title
            )));
        };
        let cap = if link.allow_quantity {
            link.max_quantity.clamp(1, MAX_QUANTITY_HARD_CAP)
        } else {
            1
        };
        if *qty == 0 || *qty > cap {
            return Err(AppError::BadRequest(if cap == 1 {
                format!("{} is limited to 1 per order.", link.title)
            } else {
                format!("{} allows a quantity between 1 and {cap}.", link.title)
            }));
        }
        total_units = total_units
            .checked_add(*qty)
            .filter(|&u| u <= MAX_CART_TOTAL_UNITS)
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Cart is limited to {MAX_CART_TOTAL_UNITS} total units per checkout."
                ))
            })?;

        let (clean_str, _) = validate_amount_for_currency(fixed, &link.currency)?;
        let unit_minor = amount_to_minor_units(&link.currency, &clean_str)?;
        let line_minor = unit_minor
            .checked_mul(i128::from(*qty))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;
        subtotal_minor = subtotal_minor
            .checked_add(line_minor)
            .filter(|v| (1..=limit_minor).contains(v))
            .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;

        let item_shipping_minor = shipping_minor_for_link(link)?;
        if item_shipping_minor > max_shipping_minor {
            max_shipping_minor = item_shipping_minor;
        }

        min_floor = min_floor.max(link.min_sats);
        require_contact |= link.require_contact;
        allow_note |= link.allow_note;
        any_store |= link.is_store_item();
        if link.max_sats.is_some() {
            line_caps.push((link, line_minor));
        }

        stored_items.push(StoredLineItem {
            pay_link_id: Some(link.id.clone()),
            slug: link.slug.clone(),
            title: link.title.clone(),
            currency: link.currency.clone(),
            unit_amount: clean_str,
            unit_amount_minor: i64::try_from(unit_minor)
                .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?,
            quantity: *qty,
            line_total_display: format_minor_display(&link.currency, line_minor),
        });
    }

    let grand_minor = subtotal_minor
        .checked_add(max_shipping_minor)
        .filter(|v| (1..=limit_minor).contains(v))
        .ok_or_else(|| AppError::BadRequest("Total amount is too large.".into()))?;

    let (
        amount_sats,
        fiat_currency,
        fiat_amount,
        rate,
        rate_source,
        rate_locked_at,
        fiat_per_btc_opt,
    ) = if is_sats {
        let sats = i64::try_from(grand_minor)
            .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?;
        (sats, None, None, None, None, None, None)
    } else {
        let q = quote.ok_or_else(|| {
            AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            )
        })?;
        if !q.currency.eq_ignore_ascii_case(&currency) {
            return Err(AppError::Unavailable(
                "Bitcoin price is temporarily unavailable. Please try again in a minute.".into(),
            ));
        }
        let total_fiat_str = format_minor_plain(&currency, grand_minor);
        let total_fiat_val = if currency.eq_ignore_ascii_case("JPY") {
            grand_minor as f64
        } else {
            (grand_minor as f64) / 100.0
        };
        let sats = fiat_to_sats(total_fiat_val, q.fiat_per_btc)?;
        (
            sats,
            Some(q.currency.clone()),
            Some(total_fiat_str),
            Some(format!("{:.2}", q.fiat_per_btc)),
            Some(q.source.clone()),
            Some(q.quoted_at),
            Some(q.fiat_per_btc),
        )
    };

    let ceiling = server_max_sats.min(crate::invoice::MAX_INVOICE_SATS);
    let single_item_cart = items.len() == 1;
    for (link, line_minor) in &line_caps {
        if let Some(link_max) = link.max_sats {
            let item_cap = link_max.min(ceiling);
            let checked_minor = if single_item_cart {
                grand_minor
            } else {
                *line_minor
            };
            let line_sats = if is_sats {
                i64::try_from(checked_minor)
                    .map_err(|_| AppError::BadRequest("Total amount is too large.".into()))?
            } else {
                let line_fiat_val = if currency.eq_ignore_ascii_case("JPY") {
                    checked_minor as f64
                } else {
                    (checked_minor as f64) / 100.0
                };
                let rate_f64 = fiat_per_btc_opt.ok_or_else(|| {
                    AppError::Unavailable(
                        "Bitcoin price is temporarily unavailable. Please try again in a minute."
                            .into(),
                    )
                })?;
                fiat_to_sats(line_fiat_val, rate_f64)?
            };
            if line_sats > item_cap {
                return Err(AppError::BadRequest(format!(
                    "Maximum payment for {} is {} sats.",
                    link.title,
                    format_sats(item_cap)
                )));
            }
        }
    }

    if amount_sats < min_floor {
        return Err(AppError::BadRequest(format!(
            "Minimum payment for this cart is {} sats.",
            format_sats(min_floor)
        )));
    }
    if amount_sats > ceiling {
        return Err(AppError::BadRequest(format!(
            "Maximum payment for this cart is {} sats.",
            format_sats(ceiling)
        )));
    }

    let subtotal_display = format_minor_display(&currency, subtotal_minor);
    let shipping_amount =
        (max_shipping_minor > 0).then(|| format_minor_plain(&currency, max_shipping_minor));
    let shipping_display =
        (max_shipping_minor > 0).then(|| format_minor_display(&currency, max_shipping_minor));
    let total_display = format_minor_display(&currency, grand_minor);
    let summary_label = format_cart_summary(&stored_items);

    Ok(ResolvedCartCharge {
        amount_sats,
        currency,
        fiat_currency,
        fiat_amount,
        subtotal_display,
        shipping_amount,
        shipping_display,
        total_display,
        rate,
        rate_source,
        rate_locked_at,
        items: stored_items,
        require_contact,
        allow_note,
        track_order: any_store,
        summary_label,
    })
}

/// Persist immutable line-item snapshots for a cart invoice inside the invoice creation transaction.
pub fn store_invoice_line_items(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    items: &[StoredLineItem],
) -> Result<(), AppError> {
    let mut stmt = conn.prepare(
        "INSERT INTO invoice_line_items (
            invoice_id, store_id, pay_link_id, pay_link_slug, title_snapshot,
            currency, unit_amount_str, unit_amount_minor, quantity, position
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    for (pos, item) in items.iter().enumerate() {
        stmt.execute(params![
            invoice_id,
            store_id,
            item.pay_link_id.as_deref(),
            item.slug,
            item.title,
            item.currency,
            item.unit_amount,
            item.unit_amount_minor,
            i64::from(item.quantity),
            pos as i64,
        ])?;
    }
    Ok(())
}

fn line_item_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredLineItem> {
    let pay_link_id: Option<String> = r.get(0)?;
    let slug: String = r.get(1)?;
    let title: String = r.get(2)?;
    let currency: String = r.get(3)?;
    let unit_amount: String = r.get(4)?;
    let unit_amount_minor: i64 = r.get(5)?;
    let raw_qty: i64 = r.get(6)?;
    let quantity = u32::try_from(raw_qty)
        .unwrap_or(1)
        .clamp(1, MAX_QUANTITY_HARD_CAP);
    let line_minor = i128::from(unit_amount_minor).saturating_mul(i128::from(quantity));
    Ok(StoredLineItem {
        pay_link_id,
        slug,
        title,
        currency: currency.clone(),
        unit_amount,
        unit_amount_minor,
        quantity,
        line_total_display: format_minor_display(&currency, line_minor),
    })
}

/// Load stored line items for one invoice (returns empty Vec for legacy single-item invoices).
pub fn get_invoice_line_items(
    conn: &Connection,
    invoice_id: &str,
) -> Result<Vec<StoredLineItem>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT pay_link_id, pay_link_slug, title_snapshot, currency,
                unit_amount_str, unit_amount_minor, quantity
         FROM invoice_line_items
         WHERE invoice_id = ?1
         ORDER BY position ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![invoice_id], line_item_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Batch-load stored line items keyed by `invoice_id` for a set of orders.
pub fn get_invoice_line_items_for_invoices(
    conn: &Connection,
    store_id: &str,
    invoice_ids: &[String],
) -> Result<HashMap<String, Vec<StoredLineItem>>, AppError> {
    let mut out: HashMap<String, Vec<StoredLineItem>> = HashMap::new();
    if invoice_ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare(
        "SELECT pay_link_id, pay_link_slug, title_snapshot, currency,
                unit_amount_str, unit_amount_minor, quantity
         FROM invoice_line_items
         WHERE store_id = ?1 AND invoice_id = ?2
         ORDER BY position ASC, id ASC",
    )?;
    for inv_id in invoice_ids {
        let items = stmt
            .query_map(params![store_id, inv_id], line_item_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        if !items.is_empty() {
            out.insert(inv_id.clone(), items);
        }
    }
    Ok(out)
}

pub fn is_enabled(conn: &Connection) -> Result<bool, AppError> {
    Ok(settings::get(conn, ENABLED_KEY)?.as_deref() == Some("true"))
}

pub fn set_enabled(conn: &Connection, on: bool) -> Result<(), AppError> {
    settings::set(conn, ENABLED_KEY, if on { "true" } else { "false" })
}

/// Count currently open (`pending` or `underpaid`, and unexpired) invoices
/// created by public payment links across the whole server.
pub fn count_open_invoices(conn: &Connection, now: i64) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invoices
         WHERE source = 'pay_link' AND status IN ('pending', 'underpaid') AND expires_at > ?1",
        params![now],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// Open invoices directly targeting one payment link (direct `/pay/{slug}`
/// checkouts and single-item `/pay/cart` checkouts for that link).
///
/// Multi-item carts (2+ distinct items) are governed separately by
/// [`count_open_cart_invoices`] / [`MAX_OPEN_CART_INVOICES`] and the global
/// [`MAX_OPEN_INVOICES`] pool so a burst of 20-item carts cannot lock out
/// direct single-item `/pay/{slug}` checkouts across the entire catalog.
pub fn count_open_invoices_for_link(
    conn: &Connection,
    link_id: &str,
    now: i64,
) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invoices
         WHERE source = 'pay_link' AND status IN ('pending', 'underpaid') AND expires_at > ?1
           AND json_valid(metadata_json)
           AND json_extract(metadata_json, '$.pay_link_id') = ?2",
        params![now, link_id],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// Count currently open (`pending` or `underpaid`, unexpired) multi-item cart
/// invoices (`pay_link_cart = true` with 2+ distinct items, i.e. no single
/// `pay_link_id`).
pub fn count_open_cart_invoices(conn: &Connection, now: i64) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM invoices
         WHERE source = 'pay_link' AND status IN ('pending', 'underpaid') AND expires_at > ?1
           AND json_valid(metadata_json)
           AND json_extract(metadata_json, '$.pay_link_cart') = 1
           AND json_extract(metadata_json, '$.pay_link_id') IS NULL",
        params![now],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// Given candidate Pay Page invoice IDs tracked in memory for one client IP,
/// return only the subset that are still unpaid (`pending`/`underpaid`) and
/// unexpired in SQLite. Paid, cancelled, or expired invoices drop out
/// immediately so repeat paying customers never hit [`MAX_OPEN_INVOICES_PER_IP`].
pub fn filter_still_open_invoice_ids(
    conn: &Connection,
    ids: &[String],
    now: i64,
) -> Result<Vec<String>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let json_ids = serde_json::to_string(ids)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let mut stmt = conn.prepare(
        "SELECT id FROM invoices
         WHERE id IN (SELECT value FROM json_each(?1))
           AND source = 'pay_link'
           AND status IN ('pending', 'underpaid')
           AND expires_at > ?2",
    )?;
    let rows = stmt.query_map(params![json_ids, now], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Return the earliest `expires_at` Unix timestamp among the still-open Pay Page
/// invoices in `ids` so the per-IP open-invoice cap error can tell the buyer
/// approximately how many minutes remain until the oldest open payment expires.
pub fn oldest_open_invoice_expires_at(
    conn: &Connection,
    ids: &[String],
    now: i64,
) -> Result<Option<i64>, AppError> {
    if ids.is_empty() {
        return Ok(None);
    }
    let json_ids = serde_json::to_string(ids)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let earliest: Option<i64> = conn.query_row(
        "SELECT MIN(expires_at) FROM invoices
         WHERE id IN (SELECT value FROM json_each(?1))
           AND source = 'pay_link'
           AND status IN ('pending', 'underpaid')
           AND expires_at > ?2",
        params![json_ids, now],
        |r| r.get(0),
    )?;
    Ok(earliest)
}

/// Mark a newly inserted invoice as originating from a public payment link.
pub fn finish_new_invoice(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    note: Option<&str>,
) -> Result<(), AppError> {
    conn.execute(
        "UPDATE invoices SET source = 'pay_link', note = ?2 WHERE id = ?1 AND store_id = ?3",
        params![invoice_id, note, store_id],
    )?;
    Ok(())
}

/// True when the invoice was NOT created by a WooCommerce/API shop (i.e. it is
/// a manual invoice or a payment-link invoice, so no shop webhook should fire).
pub fn is_non_shop_invoice(conn: &Connection, invoice_id: &str) -> Result<bool, AppError> {
    let src: Option<String> = conn
        .query_row(
            "SELECT source FROM invoices WHERE id = ?1",
            params![invoice_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(matches!(src.as_deref(), Some("manual") | Some("pay_link")))
}

fn row_to_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<PayLink> {
    let presets_raw: String = r.get(7)?;
    let presets: Vec<String> = serde_json::from_str(&presets_raw).unwrap_or_default();
    let max_quantity = u32::try_from(r.get::<_, i64>(17)?)
        .unwrap_or(DEFAULT_MAX_QUANTITY)
        .clamp(1, MAX_QUANTITY_HARD_CAP);
    let image_version: Option<String> = r.get(24)?;
    let image_versions = image_version.iter().cloned().collect();
    let custom_questions_raw: Option<String> = r.get(29)?;
    let custom_questions: Vec<CustomQuestion> = custom_questions_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<CustomQuestion>>(s).ok())
        .unwrap_or_default();
    Ok(PayLink {
        id: r.get(0)?,
        store_id: r.get(1)?,
        slug: r.get(2)?,
        title: r.get(3)?,
        description: r.get(4)?,
        currency: r.get(5)?,
        fixed_amount: r.get(6)?,
        presets,
        allow_custom: r.get::<_, i64>(8)? != 0,
        min_sats: r.get(9)?,
        max_sats: r.get(10)?,
        allow_note: r.get::<_, i64>(11)? != 0,
        active: r.get::<_, i64>(12)? != 0,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        return_url: r.get(15)?,
        allow_quantity: r.get::<_, i64>(16)? != 0,
        max_quantity,
        stock_limit: r.get(18)?,
        sold_count: r.get(19)?,
        closes_at: r.get(20)?,
        show_in_directory: r.get::<_, i64>(21)? != 0,
        hide_when_sold_out: r.get::<_, i64>(22)? != 0,
        sort_order: r.get(23)?,
        image_version,
        image_versions,
        require_contact: r.get::<_, i64>(25)? != 0,
        kind: {
            let raw: String = r.get(26)?;
            if raw.trim().is_empty() {
                KIND_SIMPLE.to_string()
            } else {
                raw
            }
        },
        shipping_amount: r.get(27)?,
        shipping_note: r.get(28)?,
        custom_questions,
        opens_at: r.get(30)?,
        allow_waitlist: r.get::<_, i64>(31)? != 0,
        waitlist_count: r.get(32)?,
    })
}

fn hydrate_gallery_versions_one(conn: &Connection, link: &mut PayLink) -> Result<(), AppError> {
    if link.image_version.is_none() {
        return Ok(());
    }
    let mut stmt = conn.prepare(
        "SELECT version
         FROM pay_link_gallery_images
         WHERE link_id = ?1
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![&link.id], |r| r.get::<_, String>(0))?;
    for v in rows {
        if link.image_versions.len() >= MAX_PHOTOS_PER_LINK {
            break;
        }
        link.image_versions.push(v?);
    }
    Ok(())
}

fn hydrate_gallery_versions_many(conn: &Connection, links: &mut [PayLink]) -> Result<(), AppError> {
    let ids: Vec<&str> = links
        .iter()
        .filter(|l| l.image_version.is_some())
        .map(|l| l.id.as_str())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let ids_json = serde_json::to_string(&ids)
        .map_err(|e| AppError::Internal(format!("serialize gallery link ids: {e}")))?;
    let mut by_id: HashMap<String, Vec<String>> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT link_id, version
         FROM pay_link_gallery_images
         WHERE link_id IN (SELECT value FROM json_each(?1))
         ORDER BY link_id ASC, position ASC",
    )?;
    let rows = stmt.query_map(params![ids_json], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (lid, ver) = row?;
        by_id.entry(lid).or_default().push(ver);
    }
    for link in links.iter_mut() {
        if let Some(extras) = by_id.remove(&link.id) {
            for ver in extras {
                if link.image_versions.len() >= MAX_PHOTOS_PER_LINK {
                    break;
                }
                link.image_versions.push(ver);
            }
        }
    }
    Ok(())
}

pub fn create(
    conn: &Connection,
    store_id: &str,
    input: CreatePayLink,
    now: i64,
) -> Result<PayLink, AppError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pay_links WHERE store_id = ?1",
        params![store_id],
        |r| r.get(0),
    )?;
    if count >= MAX_LINKS_PER_STORE {
        return Err(AppError::BadRequest(format!(
            "You already have {MAX_LINKS_PER_STORE} payment links. Delete one before adding another."
        )));
    }

    let slug = validate_slug(&input.slug)?;
    let title = clean_text(&input.title, MAX_TITLE_LEN);
    if title.is_empty() {
        return Err(AppError::BadRequest("Enter a title for this link.".into()));
    }
    let description = clean_text(&input.description, MAX_DESC_LEN);
    let currency = validate_currency(&input.currency)?;
    let return_url = validate_return_url(input.return_url.as_deref())?;
    let kind = validate_kind(&input.kind)?;
    let is_sats = currency == "SATS";

    let fixed_amount = match input.fixed_amount.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => Some(validate_amount_for_currency(s, &currency)?.0),
        _ => None,
    };

    let mut presets = Vec::new();
    if fixed_amount.is_none() {
        for raw in input.presets.iter().take(MAX_PRESETS) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (clean, _) = validate_amount_for_currency(trimmed, &currency)?;
            if !presets.contains(&clean) {
                presets.push(clean);
            }
        }
        if presets.is_empty() && !input.allow_custom {
            return Err(AppError::BadRequest(
                "Set a fixed price, add quick-pick amounts, or allow a custom amount.".into(),
            ));
        }
    }

    if fixed_amount.is_none() && input.allow_quantity {
        return Err(AppError::BadRequest(
            "Quantity selection is only available on fixed-price payment pages.".into(),
        ));
    }
    let min_sats = input
        .min_sats
        .unwrap_or(MIN_AMOUNT_SATS)
        .max(MIN_AMOUNT_SATS);
    if min_sats > crate::invoice::MAX_INVOICE_SATS {
        return Err(AppError::BadRequest(format!(
            "Minimum amount cannot exceed {} sats.",
            format_sats(crate::invoice::MAX_INVOICE_SATS)
        )));
    }
    let max_sats = match input.max_sats {
        Some(m) if m < min_sats => {
            return Err(AppError::BadRequest(
                "Maximum amount must be at least the minimum amount.".into(),
            ));
        }
        Some(m) => Some(m.min(crate::invoice::MAX_INVOICE_SATS)),
        None => None,
    };
    let ceiling = max_sats.unwrap_or(crate::invoice::MAX_INVOICE_SATS);
    let shipping_amount =
        validate_shipping_amount(input.shipping_amount.as_deref(), &currency, ceiling)?;
    if fixed_amount.is_none() && shipping_amount.is_some() {
        return Err(AppError::BadRequest(
            "Flat shipping is only available on fixed-price payment pages.".into(),
        ));
    }
    let shipping_note = validate_shipping_note(input.shipping_note.as_deref());
    if fixed_amount.is_none() && shipping_note.is_some() {
        return Err(AppError::BadRequest(
            "Shipping requirements are only available on fixed-price payment pages.".into(),
        ));
    }
    let allow_custom = fixed_amount.is_none() && input.allow_custom;
    let allow_quantity = input.allow_quantity;
    let max_quantity = validate_max_quantity(input.max_quantity)?;
    let stock_limit = validate_stock_limit(input.stock_limit)?;
    let closes_at = validate_closes_at(input.closes_at)?;
    let opens_at = validate_opens_at(input.opens_at, closes_at)?;
    let custom_questions = validate_custom_questions(&input.custom_questions)?;
    let allow_waitlist = input.allow_waitlist;
    let sort_order = validate_sort_order(input.sort_order)?;
    // Keep persisted `kind` consistent with `PayLink::is_store_item()`:
    // any page with buyer contact, stock cap, quantity selection, shipping,
    // custom checkout questions, scheduled drop, or waitlist is tracked as
    // a Store item so orders never slip past fulfillment.
    let kind = if kind == KIND_STORE
        || input.require_contact
        || stock_limit.is_some()
        || allow_quantity
        || shipping_amount.is_some()
        || shipping_note.is_some()
        || !custom_questions.is_empty()
        || opens_at.is_some()
        || allow_waitlist
    {
        KIND_STORE
    } else {
        KIND_SIMPLE
    }
    .to_string();

    if is_sats {
        let check_sats = |amt: &str| -> Result<i64, AppError> {
            let n: i64 = amt
                .parse()
                .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
            if n < min_sats || n > ceiling {
                return Err(AppError::BadRequest(format!(
                    "Amounts in sats must be between {} and {} sats.",
                    format_sats(min_sats),
                    format_sats(ceiling)
                )));
            }
            Ok(n)
        };
        if let Some(fixed) = fixed_amount.as_deref() {
            let unit = check_sats(fixed)?;
            if let Some(ship) = shipping_amount.as_deref() {
                let ship_n: i64 = ship
                    .parse()
                    .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
                if unit.checked_add(ship_n).is_none_or(|t| t > ceiling) {
                    return Err(AppError::BadRequest(format!(
                        "Item price plus flat shipping cannot exceed {} sats.",
                        format_sats(ceiling)
                    )));
                }
            }
        }
        for preset in &presets {
            check_sats(preset)?;
        }
    } else {
        if let Some(fixed) = fixed_amount.as_deref() {
            multiply_fiat_amount(&currency, fixed, 1)?;
            if let Some(ship) = shipping_amount.as_deref() {
                let unit_minor = amount_to_minor_units(&currency, fixed)?;
                let ship_minor = amount_to_minor_units(&currency, ship)?;
                if unit_minor
                    .checked_add(ship_minor)
                    .is_none_or(|t| t > MAX_SCALED_FIAT_MINOR)
                {
                    return Err(AppError::BadRequest("Total amount is too large.".into()));
                }
            }
        }
        for preset in &presets {
            multiply_fiat_amount(&currency, preset, 1)?;
        }
    }

    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM pay_links WHERE slug = ?1",
            params![slug],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Err(AppError::Conflict(
            "A payment link with that address already exists. Choose a different one.".into(),
        ));
    }

    let id = new_id("pl");
    let presets_json = serde_json::to_string(&presets)
        .map_err(|e| AppError::Internal(format!("encode presets: {e}")))?;
    let custom_questions_json: Option<String> = if custom_questions.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(&custom_questions)
                .map_err(|e| AppError::Internal(format!("encode custom questions: {e}")))?,
        )
    };
    conn.execute(
        "INSERT INTO pay_links (
            id, store_id, slug, title, description, currency, fixed_amount,
            presets_json, allow_custom, min_sats, max_sats, allow_note,
            active, created_at, updated_at, return_url,
            allow_quantity, max_quantity, stock_limit, sold_count,
            closes_at, show_in_directory, hide_when_sold_out, sort_order,
            require_contact, kind, shipping_amount, shipping_note,
            custom_questions, opens_at, allow_waitlist
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
            1, ?13, ?13, ?14,
            ?15, ?16, ?17, 0,
            ?18, ?19, ?20, ?21,
            ?22, ?23, ?24, ?25,
            ?26, ?27, ?28
        )",
        params![
            id,
            store_id,
            slug,
            title,
            description,
            currency,
            fixed_amount,
            presets_json,
            i64::from(allow_custom),
            min_sats,
            max_sats,
            i64::from(input.allow_note),
            now,
            return_url,
            i64::from(allow_quantity),
            i64::from(max_quantity),
            stock_limit,
            closes_at,
            i64::from(input.show_in_directory),
            i64::from(input.hide_when_sold_out),
            sort_order,
            i64::from(input.require_contact),
            kind,
            shipping_amount,
            shipping_note,
            custom_questions_json,
            opens_at,
            i64::from(allow_waitlist),
        ],
    )?;

    Ok(PayLink {
        id,
        store_id: store_id.to_string(),
        slug,
        title,
        description,
        currency,
        fixed_amount,
        presets,
        allow_custom,
        min_sats,
        max_sats,
        allow_note: input.allow_note,
        return_url,
        active: true,
        created_at: now,
        updated_at: now,
        allow_quantity,
        max_quantity,
        stock_limit,
        sold_count: 0,
        closes_at,
        show_in_directory: input.show_in_directory,
        hide_when_sold_out: input.hide_when_sold_out,
        sort_order,
        image_version: None,
        image_versions: Vec::new(),
        require_contact: input.require_contact,
        kind,
        shipping_amount,
        shipping_note,
        custom_questions,
        opens_at,
        allow_waitlist,
        waitlist_count: 0,
    })
}

pub fn list(conn: &Connection, store_id: &str) -> Result<Vec<PayLink>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT p.id, p.store_id, p.slug, p.title, p.description, p.currency, p.fixed_amount,
                p.presets_json, p.allow_custom, p.min_sats, p.max_sats, p.allow_note,
                p.active, p.created_at, p.updated_at, p.return_url,
                p.allow_quantity, p.max_quantity, p.stock_limit, p.sold_count,
                p.closes_at, p.show_in_directory, p.hide_when_sold_out, p.sort_order,
                img.version, p.require_contact, p.kind, p.shipping_amount, p.shipping_note,
                p.custom_questions, p.opens_at, p.allow_waitlist,
                (SELECT COUNT(*) FROM pay_link_waitlist w WHERE w.link_id = p.id)
         FROM pay_links p
         LEFT JOIN pay_link_images img ON img.link_id = p.id
         WHERE p.store_id = ?1
         ORDER BY p.sort_order ASC, p.created_at DESC, p.id DESC",
    )?;
    let rows = stmt.query_map(params![store_id], row_to_link)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    hydrate_gallery_versions_many(conn, &mut out)?;
    Ok(out)
}

pub fn list_active_public(conn: &Connection, store_id: &str) -> Result<Vec<PayLink>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT p.id, p.store_id, p.slug, p.title, p.description, p.currency, p.fixed_amount,
                p.presets_json, p.allow_custom, p.min_sats, p.max_sats, p.allow_note,
                p.active, p.created_at, p.updated_at, p.return_url,
                p.allow_quantity, p.max_quantity, p.stock_limit, p.sold_count,
                p.closes_at, p.show_in_directory, p.hide_when_sold_out, p.sort_order,
                img.version, p.require_contact, p.kind, p.shipping_amount, p.shipping_note,
                p.custom_questions, p.opens_at, p.allow_waitlist,
                0
         FROM pay_links p
         LEFT JOIN pay_link_images img ON img.link_id = p.id
         WHERE p.store_id = ?1
           AND p.active = 1
           AND p.show_in_directory = 1
           AND NOT (p.hide_when_sold_out = 1 AND p.stock_limit IS NOT NULL AND p.sold_count >= p.stock_limit)
         ORDER BY p.sort_order ASC, p.created_at ASC, p.id ASC",
    )?;
    let rows = stmt.query_map(params![store_id], row_to_link)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    hydrate_gallery_versions_many(conn, &mut out)?;
    Ok(out)
}

/// Lightweight check for whether the store has at least one public storefront
/// Pay Page (used for notice pages without loading every row).
pub fn has_any_active_public(conn: &Connection, store_id: &str) -> Result<bool, AppError> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM pay_links
             WHERE store_id = ?1
               AND active = 1
               AND show_in_directory = 1
               AND NOT (hide_when_sold_out = 1 AND stock_limit IS NOT NULL AND sold_count >= stock_limit)
         )",
        params![store_id],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

/// Lightweight check for whether the store has at least one currently buyable
/// public storefront Pay Page (opened, not closed, and not sold out) so
/// unavailable pages never link visitors into an empty `/pay` dead end.
pub fn has_any_available_public(
    conn: &Connection,
    store_id: &str,
    now: i64,
) -> Result<bool, AppError> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM pay_links
             WHERE store_id = ?1
               AND active = 1
               AND show_in_directory = 1
               AND (opens_at IS NULL OR opens_at <= ?2)
               AND (closes_at IS NULL OR closes_at > ?2)
               AND (stock_limit IS NULL OR sold_count < stock_limit)
         )",
        params![store_id, now],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

/// Navigation and cart-chrome flags for a single `/pay/{slug}` page, computed
/// from sibling public storefront rows without loading descriptions, images,
/// gallery photos, or custom-question JSON.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SiblingNavFlags {
    pub has_other_active: bool,
    pub cart_enabled: bool,
    pub storefront_cart: bool,
}

/// Compute `has_other_active`, `cart_enabled`, and `storefront_cart` for `link`
/// using a narrow column projection over public storefront rows (zero image
/// joins, zero gallery hydration, zero JSON parsing).
pub fn storefront_sibling_flags(
    conn: &Connection,
    store_id: &str,
    link: &PayLink,
    now: i64,
    max_sats: i64,
) -> Result<SiblingNavFlags, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, currency, fixed_amount, max_sats, allow_quantity, max_quantity,
                stock_limit, sold_count, opens_at, closes_at, shipping_amount
         FROM pay_links
         WHERE store_id = ?1
           AND active = 1
           AND show_in_directory = 1
           AND NOT (hide_when_sold_out = 1 AND stock_limit IS NOT NULL AND sold_count >= stock_limit)",
    )?;
    let rows = stmt.query_map(params![store_id], |r| {
        let max_quantity = u32::try_from(r.get::<_, i64>(5)?)
            .unwrap_or(DEFAULT_MAX_QUANTITY)
            .clamp(1, MAX_QUANTITY_HARD_CAP);
        Ok(PayLink {
            id: r.get(0)?,
            store_id: String::new(),
            slug: String::new(),
            title: String::new(),
            description: String::new(),
            currency: r.get(1)?,
            fixed_amount: r.get(2)?,
            presets: Vec::new(),
            allow_custom: false,
            min_sats: None,
            max_sats: r.get(3)?,
            allow_note: false,
            active: true,
            created_at: 0,
            updated_at: 0,
            return_url: None,
            allow_quantity: r.get::<_, i64>(4)? != 0,
            max_quantity,
            stock_limit: r.get(6)?,
            sold_count: r.get(7)?,
            closes_at: r.get(9)?,
            show_in_directory: true,
            hide_when_sold_out: false,
            sort_order: 0,
            image_version: None,
            image_versions: Vec::new(),
            require_contact: false,
            kind: String::new(),
            shipping_amount: r.get(10)?,
            shipping_note: None,
            custom_questions: Vec::new(),
            opens_at: r.get(8)?,
            allow_waitlist: false,
            waitlist_count: 0,
        })
    })?;

    let mut other_avail = false;
    let mut other_cart_eligible = false;
    let mut cur_counts: HashMap<String, usize> = HashMap::new();
    let mut storefront_cart_any = false;

    for row in rows {
        let other = row?;
        let cart_ok = is_cart_eligible(&other, now)
            && effective_cart_max_quantity(&other, now, Some(max_sats)) > 0;
        if cart_ok && !storefront_cart_any {
            let entry = cur_counts
                .entry(other.currency.to_ascii_uppercase())
                .or_insert(0);
            *entry += 1;
            if *entry >= 2 {
                storefront_cart_any = true;
            }
        }
        if other.id != link.id {
            if !other_avail
                && matches!(
                    availability(&other, now),
                    LinkAvailability::Available { .. } | LinkAvailability::Scheduled { .. }
                )
            {
                other_avail = true;
            }
            if !other_cart_eligible
                && cart_ok
                && other.currency.eq_ignore_ascii_case(&link.currency)
            {
                other_cart_eligible = true;
            }
        }
    }

    let has_other_active =
        if !link.active || !matches!(availability(link, now), LinkAvailability::Available { .. }) {
            other_avail
        } else {
            link.show_in_directory && other_avail
        };
    let cart_enabled = link.show_in_directory
        && is_cart_eligible(link, now)
        && effective_cart_max_quantity(link, now, Some(max_sats)) > 0
        && other_cart_eligible;
    let storefront_cart = link.show_in_directory && storefront_cart_any;

    Ok(SiblingNavFlags {
        has_other_active,
        cart_enabled,
        storefront_cart,
    })
}

/// Count Pay Pages for `store_id` whose `sold_count` currently exceeds their
/// configured `stock_limit`.
pub fn count_oversold(conn: &Connection, store_id: &str) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pay_links
         WHERE store_id = ?1 AND stock_limit IS NOT NULL AND sold_count > stock_limit",
        params![store_id],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// True when the specified Pay Page currently has `sold_count > stock_limit`.
pub fn is_oversold_by_id(conn: &Connection, store_id: &str, id: &str) -> Result<bool, AppError> {
    let row: Option<(Option<i64>, i64)> = conn
        .query_row(
            "SELECT stock_limit, sold_count FROM pay_links WHERE id = ?1 AND store_id = ?2",
            params![id, store_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.is_some_and(|(cap, sold)| cap.is_some_and(|c| sold > c)))
}

pub fn get_by_slug(conn: &Connection, slug: &str) -> Result<Option<PayLink>, AppError> {
    let Ok(clean) = validate_slug(slug) else {
        return Ok(None);
    };
    let mut row = conn
        .query_row(
            "SELECT p.id, p.store_id, p.slug, p.title, p.description, p.currency, p.fixed_amount,
                    p.presets_json, p.allow_custom, p.min_sats, p.max_sats, p.allow_note,
                    p.active, p.created_at, p.updated_at, p.return_url,
                    p.allow_quantity, p.max_quantity, p.stock_limit, p.sold_count,
                    p.closes_at, p.show_in_directory, p.hide_when_sold_out, p.sort_order,
                    img.version, p.require_contact, p.kind, p.shipping_amount, p.shipping_note,
                    p.custom_questions, p.opens_at, p.allow_waitlist,
                    0
             FROM pay_links p
             LEFT JOIN pay_link_images img ON img.link_id = p.id
             WHERE p.slug = ?1",
            params![clean],
            row_to_link,
        )
        .optional()?;
    if let Some(ref mut link) = row {
        hydrate_gallery_versions_one(conn, link)?;
    }
    Ok(row)
}

/// Batch-fetch payment links for `store_id` by slug in a single SQLite query
/// (eliminating the up-to-20 N+1 lookups on `GET`/`POST /pay/cart`).
pub fn get_by_slugs(
    conn: &Connection,
    store_id: &str,
    slugs: &[String],
) -> Result<HashMap<String, PayLink>, AppError> {
    let clean: Vec<String> = slugs.iter().filter_map(|s| validate_slug(s).ok()).collect();
    if clean.is_empty() {
        return Ok(HashMap::new());
    }
    let json_slugs = serde_json::to_string(&clean)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let mut stmt = conn.prepare(
        "SELECT p.id, p.store_id, p.slug, p.title, p.description, p.currency, p.fixed_amount,
                p.presets_json, p.allow_custom, p.min_sats, p.max_sats, p.allow_note,
                p.active, p.created_at, p.updated_at, p.return_url,
                p.allow_quantity, p.max_quantity, p.stock_limit, p.sold_count,
                p.closes_at, p.show_in_directory, p.hide_when_sold_out, p.sort_order,
                img.version, p.require_contact, p.kind, p.shipping_amount, p.shipping_note,
                p.custom_questions, p.opens_at, p.allow_waitlist,
                0
         FROM pay_links p
         LEFT JOIN pay_link_images img ON img.link_id = p.id
         WHERE p.store_id = ?1
           AND p.slug IN (SELECT value FROM json_each(?2))",
    )?;
    let rows = stmt.query_map(params![store_id, json_slugs], row_to_link)?;
    let mut links = Vec::with_capacity(clean.len());
    for row in rows {
        links.push(row?);
    }
    hydrate_gallery_versions_many(conn, &mut links)?;
    let mut map = HashMap::with_capacity(links.len());
    for link in links {
        map.insert(link.slug.clone(), link);
    }
    Ok(map)
}

pub fn get_by_id(conn: &Connection, store_id: &str, id: &str) -> Result<Option<PayLink>, AppError> {
    let mut row = conn
        .query_row(
            "SELECT p.id, p.store_id, p.slug, p.title, p.description, p.currency, p.fixed_amount,
                    p.presets_json, p.allow_custom, p.min_sats, p.max_sats, p.allow_note,
                    p.active, p.created_at, p.updated_at, p.return_url,
                    p.allow_quantity, p.max_quantity, p.stock_limit, p.sold_count,
                    p.closes_at, p.show_in_directory, p.hide_when_sold_out, p.sort_order,
                    img.version, p.require_contact, p.kind, p.shipping_amount, p.shipping_note,
                    p.custom_questions, p.opens_at, p.allow_waitlist,
                    (SELECT COUNT(*) FROM pay_link_waitlist w WHERE w.link_id = p.id)
             FROM pay_links p
             LEFT JOIN pay_link_images img ON img.link_id = p.id
             WHERE p.id = ?1 AND p.store_id = ?2",
            params![id, store_id],
            row_to_link,
        )
        .optional()?;
    if let Some(ref mut link) = row {
        hydrate_gallery_versions_one(conn, link)?;
    }
    Ok(row)
}

/// Batch-fetch payment links for `store_id` by ID in a single SQLite query
/// without waitlist subqueries or gallery hydration (used inside the atomic
/// `POST /pay/cart` write transaction to avoid 2N queries per cart checkout).
pub fn get_by_ids(
    conn: &Connection,
    store_id: &str,
    ids: &[&str],
) -> Result<HashMap<String, PayLink>, AppError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let json_ids = serde_json::to_string(ids)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let mut stmt = conn.prepare(
        "SELECT p.id, p.store_id, p.slug, p.title, p.description, p.currency, p.fixed_amount,
                p.presets_json, p.allow_custom, p.min_sats, p.max_sats, p.allow_note,
                p.active, p.created_at, p.updated_at, p.return_url,
                p.allow_quantity, p.max_quantity, p.stock_limit, p.sold_count,
                p.closes_at, p.show_in_directory, p.hide_when_sold_out, p.sort_order,
                img.version, p.require_contact, p.kind, p.shipping_amount, p.shipping_note,
                p.custom_questions, p.opens_at, p.allow_waitlist,
                0
         FROM pay_links p
         LEFT JOIN pay_link_images img ON img.link_id = p.id
         WHERE p.store_id = ?1
           AND p.id IN (SELECT value FROM json_each(?2))",
    )?;
    let rows = stmt.query_map(params![store_id, json_ids], row_to_link)?;
    let mut map = HashMap::with_capacity(ids.len());
    for row in rows {
        let link = row?;
        map.insert(link.id.clone(), link);
    }
    Ok(map)
}

/// Apply an owner partial update to an existing Pay Page (copy, price, flat
/// shipping, shipping requirements note, custom questions, scheduled drop,
/// waitlist, return page, quantity, stock cap / restock, close date, storefront
/// visibility, ordering). `sold_count` is managed exclusively by settled
/// invoices and is never edited here.
pub fn update(
    conn: &Connection,
    store_id: &str,
    id: &str,
    patch: UpdatePayLink,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let tx = conn.unchecked_transaction()?;
    let Some(existing) = get_by_id(&tx, store_id, id)? else {
        return Ok(None);
    };
    let ceiling = existing
        .max_sats
        .unwrap_or(crate::invoice::MAX_INVOICE_SATS);

    let title = match patch.title {
        Some(raw) => {
            let clean = clean_text(&raw, MAX_TITLE_LEN);
            if clean.is_empty() {
                return Err(AppError::BadRequest("Enter a title for this link.".into()));
            }
            clean
        }
        None => existing.title,
    };
    let description = match patch.description {
        Some(raw) => clean_text(&raw, MAX_DESC_LEN),
        None => existing.description,
    };
    let fixed_amount = match patch.fixed_amount {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(AppError::BadRequest("Enter a fixed price per item.".into()));
            }
            if existing.fixed_amount.is_none() {
                return Err(AppError::BadRequest(
                    "Price can only be edited on fixed-price pay pages.".into(),
                ));
            }
            let (clean, _) = validate_amount_for_currency(trimmed, &existing.currency)?;
            if existing.currency == "SATS" {
                let n: i64 = clean
                    .parse()
                    .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
                if n < existing.min_sats || n > ceiling {
                    return Err(AppError::BadRequest(format!(
                        "Amounts in sats must be between {} and {} sats.",
                        format_sats(existing.min_sats),
                        format_sats(ceiling)
                    )));
                }
            } else {
                multiply_fiat_amount(&existing.currency, &clean, 1)?;
            }
            Some(clean)
        }
        None => existing.fixed_amount,
    };
    let shipping_amount = match patch.shipping_amount {
        Some(opt) => {
            let validated = validate_shipping_amount(opt.as_deref(), &existing.currency, ceiling)?;
            if validated.is_some() && fixed_amount.is_none() {
                return Err(AppError::BadRequest(
                    "Flat shipping is only available on fixed-price payment pages.".into(),
                ));
            }
            validated
        }
        None => existing.shipping_amount,
    };
    let shipping_note = match patch.shipping_note {
        Some(opt) => {
            let validated = validate_shipping_note(opt.as_deref());
            if validated.is_some() && fixed_amount.is_none() {
                return Err(AppError::BadRequest(
                    "Shipping requirements are only available on fixed-price payment pages.".into(),
                ));
            }
            validated
        }
        None => existing.shipping_note,
    };
    if let (Some(fixed), Some(ship)) = (fixed_amount.as_deref(), shipping_amount.as_deref()) {
        if existing.currency == "SATS" {
            let unit_n: i64 = fixed
                .parse()
                .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
            let ship_n: i64 = ship
                .parse()
                .map_err(|_| AppError::BadRequest("Invalid sats amount.".into()))?;
            if unit_n.checked_add(ship_n).is_none_or(|t| t > ceiling) {
                return Err(AppError::BadRequest(format!(
                    "Item price plus flat shipping cannot exceed {} sats.",
                    format_sats(ceiling)
                )));
            }
        } else {
            let unit_minor = amount_to_minor_units(&existing.currency, fixed)?;
            let ship_minor = amount_to_minor_units(&existing.currency, ship)?;
            if unit_minor
                .checked_add(ship_minor)
                .is_none_or(|t| t > MAX_SCALED_FIAT_MINOR)
            {
                return Err(AppError::BadRequest("Total amount is too large.".into()));
            }
        }
    }
    let allow_note = patch.allow_note.unwrap_or(existing.allow_note);
    let return_url = match patch.return_url {
        Some(opt) => validate_return_url(opt.as_deref())?,
        None => existing.return_url,
    };
    let allow_quantity = match patch.allow_quantity {
        Some(true) if fixed_amount.is_none() => {
            return Err(AppError::BadRequest(
                "Quantity selection is only available on fixed-price payment pages.".into(),
            ));
        }
        Some(v) => v,
        None => existing.allow_quantity,
    };
    let max_quantity = match patch.max_quantity {
        Some(v) => validate_max_quantity(Some(v))?,
        None => existing.max_quantity,
    };
    let stock_limit = match patch.stock_limit {
        Some(opt) => {
            let validated = validate_stock_limit(opt)?;
            if let Some(cap) = validated {
                if validated != existing.stock_limit && cap < existing.sold_count {
                    return Err(AppError::BadRequest(format!(
                        "Stock limit cannot be below {} (already sold). Raise the limit or leave blank for unlimited.",
                        existing.sold_count
                    )));
                }
            }
            validated
        }
        None => existing.stock_limit,
    };
    let closes_at = match patch.closes_at {
        Some(opt) => validate_closes_at(opt)?,
        None => existing.closes_at,
    };
    let opens_at_raw = match patch.opens_at {
        Some(opt) => opt,
        None => existing.opens_at,
    };
    let opens_at = validate_opens_at(opens_at_raw, closes_at)?;
    let custom_questions = match patch.custom_questions {
        Some(qs) => validate_custom_questions(&qs)?,
        None => existing.custom_questions,
    };
    let allow_waitlist = patch.allow_waitlist.unwrap_or(existing.allow_waitlist);
    let show_in_directory = patch
        .show_in_directory
        .unwrap_or(existing.show_in_directory);
    let hide_when_sold_out = patch
        .hide_when_sold_out
        .unwrap_or(existing.hide_when_sold_out);
    let sort_order = match patch.sort_order {
        Some(v) => validate_sort_order(v)?,
        None => existing.sort_order,
    };
    let require_contact = patch.require_contact.unwrap_or(existing.require_contact);
    let has_store_features = require_contact
        || stock_limit.is_some()
        || allow_quantity
        || shipping_amount.is_some()
        || shipping_note.is_some()
        || !custom_questions.is_empty()
        || opens_at.is_some()
        || allow_waitlist;
    let kind = match patch.kind {
        Some(raw) => {
            let k = validate_kind(&raw)?;
            if k == KIND_SIMPLE && has_store_features {
                return Err(AppError::BadRequest(
                    "Turn off buyer contact, stock limit, quantity selection, shipping, custom questions, scheduled drop, and waitlist before switching to a simple pay page."
                        .into(),
                ));
            }
            k
        }
        None => {
            if has_store_features {
                KIND_STORE.to_string()
            } else {
                existing.kind
            }
        }
    };

    let custom_questions_json: Option<String> = if custom_questions.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(&custom_questions)
                .map_err(|e| AppError::Internal(format!("encode custom questions: {e}")))?,
        )
    };

    tx.execute(
        "UPDATE pay_links
         SET title = ?1,
             description = ?2,
             fixed_amount = ?3,
             allow_note = ?4,
             return_url = ?5,
             allow_quantity = ?6,
             max_quantity = ?7,
             stock_limit = ?8,
             closes_at = ?9,
             show_in_directory = ?10,
             hide_when_sold_out = ?11,
             sort_order = ?12,
             require_contact = ?13,
             kind = ?14,
             shipping_amount = ?15,
             shipping_note = ?16,
             custom_questions = ?17,
             opens_at = ?18,
             allow_waitlist = ?19,
             updated_at = ?20
         WHERE id = ?21 AND store_id = ?22",
        params![
            title,
            description,
            fixed_amount,
            i64::from(allow_note),
            return_url,
            i64::from(allow_quantity),
            i64::from(max_quantity),
            stock_limit,
            closes_at,
            i64::from(show_in_directory),
            i64::from(hide_when_sold_out),
            sort_order,
            i64::from(require_contact),
            kind,
            shipping_amount,
            shipping_note,
            custom_questions_json,
            opens_at,
            i64::from(allow_waitlist),
            now,
            id,
            store_id,
        ],
    )?;

    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
}

fn contact_aad(store_id: &str, invoice_id: &str) -> String {
    format!("invoice_contact:{store_id}:{invoice_id}")
}

fn decrypt_contact(store_id: &str, invoice_id: &str, enc: &str) -> Option<BuyerContact> {
    let aad = contact_aad(store_id, invoice_id);
    let mut plaintext = match crate::secrets::get().decrypt(enc, &aad) {
        Ok(pt) => pt,
        Err(_) => {
            tracing::warn!(
                invoice_id = %invoice_id,
                "could not decrypt stored buyer contact; omitting it"
            );
            return None;
        }
    };
    let parsed = serde_json::from_str::<BuyerContact>(&plaintext).ok();
    plaintext.zeroize();
    parsed.filter(|c| c.email.is_some() || c.handle.is_some())
}

/// Encrypt and store a validated buyer contact for one Pay Page invoice.
/// Bound to `(store_id, invoice_id)` via AEAD associated data.
pub fn store_invoice_contact(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    contact: &BuyerContact,
    now: i64,
) -> Result<(), AppError> {
    if contact.email.is_none() && contact.handle.is_none() {
        return Ok(());
    }
    let mut json = serde_json::to_string(contact)
        .map_err(|e| AppError::Internal(format!("encode buyer contact: {e}")))?;
    let aad = contact_aad(store_id, invoice_id);
    let enc_res = crate::secrets::get().encrypt(&json, &aad);
    json.zeroize();
    let enc = enc_res?;
    conn.execute(
        "INSERT INTO invoice_contacts (invoice_id, store_id, contact_enc, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(invoice_id) DO UPDATE
         SET store_id = excluded.store_id,
             contact_enc = excluded.contact_enc,
             created_at = excluded.created_at",
        params![invoice_id, store_id, enc, now],
    )?;
    Ok(())
}

/// Load and decrypt the buyer contact for a single invoice (owner/webhook use only).
pub fn get_invoice_contact(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
) -> Result<Option<BuyerContact>, AppError> {
    let enc: Option<String> = conn
        .query_row(
            "SELECT contact_enc FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2",
            params![invoice_id, store_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(enc.and_then(|raw| decrypt_contact(store_id, invoice_id, &raw)))
}

/// Batch-load and decrypt buyer contacts for a page of invoice IDs (owner use only).
pub fn get_invoice_contacts_for_invoices(
    conn: &Connection,
    store_id: &str,
    invoice_ids: &[String],
) -> Result<HashMap<String, BuyerContact>, AppError> {
    let mut out = HashMap::new();
    if invoice_ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare(
        "SELECT contact_enc FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2",
    )?;
    for inv_id in invoice_ids {
        if let Some(enc) = stmt
            .query_row(params![inv_id, store_id], |r| r.get::<_, String>(0))
            .optional()?
        {
            if let Some(contact) = decrypt_contact(store_id, inv_id, &enc) {
                out.insert(inv_id.clone(), contact);
            }
        }
    }
    Ok(out)
}

/// Delete a stored buyer contact for one invoice (owner "Clear contact" action).
pub fn clear_invoice_contact(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
) -> Result<bool, AppError> {
    let changed = conn.execute(
        "DELETE FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2",
        params![invoice_id, store_id],
    )?;
    Ok(changed > 0)
}

/// Purge buyer contacts attached to unpaid invoices that can no longer auto-settle:
/// `expired` or `cancelled` invoices with `paid_sats = 0` whose 3-hour
/// late-payment window (`expires_at + LATE_FULL_PAYMENT_SECS`) has closed.
///
/// Driven from `invoice_contacts` via correlated `EXISTS` so the watcher's
/// 10–30 s tick does zero work when no contacts are stored (and O(active
/// contacts) otherwise, instead of scanning every historical expired invoice).
/// Preserves contact info for any invoice that currently has an open unmatched
/// alert so the owner can still reach a buyer who paid late.
pub fn purge_expired_unpaid_contacts(conn: &Connection, now: i64) -> Result<usize, AppError> {
    let empty = std::collections::HashSet::new();
    purge_expired_unpaid_contacts_excluding(conn, now, &empty)
}

/// Same as [`purge_expired_unpaid_contacts`], skipping invoices whose Ark or
/// Lightning payment address is in `skip_addresses` (transient save-error
/// protection so an in-flight revival payment never loses its buyer contact).
pub fn purge_expired_unpaid_contacts_excluding(
    conn: &Connection,
    now: i64,
    skip_addresses: &std::collections::HashSet<String>,
) -> Result<usize, AppError> {
    let late_cutoff = now - crate::credit_rule::LATE_FULL_PAYMENT_SECS;
    if skip_addresses.is_empty() {
        let deleted = conn.execute(
            "DELETE FROM invoice_contacts
             WHERE EXISTS (
                 SELECT 1 FROM invoices i
                 WHERE i.id = invoice_contacts.invoice_id
                   AND i.paid_sats = 0
                   AND i.status IN ('cancelled', 'expired')
                   AND i.expires_at <= ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM unmatched_payments u
                       WHERE u.invoice_id = i.id AND u.resolved_at IS NULL
                   )
             )",
            params![late_cutoff],
        )?;
        return Ok(deleted);
    }

    let mut stmt = conn.prepare(
        "SELECT ic.invoice_id, i.ark_address
         FROM invoice_contacts ic
         INNER JOIN invoices i ON i.id = ic.invoice_id
         WHERE i.paid_sats = 0
           AND i.status IN ('cancelled', 'expired')
           AND i.expires_at <= ?1
           AND NOT EXISTS (
               SELECT 1 FROM unmatched_payments u
               WHERE u.invoice_id = i.id AND u.resolved_at IS NULL
           )",
    )?;
    let candidates: Vec<(String, String)> = stmt
        .query_map(params![late_cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut deleted = 0usize;
    for (invoice_id, ark_address) in candidates {
        if skip_addresses.contains(&ark_address) {
            continue;
        }
        let mut hstmt = conn.prepare(
            "SELECT bolt11 FROM ln_invoice_history WHERE invoice_id = ?1
             UNION
             SELECT bolt11 FROM ln_invoices WHERE invoice_id = ?1",
        )?;
        let mut bolt11_hit = false;
        for row in hstmt.query_map(params![&invoice_id], |r| r.get::<_, String>(0))? {
            if skip_addresses.contains(&row?) {
                bolt11_hit = true;
                break;
            }
        }
        if bolt11_hit {
            continue;
        }
        deleted += conn.execute(
            "DELETE FROM invoice_contacts WHERE invoice_id = ?1",
            params![&invoice_id],
        )?;
    }
    Ok(deleted)
}

/// Atomically credit a settled Pay Page invoice's units into `pay_links.sold_count`
/// inside the caller's payment-recording transaction.
///
/// Returns `Ok(true)` if the Pay Page now exceeds its configured `stock_limit`
/// (e.g. two simultaneous buyers paid for the final unit). The payment itself
/// is never refused — funds are always accounted for and the owner is alerted.
pub fn record_paid_sale(
    conn: &Connection,
    store_id: &str,
    metadata_json: &str,
    now: i64,
) -> Result<bool, AppError> {
    let meta =
        serde_json::from_str::<serde_json::Value>(metadata_json).unwrap_or(serde_json::Value::Null);
    let Some(link_id) = meta
        .get("pay_link_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    let qty = i64::from(parse_quantity_from_meta(&meta));
    let changed = conn.execute(
        "UPDATE pay_links
         SET sold_count = sold_count + ?1, updated_at = ?2
         WHERE id = ?3 AND store_id = ?4",
        params![qty, now, link_id, store_id],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    let (stock_limit, sold_count): (Option<i64>, i64) = conn.query_row(
        "SELECT stock_limit, sold_count FROM pay_links WHERE id = ?1 AND store_id = ?2",
        params![link_id, store_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(stock_limit.is_some_and(|cap| sold_count > cap))
}

/// True when any Pay Page referenced by this invoice (either via multi-item
/// `invoice_line_items` or legacy `metadata_json.pay_link_id`) currently has
/// `sold_count > stock_limit`.
pub fn is_invoice_oversold(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    metadata_json: &str,
) -> Result<bool, AppError> {
    let line_items = get_invoice_line_items(conn, invoice_id)?;
    if !line_items.is_empty() {
        for item in &line_items {
            let Some(ref lid) = item.pay_link_id else {
                continue;
            };
            if is_oversold_by_id(conn, store_id, lid)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let meta =
        serde_json::from_str::<serde_json::Value>(metadata_json).unwrap_or(serde_json::Value::Null);
    let Some(link_id) = meta
        .get("pay_link_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    is_oversold_by_id(conn, store_id, link_id)
}

struct SaleLinkFlags {
    stock_limit: Option<i64>,
    sold_count: i64,
    kind: String,
    req_contact: i64,
    allow_qty: i64,
    ship_amt: Option<String>,
    ship_note: Option<String>,
    custom_q: Option<String>,
    opens_at: Option<i64>,
    allow_wl: i64,
}

impl SaleLinkFlags {
    fn is_oversold(&self) -> bool {
        self.stock_limit.is_some_and(|cap| self.sold_count > cap)
    }

    fn is_store_like(&self) -> bool {
        self.kind == KIND_STORE
            || self.req_contact != 0
            || self.stock_limit.is_some()
            || self.allow_qty != 0
            || self.ship_amt.is_some()
            || self.ship_note.is_some()
            || self
                .custom_q
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty() && s.trim() != "[]")
            || self.opens_at.is_some()
            || self.allow_wl != 0
    }
}

fn read_sale_link_flags(
    conn: &Connection,
    link_id: &str,
    store_id: &str,
) -> Result<SaleLinkFlags, AppError> {
    conn.query_row(
        "SELECT stock_limit, sold_count, kind, require_contact, allow_quantity, shipping_amount, shipping_note, custom_questions, opens_at, allow_waitlist
         FROM pay_links WHERE id = ?1 AND store_id = ?2",
        params![link_id, store_id],
        |r| {
            Ok(SaleLinkFlags {
                stock_limit: r.get(0)?,
                sold_count: r.get(1)?,
                kind: r.get(2)?,
                req_contact: r.get(3)?,
                allow_qty: r.get(4)?,
                ship_amt: r.get(5)?,
                ship_note: r.get(6)?,
                custom_q: r.get(7)?,
                opens_at: r.get(8)?,
                allow_wl: r.get(9)?,
            })
        },
    )
    .map_err(AppError::from)
}

/// Atomically credit a settled Pay Page invoice's units into `pay_links.sold_count`
/// (across every item for multi-item cart invoices, or the single Pay Page for
/// direct `/pay/{slug}` checkouts) and insert an open fulfillment row into
/// `pay_link_fulfillments` whenever the order tracks fulfillment.
pub fn record_paid_sale_and_order(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    metadata_json: &str,
    now: i64,
) -> Result<PaidSaleOutcome, AppError> {
    let meta =
        serde_json::from_str::<serde_json::Value>(metadata_json).unwrap_or(serde_json::Value::Null);
    let mut oversold = false;
    let mut is_store_link = meta
        .get("pay_link_track_order")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    let line_items = get_invoice_line_items(conn, invoice_id)?;
    let fulfillment_link_id: Option<String>;

    if !line_items.is_empty() {
        if line_items.len() > 1 {
            is_store_link = true;
        }
        fulfillment_link_id = if line_items.len() == 1 {
            line_items[0].pay_link_id.clone()
        } else {
            None
        };
        for item in &line_items {
            let Some(ref lid) = item.pay_link_id else {
                continue;
            };
            let qty = i64::from(item.quantity);
            let changed = conn.execute(
                "UPDATE pay_links
                 SET sold_count = sold_count + ?1, updated_at = ?2
                 WHERE id = ?3 AND store_id = ?4",
                params![qty, now, lid, store_id],
            )?;
            if changed > 0 {
                let flags = read_sale_link_flags(conn, lid, store_id)?;
                if flags.is_oversold() {
                    oversold = true;
                }
                is_store_link = is_store_link || flags.is_store_like();
            }
        }
    } else {
        let link_id = meta
            .get("pay_link_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        fulfillment_link_id = link_id.map(str::to_string);

        if let Some(lid) = link_id {
            let qty = i64::from(parse_quantity_from_meta(&meta));
            let changed = conn.execute(
                "UPDATE pay_links
                 SET sold_count = sold_count + ?1, updated_at = ?2
                 WHERE id = ?3 AND store_id = ?4",
                params![qty, now, lid, store_id],
            )?;
            if changed > 0 {
                let flags = read_sale_link_flags(conn, lid, store_id)?;
                oversold = flags.is_oversold();
                is_store_link = is_store_link || flags.is_store_like();
            }
        }
    }

    // Also track any paid Pay Page invoice that collected a buyer contact (even if
    // the merchant deleted or edited the Pay Page mid-checkout) so no order is lost.
    let has_contact: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM invoice_contacts WHERE invoice_id = ?1 AND store_id = ?2)",
        params![invoice_id, store_id],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )?;
    let order_tracked = is_store_link || has_contact;
    if order_tracked {
        conn.execute(
            "INSERT INTO pay_link_fulfillments (invoice_id, store_id, pay_link_id, handled_at, created_at)
             VALUES (?1, ?2, ?3, NULL, ?4)
             ON CONFLICT(invoice_id) DO NOTHING",
            params![invoice_id, store_id, fulfillment_link_id.as_deref(), now],
        )?;
    }
    Ok(PaidSaleOutcome {
        oversold,
        order_tracked,
    })
}

/// Ensure an idempotent expression index exists for [`list_orders`] so reading
/// the newest 200 orders never performs a full historical join + in-memory temp
/// B-tree sort on 1 GB VPSs (no schema version bump).
pub fn ensure_orders_index(conn: &Connection) -> Result<(), rusqlite::Error> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'pay_link_fulfillments')",
        [],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )?;
    if has_table {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_pay_link_fulfillments_list_order
             ON pay_link_fulfillments(store_id, handled_at IS NOT NULL, created_at DESC, invoice_id);",
        )?;
    }
    Ok(())
}

/// Count unsettled/unprocessed Store item orders awaiting owner fulfillment.
pub fn count_open_orders(conn: &Connection, store_id: &str) -> Result<i64, AppError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pay_link_fulfillments WHERE store_id = ?1 AND handled_at IS NULL",
        params![store_id],
        |r| r.get(0),
    )?;
    Ok(n)
}

/// List Store item orders (unprocessed first, then processed newest first) with
/// decrypted buyer contacts, line items (for multi-item carts), and receipt
/// references for the signed-in owner.
pub fn list_orders(
    conn: &Connection,
    store_id: &str,
    limit: i64,
) -> Result<Vec<PayLinkOrder>, AppError> {
    let cap = limit.clamp(1, 500);
    let mut stmt = conn.prepare(
        "SELECT f.invoice_id, f.pay_link_id, f.handled_at, f.created_at,
                i.status, i.amount_sats, i.paid_sats, i.fiat_currency, i.fiat_amount,
                i.paid_at, i.metadata_json, i.note
         FROM pay_link_fulfillments f
         INNER JOIN invoices i ON i.id = f.invoice_id AND i.store_id = f.store_id
         WHERE f.store_id = ?1
         ORDER BY (f.handled_at IS NOT NULL), f.created_at DESC, f.invoice_id
         LIMIT ?2",
    )?;
    let mut rows = stmt
        .query_map(params![store_id, cap], |r| {
            let invoice_id: String = r.get(0)?;
            let pay_link_id: Option<String> = r.get(1)?;
            let handled_at: Option<i64> = r.get(2)?;
            let created_at: i64 = r.get(3)?;
            let status: String = r.get(4)?;
            let amount_sats: i64 = r.get(5)?;
            let paid_sats: i64 = r.get(6)?;
            let fiat_currency: Option<String> = r.get(7)?;
            let fiat_amount: Option<String> = r.get(8)?;
            let paid_at_ts: i64 = r.get::<_, Option<i64>>(9)?.unwrap_or(created_at);
            let meta_raw: String = r.get(10)?;
            let raw_note: Option<String> = r.get(11)?;

            let meta = serde_json::from_str::<serde_json::Value>(&meta_raw)
                .unwrap_or(serde_json::Value::Null);
            let pay_link_slug = meta
                .get("pay_link_slug")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let pay_link_title = meta
                .get("pay_link_title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Pay Page order")
                .to_string();
            let quantity = parse_quantity_from_meta(&meta);
            let shipping_display = format_metadata_shipping(&meta);
            let answers = parse_metadata_answers(&meta);
            let default_label = if quantity > 1 {
                format!("{pay_link_title} × {quantity}")
            } else {
                pay_link_title.clone()
            };
            let note = raw_note
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != &pay_link_title && s != &default_label);

            Ok(PayLinkOrder {
                invoice_id,
                pay_link_id,
                pay_link_slug,
                pay_link_title,
                quantity,
                items: Vec::new(),
                status,
                amount_sats,
                paid_sats,
                fiat_currency,
                fiat_amount,
                shipping_display,
                note,
                answers,
                receipt_ref: None,
                buyer_contact: None,
                paid_at: crate::util::to_rfc3339(paid_at_ts),
                handled_at: handled_at.map(crate::util::to_rfc3339),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let ids: Vec<String> = rows.iter().map(|r| r.invoice_id.clone()).collect();
    if !ids.is_empty() {
        let contacts = get_invoice_contacts_for_invoices(conn, store_id, &ids)?;
        let refs = crate::receipts::references_for_invoices(conn, &ids)?;
        let line_items = get_invoice_line_items_for_invoices(conn, store_id, &ids)?;
        for row in &mut rows {
            row.buyer_contact = contacts.get(&row.invoice_id).cloned();
            row.receipt_ref = refs.get(&row.invoice_id).cloned();
            if let Some(items) = line_items.get(&row.invoice_id) {
                row.items = items.clone();
            }
        }
    }
    Ok(rows)
}

/// Maximum rows exported in one `orders.csv` download (keeps peak memory small
/// on 1 GB RAM VPSs even for high-volume stores).
pub const MAX_ORDERS_CSV_ROWS: i64 = 10_000;

/// Lean line-item projection used by [`render_orders_csv`] (avoids loading
/// unused currency/amount columns or running `format_minor_display` under the
/// SQLite mutex).
pub struct OrdersCsvLineItem {
    pub title: String,
    pub slug: String,
    pub quantity: u32,
}

/// Raw order row loaded from SQLite for [`render_orders_csv`] so ChaCha20-Poly1305
/// buyer contact decryption, JSON parsing, and CSV formatting run outside the
/// single SQLite connection mutex (preventing stalls on 1 vCPU / 1 GB VPSs).
pub struct OrdersCsvRow {
    pub invoice_id: String,
    pub handled_at: Option<i64>,
    pub status: String,
    pub amount_sats: i64,
    pub paid_sats: i64,
    pub fiat_currency: Option<String>,
    pub fiat_amount: Option<String>,
    pub paid_at_ts: i64,
    pub meta_raw: String,
    pub raw_note: Option<String>,
    pub contact_enc: Option<String>,
    pub receipt_id: Option<String>,
    pub line_items: Vec<OrdersCsvLineItem>,
}

/// Load raw One-page store fulfillment rows from SQLite (pure DB reads, zero
/// decryption or CSV formatting) for [`render_orders_csv`].
///
/// Uses a dedicated `WHERE f.store_id = ?1 AND f.handled_at IS NULL` query when
/// `open_only` is true so SQLite seeks `idx_pay_link_fulfillments_store_open`
/// directly instead of scanning processed history, and batch-loads cart line
/// items in 500-invoice chunks via `json_each` (zero N+1 queries).
pub fn load_orders_csv_rows(
    conn: &Connection,
    store_id: &str,
    open_only: bool,
) -> Result<Vec<OrdersCsvRow>, AppError> {
    let sql = if open_only {
        "SELECT f.invoice_id, f.handled_at, f.created_at,
                i.status, i.amount_sats, i.paid_sats, i.fiat_currency, i.fiat_amount,
                i.paid_at, i.metadata_json, i.note,
                ic.contact_enc,
                r.id
         FROM pay_link_fulfillments f
         INNER JOIN invoices i ON i.id = f.invoice_id AND i.store_id = f.store_id
         LEFT JOIN invoice_contacts ic ON ic.invoice_id = f.invoice_id AND ic.store_id = f.store_id
         LEFT JOIN buyer_receipts r ON r.invoice_id = f.invoice_id AND r.revoked_at IS NULL
         WHERE f.store_id = ?1
           AND f.handled_at IS NULL
         ORDER BY f.created_at DESC, f.invoice_id
         LIMIT ?2"
    } else {
        "SELECT f.invoice_id, f.handled_at, f.created_at,
                i.status, i.amount_sats, i.paid_sats, i.fiat_currency, i.fiat_amount,
                i.paid_at, i.metadata_json, i.note,
                ic.contact_enc,
                r.id
         FROM pay_link_fulfillments f
         INNER JOIN invoices i ON i.id = f.invoice_id AND i.store_id = f.store_id
         LEFT JOIN invoice_contacts ic ON ic.invoice_id = f.invoice_id AND ic.store_id = f.store_id
         LEFT JOIN buyer_receipts r ON r.invoice_id = f.invoice_id AND r.revoked_at IS NULL
         WHERE f.store_id = ?1
         ORDER BY (f.handled_at IS NOT NULL), f.created_at DESC, f.invoice_id
         LIMIT ?2"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt
        .query_map(params![store_id, MAX_ORDERS_CSV_ROWS], |r| {
            let created_at: i64 = r.get(2)?;
            let paid_at_ts: i64 = r.get::<_, Option<i64>>(8)?.unwrap_or(created_at);
            Ok(OrdersCsvRow {
                invoice_id: r.get(0)?,
                handled_at: r.get(1)?,
                status: r.get(3)?,
                amount_sats: r.get(4)?,
                paid_sats: r.get(5)?,
                fiat_currency: r.get(6)?,
                fiat_amount: r.get(7)?,
                paid_at_ts,
                meta_raw: r.get(9)?,
                raw_note: r.get(10)?,
                contact_enc: r.get(11)?,
                receipt_id: r.get(12)?,
                line_items: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let cart_indices: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(idx, row)| {
            let is_cart = serde_json::from_str::<serde_json::Value>(&row.meta_raw)
                .ok()
                .and_then(|v| v.get("pay_link_cart").and_then(|b| b.as_bool()))
                == Some(true);
            is_cart.then_some(idx)
        })
        .collect();
    if !cart_indices.is_empty() {
        let has_line_items: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM invoice_line_items WHERE store_id = ?1)",
            params![store_id],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )?;
        if has_line_items {
            let mut row_by_id: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(cart_indices.len());
            for &idx in &cart_indices {
                row_by_id.insert(rows[idx].invoice_id.clone(), idx);
            }
            let mut item_stmt = conn.prepare(
                "SELECT invoice_id, title_snapshot, pay_link_slug, quantity
                 FROM invoice_line_items
                 WHERE store_id = ?1
                   AND invoice_id IN (SELECT value FROM json_each(?2))
                 ORDER BY invoice_id ASC, position ASC, id ASC",
            )?;
            for chunk in cart_indices.chunks(500) {
                let ids: Vec<&str> = chunk
                    .iter()
                    .map(|&idx| rows[idx].invoice_id.as_str())
                    .collect();
                let ids_json = serde_json::to_string(&ids)
                    .map_err(|e| AppError::Internal(format!("serialize cart ids: {e}")))?;
                let mut qrows = item_stmt.query(params![store_id, ids_json])?;
                while let Some(r) = qrows.next()? {
                    let inv_id: String = r.get(0)?;
                    let title: String = r.get(1)?;
                    let slug: String = r.get(2)?;
                    let raw_qty: i64 = r.get(3)?;
                    let quantity = u32::try_from(raw_qty)
                        .unwrap_or(1)
                        .clamp(1, MAX_QUANTITY_HARD_CAP);
                    if let Some(&idx) = row_by_id.get(&inv_id) {
                        rows[idx].line_items.push(OrdersCsvLineItem {
                            title,
                            slug,
                            quantity,
                        });
                    }
                }
            }
        }
    }
    Ok(rows)
}

/// Pure-CPU renderer for [`OrdersCsvRow`]s (decrypts buyer contacts, parses
/// metadata, and formats UTF-8 CSV with Excel BOM and formula neutralization).
/// Safe to execute on `spawn_blocking` outside the SQLite connection mutex.
pub fn render_orders_csv(store_id: &str, rows: &[OrdersCsvRow]) -> String {
    use crate::routes::invoices::push_csv_cell;
    use std::fmt::Write as _;

    let mut out = String::from(
        "\u{feff}receipt_ref,fulfillment_status,paid_at,processed_at,item_title,item_slug,quantity,payment_status,paid_sats,expected_sats,fiat_currency,fiat_amount,buyer_email,buyer_contact_handle,note,invoice_id,shipping_amount,answers\r\n",
    );
    for row in rows {
        let meta = serde_json::from_str::<serde_json::Value>(&row.meta_raw)
            .unwrap_or(serde_json::Value::Null);
        let meta_slug = meta
            .get("pay_link_slug")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let meta_title = meta
            .get("pay_link_title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Pay Page order");
        let meta_qty = parse_quantity_from_meta(&meta);
        let shipping_cell = format_metadata_shipping(&meta).unwrap_or_default();
        let answers_cell = format_answers_for_csv(&parse_metadata_answers(&meta));
        let default_label = if meta_qty > 1 {
            format!("{meta_title} × {meta_qty}")
        } else {
            meta_title.to_string()
        };

        let (csv_title, csv_slug, csv_qty): (String, String, u32) = if row.line_items.len() > 1 {
            let full_title = row
                .line_items
                .iter()
                .map(|it| format!("{} × {}", it.title, it.quantity))
                .collect::<Vec<_>>()
                .join("; ");
            let slugs = row
                .line_items
                .iter()
                .map(|it| it.slug.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let total_units = row
                .line_items
                .iter()
                .fold(0u32, |acc, it| acc.saturating_add(it.quantity));
            (full_title, slugs, total_units)
        } else if let Some(only) = row.line_items.first() {
            (only.title.clone(), only.slug.clone(), only.quantity)
        } else {
            (meta_title.to_string(), meta_slug.to_string(), meta_qty)
        };

        let note = row
            .raw_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != meta_title && *s != default_label)
            .unwrap_or("");
        let contact = row
            .contact_enc
            .as_deref()
            .and_then(|enc| decrypt_contact(store_id, &row.invoice_id, enc));
        let receipt_ref = row
            .receipt_id
            .as_deref()
            .map(crate::receipts::format_reference)
            .unwrap_or_default();
        let paid_at_str = crate::util::to_rfc3339(row.paid_at_ts);
        let processed_at_str = row
            .handled_at
            .map(crate::util::to_rfc3339)
            .unwrap_or_default();
        let fulfillment_status = if row.handled_at.is_some() {
            "processed"
        } else {
            "open"
        };

        push_csv_cell(&mut out, &receipt_ref);
        out.push(',');
        push_csv_cell(&mut out, fulfillment_status);
        out.push(',');
        push_csv_cell(&mut out, &paid_at_str);
        out.push(',');
        push_csv_cell(&mut out, &processed_at_str);
        out.push(',');
        push_csv_cell(&mut out, &csv_title);
        out.push(',');
        push_csv_cell(&mut out, &csv_slug);
        out.push(',');
        let _ = write!(&mut out, "{csv_qty},");
        push_csv_cell(&mut out, &row.status);
        let _ = write!(&mut out, ",{},{},", row.paid_sats, row.amount_sats);
        push_csv_cell(&mut out, row.fiat_currency.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, row.fiat_amount.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(
            &mut out,
            contact
                .as_ref()
                .and_then(|c| c.email.as_deref())
                .unwrap_or(""),
        );
        out.push(',');
        push_csv_cell(
            &mut out,
            contact
                .as_ref()
                .and_then(|c| c.handle.as_deref())
                .unwrap_or(""),
        );
        out.push(',');
        push_csv_cell(&mut out, note);
        out.push(',');
        push_csv_cell(&mut out, &row.invoice_id);
        out.push(',');
        push_csv_cell(&mut out, &shipping_cell);
        out.push(',');
        push_csv_cell(&mut out, &answers_cell);
        out.push_str("\r\n");
    }
    out
}

/// Render One-page store fulfillment orders as a UTF-8 CSV (with BOM for Excel)
/// containing receipt references, fulfillment status, item details, amounts,
/// decrypted buyer email/handle, notes, flat shipping, and custom answers.
///
/// When `open_only` is true, only unprocessed orders (`handled_at IS NULL`) are
/// exported so owners can send a clean fulfillment batch straight to shipping or
/// delivery tools without filtering out already-processed orders.
pub fn export_orders_csv(
    conn: &Connection,
    store_id: &str,
    open_only: bool,
) -> Result<String, AppError> {
    let rows = load_orders_csv_rows(conn, store_id, open_only)?;
    Ok(render_orders_csv(store_id, &rows))
}

/// Mark a Store item order processed (`handled = true`) or reopen it (`handled = false`).
pub fn set_order_handled(
    conn: &Connection,
    store_id: &str,
    invoice_id: &str,
    handled: bool,
    now: i64,
) -> Result<bool, AppError> {
    let val = handled.then_some(now);
    let changed = conn.execute(
        "UPDATE pay_link_fulfillments
         SET handled_at = ?1
         WHERE invoice_id = ?2 AND store_id = ?3",
        params![val, invoice_id, store_id],
    )?;
    Ok(changed > 0)
}

fn waitlist_aad(store_id: &str, link_id: &str) -> String {
    format!("waitlist:{store_id}:{link_id}")
}

fn waitlist_contact_hash(link_id: &str, contact: &BuyerContact) -> String {
    let email = contact
        .email
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let handle = contact
        .handle
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let mut normalized = format!("e:{email}|h:{handle}");
    let domain = format!("waitlist-dedup:v1:{link_id}");
    let digest = crate::secrets::get().keyed_hmac_hex(&domain, &normalized);
    normalized.zeroize();
    digest
}

fn decrypt_waitlist_contact(store_id: &str, link_id: &str, enc: &str) -> Option<BuyerContact> {
    let aad = waitlist_aad(store_id, link_id);
    let mut plaintext = match crate::secrets::get().decrypt(enc, &aad) {
        Ok(pt) => pt,
        Err(_) => {
            tracing::warn!(
                link_id = %link_id,
                "could not decrypt stored waitlist contact; omitting it"
            );
            return None;
        }
    };
    let parsed = serde_json::from_str::<BuyerContact>(&plaintext).ok();
    plaintext.zeroize();
    parsed.filter(|c| c.email.is_some() || c.handle.is_some())
}

/// Add a validated buyer contact to a Pay Page's waitlist (encrypted at rest via
/// `SecretBox` with AAD bound to `(store_id, link_id)` and deduplicated via a
/// keyed HMAC-SHA256 digest). Enforces per-link (`MAX_WAITLIST_PER_LINK`) and
/// global (`MAX_WAITLIST_TOTAL`) caps so waitlists stay lean on a 1 GB VPS.
pub fn add_waitlist_entry(
    conn: &Connection,
    store_id: &str,
    link_id: &str,
    contact: &BuyerContact,
    now: i64,
) -> Result<WaitlistJoinOutcome, AppError> {
    if contact.email.is_none() && contact.handle.is_none() {
        return Err(AppError::BadRequest(
            "Enter an email address or an X / Nostr handle to join the waitlist.".into(),
        ));
    }
    let contact_hash = waitlist_contact_hash(link_id, contact);
    let tx = conn.unchecked_transaction()?;
    let exists: i64 = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pay_link_waitlist WHERE link_id = ?1 AND contact_hash = ?2)",
        params![link_id, &contact_hash],
        |r| r.get(0),
    )?;
    if exists != 0 {
        tx.commit()?;
        return Ok(WaitlistJoinOutcome::AlreadyJoined);
    }
    let per_link: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pay_link_waitlist WHERE link_id = ?1",
        params![link_id],
        |r| r.get(0),
    )?;
    if per_link >= MAX_WAITLIST_PER_LINK {
        return Ok(WaitlistJoinOutcome::Full);
    }
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM pay_link_waitlist", [], |r| r.get(0))?;
    if total >= MAX_WAITLIST_TOTAL {
        return Ok(WaitlistJoinOutcome::Full);
    }
    let mut json = serde_json::to_string(contact)
        .map_err(|e| AppError::Internal(format!("encode waitlist contact: {e}")))?;
    let aad = waitlist_aad(store_id, link_id);
    let enc_res = crate::secrets::get().encrypt(&json, &aad);
    json.zeroize();
    let enc = enc_res?;
    let id = new_id("wl");
    tx.execute(
        "INSERT INTO pay_link_waitlist (id, store_id, link_id, contact_hash, contact_enc, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, store_id, link_id, contact_hash, enc, now],
    )?;
    tx.commit()?;
    Ok(WaitlistJoinOutcome::Added)
}

/// Current waitlist row counts `(for_this_link, server_total)` used to drive
/// waitlist PoW pressure independently of open invoice counts.
pub fn count_waitlist_counts(
    conn: &Connection,
    link_id: Option<&str>,
) -> Result<(i64, i64), AppError> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM pay_link_waitlist", [], |r| r.get(0))?;
    let per_link: i64 = match link_id {
        Some(id) => conn.query_row(
            "SELECT COUNT(*) FROM pay_link_waitlist WHERE link_id = ?1",
            params![id],
            |r| r.get(0),
        )?,
        None => 0,
    };
    Ok((per_link, total))
}

/// Atomic outcome of `POST /pay/{slug}/waitlist` re-checking enabled, paused,
/// link existence, active state, `allow_waitlist`, and availability inside one
/// SQLite transaction so concurrent deletion or state change never 500s.
#[derive(Debug, Clone)]
pub enum WaitlistSubmitOutcome {
    Joined(WaitlistJoinOutcome, String),
    Disabled,
    Paused,
    NotFound,
    NotOpen(Box<PayLink>),
}

pub fn try_join_waitlist_tx(
    conn: &Connection,
    slug: &str,
    contact: &BuyerContact,
    now: i64,
) -> Result<WaitlistSubmitOutcome, AppError> {
    if contact.email.is_none() && contact.handle.is_none() {
        return Err(AppError::BadRequest(
            "Enter an email address or an X / Nostr handle to join the waitlist.".into(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    if !is_enabled(&tx)? {
        return Ok(WaitlistSubmitOutcome::Disabled);
    }
    if crate::shopkey::is_paused(&tx)? {
        return Ok(WaitlistSubmitOutcome::Paused);
    }
    let Some(link) = get_by_slug(&tx, slug)? else {
        return Ok(WaitlistSubmitOutcome::NotFound);
    };
    if !link.active {
        return Ok(WaitlistSubmitOutcome::NotFound);
    }
    let avail = availability(&link, now);
    if !link.allow_waitlist
        || !matches!(
            avail,
            LinkAvailability::Scheduled { .. } | LinkAvailability::SoldOut
        )
    {
        return Ok(WaitlistSubmitOutcome::NotOpen(Box::new(link)));
    }
    let contact_hash = waitlist_contact_hash(&link.id, contact);
    let exists: i64 = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pay_link_waitlist WHERE link_id = ?1 AND contact_hash = ?2)",
        params![&link.id, &contact_hash],
        |r| r.get(0),
    )?;
    if exists != 0 {
        tx.commit()?;
        return Ok(WaitlistSubmitOutcome::Joined(
            WaitlistJoinOutcome::AlreadyJoined,
            link.slug,
        ));
    }
    let per_link: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pay_link_waitlist WHERE link_id = ?1",
        params![&link.id],
        |r| r.get(0),
    )?;
    if per_link >= MAX_WAITLIST_PER_LINK {
        return Ok(WaitlistSubmitOutcome::Joined(
            WaitlistJoinOutcome::Full,
            link.slug,
        ));
    }
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM pay_link_waitlist", [], |r| r.get(0))?;
    if total >= MAX_WAITLIST_TOTAL {
        return Ok(WaitlistSubmitOutcome::Joined(
            WaitlistJoinOutcome::Full,
            link.slug,
        ));
    }
    let mut json = serde_json::to_string(contact)
        .map_err(|e| AppError::Internal(format!("encode waitlist contact: {e}")))?;
    let aad = waitlist_aad(&link.store_id, &link.id);
    let enc_res = crate::secrets::get().encrypt(&json, &aad);
    json.zeroize();
    let enc = enc_res?;
    let id = new_id("wl");
    tx.execute(
        "INSERT INTO pay_link_waitlist (id, store_id, link_id, contact_hash, contact_enc, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, &link.store_id, &link.id, contact_hash, enc, now],
    )?;
    tx.commit()?;
    Ok(WaitlistSubmitOutcome::Joined(
        WaitlistJoinOutcome::Added,
        link.slug,
    ))
}

/// List decrypted waitlist entries for one Pay Page (newest first) for the owner dashboard.
pub fn list_waitlist_entries(
    conn: &Connection,
    store_id: &str,
    link_id: &str,
) -> Result<Vec<WaitlistEntry>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, contact_enc, created_at
         FROM pay_link_waitlist
         WHERE store_id = ?1 AND link_id = ?2
         ORDER BY created_at DESC, id DESC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![store_id, link_id, MAX_WAITLIST_PER_LINK], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (id, enc, created_at) = r?;
        if let Some(contact) = decrypt_waitlist_contact(store_id, link_id, &enc) {
            out.push(WaitlistEntry {
                id,
                email: contact.email,
                handle: contact.handle,
                created_at: crate::util::to_rfc3339(created_at),
            });
        }
    }
    Ok(out)
}

/// Delete all waitlist signups for one Pay Page (owner action after notifying buyers).
pub fn clear_waitlist(conn: &Connection, store_id: &str, link_id: &str) -> Result<usize, AppError> {
    let removed = conn.execute(
        "DELETE FROM pay_link_waitlist WHERE store_id = ?1 AND link_id = ?2",
        params![store_id, link_id],
    )?;
    Ok(removed)
}

/// Render waitlist signups as a UTF-8 CSV (Excel BOM + formula neutralization).
pub fn render_waitlist_csv(entries: &[WaitlistEntry]) -> String {
    use crate::routes::invoices::push_csv_cell;
    let mut out = String::from("\u{feff}signed_up_at,email,contact_handle\r\n");
    for e in entries {
        push_csv_cell(&mut out, &e.created_at);
        out.push(',');
        push_csv_cell(&mut out, e.email.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_cell(&mut out, e.handle.as_deref().unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

pub fn set_active(
    conn: &Connection,
    store_id: &str,
    id: &str,
    active: bool,
    now: i64,
) -> Result<bool, AppError> {
    let changed = conn.execute(
        "UPDATE pay_links SET active = ?1, updated_at = ?2 WHERE id = ?3 AND store_id = ?4",
        params![i64::from(active), now, id, store_id],
    )?;
    Ok(changed > 0)
}

pub fn delete(conn: &Connection, store_id: &str, id: &str) -> Result<bool, AppError> {
    let changed = conn.execute(
        "DELETE FROM pay_links WHERE id = ?1 AND store_id = ?2",
        params![id, store_id],
    )?;
    Ok(changed > 0)
}

/// Sanitized Pay Page item photo ready for storage or public serving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayLinkImage {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub version: String,
}

/// Strictly validate and strip metadata/EXIF/polyglot trailing bytes from an
/// uploaded Pay Page item photo (PNG, JPEG, or WebP, max 250 KB).
///
/// Reuses [`crate::brand::sanitize_logo`] and [`crate::brand::logo_type`] so
/// SVG and damaged files are refused and `Content-Type` is always derived from
/// magic bytes rather than caller headers.
pub fn sanitize_item_image(bytes: &[u8]) -> Result<PayLinkImage, AppError> {
    if bytes.is_empty() {
        return Err(AppError::BadRequest("Choose a picture first.".into()));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(AppError::BadRequest(
            "That picture is too big. Use one under 250 KB (a PNG, JPEG or WebP picture).".into(),
        ));
    }
    let cleaned = crate::brand::sanitize_logo(bytes)?;
    if cleaned.is_empty() || cleaned.len() > MAX_IMAGE_BYTES {
        return Err(AppError::BadRequest(
            "That picture is too big. Use one under 250 KB (a PNG, JPEG or WebP picture).".into(),
        ));
    }
    let mime = crate::brand::logo_type(&cleaned)
        .ok_or_else(|| AppError::BadRequest("Use a PNG, JPEG or WebP picture.".into()))?;
    let digest = Sha256::digest(&cleaned);
    let version = hex::encode(&digest[..6]);
    Ok(PayLinkImage {
        mime,
        bytes: cleaned,
        version,
    })
}

/// Target slot for uploading a Pay Page item photo (`0..5`, or `Append` to next free slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSlotTarget {
    Slot(u8),
    Append,
}

/// Target for deleting Pay Page item photo(s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageDeleteTarget {
    Slot(u8),
    All,
}

#[derive(Debug, Clone)]
struct StoredPhotoBlob {
    mime: String,
    bytes: Vec<u8>,
    version: String,
}

fn load_all_link_photos(conn: &Connection, id: &str) -> Result<Vec<StoredPhotoBlob>, AppError> {
    let mut out = Vec::with_capacity(MAX_PHOTOS_PER_LINK);
    let cover: Option<(String, Vec<u8>, String)> = conn
        .query_row(
            "SELECT mime, bytes, version FROM pay_link_images WHERE link_id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((mime, bytes, version)) = cover {
        out.push(StoredPhotoBlob {
            mime,
            bytes,
            version,
        });
    }
    let mut stmt = conn.prepare(
        "SELECT mime, bytes, version
         FROM pay_link_gallery_images
         WHERE link_id = ?1
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![id], |r| {
        Ok(StoredPhotoBlob {
            mime: r.get(0)?,
            bytes: r.get(1)?,
            version: r.get(2)?,
        })
    })?;
    for row in rows {
        if out.len() >= MAX_PHOTOS_PER_LINK {
            break;
        }
        out.push(row?);
    }
    Ok(out)
}

fn rewrite_all_link_photos(
    conn: &Connection,
    id: &str,
    photos: &[StoredPhotoBlob],
) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM pay_link_images WHERE link_id = ?1",
        params![id],
    )?;
    conn.execute(
        "DELETE FROM pay_link_gallery_images WHERE link_id = ?1",
        params![id],
    )?;
    if let Some(cover) = photos.first() {
        conn.execute(
            "INSERT INTO pay_link_images (link_id, mime, bytes, version)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, &cover.mime, &cover.bytes, &cover.version],
        )?;
    }
    for (idx, photo) in photos
        .iter()
        .skip(1)
        .take(MAX_PHOTOS_PER_LINK - 1)
        .enumerate()
    {
        let pos = (idx + 1) as i64;
        conn.execute(
            "INSERT INTO pay_link_gallery_images (link_id, position, mime, bytes, version)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, pos, &photo.mime, &photo.bytes, &photo.version],
        )?;
    }
    Ok(())
}

/// Persist an already-sanitized item photo (from [`sanitize_item_image`]) into
/// slot `0..4` or append it to the next free slot (up to [`MAX_PHOTOS_PER_LINK`]).
pub fn store_sanitized_image_slot(
    conn: &Connection,
    store_id: &str,
    id: &str,
    target: ImageSlotTarget,
    image: &PayLinkImage,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    if image.bytes.is_empty()
        || image.bytes.len() > MAX_IMAGE_BYTES
        || crate::brand::logo_type(&image.bytes) != Some(image.mime)
    {
        return Err(AppError::BadRequest(
            "Use a PNG, JPEG or WebP picture under 250 KB.".into(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    if get_by_id(&tx, store_id, id)?.is_none() {
        return Ok(None);
    }
    let mut photos = load_all_link_photos(&tx, id)?;
    let new_blob = StoredPhotoBlob {
        mime: image.mime.to_string(),
        bytes: image.bytes.clone(),
        version: image.version.clone(),
    };
    match target {
        ImageSlotTarget::Append => {
            if photos.len() >= MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "You can add up to {MAX_PHOTOS_PER_LINK} photos per pay page. Remove one before adding another."
                )));
            }
            photos.push(new_blob);
        }
        ImageSlotTarget::Slot(slot) => {
            let idx = usize::from(slot);
            if idx >= MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "Photo slot must be between 0 and {}.",
                    MAX_PHOTOS_PER_LINK - 1
                )));
            }
            if idx < photos.len() {
                photos[idx] = new_blob;
            } else {
                // Keep slots densely packed (`0..N-1`) with no sparse holes.
                photos.push(new_blob);
            }
        }
    }
    rewrite_all_link_photos(&tx, id, &photos)?;
    tx.execute(
        "UPDATE pay_links SET updated_at = ?1 WHERE id = ?2 AND store_id = ?3",
        params![now, id, store_id],
    )?;
    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
}

/// Persist an already-sanitized cover photo (slot 0) for one Pay Page so callers
/// can run image parsing outside the SQLite lock.
pub fn store_sanitized_image(
    conn: &Connection,
    store_id: &str,
    id: &str,
    image: &PayLinkImage,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    store_sanitized_image_slot(conn, store_id, id, ImageSlotTarget::Slot(0), image, now)
}

/// Store or replace a sanitized cover photo (slot 0) for one Pay Page.
/// Returns `Ok(None)` when the link does not exist for this store.
pub fn set_image(
    conn: &Connection,
    store_id: &str,
    id: &str,
    bytes: &[u8],
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let image = sanitize_item_image(bytes)?;
    store_sanitized_image(conn, store_id, id, &image, now)
}

/// Remove one photo slot (compacting remaining photos so slot 0 is always the cover)
/// or remove all photos (`ImageDeleteTarget::All`) for one Pay Page.
/// Returns `Ok(None)` when the link does not exist for this store.
pub fn delete_image_slot(
    conn: &Connection,
    store_id: &str,
    id: &str,
    target: ImageDeleteTarget,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let tx = conn.unchecked_transaction()?;
    if get_by_id(&tx, store_id, id)?.is_none() {
        return Ok(None);
    }
    match target {
        ImageDeleteTarget::All => {
            rewrite_all_link_photos(&tx, id, &[])?;
        }
        ImageDeleteTarget::Slot(slot) => {
            let idx = usize::from(slot);
            if idx >= MAX_PHOTOS_PER_LINK {
                return Err(AppError::BadRequest(format!(
                    "Photo slot must be between 0 and {}.",
                    MAX_PHOTOS_PER_LINK - 1
                )));
            }
            let mut photos = load_all_link_photos(&tx, id)?;
            if idx < photos.len() {
                photos.remove(idx);
                rewrite_all_link_photos(&tx, id, &photos)?;
            }
        }
    }
    tx.execute(
        "UPDATE pay_links SET updated_at = ?1 WHERE id = ?2 AND store_id = ?3",
        params![now, id, store_id],
    )?;
    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
}

/// Remove the cover photo (slot 0, promoting any next gallery photo to cover)
/// for one Pay Page. Returns `Ok(None)` when the link does not exist for this store.
pub fn delete_image(
    conn: &Connection,
    store_id: &str,
    id: &str,
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    delete_image_slot(conn, store_id, id, ImageDeleteTarget::Slot(0), now)
}

/// Atomically reorder existing photos on a Pay Page according to `order` (a full
/// permutation of `0..N`, where `order[0]` becomes the new cover photo).
pub fn reorder_images(
    conn: &Connection,
    store_id: &str,
    id: &str,
    order: &[usize],
    now: i64,
) -> Result<Option<PayLink>, AppError> {
    let tx = conn.unchecked_transaction()?;
    if get_by_id(&tx, store_id, id)?.is_none() {
        return Ok(None);
    }
    let photos = load_all_link_photos(&tx, id)?;
    let n = photos.len();
    if n == 0 || order.len() != n {
        return Err(AppError::BadRequest(
            "Photo order must include every uploaded photo exactly once.".into(),
        ));
    }
    let mut seen = vec![false; n];
    let mut reordered = Vec::with_capacity(n);
    for &idx in order {
        if idx >= n || seen[idx] {
            return Err(AppError::BadRequest(
                "Photo order must include every uploaded photo exactly once.".into(),
            ));
        }
        seen[idx] = true;
        reordered.push(photos[idx].clone());
    }
    rewrite_all_link_photos(&tx, id, &reordered)?;
    tx.execute(
        "UPDATE pay_links SET updated_at = ?1 WHERE id = ?2 AND store_id = ?3",
        params![now, id, store_id],
    )?;
    let updated = get_by_id(&tx, store_id, id)?;
    tx.commit()?;
    Ok(updated)
}

fn validate_loaded_image(bytes: Vec<u8>, version: String) -> Option<PayLinkImage> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mime = crate::brand::logo_type(&bytes)?;
    Some(PayLinkImage {
        mime,
        bytes,
        version,
    })
}

/// Load a public Pay Page's photo for `slot` (`0` = cover, `1..=4` = gallery) by slug
/// (active links only). Re-verifies magic-byte MIME on read.
pub fn get_image_by_slug_slot(
    conn: &Connection,
    slug: &str,
    slot: u8,
) -> Result<Option<PayLinkImage>, AppError> {
    if usize::from(slot) >= MAX_PHOTOS_PER_LINK {
        return Ok(None);
    }
    let Ok(clean) = validate_slug(slug) else {
        return Ok(None);
    };
    let row: Option<(Vec<u8>, String)> = if slot == 0 {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.slug = ?1 AND p.active = 1",
            params![clean],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_gallery_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.slug = ?1 AND p.active = 1 AND img.position = ?2",
            params![clean, i64::from(slot)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    };
    Ok(row.and_then(|(bytes, version)| validate_loaded_image(bytes, version)))
}

/// Load a public Pay Page's cover photo (slot 0) by slug (active links only).
pub fn get_image_by_slug(conn: &Connection, slug: &str) -> Result<Option<PayLinkImage>, AppError> {
    get_image_by_slug_slot(conn, slug, 0)
}

/// Load a Pay Page's photo for `slot` (`0..=4`) by store + link ID for the
/// authenticated owner dashboard (including paused Pay Pages).
pub fn get_image_by_id_slot(
    conn: &Connection,
    store_id: &str,
    id: &str,
    slot: u8,
) -> Result<Option<PayLinkImage>, AppError> {
    if usize::from(slot) >= MAX_PHOTOS_PER_LINK {
        return Ok(None);
    }
    let row: Option<(Vec<u8>, String)> = if slot == 0 {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.id = ?1 AND p.store_id = ?2",
            params![id, store_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        conn.query_row(
            "SELECT img.bytes, img.version
             FROM pay_link_gallery_images img
             JOIN pay_links p ON p.id = img.link_id
             WHERE p.id = ?1 AND p.store_id = ?2 AND img.position = ?3",
            params![id, store_id, i64::from(slot)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    };
    Ok(row.and_then(|(bytes, version)| validate_loaded_image(bytes, version)))
}

/// Load a Pay Page's cover photo (slot 0) by store + link ID for the owner dashboard.
pub fn get_image_by_id(
    conn: &Connection,
    store_id: &str,
    id: &str,
) -> Result<Option<PayLinkImage>, AppError> {
    get_image_by_id_slot(conn, store_id, id, 0)
}

/// Return the set of active Pay Page slugs that currently have a stored cover
/// photo (bounded by `MAX_LINKS_PER_STORE` = 50).
pub fn list_active_photo_slugs(
    conn: &Connection,
) -> Result<std::collections::HashSet<String>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT p.slug
         FROM pay_link_images img
         JOIN pay_links p ON p.id = img.link_id
         WHERE p.active = 1",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = std::collections::HashSet::new();
    for r in rows {
        out.insert(r?);
    }
    Ok(out)
}

/// Return the bounded set of active `(slug, slot)` photo pairs (`<= 50 * 5 = 250`)
/// so the HTTP image cache answers missing/404 probes without hitting SQLite.
pub fn list_active_photo_slots(
    conn: &Connection,
) -> Result<std::collections::HashSet<(String, u8)>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT p.slug, 0
         FROM pay_link_images img
         JOIN pay_links p ON p.id = img.link_id
         WHERE p.active = 1
         UNION ALL
         SELECT p.slug, img.position
         FROM pay_link_gallery_images img
         JOIN pay_links p ON p.id = img.link_id
         WHERE p.active = 1",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut out = std::collections::HashSet::new();
    for r in rows {
        let (slug, pos) = r?;
        if let Ok(slot) = u8::try_from(pos) {
            if usize::from(slot) < MAX_PHOTOS_PER_LINK {
                out.insert((slug, slot));
            }
        }
    }
    Ok(out)
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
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

fn format_sats(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 && ch != '-' {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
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

fn format_display_amount(currency: &str, amt: &str) -> String {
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
fn safe_image_src(link: &PayLink) -> Option<String> {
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
    let test_banner = if is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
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
                            format!(
                                "<div class=\"card-actions hidden\" data-cart-item data-slug=\"{safe_slug}\" data-title=\"{safe_title}\" data-unit=\"{safe_unit}\" data-currency=\"{safe_cur}\"{ship_attr} data-max-qty=\"{max_qty}\" data-href=\"/pay/{safe_slug}\"><button type=\"button\" class=\"btn cart-add-btn\">+ Add to cart</button></div>"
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
    let pay_css_v = crate::routes::page_assets::pay_css_etag_hex();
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

    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
<meta name=\"color-scheme\" content=\"light dark\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>Pay {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css?v={pay_css_v}\">\n\
</head>\n\
<body>\n\
{main_open}\n\
{test_banner}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo}<div><h1>{safe_store}</h1><div class=\"sub\">Pay with Bitcoin (Lightning or Ark)</div></div></div></header>\n\
{paused_html}\
{sats_note_html}\
{items_html}\n\
<footer><span>Bitcoin payments cannot be reversed.</span><span>Powered by Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
{drop_date_script}\
{cart_bar_and_script}\
</body>\n\
</html>"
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

/// Same page, with a progressive proof-of-work challenge (loads the
/// self-hosted browser WebCrypto solver). Used only when the pool is under pressure
/// or the client has already created several invoices.
pub fn render_link_html_with_pow(
    store_name: &str,
    logo_url: Option<&str>,
    link: &PayLink,
    is_test_mode: bool,
    paused: bool,
    error_msg: Option<&str>,
    pow: Option<&crate::pow::PowChallenge>,
) -> String {
    render_link_html_with_opts(
        store_name,
        logo_url,
        link,
        RenderLinkOpts {
            is_test_mode,
            paused,
            error_msg,
            pow,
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
    let test_banner = if opts.is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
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
    let cart_max_qty = if opts.cart_enabled && is_available && link.fixed_amount.is_some() {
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
        format!(
            "<div id=\"item-cart-box\" class=\"item-cart-box hidden\" data-cart-single data-slug=\"{safe_slug}\" data-title=\"{safe_title}\" data-unit=\"{safe_fixed}\" data-currency=\"{safe_currency}\" data-max-qty=\"{cart_max_qty}\" data-max-items=\"{MAX_CART_ITEMS}\" data-max-units=\"{MAX_CART_TOTAL_UNITS}\">\n\
<button type=\"button\" class=\"btn cart-secondary-btn\" id=\"item-add-cart-btn\">Add to cart</button>\n\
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
            // Fixed-price Store items show Price, Shipping, Stock, Quantity, and
            // (when enabled) Add to cart BEFORE Questions, Contact & Note so mobile
            // buyers can add to cart without scrolling past the direct-buy form.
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
                body.push_str(&item_cart_html);
                body.push_str(&build_contact_and_note());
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
                body.push_str(&item_cart_html);
                body.push_str(&build_contact_and_note());
                body.push_str(pow_status_html);
                body.push_str(&format!(
                    "<button class=\"btn primary\" id=\"pay-submit-btn\" type=\"submit\"{pow_disabled}>Pay {total_1_label} with Bitcoin</button>\n"
                ));
            } else {
                body.push_str(&format!(
                    "<div class=\"amt-box\"><div class=\"amt-lbl\">Amount</div><div class=\"amt\">{amt_label}</div>{ship_reqs_html}{stock_html}</div>\n"
                ));
                body.push_str(&item_cart_html);
                body.push_str(&build_contact_and_note());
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

    let pay_css_v = crate::routes::page_assets::pay_css_etag_hex();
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
    let footer_privacy = if link.require_contact {
        "Bitcoin payments cannot be reversed. Contact info is used only to fulfill your order."
    } else if waitlist_active {
        "Bitcoin payments cannot be reversed. Waitlist contact is used only for this item."
    } else {
        "Bitcoin payments cannot be reversed. No account or tracking."
    };
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
<meta name=\"color-scheme\" content=\"light dark\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>{safe_title} — {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css?v={pay_css_v}\">\n\
</head>\n\
<body>\n\
<main>\n\
{test_banner}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo}<div><h1>{safe_store}</h1><div class=\"sub\">Bitcoin payment (Lightning or Ark)</div></div></div></header>\n\
{back_catalog_html}\
{hero_html}\
<h2 class=\"title\">{safe_title}</h2>\n\
{desc_html}\
{err_html}\
{form_html}\n\
<footer><span>{footer_privacy}</span><span>Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
{page_script}\
{qty_script}\
{cart_script}\
{pow_script}\
</body>\n\
</html>"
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
    let test_banner = if opts.is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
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

    let pay_css_v = crate::routes::page_assets::pay_css_etag_hex();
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

    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
<meta name=\"color-scheme\" content=\"light dark\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>Your cart — {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css?v={pay_css_v}\">\n\
</head>\n\
<body>\n\
<main data-cart-page=\"1\" data-had-query=\"{had_query_attr}\" data-paused=\"{paused_attr}\" data-currency=\"{safe_currency}\" data-max-items=\"{MAX_CART_ITEMS}\" data-max-units=\"{MAX_CART_TOTAL_UNITS}\">\n\
{test_banner}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo}<div><h1>{safe_store}</h1><div class=\"sub\">Your cart · Bitcoin checkout</div></div></div></header>\n\
<p class=\"back-catalog-wrap\"><a class=\"back-catalog\" href=\"/pay\">← All items</a></p>\n\
<h2 class=\"title\">Review your cart</h2>\n\
{paused_html}\
{notices_html}\
{err_html}\
{form_html}\
{empty_html}\
<footer><span>{footer_privacy}</span><span>Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
<script src=\"/assets/pay-cart.js?v={pay_cart_v}\" defer></script>\n\
{pow_script}\
</body>\n\
</html>"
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
    let test_banner = if is_test_mode {
        "<div class=\"banner\">TEST MODE: play money (signet). Nothing here is real.</div>\n"
    } else {
        ""
    };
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
    let pay_css_v = crate::routes::page_assets::pay_css_etag_hex();
    format!(
        "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
<meta name=\"color-scheme\" content=\"light dark\">\n\
<meta name=\"robots\" content=\"noindex, nofollow\">\n\
<title>{safe_heading} — {safe_store}</title>\n\
<link rel=\"stylesheet\" href=\"/assets/pay.css?v={pay_css_v}\">\n\
</head>\n\
<body>\n\
<main>\n\
{test_banner}\
<article class=\"sheet\">\n\
<header><div class=\"brand\">{logo}<div><h1>{safe_store}</h1><div class=\"sub\">Bitcoin payments (Lightning or Ark)</div></div></div></header>\n\
<h2 class=\"title\">{safe_heading}</h2>\n\
<p class=\"desc\">{safe_message}</p>\n\
{action_html}\
<footer><span>No account or tracking.</span><span>Easy Bitcoin Payments</span></footer>\n\
</article>\n\
</main>\n\
</body>\n\
</html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::store;

    fn usd_quote() -> RateQuote {
        RateQuote {
            currency: "USD".into(),
            fiat_per_btc: 100_000.0,
            source: "median(test)".into(),
            quoted_at: 1_700_000_000,
        }
    }

    fn sample_link() -> PayLink {
        PayLink {
            id: "pl_1".into(),
            store_id: "st_1".into(),
            slug: "item".into(),
            title: "Item".into(),
            description: String::new(),
            currency: "USD".into(),
            fixed_amount: None,
            presets: vec![],
            allow_custom: false,
            min_sats: MIN_AMOUNT_SATS,
            max_sats: None,
            allow_note: false,
            return_url: None,
            active: true,
            created_at: 1,
            updated_at: 1,
            allow_quantity: false,
            max_quantity: DEFAULT_MAX_QUANTITY,
            stock_limit: None,
            sold_count: 0,
            closes_at: None,
            show_in_directory: true,
            hide_when_sold_out: false,
            sort_order: 0,
            image_version: None,
            image_versions: Vec::new(),
            require_contact: false,
            kind: KIND_SIMPLE.into(),
            shipping_amount: None,
            shipping_note: None,
            custom_questions: Vec::new(),
            opens_at: None,
            allow_waitlist: false,
            waitlist_count: 0,
        }
    }

    #[test]
    fn slug_validation_rejects_reserved_and_unsafe_characters() {
        assert_eq!(validate_slug("Coffee-Tip").unwrap(), "coffee-tip");
        assert!(validate_slug("").is_err());
        assert!(validate_slug("-bad").is_err());
        assert!(validate_slug("bad-").is_err());
        assert!(validate_slug("a--b").is_err());
        assert!(validate_slug("a/b").is_err());
        assert!(validate_slug("a; DROP TABLE pay_links").is_err());
        assert!(validate_slug("admin").is_err());
        assert!(validate_slug("api").is_err());
        assert!(validate_slug(&"a".repeat(MAX_SLUG_LEN + 1)).is_err());
    }

    #[test]
    fn return_url_validation_rejects_unsafe_urls() {
        assert_eq!(validate_return_url(None).unwrap(), None);
        assert_eq!(validate_return_url(Some("   ")).unwrap(), None);
        assert_eq!(
            validate_return_url(Some(" https://example.org/donate ")).unwrap(),
            Some("https://example.org/donate".into())
        );
        assert_eq!(
            validate_return_url(Some("HTTPS://Example.Org/Thanks")).unwrap(),
            Some("https://Example.Org/Thanks".into())
        );
        assert_eq!(
            validate_return_url(Some("http://localhost:8080/thanks")).unwrap(),
            Some("http://localhost:8080/thanks".into())
        );
        // Bare domain addresses without a scheme default cleanly to https://.
        assert_eq!(
            validate_return_url(Some("easybitcoinpayments.xyz")).unwrap(),
            Some("https://easybitcoinpayments.xyz".into())
        );
        assert_eq!(
            validate_return_url(Some(" www.example.org/thanks?ok=1#done ")).unwrap(),
            Some("https://www.example.org/thanks?ok=1#done".into())
        );
        assert_eq!(
            validate_return_url(Some("example.com:8443/thanks")).unwrap(),
            Some("https://example.com:8443/thanks".into())
        );
        for bad in [
            "javascript:alert(1)",
            "javascript:123",
            "data:text/html,hi",
            "mailto:owner@example.com",
            "/pay/coffee",
            "//evil.example/donate",
            "thanks",
            ".example.com",
            "example..com",
            "example.com.",
            "example.org@evil.example/donate",
            "https://example.org@evil.example/donate",
            "https://\\evil.example/donate",
            "https://example.org\\@evil.example/donate",
            "https://#evil",
            "https://:443/",
            "https://[bad",
            "https://example.com/a b",
            "example.com/a b",
            "https://example.com/\n",
            "ftp://example.com",
        ] {
            assert!(
                validate_return_url(Some(bad)).is_err(),
                "{bad:?} must be refused"
            );
        }
        let overlong = format!("https://example.org/{}", "a".repeat(500));
        assert!(validate_return_url(Some(&overlong)).is_err());
    }

    #[test]
    fn fixed_link_ignores_tampered_client_amounts() {
        let link = PayLink {
            slug: "consulting".into(),
            title: "Consulting".into(),
            fixed_amount: Some("50".into()),
            ..sample_link()
        };
        // Even if an attacker submits amount=0.01 or preset=1, fixed_amount (50 USD = 50,000 sats) wins.
        let r = resolve_charge(
            &link,
            Some("1"),
            Some("0.01"),
            Some(&usd_quote()),
            10_000_000,
        )
        .unwrap();
        assert_eq!(r.amount_sats, 50_000);
        assert_eq!(r.quantity, 1);
        assert_eq!(r.fiat_amount.as_deref(), Some("50.00"));

        // A quote in the wrong currency is refused instead of converting with the wrong rate.
        let mut eur_quote = usd_quote();
        eur_quote.currency = "EUR".into();
        assert!(matches!(
            resolve_charge(&link, None, None, Some(&eur_quote), 10_000_000),
            Err(AppError::Unavailable(_))
        ));
    }

    #[test]
    fn fiat_display_always_shows_two_decimals_except_jpy_and_sats() {
        assert_eq!(format_fiat_amount("USD", "1"), "1.00");
        assert_eq!(format_fiat_amount("USD", "001"), "1.00");
        assert_eq!(format_fiat_amount("USD", "0.5"), "0.50");
        assert_eq!(format_fiat_amount("EUR", "1.5"), "1.50");
        assert_eq!(format_fiat_amount("GBP", "12.34"), "12.34");
        assert_eq!(format_fiat_amount("USD", " 25 "), "25.00");
        // Zero-decimal currency stays whole.
        assert_eq!(format_fiat_amount("JPY", "500"), "500");
        assert_eq!(format_fiat_amount("jpy", "1000"), "1000");
        // Fallback leaves unexpected strings unchanged rather than corrupting them.
        assert_eq!(format_fiat_amount("USD", "abc"), "abc");
        assert_eq!(format_fiat_amount("USD", "1.2.3"), "1.2.3");
        assert_eq!(format_fiat_amount("USD", "1.234"), "1.234");
        assert_eq!(format_fiat_amount("USD", ".5"), ".5");
        assert_eq!(format_fiat_amount("USD", "1.a"), "1.a");
        assert_eq!(format_fiat_amount("USD", "1.2a"), "1.2a");

        assert_eq!(format_display_amount("USD", "1"), "USD 1.00");
        assert_eq!(format_display_amount("USD", "2.5"), "USD 2.50");
        assert_eq!(format_display_amount("JPY", "500"), "JPY 500");
        assert_eq!(format_display_amount("SATS", "5000"), "5,000 sats");
    }

    #[test]
    fn presets_and_bounds_are_strictly_enforced() {
        let link = PayLink {
            id: "pl_2".into(),
            slug: "tips".into(),
            title: "Tips".into(),
            currency: "SATS".into(),
            presets: vec!["5000".into(), "10000".into()],
            max_sats: Some(50_000),
            allow_note: true,
            ..sample_link()
        };
        // Unlisted preset rejected when allow_custom is false.
        assert!(resolve_charge(&link, Some("1000"), None, None, 10_000_000).is_err());
        assert!(resolve_charge(&link, None, Some("5000"), None, 10_000_000).is_err());
        // Valid preset accepted.
        let ok = resolve_charge(&link, Some("5000"), None, None, 10_000_000).unwrap();
        assert_eq!(ok.amount_sats, 5_000);

        // With custom allowed: enforce min_sats and max_sats.
        let mut custom = link.clone();
        custom.allow_custom = true;
        assert!(resolve_charge(&custom, None, Some("999"), None, 10_000_000).is_err());
        assert!(resolve_charge(&custom, None, Some("50001"), None, 10_000_000).is_err());
        assert!(resolve_charge(&custom, None, Some("NaN"), None, 10_000_000).is_err());
        assert_eq!(
            resolve_charge(&custom, None, Some("25000"), None, 10_000_000)
                .unwrap()
                .amount_sats,
            25_000
        );
    }

    #[test]
    fn rendered_html_escapes_xss_and_obeys_strict_csp() {
        let link = PayLink {
            id: "pl_xss".into(),
            slug: "tip-jar".into(),
            title: "<script>alert(1)</script>".into(),
            description: "Give \"a\" tip & smile".into(),
            presets: vec!["5".into()],
            allow_custom: true,
            allow_note: true,
            ..sample_link()
        };
        let html = render_link_html(
            "Bob's <Shop>",
            Some("https://evil.example/logo.png"),
            &link,
            true,
            false,
            Some("<b>bad</b>"),
        );
        assert!(html.contains("/assets/pay.css"));
        assert!(!html.contains("<style>"));
        assert!(!html.contains("style=\""));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("evil.example"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("Bob&#39;s &lt;Shop&gt;"));
        assert!(html.contains("&lt;b&gt;bad&lt;/b&gt;"));
        // Stored whole preset "5" renders as "USD 5.00" while keeping value="5" for backwards compatibility.
        assert!(html.contains("value=\"5\">USD 5.00</button>"));

        // Pressing Enter in the custom amount input must activate a default submit
        // button WITHOUT name="preset", not the first preset button.
        let form = html.split("<form ").nth(1).unwrap();
        let first_btn = form.split("<button ").nth(1).unwrap();
        assert!(
            !first_btn
                .split('>')
                .next()
                .unwrap()
                .contains("name=\"preset\""),
            "first submit button must not be a preset button: {first_btn}"
        );
    }

    #[tokio::test]
    async fn create_rejects_out_of_range_sats_amounts() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Test Shop", None)?;
            // Fixed sats below MIN_AMOUNT_SATS rejected at creation time.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "too-small".into(),
                    title: "Too small".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("500".into()),
                    allow_custom: false,
                    ..Default::default()
                },
                1_700_000_000,
            )
            .is_err());
            // Preset above max_sats rejected at creation time.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "preset-over".into(),
                    title: "Preset over".into(),
                    currency: "SATS".into(),
                    presets: vec!["5000".into(), "60000".into()],
                    allow_custom: false,
                    min_sats: Some(1_000),
                    max_sats: Some(50_000),
                    ..Default::default()
                },
                1_700_000_000,
            )
            .is_err());
            // min_sats above MAX_INVOICE_SATS rejected.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "min-over".into(),
                    title: "Min over".into(),
                    currency: "SATS".into(),
                    allow_custom: true,
                    min_sats: Some(crate::invoice::MAX_INVOICE_SATS + 1),
                    ..Default::default()
                },
                1_700_000_000,
            )
            .is_err());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn crud_and_open_invoice_cap_round_trip() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Test Shop", None)?;
            assert!(!is_enabled(conn)?);
            set_enabled(conn, true)?;
            assert!(is_enabled(conn)?);

            let created = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Buy a coffee".into(),
                    description: "Thanks!".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("5".into()),
                    allow_custom: false,
                    allow_note: true,
                    return_url: Some("https://example.org/thanks".into()),
                    ..Default::default()
                },
                1_700_000_000,
            )?;
            assert_eq!(created.slug, "coffee");
            assert_eq!(
                created.return_url.as_deref(),
                Some("https://example.org/thanks")
            );
            assert_eq!(list(conn, &s.id)?.len(), 1);
            let fetched = get_by_slug(conn, "coffee")?.unwrap();
            assert_eq!(fetched.id, created.id);
            assert_eq!(
                fetched.return_url.as_deref(),
                Some("https://example.org/thanks")
            );

            // Duplicate slug refused.
            let dup = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Dup".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("2000".into()),
                    allow_custom: false,
                    ..Default::default()
                },
                1_700_000_001,
            );
            assert!(matches!(dup, Err(AppError::Conflict(_))));

            // Toggle active off hides from public list.
            assert!(set_active(conn, &s.id, &created.id, false, 1_700_000_002)?);
            assert!(list_active_public(conn, &s.id)?.is_empty());

            // Delete removes link.
            assert!(delete(conn, &s.id, &created.id)?);
            assert!(list(conn, &s.id)?.is_empty());
            assert_eq!(count_open_invoices(conn, 1_700_000_000)?, 0);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn fuzz_pay_links_validation() {
        use crate::fuzz::{cases, Rng};

        let url_seeds: &[&[u8]] = &[
            b"https://example.org/thanks",
            b"http://localhost:8080/done",
            b"example.org/thanks",
            b"example.org:8443/done",
            b"example.org:0/done",
            b"https://example.org:0/done",
            b"javascript:alert(1)",
            b"javascript:123",
            b"//evil.example/donate",
            b"https://user:pass@example.org/",
            b"https://example.org/\r\nX-Injected: 1",
        ];

        assert!(validate_return_url(Some("example.org:0/done")).is_err());
        assert!(validate_return_url(Some("https://example.org:0/done")).is_err());

        for case in 0..cases(600) {
            let mut rng = Rng::for_case(0x9A71_110C, case);
            let raw_url = if rng.below(2) == 0 {
                let s = url_seeds[rng.below(url_seeds.len() as u64) as usize];
                rng.mutate(s)
            } else {
                rng.bytes(180)
            };
            let url_str = String::from_utf8_lossy(&raw_url);
            if let Ok(Some(u)) = validate_return_url(Some(&url_str)) {
                assert!(
                    u.starts_with("https://") || u.starts_with("http://"),
                    "case {case}: non-http(s) url accepted: {u}"
                );
                assert!(u.len() <= 512, "case {case}: overlong url");
                assert!(
                    !u.chars()
                        .any(|c| c.is_control() || c.is_whitespace() || c == '\\'),
                    "case {case}: control/whitespace/backslash in url: {u:?}"
                );
                let after_scheme = u
                    .strip_prefix("https://")
                    .or_else(|| u.strip_prefix("http://"))
                    .unwrap();
                let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
                assert!(
                    !authority.contains('@'),
                    "case {case}: credentials in authority: {u}"
                );
                let parsed = reqwest::Url::parse(&u).expect("accepted URL must parse");
                assert_ne!(parsed.port(), Some(0), "case {case}: port 0 accepted: {u}");
            }

            let raw_slug = rng.bytes(60);
            let slug_str = String::from_utf8_lossy(&raw_slug);
            if let Ok(slug) = validate_slug(&slug_str) {
                assert!((1..=MAX_SLUG_LEN).contains(&slug.len()), "case {case}");
                assert!(
                    slug.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                    "case {case}: bad slug {slug}"
                );
                assert!(!slug.starts_with('-') && !slug.ends_with('-') && !slug.contains("--"));
            }

            let raw_amt = rng.bytes(24);
            let amt_str = String::from_utf8_lossy(&raw_amt);
            let is_sats = rng.below(2) == 0;
            if let Ok((_canon, val)) = validate_amount_str(&amt_str, is_sats) {
                assert!(
                    val.is_finite() && val > 0.0,
                    "case {case}: non-positive {val}"
                );
            }
        }
    }

    #[test]
    fn fuzz_resolve_charge_bounds_and_tamper_resistance() {
        use crate::fuzz::{cases, Rng};

        let quote = usd_quote();
        let wrong_quote = RateQuote {
            currency: "EUR".into(),
            fiat_per_btc: 90_000.0,
            source: "median(test)".into(),
            quoted_at: 1_700_000_000,
        };
        let base_link = PayLink {
            id: "pl_fuzz".into(),
            store_id: "st_fuzz".into(),
            slug: "tip".into(),
            title: "Tip".into(),
            presets: vec!["5".into(), "10".into(), "25".into()],
            allow_custom: true,
            min_sats: 1_500,
            max_sats: Some(500_000),
            allow_note: true,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            ..sample_link()
        };

        for case in 0..cases(500) {
            let mut rng = Rng::for_case(0x7A39_E412, case);
            let raw_preset = rng.bytes(24);
            let raw_custom = rng.bytes(24);
            let preset_s = String::from_utf8_lossy(&raw_preset);
            let custom_s = String::from_utf8_lossy(&raw_custom);
            let server_max = (rng.below(400_000) as i64) + 50_000;

            // 1. Fixed-amount links must ALWAYS ignore tampered client preset/custom inputs.
            let mut fixed = base_link.clone();
            fixed.fixed_amount = Some("10".into());
            let fixed_res = resolve_charge(
                &fixed,
                Some(&preset_s),
                Some(&custom_s),
                Some(&quote),
                server_max,
            )
            .expect("fixed USD $10 at $100k/BTC = 10_000 sats fits bounds");
            assert_eq!(
                fixed_res.amount_sats, 10_000,
                "case {case}: tampered inputs altered fixed charge"
            );

            // 2. Wrong-currency quotes must ALWAYS fail closed for fiat links.
            assert!(
                resolve_charge(&fixed, None, None, Some(&wrong_quote), server_max).is_err(),
                "case {case}: wrong currency quote accepted"
            );

            // 3. Preset-only links must refuse any submitted preset not in link.presets.
            let mut preset_only = base_link.clone();
            preset_only.allow_custom = false;
            let trimmed_p = preset_s.trim();
            if !trimmed_p.is_empty() && !preset_only.presets.iter().any(|x| x == trimmed_p) {
                assert!(
                    resolve_charge(
                        &preset_only,
                        Some(&preset_s),
                        Some(&custom_s),
                        Some(&quote),
                        server_max
                    )
                    .is_err(),
                    "case {case}: non-preset {preset_s:?} accepted on preset-only link"
                );
            }

            // 4. Custom-amount links must obey floor and ceiling for every accepted submission.
            if let Ok(resolved) =
                resolve_charge(&base_link, None, Some(&custom_s), Some(&quote), server_max)
            {
                let floor = base_link.min_sats.max(MIN_AMOUNT_SATS);
                let ceiling = base_link
                    .max_sats
                    .map(|m| m.min(server_max))
                    .unwrap_or(server_max)
                    .min(crate::invoice::MAX_INVOICE_SATS);
                assert!(
                    resolved.amount_sats >= floor && resolved.amount_sats <= ceiling,
                    "case {case}: resolved {} outside [{floor}, {ceiling}]",
                    resolved.amount_sats
                );
            }
        }
    }

    #[test]
    fn fuzz_render_link_html_escapes_untrusted_text() {
        use crate::fuzz::{cases, Rng};

        let xss_seeds: &[&[u8]] = &[
            b"<script>alert(1)</script>",
            b"\"><img src=x onerror=alert(1)>",
            b"/brand/logo?v=\" onerror=\"alert(1)",
            b"javascript:alert(1)",
            b"' onmouseover='alert(1)",
            b"</title><script>evil()</script>",
        ];

        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0xB41D_8821, case);
            let mut pick = || {
                if rng.below(2) == 0 {
                    let s = xss_seeds[rng.below(xss_seeds.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(s)).into_owned()
                } else {
                    String::from_utf8_lossy(&rng.bytes(80)).into_owned()
                }
            };
            let store_name = pick();
            let logo = pick();
            let err = pick();
            let link = PayLink {
                id: "pl_xss".into(),
                store_id: "st_xss".into(),
                slug: "coffee".into(),
                title: pick(),
                description: pick(),
                presets: vec!["5".into()],
                allow_custom: true,
                min_sats: 1_500,
                allow_note: true,
                created_at: 1_700_000_000,
                updated_at: 1_700_000_000,
                ..sample_link()
            };

            let html = render_link_html(
                &store_name,
                Some(&logo),
                &link,
                rng.below(2) == 0,
                rng.below(2) == 0,
                Some(&err),
            );
            let lower = html.to_ascii_lowercase();
            assert!(
                !lower.contains("<script"),
                "case {case}: raw <script in rendered HTML"
            );
            assert!(
                !lower.contains("src=\"javascript:"),
                "case {case}: javascript: img src in rendered HTML"
            );
            // Every `<img` tag in the output must come exclusively from our safe
            // `/brand/logo` template with exactly 6 double-quotes (`class`, `src`, `alt`).
            for (idx, _) in lower.match_indices("<img") {
                let tail = &html[idx..];
                let end = tail.find('>').expect("img tag must close");
                let tag = &tail[..=end];
                assert!(
                    tag.starts_with("<img class=\"logo\" src=\"/brand/logo")
                        && tag.ends_with("\" alt=\"\">")
                        && tag.bytes().filter(|&b| b == b'"').count() == 6,
                    "case {case}: unexpected img tag: {tag}"
                );
            }
        }
    }

    #[test]
    fn forgiving_amount_parsing_accepts_symbols_and_thousands_commas_safely() {
        // Currency symbols and leading decimals are accepted cleanly for fiat.
        assert_eq!(validate_amount_str("$5", false).unwrap().0, "5");
        assert_eq!(validate_amount_str("$ 5.00", false).unwrap().0, "5.00");
        assert_eq!(validate_amount_str("€10.50", false).unwrap().0, "10.50");
        assert_eq!(validate_amount_str("£25", false).unwrap().0, "25");
        assert_eq!(validate_amount_str("¥1000", false).unwrap().0, "1000");
        assert_eq!(validate_amount_str(".50", false).unwrap().0, "0.50");
        assert_eq!(validate_amount_str("$.5", false).unwrap().0, "0.5");

        // Fiat commas are ambiguous (`1,500` is 1.50 in much of Europe and 1,500
        // in the US), so every comma form is refused for fiat.
        for bad in [
            "10,50",
            "1,5",
            "0,99",
            ",500",
            "500,",
            "1,,000",
            "12,34",
            "1,2345",
            "1,500",
            "10,000",
            "0,500",
            "1,250.50",
            "1,000,000",
            "5,000",
            "$$5",
            "€$10",
            "$",
            ".,",
            "5.1,0",
        ] {
            assert!(
                validate_amount_str(bad, false).is_err(),
                "{bad:?} must be refused"
            );
        }

        // A symbol must match the Pay Page currency.
        assert_eq!(
            validate_amount_for_currency("€10.50", "EUR").unwrap().0,
            "10.50"
        );
        assert_eq!(
            validate_amount_for_currency("$5.00", "USD").unwrap().0,
            "5.00"
        );
        assert!(validate_amount_for_currency("$5", "EUR").is_err());
        assert!(validate_amount_for_currency("€5", "USD").is_err());
        assert!(validate_amount_for_currency("£5", "JPY").is_err());

        // JPY must be a whole number (no fractional yen), with no commas.
        assert_eq!(
            validate_amount_for_currency("¥1500", "JPY").unwrap().0,
            "1500"
        );
        assert!(validate_amount_for_currency("1,500", "JPY").is_err());
        assert!(validate_amount_for_currency("10.50", "JPY").is_err());
        assert!(validate_amount_for_currency("10.0", "JPY").is_err());

        // SATS accepts thousands commas like 5,000 and rejects decimals.
        assert_eq!(
            validate_amount_for_currency("5,000", "SATS").unwrap().0,
            "5000"
        );
        assert!(validate_amount_for_currency("5000.5", "SATS").is_err());

        // resolve_charge handles "$5.50" cleanly for a custom USD Pay Page and
        // refuses the ambiguous "$1,000" form.
        let link = PayLink {
            id: "pl_sym".into(),
            slug: "tips".into(),
            title: "Tips".into(),
            presets: vec!["5".into()],
            allow_custom: true,
            ..sample_link()
        };
        let r = resolve_charge(&link, None, Some("$5.50"), Some(&usd_quote()), 10_000_000).unwrap();
        assert_eq!(r.amount_sats, 5_500);
        assert_eq!(r.fiat_amount.as_deref(), Some("5.50"));

        let r2 =
            resolve_charge(&link, None, Some("$1000"), Some(&usd_quote()), 10_000_000).unwrap();
        assert_eq!(r2.amount_sats, 1_000_000);
        assert_eq!(r2.fiat_amount.as_deref(), Some("1000.00"));

        for bad in ["$1,000", "10,50", "1,500", "€5"] {
            assert!(
                resolve_charge(&link, None, Some(bad), Some(&usd_quote()), 10_000_000).is_err(),
                "{bad:?} must be refused for a USD pay page"
            );
        }
    }

    #[test]
    fn render_notice_html_is_escaped_strict_csp_and_only_allows_relative_actions() {
        let html = render_notice_html(
            Some("Joe's <Shop>"),
            Some("/brand/logo?v=1"),
            "Pay page paused",
            "Check <script>alert(1)</script> later.",
            Some("/pay"),
            Some("See other pay pages"),
            true,
        );
        assert!(html.contains("/assets/pay.css"));
        assert!(html.contains("Joe&#39;s &lt;Shop&gt;"));
        assert!(html.contains("Pay page paused"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("href=\"/pay\""));
        assert!(html.contains("See other pay pages"));
        assert!(html.contains("TEST MODE: play money (signet). Nothing here is real."));
        assert!(!html.to_ascii_lowercase().contains("<script"));
        assert!(!html.to_ascii_lowercase().contains("style="));

        // Unsafe action hrefs are omitted instead of rendered.
        for bad_href in [
            "https://evil.example",
            "//evil.example",
            "javascript:alert(1)",
        ] {
            let h = render_notice_html(
                None,
                None,
                "Unavailable",
                "Try again.",
                Some(bad_href),
                Some("Click"),
                false,
            );
            assert!(h.contains("Easy Bitcoin Payments"));
            assert!(
                !h.contains("<a ") && !h.contains(bad_href),
                "unsafe action_href {bad_href:?} must not render an anchor"
            );
            assert!(!h.contains("TEST MODE"));
        }
    }

    #[test]
    fn website_button_html_and_markdown_escape_and_validate() {
        let html = website_button_html(
            "https://pay.example.com/",
            "coffee",
            "  Buy   a   coffee  ",
            Some("#1A7F5A"),
        )
        .expect("valid button");
        assert!(html.contains("href=\"https://pay.example.com/pay/coffee\""));
        assert!(html.contains("data-ebp-pay=\"coffee\""));
        assert!(html.contains("background:#1a7f5a;color:#ffffff;"));
        assert!(html.contains(">Buy a coffee</a>"));
        assert!(html.contains("target=\"_blank\" rel=\"noopener noreferrer\""));
        assert!(!html.to_ascii_lowercase().contains("<script"));

        // Light accent gets dark readable text; invalid/missing accent falls back to default orange.
        let light = website_button_html("https://pay.example.com", "coffee", "", Some("#ffeeaa"))
            .expect("light accent");
        assert!(light.contains("background:#ffeeaa;color:#1d1530;"));
        assert!(light.contains(&format!(">{DEFAULT_BUTTON_LABEL}</a>")));

        let fallback = website_button_html(
            "https://pay.example.com",
            "coffee",
            "<script>alert(1)</script>",
            Some("red;background:url(evil)"),
        )
        .expect("invalid accent falls back");
        assert!(fallback.contains(&format!("background:{DEFAULT_BUTTON_ACCENT};")));
        assert!(fallback.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!fallback.to_ascii_lowercase().contains("<script"));

        // Bad bases or bad slugs return None.
        assert!(website_button_html("javascript:alert(1)", "coffee", "Pay", None).is_none());
        assert!(
            website_button_html("https://user:pw@pay.example.com", "coffee", "Pay", None).is_none()
        );
        assert!(website_button_html("https://pay.example.com", "../admin", "Pay", None).is_none());

        // Markdown escapes brackets and backslashes.
        let md = website_button_markdown("https://pay.example.com/", "coffee", "Pay [now]\\fast")
            .expect("valid markdown");
        assert_eq!(
            md,
            "[Pay \\[now\\]\\\\fast](https://pay.example.com/pay/coffee)"
        );
        assert!(website_button_markdown("javascript:alert(1)", "coffee", "Pay").is_none());
    }

    #[test]
    fn fuzz_website_button_snippets() {
        use crate::fuzz::{cases, Rng};

        let seeds: &[&[u8]] = &[
            b"<script>alert(1)</script>",
            b"\" onclick=\"alert(1)",
            b"Pay [now](https://evil.example)",
            b"#1a7f5a;position:fixed",
            b"javascript:alert(1)",
        ];
        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0xB077_0911, case);
            let mut pick = || {
                if rng.below(2) == 0 {
                    let s = seeds[rng.below(seeds.len() as u64) as usize];
                    String::from_utf8_lossy(&rng.mutate(s)).into_owned()
                } else {
                    String::from_utf8_lossy(&rng.bytes(80)).into_owned()
                }
            };
            let label = pick();
            let accent = pick();
            let cleaned = clean_button_label(&label);
            assert!(
                !cleaned.is_empty() && cleaned.chars().count() <= MAX_BUTTON_LABEL_LEN,
                "case {case}: bad cleaned label {cleaned:?}"
            );
            assert!(!cleaned.chars().any(char::is_control), "case {case}");

            let html =
                website_button_html("https://pay.example.com", "coffee", &label, Some(&accent))
                    .expect("valid base and slug always produce a button");
            let lower = html.to_ascii_lowercase();
            assert!(!lower.contains("<script"), "case {case}: {html}");
            assert!(
                html.starts_with("<a href=\"https://pay.example.com/pay/coffee\" ")
                    && html.ends_with("</a>"),
                "case {case}: {html}"
            );
            // Exactly 10 double quotes across href, target, rel, data-ebp-pay, style attributes.
            assert_eq!(
                html.bytes().filter(|&b| b == b'"').count(),
                10,
                "case {case}: attribute breakout in {html}"
            );

            let md = website_button_markdown("https://pay.example.com", "coffee", &label)
                .expect("valid base and slug always produce markdown");
            assert!(
                md.starts_with('[') && md.ends_with("](https://pay.example.com/pay/coffee)"),
                "case {case}: {md}"
            );
        }
    }

    #[test]
    fn validate_return_url_rejects_relative_whitespace_backslash_and_bad_ports() {
        for bad in [
            "/thanks",
            "https://example.com/a b",
            r"https://example.com\thanks",
            "example.com:",
            "example.com:123456",
            "example.com:80a",
            "example.com:0",
            "example.com:65536",
        ] {
            assert!(
                validate_return_url(Some(bad)).is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert_eq!(
            validate_return_url(Some("example.com:8443/ok")).unwrap(),
            Some("https://example.com:8443/ok".to_string())
        );
        assert_eq!(
            validate_return_url(Some("example.com:65535/maxport")).unwrap(),
            Some("https://example.com:65535/maxport".to_string())
        );
        assert_eq!(
            validate_return_url(Some("HTTP://example.com/ok")).unwrap(),
            Some("http://example.com/ok".to_string())
        );
        for bad in [
            "example.com:+80",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://user:pass@example.com/ok",
            "https://example.com/\n",
        ] {
            assert!(
                validate_return_url(Some(bad)).is_err(),
                "{bad:?} must be rejected"
            );
        }

        // Exact 512-byte return URL passes; 513 bytes is rejected.
        let prefix = "https://example.com/";
        let exact_512 = format!("{prefix}{}", "a".repeat(512 - prefix.len()));
        assert_eq!(exact_512.len(), 512);
        assert_eq!(
            validate_return_url(Some(&exact_512)).unwrap(),
            Some(exact_512.clone())
        );
        assert!(validate_return_url(Some(&format!("{exact_512}b"))).is_err());
        assert_eq!(OPEN_SECS, 900);
    }

    #[test]
    fn rich_validators_enforce_exact_bounds() {
        assert_eq!(validate_max_quantity(None).unwrap(), DEFAULT_MAX_QUANTITY);
        assert_eq!(validate_max_quantity(Some(1)).unwrap(), 1);
        assert_eq!(
            validate_max_quantity(Some(MAX_QUANTITY_HARD_CAP)).unwrap(),
            MAX_QUANTITY_HARD_CAP
        );
        assert!(validate_max_quantity(Some(0)).is_err());
        assert!(validate_max_quantity(Some(MAX_QUANTITY_HARD_CAP + 1)).is_err());

        assert_eq!(validate_stock_limit(None).unwrap(), None);
        assert_eq!(validate_stock_limit(Some(1)).unwrap(), Some(1));
        assert_eq!(
            validate_stock_limit(Some(MAX_STOCK_LIMIT)).unwrap(),
            Some(MAX_STOCK_LIMIT)
        );
        assert!(validate_stock_limit(Some(0)).is_err());
        assert!(validate_stock_limit(Some(-1)).is_err());
        assert!(validate_stock_limit(Some(MAX_STOCK_LIMIT + 1)).is_err());

        assert_eq!(validate_closes_at(None).unwrap(), None);
        assert_eq!(validate_closes_at(Some(1)).unwrap(), Some(1));
        assert_eq!(
            validate_closes_at(Some(MAX_CLOSES_AT)).unwrap(),
            Some(MAX_CLOSES_AT)
        );
        assert!(validate_closes_at(Some(0)).is_err());
        assert!(validate_closes_at(Some(-5)).is_err());
        assert!(validate_closes_at(Some(MAX_CLOSES_AT + 1)).is_err());

        assert_eq!(validate_sort_order(MIN_SORT_ORDER).unwrap(), MIN_SORT_ORDER);
        assert_eq!(validate_sort_order(0).unwrap(), 0);
        assert_eq!(validate_sort_order(MAX_SORT_ORDER).unwrap(), MAX_SORT_ORDER);
        assert!(validate_sort_order(MIN_SORT_ORDER - 1).is_err());
        assert!(validate_sort_order(MAX_SORT_ORDER + 1).is_err());
    }

    #[test]
    fn quantity_parsing_availability_and_exact_fiat_multiplication() {
        // Variable-price or allow_quantity=false links ignore tampered quantity inputs.
        let variable = PayLink {
            fixed_amount: None,
            allow_custom: true,
            allow_quantity: true,
            ..sample_link()
        };
        assert_eq!(parse_quantity(&variable, Some("99")).unwrap(), 1);
        assert_eq!(parse_quantity(&variable, Some("abc")).unwrap(), 1);

        let fixed_no_qty = PayLink {
            fixed_amount: Some("19.99".into()),
            allow_quantity: false,
            ..sample_link()
        };
        assert_eq!(parse_quantity(&fixed_no_qty, Some("5")).unwrap(), 1);

        // Fixed link with allow_quantity=true validates exact range and rejects non-digits.
        let fixed_qty = PayLink {
            fixed_amount: Some("19.99".into()),
            allow_quantity: true,
            max_quantity: 5,
            ..sample_link()
        };
        assert_eq!(parse_quantity(&fixed_qty, None).unwrap(), 1);
        assert_eq!(parse_quantity(&fixed_qty, Some("  ")).unwrap(), 1);
        assert_eq!(parse_quantity(&fixed_qty, Some("1")).unwrap(), 1);
        assert_eq!(parse_quantity(&fixed_qty, Some(" 5 ")).unwrap(), 5);
        for bad in ["0", "6", "-1", "+2", "1.5", "abc", "999999999999"] {
            assert!(
                parse_quantity(&fixed_qty, Some(bad)).is_err(),
                "bad quantity {bad:?} must be refused"
            );
        }

        // Corrupted max_quantity above hard cap is still clamped to MAX_QUANTITY_HARD_CAP.
        let over_cap = PayLink {
            max_quantity: 999,
            ..fixed_qty.clone()
        };
        assert_eq!(
            parse_quantity(&over_cap, Some("50")).unwrap(),
            MAX_QUANTITY_HARD_CAP
        );
        assert!(parse_quantity(&over_cap, Some("51")).is_err());

        // parse_metadata_quantity safely defaults to 1 on missing/malformed/out-of-range values.
        assert_eq!(parse_metadata_quantity(""), 1);
        assert_eq!(parse_metadata_quantity("{}"), 1);
        assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":0}"#), 1);
        assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":51}"#), 1);
        assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":"3"}"#), 1);
        assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":1}"#), 1);
        assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":3}"#), 3);
        assert_eq!(parse_metadata_quantity(r#"{"pay_link_qty":50}"#), 50);

        // Exact minor-unit fiat multiplication eliminates IEEE-754 drift.
        assert_eq!(multiply_fiat_amount("USD", "19.99", 3).unwrap().0, "59.97");
        assert_eq!(multiply_fiat_amount("USD", "0.1", 3).unwrap().0, "0.30");
        assert_eq!(multiply_fiat_amount("EUR", "12", 4).unwrap().0, "48.00");
        assert_eq!(
            multiply_fiat_amount("JPY", "500", 3).unwrap(),
            ("1500".into(), 1500.0)
        );
        for (curr, amt, qty) in [
            ("USD", "10", 0),
            ("USD", "10", MAX_QUANTITY_HARD_CAP + 1),
            ("USD", "-0.50", 2),
            ("USD", "0.00", 2),
            ("USD", "1.234", 2),
            ("USD", "1.2.3", 2),
            ("USD", "9999999999999.00", 2),
            ("JPY", "10.5", 2),
            ("JPY", "-100", 2),
            ("JPY", "0", 2),
            ("JPY", "900000000000001", 1),
        ] {
            assert!(
                multiply_fiat_amount(curr, amt, qty).is_err(),
                "multiply_fiat_amount({curr}, {amt}, {qty}) must fail"
            );
        }

        // resolve_charge_with_qty multiplies fiat and sats cleanly and enforces ceiling.
        let r = resolve_charge_with_qty(
            &fixed_qty,
            None,
            None,
            Some("3"),
            Some(&usd_quote()),
            10_000_000,
        )
        .unwrap();
        assert_eq!(r.quantity, 3);
        assert_eq!(r.fiat_amount.as_deref(), Some("59.97"));
        assert_eq!(r.amount_sats, 59_970);

        let sats_qty = PayLink {
            currency: "SATS".into(),
            fixed_amount: Some("5000".into()),
            allow_quantity: true,
            max_quantity: 5,
            max_sats: Some(15_000),
            ..sample_link()
        };
        let rs =
            resolve_charge_with_qty(&sats_qty, None, None, Some("3"), None, 10_000_000).unwrap();
        assert_eq!(rs.quantity, 3);
        assert_eq!(rs.amount_sats, 15_000);
        // 4 * 5000 = 20,000 exceeds link.max_sats (15,000).
        assert!(
            resolve_charge_with_qty(&sats_qty, None, None, Some("4"), None, 10_000_000).is_err()
        );

        // Availability, remaining_stock, is_oversold, and effective_max_quantity boundaries.
        let mut stock_link = PayLink {
            fixed_amount: Some("10".into()),
            allow_quantity: true,
            max_quantity: 5,
            stock_limit: Some(3),
            sold_count: 1,
            closes_at: Some(2_000),
            ..sample_link()
        };
        assert!(!stock_link.is_oversold());
        assert_eq!(stock_link.remaining_stock(), Some(2));
        assert_eq!(
            availability(&stock_link, 1_999),
            LinkAvailability::Available { remaining: Some(2) }
        );
        assert_eq!(availability(&stock_link, 2_000), LinkAvailability::Closed);
        assert_eq!(check_availability(&stock_link, 2, 1_999), Ok(()));
        assert_eq!(
            check_availability(&stock_link, 3, 1_999),
            Err(AvailabilityError::InsufficientStock { remaining: 2 })
        );
        assert!(AvailabilityError::InsufficientStock { remaining: 2 }
            .message()
            .contains("Only 2 left"));
        assert!(AvailabilityError::InsufficientStock { remaining: 1 }
            .message()
            .contains("Only 1 left"));
        assert_eq!(
            check_availability(&stock_link, 1, 2_000),
            Err(AvailabilityError::Closed)
        );
        assert!(AvailabilityError::Closed.message().contains("closed"));
        assert_eq!(effective_max_quantity(&stock_link, Some(2)), 2);
        assert_eq!(effective_max_quantity(&stock_link, Some(10)), 5);
        assert_eq!(effective_max_quantity(&stock_link, None), 5);

        stock_link.sold_count = 3;
        assert!(!stock_link.is_oversold());
        assert_eq!(stock_link.remaining_stock(), Some(0));
        assert_eq!(availability(&stock_link, 1_500), LinkAvailability::SoldOut);
        assert_eq!(
            check_availability(&stock_link, 1, 1_500),
            Err(AvailabilityError::SoldOut)
        );
        assert!(AvailabilityError::SoldOut.message().contains("sold out"));

        stock_link.sold_count = 4;
        assert!(stock_link.is_oversold());
        assert_eq!(stock_link.remaining_stock(), Some(0));
        assert_eq!(availability(&stock_link, 1_500), LinkAvailability::SoldOut);
    }

    #[test]
    fn fuzz_multiply_fiat_amount_exactness() {
        use crate::fuzz::{cases, Rng};

        for case in 0..cases(400) {
            let mut rng = Rng::for_case(0xF1A7_0025, case);
            let dollars = rng.below(50_000) as i128;
            let cents = rng.below(100) as i128;
            if dollars == 0 && cents == 0 {
                continue;
            }
            let qty = (rng.below(u64::from(MAX_QUANTITY_HARD_CAP)) as u32) + 1;
            let unit_str = format!("{dollars}.{cents:02}");
            let (out_str, out_val) = multiply_fiat_amount("USD", &unit_str, qty).unwrap();
            let expected_minor = (dollars * 100 + cents) * i128::from(qty);
            let expected_str = format!("{}.{:02}", expected_minor / 100, expected_minor % 100);
            assert_eq!(out_str, expected_str, "case {case}: {unit_str} * {qty}");
            assert!(
                (out_val - (expected_minor as f64) / 100.0).abs() < 1e-9,
                "case {case}: float mismatch"
            );
        }
    }

    #[test]
    fn render_rich_states_quantity_sold_out_closed_and_directory() {
        let mut link = PayLink {
            slug: "zines".into(),
            title: "Bitcoin Zine".into(),
            currency: "USD".into(),
            fixed_amount: Some("12".into()),
            allow_quantity: true,
            max_quantity: 5,
            stock_limit: Some(3),
            sold_count: 1,
            closes_at: Some(2_000),
            ..sample_link()
        };
        let pow = crate::pow::issue("zines", 1_500);

        // Available with 2 left: quantity select capped at 2 (not 5), shows "2 left".
        let html = render_link_html_with_opts(
            "Zine Press",
            None,
            &link,
            RenderLinkOpts {
                now: Some(1_500),
                ..Default::default()
            },
        );
        assert!(html.contains("<select id=\"quantity\" name=\"quantity\">"));
        assert!(html.contains("<option value=\"1\">1</option>"));
        assert!(html.contains("<option value=\"2\">2</option>"));
        assert!(!html.contains("<option value=\"3\">3</option>"));
        assert!(html.contains("2 left"));
        assert!(!html.contains("<style>"));
        assert!(!html.contains("style=\""));

        // Only 1 left shows singular wording.
        link.sold_count = 2;
        let html_one = render_link_html_with_opts(
            "Zine Press",
            None,
            &link,
            RenderLinkOpts {
                now: Some(1_500),
                ..Default::default()
            },
        );
        assert!(html_one.contains("Only 1 left"));
        assert!(!html_one.contains("<option value=\"2\">2</option>"));

        // Sold out suppresses form and PoW script.
        link.sold_count = 3;
        let html_sold = render_link_html_with_opts(
            "Zine Press",
            None,
            &link,
            RenderLinkOpts {
                pow: Some(&pow),
                now: Some(1_500),
                ..Default::default()
            },
        );
        assert!(html_sold.contains("Sold out."));
        assert!(!html_sold.contains("<form"));
        assert!(!html_sold.contains("pay-pow.js"));

        // Directory shows Sold out pill for sold-out link.
        let dir = render_directory_html("Zine Press", None, &[link.clone()], false);
        assert!(dir.contains("<span class=\"pill pill-sold\">Sold out</span>"));

        // Closed state suppresses form and PoW script even if stock remains.
        link.sold_count = 0;
        let html_closed = render_link_html_with_opts(
            "Zine Press",
            None,
            &link,
            RenderLinkOpts {
                pow: Some(&pow),
                now: Some(2_000),
                ..Default::default()
            },
        );
        assert!(html_closed.contains("closed and no longer accepting payments"));
        assert!(!html_closed.contains("<form"));
        assert!(!html_closed.contains("pay-pow.js"));
        assert!(!html_closed.contains("pay-qty.js"));
    }

    #[tokio::test]
    async fn rich_pay_links_db_update_directory_and_atomic_sales() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Micro Store", None)?;
            let first = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "shirt".into(),
                    title: "Shirt".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("25".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(4),
                    stock_limit: Some(5),
                    closes_at: Some(2_000_000_000),
                    show_in_directory: true,
                    hide_when_sold_out: true,
                    sort_order: 20,
                    ..Default::default()
                },
                1_700_000_001,
            )?;
            let featured = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "sticker".into(),
                    title: "Sticker".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("2000".into()),
                    allow_custom: false,
                    sort_order: -5,
                    ..Default::default()
                },
                1_700_000_002,
            )?;
            let unlisted = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "vip-link".into(),
                    title: "VIP".into(),
                    currency: "USD".into(),
                    allow_custom: true,
                    show_in_directory: false,
                    sort_order: -10,
                    ..Default::default()
                },
                1_700_000_003,
            )?;

            // Public directory excludes show_in_directory=false and sorts by sort_order ASC.
            let pub_list = list_active_public(conn, &s.id)?;
            assert_eq!(pub_list.len(), 2);
            assert_eq!(pub_list[0].slug, "sticker");
            assert_eq!(pub_list[1].slug, "shirt");

            // Admin list includes all 3, sorted by sort_order ASC, created_at DESC.
            let all = list(conn, &s.id)?;
            assert_eq!(all.len(), 3);
            assert_eq!(all[0].slug, "vip-link");
            assert_eq!(all[1].slug, "sticker");
            assert_eq!(all[2].slug, "shirt");

            // Record paid sales atomically and verify stock / oversold detection.
            let meta_q3 = format!(r#"{{"pay_link_id":"{}","pay_link_qty":3}}"#, first.id);
            // Cross-store sale does not affect another store's link.
            assert!(!record_paid_sale(
                conn,
                "st_other",
                &meta_q3,
                1_700_000_009
            )?);
            assert_eq!(get_by_id(conn, &s.id, &first.id)?.unwrap().sold_count, 0);

            assert!(!record_paid_sale(conn, &s.id, &meta_q3, 1_700_000_010)?);
            let after3 = get_by_id(conn, &s.id, &first.id)?.unwrap();
            assert_eq!(after3.sold_count, 3);
            assert!(!after3.is_oversold());
            assert_eq!(after3.remaining_stock(), Some(2));
            assert_eq!(count_oversold(conn, &s.id)?, 0);
            assert!(!is_oversold_by_id(conn, &s.id, &first.id)?);

            // Reaching exact limit (3 + 2 = 5) is sold out, NOT oversold; hide_when_sold_out hides it from /pay.
            let meta_q2 = format!(r#"{{"pay_link_id":"{}","pay_link_qty":2}}"#, first.id);
            assert!(!record_paid_sale(conn, &s.id, &meta_q2, 1_700_000_011)?);
            let after5 = get_by_id(conn, &s.id, &first.id)?.unwrap();
            assert_eq!(after5.sold_count, 5);
            assert!(!after5.is_oversold());
            assert_eq!(list_active_public(conn, &s.id)?.len(), 1);
            assert!(has_any_active_public(conn, &s.id)?);

            // Simultaneous extra unit (5 + 1 = 6 > 5) returns oversold=true.
            let meta_q1 = format!(r#"{{"pay_link_id":"{}","pay_link_qty":1}}"#, first.id);
            assert!(record_paid_sale(conn, &s.id, &meta_q1, 1_700_000_012)?);
            let after6 = get_by_id(conn, &s.id, &first.id)?.unwrap();
            assert_eq!(after6.sold_count, 6);
            assert!(after6.is_oversold());
            assert_eq!(count_oversold(conn, &s.id)?, 1);
            assert!(is_oversold_by_id(conn, &s.id, &first.id)?);

            // Lowering stock_limit to a NEW cap below sold_count=6 is rejected,
            // while keeping the unchanged oversold cap (5) on an unrelated title edit succeeds.
            assert!(update(
                conn,
                &s.id,
                &first.id,
                UpdatePayLink {
                    stock_limit: Some(Some(4)),
                    ..Default::default()
                },
                1_700_000_015,
            )
            .is_err());
            let still_oversold = update(
                conn,
                &s.id,
                &first.id,
                UpdatePayLink {
                    title: Some("Shirt (Temp)".into()),
                    stock_limit: Some(Some(5)),
                    ..Default::default()
                },
                1_700_000_016,
            )?
            .unwrap();
            assert_eq!(still_oversold.title, "Shirt (Temp)");
            assert_eq!(still_oversold.stock_limit, Some(5));

            // Missing or deleted link IDs are harmless no-ops.
            assert!(!record_paid_sale(conn, &s.id, "{}", 1_700_000_013)?);
            assert!(!record_paid_sale(
                conn,
                &s.id,
                r#"{"pay_link_id":"pl_deleted","pay_link_qty":2}"#,
                1_700_000_013
            )?);

            // Owner PATCH restocks (raises stock_limit to 10), clears closes_at, and preserves sold_count=6.
            let restocked = update(
                conn,
                &s.id,
                &first.id,
                UpdatePayLink {
                    title: Some("Shirt (Restocked)".into()),
                    stock_limit: Some(Some(10)),
                    closes_at: Some(None),
                    sort_order: Some(-20),
                    ..Default::default()
                },
                1_700_000_020,
            )?
            .unwrap();
            assert_eq!(restocked.title, "Shirt (Restocked)");
            assert_eq!(restocked.stock_limit, Some(10));
            assert_eq!(restocked.sold_count, 6);
            assert!(!restocked.is_oversold());
            assert_eq!(restocked.remaining_stock(), Some(4));
            assert_eq!(restocked.closes_at, None);
            assert_eq!(restocked.sort_order, -20);

            // Now shirt reappears in /pay AND sorts ahead of sticker!
            let pub_after = list_active_public(conn, &s.id)?;
            assert_eq!(pub_after.len(), 2);
            assert_eq!(pub_after[0].slug, "shirt");
            assert_eq!(pub_after[1].slug, "sticker");

            // Enabling allow_quantity on a variable-price link via update is rejected.
            assert!(update(
                conn,
                &s.id,
                &unlisted.id,
                UpdatePayLink {
                    allow_quantity: Some(true),
                    ..Default::default()
                },
                1_700_000_021
            )
            .is_err());

            // Editing fixed_amount updates a fixed-price/store link's price while preserving sold_count and currency,
            // rejects empty/invalid/out-of-bounds values, and rejects variable-price links.
            let repriced = update(
                conn,
                &s.id,
                &first.id,
                UpdatePayLink {
                    fixed_amount: Some("19.50".into()),
                    ..Default::default()
                },
                1_700_000_023,
            )?
            .unwrap();
            assert_eq!(repriced.fixed_amount.as_deref(), Some("19.50"));
            assert_eq!(repriced.sold_count, 6);
            assert_eq!(repriced.currency, first.currency);
            // Omitting fixed_amount keeps the updated price intact.
            let kept_price = update(
                conn,
                &s.id,
                &first.id,
                UpdatePayLink {
                    description: Some("Updated copy".into()),
                    ..Default::default()
                },
                1_700_000_024,
            )?
            .unwrap();
            assert_eq!(kept_price.fixed_amount.as_deref(), Some("19.50"));
            // Empty or comma-containing or zero price is rejected.
            for bad_price in ["", "   ", "0", "-5", "1,500", "abc"] {
                assert!(
                    update(
                        conn,
                        &s.id,
                        &first.id,
                        UpdatePayLink {
                            fixed_amount: Some(bad_price.into()),
                            ..Default::default()
                        },
                        1_700_000_025,
                    )
                    .is_err(),
                    "bad price {bad_price:?} must be rejected"
                );
            }
            // Variable-price link refuses fixed_amount edit.
            assert!(update(
                conn,
                &s.id,
                &unlisted.id,
                UpdatePayLink {
                    fixed_amount: Some("10".into()),
                    ..Default::default()
                },
                1_700_000_025,
            )
            .is_err());
            // SATS fixed-price link enforces min_sats and max_sats bounds on price edits.
            let sats_item = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "sats-sticker".into(),
                    title: "Sats Sticker".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("5000".into()),
                    min_sats: Some(2_000),
                    max_sats: Some(50_000),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                1_700_000_026,
            )?;
            let sats_repriced = update(
                conn,
                &s.id,
                &sats_item.id,
                UpdatePayLink {
                    fixed_amount: Some("12000".into()),
                    ..Default::default()
                },
                1_700_000_027,
            )?
            .unwrap();
            assert_eq!(sats_repriced.fixed_amount.as_deref(), Some("12000"));
            assert!(update(
                conn,
                &s.id,
                &sats_item.id,
                UpdatePayLink {
                    fixed_amount: Some("1500".into()),
                    ..Default::default()
                },
                1_700_000_028,
            )
            .is_err());
            assert!(update(
                conn,
                &s.id,
                &sats_item.id,
                UpdatePayLink {
                    fixed_amount: Some("60000".into()),
                    ..Default::default()
                },
                1_700_000_029,
            )
            .is_err());

            // Empty title via update is rejected; unknown link ID returns None.
            assert!(update(
                conn,
                &s.id,
                &featured.id,
                UpdatePayLink {
                    title: Some("   ".into()),
                    ..Default::default()
                },
                1_700_000_022
            )
            .is_err());
            assert!(update(
                conn,
                &s.id,
                "pl_missing",
                UpdatePayLink::default(),
                1_700_000_022
            )?
            .is_none());
            Ok(())
        })
        .await
        .unwrap();
    }

    const TEST_PNG_1X1: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D', b'A',
        b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4,
        0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn sanitize_item_image_enforces_250kb_and_strips_trailing_bytes() {
        // Valid 1x1 PNG with trailing polyglot garbage passes and strips trailing bytes.
        let mut with_tail = TEST_PNG_1X1.to_vec();
        with_tail.extend_from_slice(b"<script>alert(1)</script>");
        let img = sanitize_item_image(&with_tail).unwrap();
        assert_eq!(img.mime, "image/png");
        assert_eq!(img.bytes, TEST_PNG_1X1);
        assert_eq!(img.version.len(), 12);
        assert!(img
            .version
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));

        // Empty, SVG, damaged bytes, and >250 KB are all refused.
        assert!(sanitize_item_image(b"").is_err());
        assert!(sanitize_item_image(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
        assert!(sanitize_item_image(&TEST_PNG_1X1[..20]).is_err());
        let mut oversized = TEST_PNG_1X1.to_vec();
        oversized.resize(MAX_IMAGE_BYTES + 1, 0);
        assert!(sanitize_item_image(&oversized).is_err());
    }

    #[tokio::test]
    async fn item_image_db_crud_active_gate_and_cascade_delete() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Photo Shop", None)?;
            let (other, _, _) = store::create(conn, "Other Shop", None)?;
            let link = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "mug".into(),
                    title: "Coffee Mug".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("18".into()),
                    allow_custom: false,
                    ..Default::default()
                },
                1_700_000_000,
            )?;
            assert!(link.image_version.is_none());
            assert!(get_image_by_slug(conn, "mug")?.is_none());

            // Cross-store set_image returns None.
            assert!(set_image(conn, &other.id, &link.id, TEST_PNG_1X1, 1_700_000_001)?.is_none());

            // Upload image populates image_version and serves via get_image_by_slug.
            let updated = set_image(conn, &s.id, &link.id, TEST_PNG_1X1, 1_700_000_002)?.unwrap();
            let ver = updated.image_version.clone().expect("version set");
            let img = get_image_by_slug(conn, "mug")?.expect("image stored");
            assert_eq!(img.mime, "image/png");
            assert_eq!(img.bytes, TEST_PNG_1X1);
            assert_eq!(img.version, ver);

            // Pausing the link hides its public image; resuming brings it back.
            assert!(set_active(conn, &s.id, &link.id, false, 1_700_000_003)?);
            assert!(get_image_by_slug(conn, "mug")?.is_none());
            assert!(set_active(conn, &s.id, &link.id, true, 1_700_000_004)?);
            assert!(get_image_by_slug(conn, "mug")?.is_some());

            // Delete image clears version and BLOB.
            let cleared = delete_image(conn, &s.id, &link.id, 1_700_000_005)?.unwrap();
            assert!(cleared.image_version.is_none());
            assert!(get_image_by_slug(conn, "mug")?.is_none());

            // Re-upload then delete link: ON DELETE CASCADE removes image row.
            assert!(set_image(conn, &s.id, &link.id, TEST_PNG_1X1, 1_700_000_006)?.is_some());
            assert!(delete(conn, &s.id, &link.id)?);
            let remaining: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pay_link_images WHERE link_id = ?1",
                params![link.id],
                |r| r.get(0),
            )?;
            assert_eq!(remaining, 0);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn render_hero_photo_live_qty_script_and_storefront_catalog_grid() {
        let mut mug = PayLink {
            slug: "mug".into(),
            title: "Bitcoin Mug".into(),
            description: "Ceramic 12oz".into(),
            currency: "USD".into(),
            fixed_amount: Some("15.50".into()),
            allow_quantity: true,
            max_quantity: 5,
            stock_limit: Some(4),
            sold_count: 1,
            image_version: Some("0123456789ab".into()),
            ..sample_link()
        };
        let html = render_link_html_with_opts(
            "Shop",
            None,
            &mug,
            RenderLinkOpts {
                now: Some(1_700_000_000),
                ..Default::default()
            },
        );
        assert!(html
            .contains("<img class=\"item-hero\" src=\"/pay/mug/image?v=0123456789ab\" alt=\"\">"));
        assert!(html.contains("data-unit=\"15.50\" data-currency=\"USD\""));
        assert!(html.contains("id=\"qty-total\""));
        assert!(html.contains("id=\"pay-submit-btn\""));
        let qty_script = format!(
            "<script src=\"/assets/pay-qty.js?v={}\" defer></script>",
            crate::routes::page_assets::pay_qty_js_etag_hex()
        );
        assert!(html.contains(&qty_script));
        assert!(!html.contains("style=\""));
        assert!(!html.contains("<style>"));

        // Non-quantity fixed link does not load pay-qty.js.
        mug.allow_quantity = false;
        let no_qty_html = render_link_html("Shop", None, &mug, false, false, None);
        assert!(!no_qty_html.contains("pay-qty.js"));

        // Storefront grid renders cards, lazy image, price pill, stock pill, and closed pill.
        let closed = PayLink {
            slug: "early-bird".into(),
            title: "Early Bird".into(),
            currency: "SATS".into(),
            fixed_amount: Some("5000".into()),
            closes_at: Some(1_600_000_000),
            image_version: Some("not-valid-hex!".into()),
            ..sample_link()
        };
        let dir = render_directory_html_at(
            "Shop",
            Some("/brand/logo?v=abc123"),
            &[mug.clone(), closed],
            false,
            Some(1_700_000_000),
        );
        assert!(dir.contains("<main class=\"store-main\">"));
        assert!(dir.contains("<div class=\"catalog-grid\">"));
        assert!(dir.contains("<a class=\"catalog-card\" href=\"/pay/mug\">"));
        assert!(dir.contains("<img class=\"card-img\" src=\"/pay/mug/image?v=0123456789ab\" alt=\"\" loading=\"lazy\">"));
        assert!(dir.contains("<span class=\"pill pill-stock\">3 left</span>"));
        assert!(dir.contains("<span class=\"pill pill-muted\">Closed</span>"));
        // Invalid image_version must be ignored (no broken/unsafe <img> rendered).
        assert!(!dir.contains("early-bird/image"));
        assert!(!dir.contains("style=\""));
        assert!(!dir.contains("<script"));
    }

    #[test]
    fn fuzz_render_rich_image_and_directory_xss() {
        use crate::fuzz::{cases, Rng};

        let expected_qty_script = format!(
            "<script src=\"/assets/pay-qty.js?v={}\" defer></script>",
            crate::routes::page_assets::pay_qty_js_etag_hex()
        );
        let payloads = [
            "\" onerror=\"alert(1)",
            "javascript:alert(1)",
            "<script>alert(1)</script>",
            "abc123\" onclick=\"x",
            "0123456789abcdef",
            "../brand/logo",
            "ABC123",
            "",
        ];
        for case in 0..cases(200) {
            let mut rng = Rng::for_case(0x1EA6_E550, case);
            let evil_ver = if rng.below(2) == 0 {
                payloads[rng.below(payloads.len() as u64) as usize].to_string()
            } else {
                String::from_utf8_lossy(&rng.bytes(28)).into_owned()
            };
            let evil_title = String::from_utf8_lossy(&rng.bytes(40)).into_owned();
            let evil_desc = String::from_utf8_lossy(&rng.bytes(60)).into_owned();
            let link = PayLink {
                slug: "coffee-mug".into(),
                title: evil_title,
                description: evil_desc,
                currency: "USD".into(),
                fixed_amount: Some("9.99".into()),
                allow_quantity: true,
                stock_limit: Some(5),
                sold_count: (rng.below(7) as i64),
                image_version: Some(evil_ver),
                ..sample_link()
            };
            let page = render_link_html_with_opts(
                "<img src=x onerror=1>",
                Some("/brand/logo?v=1"),
                &link,
                RenderLinkOpts {
                    now: Some(1_700_000_000),
                    ..Default::default()
                },
            );
            let dir = render_directory_html_at(
                "<img src=x onerror=1>",
                Some("/brand/logo?v=1"),
                &[link],
                false,
                Some(1_700_000_000),
            );
            for (kind, doc) in [("page", page), ("dir", dir)] {
                let lower = doc.to_ascii_lowercase();
                assert!(
                    !lower.contains("<style>"),
                    "{kind} case {case}: inline style"
                );
                assert!(
                    !lower.contains("style=\""),
                    "{kind} case {case}: style attr"
                );
                assert!(
                    !lower.contains("src=\"javascript:"),
                    "{kind} case {case}: javascript: img src"
                );
                // No unescaped <script tags except our own /assets/pay-qty.js on fixed+qty pages.
                for (idx, _) in lower.match_indices("<script") {
                    let tail = &doc[idx..];
                    assert!(
                        kind == "page" && tail.starts_with(&expected_qty_script),
                        "{kind} case {case}: unexpected <script tag: {tail:?}"
                    );
                }
                // Every <img tag must come exclusively from our safe logo, item-hero, or card-img templates.
                for (idx, _) in lower.match_indices("<img") {
                    let tail = &doc[idx..];
                    let end = tail.find('>').expect("img tag must close");
                    let tag = &tail[..=end];
                    let quotes = tag.bytes().filter(|&b| b == b'"').count();
                    let ok_logo = tag.starts_with("<img class=\"logo\" src=\"/brand/logo")
                        && tag.ends_with("\" alt=\"\">")
                        && quotes == 6;
                    let ok_hero = tag
                        .starts_with("<img class=\"item-hero\" src=\"/pay/coffee-mug/image?v=")
                        && tag.ends_with("\" alt=\"\">")
                        && quotes == 6;
                    let ok_card = tag
                        .starts_with("<img class=\"card-img\" src=\"/pay/coffee-mug/image?v=")
                        && tag.ends_with("\" alt=\"\" loading=\"lazy\">")
                        && quotes == 8;
                    assert!(
                        ok_logo || ok_hero || ok_card,
                        "{kind} case {case}: unexpected <img>: {tag:?}"
                    );
                }
            }
        }
    }

    fn png_of_exact_size(total_len: usize) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc: u32 = 0xFFFF_FFFF;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }
        // 8 (sig) + 25 (IHDR) + 12 (IDAT framing) + 12 (IEND) = 57 bytes overhead.
        assert!(total_len >= 57);
        let idat_len = total_len - 57;
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&TEST_PNG_1X1[..33]); // signature + IHDR
        out.extend_from_slice(&(idat_len as u32).to_be_bytes());
        let idat_start = out.len();
        out.extend_from_slice(b"IDAT");
        out.resize(out.len() + idat_len, 0u8);
        let crc = crc32(&out[idat_start..]);
        out.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&TEST_PNG_1X1[TEST_PNG_1X1.len() - 12..]); // IEND
        assert_eq!(out.len(), total_len);
        out
    }

    #[tokio::test]
    async fn image_boundaries_tamper_guards_and_admin_image_queries() {
        assert_eq!(MAX_IMAGE_BYTES, 250 * 1024);

        // Exact MAX_IMAGE_BYTES valid PNG succeeds; MAX_IMAGE_BYTES + 1 fails.
        let exact = png_of_exact_size(MAX_IMAGE_BYTES);
        let img_exact = sanitize_item_image(&exact).unwrap();
        assert_eq!(img_exact.mime, "image/png");
        assert_eq!(img_exact.bytes.len(), MAX_IMAGE_BYTES);

        let over = png_of_exact_size(MAX_IMAGE_BYTES + 1);
        assert!(sanitize_item_image(&over).is_err());

        let db = Db::open(":memory:").unwrap();
        db.call(move |conn| {
            let (s, _, _) = store::create(conn, "Boundary Shop", None)?;
            let (other, _, _) = store::create(conn, "Other Shop", None)?;
            let link = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "exact-img".into(),
                    title: "Exact Img".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("5".into()),
                    allow_custom: false,
                    ..Default::default()
                },
                1_700_000_000,
            )?;
            let no_img = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "no-img".into(),
                    title: "No Img".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("5".into()),
                    allow_custom: false,
                    ..Default::default()
                },
                1_700_000_001,
            )?;

            // store_sanitized_image rejects empty, oversized, and mismatched-mime images.
            let empty_img = PayLinkImage {
                mime: "image/png",
                bytes: vec![],
                version: "000000000000".into(),
            };
            assert!(
                store_sanitized_image(conn, &s.id, &link.id, &empty_img, 1_700_000_002).is_err()
            );
            let over_img = PayLinkImage {
                mime: "image/png",
                bytes: over.clone(),
                version: "000000000000".into(),
            };
            assert!(
                store_sanitized_image(conn, &s.id, &link.id, &over_img, 1_700_000_002).is_err()
            );
            let wrong_mime = PayLinkImage {
                mime: "image/jpeg",
                bytes: TEST_PNG_1X1.to_vec(),
                version: "000000000000".into(),
            };
            assert!(
                store_sanitized_image(conn, &s.id, &link.id, &wrong_mime, 1_700_000_002).is_err()
            );

            // Exact MAX_IMAGE_BYTES stores cleanly and reads back via both public and admin queries.
            let saved = store_sanitized_image(conn, &s.id, &link.id, &img_exact, 1_700_000_003)?
                .expect("stored");
            assert_eq!(
                saved.image_version.as_deref(),
                Some(img_exact.version.as_str())
            );
            assert_eq!(
                get_image_by_slug(conn, "exact-img")?.unwrap().bytes.len(),
                MAX_IMAGE_BYTES
            );
            assert_eq!(
                get_image_by_id(conn, &s.id, &link.id)?.unwrap().bytes.len(),
                MAX_IMAGE_BYTES
            );
            assert!(get_image_by_id(conn, &other.id, &link.id)?.is_none());
            assert!(get_image_by_id(conn, &s.id, &no_img.id)?.is_none());

            // Active photo slug list includes only active links with photos.
            let slugs = list_active_photo_slugs(conn)?;
            assert!(slugs.contains("exact-img"));
            assert!(!slugs.contains("no-img"));

            // Pausing hides from public slug query & active photo slug list, but admin get_image_by_id still serves it.
            assert!(set_active(conn, &s.id, &link.id, false, 1_700_000_004)?);
            assert!(get_image_by_slug(conn, "exact-img")?.is_none());
            assert!(!list_active_photo_slugs(conn)?.contains("exact-img"));
            assert!(get_image_by_id(conn, &s.id, &link.id)?.is_some());
            assert!(set_active(conn, &s.id, &link.id, true, 1_700_000_005)?);

            // Direct SQLite tampering (empty, >MAX_IMAGE_BYTES, or invalid magic bytes) fails closed to None.
            conn.execute(
                "UPDATE pay_link_images SET bytes = ?1 WHERE link_id = ?2",
                params![Vec::<u8>::new(), link.id],
            )?;
            assert!(get_image_by_slug(conn, "exact-img")?.is_none());
            assert!(get_image_by_id(conn, &s.id, &link.id)?.is_none());

            conn.execute(
                "UPDATE pay_link_images SET bytes = ?1 WHERE link_id = ?2",
                params![over, link.id],
            )?;
            assert!(get_image_by_slug(conn, "exact-img")?.is_none());
            assert!(get_image_by_id(conn, &s.id, &link.id)?.is_none());

            conn.execute(
                "UPDATE pay_link_images SET bytes = ?1 WHERE link_id = ?2",
                params![b"<svg></svg>".as_slice(), link.id],
            )?;
            assert!(get_image_by_slug(conn, "exact-img")?.is_none());
            assert!(get_image_by_id(conn, &s.id, &link.id)?.is_none());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rich_pay_pages_hardening_and_mutant_boundaries() {
        // effective_max_quantity returns 0 when remaining stock is 0 or negative.
        let mut stock_link = sample_link();
        stock_link.max_quantity = 5;
        assert_eq!(effective_max_quantity(&stock_link, Some(0)), 0);
        assert_eq!(effective_max_quantity(&stock_link, Some(-2)), 0);
        assert_eq!(effective_max_quantity(&stock_link, Some(1)), 1);

        // multiply_fiat_amount boundary checks: qty 0, > hard cap, exact MAX_SCALED_FIAT_MINOR, overflow.
        assert!(multiply_fiat_amount("USD", "10.00", 0).is_err());
        assert!(multiply_fiat_amount("USD", "10.00", MAX_QUANTITY_HARD_CAP + 1).is_err());
        assert_eq!(
            multiply_fiat_amount("JPY", "900000000000000", 1).unwrap().0,
            "900000000000000"
        );
        assert!(multiply_fiat_amount("JPY", "900000000000001", 1).is_err());
        assert_eq!(
            multiply_fiat_amount("USD", "9000000000000.00", 1)
                .unwrap()
                .0,
            "9000000000000.00"
        );
        assert!(multiply_fiat_amount("USD", "9000000000000.01", 1).is_err());
        assert_eq!(multiply_fiat_amount("USD", "1.5", 3).unwrap().0, "4.50");

        // JPY leading-zero normalization in format_fiat_amount.
        assert_eq!(format_fiat_amount("JPY", "00500"), "500");
        assert_eq!(format_fiat_amount("JPY", "000"), "0");

        // Single-item directory uses compact <main>, 2+ items uses <main class="store-main">.
        let one = PayLink {
            slug: "one".into(),
            title: "One".into(),
            currency: "USD".into(),
            fixed_amount: Some("5".into()),
            ..sample_link()
        };
        let dir_one =
            render_directory_html_at("Shop", None, std::slice::from_ref(&one), false, Some(100));
        assert!(dir_one.contains("<main>\n"));
        assert!(!dir_one.contains("store-main"));
        let dir_two = render_directory_html_at("Shop", None, &[one.clone(), one], false, Some(100));
        assert!(dir_two.contains("<main class=\"store-main\">"));

        // Paused link with PoW + quantity suppresses both pay-pow.js and pay-qty.js.
        let fixed_qty = PayLink {
            slug: "paused-qty".into(),
            title: "Paused Qty".into(),
            currency: "USD".into(),
            fixed_amount: Some("10".into()),
            allow_quantity: true,
            ..sample_link()
        };
        let pow = crate::pow::issue("paused-qty", 1_700_000_000);
        let paused_html = render_link_html_with_opts(
            "Shop",
            None,
            &fixed_qty,
            RenderLinkOpts {
                paused: true,
                pow: Some(&pow),
                now: Some(1_700_000_000),
                ..Default::default()
            },
        );
        assert!(!paused_html.contains("pay-pow.js"));
        assert!(!paused_html.contains("pay-qty.js"));

        // Variable-price link with stock_limit renders stock-note.
        let var_stock = PayLink {
            slug: "tip-jar".into(),
            title: "Tip Jar".into(),
            currency: "USD".into(),
            fixed_amount: None,
            allow_custom: true,
            stock_limit: Some(5),
            sold_count: 2,
            ..sample_link()
        };
        let var_html = render_link_html_with_opts(
            "Shop",
            None,
            &var_stock,
            RenderLinkOpts {
                now: Some(1_700_000_000),
                ..Default::default()
            },
        );
        assert!(var_html.contains("<div class=\"stock-note\">3 left</div>"));

        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Hardening Shop", None)?;
            // create rejects allow_quantity=true without fixed_amount.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "bad-qty".into(),
                    title: "Bad Qty".into(),
                    currency: "USD".into(),
                    fixed_amount: None,
                    allow_custom: true,
                    allow_quantity: true,
                    ..Default::default()
                },
                1_700_000_000,
            )
            .is_err());

            // create rejects astronomical fiat amount above MAX_SCALED_FIAT_MINOR.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "huge-fiat".into(),
                    title: "Huge".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("9999999999999.00".into()),
                    allow_custom: false,
                    ..Default::default()
                },
                1_700_000_000,
            )
            .is_err());

            // Round-trip row_to_link booleans (show_in_directory=false, hide_when_sold_out=true).
            let fixed = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "toggle-qty".into(),
                    title: "Toggle Qty".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("12.00".into()),
                    allow_custom: false,
                    allow_quantity: false,
                    show_in_directory: false,
                    hide_when_sold_out: true,
                    ..Default::default()
                },
                1_700_000_000,
            )?;
            let loaded = get_by_id(conn, &s.id, &fixed.id)?.unwrap();
            assert!(!loaded.show_in_directory);
            assert!(loaded.hide_when_sold_out);
            assert!(!loaded.allow_quantity);

            // update allows toggling allow_quantity=true on a fixed-price link, and back to false.
            let qty_on = update(
                conn,
                &s.id,
                &fixed.id,
                UpdatePayLink {
                    allow_quantity: Some(true),
                    max_quantity: Some(7),
                    ..Default::default()
                },
                1_700_000_001,
            )?
            .unwrap();
            assert!(qty_on.allow_quantity);
            assert_eq!(qty_on.max_quantity, 7);

            let qty_off = update(
                conn,
                &s.id,
                &fixed.id,
                UpdatePayLink {
                    allow_quantity: Some(false),
                    ..Default::default()
                },
                1_700_000_002,
            )?
            .unwrap();
            assert!(!qty_off.allow_quantity);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn buyer_contact_validation_encryption_purge_and_html_rendering() {
        // 1. Validation: off discards any values; required demands at least one valid field.
        assert_eq!(
            validate_buyer_contact(false, Some("alice@example.com"), Some("@alice")).unwrap(),
            None
        );
        assert!(validate_buyer_contact(true, None, None).is_err());
        assert!(validate_buyer_contact(true, Some("   "), Some("")).is_err());

        // Valid email alone, handle alone (X @handle or Nostr npub1), and both together.
        let c_email = validate_buyer_contact(true, Some(" Alice+Shop@Example.COM "), None)
            .unwrap()
            .unwrap();
        assert_eq!(c_email.email.as_deref(), Some("Alice+Shop@example.com"));
        assert_eq!(c_email.handle, None);

        let c_x = validate_buyer_contact(true, None, Some("@satoshi_btc"))
            .unwrap()
            .unwrap();
        assert_eq!(c_x.email, None);
        assert_eq!(c_x.handle.as_deref(), Some("@satoshi_btc"));

        let c_x_max = validate_buyer_contact(true, None, Some("@FifteenChars_01"))
            .unwrap()
            .unwrap();
        assert_eq!(c_x_max.handle.as_deref(), Some("@FifteenChars_01"));

        // Valid NIP-19 Bech32 Nostr npub (case-insensitive normalized to lowercase).
        let valid_npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
        let c_npub = validate_buyer_contact(true, None, Some(&valid_npub.to_uppercase()))
            .unwrap()
            .unwrap();
        assert_eq!(c_npub.handle.as_deref(), Some(valid_npub));

        let c_both = validate_buyer_contact(true, Some("bob@shop.org"), Some("@bob"))
            .unwrap()
            .unwrap();
        assert_eq!(c_both.email.as_deref(), Some("bob@shop.org"));
        assert_eq!(c_both.handle.as_deref(), Some("@bob"));

        // Invalid emails & handles rejected.
        for bad_email in [
            "not-an-email",
            "@example.com",
            "alice@",
            "alice@localhost",
            "alice@bad..com",
            "alice@bad.1",
            "a b@example.com",
            ".alice@example.com",
            "alice.@example.com",
            "a..b@example.com",
            "alice@a@b.com",
            "alice@example.com\n",
            "<script>@example.com",
        ] {
            assert!(
                validate_contact_email(bad_email).is_err(),
                "bad email must fail: {bad_email:?}"
            );
        }
        for bad_handle in [
            "@",
            "satoshi",           // missing leading @
            "@sixteen_chars_16", // > 15 chars after @
            "@bad-dash",         // hyphens not allowed in X handles
            "@bad.dot",          // dots not allowed in X handles
            "...",
            "npub1short",
            "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6wq", // 1-char checksum typo
            "npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqplkg8xt", // valid checksum, non-zero BIP-173 4-bit padding
            &format!("npub1{}", "b".repeat(58)), // 'b' is invalid bech32
            "bad handle",
            "alice@example.com", // email belongs in the email box, not the npub/X box
            "a@b@c.com",
            "<script>",
            "a\nb",
        ] {
            assert!(
                validate_contact_handle(bad_handle).is_err(),
                "bad handle must fail: {bad_handle:?}"
            );
        }
        // Invalid handle fails even when email is valid (and vice versa).
        assert!(validate_buyer_contact(true, Some("ok@example.com"), Some("bad handle")).is_err());
        assert!(validate_buyer_contact(true, Some("not-an-email"), Some("@ok")).is_err());

        // 2. HTML rendering: contact fieldset appears only when require_contact=true and escapes values.
        let mut link = sample_link();
        link.fixed_amount = Some("10".into());
        let html_off = render_link_html_with_opts(
            "Shop",
            None,
            &link,
            RenderLinkOpts {
                now: Some(1_700_000_000),
                ..Default::default()
            },
        );
        assert!(!html_off.contains("contact_email"));
        assert!(!html_off.contains("contact_handle"));

        link.require_contact = true;
        let html_on = render_link_html_with_opts(
            "Shop",
            None,
            &link,
            RenderLinkOpts {
                now: Some(1_700_000_000),
                contact_email: Some("a\" onclick=\"x@example.com"),
                contact_handle: Some("@<script>"),
                ..Default::default()
            },
        );
        assert!(html_on.contains("name=\"contact_email\""));
        assert!(html_on.contains("name=\"contact_handle\""));
        assert!(html_on.contains("a&quot; onclick=&quot;x@example.com"));
        assert!(html_on.contains("@&lt;script&gt;"));
        assert!(!html_on.contains("<script"));
        assert!(!html_on.contains("style=\""));

        // 3. Encrypted storage, AAD binding, batch read, clear, and unpaid expiry purge.
        let db = Db::open(":memory:").unwrap();
        db.call(move |conn| {
            let (s, _, _) = store::create(conn, "Contact Shop", None)?;
            let (other, _, _) = store::create(conn, "Other Shop", None)?;
            let now = 1_700_000_000i64;
            let pl = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "book".into(),
                    title: "Book".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("15".into()),
                    allow_custom: false,
                    require_contact: true,
                    ..Default::default()
                },
                now,
            )?;
            assert!(pl.require_contact);
            let toggled = update(
                conn,
                &s.id,
                &pl.id,
                UpdatePayLink {
                    require_contact: Some(false),
                    ..Default::default()
                },
                now + 1,
            )?
            .unwrap();
            assert!(!toggled.require_contact);

            let insert_inv = |id: &str, status: &str, paid_sats: i64, expires_at: i64| -> Result<(), AppError> {
                conn.execute(
                    "INSERT INTO invoices
                        (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address,
                         expires_at, created_at, source, metadata_json)
                     VALUES (?1, ?2, ?3, 5000, ?4, ?5, '', ?6, ?7, 'pay_link', '{}')",
                    params![id, s.id, status, paid_sats, format!("ark1_{id}"), expires_at, now],
                )?;
                Ok(())
            };
            let late_win = crate::credit_rule::LATE_FULL_PAYMENT_SECS;
            insert_inv("inv_paid", "paid", 5000, now - late_win - 60)?;
            insert_inv("inv_exp_recent", "expired", 0, now - 60)?;
            insert_inv("inv_exp_old", "expired", 0, now - late_win - 1)?;
            insert_inv("inv_exp_skipped", "expired", 0, now - late_win - 2)?;
            insert_inv("inv_exp_late_alert", "expired", 0, now - late_win - 10)?;
            insert_inv("inv_cancelled_recent", "cancelled", 0, now + 600)?;
            insert_inv("inv_cancelled_old", "cancelled", 0, now - late_win - 1)?;

            // Open unmatched alert protects inv_exp_late_alert until handled.
            conn.execute(
                "INSERT INTO unmatched_payments
                    (id, address, invoice_id, rail, amount_sats, vtxo_id, reason, detected_at, created_at)
                 VALUES ('u_late', 'ark1_inv_exp_late_alert', 'inv_exp_late_alert', 'ark', 5000, 'v_1', 'invoice_expired', ?1, ?1)",
                params![now],
            )?;

            for id in [
                "inv_paid",
                "inv_exp_recent",
                "inv_exp_old",
                "inv_exp_skipped",
                "inv_exp_late_alert",
                "inv_cancelled_recent",
                "inv_cancelled_old",
            ] {
                store_invoice_contact(conn, &s.id, id, &c_both, now)?;
            }

            // Stored ciphertext is encrypted (never plaintext email/handle).
            let raw_enc: String = conn.query_row(
                "SELECT contact_enc FROM invoice_contacts WHERE invoice_id = 'inv_paid'",
                [],
                |r| r.get(0),
            )?;
            assert!(raw_enc.starts_with(crate::secrets::PREFIX));
            assert!(!raw_enc.contains("bob@shop.org"));
            assert!(!raw_enc.contains("@bob"));

            // Owner reads decrypted contact; other store gets None.
            assert_eq!(get_invoice_contact(conn, &s.id, "inv_paid")?, Some(c_both.clone()));
            assert_eq!(get_invoice_contact(conn, &other.id, "inv_paid")?, None);

            // Transplanting ciphertext onto another invoice fails AEAD AAD verification cleanly.
            conn.execute(
                "UPDATE invoice_contacts SET contact_enc = ?1 WHERE invoice_id = 'inv_exp_recent'",
                params![raw_enc],
            )?;
            assert_eq!(get_invoice_contact(conn, &s.id, "inv_exp_recent")?, None);
            store_invoice_contact(conn, &s.id, "inv_exp_recent", &c_email, now)?;

            // Unpaid expiry purge removes inv_exp_old and inv_cancelled_old ONLY
            // (preserving inv_cancelled_recent during the 3h grace window and
            // preserving inv_exp_skipped when its address is in skip_addresses).
            let mut skip = std::collections::HashSet::new();
            skip.insert("ark1_inv_exp_skipped".to_string());
            let purged = purge_expired_unpaid_contacts_excluding(conn, now, &skip)?;
            assert_eq!(purged, 2);
            let batch = get_invoice_contacts_for_invoices(
                conn,
                &s.id,
                &[
                    "inv_paid".into(),
                    "inv_exp_recent".into(),
                    "inv_exp_old".into(),
                    "inv_exp_skipped".into(),
                    "inv_exp_late_alert".into(),
                    "inv_cancelled_recent".into(),
                    "inv_cancelled_old".into(),
                ],
            )?;
            assert_eq!(batch.get("inv_paid"), Some(&c_both));
            assert_eq!(batch.get("inv_exp_recent"), Some(&c_email));
            assert!(!batch.contains_key("inv_exp_old"));
            assert_eq!(batch.get("inv_exp_skipped"), Some(&c_both));
            assert_eq!(batch.get("inv_exp_late_alert"), Some(&c_both));
            assert_eq!(batch.get("inv_cancelled_recent"), Some(&c_both));
            assert!(!batch.contains_key("inv_cancelled_old"));

            // Once no longer skipped, inv_exp_skipped is purged via the fast EXISTS path.
            assert_eq!(purge_expired_unpaid_contacts(conn, now)?, 1);
            assert_eq!(get_invoice_contact(conn, &s.id, "inv_exp_skipped")?, None);

            // Manual clear deletes contact for the owner only.
            assert!(!clear_invoice_contact(conn, &other.id, "inv_paid")?);
            assert!(clear_invoice_contact(conn, &s.id, "inv_paid")?);
            assert!(!clear_invoice_contact(conn, &s.id, "inv_paid")?);
            assert_eq!(get_invoice_contact(conn, &s.id, "inv_paid")?, None);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn store_item_orders_tracking_handle_reopen_and_kind_validation() {
        assert_eq!(validate_kind("").unwrap(), KIND_SIMPLE);
        assert_eq!(validate_kind("SIMPLE").unwrap(), KIND_SIMPLE);
        assert_eq!(validate_kind(" Store ").unwrap(), KIND_STORE);
        assert!(validate_kind("shop").is_err());

        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Store Orders Shop", None)?;
            let (other, _, _) = store::create(conn, "Other Store", None)?;
            let now = 1_700_000_000i64;

            let simple = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "tip".into(),
                    title: "Tip Jar".into(),
                    currency: "USD".into(),
                    presets: vec!["5".into()],
                    allow_custom: true,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(simple.kind, KIND_SIMPLE);
            assert!(!simple.is_store_item());

            let item = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "hat".into(),
                    title: "Bitcoin Hat".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("25".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    stock_limit: Some(3),
                    require_contact: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(item.kind, KIND_STORE);
            assert!(item.is_store_item());

            // Creating with store features auto-promotes kind to "store", and PATCH rejects
            // downgrading to "simple" while store features remain enabled.
            let auto_store = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "auto-store".into(),
                    title: "Auto Store".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10".into()),
                    allow_custom: false,
                    require_contact: true,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(auto_store.kind, KIND_STORE);
            assert!(update(
                conn,
                &s.id,
                &auto_store.id,
                UpdatePayLink {
                    kind: Some(KIND_SIMPLE.into()),
                    ..Default::default()
                },
                now + 1,
            )
            .is_err());
            let downgraded = update(
                conn,
                &s.id,
                &auto_store.id,
                UpdatePayLink {
                    kind: Some(KIND_SIMPLE.into()),
                    require_contact: Some(false),
                    ..Default::default()
                },
                now + 2,
            )?
            .unwrap();
            assert_eq!(downgraded.kind, KIND_SIMPLE);
            assert!(!downgraded.is_store_item());

            // Paying a simple Pay Page does NOT create an order to fulfill.
            let meta_simple = format!(
                r#"{{"pay_link_id":"{}","pay_link_slug":"tip","pay_link_title":"Tip Jar","pay_link_qty":1}}"#,
                simple.id
            );
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
                 VALUES ('inv_tip', ?1, 'paid', 5000, 5000, 'ark1_tip', '', ?2, ?3, ?3, 'pay_link', ?4, 'Tip Jar')",
                params![s.id, now + 600, now, meta_simple],
            )?;
            let out_simple = record_paid_sale_and_order(conn, &s.id, "inv_tip", &meta_simple, now)?;
            assert!(!out_simple.order_tracked);
            assert!(!out_simple.oversold);
            assert_eq!(count_open_orders(conn, &s.id)?, 0);

            // Paying a Store item Pay Page DOES create an open order and tracks contact/note.
            let meta_store = format!(
                r#"{{"pay_link_id":"{}","pay_link_slug":"hat","pay_link_title":"Bitcoin Hat","pay_link_qty":2}}"#,
                item.id
            );
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
                 VALUES ('inv_hat', ?1, 'paid', 50000, 50000, 'USD', '50.00', 'ark1_hat', '', ?2, ?3, ?3, 'pay_link', ?4, 'Blue size L')",
                params![s.id, now + 600, now, meta_store],
            )?;
            let contact = BuyerContact {
                email: Some("buyer@example.com".into()),
                handle: Some("@hatbuyer".into()),
            };
            store_invoice_contact(conn, &s.id, "inv_hat", &contact, now)?;
            let out_store = record_paid_sale_and_order(conn, &s.id, "inv_hat", &meta_store, now)?;
            assert!(out_store.order_tracked);
            assert!(!out_store.oversold);
            assert_eq!(count_open_orders(conn, &s.id)?, 1);

            let orders = list_orders(conn, &s.id, 50)?;
            assert_eq!(orders.len(), 1);
            assert_eq!(orders[0].invoice_id, "inv_hat");
            assert_eq!(orders[0].pay_link_title, "Bitcoin Hat");
            assert_eq!(orders[0].quantity, 2);
            assert_eq!(orders[0].note.as_deref(), Some("Blue size L"));
            assert_eq!(orders[0].buyer_contact.as_ref(), Some(&contact));
            assert!(orders[0].handled_at.is_none());

            // Other store cannot handle it; owning store can mark processed and reopen.
            assert!(!set_order_handled(conn, &other.id, "inv_hat", true, now + 10)?);
            assert!(set_order_handled(conn, &s.id, "inv_hat", true, now + 10)?);
            assert_eq!(count_open_orders(conn, &s.id)?, 0);
            assert!(list_orders(conn, &s.id, 50)?[0].handled_at.is_some());

            assert!(set_order_handled(conn, &s.id, "inv_hat", false, now + 20)?);
            assert_eq!(count_open_orders(conn, &s.id)?, 1);
            assert!(list_orders(conn, &s.id, 50)?[0].handled_at.is_none());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn export_orders_csv_exports_all_and_open_orders_safely() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let now = 1_770_000_000i64;
            let (s, _, _) = store::create(conn, "Store A", None)?;
            let (other, _, _) = store::create(conn, "Store B", None)?;
            let item = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "sticker".into(),
                    title: "Sticker, \"Limited\"".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("25".into()),
                    allow_custom: false,
                    allow_note: true,
                    allow_quantity: true,
                    max_quantity: Some(5),
                    stock_limit: Some(10),
                    require_contact: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;

            // Open order with formula-like note & X @handle plus a receipt reference.
            let meta1 = format!(
                r#"{{"pay_link_id":"{}","pay_link_slug":"sticker","pay_link_title":"Sticker, \"Limited\"","pay_link_qty":2}}"#,
                item.id
            );
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
                 VALUES ('inv_csv_open', ?1, 'overpaid', 50000, 52000, 'USD', '50.00', 'ark_csv_1', '', ?2, ?3, ?3, 'pay_link', ?4, '=CMD()')",
                params![s.id, now + 600, now, meta1],
            )?;
            store_invoice_contact(
                conn,
                &s.id,
                "inv_csv_open",
                &BuyerContact {
                    email: Some("alice@example.com".into()),
                    handle: Some("@alice_btc".into()),
                },
                now,
            )?;
            conn.execute(
                "INSERT INTO buyer_receipts (id, invoice_id, token_hash, token_enc, created_at)
                 VALUES ('br_1234abcd9999', 'inv_csv_open', 'hash_csv_1', 'enc_csv_1', ?1)",
                params![now],
            )?;
            record_paid_sale_and_order(conn, &s.id, "inv_csv_open", &meta1, now)?;

            // Processed order whose contact was cleared and whose note is just the default label.
            let meta2 = format!(
                r#"{{"pay_link_id":"{}","pay_link_slug":"sticker","pay_link_title":"Sticker, \"Limited\"","pay_link_qty":1}}"#,
                item.id
            );
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
                 VALUES ('inv_csv_done', ?1, 'paid', 25000, 25000, 'USD', '25.00', 'ark_csv_2', '', ?2, ?3, ?3, 'pay_link', ?4, 'Sticker, \"Limited\"')",
                params![s.id, now + 600, now - 60, meta2],
            )?;
            record_paid_sale_and_order(conn, &s.id, "inv_csv_done", &meta2, now - 60)?;
            set_order_handled(conn, &s.id, "inv_csv_done", true, now + 5)?;

            // All orders CSV: BOM + header + open order first + processed order second.
            let csv_all = export_orders_csv(conn, &s.id, false)?;
            assert!(csv_all.starts_with('\u{feff}'));
            let lines: Vec<&str> = csv_all.trim_start_matches('\u{feff}').split("\r\n").collect();
            assert_eq!(lines.len(), 4); // header + 2 rows + trailing empty after final CRLF
            assert_eq!(
                lines[0],
                "receipt_ref,fulfillment_status,paid_at,processed_at,item_title,item_slug,quantity,payment_status,paid_sats,expected_sats,fiat_currency,fiat_amount,buyer_email,buyer_contact_handle,note,invoice_id,shipping_amount,answers"
            );
            assert!(lines[1].starts_with("RCPT-1234ABCD,open,"));
            assert!(lines[1].contains("\"Sticker, \"\"Limited\"\"\",sticker,2,overpaid,52000,50000,USD,50.00,alice@example.com,'@alice_btc,'=CMD(),inv_csv_open,"));
            assert!(lines[2].starts_with(",processed,"));
            assert!(lines[2].ends_with(",,,inv_csv_done,,"));

            // Open-only CSV excludes processed orders.
            let csv_open = export_orders_csv(conn, &s.id, true)?;
            let open_lines: Vec<&str> = csv_open.trim_start_matches('\u{feff}').split("\r\n").collect();
            assert_eq!(open_lines.len(), 3); // header + 1 open row + trailing empty
            assert!(open_lines[1].contains("inv_csv_open"));
            assert!(!csv_open.contains("inv_csv_done"));

            // Store isolation: another store exports header-only.
            let csv_other = export_orders_csv(conn, &other.id, false)?;
            let other_lines: Vec<&str> = csv_other.trim_start_matches('\u{feff}').split("\r\n").collect();
            assert_eq!(other_lines.len(), 2);
            assert!(!csv_other.contains("inv_csv_open"));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn contact_handle_normalizes_nostr_uri_x_urls_and_guides_nprofile() {
        // Known-valid NIP-19 npub test vector.
        let npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
        assert_eq!(
            validate_contact_handle(&format!("nostr:{npub}")).unwrap(),
            npub
        );
        assert_eq!(
            validate_contact_handle(&format!("NOSTR:{npub}")).unwrap(),
            npub
        );
        let nprofile_err = validate_contact_handle("nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p")
            .unwrap_err()
            .to_string();
        assert!(
            nprofile_err.contains("npub1") && nprofile_err.contains("White Noise"),
            "unexpected nprofile error: {nprofile_err}"
        );
        assert_eq!(
            validate_contact_handle("https://x.com/Satoshi_BTC?s=20").unwrap(),
            "@Satoshi_BTC"
        );
        assert_eq!(
            validate_contact_handle("Https://mobile.x.com/Satoshi_BTC/").unwrap(),
            "@Satoshi_BTC"
        );
        assert_eq!(
            validate_contact_handle("https://mobile.twitter.com/alice").unwrap(),
            "@alice"
        );
        assert_eq!(
            validate_contact_handle("https://www.twitter.com/alice/").unwrap(),
            "@alice"
        );
        assert!(validate_contact_handle("https://x.com/alice/status/123").is_err());
        assert_eq!(
            validate_contact_email("buyer@shop.xn--p1ai").unwrap(),
            "buyer@shop.xn--p1ai"
        );
    }

    #[test]
    fn customer_ux_sats_qty_cap_sticky_fields_and_storefront_links() {
        let mut link = PayLink {
            id: "pl_ux".into(),
            store_id: "st_1".into(),
            slug: "zine".into(),
            title: "Bitcoin Zine".into(),
            description: "Issue 1".into(),
            currency: "SATS".into(),
            fixed_amount: Some("50000".into()),
            presets: vec![],
            allow_custom: false,
            min_sats: 1000,
            max_sats: Some(150_000),
            allow_note: true,
            return_url: None,
            active: true,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            allow_quantity: true,
            max_quantity: 10,
            stock_limit: Some(8),
            sold_count: 0,
            closes_at: None,
            show_in_directory: true,
            hide_when_sold_out: false,
            sort_order: 0,
            image_version: None,
            image_versions: Vec::new(),
            require_contact: true,
            kind: KIND_STORE.into(),
            shipping_amount: None,
            shipping_note: None,
            custom_questions: Vec::new(),
            opens_at: None,
            allow_waitlist: false,
            waitlist_count: 0,
        };
        // Capped by max_sats / unit_sats = 150_000 / 50_000 = 3, and further by server_max_sats = 100_000 -> 2.
        assert_eq!(effective_max_quantity(&link, Some(8)), 3);
        assert_eq!(
            effective_max_quantity_with_cap(&link, Some(8), Some(100_000)),
            2
        );

        let pow_c = crate::pow::issue(&link.slug, 1_700_000_000);
        let html = render_link_html_with_opts(
            "Test Store",
            None,
            &link,
            RenderLinkOpts {
                error_msg: Some("Please check your contact."),
                pow: Some(&pow_c),
                note: Some("Blue cover"),
                quantity: Some(2),
                storefront_href: Some("/pay"),
                ..Default::default()
            },
        );
        assert!(html.contains("viewport-fit=cover"));
        assert!(html.contains("name=\"color-scheme\" content=\"light dark\""));
        assert!(html.contains("href=\"/pay\">← All items</a>"));
        assert!(html.contains("value=\"Blue cover\""));
        assert!(html.contains("<option value=\"2\" selected>2</option>"));
        assert!(!html.contains("<option value=\"4\""));
        assert!(html.contains("name=\"pow_challenge\""));
        assert!(html.contains("autocomplete=\"off\""));
        assert!(html.contains("autocapitalize=\"none\" autocorrect=\"off\" spellcheck=\"false\""));
        // Neutral SSR button copy when quantity selector is visible, disabled until PoW finishes.
        assert!(html
            .contains("id=\"pay-submit-btn\" type=\"submit\" disabled>Pay with Bitcoin</button>"));
        // Price box & quantity appear before contact fields.
        let pos_amt = html.find("class=\"amt-box\"").unwrap();
        let pos_qty = html.find("id=\"quantity\"").unwrap();
        let pos_contact = html.find("class=\"contact-box\"").unwrap();
        assert!(pos_amt < pos_qty && pos_qty < pos_contact);
        // Honest contact-aware footer.
        assert!(html.contains("Contact info is used only to fulfill your order."));

        // When only 1 unit remains, collapse the quantity dropdown and show fixed price on button.
        link.stock_limit = Some(1);
        let one_left_html =
            render_link_html_with_opts("Test Store", None, &link, RenderLinkOpts::default());
        assert!(!one_left_html.contains("id=\"quantity\""));
        assert!(one_left_html.contains("Pay 50,000 sats with Bitcoin"));

        // Sold-out item offers link back to storefront when other active items exist, with role="alert".
        link.sold_count = 1;
        let sold_out_html = render_link_html_with_opts(
            "Test Store",
            None,
            &link,
            RenderLinkOpts {
                storefront_href: Some("/pay"),
                ..Default::default()
            },
        );
        assert!(sold_out_html.contains("Browse available items"));
        assert!(sold_out_html.contains("<div class=\"err\" role=\"alert\">Sold out."));

        // Presets-only with note/contact renders selectable radio pills + sticky preset + primary submit (no sr-only loop).
        let presets_only = PayLink {
            fixed_amount: None,
            presets: vec!["5".into(), "10".into()],
            allow_custom: false,
            currency: "USD".into(),
            require_contact: true,
            allow_note: true,
            stock_limit: None,
            sold_count: 0,
            ..link.clone()
        };
        let p_html = render_link_html_with_opts(
            "Test Store",
            None,
            &presets_only,
            RenderLinkOpts {
                preset: Some("10"),
                ..Default::default()
            },
        );
        assert!(!p_html.contains("class=\"sr-only\""));
        assert!(p_html.contains("<input type=\"radio\" name=\"preset\" value=\"10\" checked>"));
        assert!(p_html.contains("Continue to Bitcoin checkout</button>"));

        // Presets + custom keeps the sr-only default submit button first and prompts contact-first when required.
        let presets_and_custom = PayLink {
            allow_custom: true,
            ..presets_only.clone()
        };
        let pc_html = render_link_html_with_opts(
            "Test Store",
            None,
            &presets_and_custom,
            RenderLinkOpts::default(),
        );
        assert!(pc_html.contains("class=\"sr-only\" type=\"submit\""));
        assert!(pc_html.contains("Fill in your contact above, then tap an amount to pay"));
        let presets_no_contact = PayLink {
            require_contact: false,
            ..presets_and_custom.clone()
        };
        let pc_nc_html = render_link_html_with_opts(
            "Test Store",
            None,
            &presets_no_contact,
            RenderLinkOpts::default(),
        );
        assert!(pc_nc_html.contains("Pick an amount"));
        assert!(!pc_nc_html.contains("Fill in your contact above"));

        // Custom-only JPY uses inputmode="numeric" and drops "Or "; SATS placeholder respects min_sats.
        let custom_jpy = PayLink {
            fixed_amount: None,
            presets: vec![],
            allow_custom: true,
            currency: "JPY".into(),
            require_contact: false,
            stock_limit: None,
            sold_count: 0,
            ..link.clone()
        };
        let c_html = render_link_html_with_opts(
            "Test Store",
            None,
            &custom_jpy,
            RenderLinkOpts {
                amount: Some("1500"),
                ..Default::default()
            },
        );
        assert!(c_html.contains("Enter an amount (JPY)"));
        assert!(!c_html.contains("Or enter an amount"));
        assert!(c_html.contains("inputmode=\"numeric\""));
        assert!(c_html.contains("value=\"1500\""));

        let custom_sats_high_min = PayLink {
            currency: "SATS".into(),
            min_sats: 12_000,
            ..custom_jpy
        };
        let s_html = render_link_html_with_opts(
            "Test Store",
            None,
            &custom_sats_high_min,
            RenderLinkOpts::default(),
        );
        assert!(s_html.contains("placeholder=\"12000\""));

        // Paused storefront directory renders top paused alert & clean empty-state copy.
        let dir_paused = render_directory_html_with_opts(
            "Test Store",
            None,
            &[],
            false,
            true,
            Some(1_700_000_000),
        );
        assert!(dir_paused.contains("Payments are paused right now."));
        assert!(dir_paused.contains("No items are available right now."));
        assert!(!dir_paused.contains("100 million sats = 1 bitcoin"));

        // Sats-only storefront directory shows a beginner-friendly sats explanation; mixed/fiat does not.
        let sats_item = PayLink {
            sold_count: 0,
            stock_limit: None,
            currency: "SATS".into(),
            ..link.clone()
        };
        let dir_sats = render_directory_html_with_opts(
            "Test Store",
            None,
            std::slice::from_ref(&sats_item),
            false,
            false,
            Some(1_700_000_000),
        );
        assert!(dir_sats.contains(
            "Prices are in sats (100 million sats = 1 bitcoin), paid via Lightning or Ark."
        ));
        let usd_item = PayLink {
            id: "pl_usd".into(),
            slug: "usd-item".into(),
            currency: "USD".into(),
            fixed_amount: Some("10".into()),
            ..sats_item
        };
        let dir_mixed = render_directory_html_with_opts(
            "Test Store",
            None,
            &[usd_item],
            false,
            false,
            Some(1_700_000_000),
        );
        assert!(!dir_mixed.contains("100 million sats = 1 bitcoin"));
    }

    #[test]
    fn cart_slug_reserved_spec_parsing_and_formatting() {
        assert!(validate_slug("cart").is_err());
        assert!(validate_slug("CART").is_err());

        assert_eq!(parse_cart_spec("").unwrap(), Vec::<CartItemInput>::new());
        assert_eq!(parse_cart_spec("   ").unwrap(), Vec::<CartItemInput>::new());

        // Duplicates merge in first-seen order; missing `:qty` defaults to 1.
        let parsed = parse_cart_spec("coffee:2, mug, coffee:3").unwrap();
        assert_eq!(
            parsed,
            vec![
                CartItemInput {
                    slug: "coffee".into(),
                    quantity: 5
                },
                CartItemInput {
                    slug: "mug".into(),
                    quantity: 1
                },
            ]
        );
        assert_eq!(
            encode_cart_spec(&[("coffee".into(), 5), ("zero".into(), 0), ("mug".into(), 1)]),
            "coffee:5,mug:1"
        );

        // Reject invalid quantities, reserved slugs, >20 items, >100 units, >2048 bytes.
        assert!(parse_cart_spec("coffee:0").is_err());
        assert!(parse_cart_spec("coffee:51").is_err());
        assert!(parse_cart_spec("coffee:abc").is_err());
        assert!(parse_cart_spec("cart:1").is_err());
        assert!(parse_cart_spec("bad slug:1").is_err());
        assert!(parse_cart_spec("coffee:30,coffee:25").is_err()); // merged 55 > 50
        assert!(parse_cart_spec("a:50,b:50,c:1").is_err()); // 101 > 100 total units
        let too_many_distinct = (1..=21)
            .map(|i| format!("item-{i}:1"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_cart_spec(&too_many_distinct).is_err());
        let too_long = "a:1,".repeat(600);
        assert!(parse_cart_spec(&too_long).is_err());

        // Boundary caps succeed: exactly 20 items & 100 units.
        let exact_20 = (1..=20)
            .map(|i| format!("item-{i}:5"))
            .collect::<Vec<_>>()
            .join(",");
        let ok_20 = parse_cart_spec(&exact_20).unwrap();
        assert_eq!(ok_20.len(), 20);
        assert_eq!(ok_20.iter().map(|i| i.quantity).sum::<u32>(), 100);

        // Summary labels for 0, 2, 4, and 5 items.
        assert_eq!(format_cart_summary(&[]), "Store order");
        let mk_item = |title: &str, quantity: u32| StoredLineItem {
            pay_link_id: None,
            slug: title.to_lowercase(),
            title: title.into(),
            currency: "USD".into(),
            unit_amount: "10.00".into(),
            unit_amount_minor: 1000,
            quantity,
            line_total_display: "USD 10.00".into(),
        };
        assert_eq!(
            format_cart_summary(&[mk_item("Coffee", 2), mk_item("Mug", 1)]),
            "Coffee × 2, Mug"
        );
        assert_eq!(
            format_cart_summary(&[
                mk_item("A", 1),
                mk_item("B", 2),
                mk_item("C", 1),
                mk_item("D", 1),
                mk_item("E", 3),
            ]),
            "A, B × 2, C, +2 more"
        );

        assert_eq!(clean_cart_note(false, Some("hello")), None);
        assert_eq!(clean_cart_note(true, Some("  ")), None);
        assert_eq!(
            clean_cart_note(true, Some("  Leave on porch  ")),
            Some("Leave on porch".into())
        );
    }

    #[test]
    fn resolve_cart_charge_exact_minor_units_and_guards() {
        let mut coffee = sample_link();
        coffee.id = "pl_coffee".into();
        coffee.slug = "coffee".into();
        coffee.title = "Coffee Beans".into();
        coffee.currency = "USD".into();
        coffee.fixed_amount = Some("19.99".into());
        coffee.allow_quantity = true;
        coffee.max_quantity = 10;
        coffee.require_contact = true;
        coffee.allow_note = false;
        coffee.kind = KIND_STORE.into();

        let mut sticker = sample_link();
        sticker.id = "pl_sticker".into();
        sticker.slug = "sticker".into();
        sticker.title = "Sticker".into();
        sticker.currency = "USD".into();
        sticker.fixed_amount = Some("5.01".into());
        sticker.allow_quantity = true;
        sticker.max_quantity = 10;
        sticker.require_contact = false;
        sticker.allow_note = true;
        sticker.kind = KIND_SIMPLE.into();

        // Exact integer minor-unit math: 2 * 19.99 + 3 * 5.01 = 39.98 + 15.03 = USD 55.01.
        // At 100,000 USD/BTC, $55.01 = 55,010 sats (exact).
        let q = usd_quote();
        let res =
            resolve_cart_charge(&[(&coffee, 2), (&sticker, 3)], Some(&q), 10_000_000).unwrap();
        assert_eq!(res.amount_sats, 55_010);
        assert_eq!(res.currency, "USD");
        assert_eq!(res.fiat_currency.as_deref(), Some("USD"));
        assert_eq!(res.fiat_amount.as_deref(), Some("55.01"));
        assert_eq!(res.total_display, "USD 55.01");
        assert!(res.require_contact);
        assert!(res.allow_note);
        assert!(res.track_order);
        assert_eq!(res.summary_label, "Coffee Beans × 2, Sticker × 3");
        assert_eq!(res.items.len(), 2);
        assert_eq!(res.items[0].line_total_display, "USD 39.98");
        assert_eq!(res.items[1].line_total_display, "USD 15.03");

        // Zero-decimal JPY cart.
        let mut tea = coffee.clone();
        tea.id = "pl_tea".into();
        tea.slug = "tea".into();
        tea.currency = "JPY".into();
        tea.fixed_amount = Some("1500".into());
        let jpy_q = RateQuote {
            currency: "JPY".into(),
            fiat_per_btc: 15_000_000.0,
            source: "test".into(),
            quoted_at: 1_700_000_000,
        };
        let jpy_res = resolve_cart_charge(&[(&tea, 2)], Some(&jpy_q), 10_000_000).unwrap();
        assert_eq!(jpy_res.fiat_amount.as_deref(), Some("3000"));
        assert_eq!(jpy_res.total_display, "JPY 3000");
        assert_eq!(jpy_res.amount_sats, 20_000);

        // SATS cart requires no fiat quote.
        let mut sats_a = coffee.clone();
        sats_a.id = "pl_sa".into();
        sats_a.currency = "SATS".into();
        sats_a.fixed_amount = Some("1200".into());
        let mut sats_b = sticker.clone();
        sats_b.id = "pl_sb".into();
        sats_b.currency = "SATS".into();
        sats_b.fixed_amount = Some("3000".into());
        let sats_res = resolve_cart_charge(&[(&sats_a, 2), (&sats_b, 1)], None, 100_000).unwrap();
        assert_eq!(sats_res.amount_sats, 5_400);
        assert_eq!(sats_res.fiat_currency, None);
        assert_eq!(sats_res.total_display, "5,400 sats");

        // Guard rails: empty, duplicate, mixed currency, non-fixed, qty cap, min/max sats, missing quote.
        assert!(resolve_cart_charge(&[], Some(&q), 10_000_000).is_err());
        assert!(resolve_cart_charge(&[(&coffee, 1), (&coffee, 1)], Some(&q), 10_000_000).is_err());
        assert!(resolve_cart_charge(&[(&coffee, 1), (&tea, 1)], Some(&q), 10_000_000).is_err());
        let mut var_tip = sticker.clone();
        var_tip.fixed_amount = None;
        assert!(resolve_cart_charge(&[(&coffee, 1), (&var_tip, 1)], Some(&q), 10_000_000).is_err());
        let mut single_only = sticker.clone();
        single_only.allow_quantity = false;
        assert!(resolve_cart_charge(&[(&single_only, 2)], Some(&q), 10_000_000).is_err());
        assert!(resolve_cart_charge(&[(&single_only, 1)], Some(&q), 10_000_000).is_ok());
        assert!(resolve_cart_charge(&[(&coffee, 11)], Some(&q), 10_000_000).is_err());
        assert!(resolve_cart_charge(&[(&coffee, 1)], None, 10_000_000).is_err());
        assert!(resolve_cart_charge(&[(&coffee, 1)], Some(&jpy_q), 10_000_000).is_err());
        assert!(resolve_cart_charge(&[(&sats_a, 2)], None, 2_000).is_err()); // > server_max_sats
                                                                             // Per-link max_sats enforced on both SATS and fiat lines.
        let mut sats_capped = sats_a.clone();
        sats_capped.max_sats = Some(2_000);
        assert!(resolve_cart_charge(&[(&sats_capped, 2)], None, 100_000).is_err()); // 2,400 > 2,000
        assert!(resolve_cart_charge(&[(&sats_capped, 1)], None, 100_000).is_ok()); // 1,200 <= 2,000
        let mut fiat_capped = coffee.clone();
        fiat_capped.max_sats = Some(25_000);
        assert!(resolve_cart_charge(&[(&fiat_capped, 2)], Some(&q), 10_000_000).is_err()); // 39,980 > 25,000
        assert!(resolve_cart_charge(&[(&fiat_capped, 1)], Some(&q), 10_000_000).is_ok()); // 19,990 <= 25,000
        sats_a.min_sats = 5_000;
        assert!(resolve_cart_charge(&[(&sats_a, 1)], None, 100_000).is_err()); // < min_sats

        // effective_cart_max_quantity respects stock, allow_quantity, server_max_sats, and closed/sold-out.
        let mut capped = sats_a.clone();
        capped.fixed_amount = Some("1000".into());
        capped.allow_quantity = true;
        capped.max_quantity = 20;
        capped.stock_limit = Some(5);
        capped.sold_count = 2;
        assert_eq!(effective_cart_max_quantity(&capped, 100, Some(2_500)), 2);
        assert_eq!(effective_cart_max_quantity(&capped, 100, Some(10_000)), 3);
        capped.allow_quantity = false;
        assert_eq!(effective_cart_max_quantity(&capped, 100, Some(10_000)), 1);
        capped.sold_count = 5;
        assert_eq!(effective_cart_max_quantity(&capped, 100, Some(10_000)), 0);
        assert!(!is_cart_eligible(&capped, 100));
    }

    #[tokio::test]
    async fn cart_line_items_db_settlement_oversell_orders_and_csv() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Cart Roastery", None)?;
            let now = 1_764_000_000;

            let coffee = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("20.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(10),
                    stock_limit: Some(5),
                    require_contact: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            let mug = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "mug".into(),
                    title: "Bitcoin Mug".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("15.00".into()),
                    allow_custom: false,
                    allow_quantity: true,
                    max_quantity: Some(10),
                    stock_limit: Some(2),
                    require_contact: false,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;

            let meta_cart = serde_json::json!({
                "pay_link_cart": true,
                "pay_link_title": "Coffee Beans × 2, Bitcoin Mug × 3",
                "pay_link_qty": 1,
                "pay_link_track_order": true,
            })
            .to_string();
            crate::invoice::insert(
                conn,
                &crate::invoice::NewInvoice {
                    id: "inv_cart_1".into(),
                    store_id: s.id.clone(),
                    order_id: None,
                    amount_sats: 85_000,
                    fiat_currency: Some("USD".into()),
                    fiat_amount: Some("85.00".into()),
                    rate: Some("100000.00".into()),
                    rate_source: Some("test".into()),
                    rate_locked_at: Some(now),
                    ark_address: "tark1carttest1".into(),
                    expires_at: now + 900,
                    confs_required: 1,
                    metadata_json: meta_cart.clone(),
                },
            )?;
            finish_new_invoice(conn, &s.id, "inv_cart_1", Some("Gift wrap please"))?;
            store_invoice_line_items(
                conn,
                &s.id,
                "inv_cart_1",
                &[
                    StoredLineItem {
                        pay_link_id: Some(coffee.id.clone()),
                        slug: "coffee".into(),
                        title: "Coffee Beans".into(),
                        currency: "USD".into(),
                        unit_amount: "20.00".into(),
                        unit_amount_minor: 2000,
                        quantity: 2,
                        line_total_display: "USD 40.00".into(),
                    },
                    StoredLineItem {
                        pay_link_id: Some(mug.id.clone()),
                        slug: "mug".into(),
                        title: "Bitcoin Mug".into(),
                        currency: "USD".into(),
                        unit_amount: "15.00".into(),
                        unit_amount_minor: 1500,
                        quantity: 3,
                        line_total_display: "USD 45.00".into(),
                    },
                ],
            )?;
            store_invoice_contact(
                conn,
                &s.id,
                "inv_cart_1",
                &BuyerContact {
                    email: Some("buyer@example.com".into()),
                    handle: Some("@cartfan".into()),
                },
                now,
            )?;

            // Multi-item cart counts toward the shared multi-item cart pool,
            // leaving per-link open caps isolated so direct `/pay/{slug}` cannot be starved.
            assert_eq!(count_open_cart_invoices(conn, now)?, 1);
            assert_eq!(count_open_invoices_for_link(conn, &coffee.id, now)?, 0);
            assert_eq!(count_open_invoices_for_link(conn, &mug.id, now)?, 0);

            // Settle: coffee sold_count = 2 (ok), mug sold_count = 3 > 2 (oversold!).
            conn.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 85000, paid_at = ?1 WHERE id = 'inv_cart_1'",
                params![now],
            )?;
            let outcome = record_paid_sale_and_order(conn, &s.id, "inv_cart_1", &meta_cart, now)?;
            assert!(outcome.oversold);
            assert!(outcome.order_tracked);
            assert!(is_invoice_oversold(conn, &s.id, "inv_cart_1", &meta_cart)?);
            assert_eq!(get_by_id(conn, &s.id, &coffee.id)?.unwrap().sold_count, 2);
            assert_eq!(get_by_id(conn, &s.id, &mug.id)?.unwrap().sold_count, 3);

            // list_orders hydrates itemized line items & contact.
            let orders = list_orders(conn, &s.id, 50)?;
            assert_eq!(orders.len(), 1);
            assert_eq!(orders[0].pay_link_id, None);
            assert_eq!(orders[0].items.len(), 2);
            assert_eq!(orders[0].items[0].title, "Coffee Beans");
            assert_eq!(orders[0].items[0].quantity, 2);
            assert_eq!(orders[0].items[0].line_total_display, "USD 40.00");
            assert_eq!(orders[0].items[1].title, "Bitcoin Mug");
            assert_eq!(orders[0].items[1].quantity, 3);
            assert_eq!(orders[0].items[1].line_total_display, "USD 45.00");
            assert_eq!(orders[0].note.as_deref(), Some("Gift wrap please"));

            // Orders CSV formats multi-item titles/slugs/summed qty across exact 16 columns.
            let csv = export_orders_csv(conn, &s.id, true)?;
            assert!(csv.contains("Coffee Beans × 2; Bitcoin Mug × 3"), "{csv}");
            assert!(csv.contains("\"coffee,mug\""), "{csv}");
            assert!(csv.contains(",5,paid,85000,85000,USD,85.00,buyer@example.com,"), "{csv}");

            // Single-item cart increments sold_count exactly ONCE and links pay_link_id.
            let meta_one = serde_json::json!({
                "pay_link_cart": true,
                "pay_link_id": coffee.id,
                "pay_link_slug": "coffee",
                "pay_link_title": "Coffee Beans",
                "pay_link_qty": 1,
                "pay_link_track_order": true,
            })
            .to_string();
            crate::invoice::insert(
                conn,
                &crate::invoice::NewInvoice {
                    id: "inv_cart_one".into(),
                    store_id: s.id.clone(),
                    order_id: None,
                    amount_sats: 20_000,
                    fiat_currency: Some("USD".into()),
                    fiat_amount: Some("20.00".into()),
                    rate: Some("100000.00".into()),
                    rate_source: Some("test".into()),
                    rate_locked_at: Some(now),
                    ark_address: "tark1carttest2".into(),
                    expires_at: now + 900,
                    confs_required: 1,
                    metadata_json: meta_one.clone(),
                },
            )?;
            finish_new_invoice(conn, &s.id, "inv_cart_one", None)?;
            store_invoice_line_items(
                conn,
                &s.id,
                "inv_cart_one",
                &[StoredLineItem {
                    pay_link_id: Some(coffee.id.clone()),
                    slug: "coffee".into(),
                    title: "Coffee Beans".into(),
                    currency: "USD".into(),
                    unit_amount: "20.00".into(),
                    unit_amount_minor: 2000,
                    quantity: 1,
                    line_total_display: "USD 20.00".into(),
                }],
            )?;
            // Single-item cart counts toward the link's own per-link open cap.
            assert_eq!(count_open_invoices_for_link(conn, &coffee.id, now)?, 1);
            assert_eq!(count_open_cart_invoices(conn, now)?, 0);
            conn.execute(
                "UPDATE invoices SET status = 'paid', paid_sats = 20000, paid_at = ?1 WHERE id = 'inv_cart_one'",
                params![now + 10],
            )?;
            let out_one = record_paid_sale_and_order(conn, &s.id, "inv_cart_one", &meta_one, now + 10)?;
            assert!(!out_one.oversold);
            assert!(out_one.order_tracked);
            assert_eq!(get_by_id(conn, &s.id, &coffee.id)?.unwrap().sold_count, 3);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn cart_html_renderers_are_progressive_and_strict_csp() {
        let mut a = sample_link();
        a.id = "pl_a".into();
        a.slug = "coffee".into();
        a.title = "Coffee <Roast>".into();
        a.currency = "USD".into();
        a.fixed_amount = Some("20.00".into());
        a.allow_quantity = true;
        a.max_quantity = 5;
        a.require_contact = true;
        a.allow_note = true;

        let mut tip = sample_link();
        tip.id = "pl_tip".into();
        tip.slug = "tip".into();
        tip.title = "Tip Jar".into();
        tip.fixed_amount = None;
        tip.allow_custom = true;

        // 1 fixed item + 1 tip jar => NO cart chrome on /pay.
        let dir_one = render_directory_html_full(
            "Shop",
            None,
            &[a.clone(), tip.clone()],
            false,
            false,
            Some(1_700_000_000),
            Some(1_000_000),
        );
        assert!(!dir_one.contains("data-cart-catalog"));
        assert!(!dir_one.contains("pay-cart.js"));
        assert!(!dir_one.contains("id=\"cart-bar\""));

        // 1 USD + 1 EUR fixed item => NO cart chrome (currencies cannot be combined).
        let mut eur_tea = a.clone();
        eur_tea.id = "pl_tea".into();
        eur_tea.slug = "tea".into();
        eur_tea.title = "Euro Tea".into();
        eur_tea.currency = "EUR".into();
        eur_tea.fixed_amount = Some("10.00".into());
        let dir_mixed_one = render_directory_html_full(
            "Shop",
            None,
            &[a.clone(), eur_tea.clone()],
            false,
            false,
            Some(1_700_000_000),
            Some(1_000_000),
        );
        assert!(!dir_mixed_one.contains("data-cart-catalog"));
        assert!(!dir_mixed_one.contains("pay-cart.js"));

        // 2 USD fixed items + 1 lone EUR item + tip jar => cart controls on USD items only.
        let mut b = a.clone();
        b.id = "pl_b".into();
        b.slug = "mug".into();
        b.title = "Bitcoin Mug".into();
        b.fixed_amount = Some("15.00".into());
        b.allow_quantity = false;
        b.require_contact = false;
        b.allow_note = false;

        let dir_two = render_directory_html_full(
            "Shop",
            None,
            &[a.clone(), b.clone(), eur_tea, tip.clone()],
            false,
            false,
            Some(1_700_000_000),
            Some(1_000_000),
        );
        assert!(dir_two.contains("data-cart-catalog=\"1\""));
        assert!(dir_two.contains("class=\"card-actions hidden\""));
        assert!(dir_two.contains("data-slug=\"coffee\""));
        assert!(dir_two.contains("data-slug=\"mug\""));
        assert!(!dir_two.contains("data-slug=\"tea\""));
        assert!(!dir_two.contains("data-slug=\"tip\""));
        assert!(dir_two.contains("id=\"cart-bar\""));
        assert!(dir_two.contains("class=\"cart-bar-summary\" aria-live=\"polite\""));
        let expected_cart_script = format!(
            "<script src=\"/assets/pay-cart.js?v={}\" defer></script>",
            crate::routes::page_assets::pay_cart_js_etag_hex()
        );
        let expected_pow_script = format!(
            "<script src=\"/assets/pay-pow.js?v={}\" defer></script>",
            crate::routes::page_assets::pay_pow_js_etag_hex()
        );
        assert!(dir_two.contains(&expected_cart_script));
        assert!(!dir_two.contains("style=\""));

        // Paused storefront suppresses cart chrome even with 2 fixed items.
        let dir_paused = render_directory_html_full(
            "Shop",
            None,
            &[a.clone(), b.clone()],
            false,
            true,
            Some(1_700_000_000),
            Some(1_000_000),
        );
        assert!(!dir_paused.contains("data-cart-catalog"));
        assert!(!dir_paused.contains("pay-cart.js"));

        // Single-item page shows Add to cart + Cart pill only when cart_enabled=true.
        let page_off = render_link_html_with_opts(
            "Shop",
            None,
            &a,
            RenderLinkOpts {
                storefront_href: Some("/pay"),
                cart_enabled: false,
                ..Default::default()
            },
        );
        assert!(!page_off.contains("item-cart-box"));
        assert!(!page_off.contains("pay-cart.js"));

        let page_on = render_link_html_with_opts(
            "Shop",
            None,
            &a,
            RenderLinkOpts {
                storefront_href: Some("/pay"),
                cart_enabled: true,
                ..Default::default()
            },
        );
        assert!(page_on.contains("id=\"cart-header-pill\""));
        assert!(page_on.contains("id=\"item-cart-box\""));
        assert!(page_on.contains("id=\"item-add-cart-btn\""));
        assert!(page_on.contains(&expected_cart_script));

        // Cart review page renders escaped items, hidden spec, notices, PoW, contact, note, zero inline style.
        let pow = crate::pow::issue("cart", 1_700_000_000);
        let review_items = vec![
            CartReviewItem {
                link: a,
                quantity: 2,
                max_quantity: 5,
                unit_display: "USD 20.00".into(),
                line_total_display: "USD 40.00".into(),
                unit_minor: 2000,
                shipping_minor: 0,
                shipping_display: None,
            },
            CartReviewItem {
                link: b,
                quantity: 1,
                max_quantity: 1,
                unit_display: "USD 15.00".into(),
                line_total_display: "USD 15.00".into(),
                unit_minor: 1500,
                shipping_minor: 0,
                shipping_display: None,
            },
        ];
        let cart_html = render_cart_html(
            "Roast & Co",
            Some("/brand/logo?v=1"),
            &review_items,
            &["Sticker is sold out and was removed.".into()],
            RenderCartOpts {
                is_test_mode: true,
                paused: false,
                error_msg: Some("Check email"),
                pow: Some(&pow),
                contact_email: Some("buyer@example.com"),
                contact_handle: Some("@satoshi"),
                note: Some("Leave at door"),
                had_query_items: true,
                ..Default::default()
            },
        );
        assert!(cart_html.contains("data-paused=\"0\""));
        assert!(cart_html.contains("class=\"amt-box cart-total-box\" aria-live=\"polite\""));
        assert!(cart_html.contains("Coffee &lt;Roast&gt;"));
        assert!(cart_html.contains("value=\"coffee:2,mug:1\""));
        assert!(cart_html.contains("USD 55.00"));
        assert!(cart_html.contains("Pay USD 55.00 with Bitcoin"));
        assert!(cart_html.contains("Sticker is sold out and was removed."));
        assert!(cart_html.contains("id=\"cart-contact-box\""));
        assert!(cart_html.contains("value=\"buyer@example.com\""));
        assert!(cart_html.contains("value=\"Leave at door\""));
        assert!(cart_html.contains("name=\"pow_challenge\""));
        assert!(cart_html.contains(&expected_cart_script));
        assert!(cart_html.contains(&expected_pow_script));
        assert!(!cart_html.contains("style=\""));
        assert!(!cart_html.contains("<style>"));

        // Paused cart page signals data-paused="1" so client JS preserves sessionStorage.
        let paused_cart_html = render_cart_html(
            "Roast & Co",
            None,
            &review_items,
            &[],
            RenderCartOpts {
                paused: true,
                had_query_items: true,
                ..Default::default()
            },
        );
        assert!(paused_cart_html.contains("data-paused=\"1\""));
        assert!(paused_cart_html.contains("Payments are paused right now."));
        assert!(!paused_cart_html.contains("id=\"cart-checkout-form\""));

        // Empty cart page exposes visible empty state and Browse items CTA.
        let empty_html = render_cart_html(
            "Roast & Co",
            None,
            &[],
            &[],
            RenderCartOpts {
                had_query_items: false,
                ..Default::default()
            },
        );
        assert!(empty_html.contains("data-had-query=\"0\""));
        assert!(empty_html.contains("data-paused=\"0\""));
        assert!(empty_html.contains("class=\"cart-empty\""));
        assert!(empty_html.contains("href=\"/pay\">Browse items</a>"));
        assert!(!empty_html.contains("id=\"cart-checkout-form\""));
    }

    #[test]
    fn bolt11_description_for_label_caps_utf8_bytes() {
        assert_eq!(
            bolt11_description_for_label("  Coffee Beans  "),
            "Coffee Beans"
        );
        let long_ascii = "A".repeat(300);
        let trunc_ascii = bolt11_description_for_label(&long_ascii);
        assert!(trunc_ascii.len() <= MAX_BOLT11_DESC_BYTES);
        assert!(trunc_ascii.ends_with('…'));

        // Multi-byte CJK (3 bytes/char) and emoji (4 bytes/char) stay valid UTF-8 <= cap.
        let long_cjk = "珈琲".repeat(80);
        let trunc_cjk = bolt11_description_for_label(&long_cjk);
        assert!(trunc_cjk.len() <= MAX_BOLT11_DESC_BYTES);
        assert!(trunc_cjk.ends_with('…'));

        let long_emoji = "☕".repeat(80);
        let trunc_emoji = bolt11_description_for_label(&long_emoji);
        assert!(trunc_emoji.len() <= MAX_BOLT11_DESC_BYTES);
        assert!(trunc_emoji.ends_with('…'));
    }

    #[test]
    fn effective_cart_max_quantity_zero_when_sats_exceeds_cap() {
        let now = 1_700_000_000;
        let base = PayLink {
            id: "pl_1".into(),
            store_id: "st_1".into(),
            slug: "sats-item".into(),
            title: "Sats Item".into(),
            description: String::new(),
            currency: "SATS".into(),
            fixed_amount: Some("50000".into()),
            presets: Vec::new(),
            allow_custom: false,
            min_sats: 1000,
            max_sats: None,
            allow_note: false,
            active: true,
            created_at: now,
            updated_at: now,
            return_url: None,
            allow_quantity: false,
            max_quantity: 10,
            stock_limit: None,
            sold_count: 0,
            closes_at: None,
            show_in_directory: true,
            hide_when_sold_out: false,
            sort_order: 0,
            image_version: None,
            image_versions: Vec::new(),
            require_contact: false,
            kind: KIND_STORE.into(),
            shipping_amount: None,
            shipping_note: None,
            custom_questions: Vec::new(),
            opens_at: None,
            allow_waitlist: false,
            waitlist_count: 0,
        };
        // Even with allow_quantity=false, unit price above server or link cap returns 0.
        assert_eq!(effective_cart_max_quantity(&base, now, Some(25_000)), 0);
        assert_eq!(effective_cart_max_quantity(&base, now, Some(50_000)), 1);

        let mut with_link_cap = base.clone();
        with_link_cap.max_sats = Some(40_000);
        assert_eq!(
            effective_cart_max_quantity(&with_link_cap, now, Some(100_000)),
            0
        );

        let mut multi_qty = base;
        multi_qty.allow_quantity = true;
        multi_qty.max_sats = Some(120_000);
        assert_eq!(
            effective_cart_max_quantity(&multi_qty, now, Some(200_000)),
            2
        );

        // Flat shipping in SATS is subtracted from the cap before dividing by unit price.
        let mut with_ship = multi_qty;
        with_ship.shipping_amount = Some("25000".into());
        // (120_000 - 25_000) / 50_000 = 1 unit max!
        assert_eq!(
            effective_cart_max_quantity(&with_ship, now, Some(200_000)),
            1
        );
        // Unit + shipping (75_000) > server cap (70_000) -> 0 (not cart-eligible).
        assert_eq!(
            effective_cart_max_quantity(&with_ship, now, Some(70_000)),
            0
        );
    }

    #[test]
    fn validate_shipping_amount_normalizes_zero_and_enforces_currency_rules() {
        assert_eq!(
            validate_shipping_amount(None, "USD", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("   "), "USD", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("0"), "USD", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("0.00"), "USD", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("$0.00"), "USD", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some(".00"), "USD", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("0"), "JPY", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("¥0"), "JPY", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("0"), "SATS", 1_000_000).unwrap(),
            None
        );
        assert_eq!(
            validate_shipping_amount(Some("0,000"), "SATS", 1_000_000).unwrap(),
            None
        );

        // Positive values canonicalize cleanly.
        assert_eq!(
            validate_shipping_amount(Some("$5"), "USD", 1_000_000).unwrap(),
            Some("5.00".into())
        );
        assert_eq!(
            validate_shipping_amount(Some("5.5"), "USD", 1_000_000).unwrap(),
            Some("5.50".into())
        );
        assert_eq!(
            validate_shipping_amount(Some("500"), "JPY", 1_000_000).unwrap(),
            Some("500".into())
        );
        assert_eq!(
            validate_shipping_amount(Some("2,500"), "SATS", 1_000_000).unwrap(),
            Some("2500".into())
        );

        // Reject mismatched symbols, decimals on JPY, negative, comma fiat, and over-ceiling SATS.
        assert!(validate_shipping_amount(Some("€0"), "USD", 1_000_000).is_err());
        assert!(validate_shipping_amount(Some("€5"), "USD", 1_000_000).is_err());
        assert!(validate_shipping_amount(Some("0.00"), "JPY", 1_000_000).is_err());
        assert!(validate_shipping_amount(Some("5.50"), "JPY", 1_000_000).is_err());
        assert!(validate_shipping_amount(Some("-5"), "USD", 1_000_000).is_err());
        assert!(validate_shipping_amount(Some("5,00"), "USD", 1_000_000).is_err());
        assert!(validate_shipping_amount(Some("50001"), "SATS", 50_000).is_err());
    }

    #[test]
    fn flat_shipping_single_and_cart_charge_math_and_ssr_html() {
        let quote = RateQuote {
            currency: "USD".into(),
            fiat_per_btc: 100_000.0,
            source: "test".into(),
            quoted_at: 1_700_000_000,
        };
        let mut mug = sample_link();
        mug.id = "pl_mug".into();
        mug.slug = "mug".into();
        mug.title = "Ceramic Mug".into();
        mug.currency = "USD".into();
        mug.fixed_amount = Some("19.99".into());
        mug.shipping_amount = Some("5.00".into());
        mug.allow_quantity = true;
        mug.max_quantity = 5;
        mug.require_contact = true;
        mug.kind = KIND_STORE.into();

        // Single-item checkout: flat shipping is charged ONCE regardless of quantity.
        let c1 =
            resolve_charge_with_qty(&mug, None, None, Some("1"), Some(&quote), 10_000_000).unwrap();
        assert_eq!(c1.fiat_amount.as_deref(), Some("24.99"));
        assert_eq!(c1.shipping_amount.as_deref(), Some("5.00"));
        assert_eq!(c1.amount_sats, 24_990);

        let c3 =
            resolve_charge_with_qty(&mug, None, None, Some("3"), Some(&quote), 10_000_000).unwrap();
        assert_eq!(c3.fiat_amount.as_deref(), Some("64.97")); // 3 * 19.99 + 5.00 exact!
        assert_eq!(c3.shipping_amount.as_deref(), Some("5.00"));
        assert_eq!(c3.amount_sats, 64_970);

        // Multi-item cart: highest configured flat shipping is charged ONCE across all items.
        let mut sticker = sample_link();
        sticker.id = "pl_st".into();
        sticker.slug = "sticker".into();
        sticker.title = "Sticker Pack".into();
        sticker.currency = "USD".into();
        sticker.fixed_amount = Some("4.00".into());
        sticker.shipping_amount = Some("2.00".into());
        sticker.allow_quantity = true;
        sticker.kind = KIND_STORE.into();

        let mut ebook = sample_link();
        ebook.id = "pl_eb".into();
        ebook.slug = "ebook".into();
        ebook.title = "Digital Guide".into();
        ebook.currency = "USD".into();
        ebook.fixed_amount = Some("10.00".into());
        ebook.shipping_amount = None;
        ebook.kind = KIND_STORE.into();

        let cart = resolve_cart_charge(
            &[(&mug, 2), (&sticker, 1), (&ebook, 1)],
            Some(&quote),
            10_000_000,
        )
        .unwrap();
        // Subtotal: 39.98 + 4.00 + 10.00 = 53.98; max shipping = 5.00; total = 58.98
        assert_eq!(cart.subtotal_display, "USD 53.98");
        assert_eq!(cart.shipping_amount.as_deref(), Some("5.00"));
        assert_eq!(cart.shipping_display.as_deref(), Some("USD 5.00"));
        assert_eq!(cart.total_display, "USD 58.98");
        assert_eq!(cart.fiat_amount.as_deref(), Some("58.98"));
        assert_eq!(cart.amount_sats, 58_980);

        // SATS single-item + cart shipping and single-item cart max_sats cap includes shipping.
        let mut sats_item = sample_link();
        sats_item.id = "pl_sats".into();
        sats_item.slug = "sats-mug".into();
        sats_item.title = "Sats Mug".into();
        sats_item.currency = "SATS".into();
        sats_item.fixed_amount = Some("20000".into());
        sats_item.shipping_amount = Some("5000".into());
        sats_item.allow_quantity = true;
        sats_item.max_sats = Some(46_000);
        sats_item.kind = KIND_STORE.into();

        let s2 =
            resolve_charge_with_qty(&sats_item, None, None, Some("2"), None, 10_000_000).unwrap();
        assert_eq!(s2.amount_sats, 45_000); // 2 * 20_000 + 5_000
        assert_eq!(s2.shipping_amount.as_deref(), Some("5000"));
        // 3 * 20_000 + 5_000 = 65_000 > 46_000 max_sats -> rejected.
        assert!(
            resolve_charge_with_qty(&sats_item, None, None, Some("3"), None, 10_000_000).is_err()
        );

        // Single-item cart enforces max_sats INCLUDING flat shipping (45_000 ok, 44_000 cap rejected).
        let mut tight_sats = sats_item.clone();
        tight_sats.max_sats = Some(44_000);
        assert!(resolve_cart_charge(&[(&tight_sats, 2)], None, 10_000_000).is_err());

        // SSR HTML renders flat shipping clearly on /pay, /pay/{slug}, and /pay/cart.
        let dir_html = render_directory_html_full(
            "Shop",
            None,
            &[mug.clone(), sticker.clone()],
            false,
            false,
            Some(1_700_000_000),
            Some(10_000_000),
        );
        assert!(dir_html.contains("+ USD 5.00 flat shipping"));
        assert!(dir_html.contains("data-shipping=\"5.00\""));

        let item_html = render_link_html("Shop", None, &mug, false, false, None);
        assert!(item_html.contains("+ USD 5.00 flat shipping (once per order)"));
        assert!(item_html.contains("data-shipping=\"5.00\""));
        assert!(item_html.contains("coordinate shipping"));

        // Fixed-quantity=1 page shows SSR total including shipping directly on the Pay button.
        let mut one_mug = mug.clone();
        one_mug.allow_quantity = false;
        let one_html = render_link_html("Shop", None, &one_mug, false, false, None);
        assert!(one_html.contains("Total: USD 24.99"));
        assert!(one_html.contains("Pay USD 24.99 with Bitcoin"));

        let review = vec![
            CartReviewItem {
                link: mug,
                quantity: 2,
                max_quantity: 5,
                unit_display: "USD 19.99".into(),
                line_total_display: "USD 39.98".into(),
                unit_minor: 1999,
                shipping_minor: 500,
                shipping_display: Some("USD 5.00".into()),
            },
            CartReviewItem {
                link: ebook,
                quantity: 1,
                max_quantity: 1,
                unit_display: "USD 10.00".into(),
                line_total_display: "USD 10.00".into(),
                unit_minor: 1000,
                shipping_minor: 0,
                shipping_display: None,
            },
        ];
        let cart_html = render_cart_html("Shop", None, &review, &[], RenderCartOpts::default());
        assert!(cart_html.contains("class=\"cart-breakdown\" id=\"cart-breakdown\""));
        assert!(cart_html.contains("Items subtotal"));
        assert!(cart_html.contains("USD 49.98"));
        assert!(cart_html.contains("Flat shipping (once per order)"));
        assert!(cart_html.contains("USD 5.00"));
        assert!(cart_html.contains("Pay USD 54.98 with Bitcoin"));
        assert!(cart_html.contains("data-shipping=\"5.00\""));
    }

    #[tokio::test]
    async fn flat_shipping_crud_orders_and_csv_roundtrip() {
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Ship Shop", None)?;
            let now = 1_700_000_000;

            // Variable-price page refuses flat shipping.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "tip-bad".into(),
                    title: "Tip".into(),
                    currency: "USD".into(),
                    allow_custom: true,
                    shipping_amount: Some("5.00".into()),
                    ..Default::default()
                },
                now,
            )
            .is_err());

            // SATS item whose price + shipping exceeds max_sats is refused.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "sats-over".into(),
                    title: "Over".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("40000".into()),
                    max_sats: Some(45_000),
                    shipping_amount: Some("6000".into()),
                    ..Default::default()
                },
                now,
            )
            .is_err());

            // Creating with flat shipping promotes to store item & canonicalizes amount.
            let link = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "poster".into(),
                    title: "Signed Poster".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("25".into()),
                    shipping_amount: Some("7.5".into()),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(link.shipping_amount.as_deref(), Some("7.50"));
            assert_eq!(link.kind, KIND_STORE);
            assert!(link.is_store_item());

            // Cannot switch back to simple while flat shipping is set.
            assert!(update(
                conn,
                &s.id,
                &link.id,
                UpdatePayLink {
                    kind: Some(KIND_SIMPLE.into()),
                    ..Default::default()
                },
                now + 10,
            )
            .is_err());

            // Update shipping to a new value, then clear with "0.00" -> None.
            let edited = update(
                conn,
                &s.id,
                &link.id,
                UpdatePayLink {
                    shipping_amount: Some(Some("9".into())),
                    ..Default::default()
                },
                now + 20,
            )?
            .unwrap();
            assert_eq!(edited.shipping_amount.as_deref(), Some("9.00"));

            let cleared = update(
                conn,
                &s.id,
                &link.id,
                UpdatePayLink {
                    shipping_amount: Some(Some("0.00".into())),
                    ..Default::default()
                },
                now + 30,
            )?
            .unwrap();
            assert_eq!(cleared.shipping_amount, None);

            // Order listing + CSV include formatted shipping_amount when stamped in metadata.
            let meta = format!(
                r#"{{"pay_link_id":"{}","pay_link_slug":"poster","pay_link_title":"Signed Poster","pay_link_qty":2,"pay_link_track_order":true,"pay_link_shipping_amount":"9.00","pay_link_shipping_currency":"USD"}}"#,
                link.id
            );
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
                 VALUES ('inv_ship_1', ?1, 'paid', 59000, 59000, 'USD', '59.00', 'ark_ship_1', '', ?2, ?3, ?3, 'pay_link', ?4, 'Signed Poster × 2')",
                params![s.id, now + 600, now + 40, meta],
            )?;
            let outcome = record_paid_sale_and_order(conn, &s.id, "inv_ship_1", &meta, now + 40)?;
            assert!(outcome.order_tracked);

            let orders = list_orders(conn, &s.id, 10)?;
            assert_eq!(orders.len(), 1);
            assert_eq!(orders[0].shipping_display.as_deref(), Some("USD 9.00"));

            let csv = export_orders_csv(conn, &s.id, false)?;
            assert!(csv.contains("inv_ship_1,USD 9.00,\r\n"));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn shipping_note_validation_crud_and_ssr_rendering() {
        // Validation trims ends, replaces control chars with spaces, returns None when blank,
        // and caps at MAX_SHIPPING_NOTE_LEN (160).
        assert_eq!(validate_shipping_note(None), None);
        assert_eq!(validate_shipping_note(Some("   \t\n  ")), None);
        assert_eq!(
            validate_shipping_note(Some(
                "  We only ship to\tthe continental 48 US states.\nEmail for elsewhere.  "
            )),
            Some("We only ship to the continental 48 US states. Email for elsewhere.".into())
        );
        let too_long = "a".repeat(MAX_SHIPPING_NOTE_LEN + 25);
        assert_eq!(
            validate_shipping_note(Some(&too_long))
                .unwrap()
                .chars()
                .count(),
            MAX_SHIPPING_NOTE_LEN
        );

        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Policy Shop", None)?;
            let now = 1_700_000_000;

            // Variable-price page rejects shipping_note on create.
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "tip-note-bad".into(),
                    title: "Tip".into(),
                    currency: "USD".into(),
                    allow_custom: true,
                    shipping_note: Some("US 48 states only".into()),
                    ..Default::default()
                },
                now,
            )
            .is_err());

            // Fixed-price page with free shipping (shipping_amount: None) + shipping_note
            // is accepted and promoted to Store item.
            let free_ship = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "free-ship-tee".into(),
                    title: "Bitcoin Tee".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("30.00".into()),
                    shipping_note: Some(
                        "Free shipping to the continental 48 US states — email for elsewhere."
                            .into(),
                    ),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(free_ship.shipping_amount, None);
            assert_eq!(
                free_ship.shipping_note.as_deref(),
                Some("Free shipping to the continental 48 US states — email for elsewhere.")
            );
            assert_eq!(free_ship.kind, KIND_STORE);
            assert!(free_ship.is_store_item());

            // Switching to Simple fails while shipping_note is still set.
            assert!(update(
                conn,
                &s.id,
                &free_ship.id,
                UpdatePayLink {
                    kind: Some(KIND_SIMPLE.into()),
                    ..Default::default()
                },
                now + 5,
            )
            .is_err());

            // Omitting shipping_note on PATCH preserves it; setting updates it; clearing removes it.
            let kept = update(
                conn,
                &s.id,
                &free_ship.id,
                UpdatePayLink {
                    title: Some("Bitcoin Tee v2".into()),
                    ..Default::default()
                },
                now + 10,
            )?
            .unwrap();
            assert_eq!(
                kept.shipping_note.as_deref(),
                Some("Free shipping to the continental 48 US states — email for elsewhere.")
            );

            let updated = update(
                conn,
                &s.id,
                &free_ship.id,
                UpdatePayLink {
                    shipping_note: Some(Some("Ships to US & Canada only.".into())),
                    ..Default::default()
                },
                now + 15,
            )?
            .unwrap();
            assert_eq!(
                updated.shipping_note.as_deref(),
                Some("Ships to US & Canada only.")
            );

            let cleared = update(
                conn,
                &s.id,
                &free_ship.id,
                UpdatePayLink {
                    shipping_note: Some(Some("   ".into())),
                    kind: Some(KIND_SIMPLE.into()),
                    ..Default::default()
                },
                now + 20,
            )?
            .unwrap();
            assert_eq!(cleared.shipping_note, None);
            assert_eq!(cleared.kind, KIND_SIMPLE);

            // Variable-price page also rejects adding shipping_note via update().
            let tip = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "tip-jar".into(),
                    title: "Tip Jar".into(),
                    currency: "USD".into(),
                    allow_custom: true,
                    ..Default::default()
                },
                now + 25,
            )?;
            assert!(update(
                conn,
                &s.id,
                &tip.id,
                UpdatePayLink {
                    shipping_note: Some(Some("US only".into())),
                    ..Default::default()
                },
                now + 30,
            )
            .is_err());

            Ok(())
        })
        .await
        .unwrap();

        // Single-item SSR rendering across all 3 fixed-price branches + HTML escaping.
        let mut qty_item = sample_link();
        qty_item.slug = "poster".into();
        qty_item.title = "Signed Poster".into();
        qty_item.fixed_amount = Some("20.00".into());
        qty_item.shipping_amount = Some("5.00".into());
        qty_item.shipping_note = Some("US <48> states only & email for international.".into());
        qty_item.allow_quantity = true;
        qty_item.max_quantity = 5;
        qty_item.require_contact = true;

        let qty_html = render_link_html("Shop", None, &qty_item, false, false, None);
        assert!(qty_html.contains(
            "<div class=\"ship-reqs\">US &lt;48&gt; states only &amp; email for international.</div>"
        ));
        assert!(!qty_html.contains("<48>"));

        let mut single_ship = qty_item.clone();
        single_ship.allow_quantity = false;
        let single_ship_html = render_link_html("Shop", None, &single_ship, false, false, None);
        assert!(single_ship_html.contains(
            "<div class=\"ship-reqs\">US &lt;48&gt; states only &amp; email for international.</div>"
        ));

        let mut free_ship_item = single_ship.clone();
        free_ship_item.shipping_amount = None;
        let free_ship_html = render_link_html("Shop", None, &free_ship_item, false, false, None);
        assert!(free_ship_html.contains(
            "<div class=\"ship-reqs\">US &lt;48&gt; states only &amp; email for international.</div>"
        ));
        assert!(free_ship_html.contains("coordinate shipping"));

        // Cart SSR rendering: identical notes deduplicate to 1 clean line.
        let mut hoodie_same = qty_item.clone();
        hoodie_same.slug = "hoodie".into();
        hoodie_same.title = "Bitcoin Hoodie".into();
        hoodie_same.fixed_amount = Some("45.00".into());
        hoodie_same.shipping_amount = Some("8.00".into());
        let review_same = vec![
            CartReviewItem {
                link: qty_item.clone(),
                quantity: 1,
                max_quantity: 5,
                unit_display: "USD 20.00".into(),
                line_total_display: "USD 20.00".into(),
                unit_minor: 2000,
                shipping_minor: 500,
                shipping_display: Some("USD 5.00".into()),
            },
            CartReviewItem {
                link: hoodie_same.clone(),
                quantity: 1,
                max_quantity: 5,
                unit_display: "USD 45.00".into(),
                line_total_display: "USD 45.00".into(),
                unit_minor: 4500,
                shipping_minor: 800,
                shipping_display: Some("USD 8.00".into()),
            },
        ];
        let cart_same =
            render_cart_html("Shop", None, &review_same, &[], RenderCartOpts::default());
        assert!(cart_same.contains(
            "<div class=\"ship-reqs\" id=\"cart-ship-reqs\"><p>US &lt;48&gt; states only &amp; email for international.</p></div>"
        ));
        assert!(cart_same.contains(
            "data-shipping-note=\"US &lt;48&gt; states only &amp; email for international.\""
        ));

        // Distinct notes label each note with its item title(s).
        let mut hoodie_diff = hoodie_same;
        hoodie_diff.shipping_note = Some("Ships worldwide via tracked post.".into());
        let review_diff = vec![
            review_same[0].clone(),
            CartReviewItem {
                link: hoodie_diff,
                ..review_same[1].clone()
            },
        ];
        let cart_diff =
            render_cart_html("Shop", None, &review_diff, &[], RenderCartOpts::default());
        assert!(cart_diff.contains(
            "<p>Signed Poster: US &lt;48&gt; states only &amp; email for international.</p><p>Bitcoin Hoodie: Ships worldwide via tracked post.</p>"
        ));

        // Items without any shipping_note render a hidden #cart-ship-reqs container.
        let mut plain_item = qty_item;
        plain_item.shipping_amount = None;
        plain_item.shipping_note = None;
        let review_none = vec![CartReviewItem {
            link: plain_item,
            quantity: 1,
            max_quantity: 5,
            unit_display: "USD 20.00".into(),
            line_total_display: "USD 20.00".into(),
            unit_minor: 2000,
            shipping_minor: 0,
            shipping_display: None,
        }];
        let cart_none =
            render_cart_html("Shop", None, &review_none, &[], RenderCartOpts::default());
        assert!(cart_none.contains("<div class=\"ship-reqs hidden\" id=\"cart-ship-reqs\"></div>"));
    }

    #[test]
    fn mutation_gap_boundaries_validators_math_and_formatting() {
        // validate_contact_handle (shard 4): nprofile vs nostr:nprofile, exact len 128 vs 129,
        // whitespace/control/non-ASCII rejection, and X profile URL character/length checks.
        let err_np = validate_contact_handle("nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p").unwrap_err();
        assert!(err_np.to_string().contains("not an nprofile1"));
        let err_nostr_np = validate_contact_handle("nostr:nprofile1abc").unwrap_err();
        assert!(err_nostr_np.to_string().contains("not an nprofile1"));

        let pad_128 = format!(
            "https://x.com/sat_1?{}",
            "a".repeat(MAX_CONTACT_HANDLE_LEN - 20)
        );
        assert_eq!(pad_128.len(), MAX_CONTACT_HANDLE_LEN);
        assert_eq!(validate_contact_handle(&pad_128).unwrap(), "@sat_1");
        let pad_129 = format!("{pad_128}a");
        assert_eq!(pad_129.len(), MAX_CONTACT_HANDLE_LEN + 1);
        assert!(validate_contact_handle(&pad_129).is_err());

        assert!(validate_contact_handle("@sat oshi").is_err());
        assert!(validate_contact_handle("@sat\x07oshi").is_err());
        assert!(validate_contact_handle("@satöshi").is_err());
        assert!(validate_contact_handle("https://x.com/bad-dash").is_err());
        assert_eq!(
            validate_contact_handle("https://x.com/user_name_12345").unwrap(),
            "@user_name_12345"
        );
        assert!(validate_contact_handle("https://x.com/user_name_123456").is_err());

        // validate_return_url (shard 4): leading slash, whitespace, backslash, and port bounds.
        assert!(validate_return_url(Some("/relative/thanks")).is_err());
        assert!(validate_return_url(Some("example.com/a b")).is_err());
        assert!(validate_return_url(Some("example.com\\thanks")).is_err());
        assert_eq!(
            validate_return_url(Some("example.com:8443/ok"))
                .unwrap()
                .as_deref(),
            Some("https://example.com:8443/ok")
        );
        assert!(validate_return_url(Some("example.com:/ok")).is_err());
        assert!(validate_return_url(Some("example.com:0/ok")).is_err());
        assert!(validate_return_url(Some("example.com:65536/ok")).is_err());
        assert!(validate_return_url(Some("example.com:12a/ok")).is_err());
        assert!(validate_return_url(Some("example.com:123456/ok")).is_err());

        // validate_slug (shard 5): exact MAX_SLUG_LEN (48) accepted, 49 rejected.
        let slug48 = "a".repeat(MAX_SLUG_LEN);
        assert_eq!(validate_slug(&slug48).unwrap(), slug48);
        assert!(validate_slug(&"a".repeat(MAX_SLUG_LEN + 1)).is_err());

        // strip_thousands_commas & validate_amount_str (shard 5): comma groups, len 24 vs 25, non-digit parts.
        assert_eq!(strip_thousands_commas("123,456").as_deref(), Some("123456"));
        assert_eq!(strip_thousands_commas("1234,567"), None);
        assert_eq!(strip_thousands_commas(",500"), None);
        assert_eq!(strip_thousands_commas("1a,500"), None);
        let fiat24 = format!("1{}", "0".repeat(20) + ".00");
        assert_eq!(fiat24.len(), 24);
        assert!(validate_amount_str(&fiat24, false).is_ok());
        assert!(validate_amount_str(&format!("0{fiat24}"), false).is_err());
        assert!(validate_amount_str("12a.50", false).is_err());
        assert!(validate_amount_str("12.", false).is_err());
        assert!(validate_amount_str("12.345", false).is_err());
        assert!(validate_amount_str("12.3a", false).is_err());

        // effective_max_quantity_with_cap & effective_cart_max_quantity (shards 6, 7): zero/negative guards.
        let now = 1_764_000_000;
        let mut sats_zero = sample_link();
        sats_zero.currency = "SATS".into();
        sats_zero.fixed_amount = Some("0".into());
        sats_zero.allow_quantity = true;
        sats_zero.max_quantity = 5;
        assert_eq!(
            effective_max_quantity_with_cap(&sats_zero, None, Some(100_000)),
            5
        );
        assert_eq!(
            effective_cart_max_quantity(&sats_zero, now, Some(100_000)),
            0
        );
        sats_zero.fixed_amount = Some("5000".into());
        assert_eq!(
            effective_max_quantity_with_cap(&sats_zero, None, Some(0)),
            5
        );
        assert_eq!(effective_cart_max_quantity(&sats_zero, now, Some(0)), 0);

        // multiply_fiat_amount & amount_to_minor_units & resolve_charge_with_qty exact floor (shards 6, 7).
        assert!(multiply_fiat_amount("JPY", "", 1).is_err());
        assert!(multiply_fiat_amount("JPY", "10a", 1).is_err());
        assert!(multiply_fiat_amount("USD", "0.00", 1).is_err());
        assert!(amount_to_minor_units("SATS", "").is_err());
        assert!(amount_to_minor_units("SATS", "12a").is_err());
        assert!(amount_to_minor_units("SATS", "0").is_err());
        assert_eq!(
            amount_to_minor_units("SATS", &crate::invoice::MAX_INVOICE_SATS.to_string()).unwrap(),
            i128::from(crate::invoice::MAX_INVOICE_SATS)
        );
        assert!(
            amount_to_minor_units("SATS", &(crate::invoice::MAX_INVOICE_SATS + 1).to_string())
                .is_err()
        );
        assert!(amount_to_minor_units("JPY", "").is_err());
        assert!(amount_to_minor_units("JPY", "10a").is_err());
        assert!(amount_to_minor_units("USD", "1.2.3").is_err());
        assert!(amount_to_minor_units("USD", ".50").is_err());
        assert!(amount_to_minor_units("USD", "1a.50").is_err());
        // Shard 8: 1-decimal fiat (* 10) and rejecting 3-digit fraction (`len == 2 && all_digit`).
        assert_eq!(amount_to_minor_units("USD", "12.5").unwrap(), 1250);
        assert!(amount_to_minor_units("USD", "12.123").is_err());

        // Shard 8: parse_cart_spec exact 2048 vs 2049 length and rejecting signed "+2".
        let spec_2048 = format!("{}a:1", ",".repeat(2045));
        assert_eq!(spec_2048.len(), 2048);
        assert_eq!(parse_cart_spec(&spec_2048).unwrap().len(), 1);
        let spec_2049 = format!("{}a:1", ",".repeat(2046));
        assert_eq!(spec_2049.len(), 2049);
        assert!(parse_cart_spec(&spec_2049).is_err());
        assert!(parse_cart_spec("coffee:+2").is_err());

        // Shard 8: bolt11_description_for_label exact 160-byte UTF-8 truncation boundary.
        let ascii_161 = "a".repeat(MAX_BOLT11_DESC_BYTES + 1);
        let trunc_ascii = bolt11_description_for_label(&ascii_161);
        assert_eq!(trunc_ascii.len(), MAX_BOLT11_DESC_BYTES);
        assert_eq!(trunc_ascii, format!("{}…", "a".repeat(157)));
        let emoji_162 = "☕".repeat(54); // 162 bytes (3 bytes each)
        let trunc_emoji = bolt11_description_for_label(&emoji_162);
        assert_eq!(trunc_emoji, format!("{}…", "☕".repeat(52)));

        // Shard 8: resolve_cart_charge exact MAX_CART_ITEMS (20) allowed, 21 rejected.
        let cart_links_21: Vec<PayLink> = (0..=MAX_CART_ITEMS)
            .map(|i| {
                let mut l = sample_link();
                l.id = format!("pl_cap_{i}");
                l.slug = format!("cap-{i}");
                l.title = format!("Cap {i}");
                l.currency = "SATS".into();
                l.fixed_amount = Some("1000".into());
                l.min_sats = 1000;
                l.kind = KIND_STORE.into();
                l
            })
            .collect();
        let pairs_20: Vec<(&PayLink, u32)> = cart_links_21[..MAX_CART_ITEMS]
            .iter()
            .map(|l| (l, 1))
            .collect();
        assert_eq!(
            resolve_cart_charge(&pairs_20, None, 10_000_000)
                .unwrap()
                .amount_sats,
            20_000
        );
        let pairs_21: Vec<(&PayLink, u32)> = cart_links_21.iter().map(|l| (l, 1)).collect();
        assert!(resolve_cart_charge(&pairs_21, None, 10_000_000).is_err());

        let mut floor_link = sample_link();
        floor_link.currency = "SATS".into();
        floor_link.fixed_amount = Some("2000".into());
        floor_link.min_sats = 2000;
        let exact_floor =
            resolve_charge_with_qty(&floor_link, None, None, None, None, 100_000).unwrap();
        assert_eq!(exact_floor.amount_sats, 2000);

        // format_fiat_amount & safe_image_src (shard 13).
        assert_eq!(format_fiat_amount("JPY", ""), "");
        assert_eq!(format_fiat_amount("JPY", "12a"), "12a");
        assert_eq!(format_fiat_amount("USD", "01.25"), "1.25");
        assert_eq!(format_fiat_amount("USD", "01.2a"), "01.2a");

        let mut img_link = sample_link();
        img_link.image_version = Some("a".repeat(32));
        assert!(safe_image_src(&img_link).is_some());
        img_link.image_version = Some("a".repeat(33));
        assert!(safe_image_src(&img_link).is_none());
        img_link.image_version = Some(String::new());
        assert!(safe_image_src(&img_link).is_none());
        img_link.image_version = Some("ABCDEF01".into());
        assert!(safe_image_src(&img_link).is_none());
    }

    #[tokio::test]
    async fn mutation_gap_update_oversold_and_cart_settlement_boundaries() {
        let db = crate::db::Db::open(":memory:").unwrap();
        db.call(|conn| {
            let now = 1_764_000_000;
            let (s, _, _) = crate::store::create(conn, "Boundary Shop", None)?;

            // 1. SATS update accepts exact min_sats and exact max_sats (ceiling), rejects outside.
            let sats_link = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "sats-bound".into(),
                    title: "Sats Bound".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("5000".into()),
                    min_sats: Some(2000),
                    max_sats: Some(10_000),
                    allow_custom: false,
                    allow_quantity: true,
                    stock_limit: Some(3),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    fixed_amount: Some("2000".into()),
                    ..Default::default()
                },
                now + 1
            )?
            .is_some());
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    fixed_amount: Some("10000".into()),
                    ..Default::default()
                },
                now + 2
            )?
            .is_some());
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    fixed_amount: Some("1999".into()),
                    ..Default::default()
                },
                now + 3
            )
            .is_err());
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    fixed_amount: Some("10001".into()),
                    ..Default::default()
                },
                now + 4
            )
            .is_err());

            // 2. is_oversold_by_id & stock_limit == sold_count boundary.
            conn.execute(
                "UPDATE pay_links SET sold_count = 3 WHERE id = ?1",
                params![&sats_link.id],
            )?;
            assert!(!is_oversold_by_id(conn, &s.id, &sats_link.id)?);
            // Raising limit to 5 then lowering back to exact sold_count (3) succeeds; 2 fails.
            update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    stock_limit: Some(Some(5)),
                    ..Default::default()
                },
                now + 5,
            )?;
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    stock_limit: Some(Some(3)),
                    ..Default::default()
                },
                now + 6
            )?
            .is_some());
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    stock_limit: Some(Some(2)),
                    ..Default::default()
                },
                now + 7
            )
            .is_err());

            // Switching to simple must fail when ONLY one store feature remains on.
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    kind: Some(KIND_SIMPLE.into()),
                    stock_limit: Some(None),
                    require_contact: Some(false),
                    allow_quantity: Some(true),
                    ..Default::default()
                },
                now + 8
            )
            .is_err());
            assert!(update(
                conn,
                &s.id,
                &sats_link.id,
                UpdatePayLink {
                    kind: Some(KIND_SIMPLE.into()),
                    stock_limit: Some(Some(5)),
                    require_contact: Some(false),
                    allow_quantity: Some(false),
                    ..Default::default()
                },
                now + 9
            )
            .is_err());

            // 3. record_paid_sale_and_order with line_items (shard 11):
            //    - 1-item simple link (no store flags, no pay_link_track_order) -> NO fulfillment row!
            //    - 2-item simple links (no pay_link_track_order) -> line_items.len() > 1 forces fulfillment!
            //    - 1-item link with each individual store flag (kind=store, require_contact, stock_limit, allow_quantity)
            //      forces fulfillment, and sold_count == stock_limit is NOT oversold while sold_count > stock_limit IS.
            let simple_a = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "simple-a".into(),
                    title: "Simple A".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("5.00".into()),
                    allow_custom: false,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            let simple_b = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "simple-b".into(),
                    title: "Simple B".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("6.00".into()),
                    allow_custom: false,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;

            let make_inv = |c: &Connection, id: &str, ark: &str| -> Result<(), AppError> {
                crate::invoice::insert(
                    c,
                    &crate::invoice::NewInvoice {
                        id: id.into(),
                        store_id: s.id.clone(),
                        order_id: None,
                        amount_sats: 5_000,
                        fiat_currency: Some("USD".into()),
                        fiat_amount: Some("5.00".into()),
                        rate: Some("100000.00".into()),
                        rate_source: Some("test".into()),
                        rate_locked_at: Some(now),
                        ark_address: ark.into(),
                        expires_at: now + 900,
                        confs_required: 1,
                        metadata_json: "{}".into(),
                    },
                )?;
                c.execute(
                    "UPDATE invoices SET source = 'pay_link', status = 'paid', paid_sats = 5000, paid_at = ?2 WHERE id = ?1",
                    params![id, now],
                )?;
                Ok(())
            };

            // 1-item simple link -> is_store_link stays false -> no fulfillment created.
            make_inv(conn, "inv_li_simple1", "tark1lisimple1")?;
            store_invoice_line_items(
                conn,
                &s.id,
                "inv_li_simple1",
                &[StoredLineItem {
                    pay_link_id: Some(simple_a.id.clone()),
                    slug: "simple-a".into(),
                    title: "Simple A".into(),
                    currency: "USD".into(),
                    unit_amount: "5.00".into(),
                    unit_amount_minor: 500,
                    quantity: 1,
                    line_total_display: "USD 5.00".into(),
                }],
            )?;
            let out_s1 = record_paid_sale_and_order(conn, &s.id, "inv_li_simple1", "{}", now)?;
            assert!(!out_s1.oversold);
            assert!(!out_s1.order_tracked);

            // 2-item cart of simple links -> line_items.len() > 1 -> order_tracked = true!
            make_inv(conn, "inv_li_simple2", "tark1lisimple2")?;
            store_invoice_line_items(
                conn,
                &s.id,
                "inv_li_simple2",
                &[
                    StoredLineItem {
                        pay_link_id: Some(simple_a.id.clone()),
                        slug: "simple-a".into(),
                        title: "Simple A".into(),
                        currency: "USD".into(),
                        unit_amount: "5.00".into(),
                        unit_amount_minor: 500,
                        quantity: 1,
                        line_total_display: "USD 5.00".into(),
                    },
                    StoredLineItem {
                        pay_link_id: Some(simple_b.id.clone()),
                        slug: "simple-b".into(),
                        title: "Simple B".into(),
                        currency: "USD".into(),
                        unit_amount: "6.00".into(),
                        unit_amount_minor: 600,
                        quantity: 1,
                        line_total_display: "USD 6.00".into(),
                    },
                ],
            )?;
            let out_s2 = record_paid_sale_and_order(conn, &s.id, "inv_li_simple2", "{}", now)?;
            assert!(!out_s2.oversold);
            assert!(out_s2.order_tracked);

            // Test each individual store flag on a 1-item line_items invoice (kind, require_contact, stock_limit, allow_quantity)
            // plus exact stock_limit == sold_count (not oversold) vs sold_count > stock_limit (oversold).
            for (idx, (kind_val, req_contact, stock_lim, allow_qty)) in [
                ("store", 0_i64, None::<i64>, 0_i64),
                ("simple", 1_i64, None::<i64>, 0_i64),
                ("simple", 0_i64, Some(1_i64), 0_i64),
                ("simple", 0_i64, None::<i64>, 1_i64),
            ]
            .into_iter()
            .enumerate()
            {
                let slug = format!("flag-{idx}");
                let lnk = create(
                    conn,
                    &s.id,
                    CreatePayLink {
                        slug: slug.clone(),
                        title: format!("Flag {idx}"),
                        currency: "USD".into(),
                        fixed_amount: Some("5.00".into()),
                        allow_custom: false,
                        kind: KIND_SIMPLE.into(),
                        ..Default::default()
                    },
                    now,
                )?;
                conn.execute(
                    "UPDATE pay_links
                     SET kind = ?1, require_contact = ?2, stock_limit = ?3, allow_quantity = ?4
                     WHERE id = ?5",
                    params![kind_val, req_contact, stock_lim, allow_qty, &lnk.id],
                )?;
                let inv_id = format!("inv_flag_{idx}");
                make_inv(conn, &inv_id, &format!("tark1flag{idx}"))?;
                store_invoice_line_items(
                    conn,
                    &s.id,
                    &inv_id,
                    &[StoredLineItem {
                        pay_link_id: Some(lnk.id.clone()),
                        slug: slug.clone(),
                        title: format!("Flag {idx}"),
                        currency: "USD".into(),
                        unit_amount: "5.00".into(),
                        unit_amount_minor: 500,
                        quantity: 1,
                        line_total_display: "USD 5.00".into(),
                    }],
                )?;
                let out = record_paid_sale_and_order(conn, &s.id, &inv_id, "{}", now)?;
                assert!(
                    out.order_tracked,
                    "flag {idx} (kind={kind_val}, contact={req_contact}, stock={stock_lim:?}, qty={allow_qty}) must create order"
                );
                assert!(
                    !out.oversold,
                    "exact sold_count == stock_limit (1) must not be oversold"
                );

                if idx == 2 {
                    // Second sale pushes sold_count to 2 > stock_limit 1 -> oversold!
                    make_inv(conn, "inv_flag_2_over", "tark1flag2over")?;
                    store_invoice_line_items(
                        conn,
                        &s.id,
                        "inv_flag_2_over",
                        &[StoredLineItem {
                            pay_link_id: Some(lnk.id.clone()),
                            slug,
                            title: "Flag 2".into(),
                            currency: "USD".into(),
                            unit_amount: "5.00".into(),
                            unit_amount_minor: 500,
                            quantity: 1,
                            line_total_display: "USD 5.00".into(),
                        }],
                    )?;
                    let out_over =
                        record_paid_sale_and_order(conn, &s.id, "inv_flag_2_over", "{}", now)?;
                    assert!(out_over.oversold);
                    assert!(is_oversold_by_id(conn, &s.id, &lnk.id)?);
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mutation_gap_domain_escape_csv_create_and_cart_bounds() {
        // 1. valid_ascii_domain boundaries (shard 3).
        assert!(!valid_ascii_domain(""));
        assert!(!valid_ascii_domain("localhost"));
        assert!(!valid_ascii_domain(".example.com"));
        assert!(!valid_ascii_domain("example.com."));
        assert!(!valid_ascii_domain("a..example.com"));
        assert!(!valid_ascii_domain("-bad.example.com"));
        assert!(!valid_ascii_domain("bad-.example.com"));
        assert!(!valid_ascii_domain("bad_label.example.com"));
        assert!(!valid_ascii_domain("example.a"));
        assert!(!valid_ascii_domain("example.xn--a"));
        assert!(!valid_ascii_domain("example.xn--a-b"));
        // 3+ labels must be accepted (kills `<` -> `>` in `labels.len() < 2`).
        assert!(valid_ascii_domain("shop.sub.example.com"));
        assert!(valid_ascii_domain("example.io"));
        assert!(valid_ascii_domain("example.xn--p1ai"));
        // Exact label length boundary: 63 accepted, 64 rejected.
        let lbl63 = "a".repeat(63);
        let lbl64 = "a".repeat(64);
        assert!(valid_ascii_domain(&format!("{lbl63}.com")));
        assert!(!valid_ascii_domain(&format!("{lbl64}.com")));
        // Exact domain length boundary: 253 accepted, 254 rejected.
        // 63 + 1 + 63 + 1 + 63 + 1 + 57 + 1 + 3 = 253
        let d253 = format!("{lbl63}.{lbl63}.{lbl63}.{}.com", "b".repeat(57));
        assert_eq!(d253.len(), 253);
        assert!(valid_ascii_domain(&d253));
        let d254 = format!("{lbl63}.{lbl63}.{lbl63}.{}.com", "b".repeat(58));
        assert_eq!(d254.len(), 254);
        assert!(!valid_ascii_domain(&d254));

        // 2. escape_html escapes `&` as well as `< > " '` (shard 12).
        assert_eq!(
            escape_html("A & B <tag> \"q\" 's'"),
            "A &amp; B &lt;tag&gt; &quot;q&quot; &#39;s&#39;"
        );

        // 3. render_orders_csv exact boundaries (shard 12):
        //    - meta_qty == 1 uses plain `meta_title` as default_label (so a buyer note literally
        //      equal to `"Mug × 1"` is preserved, while `"Mug"` is stripped as default label).
        //    - `line_items.len() == 1` outputs `only.title` (not `"title × qty"`).
        //    - `raw_note` matching `default_label` (`"Mug × 2"`) is stripped, while a custom note
        //      is kept.
        let csv_rows = vec![
            OrdersCsvRow {
                invoice_id: "inv_q1".into(),
                handled_at: None,
                status: "paid".into(),
                amount_sats: 10_000,
                paid_sats: 10_000,
                fiat_currency: Some("USD".into()),
                fiat_amount: Some("10.00".into()),
                paid_at_ts: 1_700_000_000,
                meta_raw: r#"{"pay_link_slug":"mug","pay_link_title":"Mug","pay_link_qty":1}"#
                    .into(),
                raw_note: Some("Mug × 1".into()),
                contact_enc: None,
                receipt_id: None,
                line_items: vec![OrdersCsvLineItem {
                    title: "Mug".into(),
                    slug: "mug".into(),
                    quantity: 1,
                }],
            },
            OrdersCsvRow {
                invoice_id: "inv_q2_default".into(),
                handled_at: None,
                status: "paid".into(),
                amount_sats: 20_000,
                paid_sats: 20_000,
                fiat_currency: Some("USD".into()),
                fiat_amount: Some("20.00".into()),
                paid_at_ts: 1_700_000_010,
                meta_raw: r#"{"pay_link_slug":"mug","pay_link_title":"Mug","pay_link_qty":2}"#
                    .into(),
                raw_note: Some("Mug × 2".into()),
                contact_enc: None,
                receipt_id: None,
                line_items: vec![],
            },
            OrdersCsvRow {
                invoice_id: "inv_q2_title".into(),
                handled_at: None,
                status: "paid".into(),
                amount_sats: 20_000,
                paid_sats: 20_000,
                fiat_currency: Some("USD".into()),
                fiat_amount: Some("20.00".into()),
                paid_at_ts: 1_700_000_020,
                meta_raw: r#"{"pay_link_slug":"mug","pay_link_title":"Mug","pay_link_qty":2}"#
                    .into(),
                raw_note: Some("Mug".into()),
                contact_enc: None,
                receipt_id: None,
                line_items: vec![],
            },
        ];
        let csv_out = render_orders_csv("st_csv", &csv_rows);
        let csv_lines: Vec<&str> = csv_out
            .trim_start_matches('\u{feff}')
            .split("\r\n")
            .collect();
        // Row 1: single line item -> title is "Mug" (not "Mug × 1"), note "Mug × 1" is preserved!
        assert!(
            csv_lines[1].ends_with(",Mug,mug,1,paid,10000,10000,USD,10.00,,,Mug × 1,inv_q1,,"),
            "{}",
            csv_lines[1]
        );
        // Row 2: note == default_label ("Mug × 2") -> stripped to empty!
        assert!(
            csv_lines[2].ends_with(",,,inv_q2_default,,"),
            "{}",
            csv_lines[2]
        );
        // Row 3: note == meta_title ("Mug") -> stripped to empty!
        assert!(
            csv_lines[3].ends_with(",,,inv_q2_title,,"),
            "{}",
            csv_lines[3]
        );

        // 4. resolve_cart_charge exact min_floor and ceiling equality boundaries (shard 9).
        let mut exact_sats = sample_link();
        exact_sats.id = "pl_exact".into();
        exact_sats.slug = "exact".into();
        exact_sats.title = "Exact".into();
        exact_sats.currency = "SATS".into();
        exact_sats.fixed_amount = Some("5000".into());
        exact_sats.min_sats = 5_000;
        exact_sats.max_sats = Some(5_000);
        exact_sats.kind = KIND_STORE.into();
        let exact_res = resolve_cart_charge(&[(&exact_sats, 1)], None, 5_000).unwrap();
        assert_eq!(exact_res.amount_sats, 5_000);

        // 5. create() boundaries (shard 9):
        //    - whitespace-only fixed_amount treated as None when allow_custom = true
        //    - individual store-promotion flags (kind=store alone, stock_limit alone, allow_quantity alone)
        //    - min_sats == MAX_INVOICE_SATS allowed, MAX_INVOICE_SATS + 1 rejected
        //    - max_sats == min_sats allowed, max_sats < min_sats rejected
        //    - SATS fixed_amount == max_sats allowed, max_sats + 1 rejected
        let db = Db::open(":memory:").unwrap();
        db.call(|conn| {
            let (s, _, _) = store::create(conn, "Create Bounds Shop", None)?;
            let now = 1_700_000_000;

            let ws_fixed = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "ws-fixed".into(),
                    title: "WS Fixed".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("   ".into()),
                    allow_custom: true,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(ws_fixed.fixed_amount, None);
            assert_eq!(ws_fixed.kind, KIND_SIMPLE);

            // Individual store-promotion flags (with all other store flags off):
            let by_kind = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "by-kind".into(),
                    title: "By Kind".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10".into()),
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(by_kind.kind, KIND_STORE);

            let by_stock = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "by-stock".into(),
                    title: "By Stock".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10".into()),
                    stock_limit: Some(5),
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(by_stock.kind, KIND_STORE);

            let by_qty = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "by-qty".into(),
                    title: "By Qty".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("10".into()),
                    allow_quantity: true,
                    kind: KIND_SIMPLE.into(),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(by_qty.kind, KIND_STORE);

            // min_sats == MAX_INVOICE_SATS allowed; +1 rejected.
            let max_min = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "max-min".into(),
                    title: "Max Min".into(),
                    currency: "USD".into(),
                    allow_custom: true,
                    min_sats: Some(crate::invoice::MAX_INVOICE_SATS),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(max_min.min_sats, crate::invoice::MAX_INVOICE_SATS);
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "over-max-min".into(),
                    title: "Over Max Min".into(),
                    currency: "USD".into(),
                    allow_custom: true,
                    min_sats: Some(crate::invoice::MAX_INVOICE_SATS + 1),
                    ..Default::default()
                },
                now,
            )
            .is_err());

            // max_sats == min_sats AND SATS fixed_amount == max_sats allowed; max_sats < min_sats rejected.
            let eq_bounds = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "eq-bounds".into(),
                    title: "Eq Bounds".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("5000".into()),
                    min_sats: Some(5_000),
                    max_sats: Some(5_000),
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(eq_bounds.min_sats, 5_000);
            assert_eq!(eq_bounds.max_sats, Some(5_000));
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "bad-max".into(),
                    title: "Bad Max".into(),
                    currency: "SATS".into(),
                    allow_custom: true,
                    min_sats: Some(5_000),
                    max_sats: Some(4_999),
                    ..Default::default()
                },
                now,
            )
            .is_err());
            assert!(create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "bad-sats-hi".into(),
                    title: "Bad Sats Hi".into(),
                    currency: "SATS".into(),
                    fixed_amount: Some("5001".into()),
                    min_sats: Some(5_000),
                    max_sats: Some(5_000),
                    ..Default::default()
                },
                now,
            )
            .is_err());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn custom_questions_validation_answers_orders_and_ssr() {
        // Reject > 5 questions, blank labels, bad kind, and < 2 dropdown choices.
        let six: Vec<CustomQuestion> = (1..=6)
            .map(|i| CustomQuestion {
                id: String::new(),
                label: format!("Q{i}"),
                kind: "text".into(),
                options: vec![],
                required: false,
            })
            .collect();
        assert!(validate_custom_questions(&six).is_err());
        assert!(validate_custom_questions(&[CustomQuestion {
            id: String::new(),
            label: "   ".into(),
            kind: "text".into(),
            options: vec![],
            required: true,
        }])
        .is_err());
        assert!(validate_custom_questions(&[CustomQuestion {
            id: String::new(),
            label: "Size".into(),
            kind: "select".into(),
            options: vec!["Large".into(), "large".into()],
            required: true,
        }])
        .is_err());

        let valid = validate_custom_questions(&[
            CustomQuestion {
                id: String::new(),
                label: "T-shirt size".into(),
                kind: "select".into(),
                options: vec!["S".into(), "M".into(), "L".into()],
                required: true,
            },
            CustomQuestion {
                id: String::new(),
                label: "Engraving text".into(),
                kind: "text".into(),
                options: vec![],
                required: false,
            },
        ])
        .unwrap();
        assert!(valid[0].id.starts_with("q_") && is_valid_question_id(&valid[0].id));
        assert!(valid[1].id.starts_with("q_") && is_valid_question_id(&valid[1].id));
        assert_ne!(valid[0].id, valid[1].id);

        let db = Db::open(":memory:").unwrap();
        let now = 1_770_000_000;
        db.call(move |conn| {
            let (s, _, _) = store::create(conn, "Merch Shop", None)?;
            let link = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "btc-tee".into(),
                    title: "Bitcoin Tee".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("30.00".into()),
                    custom_questions: valid.clone(),
                    ..Default::default()
                },
                now,
            )?;
            // Custom questions automatically promote to Store order tracking.
            assert_eq!(link.kind, KIND_STORE);
            assert_eq!(link.custom_questions.len(), 2);

            let q0 = &link.custom_questions[0].id;
            let q1 = &link.custom_questions[1].id;

            // Missing required answer fails; invalid dropdown choice fails; valid succeeds.
            let empty_map = HashMap::new();
            assert!(validate_question_answers(&link, &empty_map, false).is_err());
            let mut bad_opt = HashMap::new();
            bad_opt.insert(format!("q_{q0}"), "XXXL".into());
            assert!(validate_question_answers(&link, &bad_opt, false).is_err());

            let mut good = HashMap::new();
            good.insert(format!("q_{q0}"), "L".into());
            good.insert(format!("q_{q1}"), "21M".into());
            let answers = validate_question_answers(&link, &good, false)?;
            assert_eq!(answers.len(), 2);
            assert_eq!(answers[0].label, "T-shirt size");
            assert_eq!(answers[0].value, "L");
            assert_eq!(answers[1].value, "21M");

            // Cart-prefixed validation preserves item_slug and item_title.
            let mut cart_fields = HashMap::new();
            cart_fields.insert(format!("q_btc-tee__{q0}"), "M".into());
            let cart_answers = validate_question_answers(&link, &cart_fields, true)?;
            assert_eq!(cart_answers.len(), 1);
            assert_eq!(cart_answers[0].item_slug.as_deref(), Some("btc-tee"));
            assert_eq!(cart_answers[0].item_title.as_deref(), Some("Bitcoin Tee"));

            // Orders & CSV surface answers cleanly and neutralize formulas.
            let mut formula_answers = answers.clone();
            formula_answers[1].value = "=HYPERLINK(\"bad\")".into();
            let meta = serde_json::json!({
                "pay_link_id": link.id,
                "pay_link_slug": link.slug,
                "pay_link_title": link.title,
                "pay_link_qty": 1,
                "pay_link_track_order": true,
                "pay_link_answers": formula_answers,
            })
            .to_string();
            conn.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, paid_sats, fiat_currency, fiat_amount, ark_address, onchain_address, expires_at, created_at, paid_at, source, metadata_json, note)
                 VALUES ('inv_q_ans', ?1, 'paid', 30000, 30000, 'USD', '30.00', 'ark_q1', '', ?2, ?3, ?3, 'pay_link', ?4, 'Bitcoin Tee')",
                params![s.id, now + 600, now, meta],
            )?;
            record_paid_sale_and_order(conn, &s.id, "inv_q_ans", &meta, now)?;
            let orders = list_orders(conn, &s.id, 10)?;
            assert_eq!(orders[0].answers.len(), 2);
            let csv = export_orders_csv(conn, &s.id, false)?;
            assert!(csv.contains("T-shirt size: L; Engraving text: =HYPERLINK"));

            // SSR renders question fields, q_ver fingerprint, and repopulates submitted values.
            let html = render_link_html_with_opts(
                "Merch Shop",
                None,
                &link,
                RenderLinkOpts {
                    now: Some(now),
                    answers: Some(&good),
                    ..Default::default()
                },
            );
            assert!(html.contains(&format!(
                "name=\"q_ver\" value=\"{}\"",
                questions_fingerprint(&link.custom_questions)
            )));
            assert!(html.contains(&format!("name=\"q_{q0}\"")));
            assert!(html.contains("<option value=\"L\" selected>L</option>"));
            assert!(html.contains(&format!("name=\"q_{q1}\"")));
            assert!(html.contains("value=\"21M\""));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn scheduled_drops_and_encrypted_waitlist_lifecycle() {
        let db = Db::open(":memory:").unwrap();
        let now = 1_770_000_000;
        let opens = now + 7_200;
        let closes = now + 86_400;

        // opens_at >= closes_at is rejected.
        assert!(validate_opens_at(Some(closes), Some(closes)).is_err());
        assert!(validate_opens_at(Some(closes + 1), Some(closes)).is_err());
        assert_eq!(
            validate_opens_at(Some(opens), Some(closes)).unwrap(),
            Some(opens)
        );

        db.call(move |conn| {
            let (s, _, _) = store::create(conn, "Drop Shop", None)?;
            let drop_link = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "limited-hat".into(),
                    title: "Limited Hat".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("40.00".into()),
                    stock_limit: Some(10),
                    opens_at: Some(opens),
                    closes_at: Some(closes),
                    allow_waitlist: true,
                    ..Default::default()
                },
                now,
            )?;
            assert_eq!(
                availability(&drop_link, now),
                LinkAvailability::Scheduled { opens_at: opens }
            );
            assert_eq!(
                check_availability(&drop_link, 1, now),
                Err(AvailabilityError::NotOpenYet { opens_at: opens })
            );
            assert!(!is_cart_eligible(&drop_link, now));
            assert!(!has_any_available_public(conn, &s.id, now)?);

            // Once clock reaches opens_at, drop opens for purchase and cart.
            assert_eq!(
                availability(&drop_link, opens),
                LinkAvailability::Available {
                    remaining: Some(10)
                }
            );
            assert!(is_cart_eligible(&drop_link, opens));
            assert!(has_any_available_public(conn, &s.id, opens)?);

            // Waitlist: encrypted at rest, case-insensitive HMAC dedup, CSV export, clear.
            let c1 = BuyerContact {
                email: Some("Alice@Example.com".into()),
                handle: None,
            };
            assert_eq!(
                add_waitlist_entry(conn, &s.id, &drop_link.id, &c1, now)?,
                WaitlistJoinOutcome::Added
            );
            let c1_dup = BuyerContact {
                email: Some("alice@example.com".into()),
                handle: None,
            };
            assert_eq!(
                add_waitlist_entry(conn, &s.id, &drop_link.id, &c1_dup, now + 5)?,
                WaitlistJoinOutcome::AlreadyJoined
            );
            let c2 = BuyerContact {
                email: None,
                handle: Some("@satoshi".into()),
            };
            assert_eq!(
                add_waitlist_entry(conn, &s.id, &drop_link.id, &c2, now + 10)?,
                WaitlistJoinOutcome::Added
            );
            // Raw DB never stores plaintext email or handle.
            let raw_enc: String = conn.query_row(
                "SELECT contact_enc FROM pay_link_waitlist WHERE link_id = ?1 LIMIT 1",
                params![&drop_link.id],
                |r| r.get(0),
            )?;
            assert!(raw_enc.starts_with("enc:v1:"));
            assert!(!raw_enc.contains("example.com"));

            let reloaded = get_by_id(conn, &s.id, &drop_link.id)?.unwrap();
            assert_eq!(reloaded.waitlist_count, 2);
            let entries = list_waitlist_entries(conn, &s.id, &drop_link.id)?;
            assert_eq!(entries.len(), 2);
            let wl_csv = render_waitlist_csv(&entries);
            assert!(wl_csv.contains("signed_up_at,email,contact_handle"));
            assert!(wl_csv.contains("Alice@Example.com"));
            assert!(wl_csv.contains("'@satoshi"));

            // SSR shows countdown drop box + waitlist form + pay-page.js, and NO buy button.
            let drop_html = render_link_html_with_opts(
                "Drop Shop",
                None,
                &drop_link,
                RenderLinkOpts {
                    now: Some(now),
                    ..Default::default()
                },
            );
            assert!(drop_html.contains("data-drop-at="));
            assert!(drop_html.contains("/pay/limited-hat/waitlist"));
            assert!(drop_html.contains("/assets/pay-page.js"));
            assert!(!drop_html.contains("Pay USD 40.00 with Bitcoin"));

            assert_eq!(clear_waitlist(conn, &s.id, &drop_link.id)?, 2);
            assert!(list_waitlist_entries(conn, &s.id, &drop_link.id)?.is_empty());

            // Email validation rejects URL query/fragment/percent delimiters (`?`, `&`, `#`, `%`).
            for bad_email in [
                "user?subject=hi@example.com",
                "user&bcc=evil@example.com",
                "user#frag@example.com",
                "user%3f@example.com",
            ] {
                assert!(
                    validate_buyer_contact(true, Some(bad_email), None).is_err(),
                    "must reject mailto-injectable email: {bad_email}"
                );
            }

            // Atomic try_join_waitlist_tx handles disabled, missing, live, and open drops cleanly.
            set_enabled(conn, true)?;
            assert!(matches!(
                try_join_waitlist_tx(conn, "does-not-exist", &c1, now)?,
                WaitlistSubmitOutcome::NotFound
            ));
            assert!(matches!(
                try_join_waitlist_tx(conn, "limited-hat", &c1, now)?,
                WaitlistSubmitOutcome::Joined(WaitlistJoinOutcome::Added, _)
            ));
            assert!(matches!(
                try_join_waitlist_tx(conn, "limited-hat", &c1, opens)?,
                WaitlistSubmitOutcome::NotOpen(_)
            ));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn multi_photo_gallery_append_delete_compact_reorder_and_ssr() {
        let db = Db::open(":memory:").unwrap();
        let now = 1_770_000_000;
        let imgs: Vec<PayLinkImage> = (0..6)
            .map(|i| sanitize_item_image(&png_of_exact_size(100 + i * 10)).unwrap())
            .collect();

        db.call(move |conn| {
            let (s, _, _) = store::create(conn, "Gallery Shop", None)?;
            let link = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "sneakers".into(),
                    title: "Orange Sneakers".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("95.00".into()),
                    ..Default::default()
                },
                now,
            )?;

            // Append 5 photos -> succeeds; 6th append is rejected.
            let mut cur = link.clone();
            for img in imgs.iter().take(5) {
                cur = store_sanitized_image_slot(
                    conn,
                    &s.id,
                    &link.id,
                    ImageSlotTarget::Append,
                    img,
                    now,
                )?
                .unwrap();
            }
            assert_eq!(cur.image_versions.len(), 5);
            assert_eq!(cur.image_version.as_deref(), Some(imgs[0].version.as_str()));
            assert!(store_sanitized_image_slot(
                conn,
                &s.id,
                &link.id,
                ImageSlotTarget::Append,
                &imgs[5],
                now,
            )
            .is_err());

            // All 5 slots are listed in list_active_photo_slots and readable by slot.
            let slots = list_active_photo_slots(conn)?;
            for slot in 0u8..5 {
                assert!(slots.contains(&("sneakers".to_string(), slot)));
                let got = get_image_by_slug_slot(conn, "sneakers", slot)?.unwrap();
                assert_eq!(got.version, imgs[usize::from(slot)].version);
            }
            assert!(get_image_by_slug_slot(conn, "sneakers", 5)?.is_none());

            // Reorder: move slot 2 to cover (slot 0).
            cur = reorder_images(conn, &s.id, &link.id, &[2, 0, 1, 3, 4], now)?.unwrap();
            assert_eq!(cur.image_version.as_deref(), Some(imgs[2].version.as_str()));
            assert_eq!(cur.image_versions[1], imgs[0].version);
            // Invalid permutation rejected.
            assert!(reorder_images(conn, &s.id, &link.id, &[0, 0, 1, 2, 3], now).is_err());

            // SSR gallery renders thumbnails + counter + pay-page.js.
            let html = render_link_html_with_opts(
                "Gallery Shop",
                None,
                &cur,
                RenderLinkOpts {
                    now: Some(now),
                    ..Default::default()
                },
            );
            assert!(html.contains("data-gallery"));
            assert!(html.contains("1 / 5"));
            assert!(html.contains("/pay/sneakers/image?n=4&v="));
            assert!(html.contains("/assets/pay-page.js"));

            // Deleting cover (slot 0) promotes slot 1 -> cover and compacts to 4 photos.
            cur =
                delete_image_slot(conn, &s.id, &link.id, ImageDeleteTarget::Slot(0), now)?.unwrap();
            assert_eq!(cur.image_versions.len(), 4);
            assert_eq!(cur.image_version.as_deref(), Some(imgs[0].version.as_str()));

            // Delete all clears cover and gallery.
            cur = delete_image_slot(conn, &s.id, &link.id, ImageDeleteTarget::All, now)?.unwrap();
            assert!(cur.image_versions.is_empty());
            assert_eq!(cur.image_version, None);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn customer_ux_drop_availability_preview_directory_gallery_and_cart_questions() {
        let db = Db::open(":memory:").unwrap();
        let now = 1_770_000_000;
        let imgs: Vec<PayLinkImage> = (0..2)
            .map(|i| sanitize_item_image(&png_of_exact_size(100 + i * 10)).unwrap())
            .collect();

        db.call(move |conn| {
            let (s, _, _) = store::create(conn, "Drop & Craft", None)?;

            // 1. Exhausted stock takes priority over a future opens_at drop timestamp.
            let mut sold_drop = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "sold-drop".into(),
                    title: "Sold Drop".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("30.00".into()),
                    stock_limit: Some(5),
                    opens_at: Some(now + 3600),
                    allow_waitlist: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            sold_drop.sold_count = 5;
            assert_eq!(availability(&sold_drop, now), LinkAvailability::SoldOut);

            // 2. Partial pre-sales on a scheduled drop show remaining stock, shipping note,
            //    data-server-now, and top-level directory nav + cart pill.
            let mut partial_drop = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "print-drop".into(),
                    title: "Numbered Print".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("45.00".into()),
                    shipping_amount: Some("6.00".into()),
                    shipping_note: Some("Ships in rigid mailer — US only.".into()),
                    stock_limit: Some(10),
                    opens_at: Some(now + 7200),
                    allow_waitlist: true,
                    show_in_directory: true,
                    kind: KIND_STORE.into(),
                    ..Default::default()
                },
                now,
            )?;
            partial_drop.sold_count = 3;
            assert_eq!(
                availability(&partial_drop, now),
                LinkAvailability::Scheduled {
                    opens_at: now + 7200
                }
            );
            let drop_html = render_link_html_with_opts(
                "Drop & Craft",
                None,
                &partial_drop,
                RenderLinkOpts {
                    now: Some(now),
                    storefront_href: Some("/pay"),
                    storefront_cart_enabled: true,
                    ..Default::default()
                },
            );
            assert!(drop_html.contains("Limited release: 7 available"));
            assert!(drop_html.contains("Ships in rigid mailer — US only."));
            assert!(drop_html.contains(&format!("data-server-now=\"{now}\"")));
            assert!(drop_html.contains("href=\"/pay\">← All items</a>"));
            assert!(drop_html.contains("id=\"cart-header-pill\""));
            assert!(drop_html.contains("/assets/pay-cart.js"));

            // 3. Directory /pay emits data-drop-date + UTC fallback and loads pay-page.js.
            let dir_html = render_directory_html_full(
                "Drop & Craft",
                None,
                &[partial_drop.clone()],
                false,
                false,
                Some(now),
                None,
            );
            assert!(dir_html.contains(&format!("data-drop-date=\"{}\"", now + 7200)));
            assert!(dir_html.contains("UTC</span>"));
            assert!(dir_html.contains("/assets/pay-page.js"));

            // 4. Multi-photo gallery uses role="group", required questions emit .req-mark,
            //    cart questions use <fieldset><legend class="sr-only">, and cart dropdown
            //    validation errors name the item.
            let mut jacket = create(
                conn,
                &s.id,
                CreatePayLink {
                    slug: "craft-jacket".into(),
                    title: "Craft Jacket".into(),
                    currency: "USD".into(),
                    fixed_amount: Some("90.00".into()),
                    kind: KIND_STORE.into(),
                    custom_questions: vec![CustomQuestion {
                        id: String::new(),
                        label: "Size".into(),
                        kind: "select".into(),
                        options: vec!["Small".into(), "Large".into()],
                        required: true,
                    }],
                    ..Default::default()
                },
                now,
            )?;
            for img in &imgs {
                jacket = store_sanitized_image_slot(
                    conn,
                    &s.id,
                    &jacket.id,
                    ImageSlotTarget::Append,
                    img,
                    now,
                )?
                .unwrap();
            }
            let jacket_html = render_link_html_with_opts(
                "Drop & Craft",
                None,
                &jacket,
                RenderLinkOpts {
                    now: Some(now),
                    ..Default::default()
                },
            );
            assert!(jacket_html.contains("role=\"group\" aria-label=\"Product photos\""));
            assert!(!jacket_html.contains("role=\"list\""));
            assert!(jacket_html.contains("class=\"req-mark\" aria-hidden=\"true\"> *</span>"));

            let cart_html = render_cart_html(
                "Drop & Craft",
                None,
                &[CartReviewItem {
                    link: jacket.clone(),
                    quantity: 1,
                    max_quantity: 5,
                    unit_display: "USD 90.00".into(),
                    line_total_display: "USD 90.00".into(),
                    unit_minor: 9000,
                    shipping_minor: 0,
                    shipping_display: None,
                }],
                &[],
                RenderCartOpts::default(),
            );
            assert!(cart_html.contains(
                "<fieldset class=\"cart-row-questions\" data-cart-row-questions><legend class=\"sr-only\">Craft Jacket details</legend>"
            ));

            let mut bad_fields = HashMap::new();
            bad_fields.insert(
                format!("q_craft-jacket__{}", jacket.custom_questions[0].id),
                "XXL".into(),
            );
            let err = validate_question_answers(&jacket, &bad_fields, true)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("Choose one of the listed options for \"Size\" for Craft Jacket."),
                "unexpected error: {err}"
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}
