//! Who is calling: an app token from apps.toml (scopes), or a runner token (Flow's database). Rate limits per token.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use radiance_flow_core::{Engine, Error, Id, sha256_hex};

use crate::config::{AppsToml, TokenEntry};

#[derive(Debug, Clone)]
pub struct Principal {
    pub app: String,
    pub name: String,
    pub scopes: Vec<String>,
    /// Set for a runner token.
    pub runner: Option<Id>,
    /// The person behind an admin call (x-flow-actor from Laravel, after its owner check).
    pub actor: String,
    pub ip: String,
}

impl Principal {
    pub fn is_admin(&self) -> bool {
        self.scopes.iter().any(|s| s == "admin")
    }

    /// `kind:<value>` against the scopes (globs with a trailing *); admin may do anything.
    pub fn allows(&self, kind: &str, value: &str) -> bool {
        if self.is_admin() {
            return true;
        }
        self.scopes.iter().any(|s| {
            if s == kind {
                return true;
            }
            let Some(pat) = s.strip_prefix(kind).and_then(|r| r.strip_prefix(':')) else { return false };
            glob(pat, value)
        })
    }

    pub fn require(&self, kind: &str, value: &str) -> Result<(), Error> {
        if self.allows(kind, value) {
            Ok(())
        } else {
            Err(Error::Denied(format!("this token may not {kind} {value}")))
        }
    }

    pub fn require_admin(&self) -> Result<(), Error> {
        if self.is_admin() { Ok(()) } else { Err(Error::Denied("admin only".into())) }
    }

    pub fn require_monitor(&self) -> Result<(), Error> {
        if self.is_admin() || self.scopes.iter().any(|s| s == "monitor") { Ok(()) } else { Err(Error::Denied("monitor scope needed".into())) }
    }

    pub fn runner(&self) -> Result<Id, Error> {
        self.runner.ok_or_else(|| Error::Denied("a runner token is needed".into()))
    }

    /// Who to write in the audit log.
    pub fn who(&self) -> String {
        if self.actor.is_empty() { format!("{}:{}", self.app, self.name) } else { format!("{} ({})", self.actor, self.app) }
    }
}

/// Messages that mean "who are you?" (401) rather than "you may not" (403).
pub fn is_unauthenticated(m: &str) -> bool {
    m == NO_TOKEN || m == UNKNOWN_TOKEN
}

const NO_TOKEN: &str = "a bearer token is needed";
const UNKNOWN_TOKEN: &str = "unknown token";

pub fn glob(pat: &str, value: &str) -> bool {
    match pat.strip_suffix('*') {
        Some(prefix) => value.starts_with(prefix),
        None => pat == value,
    }
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

/// Token buckets by key: `per_min` calls a minute, refilled continuously, a full bucket at the start.
#[derive(Default)]
pub struct Buckets(Mutex<HashMap<String, Bucket>>);

impl Buckets {
    pub fn take(&self, key: &str, per_min: u32) -> Result<(), Error> {
        let mut b = self.0.lock();
        let cap = f64::from(per_min);
        let now = Instant::now();
        let e = b.entry(key.to_string()).or_insert(Bucket { tokens: cap, at: now });
        e.tokens = (e.tokens + now.duration_since(e.at).as_secs_f64() * cap / 60.0).min(cap);
        e.at = now;
        if e.tokens < 1.0 {
            return Err(Error::Unavailable("rate limit: slow down".into()));
        }
        e.tokens -= 1.0;
        Ok(())
    }
}

pub struct Auth {
    tokens: HashMap<String, TokenEntry>,
    buckets: Buckets,
    engine: Arc<Engine>,
}

impl Auth {
    pub fn new(apps: &AppsToml, engine: Arc<Engine>) -> Self {
        let tokens = apps.token.iter().map(|t| (t.sha256.to_lowercase(), t.clone())).collect();
        Auth { tokens, buckets: Buckets::default(), engine }
    }

    /// The caller behind `Authorization: Bearer <token>`.
    pub fn check(&self, bearer: Option<&str>, actor: Option<&str>, ip: &str) -> Result<Principal, Error> {
        let token = bearer
            .and_then(|h| h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Denied(NO_TOKEN.into()))?;
        let hash = sha256_hex(token);
        if let Some(t) = self.tokens.get(&hash) {
            self.rate(&hash, if t.rate_per_min == 0 { 600 } else { t.rate_per_min })?;
            let p = Principal { app: t.app.clone(), name: t.name.clone(), scopes: t.scopes.clone(), runner: None, actor: String::new(), ip: ip.into() };
            let actor = if p.is_admin() { actor.unwrap_or("").chars().take(120).collect() } else { String::new() };
            return Ok(Principal { actor, ..p });
        }
        if let Some(id) = self.engine.runner_for_token(token) {
            self.rate(&hash, 6000)?;
            let name = self.engine.runner_name(id).unwrap_or_default();
            return Ok(Principal { app: format!("runner:{name}"), name, scopes: Vec::new(), runner: Some(id), actor: String::new(), ip: ip.into() });
        }
        Err(Error::Denied(UNKNOWN_TOKEN.into()))
    }

    fn rate(&self, key: &str, per_min: u32) -> Result<(), Error> {
        self.buckets.take(key, per_min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(scopes: &[&str]) -> Principal {
        Principal {
            app: "x".into(),
            name: String::new(),
            scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
            runner: None,
            actor: String::new(),
            ip: String::new(),
        }
    }

    #[test]
    fn scopes_and_globs() {
        let a = p(&["dispatch:posv3*", "publish:pos.*", "monitor"]);
        assert!(a.allows("dispatch", "posv3"));
        assert!(a.allows("dispatch", "posv3-heavy"));
        assert!(!a.allows("dispatch", "store"));
        assert!(a.allows("publish", "pos.live"));
        assert!(!a.allows("subscribe", "pos.live"));
        assert!(a.require_monitor().is_ok());
        assert!(a.require_admin().is_err());
        assert!(p(&["admin"]).allows("anything", "at-all"));
    }
}
