//! Secrets and variables for `${{ secrets.X }}` and `${{ vars.X }}` (owner, 2026-11-18: "secrets and variables meron na
//! ba?", like GitHub Actions; no hand-edited .env or plaintext secret files).
//!
//! A secret is stored encrypted (AES-256-GCM from `ring`, a random nonce per value, the associated data is
//! `scope|name`, so a ciphertext copied to another scope or name does not open). The 32-byte key lives in a file the
//! server reads once at start (`SecretKey::load`); without it secrets cannot be saved or read, variables still work.
//! A value never appears in a list, an audit entry, a log line or an error.
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use radiance_flow_proto::v1 as pb;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{OptionalExtension, params};

use crate::clock::Clock as _;
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::jobs::{like_escape, page_size};

const MAX_SECRET: usize = 16 * 1024;
const MAX_VARIABLE: usize = 4096;
/// The durable topic told about every secret and variable change (radiance-flow#38); key = the scope.
pub const SECRETS_TOPIC: &str = "flow.secrets";
const NO_KEY: &str = "the secrets store has no key: set [secrets_store] key_file in flow.toml (radiance-flow secrets-key new) to save secrets";

/// The 32-byte key that encrypts secrets at rest. Never printed: `Debug` shows nothing of it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey([u8; 32]);

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

impl SecretKey {
    pub fn from_bytes(b: [u8; 32]) -> Self {
        SecretKey(b)
    }

    /// A new random key.
    pub fn generate() -> Result<Self> {
        let mut b = [0u8; 32];
        SystemRandom::new().fill(&mut b).map_err(|_| Error::Internal("no random bytes".into()))?;
        Ok(SecretKey(b))
    }

    /// The key as the file holds it: 64 hex digits and a newline.
    pub fn to_file_text(&self) -> String {
        format!("{}\n", hex::encode(self.0))
    }

    /// Parses a key file's text: 64 hex digits (whitespace around is fine).
    pub fn from_file_text(text: &str) -> std::result::Result<Self, String> {
        let t = text.trim();
        let bytes = hex::decode(t).map_err(|_| "the key must be 64 hex digits".to_string())?;
        let b: [u8; 32] = bytes.try_into().map_err(|_| "the key must be 32 bytes (64 hex digits)".to_string())?;
        Ok(SecretKey(b))
    }

    /// Reads a key file. On unix it must not be readable by group or others.
    pub fn load(path: &Path) -> std::result::Result<Self, String> {
        Self::load_mode(path, 0o077, "0600 or 0400")
    }

    /// Reads systemd's copy of the key (`LoadCredential=`, `$CREDENTIALS_DIRECTORY/secrets-key`). systemd hands
    /// credentials over as 0440 (found on store-vps, 2026-11-18) inside a directory only the service can open, so the
    /// group bit is allowed there; others must still have no access, and nobody may write it.
    pub fn load_credential(path: &Path) -> std::result::Result<Self, String> {
        Self::load_mode(path, 0o037, "0400 or 0440")
    }

    fn load_mode(path: &Path, forbidden: u32, allowed: &str) -> std::result::Result<Self, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.permissions().mode();
            if mode & forbidden != 0 {
                return Err(format!("{}: the key file must be mode {allowed} (it is {:o})", path.display(), mode & 0o777));
            }
        }
        #[cfg(not(unix))]
        let _ = (forbidden, allowed);
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_file_text(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Writes a new random key to `path` with mode 0600; refuses to overwrite a file. Prints nothing.
    pub fn write_new(path: &Path) -> std::result::Result<(), String> {
        use std::io::Write;
        let key = Self::generate().map_err(|e| e.to_string())?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("{} already exists: not overwritten (replacing the key would make every saved secret unreadable)", path.display())
            } else {
                format!("{}: {e}", path.display())
            }
        })?;
        f.write_all(key.to_file_text().as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        f.sync_all().map_err(|e| format!("{}: {e}", path.display()))
    }

    fn aead(&self) -> Result<LessSafeKey> {
        UnboundKey::new(&AES_256_GCM, &self.0).map(LessSafeKey::new).map_err(|_| Error::Internal("bad secrets key".into()))
    }

    /// `(ciphertext with tag, nonce)`.
    pub fn seal(&self, scope: &str, name: &str, value: &str) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| Error::Internal("no random bytes".into()))?;
        let mut buf = value.as_bytes().to_vec();
        self.aead()?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad(scope, name)), &mut buf)
            .map_err(|_| Error::Internal("could not encrypt".into()))?;
        Ok((buf, nonce.to_vec()))
    }

    pub fn open(&self, scope: &str, name: &str, ciphertext: &[u8], nonce: &[u8]) -> Result<String> {
        let fail = || Error::Internal(format!("could not decrypt {name} in {scope}: wrong key, or the value was moved or damaged"));
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| fail())?;
        let mut buf = ciphertext.to_vec();
        let plain = self.aead()?.open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad(scope, name)), &mut buf).map_err(|_| fail())?;
        String::from_utf8(plain.to_vec()).map_err(|_| fail())
    }
}

fn aad(scope: &str, name: &str) -> Vec<u8> {
    format!("{scope}|{name}").into_bytes()
}

/// `^[A-Z_][A-Z0-9_]{0,63}$`, accepted in any case and stored upper case (names are case-insensitive).
pub fn normalize_name(name: &str) -> Result<String> {
    let up = name.trim().to_ascii_uppercase();
    let mut chars = up.chars();
    let ok = up.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if ok { Ok(up) } else { Err(Error::Invalid("a name is 1-64 letters, digits and _, and does not start with a digit".into())) }
}

/// A variable group's name, `^[a-z][a-z0-9-]{0,63}$` (exactly as it is written in a pipeline's `groups:`).
pub fn normalize_group(name: &str) -> Result<String> {
    let n = name.trim();
    if radiance_flow_pipelines::valid_group_name(n) {
        Ok(n.to_string())
    } else {
        Err(Error::Invalid("a group name is 1-64 lower case letters, digits and -, starting with a letter".into()))
    }
}

/// `org`, `repo:<owner/name>` (stored lower case), `pipeline:<name>` or `group:<name>` (a variable group).
pub fn normalize_scope(scope: &str) -> Result<String> {
    let s = scope.trim();
    let bad = || Error::Invalid("a scope is `org`, `repo:<owner/name>`, `pipeline:<name>` or `group:<name>`".into());
    if s == "org" {
        return Ok("org".into());
    }
    if let Some(g) = s.strip_prefix("group:") {
        return normalize_group(g).map(|g| format!("group:{g}")).map_err(|_| bad());
    }
    let part = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if let Some(r) = s.strip_prefix("repo:") {
        let ok = r.len() <= 200 && r.split_once('/').is_some_and(|(o, n)| part(o) && part(n));
        return if ok { Ok(format!("repo:{}", r.to_ascii_lowercase())) } else { Err(bad()) };
    }
    if let Some(p) = s.strip_prefix("pipeline:") {
        let ok = !p.is_empty() && p.len() <= 128 && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' '));
        return if ok { Ok(format!("pipeline:{p}")) } else { Err(bad()) };
    }
    Err(bad())
}

const PATH_FORMS: &str = "a path is `group/<group>/<NAME>`, `org/<NAME>`, `repo/<owner>/<repo>/<NAME>` or `pipeline/<name>/<NAME>`";

/// The scope that a path's leading segments name: `org`, `group/<g>`, `repo/<owner>/<repo>`, `pipeline/<name>`.
fn scope_of_segments(segs: &[&str]) -> Result<String> {
    let scope = match segs {
        ["org"] => "org".to_string(),
        ["group", g] => format!("group:{g}"),
        ["repo", o, r] => format!("repo:{o}/{r}"),
        ["pipeline", p] => format!("pipeline:{p}"),
        _ => return Err(Error::Invalid(PATH_FORMS.into())),
    };
    normalize_scope(&scope).map_err(|_| Error::Invalid(PATH_FORMS.into()))
}

fn clean_segments(segs: &[&str]) -> bool {
    segs.iter().all(|s| !s.is_empty() && *s != "." && *s != "..")
}

/// A secret's path (radiance-flow#41, like Vault KV) -> `(scope, NAME)`: `group/<g>/<NAME>` is scope `group:<g>`,
/// `org/<NAME>` is `org`, `repo/<owner>/<repo>/<NAME>` is `repo:<owner>/<repo>`, `pipeline/<name>/<NAME>` is
/// `pipeline:<name>`. A leading slash is ignored; an empty segment, `.`/`..` or a trailing slash is malformed.
pub fn parse_secret_path(path: &str) -> Result<(String, String)> {
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if !clean_segments(&segs) {
        return Err(Error::Invalid(PATH_FORMS.into()));
    }
    let (name, head) = segs.split_last().ok_or_else(|| Error::Invalid(PATH_FORMS.into()))?;
    Ok((scope_of_segments(head)?, normalize_name(name)?))
}

/// The scope behind a list prefix such as `group/headscale-oidc/` (the trailing slash is optional here).
pub fn parse_scope_prefix(prefix: &str) -> Result<String> {
    let segs: Vec<&str> = prefix.trim_start_matches('/').trim_end_matches('/').split('/').collect();
    if !clean_segments(&segs) {
        return Err(Error::Invalid("a prefix is `group/<group>/`, `org/`, `repo/<owner>/<repo>/` or `pipeline/<name>/`".into()));
    }
    scope_of_segments(&segs)
}

/// A scope as a path prefix without the trailing slash: `group:x` -> `group/x`, `org` -> `org`.
pub fn scope_path(scope: &str) -> String {
    match scope.split_once(':') {
        Some((kind, rest)) => format!("{kind}/{rest}"),
        None => scope.to_string(),
    }
}

/// The canonical path of a stored `(scope, NAME)`; the inverse of `parse_secret_path`.
pub fn secret_path(scope: &str, name: &str) -> String {
    format!("{}/{name}", scope_path(scope))
}

fn query_like(q: &str) -> String {
    format!("%{}%", like_escape(&q.trim().to_ascii_uppercase()))
}

impl Engine {
    /// Whether secrets can be saved and read (a key was configured).
    pub fn secrets_ready(&self) -> bool {
        self.cfg.secret_key.is_some()
    }

    pub async fn list_secrets(self: &Arc<Self>, req: pb::ListSecretsRequest) -> Result<pb::ListSecretsResponse> {
        let scope = normalize_scope(&req.scope)?;
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().map(|p| p.after.clone()).unwrap_or_default();
        let like = query_like(&req.query);
        let s2 = scope.clone();
        let (mut rows, total) = self
            .store
            .read(move |c| {
                let total: i64 = c.query_row(
                    "SELECT COUNT(*) FROM secrets WHERE scope = ?1 AND name LIKE ?2 ESCAPE '\\'",
                    params![s2, like],
                    |r| r.get(0),
                )?;
                let mut st = c.prepare(
                    "SELECT name, updated_at, updated_by FROM secrets
                     WHERE scope = ?1 AND name LIKE ?2 ESCAPE '\\' AND name > ?3 ORDER BY name LIMIT ?4",
                )?;
                let rows = st
                    .query_map(params![s2, like, after, size as i64 + 1], |r| {
                        Ok(pb::SecretEntry { scope: s2.clone(), name: r.get(0)?, updated_at: r.get(1)?, updated_by: r.get(2)? })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((rows, total))
            })
            .await?;
        let next = if rows.len() > size {
            rows.truncate(size);
            rows.last().map(|r| r.name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        Ok(pb::ListSecretsResponse { secrets: rows, page: Some(pb::PageInfo { next, total }), store_ready: self.secrets_ready() })
    }

    /// One secret's value (radiance-flow#41). The caller has already checked the token's `secret.get` scope. The value
    /// leaves only in the return value: nothing here logs it, and the audit entry is the caller's (path, never value).
    /// `(value, updated_at)`; NotFound when the scope has no such name.
    pub async fn get_secret_value(self: &Arc<Self>, scope: &str, name: &str) -> Result<(String, i64)> {
        let scope = normalize_scope(scope)?;
        let name = normalize_name(name)?;
        let key = self.cfg.secret_key.as_ref().ok_or_else(|| Error::Unavailable(NO_KEY.into()))?;
        let (s2, n2) = (scope.clone(), name.clone());
        let row = self
            .store
            .read(move |c| {
                c.query_row("SELECT ciphertext, nonce, updated_at FROM secrets WHERE scope = ?1 AND name = ?2", params![s2, n2], |r| {
                    Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, i64>(2)?))
                })
                .optional()
            })
            .await?;
        let (ct, nonce, at) = row.ok_or_else(|| Error::NotFound(format!("secret {}", secret_path(&scope, &name))))?;
        Ok((key.open(&scope, &name, &ct, &nonce)?, at))
    }

    /// Every secret name saved in one scope, sorted; names only.
    pub async fn secret_names(self: &Arc<Self>, scope: &str) -> Result<Vec<String>> {
        let scope = normalize_scope(scope)?;
        self.store
            .read(move |c| {
                let mut st = c.prepare("SELECT name FROM secrets WHERE scope = ?1 ORDER BY name")?;
                st.query_map(params![scope], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    pub async fn put_secret(self: &Arc<Self>, req: pb::PutSecretRequest, actor: &str) -> Result<pb::SecretEntry> {
        let scope = normalize_scope(&req.scope)?;
        let name = normalize_name(&req.name)?;
        if req.value.is_empty() {
            return Err(Error::Invalid("a secret's value can't be empty".into()));
        }
        if req.value.len() > MAX_SECRET {
            return Err(Error::Invalid(format!("a secret is at most {MAX_SECRET} bytes")));
        }
        let key = self.cfg.secret_key.as_ref().ok_or_else(|| Error::Unavailable(NO_KEY.into()))?;
        let (ct, nonce) = key.seal(&scope, &name, &req.value)?;
        let now = self.now();
        let (s2, n2, a2) = (scope.clone(), name.clone(), actor.to_string());
        let existed = self
            .store
            .write(move |c| {
                if !group_gate(c, &s2)? {
                    return Ok(None);
                }
                let existed = c
                    .query_row("SELECT 1 FROM secrets WHERE scope = ?1 AND name = ?2", params![s2, n2], |_| Ok(()))
                    .is_ok();
                c.execute(
                    "INSERT INTO secrets(scope, name, ciphertext, nonce, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(scope, name) DO UPDATE SET ciphertext = excluded.ciphertext, nonce = excluded.nonce,
                       updated_at = excluded.updated_at, updated_by = excluded.updated_by",
                    params![s2, n2, ct, nonce, now, a2],
                )?;
                touch_group(c, &s2, now, &a2)?;
                Ok(Some(existed))
            })
            .await?
            .ok_or_else(|| no_group(&scope))?;
        self.audit(actor, "", if existed { "secret.replace" } else { "secret.create" }, &format!("{scope} {name}"), "");
        self.secrets_changed("secret.put", &scope, &name, now, actor).await;
        Ok(pb::SecretEntry { scope, name, updated_at: now, updated_by: actor.to_string() })
    }

    pub async fn delete_secret(self: &Arc<Self>, scope: &str, name: &str, actor: &str) -> Result<()> {
        let scope = normalize_scope(scope)?;
        let name = normalize_name(name)?;
        let (s2, n2, a2, now) = (scope.clone(), name.clone(), actor.to_string(), self.now());
        let n = self
            .store
            .write(move |c| {
                let n = c.execute("DELETE FROM secrets WHERE scope = ?1 AND name = ?2", params![s2, n2])?;
                if n > 0 {
                    touch_group(c, &s2, now, &a2)?;
                }
                Ok(n)
            })
            .await?;
        if n == 0 {
            return Err(Error::NotFound(format!("secret {name} in {scope}")));
        }
        self.audit(actor, "", "secret.delete", &format!("{scope} {name}"), "");
        self.secrets_changed("secret.delete", &scope, &name, now, actor).await;
        Ok(())
    }

    pub async fn list_variables(self: &Arc<Self>, req: pb::ListVariablesRequest) -> Result<pb::ListVariablesResponse> {
        let scope = normalize_scope(&req.scope)?;
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().map(|p| p.after.clone()).unwrap_or_default();
        let like = query_like(&req.query);
        let s2 = scope.clone();
        let (mut rows, total) = self
            .store
            .read(move |c| {
                let total: i64 = c.query_row(
                    "SELECT COUNT(*) FROM variables WHERE scope = ?1 AND name LIKE ?2 ESCAPE '\\'",
                    params![s2, like],
                    |r| r.get(0),
                )?;
                let mut st = c.prepare(
                    "SELECT name, value, updated_at, updated_by FROM variables
                     WHERE scope = ?1 AND name LIKE ?2 ESCAPE '\\' AND name > ?3 ORDER BY name LIMIT ?4",
                )?;
                let rows = st
                    .query_map(params![s2, like, after, size as i64 + 1], |r| {
                        Ok(pb::Variable { scope: s2.clone(), name: r.get(0)?, value: r.get(1)?, updated_at: r.get(2)?, updated_by: r.get(3)? })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((rows, total))
            })
            .await?;
        let next = if rows.len() > size {
            rows.truncate(size);
            rows.last().map(|r| r.name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        Ok(pb::ListVariablesResponse { variables: rows, page: Some(pb::PageInfo { next, total }) })
    }

    pub async fn put_variable(self: &Arc<Self>, req: pb::PutVariableRequest, actor: &str) -> Result<pb::Variable> {
        let scope = normalize_scope(&req.scope)?;
        let name = normalize_name(&req.name)?;
        if req.value.len() > MAX_VARIABLE {
            return Err(Error::Invalid(format!("a variable is at most {MAX_VARIABLE} bytes")));
        }
        let now = self.now();
        let (s2, n2, v2, a2) = (scope.clone(), name.clone(), req.value.clone(), actor.to_string());
        let existed = self
            .store
            .write(move |c| {
                if !group_gate(c, &s2)? {
                    return Ok(None);
                }
                let existed = c.query_row("SELECT 1 FROM variables WHERE scope = ?1 AND name = ?2", params![s2, n2], |_| Ok(())).is_ok();
                c.execute(
                    "INSERT INTO variables(scope, name, value, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(scope, name) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at,
                       updated_by = excluded.updated_by",
                    params![s2, n2, v2, now, a2],
                )?;
                touch_group(c, &s2, now, &a2)?;
                Ok(Some(existed))
            })
            .await?
            .ok_or_else(|| no_group(&scope))?;
        // a variable's value is not secret, but the audit log still records only what changed, not its content
        self.audit(actor, "", if existed { "variable.replace" } else { "variable.create" }, &format!("{scope} {name}"), "");
        self.secrets_changed("variable.put", &scope, &name, now, actor).await;
        Ok(pb::Variable { scope, name, value: req.value, updated_at: now, updated_by: actor.to_string() })
    }

    pub async fn delete_variable(self: &Arc<Self>, scope: &str, name: &str, actor: &str) -> Result<()> {
        let scope = normalize_scope(scope)?;
        let name = normalize_name(name)?;
        let (s2, n2, a2, now) = (scope.clone(), name.clone(), actor.to_string(), self.now());
        let n = self
            .store
            .write(move |c| {
                let n = c.execute("DELETE FROM variables WHERE scope = ?1 AND name = ?2", params![s2, n2])?;
                if n > 0 {
                    touch_group(c, &s2, now, &a2)?;
                }
                Ok(n)
            })
            .await?;
        if n == 0 {
            return Err(Error::NotFound(format!("variable {name} in {scope}")));
        }
        self.audit(actor, "", "variable.delete", &format!("{scope} {name}"), "");
        self.secrets_changed("variable.delete", &scope, &name, now, actor).await;
        Ok(())
    }

    /// Tells subscribers a secret or variable changed (radiance-flow#38): topic `flow.secrets`, key = the scope and type
    /// `secret.put|secret.delete|variable.put|variable.delete`, so a subscription on one group starts that app's config
    /// pipeline by itself. The payload is the name and who, never a value. A failed publish is logged and doesn't undo
    /// the change: the value is saved, and the app's config run can still be started by hand.
    async fn secrets_changed(self: &Arc<Self>, kind: &str, scope: &str, name: &str, at: i64, by: &str) {
        let payload = serde_json::json!({"scope": scope, "name": name, "updated_at": at, "by": by});
        let ev = pb::Event {
            topic: SECRETS_TOPIC.into(),
            key: scope.into(),
            r#type: kind.into(),
            payload: payload.to_string().into_bytes(),
            ..Default::default()
        };
        if let Err(e) = self.publish("flow", ev).await {
            tracing::warn!("secrets: could not publish {kind} for {name} in {scope}: {e}");
        }
    }

    /// Every scope with saved secrets or variables, plus the organisation, each with its counts. `exists` is false for
    /// a pipeline that is not saved (yet, or any more) and for a repository Flow does not know: the values stay reachable.
    pub async fn list_scopes(self: &Arc<Self>) -> Result<pb::ListScopesResponse> {
        let scopes = self
            .store
            .read(|c| {
                let mut counts: BTreeMap<String, (i64, i64)> = BTreeMap::new();
                let mut s = c.prepare("SELECT scope, COUNT(*) FROM secrets GROUP BY scope")?;
                for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                    let (k, n) = r?;
                    counts.entry(k).or_default().0 = n;
                }
                let mut s = c.prepare("SELECT scope, COUNT(*) FROM variables GROUP BY scope")?;
                for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                    let (k, n) = r?;
                    counts.entry(k).or_default().1 = n;
                }
                let mut known = std::collections::BTreeSet::new();
                let mut s = c.prepare("SELECT name, repo FROM pipelines")?;
                for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                    let (name, repo) = r?;
                    known.insert(format!("pipeline:{name}"));
                    if !repo.is_empty() {
                        known.insert(format!("repo:{}", repo.to_ascii_lowercase()));
                    }
                }
                let mut s = c.prepare("SELECT full_name FROM gh_repos")?;
                for r in s.query_map([], |r| r.get::<_, String>(0))? {
                    known.insert(format!("repo:{}", r?.to_ascii_lowercase()));
                }
                let mut s = c.prepare("SELECT name FROM variable_groups")?;
                for r in s.query_map([], |r| r.get::<_, String>(0))? {
                    let g = format!("group:{}", r?);
                    counts.entry(g.clone()).or_default();
                    known.insert(g);
                }
                counts.entry("org".into()).or_default();
                Ok(counts
                    .into_iter()
                    .map(|(scope, (secrets, variables))| {
                        let exists = scope == "org" || known.contains(&scope);
                        pb::ScopeInfo { scope, secrets, variables, exists }
                    })
                    .collect::<Vec<_>>())
            })
            .await?;
        Ok(pb::ListScopesResponse { scopes, store_ready: self.secrets_ready() })
    }

    /// The secrets and variables in effect for a run of `pipeline` (loaded from `repo`, may be empty) that links
    /// `groups`: first found wins, in this order: the pipeline's scope, the repository's, the linked groups' (in the
    /// order listed), the organisation's, then flow.toml's deprecated `[secrets]`.
    /// Names are upper case (flow.toml's keep their own case). A secret that cannot be decrypted (no key, a wrong key)
    /// is left out and logged by name; the step that needs it then fails with "unknown secret". A linked group that
    /// does not exist is reported in `missing` (the run fails with a clear error); the rest still resolve.
    pub(crate) async fn resolve_scoped(self: &Arc<Self>, pipeline: &str, repo: &str, groups: &[String]) -> Resolved {
        let mut secrets = self.cfg.secrets.clone();
        let mut vars = BTreeMap::new();
        let mut missing: Vec<String> = Vec::new();
        let mut scopes = vec!["org".to_string()];
        // lowest first: the last listed group goes in before the first listed one
        for g in groups.iter().rev() {
            match normalize_group(g) {
                Ok(n) => scopes.push(format!("group:{n}")),
                Err(_) => missing.push(g.clone()),
            }
        }
        if let Ok(s) = normalize_scope(&format!("repo:{repo}"))
            && !repo.is_empty()
        {
            scopes.push(s);
        }
        if let Ok(s) = normalize_scope(&format!("pipeline:{pipeline}")) {
            scopes.push(s);
        }
        let sc = scopes.clone();
        let rows = self
            .store
            .read(move |c| {
                let mut sec = Vec::new();
                let mut var = Vec::new();
                let mut gone = Vec::new();
                for scope in &sc {
                    if let Some(g) = scope.strip_prefix("group:")
                        && c.query_row("SELECT 1 FROM variable_groups WHERE name = ?1", [g], |_| Ok(())).optional()?.is_none()
                    {
                        gone.push(g.to_string());
                        continue;
                    }
                    let mut s = c.prepare("SELECT name, ciphertext, nonce FROM secrets WHERE scope = ?1")?;
                    for r in s.query_map([scope], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Vec<u8>>(2)?)))? {
                        let (n, ct, nonce) = r?;
                        sec.push((scope.clone(), n, ct, nonce));
                    }
                    let mut s = c.prepare("SELECT name, value FROM variables WHERE scope = ?1")?;
                    for r in s.query_map([scope], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                        var.push(r?);
                    }
                }
                Ok((sec, var, gone))
            })
            .await;
        let (sec, var, gone) = match rows {
            Ok(x) => x,
            Err(e) => {
                tracing::error!("secrets: could not read the store: {e}");
                return Resolved { secrets, vars, missing };
            }
        };
        // report the groups in the order the pipeline lists them
        for g in groups {
            if (gone.contains(g) || normalize_group(g).is_err()) && !missing.contains(g) {
                missing.push(g.clone());
            }
        }
        missing.sort_by_key(|m| groups.iter().position(|g| g == m));
        // scopes were read in precedence order, lowest first, so a later insert replaces an earlier one
        for (name, value) in var {
            vars.insert(name, value);
        }
        for (scope, name, ct, nonce) in sec {
            let Some(key) = &self.cfg.secret_key else {
                tracing::warn!("secrets: {name} in {scope} is saved but Flow has no secrets key, so it is not available");
                continue;
            };
            match key.open(&scope, &name, &ct, &nonce) {
                Ok(v) => {
                    secrets.insert(name.clone(), v);
                }
                Err(e) => tracing::warn!("secrets: {e}"),
            }
        }
        Resolved { secrets, vars, missing }
    }

    pub async fn list_groups(self: &Arc<Self>, req: pb::ListGroupsRequest) -> Result<pb::ListGroupsResponse> {
        let size = page_size(req.page.as_ref());
        let after = req.page.as_ref().map(|p| p.after.clone()).unwrap_or_default();
        let like = format!("%{}%", like_escape(&req.query.trim().to_ascii_lowercase()));
        let (mut rows, total) = self
            .store
            .read(move |c| {
                let total: i64 = c.query_row(
                    "SELECT COUNT(*) FROM variable_groups WHERE (LOWER(name) LIKE ?1 ESCAPE '\\' OR LOWER(description) LIKE ?1 ESCAPE '\\')",
                    [&like],
                    |r| r.get(0),
                )?;
                let mut st = c.prepare(
                    "SELECT name, description, created_at, created_by, updated_at, updated_by,
                       (SELECT COUNT(*) FROM secrets WHERE scope = 'group:' || g.name),
                       (SELECT COUNT(*) FROM variables WHERE scope = 'group:' || g.name)
                     FROM variable_groups g
                     WHERE (LOWER(name) LIKE ?1 ESCAPE '\\' OR LOWER(description) LIKE ?1 ESCAPE '\\') AND name > ?2
                     ORDER BY name LIMIT ?3",
                )?;
                let rows = st
                    .query_map(params![like, after, size as i64 + 1], |r| {
                        Ok(pb::VariableGroup {
                            name: r.get(0)?,
                            description: r.get(1)?,
                            created_at: r.get(2)?,
                            created_by: r.get(3)?,
                            updated_at: r.get(4)?,
                            updated_by: r.get(5)?,
                            secrets: r.get(6)?,
                            variables: r.get(7)?,
                            used_by: Vec::new(),
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((rows, total))
            })
            .await?;
        let next = if rows.len() > size {
            rows.truncate(size);
            rows.last().map(|r| r.name.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        let links = self.store.read(links_in).await?;
        for g in &mut rows {
            g.used_by = links.get(&g.name).cloned().unwrap_or_default();
        }
        Ok(pb::ListGroupsResponse { groups: rows, page: Some(pb::PageInfo { next, total }) })
    }

    /// Creates the group, or edits its description (the name never changes).
    pub async fn put_group(self: &Arc<Self>, req: pb::PutGroupRequest, actor: &str) -> Result<pb::VariableGroup> {
        let name = normalize_group(&req.name)?;
        let description = req.description.trim().to_string();
        if description.chars().count() > MAX_DESCRIPTION {
            return Err(Error::Invalid(format!("a description is at most {MAX_DESCRIPTION} characters")));
        }
        let now = self.now();
        let (n2, d2, a2) = (name.clone(), description, actor.to_string());
        let created = self.store.write(move |c| upsert_group(c, &n2, &d2, now, &a2)).await?;
        self.audit(actor, "", if created { "group.create" } else { "group.update" }, &name, "");
        let all = self.list_groups(pb::ListGroupsRequest { query: name.clone(), page: Some(pb::Page { size: 500, after: String::new() }) }).await?;
        all.groups.into_iter().find(|g| g.name == name).ok_or_else(|| Error::Internal("group".into()))
    }

    /// Deletes the group and the values in it. Refused while a saved pipeline links it (the pipelines are named).
    pub async fn delete_group(self: &Arc<Self>, name: &str, actor: &str) -> Result<()> {
        let name = normalize_group(name)?;
        let n2 = name.clone();
        let outcome = self
            .store
            .write(move |c| {
                let used = links_in(c)?.remove(&n2).unwrap_or_default();
                if !used.is_empty() {
                    return Ok(Err(used));
                }
                let scope = format!("group:{n2}");
                c.execute("DELETE FROM secrets WHERE scope = ?1", [&scope])?;
                c.execute("DELETE FROM variables WHERE scope = ?1", [&scope])?;
                Ok(Ok(c.execute("DELETE FROM variable_groups WHERE name = ?1", [&n2])?))
            })
            .await?;
        match outcome {
            Err(used) => Err(Error::Precondition(format!("variable group {name} is linked by pipeline {}: unlink it there first", used.join(", ")))),
            Ok(0) => Err(Error::NotFound(format!("variable group {name}"))),
            Ok(_) => {
                self.audit(actor, "", "group.delete", &name, "");
                Ok(())
            }
        }
    }
}

/// What a run gets from the store (see [`Engine::resolve_scoped`]).
pub(crate) struct Resolved {
    pub secrets: BTreeMap<String, String>,
    pub vars: BTreeMap<String, String>,
    /// Linked variable groups that do not exist, in the order the pipeline lists them.
    pub missing: Vec<String>,
}

const MAX_DESCRIPTION: usize = 500;

/// Saved pipelines' linked groups: `group -> pipeline names` (sorted).
fn links_in(c: &rusqlite::Connection) -> rusqlite::Result<BTreeMap<String, Vec<String>>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut s = c.prepare("SELECT name, yaml FROM pipelines ORDER BY name")?;
    for r in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (name, yaml) = r?;
        if let Ok(def) = radiance_flow_pipelines::parse(&yaml) {
            for g in def.groups {
                let list = out.entry(g).or_default();
                if !list.contains(&name) {
                    list.push(name.clone());
                }
            }
        }
    }
    Ok(out)
}

/// Creates the group row or edits its description; true when it was created.
fn upsert_group(c: &rusqlite::Connection, name: &str, description: &str, now: i64, actor: &str) -> rusqlite::Result<bool> {
    let existed = c.query_row("SELECT 1 FROM variable_groups WHERE name = ?1", [name], |_| Ok(())).optional()?.is_some();
    c.execute(
        "INSERT INTO variable_groups(name, description, created_at, created_by, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET description = excluded.description, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        params![name, description, now, actor],
    )?;
    Ok(!existed)
}

/// A value may only be saved into a group that exists (any other scope needs no check).
fn group_gate(c: &rusqlite::Connection, scope: &str) -> rusqlite::Result<bool> {
    match scope.strip_prefix("group:") {
        Some(g) => Ok(c.query_row("SELECT 1 FROM variable_groups WHERE name = ?1", [g], |_| Ok(())).optional()?.is_some()),
        None => Ok(true),
    }
}

/// A change to a group's values is a change to the group.
fn touch_group(c: &rusqlite::Connection, scope: &str, now: i64, actor: &str) -> rusqlite::Result<()> {
    if let Some(g) = scope.strip_prefix("group:") {
        c.execute("UPDATE variable_groups SET updated_at = ?2, updated_by = ?3 WHERE name = ?1", params![g, now, actor])?;
    }
    Ok(())
}

fn no_group(scope: &str) -> Error {
    Error::NotFound(format!("variable group {}: create it first", scope.strip_prefix("group:").unwrap_or(scope)))
}

/// What [`move_scope`] did, by name only (never a value).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Moved {
    pub secrets: Vec<String>,
    pub variables: Vec<String>,
    /// Names already in the target scope that were left as they are (the move is idempotent and never overwrites).
    pub kept: Vec<String>,
    pub group_created: bool,
}

fn audit_move(tx: &rusqlite::Transaction<'_>, ids: &crate::id::IdGen, now: i64, actor: &str, action: &str, target: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO audit(id, at, actor, app, action, target, detail) VALUES (?1, ?2, ?3, '', ?4, ?5, '')",
        params![ids.next(now).to_bytes().to_vec(), now, actor, action, target],
    )
    .map(|_| ())
}

/// One-off and idempotent: moves every secret and variable of scope `from` into `to` inside ONE transaction. A secret
/// is opened with its old AAD (`from|NAME`) and sealed again under the new one (`to|NAME`); a name that already exists
/// in `to` is left alone (so a second run changes nothing and never replaces a newer value). A `group:` target is
/// created when missing. Nothing is returned, logged or audited with a value; each move is audited by name.
pub fn move_scope(
    conn: &mut rusqlite::Connection,
    key: Option<&SecretKey>,
    from: &str,
    to: &str,
    now: i64,
    actor: &str,
    ids: &crate::id::IdGen,
) -> Result<Moved> {
    let from = normalize_scope(from)?;
    let to = normalize_scope(to)?;
    if from == to {
        return Err(Error::Invalid("the source and the target are the same scope".into()));
    }
    let tx = conn.transaction()?;
    let mut done = Moved::default();
    let secrets: Vec<(String, Vec<u8>, Vec<u8>, i64, String)> = {
        let mut s = tx.prepare("SELECT name, ciphertext, nonce, updated_at, updated_by FROM secrets WHERE scope = ?1 ORDER BY name")?;
        s.query_map([&from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let vars: Vec<(String, String, i64, String)> = {
        let mut s = tx.prepare("SELECT name, value, updated_at, updated_by FROM variables WHERE scope = ?1 ORDER BY name")?;
        s.query_map([&from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?
    };
    if let Some(g) = to.strip_prefix("group:")
        && (!secrets.is_empty() || !vars.is_empty())
        && !group_gate(&tx, &to)?
    {
        let desc = from.strip_prefix("pipeline:").map_or_else(String::new, |p| format!("Moved from pipeline {p}"));
        upsert_group(&tx, g, &desc, now, actor)?;
        done.group_created = true;
        audit_move(&tx, ids, now, actor, "group.create", g)?;
    }
    for (name, ct, nonce, at, by) in secrets {
        let taken = tx.query_row("SELECT 1 FROM secrets WHERE scope = ?1 AND name = ?2", params![to, name], |_| Ok(())).optional()?.is_some();
        if taken {
            done.kept.push(name);
            continue;
        }
        let key = key.ok_or_else(|| Error::Unavailable(NO_KEY.into()))?;
        let plain = key.open(&from, &name, &ct, &nonce)?;
        let (ct2, nonce2) = key.seal(&to, &name, &plain)?;
        tx.execute(
            "INSERT INTO secrets(scope, name, ciphertext, nonce, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![to, name, ct2, nonce2, at, by],
        )?;
        tx.execute("DELETE FROM secrets WHERE scope = ?1 AND name = ?2", params![from, name])?;
        audit_move(&tx, ids, now, actor, "secret.move", &format!("{from} -> {to} {name}"))?;
        done.secrets.push(name);
    }
    for (name, value, at, by) in vars {
        let taken = tx.query_row("SELECT 1 FROM variables WHERE scope = ?1 AND name = ?2", params![to, name], |_| Ok(())).optional()?.is_some();
        if taken {
            done.kept.push(name);
            continue;
        }
        tx.execute(
            "INSERT INTO variables(scope, name, value, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![to, name, value, at, by],
        )?;
        tx.execute("DELETE FROM variables WHERE scope = ?1 AND name = ?2", params![from, name])?;
        audit_move(&tx, ids, now, actor, "variable.move", &format!("{from} -> {to} {name}"))?;
        done.variables.push(name);
    }
    if !done.secrets.is_empty() || !done.variables.is_empty() {
        touch_group(&tx, &to, now, actor)?;
    }
    tx.commit()?;
    Ok(done)
}

/// [`move_scope`] on the database file (the `radiance-flow secrets move-scope` command): opens it beside a running
/// server (WAL, a 30 second busy timeout), makes sure the groups table is there, and audits as `actor`.
pub fn move_scope_in_db(db: &Path, key: Option<&SecretKey>, from: &str, to: &str, actor: &str) -> Result<Moved> {
    if !db.exists() {
        return Err(Error::NotFound(format!("database {}", db.display())));
    }
    let mut conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(std::time::Duration::from_secs(30))?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    let has: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('secrets', 'variables', 'audit')", [], |r| r.get(0))?;
    if has != 3 {
        return Err(Error::Precondition("this database has no secrets tables yet: start the new Flow once first".into()));
    }
    conn.execute_batch(crate::store::SCHEMA_V7)?;
    let now = crate::clock::SystemClock.now_ms();
    move_scope(&mut conn, key, from, to, now, actor, &crate::id::IdGen::new())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn key(b: u8) -> SecretKey {
        SecretKey::from_bytes([b; 32])
    }

    #[test]
    fn paths_map_one_to_one_to_scope_and_name() {
        let ok = |p: &str| parse_secret_path(p).unwrap();
        assert_eq!(ok("group/headscale-oidc/HEADPLANE_OIDC_SECRET"), ("group:headscale-oidc".into(), "HEADPLANE_OIDC_SECRET".into()));
        assert_eq!(ok("/org/deploy_key"), ("org".into(), "DEPLOY_KEY".into()));
        assert_eq!(ok("repo/Acme/App/token"), ("repo:acme/app".into(), "TOKEN".into()));
        assert_eq!(ok("pipeline/deploy site/KEY"), ("pipeline:deploy site".into(), "KEY".into()));
        for (scope, name) in [("group:g", "A"), ("org", "B"), ("repo:o/r", "C"), ("pipeline:p", "D")] {
            assert_eq!(parse_secret_path(&secret_path(scope, name)).unwrap(), (scope.to_string(), name.to_string()));
        }
        assert_eq!(parse_scope_prefix("group/headscale-oidc/").unwrap(), "group:headscale-oidc");
        assert_eq!(parse_scope_prefix("org/").unwrap(), "org");
        // malformed: nothing guessed
        for bad in ["", "org", "org/", "group/x", "group/x/", "group//A", "group/x/A/B", "nope/x/A", "group/../A", "group/X Y/A", "org/1A", "repo/a/A"] {
            assert!(matches!(parse_secret_path(bad), Err(Error::Invalid(_))), "{bad} should be refused");
        }
        assert!(parse_scope_prefix("group/").is_err() && parse_scope_prefix("").is_err());
    }

    #[test]
    fn round_trip() {
        let k = key(1);
        let (ct, nonce) = k.seal("org", "TOKEN", "hunter2").unwrap();
        assert_eq!(k.open("org", "TOKEN", &ct, &nonce).unwrap(), "hunter2");
        assert!(!ct.windows(7).any(|w| w == b"hunter2"));
    }

    #[test]
    fn wrong_key_fails_without_the_value() {
        let (ct, nonce) = key(1).seal("org", "TOKEN", "hunter2").unwrap();
        let e = key(2).open("org", "TOKEN", &ct, &nonce).unwrap_err().to_string();
        assert!(e.contains("could not decrypt") && !e.contains("hunter2"), "{e}");
    }

    #[test]
    fn same_value_different_ciphertext() {
        let k = key(1);
        let a = k.seal("org", "T", "same").unwrap();
        let b = k.seal("org", "T", "same").unwrap();
        assert_ne!(a.0, b.0);
        assert_ne!(a.1, b.1);
    }

    #[test]
    fn aad_binds_scope_and_name() {
        let k = key(1);
        let (ct, nonce) = k.seal("org", "A", "v").unwrap();
        assert!(k.open("repo:x/y", "A", &ct, &nonce).is_err());
        assert!(k.open("org", "B", &ct, &nonce).is_err());
        assert!(k.open("org", "A", &ct, &nonce).is_ok());
    }

    #[test]
    fn debug_hides_the_key() {
        assert_eq!(format!("{:?}", key(7)), "SecretKey(..)");
    }

    #[test]
    fn names_and_scopes() {
        assert_eq!(normalize_name("github_token").unwrap(), "GITHUB_TOKEN");
        assert_eq!(normalize_name("_X1").unwrap(), "_X1");
        assert!(normalize_name("1X").is_err());
        assert!(normalize_name("").is_err());
        assert!(normalize_name("A-B").is_err());
        assert!(normalize_name(&"A".repeat(65)).is_err());
        assert!(normalize_name(&"A".repeat(64)).is_ok());
        assert_eq!(normalize_scope("repo:Radiance/Flow").unwrap(), "repo:radiance/flow");
        assert_eq!(normalize_scope("pipeline:deploy site").unwrap(), "pipeline:deploy site");
        assert!(normalize_scope("repo:nope").is_err());
        assert!(normalize_scope("team:x").is_err());
        assert!(normalize_scope("pipeline:").is_err());
    }

    #[test]
    fn key_files() {
        let k = key(9);
        assert_eq!(SecretKey::from_file_text(&k.to_file_text()).unwrap(), k);
        assert!(SecretKey::from_file_text("abcd").is_err());
        assert!(SecretKey::from_file_text("zz").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn key_file_new_is_0600_and_never_overwritten_and_loads() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("secrets.key");
        SecretKey::write_new(&p).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let first = std::fs::read_to_string(&p).unwrap();
        assert!(SecretKey::write_new(&p).unwrap_err().contains("already exists"));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), first);
        assert!(SecretKey::load(&p).is_ok());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(SecretKey::load(&p).unwrap_err().contains("0600"));
    }

    #[test]
    fn a_systemd_credential_may_be_group_readable_but_never_other_readable_or_writable() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("secrets-key");
        SecretKey::write_new(&p).unwrap();
        for ok in [0o400, 0o440, 0o600] {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(ok)).unwrap();
            assert!(SecretKey::load_credential(&p).is_ok(), "{ok:o}");
        }
        // the plain key file keeps the strict rule
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o440)).unwrap();
        assert!(SecretKey::load(&p).is_err());
        for bad in [0o444, 0o460, 0o404, 0o470] {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(bad)).unwrap();
            assert!(SecretKey::load_credential(&p).is_err(), "{bad:o}");
        }
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}
