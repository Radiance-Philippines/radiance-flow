//! The pipeline document model and the YAML parser.

use std::collections::HashMap;
use std::fmt;

use indexmap::IndexMap;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::Error;

/// The most children one matrix step may expand into.
pub const MAX_MATRIX: usize = 256;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub on: OnDef,
    #[serde(default)]
    pub params: IndexMap<String, ParamDef>,
    /// Variable groups (Secrets and variables, scope `group:<name>`) this pipeline reads `${{ secrets.X }}` and
    /// `${{ vars.X }}` from. Earlier groups win over later ones; the pipeline's and repository's own values win over all.
    #[serde(default, deserialize_with = "text_list", skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// Template repositories (`resources.repositories`), checked and used by [`crate::expand`] before validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<serde_json::Value>,
    pub steps: IndexMap<String, StepDef>,
    #[serde(default, deserialize_with = "text_map")]
    pub outputs: IndexMap<String, String>,
    #[serde(skip)]
    pub(crate) lines: Lines,
}

/// When a pipeline runs by itself. Manual runs are on unless `manual: false`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OnDef {
    #[serde(default)]
    pub push: Option<PushDef>,
    /// Pre-merge CI: a pull request into one of these base branches runs the pipeline (see docs/STEPS.md §5).
    #[serde(default)]
    pub pull_request: Option<PullRequestDef>,
    #[serde(default = "yes")]
    pub manual: bool,
}

impl Default for OnDef {
    fn default() -> Self {
        Self { push: None, pull_request: None, manual: true }
    }
}

fn verdict(paths: &[String], paths_ignore: &[String], changed: Option<&[String]>) -> PathVerdict {
    let Some(changed) = changed else {
        return PathVerdict::Run;
    };
    let hit = |globs: &[String], f: &String| globs.iter().any(|g| glob_match(g, f));
    if !paths.is_empty() && !changed.iter().any(|f| hit(paths, f)) {
        return PathVerdict::NoPathMatches;
    }
    if !paths_ignore.is_empty() && changed.iter().all(|f| hit(paths_ignore, f)) {
        return PathVerdict::AllPathsIgnored;
    }
    PathVerdict::Run
}

impl OnDef {
    /// Does a push to `git_ref` (`main` or `refs/heads/main`) start this pipeline?
    pub fn matches_push(&self, git_ref: &str) -> bool {
        let branch = git_ref.strip_prefix("refs/heads/").unwrap_or(git_ref);
        self.push
            .as_ref()
            .is_some_and(|p| p.branches.iter().any(|b| glob_match(b, branch)) && !p.branches_ignore.iter().any(|b| glob_match(b, branch)))
    }

    /// Do the push's path filters let it run? `changed` is the pushed commits' changed files, or `None` when that
    /// list cannot be trusted to be complete (then the push always runs). No filters set: always runs.
    pub fn path_verdict(&self, changed: Option<&[String]>) -> PathVerdict {
        self.push.as_ref().map_or(PathVerdict::Run, |p| verdict(&p.paths, &p.paths_ignore, changed))
    }

    /// Does a pull request whose BASE branch is `base` (`main` or `refs/heads/main`) start this pipeline?
    pub fn matches_pull_request(&self, base: &str) -> bool {
        let branch = base.strip_prefix("refs/heads/").unwrap_or(base);
        self.pull_request.as_ref().is_some_and(|p| p.branches.iter().any(|b| glob_match(b, branch)))
    }

    /// The same as [`OnDef::path_verdict`] for `on.pull_request`: `changed` is the PR's changed files, or `None` when
    /// the list is not complete (then the pipeline runs).
    pub fn pull_request_path_verdict(&self, changed: Option<&[String]>) -> PathVerdict {
        self.pull_request.as_ref().map_or(PathVerdict::Run, |p| verdict(&p.paths, &p.paths_ignore, changed))
    }
}

/// What the `paths` / `paths_ignore` filters decide for one push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathVerdict {
    Run,
    /// `paths` is set and no changed file matches it.
    NoPathMatches,
    /// `paths_ignore` is set and every changed file matches it.
    AllPathsIgnored,
}

impl PathVerdict {
    /// Why the pipeline was skipped, or `None` when it runs.
    pub fn skip_reason(self) -> Option<&'static str> {
        match self {
            Self::Run => None,
            Self::NoPathMatches => Some("skipped: no changed file matches paths"),
            Self::AllPathsIgnored => Some("skipped: all changed files match paths_ignore"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PushDef {
    #[serde(default, deserialize_with = "text_list")]
    pub branches: Vec<String>,
    /// Branches that never start it, even when `branches` matches (GitHub's `branches-ignore`), e.g. CI on every
    /// branch but main, where the release runs the same checks.
    #[serde(default, deserialize_with = "text_list")]
    pub branches_ignore: Vec<String>,
    /// Run only if at least one changed file matches one of these globs.
    #[serde(default, deserialize_with = "text_list")]
    pub paths: Vec<String>,
    /// Skip if every changed file matches one of these globs.
    #[serde(default, deserialize_with = "text_list")]
    pub paths_ignore: Vec<String>,
}

/// `on.pull_request`: `branches` are the pull request's BASE branches.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestDef {
    #[serde(default, deserialize_with = "text_list")]
    pub branches: Vec<String>,
    /// Run only if at least one changed file matches one of these globs.
    #[serde(default, deserialize_with = "text_list")]
    pub paths: Vec<String>,
    /// Skip if every changed file matches one of these globs.
    #[serde(default, deserialize_with = "text_list")]
    pub paths_ignore: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamType {
    #[default]
    String,
    Int,
    Bool,
    Choice,
}

impl fmt::Display for ParamType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::String => "string",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Choice => "choice",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ParamDef {
    #[serde(rename = "type", default)]
    pub kind: ParamType,
    #[serde(default, deserialize_with = "text_opt")]
    pub default: Option<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub choices: Vec<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    #[default]
    Success,
    Failure,
    Always,
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Always => "always",
        })
    }
}

/// One matrix dimension: a literal list of scalars, or one `${{ ... }}` template that renders to a JSON array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MatrixSource {
    Literal(Vec<String>),
    Template(String),
}

impl<'de> Deserialize<'de> for MatrixSource {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            List(Vec<Text>),
            One(Text),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::List(l) => Self::Literal(l.into_iter().map(|t| t.0).collect()),
            Raw::One(t) => Self::Template(t.0),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StepDef {
    #[serde(default)]
    pub needs: Vec<String>,
    /// The job name. A step is exactly one of `job`, `run` or `uses`.
    #[serde(default)]
    pub job: String,
    /// A script, literal text (a `${{` in it is a validation error). Rendered to a `flow.run` job.
    #[serde(default)]
    pub run: Option<String>,
    /// A compiled common step (`radiance-flow step <name>`). Rendered to a `flow.uses` job.
    #[serde(default)]
    pub uses: Option<String>,
    /// `bash` (default), `deno` or `lua`; only with `run`.
    #[serde(default)]
    pub shell: Option<String>,
    /// Does the sandbox get a network? Default no. Only with `run` or `uses`.
    #[serde(default)]
    pub network: Option<bool>,
    /// The environment of a `run` / `uses` step (templated like `with`).
    #[serde(default, deserialize_with = "text_map")]
    pub env: IndexMap<String, String>,
    #[serde(default)]
    pub queue: Option<String>,
    #[serde(default)]
    pub runs_on: Vec<String>,
    #[serde(default)]
    pub matrix: IndexMap<String, MatrixSource>,
    #[serde(default, deserialize_with = "text_map")]
    pub with: IndexMap<String, String>,
    #[serde(default)]
    pub payload: Option<serde_json::Value>,
    /// Extra attempts. Absent means "the engine default"; `max_attempts` is `retries + 1`.
    #[serde(default)]
    pub retries: Option<i64>,
    /// Seconds.
    #[serde(default)]
    pub timeout: Option<i64>,
    #[serde(default, deserialize_with = "text_opt")]
    pub unique: Option<String>,
    #[serde(default)]
    pub heavy: bool,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub when: When,
    #[serde(default)]
    pub continue_on_error: bool,
    #[serde(default)]
    pub approval: bool,
    /// `read` or `write`: a short-lived GitHub token for the run's repository, cut down to one permission, delivered to
    /// the job as a private file. Only on `job:` steps (docs/STEPS.md §8); absent means none.
    #[serde(default)]
    pub github_token: Option<String>,
    /// A template entry (`laravel/test.yml@devops-utilities`): expanded before validation, never left in a valid pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The values of a template entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
    /// Set by the expansion: the template file (and commit) this step came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_template: Option<String>,
}

fn yes() -> bool {
    true
}

// ---- scalars: `default: false`, `limit: 10` and `default: "10"` are all accepted as text ----

struct Text(String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Text;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string, number or bool")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Text, E> {
                Ok(Text(v.to_owned()))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Text, E> {
                Ok(Text(v.to_string()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Text, E> {
                Ok(Text(v.to_string()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Text, E> {
                Ok(Text(v.to_string()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Text, E> {
                Ok(Text(v.to_string()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Text, E> {
                Ok(Text(String::new()))
            }
            fn visit_none<E: de::Error>(self) -> Result<Text, E> {
                Ok(Text(String::new()))
            }
        }
        d.deserialize_any(V)
    }
}

fn text_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<Text>::deserialize(d)?.map(|t| t.0))
}

fn text_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Vec::<Text>::deserialize(d)?.into_iter().map(|t| t.0).collect())
}

fn text_map<'de, D: Deserializer<'de>>(d: D) -> Result<IndexMap<String, String>, D::Error> {
    Ok(IndexMap::<String, Text>::deserialize(d)?.into_iter().map(|(k, v)| (k, v.0)).collect())
}

// ---- line numbers: a cheap scan of the YAML text for the keys we report on ----

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Lines {
    top: HashMap<String, u32>,
    child: HashMap<(String, String), u32>,
}

impl Lines {
    fn scan(yaml: &str) -> Self {
        let mut out = Self::default();
        let mut top = String::new();
        let mut child_indent: Option<usize> = None;
        for (i, raw) in yaml.lines().enumerate() {
            let line = u32::try_from(i + 1).unwrap_or(u32::MAX);
            let trimmed = raw.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
                continue;
            }
            let indent = raw.len() - trimmed.len();
            let Some(key) = key_of(trimmed) else { continue };
            if indent == 0 {
                out.top.entry(key.clone()).or_insert(line);
                top = key;
                child_indent = None;
            } else {
                let ci = *child_indent.get_or_insert(indent);
                if indent == ci {
                    out.child.entry((top.clone(), key)).or_insert(line);
                }
            }
        }
        out
    }

    pub(crate) fn top(&self, key: &str) -> Option<u32> {
        self.top.get(key).copied()
    }

    pub(crate) fn child(&self, parent: &str, key: &str) -> Option<u32> {
        self.child.get(&(parent.to_owned(), key.to_owned())).copied().or_else(|| self.top(parent))
    }
}

fn key_of(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match (quote, b) {
            (None, b'"' | b'\'') if i == 0 => quote = Some(b),
            (Some(q), c) if c == q => quote = None,
            (None, b':') if bytes.get(i + 1).is_none_or(u8::is_ascii_whitespace) => {
                let key = line[..i].trim().trim_matches(|c| c == '"' || c == '\'');
                return (!key.is_empty()).then(|| key.to_owned());
            }
            _ => {}
        }
    }
    None
}

/// Parse a pipeline document. Unknown fields are errors. Run [`crate::validate`] on the result.
pub fn parse(yaml: &str) -> Result<PipelineDef, Vec<Error>> {
    // strict booleans: only `true`/`false` are bools, so choices like `[y, n]` or `yes` stay text
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    let mut def: PipelineDef = serde_saphyr::from_str_with_options(yaml, options).map_err(|e| {
        let line = e.location().and_then(|l| u32::try_from(l.line()).ok());
        let text = e.to_string();
        let message = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("invalid YAML").trim().to_owned();
        vec![Error::at(line, message)]
    })?;
    def.lines = Lines::scan(yaml);
    Ok(def)
}

impl PipelineDef {
    pub(crate) fn step_line(&self, id: &str) -> Option<u32> {
        self.lines.child("steps", id)
    }

    pub(crate) fn param_line(&self, name: &str) -> Option<u32> {
        self.lines.child("params", name)
    }
}

/// `*` matches any run of characters (including `/`); everything else matches itself.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn scalars_parse_as_text() {
        let def = parse(
            "name: a\nparams:\n  n: { type: int, default: 10 }\n  b: { type: bool, default: false }\n  s: { default: \"7\" }\nsteps:\n  x:\n    job: j\n    with: { k: 3, t: true }\n",
        )
        .unwrap();
        assert_eq!(def.params["n"].default.as_deref(), Some("10"));
        assert_eq!(def.params["b"].default.as_deref(), Some("false"));
        assert_eq!(def.params["s"].default.as_deref(), Some("7"));
        assert_eq!(def.steps["x"].with["k"], "3");
        assert_eq!(def.steps["x"].with["t"], "true");
    }

    #[test]
    fn on_key_is_a_string_not_a_bool() {
        let def = parse("name: a\non:\n  push: { branches: [main] }\nsteps:\n  x: { job: j }\n").unwrap();
        assert!(def.on.manual);
        assert!(def.on.matches_push("refs/heads/main"));
        assert!(!def.on.matches_push("dev"));
    }

    #[test]
    fn unknown_field_is_an_error_with_a_line() {
        let errs = parse("name: a\nsteps:\n  x:\n    job: j\n    jobb: oops\n").unwrap_err();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].line, Some(5), "{:?}", errs[0]);
    }

    #[test]
    fn payload_and_matrix_forms() {
        let def = parse(
            "name: a\nsteps:\n  x:\n    job: j\n    matrix:\n      a: [1, two]\n      b: ${{ params.p }}\n    payload: { n: 1, l: [a, { z: true }] }\n",
        )
        .unwrap();
        let x = &def.steps["x"];
        assert_eq!(x.matrix["a"], MatrixSource::Literal(vec!["1".into(), "two".into()]));
        assert_eq!(x.matrix["b"], MatrixSource::Template("${{ params.p }}".into()));
        assert_eq!(x.payload.as_ref().unwrap()["l"][1]["z"], serde_json::json!(true));
    }

    #[test]
    fn yes_and_y_stay_text() {
        let def = parse("name: a\nparams:\n  c: { type: choice, choices: [y, n, yes, on], default: y }\nsteps:\n  x: { job: j }\n").unwrap();
        assert_eq!(def.params["c"].choices, ["y", "n", "yes", "on"]);
        assert_eq!(def.params["c"].default.as_deref(), Some("y"));
    }

    #[test]
    fn glob() {
        assert!(glob_match("main", "main"));
        assert!(glob_match("release/*", "release/1.2"));
        assert!(glob_match("*", "a/b"));
        assert!(glob_match("a*c*e", "abcde"));
        assert!(!glob_match("release/*", "main"));
        assert!(!glob_match("main", "main2"));
    }

    fn on(push: &str) -> OnDef {
        parse(&format!("name: a\non:\n  push: {push}\nsteps:\n  x: {{ job: j }}\n")).unwrap().on
    }

    fn files(f: &[&str]) -> Vec<String> {
        f.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn paths_parse() {
        let o = on("{ branches: [main], paths: [\"admin/**\", docs/*], paths_ignore: [] }");
        let p = o.push.unwrap();
        assert_eq!(p.paths, ["admin/**", "docs/*"]);
        assert!(p.paths_ignore.is_empty());
        assert!(parse("name: a\non:\n  push: { branches: [m], path: [x] }\nsteps:\n  x: { job: j }\n").is_err());
    }

    #[test]
    fn branches_ignore_wins_over_branches() {
        let o = on("{ branches: [\"*\"], branches_ignore: [main, \"release/*\"] }");
        assert!(o.matches_push("refs/heads/feature-x"));
        assert!(o.matches_push("deploy"));
        assert!(!o.matches_push("refs/heads/main"));
        assert!(!o.matches_push("main"));
        assert!(!o.matches_push("refs/heads/release/1.2"));
        // without it, every branch as before
        assert!(on("{ branches: [\"*\"] }").matches_push("main"));
    }

    #[test]
    fn double_star_crosses_slashes() {
        assert!(glob_match("admin/**", "admin/x/y.ts"));
        assert!(glob_match("docs/**", "docs/a.md"));
        assert!(!glob_match("docs/**", "app/docs/a.md"));
    }

    #[test]
    fn paths_filter() {
        let o = on("{ branches: [main], paths: [\"admin/**\"] }");
        assert_eq!(o.path_verdict(Some(&files(&["admin/x/y.ts", "README.md"]))), PathVerdict::Run);
        assert_eq!(o.path_verdict(Some(&files(&["README.md"]))), PathVerdict::NoPathMatches);
        assert_eq!(o.path_verdict(Some(&[])), PathVerdict::NoPathMatches);
        assert_eq!(o.path_verdict(None), PathVerdict::Run);
    }

    #[test]
    fn paths_ignore_filter() {
        let o = on("{ branches: [main], paths_ignore: [\"docs/**\", \"*.md\"] }");
        assert_eq!(o.path_verdict(Some(&files(&["docs/a.md", "x.md"]))), PathVerdict::AllPathsIgnored);
        assert_eq!(o.path_verdict(Some(&files(&["docs/a.md", "app/x.tsx"]))), PathVerdict::Run);
        assert_eq!(o.path_verdict(None), PathVerdict::Run);
        assert!(PathVerdict::AllPathsIgnored.skip_reason().unwrap().contains("paths_ignore"));
        assert!(PathVerdict::Run.skip_reason().is_none());
    }

    #[test]
    fn no_filters_always_runs() {
        let o = on("{ branches: [main] }");
        assert_eq!(o.path_verdict(Some(&files(&["a"]))), PathVerdict::Run);
        assert_eq!(o.path_verdict(Some(&[])), PathVerdict::Run);
        assert_eq!(OnDef::default().path_verdict(Some(&[])), PathVerdict::Run);
    }

    #[test]
    fn lines_are_found() {
        let def = parse("name: a\nparams:\n  p: { default: x }\nsteps:\n  one:\n    job: j\n  two:\n    job: k\n").unwrap();
        assert_eq!(def.step_line("two"), Some(7));
        assert_eq!(def.param_line("p"), Some(3));
    }

    fn pr(body: &str) -> OnDef {
        parse(&format!("name: a\non:\n  pull_request: {body}\nsteps:\n  x: {{ job: j }}\n")).unwrap().on
    }

    #[test]
    fn pull_request_parses_and_matches_the_base_branch() {
        let o = pr("{ branches: [main, \"rel/*\"], paths: [\"app/**\"] }");
        let p = o.pull_request.as_ref().unwrap();
        assert_eq!(p.branches, ["main", "rel/*"]);
        assert_eq!(p.paths, ["app/**"]);
        assert!(o.matches_pull_request("main") && o.matches_pull_request("refs/heads/rel/1"));
        assert!(!o.matches_pull_request("dev"));
        assert!(!o.matches_push("main"), "on.pull_request is not on.push");
        assert!(!OnDef::default().matches_pull_request("main"));
        assert!(parse("name: a\non:\n  pull_request: { branches: [m], path: [x] }\nsteps:\n  x: { job: j }\n").is_err());
    }

    #[test]
    fn pull_request_path_filters() {
        let o = pr("{ branches: [main], paths: [\"app/**\"] }");
        assert_eq!(o.pull_request_path_verdict(Some(&files(&["app/x"]))), PathVerdict::Run);
        assert_eq!(o.pull_request_path_verdict(Some(&files(&["README.md"]))), PathVerdict::NoPathMatches);
        assert_eq!(o.pull_request_path_verdict(None), PathVerdict::Run);
        let o = pr("{ branches: [main], paths_ignore: [\"docs/**\"] }");
        assert_eq!(o.pull_request_path_verdict(Some(&files(&["docs/a"]))), PathVerdict::AllPathsIgnored);
        // the push filters do not apply to a PR and the other way round
        assert_eq!(o.path_verdict(Some(&files(&["docs/a"]))), PathVerdict::Run);
    }
}
