//! Differential oracles for `mt-core`, kept outside the workspace on purpose.
//!
//! `mt-core` is the terminal model this project ships. External engines are here only as
//! *witnesses*: the same bytes go through ours and theirs, and the two states are compared.
//! Where they disagree, one of them is wrong — and which one is a question the comparison
//! poses rather than answers. Deliberate deviations are recorded in
//! `docs/superpowers/plans/oracle-divergences.md` with a verdict, never bent away.
//!
//! # Why this is not a workspace member
//!
//! An oracle drags a whole foreign terminal engine into the dependency graph. `rio-vt`
//! alone pulls in far more than the six crates `mt-core` is allowed to cost, and
//! `cargo build` at the root must never resolve it. Excluding this crate keeps the shipped
//! graph honest: nothing here can reach a release binary, and no measurement of the
//! project's dependency weight can be quietly inflated by a test-only engine.
//!
//! # Running it
//!
//! From this directory, not from the workspace root:
//!
//! ```text
//! cd crates/mt-oracle && cargo test
//! MT_ORACLE_SEEDS=2000 cargo test -- --ignored --nocapture
//! ```
//!
//! The library contains only the versioned, engine-neutral snapshot contract. Witness
//! integrations remain in `tests/`: they are exercised by comparisons and never linked by
//! the product.

mod divergence;
mod minimizer;
pub mod mode_inventory;
mod scenario;
mod snapshot;

pub use divergence::*;
pub use minimizer::*;
pub use scenario::*;
pub use snapshot::*;
