//! Artifacts of a pipeline run (docs/STEPS.md §10): the metadata of the `.html` files an `upload-artifact` step kept on the
//! runner. Flow never holds the bytes; it keeps name, size, sha256, the step and the key under the runner's artifact
//! folder, and fetches a file from the runner when someone opens it.
//!
//! The table is created with `IF NOT EXISTS` on every open, outside the numbered schema versions (like quality.rs).
//! What arrives (`flow.artifacts` in a step's outputs) is untrusted: the key is rebuilt here, never taken from the step.
use std::collections::BTreeMap;
use std::sync::Arc;

use radiance_flow_proto::artifact_wire as aw;
use rusqlite::params;

use crate::engine::Engine;
use crate::error::Result;
use crate::id::Id;

pub(crate) const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS artifacts (
  run_id BLOB NOT NULL,
  name TEXT NOT NULL,
  step TEXT NOT NULL,
  size INTEGER NOT NULL,
  sha256 TEXT NOT NULL,
  key TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (run_id, name)
) WITHOUT ROWID;
";

const DAY_MS: i64 = 86_400_000;
/// Metadata rows are dropped after this long (the files are gone after [`aw::KEEP_DAYS`]).
const ROWS_KEEP_MS: i64 = 90 * DAY_MS;

/// One artifact as the run page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub name: String,
    pub step: String,
    pub size: u64,
    pub sha256: String,
    pub key: String,
    pub created_at: i64,
    /// The runner deletes the folder this many days after the upload.
    pub expires_at: i64,
}

impl Artifact {
    pub fn expired(&self, now: i64) -> bool {
        now >= self.expires_at
    }
}

/// Splits `flow.artifacts` out of a step's outputs.
pub(crate) fn take(outputs: &mut BTreeMap<String, String>) -> Option<String> {
    outputs.remove(aw::OUTPUT_KEY)
}

impl Engine {
    /// Stores what a step reported. Returns how many artifacts were kept.
    pub async fn artifacts_ingest(self: &Arc<Self>, run: Id, pipeline: &str, number: i64, step: &str, encoded: &str) -> std::result::Result<usize, String> {
        let entries = aw::decode(encoded)?;
        let mut rows = Vec::new();
        for e in entries {
            let name = aw::clean_name(&e.name)?;
            // only a list the worker rewrote counts: its key is exactly ours and no workspace path is left
            if e.key.is_empty() || !e.path.is_empty() {
                return Err(format!("artifact '{}' was not stored by a runner", e.name));
            }
            if e.key != aw::key(pipeline, number, &name) {
                return Err(format!("artifact '{}' has a key that is not this run's", e.name));
            }
            if name != e.name || e.size > aw::MAX_FILE_BYTES || e.sha256.len() != 64 || !e.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("artifact '{}' is not valid", e.name));
            }
            rows.push((name.clone(), e.size as i64, e.sha256.to_ascii_lowercase(), aw::key(pipeline, number, &name)));
        }
        let (step, now) = (step.chars().take(200).collect::<String>(), self.now());
        let n = rows.len();
        self.store
            .write(move |c| {
                let id = run.to_bytes();
                for (name, size, sha, key) in &rows {
                    // a step that runs again (or a second step with the same name) replaces the entry
                    c.execute(
                        "INSERT INTO artifacts(run_id, name, step, size, sha256, key, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                         ON CONFLICT(run_id, name) DO UPDATE SET step = excluded.step, size = excluded.size, sha256 = excluded.sha256, key = excluded.key, created_at = excluded.created_at",
                        params![id, name, step, size, sha, key, now],
                    )?;
                }
                c.execute("DELETE FROM artifacts WHERE created_at < ?1", [now - ROWS_KEEP_MS])?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(n)
    }

    /// A run's artifacts, newest first.
    pub async fn artifacts_of(&self, run: Id) -> Result<Vec<Artifact>> {
        self.store
            .read(move |c| {
                let mut s = c.prepare("SELECT name, step, size, sha256, key, created_at FROM artifacts WHERE run_id = ?1 ORDER BY created_at DESC, name")?;
                let rows = s
                    .query_map([run.to_bytes()], |r| {
                        let created: i64 = r.get(5)?;
                        Ok(Artifact {
                            name: r.get(0)?,
                            step: r.get(1)?,
                            size: r.get::<_, i64>(2)?.max(0) as u64,
                            sha256: r.get(3)?,
                            key: r.get(4)?,
                            created_at: created,
                            expires_at: created + aw::KEEP_DAYS * DAY_MS,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// One artifact of a run by name.
    pub async fn artifact_of(&self, run: Id, name: &str) -> Result<Option<Artifact>> {
        Ok(self.artifacts_of(run).await?.into_iter().find(|a| a.name == name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_is_thirty_days() {
        let a = Artifact { name: "n".into(), step: "s".into(), size: 1, sha256: String::new(), key: String::new(), created_at: 1_000, expires_at: 1_000 + aw::KEEP_DAYS * DAY_MS };
        assert!(!a.expired(1_000 + 29 * DAY_MS));
        assert!(a.expired(1_000 + 30 * DAY_MS));
    }

    #[test]
    fn the_output_is_taken_out() {
        let mut o: BTreeMap<String, String> = [("flow.artifacts".to_owned(), "[]".to_owned()), ("x".to_owned(), "1".to_owned())].into();
        assert_eq!(take(&mut o).as_deref(), Some("[]"));
        assert_eq!(o.len(), 1);
    }
}
