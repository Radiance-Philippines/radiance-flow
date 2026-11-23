//! Pipelines for Radiance Flow: parse, validate, template and plan. Pure logic, no I/O.
//!
//! A pipeline is a YAML document (see the crate README for the format). The engine stores run state, dispatches the
//! jobs and calls [`plan`] after every change; this crate only decides what should happen next.
//!
//! ```
//! use radiance_flow_pipelines::{parse, validate, ValidateOptions};
//! let def = parse("name: demo\nsteps:\n  a:\n    job: demo.a\n").unwrap();
//! assert!(validate(&def, &ValidateOptions::default()).is_empty());
//! ```

mod def;
mod error;
mod expand;
mod params;
mod plan;
mod template;
mod validate;

#[cfg(test)]
mod sim;

pub use def::{
    MAX_MATRIX, MatrixSource, OnDef, ParamDef, ParamType, PathVerdict, PipelineDef, PullRequestDef, PushDef, StepDef, When, glob_match, parse,
};
pub use error::Error;
pub use expand::{
    ExpandError, ExpandOptions, Expanded, Fetched, Library, MAX_DEPTH, MAX_EXPANDED_BYTES, MAX_INCLUDES, MAX_STEPS, MAX_TEMPLATE_BYTES, Need, UsedTemplate, expand, expand_with,
};
pub use params::{params_hash, resolve_params};
pub use plan::{Action, GithubTokenRequest, RenderedJob, RunState, Source, StepRun, StepState, apply_action, plan, rerun_failed};
pub use validate::{MAX_GROUPS, ValidateOptions, valid_group_name, validate};
