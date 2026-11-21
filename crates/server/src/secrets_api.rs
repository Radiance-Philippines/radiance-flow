//! Secrets and variables (secrets.proto): staff (monitor scope) read names, only the admin scope changes anything.
//! Nothing here ever returns, logs or audits a secret's value.
use radiance_flow_core::pb;
use radiance_flow_core::secrets::{normalize_name, normalize_scope, parse_scope_prefix, parse_secret_path, scope_path, secret_path};
use radiance_flow_core::{Error, Result};

use crate::api::Api;
use crate::auth::Principal;

impl Api {
    pub async fn secrets_list_secrets(&self, p: &Principal, r: pb::ListSecretsRequest) -> Result<pb::ListSecretsResponse> {
        p.require_monitor()?;
        self.engine.list_secrets(r).await
    }

    pub async fn secrets_put_secret(&self, p: &Principal, r: pb::PutSecretRequest) -> Result<pb::SecretEntry> {
        if !p.is_admin() {
            may_put_one(p, &r.scope, &r.name)?;
        }
        self.engine.put_secret(r, &p.who()).await
    }

    /// Reads one secret by path (radiance-flow#41). Order: the path must parse (400), the token must hold `secret.get`
    /// for it (403, whether or not the secret exists, so a probe learns nothing), the token's read rate (429), then the
    /// value (404 when unknown). Every refused or served read is audited with the path, the token and the address.
    pub async fn secrets_get_secret_value(&self, p: &Principal, r: pb::GetSecretValueRequest) -> Result<pb::SecretValue> {
        if !crate::serve::reach_may_read_secrets() {
            // the listener that carried this request may not answer a secret read (defence in depth after the guard)
            return Err(Error::NotFound("not found".into()));
        }
        let (scope, name) = parse_secret_path(&r.path)?;
        let path = secret_path(&scope, &name);
        if let Err(e) = may_get(p, &path) {
            self.audit_read(p, "secret.read.denied", &path);
            return Err(e);
        }
        self.secret_reads.take(&format!("{}:{}", p.app, p.name), SECRET_READS_PER_MIN)?;
        let (value, at) = self.engine.get_secret_value(&scope, &name).await?;
        self.audit_read(p, "secret.read", &path);
        Ok(pb::SecretValue { path, value, version: at, updated_at: at })
    }

    /// The names under one scope path that this token may read: names only, never a value. Only the names whose path
    /// the token's `secret.get` scopes allow are listed, so it can't learn what it may not read.
    pub async fn secrets_list_secret_names(&self, p: &Principal, r: pb::ListSecretNamesRequest) -> Result<pb::ListSecretNamesResponse> {
        if !crate::serve::reach_may_read_secrets() {
            // the listener that carried this request may not answer a secret read (defence in depth after the guard)
            return Err(Error::NotFound("not found".into()));
        }
        let scope = parse_scope_prefix(&r.prefix)?;
        let prefix = format!("{}/", scope_path(&scope));
        if !p.scopes.iter().any(|s| s.starts_with("secret.get:")) {
            self.audit_read(p, "secret.list.denied", &prefix);
            return Err(Error::Denied(format!("this token may not read secrets under {prefix}")));
        }
        self.secret_reads.take(&format!("{}:{}", p.app, p.name), SECRET_READS_PER_MIN)?;
        let names: Vec<String> =
            self.engine.secret_names(&scope).await?.into_iter().filter(|n| may_get(p, &secret_path(&scope, n)).is_ok()).collect();
        self.audit_read(p, "secret.list", &prefix);
        let paths = names.iter().map(|n| secret_path(&scope, n)).collect();
        Ok(pb::ListSecretNamesResponse { prefix, names, paths })
    }

    /// `secret.read` and friends: who (the token), what (the path), from where (the address). Never a value.
    fn audit_read(&self, p: &Principal, action: &str, path: &str) {
        self.engine.audit(&p.who(), &p.app, action, path, &format!("token {}:{} from {}", p.app, p.name, p.ip));
    }

    pub async fn secrets_delete_secret(&self, p: &Principal, r: pb::SecretRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_secret(&r.scope, &r.name, &p.who()).await.map(|()| pb::Empty {})
    }

    pub async fn secrets_list_variables(&self, p: &Principal, r: pb::ListVariablesRequest) -> Result<pb::ListVariablesResponse> {
        p.require_monitor()?;
        self.engine.list_variables(r).await
    }

    pub async fn secrets_list_scopes(&self, p: &Principal, _r: pb::ListScopesRequest) -> Result<pb::ListScopesResponse> {
        p.require_monitor()?;
        self.engine.list_scopes().await
    }

    pub async fn secrets_list_groups(&self, p: &Principal, r: pb::ListGroupsRequest) -> Result<pb::ListGroupsResponse> {
        p.require_monitor()?;
        self.engine.list_groups(r).await
    }

    pub async fn secrets_put_group(&self, p: &Principal, r: pb::PutGroupRequest) -> Result<pb::VariableGroup> {
        p.require_admin()?;
        self.engine.put_group(r, &p.who()).await
    }

    pub async fn secrets_delete_group(&self, p: &Principal, r: pb::GroupRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_group(&r.name, &p.who()).await.map(|()| pb::Empty {})
    }

    pub async fn secrets_put_variable(&self, p: &Principal, r: pb::PutVariableRequest) -> Result<pb::Variable> {
        p.require_admin()?;
        self.engine.put_variable(r, &p.who()).await
    }

    pub async fn secrets_delete_variable(&self, p: &Principal, r: pb::VariableRef) -> Result<pb::Empty> {
        p.require_admin()?;
        self.engine.delete_variable(&r.scope, &r.name, &p.who()).await.map(|()| pb::Empty {})
    }
}

/// `secret.put:<scope>/<NAME>` lets an app token save exactly that one secret, and nothing else (radiance-flow#38): an
/// app that mints its own credential (Store's operator token for the admin) puts it here without the admin scope. Exact
/// match only, never a glob: `secret.put:group:x/*` allows nothing. It can't delete, list or touch another name or scope.
fn may_put_one(p: &Principal, scope: &str, name: &str) -> Result<()> {
    let deny = || Error::Denied(format!("this token may not save secret {name} in {scope}"));
    let want = (normalize_scope(scope).map_err(|_| deny())?, normalize_name(name).map_err(|_| deny())?);
    let ok = p.scopes.iter().filter_map(|s| s.strip_prefix("secret.put:")).filter_map(|v| v.rsplit_once('/')).any(|(sc, n)| {
        matches!((normalize_scope(sc), normalize_name(n)), (Ok(a), Ok(b)) if a == want.0 && b == want.1)
    });
    if ok { Ok(()) } else { Err(deny()) }
}

/// Reads per token per minute on `GetSecretValue` and `ListSecretNames` (an app reads a handful at start).
const SECRET_READS_PER_MIN: u32 = 60;

/// `secret.get:<path>` lets a token read exactly that secret; `secret.get:<prefix>*` every secret whose canonical path
/// starts with the prefix (`secret.get:group/headscale-oidc/*`). A `*` anywhere but the end allows nothing. Admin does
/// NOT imply it: a read is always explicit. `path` is canonical (see `secret_path`); a name written in lower case in
/// the scope still matches, because names are compared in capitals.
fn may_get(p: &Principal, path: &str) -> Result<()> {
    let ok = p.scopes.iter().filter_map(|s| s.strip_prefix("secret.get:")).any(|pat| match pat.strip_suffix('*') {
        Some(prefix) => {
            let caps = prefix.rsplit_once('/').map(|(head, tail)| format!("{head}/{}", tail.to_ascii_uppercase()));
            path.starts_with(prefix) || caps.is_some_and(|c| path.starts_with(&c))
        }
        None => parse_secret_path(pat).is_ok_and(|(sc, n)| secret_path(&sc, &n) == path),
    });
    if ok { Ok(()) } else { Err(Error::Denied(format!("this token may not read {path}"))) }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn p(scopes: &[&str]) -> Principal {
        Principal { app: "a".into(), name: "n".into(), scopes: scopes.iter().map(|s| (*s).to_string()).collect(), runner: None, actor: String::new(), ip: String::new() }
    }

    #[test]
    fn the_secret_get_scope_is_exact_or_a_trailing_prefix() {
        let t = p(&["secret.get:group/headscale-oidc/*", "secret.get:org/deploy_key", "secret.get:repo/acme/app/tok*", "secret.get:group/mid*dle/X"]);
        assert!(may_get(&t, "group/headscale-oidc/HEADPLANE_OIDC_SECRET").is_ok());
        assert!(may_get(&t, "group/headscale-oidc/HEADSCALE_OIDC_SECRET").is_ok());
        assert!(may_get(&t, "group/other/HEADPLANE_OIDC_SECRET").is_err());
        assert!(may_get(&t, "org/DEPLOY_KEY").is_ok(), "an exact path, written in any case");
        assert!(may_get(&t, "org/DEPLOY_KEY2").is_err());
        assert!(may_get(&t, "repo/acme/app/TOKEN_A").is_ok(), "a name prefix in lower case still matches the capitals");
        assert!(may_get(&t, "repo/acme/app/OTHER").is_err());
        assert!(may_get(&t, "group/middle/X").is_err(), "a * that is not last allows nothing");
        // admin does not imply it; nor does monitor, nor an empty scope list
        assert!(may_get(&p(&["admin"]), "org/DEPLOY_KEY").is_err());
        assert!(may_get(&p(&["monitor", "secret.put:org/DEPLOY_KEY"]), "org/DEPLOY_KEY").is_err());
        assert!(may_get(&p(&[]), "org/DEPLOY_KEY").is_err());
    }
}
