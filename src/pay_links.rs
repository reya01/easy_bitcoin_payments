//! Opt-in public Payment Links (`/pay` and `/pay/{slug}`).
//!
//! Off by default until the merchant turns it on in the Get Paid tab. Every visitor
//! submission creates a fresh, single-use invoice in `invoices` with
//! `source = 'pay_link'` (no address reuse, 15-minute expiry, strict per-IP,
//! global, and open-invoice caps). All validation, money conversion, bounds
//! enforcement, SQLite queries, and HTML rendering live here in Rust.

use serde::{Deserialize, Serialize};

use crate::error::AppError;

mod images;
mod orders;
mod pricing;
mod render;
mod store;
#[cfg(test)]
mod tests;
mod validate;
mod waitlist;

pub use images::*;
pub use orders::*;
pub use pricing::*;
pub use render::*;
pub use store::*;
pub use validate::*;
pub use waitlist::*;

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
