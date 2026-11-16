//! Sign-ins to Flow's own web app at flow.radianceph.com (owner, 2026-11-16: "Flow's own web app", "only radiance
//! system users are allowed" → "admin.radianceph.com users"). The admin vouches for a signed-in user with a one-time
//! signed link; Flow turns it into a session. Only the SHA-256 of the session cookie is stored, and every link's
//! nonce works once.
use std::sync::Arc;

use rusqlite::{OptionalExtension, params};

use crate::engine::Engine;
use crate::error::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebSession {
    pub user: String,
    pub name: String,
    /// "owner" (may change things) or "staff" (views).
    pub role: String,
    pub expires_at: i64,
}

impl WebSession {
    pub fn is_owner(&self) -> bool {
        self.role == "owner"
    }
}

impl Engine {
    /// Uses a sign-in link's nonce: true the first time, false ever after (kept until the link would have expired).
    pub async fn use_web_nonce(self: &Arc<Self>, nonce: &str, expires_at: i64) -> Result<bool> {
        if nonce.len() < 16 || nonce.len() > 128 {
            return Err(Error::Invalid("nonce".into()));
        }
        let id = self.ids.next(self.now());
        let n = nonce.to_string();
        self.store
            .write(move |c| c.execute("INSERT OR IGNORE INTO web_nonces(id, nonce, expires_at) VALUES (?1, ?2, ?3)", params![id.to_bytes(), n, expires_at]))
            .await
            .map(|changed| changed == 1)
    }

    /// A new session; returns the cookie value (shown to the browser once; only its hash is kept).
    pub async fn create_web_session(self: &Arc<Self>, user: &str, name: &str, role: &str, hours: i64, ip: &str) -> Result<(String, i64)> {
        if role != "owner" && role != "staff" {
            return Err(Error::Invalid("role".into()));
        }
        let now = self.now();
        let token = self.ids.secret_hex(32);
        let hash = crate::runners::sha256_hex(&token);
        let id = self.ids.next(now);
        let expires = now + hours.clamp(1, 24) * 3_600_000;
        let (u, n, r, ip) = (user.to_string(), name.chars().take(120).collect::<String>(), role.to_string(), ip.to_string());
        self.store
            .write(move |c| {
                c.execute(
                    "INSERT INTO web_sessions(id, token_hash, user, name, role, created_at, expires_at, last_seen, ip)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, ?8)",
                    params![id.to_bytes(), hash, u, n, r, now, expires, ip],
                )
                .map(|_| ())
            })
            .await?;
        self.audit(name, "web", "web.sign_in", user, role);
        Ok((token, expires))
    }

    /// The live session behind a cookie value.
    pub async fn web_session(self: &Arc<Self>, token: &str) -> Result<Option<WebSession>> {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let hash = crate::runners::sha256_hex(token);
        let now = self.now();
        self.store
            .read(move |c| {
                c.query_row(
                    "SELECT user, name, role, expires_at FROM web_sessions WHERE token_hash = ?1 AND expires_at > ?2",
                    params![hash, now],
                    |r| Ok(WebSession { user: r.get(0)?, name: r.get(1)?, role: r.get(2)?, expires_at: r.get(3)? }),
                )
                .optional()
            })
            .await
    }

    pub async fn end_web_session(self: &Arc<Self>, token: &str) -> Result<()> {
        let hash = crate::runners::sha256_hex(token);
        self.store.write(move |c| c.execute("DELETE FROM web_sessions WHERE token_hash = ?1", [hash]).map(|_| ())).await
    }
}
