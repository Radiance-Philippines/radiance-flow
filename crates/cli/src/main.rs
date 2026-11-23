//! radiance-flow: serve, worker, token, bench, doctor, backup, export, import.
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod bench;
mod ops;
mod secret_get;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(name = "radiance-flow", version, about = "Radiance Flow: jobs, pipelines, schedules, events, webhooks and live lines")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the service (store-vps).
    Serve {
        #[arg(long, default_value = "/etc/radiance-flow/flow.toml")]
        config: PathBuf,
    },
    /// The machine runner (ribs02, store-vps): runs only the jobs in its worker.toml.
    Worker {
        #[command(subcommand)]
        cmd: WorkerCmd,
    },
    /// App tokens for apps.toml (Flow keeps only the SHA-256).
    Token {
        #[command(subcommand)]
        cmd: TokenCmd,
    },
    /// Load test: jobs through leases, live lines, event fan-out; prints RSS, CPU and latencies.
    Bench(bench::Args),
    /// Checks the config, secrets, database and certificate.
    Doctor {
        #[arg(long, default_value = "/etc/radiance-flow/flow.toml")]
        config: PathBuf,
    },
    /// A consistent copy of the database (VACUUM INTO), for ribs-backup to pull.
    Backup {
        #[arg(long, default_value = "/etc/radiance-flow/flow.toml")]
        config: PathBuf,
        #[arg(long, default_value = "/var/lib/radiance-flow/backup")]
        to: PathBuf,
        /// Copies to keep.
        #[arg(long, default_value_t = 7)]
        keep: usize,
    },
    /// Pipelines (Flow's own) as YAML files, and schedules as JSON.
    Export {
        #[arg(long, default_value = "/etc/radiance-flow/flow.toml")]
        config: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// A compiled common step (checkout, tar, sha256, release, http, wait-http, test-report, coverage, scan-secrets, scan-deps, sast, upload-artifact): inputs from FLOW_WITH_*, outputs to $FLOW_OUTPUT.
    Step {
        /// checkout | tar | sha256 | release | http | wait-http | test-report | coverage | scan-secrets | scan-deps | sast | upload-artifact
        name: String,
    },
    /// Flow's own web app (flow.radianceph.com).
    Web {
        #[command(subcommand)]
        cmd: WebCmd,
    },
    /// The key that encrypts the secrets saved in the web app.
    SecretsKey {
        #[command(subcommand)]
        cmd: SecretsKeyCmd,
    },
    /// Saved secrets and variables: one-off maintenance.
    Secrets {
        #[command(subcommand)]
        cmd: SecretsCmd,
    },
    /// Pipeline checks that need no running Flow.
    Pipeline {
        #[command(subcommand)]
        cmd: PipelineCmd,
    },
    /// Pipelines from YAML files (each one checked first).
    Import {
        #[arg(long, default_value = "/etc/radiance-flow/flow.toml")]
        config: PathBuf,
        #[arg(long)]
        dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum PipelineCmd {
    /// Prints a pipeline with its `template:` entries expanded and checks it like Flow does. Template repositories are
    /// read from local folders: `--templates devops-utilities=../devops-utilities` (the commit is not looked up).
    Expand {
        file: PathBuf,
        /// `<repository name>=<folder>`, repeatable; the name is the repository's name without the owner.
        #[arg(long = "templates", value_name = "NAME=DIR")]
        templates: Vec<String>,
    },
}

#[derive(Subcommand)]
enum WorkerCmd {
    /// Connect and run jobs until stopped.
    Run {
        #[arg(long, default_value = "/etc/radiance-flow/worker.toml")]
        config: PathBuf,
    },
    /// Register this machine with a one-time code (read from stdin), then wait for the owner's approval.
    Setup {
        #[arg(long)]
        url: String,
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "/etc/radiance-flow")]
        dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum WebCmd {
    /// A one-time sign-in link, signed like the admin's (tests, screenshots, break-glass on store-vps).
    Handoff {
        #[arg(long, default_value = "/etc/radiance-flow/flow.toml")]
        config: PathBuf,
        #[arg(long)]
        name: String,
        /// owner or staff
        #[arg(long, default_value = "staff")]
        role: String,
        #[arg(long, default_value = "cli")]
        user: String,
    },
}

#[derive(Subcommand)]
enum SecretsCmd {
    /// Reads one secret from Flow by path (an app's own secret, radiance-flow#41), e.g. from a systemd ExecStartPre= into
    /// $RUNTIME_DIRECTORY. The token needs the scope `secret.get:<path>` and is read from a file, never the command
    /// line. Without --out the value goes to stdout; with --out it goes to a file created 0600 (a symbolic link is
    /// refused). Reads work on the mesh and the unix socket only.
    Get {
        /// group/<group>/<NAME>, org/<NAME>, repo/<owner>/<repo>/<NAME> or pipeline/<name>/<NAME>
        path: String,
        /// Flow's address: http://100.115.18.3:50052 (default; or $FLOW_URL) or unix:/run/radiance-flow/grpc.sock
        #[arg(long)]
        url: Option<String>,
        /// A file holding the app's token ($FLOW_TOKEN_FILE).
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// Write the value to this file (mode 0600) instead of stdout.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Write `NAME=value` (for an EnvironmentFile) instead of the bare value.
        #[arg(long)]
        env: Option<String>,
    },
    /// Moves every secret and variable of one scope into another (e.g. pipeline:posv3-config into group:smtp-hello) in
    /// one transaction. Secrets are re-encrypted under the new scope; no value is ever printed; each move is audited by
    /// name. Idempotent: a name already in the target is left alone, and a missing group is created.
    MoveScope {
        #[arg(long, default_value = "/etc/radiance-flow/flow.toml")]
        config: PathBuf,
        /// The scope to empty: org, repo:<owner/name>, pipeline:<name> or group:<name>.
        #[arg(long)]
        from: String,
        /// The scope to fill.
        #[arg(long)]
        to: String,
    },
}

#[derive(Subcommand)]
enum SecretsKeyCmd {
    /// Writes a new random key (64 hex digits) to a file with mode 0600. Never prints it and never overwrites a file.
    New {
        #[arg(long, default_value = "/etc/radiance-flow/secrets.key")]
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum TokenCmd {
    /// A new 64-hex token, its SHA-256, and the apps.toml lines.
    New {
        #[arg(long, default_value = "app")]
        app: String,
        #[arg(long, default_value = "")]
        name: String,
        /// Comma-separated: dispatch:<queue*>, publish:<topic*>, subscribe:<topic*>, pipelines:<name*>, monitor, admin
        #[arg(long, default_value = "")]
        scopes: String,
    },
    /// The SHA-256 of a token read from stdin.
    Hash,
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    // the owner's 2-vCPU box: two event-loop threads, at most four blocking threads (SQLite reads)
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(4).enable_all().build()
}

fn logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("radiance-flow: {e}");
            return ExitCode::FAILURE;
        }
    };
    let out: Result<(), String> = rt.block_on(async move {
        match cli.cmd {
            Cmd::Serve { config } => {
                logging();
                radiance_flow_server::run(&config).await
            }
            Cmd::Worker { cmd: WorkerCmd::Run { config } } => {
                logging();
                radiance_flow_worker::run(&config).await.map_err(|e| e.to_string())
            }
            Cmd::Worker { cmd: WorkerCmd::Setup { url, name, dir } } => {
                radiance_flow_worker::setup(&url, &name, &dir).await.map_err(|e| e.to_string())
            }
            Cmd::Token { cmd: TokenCmd::New { app, name, scopes } } => {
                ops::token_new(&app, &name, &scopes);
                Ok(())
            }
            Cmd::Token { cmd: TokenCmd::Hash } => ops::token_hash(),
            Cmd::SecretsKey { cmd: SecretsKeyCmd::New { out } } => ops::secrets_key_new(&out),
            Cmd::Secrets { cmd: SecretsCmd::MoveScope { config, from, to } } => ops::secrets_move_scope(&config, &from, &to),
            Cmd::Secrets { cmd: SecretsCmd::Get { path, url, token_file, out, env } } => {
                secret_get::run(secret_get::Args { path, url, token_file, out, env }).await
            }
            Cmd::Step { name } => radiance_flow_steps::run_process(&name).await.map_err(|e| format!("step {name}: {e}")),
            Cmd::Bench(a) => bench::run(a).await,
            Cmd::Doctor { config } => ops::doctor(&config),
            Cmd::Backup { config, to, keep } => ops::backup(&config, &to, keep),
            Cmd::Export { config, out } => ops::export(&config, &out),
            Cmd::Pipeline { cmd: PipelineCmd::Expand { file, templates } } => ops::pipeline_expand(&file, &templates),
            Cmd::Import { config, dir } => ops::import(&config, &dir),
            Cmd::Web { cmd: WebCmd::Handoff { config, name, role, user } } => ops::web_handoff(&config, &name, &role, &user),
        }
    });
    match out {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("radiance-flow: {e}");
            ExitCode::FAILURE
        }
    }
}

#[allow(dead_code)]
fn exists(p: &Path) -> bool {
    p.exists()
}
