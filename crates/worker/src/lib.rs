//! The machine runner (`radiance-flow worker`): runs only the job names listed in its local `worker.toml`.
//!
//! Owner rules, enforced here: commands run **directly** (argv, never `sh -c`), **never as root**, and parameters reach
//! the command as environment variables or JSON, **never pasted into the command line**.
//!
//! * [`setup`]: `sudo radiance-flow worker setup --url … --name …` (the one-time code comes from stdin).
//! * [`scripts`]: the `[scripts]` runner for `flow.run` and `flow.uses` jobs (bash, deno, lua, compiled steps) in a
//!   systemd sandbox.
//! * [`run`]: the loop (reconnects forever, stops cleanly on SIGTERM).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod artifacts;
pub mod config;
pub mod exec;
pub mod outputs;
pub mod params;
pub mod passwd;
mod run;
pub mod scripts;
mod setup;
pub mod stats;

pub use config::{ArtifactsConfig, Config, JobConfig, ParamConfig, ParamType, ScriptsConfig, ShellsConfig, TokenLevel};
pub use exec::Worker;
pub use passwd::{Passwd, User};
pub use run::{run, run_config, run_worker};
pub use scripts::Launcher;
pub use setup::{setup, setup_with_code};

/// Errors are plain messages for the operator (the CLI prints them).
pub type Error = Box<dyn std::error::Error + Send + Sync>;
/// The crate's result type.
pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn err(msg: impl Into<String>) -> Error {
    Error::from(msg.into())
}
