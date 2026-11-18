//! The GitHub App (issue #22; owner, 2026-11-18: "pede ba oauth app nalang si flow kay github?" and then "GitHub App").
//!
//! - Created by the GitHub App manifest flow: the owner's browser POSTs a manifest to GitHub, GitHub sends it back to
//!   `/github/app/created?code&state`, Flow trades the code for the App's id, keys and secrets and keeps them in files.
//! - Storage: a directory (`github_app_dir`, mode 0700) of files (mode 0600): `app.json` (what is not secret),
//!   `client_secret`, `webhook_secret`, `private-key.pem`. Nothing here is ever logged, returned to the browser or put
//!   in an error message. TODO(#21): move the three secrets into the encrypted secrets store when it lands.
//! - Auth: an App JWT (RS256, `iat` 60 s back, `exp` 9 minutes ahead) trades for installation access tokens, which are
//!   cached until about 5 minutes before they expire.
// response shapes are declared next to the one call that reads them
#![allow(clippy::items_after_statements)]
use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use parking_lot::{Mutex, RwLock};
use radiance_flow_core::{Engine, Error, Installation, RepoIn, Result, sha256_hex};
use radiance_flow_ghclient::{Cred, GhClient, Req};
use ring::rand::SecureRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;
use serde_json::json;

pub const DEFAULT_ORG: &str = "Radiance-Philippines";
pub const DEFAULT_URL: &str = "https://flow.radianceph.com";
pub const DEFAULT_DIR: &str = "/var/lib/radiance-flow/github-app";
const API: &str = "https://api.github.com";
const WEB: &str = "https://github.com";
/// A token is renewed once it has less than this long left.
const RENEW_BEFORE_S: i64 = 300;
/// A repo the App does not cover is not asked about again for this long.
const NEGATIVE_S: i64 = 300;
/// The manifest's one-time state lives this long.
const STATE_TTL_MS: i64 = 10 * 60_000;
const MAX_PAGES: usize = 20;

/// What the App is, minus its secrets.
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq, Eq)]
pub struct AppInfo {
    pub app_id: i64,
    pub slug: String,
    pub name: String,
    pub html_url: String,
    pub client_id: String,
    pub created_at: i64,
}

/// The App as loaded: its public info, the signing key and the webhook secret. No `Debug`: it holds keys.
pub struct Creds {
    pub info: AppInfo,
    key: RsaKeyPair,
    webhook_secret: String,
}

impl Creds {
    pub fn webhook_secret(&self) -> &str {
        &self.webhook_secret
    }
}

pub struct GhApp {
    dir: PathBuf,
    pub org: String,
    pub base_url: String,
    api: String,
    web: String,
    engine: Arc<Engine>,
    client: GhClient,
    creds: RwLock<Option<Arc<Creds>>>,
    tokens: Mutex<HashMap<i64, (String, i64)>>,
    /// Tokens cut down to one repository and one permission, for jobs: (installation, repository, level). Apart from
    /// `tokens`: a full-scope token is never handed out for a job request, nor a cut-down one for Flow's own calls.
    scoped: Mutex<HashMap<(i64, String, String), (String, i64)>>,
    missing: Mutex<HashMap<String, i64>>,
}

#[derive(Deserialize)]
struct Conversion {
    id: i64,
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    webhook_secret: String,
    pem: String,
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn gh(e: radiance_flow_ghclient::Error) -> Error {
    Error::Unavailable(e.to_string())
}

/// A GitHub answer that is not a success, as an error: `Unavailable` when waiting can help (5xx, 429, or a 403 that is a
/// rate limit: `retry-after`, no requests remaining, or a message that says so), `Denied` for the rest (401, 403, 404,
/// 422 and other 4xx), which will answer the same next time.
fn status_error(res: &radiance_flow_ghclient::Resp, what: &str) -> Error {
    let message = res.message().to_ascii_lowercase();
    let limited = res.status == 429
        || (res.status == 403 && (res.header("retry-after").is_some() || res.header("x-ratelimit-remaining") == Some("0") || message.contains("rate limit")));
    if res.status >= 500 || limited {
        Error::Unavailable(format!("GitHub {}: {what}", res.status))
    } else {
        Error::Denied(format!("GitHub {}: {what}", res.status))
    }
}

fn org_ok(org: &str) -> bool {
    !org.is_empty() && org.len() <= 39 && org.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The App's RSA key from the PEM GitHub hands out (PKCS#1, or PKCS#8).
fn parse_key(pem: &str) -> std::result::Result<RsaKeyPair, String> {
    let key = rustls_pemfile::private_key(&mut pem.as_bytes()).map_err(|e| format!("private key: {e}"))?.ok_or("private key: no PEM key found")?;
    let parsed = match &key {
        rustls::pki_types::PrivateKeyDer::Pkcs1(k) => RsaKeyPair::from_der(k.secret_pkcs1_der()),
        rustls::pki_types::PrivateKeyDer::Pkcs8(k) => RsaKeyPair::from_pkcs8(k.secret_pkcs8_der()),
        _ => return Err("private key: not an RSA key".into()),
    };
    parsed.map_err(|_| "private key: not a usable RSA key".to_owned())
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

impl GhApp {
    pub fn new(engine: Arc<Engine>, dir: PathBuf, org: &str, base_url: &str) -> Result<Self> {
        let app = GhApp {
            dir,
            org: if org.is_empty() { DEFAULT_ORG.to_owned() } else { org.to_owned() },
            base_url: if base_url.is_empty() { DEFAULT_URL.to_owned() } else { base_url.trim_end_matches('/').to_owned() },
            api: API.into(),
            web: WEB.into(),
            engine,
            client: GhClient::default(),
            creds: RwLock::new(None),
            tokens: Mutex::new(HashMap::new()),
            scoped: Mutex::new(HashMap::new()),
            missing: Mutex::new(HashMap::new()),
        };
        match app.load() {
            Ok(c) => *app.creds.write() = c.map(Arc::new),
            Err(e) => tracing::warn!("GitHub App in {}: {e} (treated as not connected)", app.dir.display()),
        }
        Ok(app)
    }

    /// Where the API and the browser-side pages are (the tests point both at a mock).
    #[doc(hidden)]
    pub fn with_urls(mut self, api: &str, web: &str) -> Self {
        self.api = api.trim_end_matches('/').to_owned();
        self.web = web.trim_end_matches('/').to_owned();
        self
    }

    /// The client every GitHub call of this App goes through (shared with `GitHub`, so its queues are too).
    pub fn client(&self) -> &GhClient {
        &self.client
    }

    pub fn creds(&self) -> Option<Arc<Creds>> {
        self.creds.read().clone()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `scheme://host` of GitHub's pages (the one place the connect page's form may go).
    pub fn web_origin(&self) -> &str {
        &self.web
    }

    pub fn install_url(&self, slug: &str) -> String {
        format!("{}/apps/{slug}/installations/new", self.web)
    }

    pub fn settings_url(&self, slug: &str) -> String {
        format!("{}/organizations/{}/settings/apps/{slug}", self.web, self.org)
    }

    pub fn webhook_url(&self) -> String {
        format!("{}/hooks/github-app", self.base_url)
    }

    fn load(&self) -> std::result::Result<Option<Creds>, String> {
        let info_path = self.dir.join("app.json");
        let text = match std::fs::read_to_string(&info_path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("app.json: {e}")),
        };
        let info: AppInfo = serde_json::from_str(&text).map_err(|e| format!("app.json: {e}"))?;
        let secret = |name: &str| std::fs::read_to_string(self.dir.join(name)).map(|s| s.trim().to_owned()).map_err(|e| format!("{name}: {e}"));
        let key = parse_key(&secret("private-key.pem")?)?;
        Ok(Some(Creds { info, key, webhook_secret: secret("webhook_secret")? }))
    }

    /// Keeps a converted manifest: the directory 0700, every file 0600, then the App is live.
    fn store(&self, c: &Conversion) -> std::result::Result<(), String> {
        let key = parse_key(&c.pem)?;
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        // an existing directory keeps its owner but gets the strict mode
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let put = |name: &str, data: &[u8]| write_private(&self.dir.join(name), data).map_err(|e| format!("{name}: {e}"));
        put("private-key.pem", c.pem.as_bytes())?;
        put("webhook_secret", c.webhook_secret.as_bytes())?;
        put("client_secret", c.client_secret.as_bytes())?;
        let info = AppInfo {
            app_id: c.id,
            slug: c.slug.clone(),
            name: if c.name.is_empty() { c.slug.clone() } else { c.name.clone() },
            html_url: c.html_url.clone(),
            client_id: c.client_id.clone(),
            created_at: self.engine.now(),
        };
        put("app.json", serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?.as_bytes())?;
        *self.creds.write() = Some(Arc::new(Creds { info, key, webhook_secret: c.webhook_secret.clone() }));
        self.tokens.lock().clear();
        self.scoped.lock().clear();
        self.missing.lock().clear();
        Ok(())
    }

    // ---- the manifest flow --------------------------------------------------------------------------------------

    /// The manifest the owner's browser sends to GitHub.
    pub fn manifest(&self) -> serde_json::Value {
        json!({
            "name": "Radiance Flow",
            "url": self.base_url,
            "hook_attributes": {"url": self.webhook_url(), "active": true},
            "redirect_url": format!("{}/github/app/created", self.base_url),
            "setup_url": format!("{}/repositories", self.base_url),
            "public": false,
            "default_permissions": {
                "contents": "write",
                "metadata": "read",
                "pull_requests": "read",
                "checks": "write",
                "statuses": "write"
            },
            "default_events": ["push", "pull_request", "installation", "installation_repositories", "check_run", "check_suite"]
        })
    }

    /// A fresh one-time state (only its hash is kept).
    pub async fn new_state(&self) -> Result<String> {
        let mut raw = [0u8; 24];
        ring::rand::SystemRandom::new().fill(&mut raw).map_err(|_| Error::Internal("random".into()))?;
        let state = hex::encode(raw);
        self.engine.gh_state_new(&sha256_hex(&state), STATE_TTL_MS).await?;
        Ok(state)
    }

    /// The page that carries the owner's browser to GitHub: one form, one button, no script. Its own CSP lets the form
    /// go to github.com only.
    pub fn connect_page(&self, state: &str) -> std::result::Result<String, Error> {
        if !org_ok(&self.org) {
            return Err(Error::Invalid("github_org".into()));
        }
        let manifest = self.manifest().to_string().replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
        Ok(format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
             <title>Connect GitHub - Radiance Flow</title>\
             <style>body{{font:16px/1.5 Poppins,system-ui,sans-serif;margin:0;display:grid;min-height:100svh;place-items:center;background:#f6f6f4;color:#1b1d21}}\
             main{{max-width:30rem;margin:1rem;padding:1.5rem;background:#fff;border:1px solid #e3e3df;border-radius:1rem}}\
             h1{{font-size:1.25rem;margin:0 0 .5rem}}button,a.b{{display:inline-flex;gap:.5rem;align-items:center;margin-top:1rem;padding:.6rem 1rem;border-radius:.75rem;border:1px solid #d6d6d0;background:#f38a35;color:#1b1d21;font:inherit;font-weight:600;cursor:pointer;text-decoration:none}}\
             a.b{{background:#fff;margin-left:.5rem}}</style></head><body><main>\
             <h1>Create the Radiance Flow GitHub App</h1>\
             <p>GitHub will ask you to confirm creating the app <b>Radiance Flow</b> in <b>{org}</b>. It can read and write code, read pull requests and write checks and statuses. Nothing is installed yet.</p>\
             <form method=\"post\" action=\"{web}/organizations/{org}/settings/apps/new?state={state}\">\
             <input type=\"hidden\" name=\"manifest\" value=\"{manifest}\">\
             <button type=\"submit\">&#8594; Continue to GitHub</button><a class=\"b\" href=\"/repositories\">Cancel</a></form></main></body></html>",
            org = self.org,
            web = self.web,
        ))
    }

    /// The callback: spends the state, trades the code for the App and keeps it. Returns the App's slug.
    pub async fn complete(&self, code: &str, state: &str) -> Result<String> {
        if self.creds().is_some() {
            return Err(Error::AlreadyExists("a GitHub App is already connected".into()));
        }
        if state.len() != 48 || !self.engine.gh_state_take(&sha256_hex(state)).await? {
            return Err(Error::Denied("this link has expired or was already used: start again from Repositories".into()));
        }
        if code.is_empty() || code.len() > 100 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(Error::Invalid("code".into()));
        }
        // no token: the one-time code is the credential
        let res = self.client.send(&Cred::anonymous("app-manifest"), Req::post(format!("{}/app-manifests/{code}/conversions", self.api))).await.map_err(gh)?;
        if !res.ok() {
            return Err(Error::Unavailable(format!("GitHub {}: the code was refused (it works once, for an hour)", res.status)));
        }
        let c: Conversion = res.json().map_err(gh)?;
        self.store(&c).map_err(|e| Error::Internal(format!("storing the GitHub App: {e}")))?;
        tracing::info!("GitHub App {} (id {}) connected", c.slug, c.id);
        self.engine.audit("github", "", "github.app.connected", &c.slug, "");
        Ok(c.slug)
    }

    // ---- tokens -------------------------------------------------------------------------------------------------

    /// The App JWT: RS256, issued 60 s ago (clock drift), valid 9 minutes.
    pub fn jwt(&self, creds: &Creds, now: i64) -> Result<String> {
        let head = b64(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = b64(json!({"iat": now - 60, "exp": now + 540, "iss": creds.info.app_id.to_string()}).to_string().as_bytes());
        let input = format!("{head}.{claims}");
        let mut sig = vec![0u8; creds.key.public().modulus_len()];
        creds
            .key
            .sign(&RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), input.as_bytes(), &mut sig)
            .map_err(|_| Error::Internal("signing the App JWT".into()))?;
        Ok(format!("{input}.{}", b64(&sig)))
    }

    /// The App's own credential: a fresh JWT (they last minutes) under one label, so every App-level call queues together.
    fn app_cred(&self, creds: &Creds) -> Result<Cred> {
        Ok(Cred::new("app-jwt", self.jwt(creds, now_s())?))
    }

    /// The installation that covers `repo`: the database's answer, else GitHub's (and then it is remembered).
    async fn installation_for(&self, creds: &Creds, repo: &str) -> Result<Option<i64>> {
        if let Some(id) = self.engine.gh_installation_of(repo).await? {
            return Ok(Some(id));
        }
        let key = repo.to_ascii_lowercase();
        if self.missing.lock().get(&key).is_some_and(|until| *until > now_s()) {
            return Ok(None);
        }
        // `missing` is this App's own "not covered" memory; the client's pause for repeated 404s must not stand in its way
        let res = self.client.send(&self.app_cred(creds)?, Req::get(format!("{}/repos/{repo}/installation", self.api)).fresh()).await.map_err(gh)?;
        if res.status == 404 {
            self.missing.lock().insert(key, now_s() + NEGATIVE_S);
            return Ok(None);
        }
        if !res.ok() {
            return Err(status_error(&res, &format!("looking up the installation of {repo}")));
        }
        #[derive(Deserialize)]
        struct Inst {
            id: i64,
            #[serde(default)]
            account: Option<Account>,
            #[serde(default)]
            repository_selection: String,
        }
        let i: Inst = res.json().map_err(gh)?;
        let (login, kind) = i.account.map(|a| (a.login, a.kind)).unwrap_or_default();
        self.engine.gh_put_installation(Installation { id: i.id, account: login, account_type: kind, repo_selection: i.repository_selection, suspended: false }).await?;
        self.engine.gh_add_repos(i.id, vec![RepoIn { full_name: repo.to_owned(), default_branch: String::new() }]).await?;
        Ok(Some(i.id))
    }

    /// An installation access token, from the cache while it has at least 5 minutes left.
    pub async fn installation_token_for(&self, creds: &Creds, installation: i64) -> Result<String> {
        if let Some((t, exp)) = self.tokens.lock().get(&installation)
            && *exp - now_s() > RENEW_BEFORE_S
        {
            return Ok(t.clone());
        }
        let res = self.client.send(&self.app_cred(creds)?, Req::post(format!("{}/app/installations/{installation}/access_tokens", self.api))).await.map_err(gh)?;
        if !res.ok() {
            return Err(Error::Unavailable(format!("GitHub {}: minting a token for installation {installation}", res.status)));
        }
        #[derive(Deserialize)]
        struct Minted {
            token: String,
            #[serde(default)]
            expires_at: String,
        }
        let m: Minted = res.json().map_err(gh)?;
        // GitHub's tokens last an hour; an unreadable expiry counts as 55 minutes
        let exp = chrono::DateTime::parse_from_rfc3339(&m.expires_at).map_or_else(|_| now_s() + 3300, |d| d.timestamp());
        self.tokens.lock().insert(installation, (m.token.clone(), exp));
        Ok(m.token)
    }

    /// A token for a job: cut down to `repo` alone and to one permission (`contents` at `level`, `read` or `write`, plus
    /// the read-only `metadata` GitHub always adds). Cached per (installation, repo, level) until 5 minutes before it
    /// expires. `Ok(None)` when no App is connected or it does not cover the repo. The value is a secret: the caller
    /// hands it to one job's runner, masks it and never stores or logs it.
    pub async fn scoped_token_for_repo(&self, repo: &str, level: &str) -> Result<Option<String>> {
        if !matches!(level, "read" | "write") {
            return Err(Error::Invalid("github_token level".into()));
        }
        self.mint_cut_down(repo, level).await
    }

    /// The token pipeline steps render as `secrets.github_app`: `repo` alone, `contents: read`, `pull_requests: read` (the
    /// diff-coverage step reads a PR's files) and `metadata: read`. Cached apart from the job tokens and the full-scope one.
    pub async fn step_token_for_repo(&self, repo: &str) -> Result<Option<String>> {
        self.mint_cut_down(repo, "steps").await
    }

    /// `kind` is `read` or `write` (a job's token: contents at that level) or `steps` (see above); the cache key keeps them apart.
    async fn mint_cut_down(&self, repo: &str, kind: &str) -> Result<Option<String>> {
        let level = kind;
        let Some((_, name)) = repo.split_once('/').filter(|(o, n)| !o.is_empty() && !n.is_empty() && !n.contains('/')) else {
            return Err(Error::Invalid("github_token repository".into()));
        };
        let Some(creds) = self.creds() else { return Ok(None) };
        let Some(inst) = self.installation_for(&creds, repo).await? else { return Ok(None) };
        let key = (inst, repo.to_ascii_lowercase(), level.to_owned());
        if let Some((t, exp)) = self.scoped.lock().get(&key)
            && *exp - now_s() > RENEW_BEFORE_S
        {
            return Ok(Some(t.clone()));
        }
        let permissions = if kind == "steps" {
            json!({"contents": "read", "pull_requests": "read", "metadata": "read"})
        } else {
            json!({"contents": level, "metadata": "read"})
        };
        let body = json!({"repositories": [name], "permissions": permissions});
        let res = self
            .client
            .send(&self.app_cred(&creds)?, Req::post(format!("{}/app/installations/{inst}/access_tokens", self.api)).json(body))
            .await
            .map_err(gh)?;
        if !res.ok() {
            return Err(status_error(&res, &format!("making a {level} token for {repo}")));
        }
        #[derive(Deserialize)]
        struct Minted {
            token: String,
            #[serde(default)]
            expires_at: String,
        }
        let m: Minted = res.json().map_err(gh)?;
        let exp = chrono::DateTime::parse_from_rfc3339(&m.expires_at).map_or_else(|_| now_s() + 3300, |d| d.timestamp());
        self.scoped.lock().insert(key, (m.token.clone(), exp));
        Ok(Some(m.token))
    }

    /// The installation token for `repo`: `Ok(None)` when no App is connected or it does not cover the repo.
    pub async fn token_for_repo(&self, repo: &str) -> Result<Option<String>> {
        let Some(creds) = self.creds() else { return Ok(None) };
        let Some(inst) = self.installation_for(&creds, repo).await? else { return Ok(None) };
        self.installation_token_for(&creds, inst).await.map(Some)
    }

    /// The credential for `repo`'s installation (its own queue and rate limit, labelled `app:<installation>`).
    pub async fn cred_for_repo(&self, repo: &str) -> Result<Option<Cred>> {
        let Some(creds) = self.creds() else { return Ok(None) };
        let Some(inst) = self.installation_for(&creds, repo).await? else { return Ok(None) };
        let token = self.installation_token_for(&creds, inst).await?;
        Ok(Some(Cred::new(format!("app:{inst}"), token)))
    }

    /// Forgets "not covered" answers (an installation changed).
    pub fn forget_missing(&self) {
        self.missing.lock().clear();
    }

    /// Re-reads every installation and the repositories each covers from GitHub.
    pub async fn sync(&self) -> Result<(usize, usize)> {
        let Some(creds) = self.creds() else { return Err(Error::Precondition("no GitHub App is connected".into())) };
        #[derive(Deserialize)]
        struct Inst {
            id: i64,
            #[serde(default)]
            account: Option<Account>,
            #[serde(default)]
            repository_selection: String,
            #[serde(default)]
            suspended_at: Option<String>,
        }
        // pages are followed by the Link header only; the admin pressed Refresh, so no earlier "not found" stands in the way
        let pages = self.client.pages(&self.app_cred(&creds)?, Req::get(format!("{}/app/installations", self.api)).query("per_page", "100").fresh(), MAX_PAGES).await.map_err(gh)?;
        let mut installs: Vec<Inst> = Vec::new();
        for res in &pages.items {
            if !res.ok() {
                return Err(Error::Unavailable(format!("GitHub {}: listing the installations", res.status)));
            }
            installs.extend(res.json::<Vec<Inst>>().map_err(gh)?);
        }
        let known = self.engine.gh_installations().await?;
        for old in known.iter().filter(|k| !installs.iter().any(|i| i.id == k.id)) {
            self.engine.gh_remove_installation(old.id).await?;
        }
        let mut total = 0;
        for i in &installs {
            let (login, kind) = i.account.as_ref().map(|a| (a.login.clone(), a.kind.clone())).unwrap_or_default();
            self.engine
                .gh_put_installation(Installation { id: i.id, account: login, account_type: kind, repo_selection: i.repository_selection.clone(), suspended: i.suspended_at.is_some() })
                .await?;
            if i.suspended_at.is_some() {
                continue;
            }
            let token = self.installation_token_for(&creds, i.id).await?;
            let cred = Cred::new(format!("app:{}", i.id), token);
            #[derive(Deserialize)]
            struct Repos {
                #[serde(default)]
                repositories: Vec<R>,
            }
            #[derive(Deserialize)]
            struct R {
                full_name: String,
                #[serde(default)]
                default_branch: String,
            }
            let mut repos: Vec<RepoIn> = Vec::new();
            let pages = self.client.pages(&cred, Req::get(format!("{}/installation/repositories", self.api)).query("per_page", "100").fresh(), MAX_PAGES).await.map_err(gh)?;
            for res in &pages.items {
                if !res.ok() {
                    return Err(Error::Unavailable(format!("GitHub {}: listing the repositories of installation {}", res.status, i.id)));
                }
                let got: Repos = res.json().map_err(gh)?;
                repos.extend(got.repositories.into_iter().map(|r| RepoIn { full_name: r.full_name, default_branch: r.default_branch }));
            }
            total += repos.len();
            self.engine.gh_set_repos(i.id, repos).await?;
        }
        self.forget_missing();
        Ok((installs.len(), total))
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct Account {
    #[serde(default)]
    pub login: String,
    #[serde(default, rename = "type")]
    pub kind: String,
}
