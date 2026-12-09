//! OpenTally's accounting rules, free of storage and I/O.
//!
//! Parts of this crate are derived from Frappe Books (AGPL-3.0); each such module
//! names its upstream source. See `NOTICE`.

pub mod accounts;
pub mod auth;
pub mod doc;
pub mod invoice;
pub mod ledger;
pub mod money;
pub mod payment_terms;
pub mod periods;
mod permissions_table;
pub mod regional;
pub mod series;
pub mod setup;

pub use rust_decimal::Decimal;
