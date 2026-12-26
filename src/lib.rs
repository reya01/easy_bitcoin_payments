//! Easy Bitcoin Payments — Phase 1 code-complete, EXPERIMENTAL.
//!
//! A free, open-source, self-hosted Bitcoin payments server for online stores.
//! The payment loop is implemented against a barkd 0.9.3 sidecar: invoice API,
//! hosted checkout, polling watcher with a persisted cursor, VTXO expiry queue,
//! settlement engine, setup wizard, and signed webhooks. This build is
//! EXPERIMENTAL (unaudited — keep amounts small): fresh setup defaults to
//! mainnet (with a permanent-choice warning and confirmation checkbox), and
//! signet (play money) remains selectable on the setup page or via `EBP_MODE=test`.

pub mod accounting;
pub mod admin_auth;
pub mod aead;
pub mod alerts;
pub mod audit;
pub mod auth;
pub mod backup;
pub mod brand;
pub mod branta;
pub mod config;
pub mod credit_rule;
pub mod db;
pub mod display;
pub mod display_currency;
pub mod doctor;
pub mod emergency_exit;
pub mod error;
#[cfg(test)]
pub(crate) mod fuzz;
pub mod health_checks;
pub mod help;
pub mod host_helper;
pub mod invoice;
pub mod invoice_ident;
pub mod managed_barkd;
pub mod manual_invoice;
pub mod milestones;
pub mod models;
#[cfg(test)]
mod money_properties;
pub mod own_domain;
pub mod passkey;
pub mod pay_links;
pub mod payout;
pub mod payout_pool;
pub mod payout_rule;
pub mod pow;
pub mod qr;
pub mod ratelimit;
pub mod rates;
pub mod receipts;
pub mod reconcile;
pub mod retention;
pub mod routes;
pub mod secrets;
pub mod settings;
pub mod shop_plugin;
pub mod shopkey;
pub mod store;
pub mod totp;
pub mod updates;
pub mod util;
pub mod wake;
pub mod wallet;
pub mod watcher;
pub mod weak_password;
pub mod webhook;
pub mod webhook_endpoints;
pub mod webhook_outbox;

/// Crate version, surfaced by `GET /api/v1/health`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
