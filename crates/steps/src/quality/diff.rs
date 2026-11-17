//! The changed lines of a pull request, for diff coverage. They come through ghclient (the only way Flow calls
//! GitHub): `GET /repos/{repo}/pulls/{n}/files`, each file's `patch` read for the lines it adds.
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use radiance_flow_ghclient::{Cred, GhClient, Req};
use serde::Deserialize;

use crate::{Ctx, github_api, valid_repo};

fn client() -> &'static GhClient {
    static CLIENT: OnceLock<GhClient> = OnceLock::new();
    CLIENT.get_or_init(GhClient::default)
}

/// The lines a unified-diff patch adds (new-file line numbers).
pub fn added_lines(patch: &str) -> HashSet<u32> {
    let mut out = HashSet::new();
    let mut next: Option<u32> = None;
    for line in patch.lines() {
        if let Some(h) = line.strip_prefix("@@ ") {
            // "-a,b +c,d @@ ..."
            next = h.split_whitespace().find(|p| p.starts_with('+')).and_then(|p| p[1..].split(',').next()).and_then(|n| n.parse().ok());
        } else if let Some(n) = next {
            match line.as_bytes().first() {
                Some(b'+') => {
                    out.insert(n);
                    next = Some(n + 1);
                }
                Some(b'-' | b'\\') => {}
                _ => next = Some(n + 1),
            }
        }
    }
    out
}

/// The pull request number: `pr`, or from `ref` (`refs/pull/<n>/head`, as `${{ source.ref }}` gives it).
fn pull_number(ctx: &Ctx) -> Option<u64> {
    if let Some(p) = ctx.with("pr") {
        return p.trim().parse().ok().filter(|n| *n > 0);
    }
    let r = ctx.with("ref")?;
    r.strip_prefix("refs/pull/")?.strip_suffix("/head")?.parse().ok().filter(|n| *n > 0)
}

#[derive(Deserialize)]
struct PullFile {
    filename: String,
    #[serde(default)]
    patch: Option<String>,
}

/// `Ok(None)`: not a pull request (nothing to diff). `Err`: the changed lines could not be read.
pub async fn changed_lines(ctx: &Ctx) -> Result<Option<HashMap<String, HashSet<u32>>>, String> {
    let Some(pr) = pull_number(ctx) else { return Ok(None) };
    let repo = ctx.with("repo").ok_or("a pull request needs the input 'repo'")?;
    if !valid_repo(repo) {
        return Err(format!("repo '{repo}' is not owner/name"));
    }
    let tok = crate::token(ctx)?;
    let api = github_api(ctx)?;
    let d = ring::digest::digest(&ring::digest::SHA256, tok.as_bytes());
    let cred = Cred::new(format!("step:{}", hex::encode(&d.as_ref()[..6])), tok);
    let first = Req::get(format!("{api}/repos/{repo}/pulls/{pr}/files")).query("per_page", "100");
    let pages = client().pages(&cred, first, 30).await.map_err(|e| e.to_string())?;
    if pages.more {
        return Err("the pull request changes more than 3000 files".into());
    }
    let mut out: HashMap<String, HashSet<u32>> = HashMap::new();
    for page in pages.items {
        if !page.ok() {
            return Err(format!("GitHub {} reading the changed files", page.status));
        }
        let files: Vec<PullFile> = page.json().map_err(|e| e.to_string())?;
        for f in files {
            // a file with no patch (binary, or too big for GitHub to show) has no lines to count
            if let Some(p) = f.patch {
                out.entry(f.filename).or_default().extend(added_lines(&p));
            }
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_lines_from_a_patch() {
        let patch = "@@ -1,4 +1,5 @@ fn x\n a\n-b\n+B\n+C\n d\n@@ -20,2 +30,3 @@\n e\n+F\n g\n\\ No newline at end of file";
        let l = added_lines(patch);
        let mut v: Vec<_> = l.into_iter().collect();
        v.sort_unstable();
        assert_eq!(v, vec![2, 3, 31]);
    }

    #[test]
    fn garbage_patch_is_empty() {
        assert!(added_lines("not a patch").is_empty());
        assert!(added_lines("@@ nonsense @@\n+x").is_empty());
    }
}
