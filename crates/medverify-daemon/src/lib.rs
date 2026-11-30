//! Out-of-process Layer 1 verifier. A trusted runner selects the checks and supplies opaque run
//! and attempt identifiers; the daemon holds the signing key and the public tables, evaluates
//! the candidate, records a signed receipt in trusted storage, and answers with budgeted
//! diagnostics.

#![forbid(unsafe_code)]

pub mod audit;
pub mod config;
pub mod diagnostics;
pub mod engine;
pub mod server;
