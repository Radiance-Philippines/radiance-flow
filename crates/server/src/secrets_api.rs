//! Secrets and variables (secrets.proto): staff (monitor scope) read names, only the admin scope changes anything.
//! Nothing here ever returns, logs or audits a secret's value.
use radiance_flow_core::pb;
use radiance_flow_core::secrets::{normalize_name, normalize_scope};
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
