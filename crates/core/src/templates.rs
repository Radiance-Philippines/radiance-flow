//! Pipeline templates in the engine: the pure expansion lives in `radiance_flow_pipelines::expand`;
//! this keeps what was fetched (template files by commit sha, tag-to-sha lookups for a few minutes) and asks the
//! server's [`TemplateFetcher`] for what is missing.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use radiance_flow_pipelines::{self as pl, ExpandError, Fetched, Library, Need};

use crate::engine::Engine;

pub type TemplateFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// Reads template repositories (the same GitHub credentials as `.flow/*.yml`). `Err` is a one-line reason.
pub trait TemplateFetcher: Send + Sync {
    /// The commit sha a tag (or branch) of `repo` points at now.
    fn resolve<'a>(&'a self, repo: &'a str, git_ref: &'a str) -> TemplateFuture<'a>;
    /// The text of `path` in `repo` at the commit `sha`.
    fn file<'a>(&'a self, repo: &'a str, sha: &'a str, path: &'a str) -> TemplateFuture<'a>;
}

/// A tag can move, so a lookup is trusted for this long; a file at a sha never changes.
const REF_TTL: Duration = Duration::from_secs(300);
/// Template files kept (by sha); the cache is emptied when it grows past this.
const MAX_CACHED_FILES: usize = 256;

#[derive(Default)]
pub struct Templates {
    cache: Mutex<Cache>,
    fetcher: Mutex<Option<Arc<dyn TemplateFetcher>>>,
}

#[derive(Default)]
struct Cache {
    lib: Library,
    refs: HashMap<(String, String), Instant>,
}

impl Engine {
    pub fn set_template_fetcher(&self, f: Arc<dyn TemplateFetcher>) {
        *self.tpl.fetcher.lock() = Some(f);
    }

    /// The pipeline YAML with its `template:` entries expanded (a pipeline without any comes back as it is).
    /// Errors are ready to show and never quote a template's content.
    pub async fn expand_yaml(&self, yaml: &str) -> Result<pl::Expanded, Vec<String>> {
        self.expand_yaml_with(yaml, true).await
    }

    /// The same without any network: only what is already cached is used; a template that is not cached is an error.
    /// For callers that may look but not make Flow reach out (a monitor's validation).
    pub async fn expand_yaml_cached(&self, yaml: &str) -> Result<pl::Expanded, Vec<String>> {
        self.expand_yaml_with(yaml, false).await
    }

    fn allowed(&self, repo: &str) -> bool {
        self.cfg.template_repos.iter().any(|a| a.eq_ignore_ascii_case(repo))
    }

    async fn expand_yaml_with(&self, yaml: &str, fetch: bool) -> Result<pl::Expanded, Vec<String>> {
        let opts = pl::ExpandOptions { allowed_repos: self.cfg.template_repos.clone(), ..Default::default() };
        for _ in 0..(pl::MAX_DEPTH * 2 + 4) {
            // the cache lock is held only to copy what is known (file texts are shared, not copied); the expansion
            // itself runs on a blocking thread, outside any lock
            let lib = {
                let mut c = self.tpl.cache.lock();
                let stale: Vec<(String, String)> = c.refs.iter().filter(|(_, at)| at.elapsed() > REF_TTL).map(|(k, _)| k.clone()).collect();
                for k in stale {
                    c.lib.forget_ref(&k.0, &k.1);
                    c.refs.remove(&k);
                }
                c.lib.clone()
            };
            let (text, o) = (yaml.to_owned(), opts.clone());
            let step = tokio::task::spawn_blocking(move || pl::expand(&text, &lib, &o)).await.map_err(|_| vec!["template expansion stopped".to_owned()])?;
            let needs = match step {
                Ok(x) => return Ok(x),
                Err(ExpandError::Invalid(e)) => return Err(e.iter().map(ToString::to_string).collect()),
                Err(ExpandError::Need(n)) => n,
            };
            if !fetch {
                return Err(vec!["a template of this pipeline has not been loaded yet; an admin's validation or a run loads it".to_owned()]);
            }
            let fetcher = self.tpl.fetcher.lock().clone().ok_or_else(|| vec!["templates are not available: Flow has no GitHub access configured".to_owned()])?;
            for need in needs {
                let repo = match &need {
                    Need::Ref { repo, .. } | Need::File { repo, .. } => repo,
                };
                // defence in depth: expansion already refused other repositories, and nothing else is ever fetched
                if !self.allowed(repo) {
                    return Err(vec![format!("{repo} is not on this Flow's template list")]);
                }
                let got = match &need {
                    Need::Ref { repo, git_ref } => fetcher.resolve(repo, git_ref).await.map(Fetched::Sha).map_err(|e| format!("cannot resolve {repo}@{git_ref}: {e}")),
                    Need::File { repo, sha, path } => fetcher.file(repo, sha, path).await.map(Fetched::File).map_err(|e| format!("cannot read {repo}/{path} at {}: {e}", &sha[..sha.len().min(7)])),
                };
                let got = got.map_err(|e| vec![e])?;
                let mut c = self.tpl.cache.lock();
                if c.lib.file_count() >= MAX_CACHED_FILES {
                    c.lib.clear_files();
                }
                if let Need::Ref { repo, git_ref } = &need {
                    c.refs.insert((repo.to_ascii_lowercase(), git_ref.clone()), Instant::now());
                }
                c.lib.add(&need, got);
            }
        }
        Err(vec!["templates did not settle".to_owned()])
    }
}
