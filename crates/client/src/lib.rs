//! The Rust client for Radiance Flow.
//!
//! * [`Client`]: one authenticated channel (h2c, TLS or a unix socket) with an accessor for every generated service
//!   and the two calls apps use most, [`Client::dispatch`] and [`Client::publish`].
//! * [`Runner`]: the helper for apps that handle jobs in-process. It holds the two-way `Work.Stream`, heartbeats the
//!   leases it holds, runs up to `capacity` jobs at once, reconnects with backoff and sends the results.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod client;
mod error;
mod runner;

pub use client::{Auth, Client, Intercepted};
pub use error::Error;
pub use radiance_flow_proto as proto;
pub use runner::{Handler, JobCtx, JobResult, Runner, RunnerOptions, StatsFn};

/// The crate's result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;
