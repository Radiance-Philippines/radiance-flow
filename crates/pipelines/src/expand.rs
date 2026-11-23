//! Azure DevOps-style templates. Pure logic, no I/O: [`expand`] turns a pipeline that uses
//! `template:` entries into the plain pipeline the validator and the planner know, so every job and step still shows.
//!
//! ```yaml
//! resources:
//!   repositories:
//!     - { repository: devops-utilities, ref: v1.0.0 }     # a tag or a 40-hex sha; a branch needs allow_floating
//! steps:
//!   checkout: { uses: checkout, ... }
//!   test:                                                  # expands to test_phpunit, test_report, ...
//!     template: laravel/test.yml@devops-utilities
//!     needs: [checkout]
//!     parameters: { php: "8.3" }
//! ```
//!
//! A template file has `parameters:` (typed, with defaults) and `steps:` (plain steps and further `template:` entries).
//! `${{ parameters.x }}` is replaced at compile time, before validation. The expanded pipeline goes through the same
//! validator as any other, so the machine rule and the secrets rules apply to template steps unchanged.
//!
//! Files come from a [`Library`] the caller fills: when something is missing, [`expand`] answers
//! [`ExpandError::Need`] with what to fetch (a ref to resolve to a sha, a file at a sha), and the caller retries.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use regex::Regex;
use serde_json::{Map, Value};

use crate::error::Error;

/// Template nesting: a pipeline's entry is depth 1, a template's own entry depth 2, and so on.
pub const MAX_DEPTH: usize = 5;
/// The most steps the expanded pipeline may have.
pub const MAX_STEPS: usize = 400;
/// The most `template:` entries (all depths) one pipeline may expand.
pub const MAX_INCLUDES: usize = 200;
/// One template file.
pub const MAX_TEMPLATE_BYTES: usize = 128 * 1024;
/// The expanded YAML.
pub const MAX_EXPANDED_BYTES: usize = 512 * 1024;
/// One parameter value a caller passes (its size as text); it may be referenced many times, so it is capped on its own.
pub const MAX_PARAM_BYTES: usize = 64 * 1024;
const MAX_REPOS: usize = 10;

#[derive(Debug, Clone)]
pub struct ExpandOptions {
    /// The only GitHub owner a template repository may belong to (compared without regard to case).
    pub org: String,
    /// When not empty, only these repositories (`owner/name`, no case) may be used, on top of the organisation rule.
    pub allowed_repos: Vec<String>,
}

impl Default for ExpandOptions {
    fn default() -> Self {
        Self { org: "Radiance-Philippines".into(), allowed_repos: Vec::new() }
    }
}

/// Something [`expand`] needs fetched.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Need {
    /// Resolve a tag (or a floating branch) of `repo` to a commit sha.
    Ref { repo: String, git_ref: String },
    /// The text of `path` in `repo` at the commit `sha`.
    File { repo: String, sha: String, path: String },
}

/// The answer to one [`Need`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    Sha(String),
    File(String),
}

/// What is known: refs resolved to shas and template files by sha. Keys are compared without regard to case in the repo.
#[derive(Debug, Clone, Default)]
pub struct Library {
    shas: HashMap<(String, String), String>,
    files: HashMap<(String, String, String), Arc<str>>,
}

impl Library {
    pub fn add_ref(&mut self, repo: &str, git_ref: &str, sha: &str) {
        self.shas.insert((repo.to_ascii_lowercase(), git_ref.to_owned()), sha.to_ascii_lowercase());
    }

    pub fn add_file(&mut self, repo: &str, sha: &str, path: &str, text: &str) {
        self.files.insert((repo.to_ascii_lowercase(), sha.to_ascii_lowercase(), path.to_owned()), Arc::from(text));
    }

    pub fn forget_ref(&mut self, repo: &str, git_ref: &str) {
        self.shas.remove(&(repo.to_ascii_lowercase(), git_ref.to_owned()));
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn clear_files(&mut self) {
        self.files.clear();
    }

    /// Stores the answer to `need`.
    pub fn add(&mut self, need: &Need, got: Fetched) {
        match (need, got) {
            (Need::Ref { repo, git_ref }, Fetched::Sha(s)) => self.add_ref(repo, git_ref, &s),
            (Need::File { repo, sha, path }, Fetched::File(t)) => self.add_file(repo, sha, path, &t),
            _ => {}
        }
    }
}

/// A template file that was used, at the commit it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedTemplate {
    pub repo: String,
    pub path: String,
    pub sha: String,
    /// The repository's `ref` was a floating branch (`allow_floating: true`).
    pub floating: bool,
}

#[derive(Debug, Clone)]
pub struct Expanded {
    /// The plain pipeline YAML (the original text when no template is used).
    pub yaml: String,
    pub templates: Vec<UsedTemplate>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExpandError {
    /// Fetch these and call again.
    Need(Vec<Need>),
    Invalid(Vec<Error>),
}

fn bad(msg: impl Into<String>) -> ExpandError {
    ExpandError::Invalid(vec![Error::new(msg)])
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap_or_else(|_| unreachable!("static pattern")))
}

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn floating(git_ref: &str) -> bool {
    matches!(git_ref, "main" | "master" | "develop" | "dev" | "trunk" | "HEAD") || git_ref.starts_with("refs/heads/")
}

#[derive(Debug, Clone)]
struct Repo {
    name: String,
    git_ref: String,
    allow_floating: bool,
}

fn parse_resources(root: &Map<String, Value>, opts: &ExpandOptions, warnings: &mut Vec<String>) -> Result<HashMap<String, Repo>, Vec<Error>> {
    static ALIAS: OnceLock<Regex> = OnceLock::new();
    static REF: OnceLock<Regex> = OnceLock::new();
    let mut errs = Vec::new();
    let mut out = HashMap::new();
    let Some(res) = root.get("resources") else { return Ok(out) };
    let Some(res) = res.as_object() else {
        return Err(vec![Error::new("`resources` must be a map")]);
    };
    for k in res.keys().filter(|k| *k != "repositories") {
        errs.push(Error::new(format!("resources: unknown key `{k}` (only `repositories`)")));
    }
    let empty = Vec::new();
    let list = match res.get("repositories") {
        None => &empty,
        Some(Value::Array(a)) => a,
        Some(_) => return Err(vec![Error::new("resources.repositories must be a list")]),
    };
    if list.len() > MAX_REPOS {
        errs.push(Error::new(format!("resources.repositories: at most {MAX_REPOS} repositories")));
    }
    for item in list {
        let Some(m) = item.as_object() else {
            errs.push(Error::new("resources.repositories: each item is a map"));
            continue;
        };
        for k in m.keys().filter(|k| !matches!(k.as_str(), "repository" | "name" | "ref" | "allow_floating")) {
            errs.push(Error::new(format!("resources.repositories: unknown key `{k}`")));
        }
        let text = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_owned);
        let Some(alias) = text("repository") else {
            errs.push(Error::new("resources.repositories: `repository` (the alias) is required"));
            continue;
        };
        if !re(&ALIAS, r"^[A-Za-z][A-Za-z0-9_-]{0,39}$").is_match(&alias) {
            errs.push(Error::new(format!("repository alias `{alias}` must match ^[A-Za-z][A-Za-z0-9_-]{{0,39}}$")));
            continue;
        }
        let name = text("name").unwrap_or_else(|| format!("{}/{alias}", opts.org));
        let mut parts = name.split('/');
        let (owner, repo, extra) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
        let part_ok = |s: &str| !s.is_empty() && !s.starts_with('.') && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
        if !part_ok(owner) || !part_ok(repo) || extra.is_some() {
            errs.push(Error::new(format!("repository `{alias}`: name `{name}` must be owner/repo")));
            continue;
        }
        if !owner.eq_ignore_ascii_case(&opts.org) {
            errs.push(Error::new(format!("repository `{alias}`: `{name}` is outside {}; templates only come from the organisation", opts.org)));
            continue;
        }
        if !opts.allowed_repos.is_empty() && !opts.allowed_repos.iter().any(|a| a.eq_ignore_ascii_case(&name)) {
            errs.push(Error::new(format!("repository `{alias}`: `{name}` is not on this Flow's template list")));
            continue;
        }
        let Some(git_ref) = text("ref") else {
            errs.push(Error::new(format!("repository `{alias}`: `ref` is required (a tag or a 40-character commit sha)")));
            continue;
        };
        if !re(&REF, r"^[A-Za-z0-9._/-]{1,100}$").is_match(&git_ref) || git_ref.contains("..") || git_ref.starts_with('/') || git_ref.ends_with('/') {
            errs.push(Error::new(format!("repository `{alias}`: bad ref `{git_ref}`")));
            continue;
        }
        let allow_floating = match m.get("allow_floating") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                errs.push(Error::new(format!("repository `{alias}`: allow_floating must be true or false")));
                continue;
            }
        };
        if !is_sha(&git_ref) && floating(&git_ref) {
            if allow_floating {
                warnings.push(format!("repository `{alias}`: ref `{git_ref}` is a moving branch; pin a tag or a commit sha so a template change cannot alter this pipeline unseen"));
            } else {
                errs.push(Error::new(format!(
                    "repository `{alias}`: ref `{git_ref}` is a moving branch; pin a tag or a 40-character sha (or set allow_floating: true)"
                )));
                continue;
            }
        }
        if out.insert(alias.clone(), Repo { name, git_ref, allow_floating }).is_some() {
            errs.push(Error::new(format!("repository alias `{alias}` is declared twice")));
        }
    }
    if errs.is_empty() { Ok(out) } else { Err(errs) }
}

/// `${{ parameters.name }}` or `${{ parameters.name.key }}`.
fn param_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\$\{\{\s*parameters\.([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*)\s*\}\}")
}

/// What expansion may still produce. It is spent as values are copied (a parameter referenced many times costs its
/// size each time), so a template cannot allocate its way past the limits before they are checked.
struct Budget {
    left: usize,
    steps: usize,
    tripped: Option<String>,
}

impl Budget {
    fn new() -> Self {
        Self { left: MAX_EXPANDED_BYTES, steps: 0, tripped: None }
    }

    fn take(&mut self, n: usize) -> bool {
        if self.tripped.is_some() {
            return false;
        }
        if n > self.left {
            self.left = 0;
            self.tripped = Some(format!("the templates expand to more than {} KiB; at most {} KiB", MAX_EXPANDED_BYTES / 1024, MAX_EXPANDED_BYTES / 1024));
            return false;
        }
        self.left -= n;
        true
    }

    fn step(&mut self) -> bool {
        self.steps += 1;
        if self.steps > MAX_STEPS && self.tripped.is_none() {
            self.tripped = Some(format!("the templates expand to more than {MAX_STEPS} steps"));
        }
        self.tripped.is_none()
    }
}

/// A cheap estimate of a value's size as text.
fn size(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len() + 2,
        Value::Number(_) => 8,
        Value::Bool(_) => 5,
        Value::Null => 4,
        Value::Array(a) => a.iter().map(|x| size(x) + 2).sum::<usize>() + 2,
        Value::Object(m) => m.iter().map(|(k, x)| k.len() + size(x) + 4).sum::<usize>() + 2,
    }
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn lookup<'a>(params: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let mut parts = path.split('.');
    let mut cur = params.get(parts.next()?)?;
    for p in parts {
        cur = cur.as_object()?.get(p)?;
    }
    Some(cur)
}

/// Replaces `${{ parameters.x }}` in every string. A string that is exactly one expression takes the parameter's
/// own value (a map or list stays one); inside longer text only a string, number or boolean can be embedded.
fn subst(v: &Value, params: &Map<String, Value>, errs: &mut Vec<Error>, bud: &mut Budget) -> Value {
    if bud.tripped.is_some() {
        return Value::Null;
    }
    match v {
        Value::String(s) => {
            let r = param_re();
            if let Some(c) = r.captures(s)
                && c.get(0).is_some_and(|m| m.as_str() == s.trim())
            {
                let path = c.get(1).map_or("", |m| m.as_str());
                return match lookup(params, path) {
                    Some(x) if bud.take(size(x)) => x.clone(),
                    Some(_) => Value::Null,
                    None => {
                        errs.push(Error::new(format!("unknown parameter `{path}`")));
                        Value::Null
                    }
                };
            }
            let mut out = String::new();
            let mut last = 0;
            for c in r.captures_iter(s) {
                let (Some(m), Some(p)) = (c.get(0), c.get(1)) else { continue };
                out.push_str(&s[last..m.start()]);
                last = m.end();
                match lookup(params, p.as_str()) {
                    Some(x) => match scalar_text(x) {
                        Some(t) => out.push_str(&t),
                        None => errs.push(Error::new(format!("parameter `{}` is a map or list: use it alone as a value, not inside text", p.as_str()))),
                    },
                    None => errs.push(Error::new(format!("unknown parameter `{}`", p.as_str()))),
                }
            }
            out.push_str(&s[last..]);
            bud.take(out.len());
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| subst(x, params, errs, bud)).collect()),
        // keys are kept as they are: the template's steps map uses the key `${{ insert }}` to take a stepList
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| {
                    // `run` is script text: a parameter never goes into it (it would be shell injection); hand the value
                    // to the script through `env` and quote it there
                    if k == "run"
                        && let Value::String(t) = x
                        && param_re().is_match(t)
                    {
                        errs.push(Error::new("`${{ parameters.* }}` cannot be used inside `run`; pass it through `env` and use the quoted variable in the script"));
                        return (k.clone(), x.clone());
                    }
                    (k.clone(), subst(x, params, errs, bud))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PType {
    String,
    Number,
    Boolean,
    Object,
    StepList,
}

fn ptype(s: &str) -> Option<PType> {
    Some(match s {
        "string" => PType::String,
        "number" => PType::Number,
        "boolean" => PType::Boolean,
        "object" => PType::Object,
        "stepList" | "jobList" => PType::StepList,
        _ => return None,
    })
}

fn type_ok(t: PType, v: &Value) -> bool {
    match t {
        PType::String => matches!(v, Value::String(_)),
        PType::Number => v.is_number(),
        PType::Boolean => v.is_boolean(),
        PType::Object | PType::StepList => v.is_object(),
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        Value::Object(_) => "object",
        Value::Array(_) => "list",
        Value::Null => "empty",
    }
}

/// Binds the values a caller passes to a template's declared parameters: types, defaults, `required`, `values`.
fn bind_params(label: &str, defs: Option<&Value>, given: Option<&Value>, errs: &mut Vec<Error>) -> Map<String, Value> {
    let empty = Map::new();
    let defs = match defs {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => {
            errs.push(Error::new(format!("{label}: `parameters` must be a map")));
            &empty
        }
    };
    let given = match given {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => {
            errs.push(Error::new(format!("{label}: `parameters` must be a map")));
            &empty
        }
    };
    for k in given.keys().filter(|k| !defs.contains_key(*k)) {
        errs.push(Error::new(format!("{label}: unknown parameter `{k}`")));
    }
    let mut out = Map::new();
    for (name, v) in given {
        if size(v) > MAX_PARAM_BYTES {
            errs.push(Error::new(format!("{label}: parameter `{name}` is over {} KiB", MAX_PARAM_BYTES / 1024)));
            return out;
        }
    }
    for (name, def) in defs {
        let Some(d) = def.as_object() else {
            errs.push(Error::new(format!("{label}: parameter `{name}` must be a map (type, default, required, values)")));
            continue;
        };
        for k in d.keys().filter(|k| !matches!(k.as_str(), "type" | "default" | "required" | "values" | "description")) {
            errs.push(Error::new(format!("{label}: parameter `{name}`: unknown key `{k}`")));
        }
        let t = match d.get("type").and_then(Value::as_str) {
            None => PType::String,
            Some(s) => match ptype(s) {
                Some(t) => t,
                None => {
                    errs.push(Error::new(format!("{label}: parameter `{name}`: type `{s}` is not string, number, boolean, object, stepList or jobList")));
                    continue;
                }
            },
        };
        let required = d.get("required").and_then(Value::as_bool).unwrap_or(false);
        let value = match (given.get(name), d.get("default")) {
            (Some(v), _) => v.clone(),
            (None, _) if required => {
                errs.push(Error::new(format!("{label}: parameter `{name}` is required")));
                continue;
            }
            (None, Some(v)) => v.clone(),
            (None, None) => {
                errs.push(Error::new(format!("{label}: parameter `{name}` has no default and was not given")));
                continue;
            }
        };
        if !type_ok(t, &value) {
            errs.push(Error::new(format!("{label}: parameter `{name}` must be a {}, got {}", d.get("type").and_then(Value::as_str).unwrap_or("string"), type_name(&value))));
            continue;
        }
        if let Some(Value::Array(allowed)) = d.get("values")
            && !allowed.contains(&value)
        {
            errs.push(Error::new(format!("{label}: parameter `{name}` must be one of {}", allowed.iter().filter_map(scalar_text).collect::<Vec<_>>().join(", "))));
            continue;
        }
        out.insert(name.clone(), value);
    }
    out
}

#[derive(Clone)]
struct Place {
    repo: String,
    sha: String,
    path: String,
}

struct Item {
    id: String,
    step: Map<String, Value>,
}

struct Built {
    id: String,
    needs: Vec<String>,
    items: Vec<Item>,
    is_group: bool,
}

struct Ex<'a> {
    repos: &'a HashMap<String, Repo>,
    lib: &'a Library,
    needs: BTreeSet<Need>,
    errs: Vec<Error>,
    used: Vec<UsedTemplate>,
    includes: usize,
    bud: Budget,
}

fn join_id(prefix: &str, id: &str) -> String {
    if prefix.is_empty() { id.to_owned() } else { format!("{prefix}_{id}") }
}

impl Ex<'_> {
    fn err(&mut self, msg: impl Into<String>) {
        // a hostile template cannot make the error list itself the allocation
        if self.errs.len() < 100 {
            self.errs.push(Error::new(msg.into()));
        }
    }

    /// `path@alias` (or a path next to the including template) to a place, or the need to fetch first.
    fn locate(&mut self, reference: &str, from: Option<&Place>, label: &str) -> Option<Place> {
        static PATH: OnceLock<Regex> = OnceLock::new();
        let (path, alias) = match reference.rsplit_once('@') {
            Some((p, a)) => (p.to_owned(), Some(a)),
            None => (reference.to_owned(), None),
        };
        let (repo, sha, path) = match (alias, from) {
            (Some(alias), _) => {
                let Some(r) = self.repos.get(alias) else {
                    self.err(format!("{label}: repository `{alias}` is not declared under resources.repositories"));
                    return None;
                };
                let sha = if is_sha(&r.git_ref) {
                    r.git_ref.to_ascii_lowercase()
                } else if let Some(s) = self.lib.shas.get(&(r.name.to_ascii_lowercase(), r.git_ref.clone())) {
                    s.clone()
                } else {
                    self.needs.insert(Need::Ref { repo: r.name.clone(), git_ref: r.git_ref.clone() });
                    return None;
                };
                (r.name.clone(), sha, path)
            }
            (None, Some(from)) => {
                let dir = from.path.rsplit_once('/').map_or("", |(d, _)| d);
                let p = if dir.is_empty() { path } else { format!("{dir}/{path}") };
                (from.repo.clone(), from.sha.clone(), p)
            }
            (None, None) => {
                self.err(format!("{label}: `{reference}` needs `@<repository>` (a repository declared under resources.repositories)"));
                return None;
            }
        };
        if !re(&PATH, r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,199}\.ya?ml$").is_match(&path) || path.split('/').any(|s| s == ".." || s == "." || s.is_empty()) {
            self.err(format!("{label}: bad template path `{path}`"));
            return None;
        }
        Some(Place { repo, sha, path })
    }

    fn expand_scope(&mut self, entries: &Map<String, Value>, prefix: &str, here: Option<&Place>, stack: &[Place], depth: usize, origin: Option<&str>) -> Vec<Item> {
        if self.bud.tripped.is_some() {
            return Vec::new();
        }
        // 1. entries of this scope: the steps map, plus what a stepList parameter inserts
        let mut all: Vec<(String, Value)> = Vec::new();
        for (k, v) in entries {
            if k.trim() == "${{ insert }}" {
                match v {
                    Value::Object(m) => all.extend(m.iter().map(|(a, b)| (a.clone(), b.clone()))),
                    Value::Null => {}
                    _ => self.err("`${{ insert }}` takes a stepList or jobList parameter"),
                }
            } else {
                all.push((k.clone(), v.clone()));
            }
        }
        let names: Vec<String> = all.iter().map(|(k, _)| k.clone()).collect();
        let mut seen = BTreeSet::new();
        for n in &names {
            if !seen.insert(n.clone()) {
                self.err(format!("step `{n}` is declared twice in {}", here.map_or("the pipeline", |p| p.path.as_str())));
            }
        }
        let nested: Vec<String> = all.iter().filter(|(_, v)| v.get("template").is_some()).map(|(k, _)| k.clone()).collect();

        // 2. each entry becomes items (its needs are still the names of this scope)
        let mut built: Vec<Built> = Vec::new();
        for (id, raw) in &all {
            let full = join_id(prefix, id);
            if raw.as_object().is_none() {
                self.err(format!("step `{full}` must be a map"));
                continue;
            }
            let rewritten = if prefix.is_empty() { raw.clone() } else { rewrite_steps(raw, prefix, &names, &nested) };
            let Some(entry) = rewritten.as_object() else { continue };
            if entry.contains_key("from_template") {
                self.err(format!("step `{full}`: `from_template` is set by Flow, not written by hand"));
                continue;
            }
            let needs: Vec<String> = match entry.get("needs") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect(),
                Some(_) => {
                    self.err(format!("step `{full}`: needs must be a list"));
                    continue;
                }
            };
            match entry.get("template") {
                Some(Value::String(reference)) => {
                    for k in entry.keys().filter(|k| !matches!(k.as_str(), "template" | "parameters" | "needs")) {
                        self.err(format!("step `{full}`: a template entry takes only `template`, `parameters` and `needs`, not `{k}`"));
                    }
                    let items = self.include(reference, entry.get("parameters"), &full, here, stack, depth + 1);
                    built.push(Built { id: id.clone(), needs, items, is_group: true });
                }
                Some(_) => self.err(format!("step `{full}`: `template` must be text like `laravel/test.yml@devops-utilities`")),
                None => {
                    if !self.bud.step() {
                        break;
                    }
                    if entry.contains_key("parameters") {
                        self.err(format!("step `{full}`: `parameters` only goes with `template`"));
                    }
                    let mut step = entry.clone();
                    step.remove("needs");
                    if let Some(o) = origin {
                        step.insert("from_template".into(), Value::String(o.to_owned()));
                    }
                    built.push(Built { id: id.clone(), needs, items: vec![Item { id: full, step }], is_group: false });
                }
            }
        }

        // 3. resolve needs by name into ids; a template entry stands for all of its steps
        let groups: HashMap<String, Vec<String>> = built.iter().map(|b| (b.id.clone(), b.items.iter().map(|i| i.id.clone()).collect())).collect();
        let mut out = Vec::new();
        for b in built {
            let mut ids: Vec<String> = Vec::new();
            for n in &b.needs {
                match groups.get(n) {
                    Some(_) if *n == b.id => self.err(format!("step `{}` needs itself", join_id(prefix, n))),
                    Some(g) => {
                        for i in g {
                            if !ids.contains(i) {
                                ids.push(i.clone());
                            }
                        }
                    }
                    None => self.err(format!("step `{}` needs unknown step `{n}`", join_id(prefix, &b.id))),
                }
            }
            for mut item in b.items {
                // a plain step takes the needs; a template entry's needs go on the steps that wait for nothing inside it
                let own_empty = item.step.get("needs").is_none_or(|n| n.as_array().is_some_and(Vec::is_empty));
                if !b.is_group || own_empty {
                    let mut merged: Vec<Value> = item.step.get("needs").and_then(Value::as_array).cloned().unwrap_or_default();
                    for i in &ids {
                        let v = Value::String(i.clone());
                        if !merged.contains(&v) {
                            merged.push(v);
                        }
                    }
                    if merged.is_empty() {
                        item.step.remove("needs");
                    } else {
                        item.step.insert("needs".into(), Value::Array(merged));
                    }
                }
                out.push(item);
            }
        }
        out
    }

    fn include(&mut self, reference: &str, given: Option<&Value>, full: &str, from: Option<&Place>, stack: &[Place], depth: usize) -> Vec<Item> {
        if self.bud.tripped.is_some() {
            return Vec::new();
        }
        let label = format!("step `{full}`");
        self.includes += 1;
        if self.includes > MAX_INCLUDES {
            if self.includes == MAX_INCLUDES + 1 {
                self.err(format!("more than {MAX_INCLUDES} template entries"));
            }
            return Vec::new();
        }
        if depth > MAX_DEPTH {
            self.err(format!("{label}: templates nest at most {MAX_DEPTH} deep"));
            return Vec::new();
        }
        let Some(place) = self.locate(reference, from, &label) else { return Vec::new() };
        let key = (place.repo.to_ascii_lowercase(), place.sha.clone(), place.path.clone());
        if stack.iter().any(|p| (p.repo.to_ascii_lowercase(), p.sha.clone(), p.path.clone()) == key) {
            let chain: Vec<&str> = stack.iter().map(|p| p.path.as_str()).chain(std::iter::once(place.path.as_str())).collect();
            self.err(format!("{label}: template cycle {}", chain.join(" -> ")));
            return Vec::new();
        }
        let Some(text) = self.lib.files.get(&key).cloned() else {
            self.needs.insert(Need::File { repo: place.repo.clone(), sha: place.sha.clone(), path: place.path.clone() });
            return Vec::new();
        };
        if text.len() > MAX_TEMPLATE_BYTES {
            self.err(format!("{label}: template {} is over {} KiB", place.path, MAX_TEMPLATE_BYTES / 1024));
            return Vec::new();
        }
        let doc: Value = match parse_value(&text, false) {
            Ok(v) => v,
            Err(e) => {
                self.err(format!("template {}: {e}", place.path));
                return Vec::new();
            }
        };
        let Some(doc) = doc.as_object() else {
            self.err(format!("template {}: must be a map with `parameters` and `steps`", place.path));
            return Vec::new();
        };
        for k in doc.keys().filter(|k| !matches!(k.as_str(), "parameters" | "steps" | "description")) {
            self.err(format!("template {}: unknown key `{k}` (a template has only `description`, `parameters` and `steps`)", place.path));
        }
        let mut perrs = Vec::new();
        let params = bind_params(&format!("{label} ({})", place.path), doc.get("parameters"), given, &mut perrs);
        if !perrs.is_empty() {
            self.errs.extend(perrs);
            return Vec::new();
        }
        let mut serrs = Vec::new();
        let raw_steps = doc.get("steps").unwrap_or(&Value::Null);
        self.bud.take(size(raw_steps));
        let steps = subst(raw_steps, &params, &mut serrs, &mut self.bud);
        for e in serrs {
            self.err(format!("{label} ({}): {}", place.path, e.message));
        }
        let Some(steps) = steps.as_object() else {
            self.err(format!("template {}: `steps` must be a map", place.path));
            return Vec::new();
        };
        if !self.used.iter().any(|u| u.repo.eq_ignore_ascii_case(&place.repo) && u.sha == place.sha && u.path == place.path) {
            let floating_ref = self.repos.values().any(|r| r.name.eq_ignore_ascii_case(&place.repo) && r.allow_floating && !is_sha(&r.git_ref) && floating(&r.git_ref));
            self.used.push(UsedTemplate { repo: place.repo.clone(), path: place.path.clone(), sha: place.sha.clone(), floating: floating_ref });
        }
        let alias = self.repos.iter().find(|(_, r)| r.name.eq_ignore_ascii_case(&place.repo)).map_or("self", |(a, _)| a.as_str()).to_owned();
        let origin = format!("{}@{alias} ({})", place.path, &place.sha[..7]);
        let mut next = stack.to_vec();
        next.push(place.clone());
        self.expand_scope(steps, full, Some(&place), &next, depth, Some(&origin))
    }
}

/// Inside a template, `${{ steps.<id>.… }}` names a step of the same template; the expanded step has the entry's
/// prefix. Applies to every string of the entry (not `run`, which holds no expressions).
fn rewrite_steps(v: &Value, prefix: &str, names: &[String], nested: &[String]) -> Value {
    static R: OnceLock<Regex> = OnceLock::new();
    match v {
        Value::String(s) => {
            let r = re(&R, r"steps\.([a-z0-9_-]+)\.");
            Value::String(
                r.replace_all(s, |c: &regex::Captures<'_>| {
                    let id = c.get(1).map_or("", |m| m.as_str());
                    let mine = names.iter().any(|n| n == id) || nested.iter().any(|n| id.starts_with(&format!("{n}_")));
                    if mine { format!("steps.{prefix}_{id}.") } else { c[0].to_owned() }
                })
                .into_owned(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| rewrite_steps(x, prefix, names, nested)).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), if k == "run" { x.clone() } else { rewrite_steps(x, prefix, names, nested) })).collect()),
        other => other.clone(),
    }
}

/// `show_message: false` (a template file) reports only the line: a parse error can quote the text it choked on, and a
/// template's content is not for the person who asked for the run.
fn parse_value(yaml: &str, show_message: bool) -> Result<Value, String> {
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    serde_saphyr::from_str_with_options::<Value>(yaml, options).map_err(|e| {
        let line = e.location().map(|l| l.line());
        let text = e.to_string();
        let msg = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("invalid YAML").trim().to_owned();
        match (line, show_message) {
            (Some(l), true) => format!("line {l}: {msg}"),
            (Some(l), false) => format!("line {l}: not valid YAML"),
            (None, true) => msg,
            (None, false) => "not valid YAML".to_owned(),
        }
    })
}

/// Expands the templates of a pipeline. Without `template:` entries the text comes back unchanged.
pub fn expand(yaml: &str, lib: &Library, opts: &ExpandOptions) -> Result<Expanded, ExpandError> {
    let unchanged = |warnings: Vec<String>| Expanded { yaml: yaml.to_owned(), templates: Vec::new(), warnings };
    // a YAML error is the parser's to report, with its line
    let Ok(doc) = parse_value(yaml, true) else { return Ok(unchanged(Vec::new())) };
    let Some(root) = doc.as_object() else { return Ok(unchanged(Vec::new())) };
    let uses = root.get("steps").and_then(Value::as_object).is_some_and(|s| s.values().any(|v| v.get("template").is_some()));
    if !uses && !root.contains_key("resources") {
        return Ok(unchanged(Vec::new()));
    }
    let mut warnings = Vec::new();
    let repos = parse_resources(root, opts, &mut warnings).map_err(ExpandError::Invalid)?;
    if !uses {
        return Ok(unchanged(warnings));
    }
    let Some(steps) = root.get("steps").and_then(Value::as_object) else {
        return Err(bad("`steps` must be a map"));
    };
    let mut ex = Ex { repos: &repos, lib, needs: BTreeSet::new(), errs: Vec::new(), used: Vec::new(), includes: 0, bud: Budget::new() };
    let items = ex.expand_scope(steps, "", None, &[], 0, None);
    if let Some(why) = ex.bud.tripped.take() {
        return Err(bad(why));
    }
    if !ex.errs.is_empty() {
        return Err(ExpandError::Invalid(ex.errs));
    }
    if !ex.needs.is_empty() {
        return Err(ExpandError::Need(ex.needs.into_iter().collect()));
    }
    if items.len() > MAX_STEPS {
        return Err(bad(format!("the templates expand to {} steps; at most {MAX_STEPS}", items.len())));
    }
    let mut out_steps = Map::new();
    let mut dup = Vec::new();
    for it in items {
        if out_steps.contains_key(&it.id) {
            dup.push(Error::new(format!("step id `{}` appears twice after expanding the templates", it.id)));
        }
        out_steps.insert(it.id, Value::Object(it.step));
    }
    if !dup.is_empty() {
        return Err(ExpandError::Invalid(dup));
    }
    let mut new_root = Map::new();
    for (k, v) in root {
        new_root.insert(k.clone(), if k == "steps" { Value::Object(out_steps.clone()) } else { v.clone() });
    }
    let text = serde_saphyr::to_string(&Value::Object(new_root)).map_err(|e| bad(format!("expanded YAML: {e}")))?;
    if text.len() > MAX_EXPANDED_BYTES {
        return Err(bad(format!("the expanded pipeline is over {} KiB", MAX_EXPANDED_BYTES / 1024)));
    }
    for u in &ex.used {
        if u.floating {
            warnings.push(format!("{} is read from a moving branch of {}", u.path, u.repo));
        }
    }
    warnings.sort();
    warnings.dedup();
    Ok(Expanded { yaml: text, templates: ex.used, warnings })
}

/// [`expand`] with a synchronous fetch function (the CLI's local folders, tests): asks for what is missing until done.
pub fn expand_with(yaml: &str, opts: &ExpandOptions, fetch: &mut dyn FnMut(&Need) -> Result<Fetched, String>) -> Result<Expanded, Vec<Error>> {
    let mut lib = Library::default();
    // depth 5 plus the ref lookups: a handful of rounds is plenty
    for _ in 0..(MAX_DEPTH * 2 + 4) {
        match expand(yaml, &lib, opts) {
            Ok(x) => return Ok(x),
            Err(ExpandError::Invalid(e)) => return Err(e),
            Err(ExpandError::Need(needs)) => {
                for n in needs {
                    let got = fetch(&n).map_err(|e| {
                        vec![Error::new(match &n {
                            Need::Ref { repo, git_ref } => format!("cannot resolve {repo}@{git_ref}: {e}"),
                            Need::File { repo, path, .. } => format!("cannot read {repo}/{path}: {e}"),
                        })]
                    })?;
                    lib.add(&n, got);
                }
            }
        }
    }
    Err(vec![Error::new("templates did not settle")])
}
