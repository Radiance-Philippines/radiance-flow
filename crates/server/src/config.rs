//! /etc/radiance-flow/flow.toml (the service) and apps.toml (who may call it). Tokens are kept only as SHA-256.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowToml {
    #[serde(default = "d_db")]
    pub db: PathBuf,
    /// Base URL inbound hooks are reached at (Hook.url).
    #[serde(default)]
    pub public_url: String,
    /// What `worker setup` connects to (shown in the admin's Register a runner).
    #[serde(default)]
    pub runner_url: String,
    /// gRPC for apps on the same machine (store-loco).
    #[serde(default)]
    pub unix_socket: Option<PathBuf>,
    /// File mode of the socket (decimal of the octal, e.g. 432 = 0o660).
    #[serde(default = "d_socket_mode")]
    pub socket_mode: u32,
    /// Plain h2c / HTTP/1.1 on the tailnet: gRPC, Connect, /ws, /hooks.
    #[serde(default)]
    pub tailnet: Option<String>,
    #[serde(default)]
    pub public: PublicToml,
    #[serde(default)]
    pub compat: CompatToml,
    #[serde(default)]
    pub ws: WsToml,
    #[serde(default)]
    pub engine: EngineToml,
    #[serde(default)]
    pub https_runner: HttpsRunnerToml,
    /// DEPRECATED, the last fallback after the secrets saved in the web app (pipeline, repository, organisation scope).
    /// Pipeline `${{ secrets.x }}`: a value, or "<file:/path>".
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    /// Where the key that encrypts the secrets saved in the web app is read from (once, at start).
    #[serde(default)]
    pub secrets_store: SecretsStoreToml,
    /// For repo pipelines (.flow/*.yml): read at a pushed sha, and online edits committed back.
    #[serde(default)]
    pub github_token_file: Option<PathBuf>,
    /// The GitHub App (issue #22): where its key and secrets are kept (mode 0700, files 0600), which organisation
    /// "Connect GitHub" creates it in, and the public address GitHub calls back.
    #[serde(default = "d_github_app_dir")]
    pub github_app_dir: PathBuf,
    #[serde(default = "d_github_org")]
    pub github_org: String,
    #[serde(default = "d_github_app_url")]
    pub github_app_url: String,
    #[serde(default = "d_apps")]
    pub apps: PathBuf,
    /// Flow's own web app (flow.radianceph.com): off when absent.
    #[serde(default)]
    pub web: Option<WebToml>,
    /// Where the runner keeps pipeline artifacts (`upload-artifact`): the run page fetches a file from there when someone
    /// opens it. Off when absent (the Artifacts tab then lists files but cannot show them).
    #[serde(default)]
    pub artifacts: Option<ArtifactsToml>,
}

/// `[artifacts]`: the runner's artifact listener (its `[artifacts] listen`) and the secret it expects.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactsToml {
    /// `http://100.73.89.34:7421`: ribs02 on the mesh.
    pub url: String,
    /// The shared secret, sent as `Authorization: Bearer`.
    pub secret_file: PathBuf,
}

/// `[secrets_store]`: the 32-byte key (64 hex digits) for secrets at rest. Create it with `radiance-flow secrets-key new`.
/// Without `key_file`, `$CREDENTIALS_DIRECTORY/secrets-key` is used when it exists (systemd `LoadCredential=`); with
/// neither, secrets cannot be saved in the web app (variables still can).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsStoreToml {
    #[serde(default)]
    pub key_file: Option<PathBuf>,
}

impl SecretsStoreToml {
    /// The key file to read: the configured one (it must exist), else systemd's credential (`true`: it is systemd's).
    pub fn key_path(&self) -> Option<(PathBuf, bool)> {
        self.key_file.clone().map(|p| (p, false)).or_else(|| {
            let p = Path::new(&std::env::var_os("CREDENTIALS_DIRECTORY")?).join("secrets-key");
            p.exists().then_some((p, true))
        })
    }
}

/// Flow's own web app (owner, 2026-11-16: "Flow's own web app at flow.radianceph.com"; sign-in by admin.radianceph.com
/// users through the admin's one-time signed link).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebToml {
    /// The built app (web/dist).
    pub dir: PathBuf,
    /// Host names that get the app (and cookie sign-in); every other name is served as before.
    pub hosts: Vec<String>,
    /// Sign-in with Radiance ID (OIDC, authorization code + PKCE). Required: without it nobody could sign in.
    #[serde(default)]
    pub oidc: Option<OidcToml>,
    /// Removed (owner, 2026-11-30: Radiance ID replaces the admin handoff). Still parsed so an old flow.toml starts;
    /// Flow warns that it is ignored.
    #[serde(default)]
    pub handoff_secret_file: Option<PathBuf>,
    /// Removed with the handoff; parsed and ignored.
    #[serde(default)]
    pub admin_url: Option<String>,
    #[serde(default = "d_session_hours")]
    pub session_hours: i64,
    /// Answer the app only on connections Radiance Store passes through from :443 (they arrive from this machine);
    /// owner, 2026-11-16: "Wait for 443", so flow.radianceph.com:8443 straight from outside gets nothing.
    #[serde(default = "d_true")]
    pub loopback_only: bool,
}

/// `[web.oidc]`: Flow's web app signs people in with Radiance ID (https://id.radianceph.com). Radiance ID issues no role
/// claim (only sub, name, email, email_verified), so who is `owner` and who is `staff` comes from these email lists;
/// anyone else gets a 403 page and no session.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcToml {
    /// The issuer, e.g. `https://id.radianceph.com`; discovery is read from `<issuer>/.well-known/openid-configuration`.
    pub issuer: String,
    pub client_id: String,
    /// A file holding the client secret (one line).
    pub client_secret_file: PathBuf,
    /// Registered with the client: `https://flow.radianceph.com/auth/callback`.
    pub redirect_uri: String,
    /// Emails (case-insensitive) that sign in as `owner`: may change things.
    #[serde(default)]
    pub owners: Vec<String>,
    /// Emails that sign in as `staff`: may look.
    #[serde(default)]
    pub staff: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PublicToml {
    /// Off until the hub swap (owner's dialog); the rollback is turning this off.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "d_public_listen")]
    pub listen: String,
    #[serde(default)]
    pub cert: Option<PathBuf>,
    #[serde(default)]
    pub key: Option<PathBuf>,
    /// Serve gRPC on the public listener too (Connect, /ws, /hooks and the compat routes always are).
    #[serde(default)]
    pub grpc: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompatToml {
    #[serde(default = "d_true")]
    pub enabled: bool,
    #[serde(default)]
    pub secret_file: Option<PathBuf>,
    #[serde(default = "d_origins")]
    pub origins: Vec<String>,
    #[serde(default = "d_topic")]
    pub topic: String,
    #[serde(default = "d_lines")]
    pub max_lines: usize,
    #[serde(default = "d_per_ip")]
    pub max_per_ip: usize,
}

impl Default for CompatToml {
    fn default() -> Self {
        CompatToml { enabled: true, secret_file: None, origins: d_origins(), topic: d_topic(), max_lines: d_lines(), max_per_ip: d_per_ip() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WsToml {
    /// Origins a browser WebSocket may come from (checked on connect).
    #[serde(default = "d_ws_origins")]
    pub origins: Vec<String>,
    /// Frames a slow line may have queued before it is dropped.
    #[serde(default = "d_ws_buffer")]
    pub buffer: usize,
}

impl Default for WsToml {
    fn default() -> Self {
        WsToml { origins: d_ws_origins(), buffer: d_ws_buffer() }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EngineToml {
    pub lease_ttl_ms: Option<i64>,
    pub heartbeat_ms: Option<i64>,
    pub default_timeout_s: Option<i32>,
    pub default_max_attempts: Option<i32>,
    pub default_backoff_s: Option<Vec<i32>>,
    #[serde(default)]
    pub monitored_tags: Vec<String>,
    #[serde(default)]
    pub silenced_jobs: Vec<String>,
    pub machine_labels: Option<Vec<String>>,
    /// Repositories pipeline templates may come from (default: Radiance-Philippines/devops-utilities).
    pub template_repos: Option<Vec<String>>,
    pub keep_completed_h: Option<i64>,
    pub keep_failed_days: Option<i64>,
    pub keep_runs_days: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpsRunnerToml {
    /// How often an open /_flow/run request renews its lease.
    #[serde(default = "d_hold")]
    pub hold_every_s: u64,
    /// Path on the site.
    #[serde(default = "d_run_path")]
    pub path: String,
    /// The longest job an HTTPS runner may get (s). Hostinger ends a web request's PHP at about 240 s (measured
    /// 2026-11-16 through posv3's CDN: 60 s and 120 s ran, 300 s and 600 s stopped at 240 s); a longer job is
    /// refused at once (split it into pipeline steps) instead of dying silently at 240 s.
    #[serde(default = "d_max_job")]
    pub max_job_s: i32,
}

impl Default for HttpsRunnerToml {
    fn default() -> Self {
        HttpsRunnerToml { hold_every_s: d_hold(), path: d_run_path(), max_job_s: d_max_job() }
    }
}

fn d_github_app_dir() -> PathBuf {
    PathBuf::from(crate::ghapp::DEFAULT_DIR)
}
fn d_github_org() -> String {
    crate::ghapp::DEFAULT_ORG.into()
}
fn d_github_app_url() -> String {
    crate::ghapp::DEFAULT_URL.into()
}
fn d_db() -> PathBuf {
    PathBuf::from("/var/lib/radiance-flow/flow.sqlite")
}
fn d_apps() -> PathBuf {
    PathBuf::from("/etc/radiance-flow/apps.toml")
}
fn d_socket_mode() -> u32 {
    0o660
}
fn d_public_listen() -> String {
    "0.0.0.0:8443".into()
}
fn d_true() -> bool {
    true
}
fn d_origins() -> Vec<String> {
    vec!["https://posv3.radianceph.com".into()]
}
fn d_ws_origins() -> Vec<String> {
    vec!["https://posv3.radianceph.com".into(), "https://admin.radianceph.com".into()]
}
fn d_topic() -> String {
    "pos.live".into()
}
fn d_lines() -> usize {
    1500
}
fn d_per_ip() -> usize {
    60
}
fn d_ws_buffer() -> usize {
    512
}
fn d_hold() -> u64 {
    10
}
fn d_session_hours() -> i64 {
    8
}
fn d_max_job() -> i32 {
    220
}
fn d_run_path() -> String {
    "/_flow/run".into()
}

/// apps.toml
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AppsToml {
    #[serde(default)]
    pub token: Vec<TokenEntry>,
    #[serde(default)]
    pub ticket: Vec<TicketEntry>,
}

/// One app token: 64 hex characters, of which only the SHA-256 is kept here.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenEntry {
    pub app: String,
    #[serde(default)]
    pub name: String,
    pub sha256: String,
    /// dispatch:<queue glob>, publish:<topic glob>, subscribe:<topic glob>, pipelines:<name glob>, monitor, admin
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Calls per minute (0 = 600).
    #[serde(default)]
    pub rate_per_min: u32,
}

/// Browser tickets an app signs for the pages it serves.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketEntry {
    pub app: String,
    /// "pos": POS v3's `Live_hub` ticket {s, p, e} → topic pos.live, key = shop, audience = person.
    /// "flow": {t: [topics], e, sub} → the admin's live view (flow.* topics) and durable topics it names.
    pub kind: String,
    pub secret_file: PathBuf,
}

pub fn read_secret(path: &Path) -> std::io::Result<String> {
    Ok(std::fs::read_to_string(path)?.trim().to_string())
}

impl FlowToml {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The engine's settings from this file.
    pub fn engine_config(&self) -> Result<radiance_flow_core::Config, String> {
        let web_url = self.web.as_ref().and_then(|w| w.hosts.first()).map(|h| format!("https://{h}")).unwrap_or_default();
        let mut c = radiance_flow_core::Config { db: self.db.clone(), public_url: self.public_url.clone(), web_url, ..Default::default() };
        let e = &self.engine;
        if let Some(v) = e.lease_ttl_ms {
            c.lease_ttl_ms = v.max(5_000);
        }
        if let Some(v) = e.heartbeat_ms {
            c.heartbeat_ms = v.max(1_000);
        }
        if let Some(v) = e.default_timeout_s {
            c.default_timeout_s = v;
        }
        if let Some(v) = e.default_max_attempts {
            c.default_max_attempts = v;
        }
        if let Some(v) = &e.default_backoff_s {
            c.default_backoff_s.clone_from(v);
        }
        c.monitored_tags.clone_from(&e.monitored_tags);
        c.silenced_jobs.clone_from(&e.silenced_jobs);
        if let Some(v) = &e.machine_labels {
            c.machine_labels.clone_from(v);
        }
        if let Some(v) = &e.template_repos {
            c.template_repos.clone_from(v);
        }
        if let Some(h) = e.keep_completed_h {
            c.keep_completed_ms = h * 3_600_000;
        }
        if let Some(d) = e.keep_failed_days {
            c.keep_failed_ms = d * 86_400_000;
        }
        if let Some(d) = e.keep_runs_days {
            c.keep_runs_ms = d * 86_400_000;
        }
        for (k, v) in &self.secrets {
            let value = match v.strip_prefix("file:") {
                Some(p) => read_secret(Path::new(p)).map_err(|e| format!("secret {k}: {e}"))?,
                None => v.clone(),
            };
            c.secrets.insert(k.clone(), value);
        }
        if let Some((p, credential)) = self.secrets_store.key_path() {
            let key = if credential { radiance_flow_core::SecretKey::load_credential(&p) } else { radiance_flow_core::SecretKey::load(&p) };
            c.secret_key = Some(key.map_err(|e| format!("secrets key: {e}"))?);
        }
        Ok(c)
    }
}

impl AppsToml {
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AppsToml::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}
