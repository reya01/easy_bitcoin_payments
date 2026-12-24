//! Runs the non-symbolic unit tests of the Kani ledger database model
//! (`tests/proofs/kani_ledger_model.rs`) during standard `cargo test`.
//! Symbolic verification over all possible inputs runs in `.github/workflows/kani.yml`.

#![allow(unexpected_cfgs)]

#[path = "proofs/kani_ledger_model.rs"]
mod kani_ledger_model;
