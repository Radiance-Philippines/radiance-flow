//! Live topics (memory only), tickets, and the Node live hub's HTTP behaviour.
//!
//! - [`js`]: `JSON.parse`, `JSON.stringify`, `Number()` and `String()` as JavaScript does them.
//! - [`ticket`]: ticket and push signature checks, with the Node hub's exact rules.
//! - [`hub`]: [`hub::LiveHub`], the in-memory topics Flow's WebSocket and Connect code use.
//! - [`compat`]: an axum router that behaves like `live-hub/server.mjs` in push mode, byte for byte.

pub mod compat;
pub mod hub;
pub mod js;
mod sysinfo;
pub mod ticket;

pub use hub::{KeyStats, Line, LiveConfig, LiveEvent, LiveHub, LiveStats, Refusal, Resume, Subscribe};

/// `Math.round`: halves go up.
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}
