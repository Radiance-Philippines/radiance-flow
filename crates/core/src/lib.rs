//! The Radiance Flow engine (owner, 2026-11-16: "rust based radiance queue/jobs radiance implementation of horizon but
//! most optimized"): jobs with leases, fencing, retries and checkpoints; batches; runners; schedules; pipelines;
//! durable events; metrics, alerts and the audit log, on one `SQLite` database in WAL mode.
pub mod clock;
pub mod engine;
pub mod error;
pub mod events;
pub mod github;
pub mod id;
pub mod jobs;
pub mod mask;
pub mod metrics;
pub mod notices;
pub mod pipeline;
pub mod artifacts;
pub mod quality;
pub mod recover;
pub mod runners;
pub mod schedules;
pub mod secrets;
pub mod store;
pub mod templates;
pub mod web;
pub mod work;

pub use clock::{Clock, ManualClock, SystemClock};
pub use engine::{Config, Engine, WatchEvent};
pub use error::{Error, Result};
pub use id::{Id, IdGen};
pub use github::{CheckAnnotation, CheckFuture, CheckPoster, CheckRun, CheckStatus, Installation, Repo, RepoIn, RepoTokens, ScopedError, ScopedFuture, TokenFuture};
pub use jobs::NewJob;
pub use pipeline::{CommitStatus, PostFuture, PullRequest, StatusPoster, StatusState, SyncOutcome};
pub use notices::DELIVER_JOB;
pub use radiance_flow_proto::v1 as pb;
pub use runners::sha256_hex;
pub use secrets::SecretKey;
pub use templates::{TemplateFetcher, TemplateFuture};
pub use web::WebSession;
pub use work::End;
