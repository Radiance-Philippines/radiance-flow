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
use rusqlite::params;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::jobs::{like_escape, page_size};

const MAX_SECRET: usize = 16 * 1024;
const MAX_VARIABLE: usize = 4096;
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

/// `org`, `repo:<owner/name>` (stored lower case) or `pipeline:<name>`.
pub fn normalize_scope(scope: &str) -> Result<String> {
    let s = scope.trim();
    let bad = || Error::Invalid("a scope is `org`, `repo:<owner/name>` or `pipeline:<name>`".into());
    if s == "org" {
        return Ok("org".into());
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
                let existed = c
                    .query_row("SELECT 1 FROM secrets WHERE scope = ?1 AND name = ?2", params![s2, n2], |_| Ok(()))
                    .is_ok();
                c.execute(
                    "INSERT INTO secrets(scope, name, ciphertext, nonce, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(scope, name) DO UPDATE SET ciphertext = excluded.ciphertext, nonce = excluded.nonce,
                       updated_at = excluded.updated_at, updated_by = excluded.updated_by",
                    params![s2, n2, ct, nonce, now, a2],
                )?;
                Ok(existed)
            })
            .await?;
        self.audit(actor, "", if existed { "secret.replace" } else { "secret.create" }, &format!("{scope} {name}"), "");
        Ok(pb::SecretEntry { scope, name, updated_at: now, updated_by: actor.to_string() })
    }

    pub async fn delete_secret(self: &Arc<Self>, scope: &str, name: &str, actor: &str) -> Result<()> {
        let scope = normalize_scope(scope)?;
        let name = normalize_name(name)?;
        let (s2, n2) = (scope.clone(), name.clone());
        let n = self.store.write(move |c| c.execute("DELETE FROM secrets WHERE scope = ?1 AND name = ?2", params![s2, n2])).await?;
        if n == 0 {
            return Err(Error::NotFound(format!("secret {name} in {scope}")));
        }
        self.audit(actor, "", "secret.delete", &format!("{scope} {name}"), "");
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
                let existed = c.query_row("SELECT 1 FROM variables WHERE scope = ?1 AND name = ?2", params![s2, n2], |_| Ok(())).is_ok();
                c.execute(
                    "INSERT INTO variables(scope, name, value, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(scope, name) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at,
                       updated_by = excluded.updated_by",
                    params![s2, n2, v2, now, a2],
                )?;
                Ok(existed)
            })
            .await?;
        // a variable's value is not secret, but the audit log still records only what changed, not its content
        self.audit(actor, "", if existed { "variable.replace" } else { "variable.create" }, &format!("{scope} {name}"), "");
        Ok(pb::Variable { scope, name, value: req.value, updated_at: now, updated_by: actor.to_string() })
    }

    pub async fn delete_variable(self: &Arc<Self>, scope: &str, name: &str, actor: &str) -> Result<()> {
        let scope = normalize_scope(scope)?;
        let name = normalize_name(name)?;
        let (s2, n2) = (scope.clone(), name.clone());
        let n = self.store.write(move |c| c.execute("DELETE FROM variables WHERE scope = ?1 AND name = ?2", params![s2, n2])).await?;
        if n == 0 {
            return Err(Error::NotFound(format!("variable {name} in {scope}")));
        }
        self.audit(actor, "", "variable.delete", &format!("{scope} {name}"), "");
        Ok(())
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

    /// The secrets and variables in effect for a run of `pipeline` (loaded from `repo`, may be empty): the pipeline's
    /// scope wins over the repository's, which wins over the organisation's, which wins over flow.toml's `[secrets]`.
    /// Names are upper case (flow.toml's keep their own case). A secret that cannot be decrypted (no key, a wrong key)
    /// is left out and logged by name; the step that needs it then fails with "unknown secret".
    pub(crate) async fn resolve_scoped(self: &Arc<Self>, pipeline: &str, repo: &str) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
        let mut secrets = self.cfg.secrets.clone();
        let mut vars = BTreeMap::new();
        let mut scopes = vec!["org".to_string()];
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
                for (rank, scope) in sc.iter().enumerate() {
                    let mut s = c.prepare("SELECT name, ciphertext, nonce FROM secrets WHERE scope = ?1")?;
                    for r in s.query_map([scope], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Vec<u8>>(2)?)))? {
                        let (n, ct, nonce) = r?;
                        sec.push((rank, scope.clone(), n, ct, nonce));
                    }
                    let mut s = c.prepare("SELECT name, value FROM variables WHERE scope = ?1")?;
                    for r in s.query_map([scope], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                        let (n, v) = r?;
                        var.push((rank, n, v));
                    }
                }
                Ok((sec, var))
            })
            .await;
        let (sec, var) = match rows {
            Ok(x) => x,
            Err(e) => {
                tracing::error!("secrets: could not read the store: {e}");
                return (secrets, vars);
            }
        };
        // scopes were pushed in precedence order, lowest first, so a later insert replaces an earlier one
        for (_, name, value) in var {
            vars.insert(name, value);
        }
        for (_, scope, name, ct, nonce) in sec {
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
        (secrets, vars)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn key(b: u8) -> SecretKey {
        SecretKey::from_bytes([b; 32])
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
