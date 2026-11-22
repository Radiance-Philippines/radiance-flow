//! Static checks on a parsed pipeline.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::def::{MAX_MATRIX, MatrixSource, ParamDef, ParamType, PipelineDef, StepDef};
use crate::error::Error;
use crate::params::check_value;
use crate::template::{Expr, Part, contains_template, parse_template};

#[derive(Debug, Clone, Default)]
pub struct ValidateOptions {
    /// Runner labels that mean "a real machine" (e.g. `ribs02`, `store-vps`, `machine`). A step that runs on one of
    /// them may not use `trigger.*` anywhere.
    pub machine_labels: Vec<String>,
}

/// The longest `run` script, in bytes.
const MAX_SCRIPT: usize = 1 << 20;
const MAX_PATH_GLOBS: usize = 50;
const MAX_PATH_GLOB_LEN: usize = 200;

fn valid_pipeline_name(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// A variable group's name: `^[a-z][a-z0-9-]{0,63}$`.
pub fn valid_group_name(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() <= 64 && chars.next().is_some_and(|c| c.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The most variable groups one pipeline links.
pub const MAX_GROUPS: usize = 16;

fn valid_step_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

fn valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn bare_word(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

struct V<'a> {
    def: &'a PipelineDef,
    errors: Vec<Error>,
}

impl V<'_> {
    fn err(&mut self, line: Option<u32>, msg: impl Into<String>) {
        self.errors.push(Error::at(line, msg));
    }
}

/// Check a parsed pipeline. An empty result means it is valid.
pub fn validate(def: &PipelineDef, opts: &ValidateOptions) -> Vec<Error> {
    let mut v = V { def, errors: Vec::new() };
    let top = |k: &str| def.lines.top(k);

    if !valid_pipeline_name(&def.name) {
        v.err(top("name"), format!("pipeline name `{}` must match ^[a-z0-9][a-z0-9._-]{{0,63}}$", def.name));
    }
    if let Some(push) = &def.on.push {
        validate_trigger(&mut v, "push", &push.branches, &push.paths, &push.paths_ignore);
        for b in &push.branches_ignore {
            if b.is_empty() || b.chars().any(char::is_whitespace) {
                let line = v.def.lines.child("on", "push");
                v.err(line, format!("bad branch pattern `{b}` in on.push.branches_ignore"));
            }
        }
    }
    if let Some(pr) = &def.on.pull_request {
        validate_trigger(&mut v, "pull_request", &pr.branches, &pr.paths, &pr.paths_ignore);
    }
    if def.groups.len() > MAX_GROUPS {
        v.err(top("groups"), format!("a pipeline links at most {MAX_GROUPS} variable groups"));
    }
    let mut seen_groups = HashSet::new();
    for g in &def.groups {
        if !valid_group_name(g) {
            v.err(top("groups"), format!("variable group `{g}` must match ^[a-z][a-z0-9-]{{0,63}}$"));
        } else if !seen_groups.insert(g.as_str()) {
            v.err(top("groups"), format!("variable group `{g}` is listed twice"));
        }
    }
    if def.steps.is_empty() {
        v.err(top("steps"), "a pipeline needs at least one step");
    }
    for (name, p) in &def.params {
        validate_param(&mut v, name, p);
    }

    for (id, sd) in &def.steps {
        if let Some(t) = &sd.template {
            v.err(def.step_line(id), format!("step `{id}` uses template `{t}`, which was not expanded (templates are expanded before validation; see docs/STEPS.md, Templates)"));
        } else if sd.parameters.is_some() {
            v.err(def.step_line(id), format!("step `{id}`: `parameters` only goes with `template`"));
        }
        if !valid_step_id(id) {
            v.err(def.step_line(id), format!("step id `{id}` must match ^[a-z0-9_-]{{1,64}}$"));
        }
        for n in &sd.needs {
            if !def.steps.contains_key(n) {
                v.err(def.step_line(id), format!("step `{id}` needs unknown step `{n}`"));
            } else if n == id {
                v.err(def.step_line(id), format!("step `{id}` needs itself"));
            }
        }
        let mut seen = HashSet::new();
        for n in &sd.needs {
            if !seen.insert(n) {
                v.err(def.step_line(id), format!("step `{id}` lists `{n}` in needs twice"));
            }
        }
    }
    for cycle in find_cycles(def) {
        let line = cycle.first().and_then(|s| def.step_line(s));
        v.err(line, format!("steps form a cycle: {}", cycle.join(" -> ")));
    }

    let ancestors = ancestors(def);
    for (id, sd) in &def.steps {
        validate_step(&mut v, id, sd, opts, ancestors.get(id.as_str()));
    }
    validate_outputs(&mut v);
    v.errors
}

/// `on.push` and `on.pull_request` share their branch and path-filter rules.
fn validate_trigger(v: &mut V<'_>, kind: &str, branches: &[String], paths: &[String], paths_ignore: &[String]) {
    let line = v.def.lines.child("on", kind);
    if branches.is_empty() {
        v.err(line, format!("on.{kind}.branches must list at least one branch"));
    }
    for b in branches {
        if b.is_empty() || b.chars().any(char::is_whitespace) {
            v.err(line, format!("bad branch pattern `{b}`"));
        }
    }
    if !paths.is_empty() && !paths_ignore.is_empty() {
        v.err(line, format!("on.{kind}.paths and on.{kind}.paths_ignore cannot be used together"));
    }
    for (key, list) in [("paths", paths), ("paths_ignore", paths_ignore)] {
        if list.len() > MAX_PATH_GLOBS {
            v.err(line, format!("on.{kind}.{key} lists {} globs, at most {MAX_PATH_GLOBS}", list.len()));
        }
        for g in list {
            if g.is_empty() {
                v.err(line, format!("on.{kind}.{key} has an empty glob"));
            } else if g.chars().count() > MAX_PATH_GLOB_LEN {
                v.err(line, format!("on.{kind}.{key} glob is longer than {MAX_PATH_GLOB_LEN} characters"));
            }
        }
    }
}

fn validate_param(v: &mut V<'_>, name: &str, p: &ParamDef) {
    let line = v.def.param_line(name);
    if !valid_ident(name) {
        v.err(line, format!("param name `{name}` must match ^[A-Za-z_][A-Za-z0-9_]{{0,63}}$"));
    }
    match p.kind {
        ParamType::Choice => {
            if p.choices.is_empty() {
                v.err(line, format!("param `{name}` is a choice and needs `choices`"));
            }
            let mut seen = HashSet::new();
            for c in &p.choices {
                if !seen.insert(c) {
                    v.err(line, format!("param `{name}` lists choice `{c}` twice"));
                }
            }
        }
        _ if !p.choices.is_empty() => {
            v.err(line, format!("param `{name}`: `choices` only applies to type choice, not {}", p.kind));
        }
        _ => {}
    }
    if p.pattern.is_some() && p.kind != ParamType::String {
        v.err(line, format!("param `{name}`: `pattern` only applies to type string, not {}", p.kind));
    }
    if let Some(pattern) = &p.pattern
        && let Err(e) = regex::RegexBuilder::new(pattern).size_limit(1 << 20).build()
    {
        v.err(line, format!("param `{name}`: invalid pattern `{pattern}`: {e}"));
    }
    match &p.default {
        Some(d) if contains_template(d) => v.err(line, format!("param `{name}`: a default can't use `${{{{ }}}}`")),
        Some(d) => {
            if let Err(e) = check_value(p, d) {
                v.err(line, format!("param `{name}`: default is wrong: {e}"));
            }
        }
        None if !p.required && p.kind != ParamType::String => {
            v.err(line, format!("param `{name}` ({}) needs a default or `required: true`", p.kind));
        }
        None => {}
    }
}

/// For every step, the ids of all steps it needs directly or through others.
fn ancestors(def: &PipelineDef) -> HashMap<&str, HashSet<&str>> {
    let mut out = HashMap::new();
    for id in def.steps.keys() {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut stack: Vec<&str> = vec![id.as_str()];
        while let Some(cur) = stack.pop() {
            let Some(sd) = def.steps.get(cur) else { continue };
            for n in &sd.needs {
                if def.steps.contains_key(n) && seen.insert(n.as_str()) {
                    stack.push(n.as_str());
                }
            }
        }
        out.insert(id.as_str(), seen);
    }
    out
}

fn find_cycles(def: &PipelineDef) -> Vec<Vec<String>> {
    fn dfs<'a>(
        def: &'a PipelineDef,
        n: &'a str,
        state: &mut HashMap<&'a str, u8>,
        path: &mut Vec<&'a str>,
        out: &mut Vec<Vec<String>>,
    ) {
        state.insert(n, 1);
        path.push(n);
        if let Some(sd) = def.steps.get(n) {
            for m in &sd.needs {
                if !def.steps.contains_key(m) {
                    continue;
                }
                match state.get(m.as_str()).copied().unwrap_or(0) {
                    1 => {
                        if let Some(i) = path.iter().position(|p| *p == m) {
                            let mut c: Vec<String> = path[i..].iter().map(|s| (*s).to_owned()).collect();
                            c.push(m.clone());
                            out.push(c);
                        }
                    }
                    0 => dfs(def, m, state, path, out),
                    _ => {}
                }
            }
        }
        path.pop();
        state.insert(n, 2);
    }
    let mut state = HashMap::new();
    let mut out = Vec::new();
    for id in def.steps.keys() {
        if state.get(id.as_str()).copied().unwrap_or(0) == 0 {
            dfs(def, id, &mut state, &mut Vec::new(), &mut out);
        }
    }
    out
}

fn validate_step(v: &mut V<'_>, id: &str, sd: &StepDef, opts: &ValidateOptions, anc: Option<&HashSet<&str>>) {
    let line = v.def.step_line(id);
    validate_kind(v, id, sd, line);
    if let Some(q) = &sd.queue
        && !bare_word(q)
    {
        v.err(line, format!("step `{id}`: bad queue `{q}`"));
    }
    for l in &sd.runs_on {
        if !bare_word(l) {
            v.err(line, format!("step `{id}`: bad runs_on label `{l}`"));
        }
    }
    for (field, text) in [("job", Some(&sd.job)), ("queue", sd.queue.as_ref())].into_iter().chain(
        sd.runs_on.iter().map(|l| ("runs_on", Some(l))),
    ) {
        if text.is_some_and(|t| contains_template(t)) {
            v.err(line, format!("step `{id}`: `{field}` can't use `${{{{ }}}}`"));
        }
    }
    if let Some(t) = sd.timeout
        && !(1..=86400).contains(&t)
    {
        v.err(line, format!("step `{id}`: timeout {t} is out of range 1..=86400 seconds"));
    }
    if let Some(r) = sd.retries
        && !(0..=20).contains(&r)
    {
        v.err(line, format!("step `{id}`: retries {r} is out of range 0..=20"));
    }
    if let Some(p) = sd.priority
        && i32::try_from(p).is_err()
    {
        v.err(line, format!("step `{id}`: priority {p} is out of range"));
    }
    for k in sd.with.keys() {
        if !valid_ident(k) {
            v.err(line, format!("step `{id}`: `with` key `{k}` must match ^[A-Za-z_][A-Za-z0-9_]{{0,63}}$"));
        }
    }

    // matrix shape
    let mut product: usize = 1;
    let mut all_literal = true;
    for (k, src) in &sd.matrix {
        if !valid_ident(k) {
            v.err(line, format!("step `{id}`: matrix key `{k}` must match ^[A-Za-z_][A-Za-z0-9_]{{0,63}}$"));
        }
        match src {
            MatrixSource::Literal(items) => {
                if items.iter().any(|i| contains_template(i)) {
                    v.err(line, format!("step `{id}`: matrix `{k}` is a literal list; its items can't use `${{{{ }}}}`"));
                }
                let uniq: HashSet<&String> = items.iter().collect();
                product = product.saturating_mul(uniq.len());
            }
            MatrixSource::Template(t) => {
                all_literal = false;
                match parse_template(t.trim()) {
                    Ok(parts) if matches!(parts.as_slice(), [Part::Expr(_)]) => {}
                    Ok(_) => v.err(
                        line,
                        format!("step `{id}`: matrix `{k}` must be a literal list or a single `${{{{ expr }}}}`"),
                    ),
                    Err(e) => v.err(line, format!("step `{id}`: matrix `{k}`: {e}")),
                }
            }
        }
    }
    if all_literal && product > MAX_MATRIX {
        v.err(line, format!("step `{id}`: matrix has {product} combinations, the most allowed is {MAX_MATRIX}"));
    }

    // template references
    let machine = sd.runs_on.iter().any(|l| opts.machine_labels.contains(l));
    let mut texts: Vec<(String, &str, bool)> = Vec::new(); // (field, text, is_matrix_source)
    for (k, t) in &sd.with {
        texts.push((format!("with.{k}"), t, false));
    }
    for (k, t) in &sd.env {
        texts.push((format!("env.{k}"), t, false));
    }
    if let Some(u) = &sd.unique {
        texts.push(("unique".into(), u, false));
    }
    for (k, src) in &sd.matrix {
        if let MatrixSource::Template(t) = src {
            texts.push((format!("matrix.{k}"), t, true));
        }
    }
    if let Some(p) = &sd.payload {
        collect_strings(p, "payload", &mut texts);
    }
    let own_matrix: HashSet<&String> = sd.matrix.keys().collect();
    for (field, text, in_matrix) in texts {
        let parts = match parse_template(text) {
            Ok(p) => p,
            Err(e) => {
                v.err(line, format!("step `{id}`: {field}: {e}"));
                continue;
            }
        };
        for part in parts {
            let Part::Expr(e) = part else { continue };
            match e {
                Expr::Param(n) if !v.def.params.contains_key(&n) => {
                    v.err(line, format!("step `{id}`: {field}: unknown param `{n}`"));
                }
                Expr::StepOutput { step, .. } => {
                    if !v.def.steps.contains_key(&step) {
                        v.err(line, format!("step `{id}`: {field}: unknown step `{step}`"));
                    } else if step == id {
                        v.err(line, format!("step `{id}`: {field}: a step can't use its own outputs"));
                    } else if !anc.is_some_and(|a| a.contains(step.as_str())) {
                        v.err(
                            line,
                            format!("step `{id}`: {field}: uses outputs of `{step}` but doesn't (transitively) need it"),
                        );
                    }
                }
                Expr::Matrix(k) => {
                    if in_matrix {
                        v.err(line, format!("step `{id}`: {field}: a matrix can't use `matrix.{k}`"));
                    } else if !own_matrix.contains(&k) {
                        v.err(line, format!("step `{id}`: {field}: no matrix key `{k}` on this step"));
                    }
                }
                Expr::Trigger(_) if machine => {
                    v.err(
                        line,
                        format!(
                            "step `{id}`: {field}: `trigger.*` is not allowed in a step that runs on a machine ({})",
                            sd.runs_on.join(", ")
                        ),
                    );
                }
                _ => {}
            }
        }
    }
}

fn valid_env_key(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn valid_uses_name(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() <= 41 && chars.next().is_some_and(|c| c.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A step is exactly one of `job`, `run` or `uses`, and the fields that go with each.
fn validate_kind(v: &mut V<'_>, id: &str, sd: &StepDef, line: Option<u32>) {
    let kinds = usize::from(!sd.job.is_empty()) + usize::from(sd.run.is_some()) + usize::from(sd.uses.is_some());
    if kinds == 0 {
        v.err(line, format!("step `{id}` needs a `job`, `run` or `uses`"));
    } else if kinds > 1 {
        v.err(line, format!("step `{id}` must have exactly one of `job`, `run` and `uses`"));
    }
    if !sd.job.is_empty() && !bare_word(&sd.job) {
        v.err(line, format!("step `{id}`: bad job name `{}`", sd.job));
    }
    let scripted = sd.run.is_some() || sd.uses.is_some();
    if let Some(run) = &sd.run {
        if run.trim().is_empty() {
            v.err(line, format!("step `{id}`: `run` is empty"));
        }
        if contains_template(run) {
            v.err(
                line,
                format!("step `{id}`: `run` is literal text and can't contain `${{{{`; pass values through `env`"),
            );
        }
        if run.len() > MAX_SCRIPT {
            v.err(line, format!("step `{id}`: `run` is longer than {MAX_SCRIPT} bytes"));
        }
    }
    if let Some(u) = &sd.uses
        && !valid_uses_name(u)
    {
        v.err(line, format!("step `{id}`: `uses` name `{u}` must match ^[a-z][a-z0-9-]{{0,40}}$"));
    }
    if let Some(sh) = &sd.shell {
        if sd.run.is_none() {
            v.err(line, format!("step `{id}`: `shell` only goes with `run`"));
        } else if !matches!(sh.as_str(), "bash" | "deno" | "lua") {
            v.err(line, format!("step `{id}`: shell `{sh}` must be bash, deno or lua"));
        }
    }
    if !scripted {
        if sd.network.is_some() {
            v.err(line, format!("step `{id}`: `network` only goes with `run` or `uses`"));
        }
        if !sd.env.is_empty() {
            v.err(line, format!("step `{id}`: `env` only goes with `run` or `uses`"));
        }
    }
    if sd.run.is_some() && !sd.with.is_empty() {
        v.err(line, format!("step `{id}`: `with` doesn't go with `run`; pass values through `env`"));
    }
    if let Some(level) = &sd.github_token {
        if scripted {
            v.err(line, format!("step `{id}`: `github_token` only goes with `job`"));
        } else if !matches!(level.as_str(), "read" | "write") {
            v.err(line, format!("step `{id}`: `github_token` must be `read` or `write`, not `{level}`"));
        }
    }
    if scripted && sd.payload.is_some() {
        v.err(line, format!("step `{id}`: `payload` only goes with `job`"));
    }
    for (k, t) in &sd.env {
        if !valid_env_key(k) {
            v.err(line, format!("step `{id}`: `env` key `{k}` must match ^[A-Z_][A-Z0-9_]{{0,63}}$"));
        } else if k.starts_with("FLOW_") {
            v.err(line, format!("step `{id}`: `env` key `{k}` can't start with FLOW_"));
        }
        if t.contains('\0') {
            v.err(line, format!("step `{id}`: `env.{k}` contains a NUL byte"));
        }
    }
    if sd.uses.is_some() {
        let mut upper = HashSet::new();
        for k in sd.with.keys() {
            if !upper.insert(k.to_ascii_uppercase()) {
                v.err(line, format!("step `{id}`: `with` key `{k}` collides with another key (they become FLOW_WITH_<KEY>)"));
            }
        }
    }
}

fn collect_strings<'a>(v: &'a Value, path: &str, out: &mut Vec<(String, &'a str, bool)>) {
    match v {
        Value::String(s) => out.push((path.to_owned(), s, false)),
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                collect_strings(x, &format!("{path}[{i}]"), out);
            }
        }
        Value::Object(o) => {
            for (k, x) in o {
                collect_strings(x, &format!("{path}.{k}"), out);
            }
        }
        _ => {}
    }
}

fn validate_outputs(v: &mut V<'_>) {
    let line = v.def.lines.top("outputs");
    let def = v.def;
    for (k, text) in &def.outputs {
        if !valid_ident(k) {
            v.err(line, format!("output name `{k}` must match ^[A-Za-z_][A-Za-z0-9_]{{0,63}}$"));
        }
        let parts = match parse_template(text) {
            Ok(p) => p,
            Err(e) => {
                v.err(line, format!("outputs.{k}: {e}"));
                continue;
            }
        };
        for part in parts {
            let Part::Expr(e) = part else { continue };
            match e {
                Expr::Param(n) if !def.params.contains_key(&n) => {
                    v.err(line, format!("outputs.{k}: unknown param `{n}`"));
                }
                Expr::StepOutput { step, .. } if !def.steps.contains_key(&step) => {
                    v.err(line, format!("outputs.{k}: unknown step `{step}`"));
                }
                Expr::Matrix(_) => v.err(line, format!("outputs.{k}: `matrix.*` can't be used here")),
                Expr::Secret(_) => v.err(line, format!("outputs.{k}: `secrets.*` can't be used in pipeline outputs")),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::def::parse;

    fn opts() -> ValidateOptions {
        ValidateOptions { machine_labels: vec!["ribs02".into(), "store-vps".into(), "machine".into()] }
    }

    fn errs(yaml: &str) -> Vec<Error> {
        validate(&parse(yaml).unwrap(), &opts())
    }

    fn has(es: &[Error], needle: &str) -> bool {
        es.iter().any(|e| e.message.contains(needle))
    }

    const OK: &str = "name: ok\nsteps:\n  a: { job: j }\n  b: { job: k, needs: [a] }\n";

    #[test]
    fn valid_passes() {
        assert!(errs(OK).is_empty());
    }

    #[test]
    fn groups_are_checked_by_name_only() {
        let y = |g: &str| format!("name: p\ngroups: {g}\nsteps:\n  a:\n    run: echo hi\n");
        assert!(errs(&y("[smtp-hello, b2]")).is_empty());
        assert!(errs(&y("[]")).is_empty());
        assert!(has(&errs(&y("[Smtp]")), "variable group `Smtp`"));
        assert!(has(&errs(&y("[1a]")), "must match"));
        assert!(has(&errs(&y("[a_b]")), "must match"));
        assert!(has(&errs(&y("[a, a]")), "listed twice"));
        let many = format!("[{}]", (0..17).map(|i| format!("g{i}")).collect::<Vec<_>>().join(", "));
        assert!(has(&errs(&y(&many)), "at most 16"));
        assert!(valid_group_name(&format!("a{}", "b".repeat(63))));
        assert!(!valid_group_name(&format!("a{}", "b".repeat(64))));
        // a pipeline with no `groups:` has none
        assert!(parse("name: p\nsteps:\n  a:\n    run: echo hi\n").unwrap().groups.is_empty());
    }

    #[test]
    fn bad_names() {
        assert!(has(&errs("name: Bad Name\nsteps:\n  a: { job: j }\n"), "pipeline name"));
        assert!(has(&errs("name: ok\nsteps:\n  A: { job: j }\n"), "step id"));
        let e = errs("name: ok\nparams:\n  \"1x\": { default: a }\nsteps:\n  a: { job: j }\n");
        assert!(has(&e, "param name"));
        assert!(has(&errs("name: ok\nsteps:\n  a: { job: j, with: { \"a-b\": x } }\n"), "`with` key"));
    }

    #[test]
    fn no_steps_and_no_job() {
        assert!(has(&errs("name: ok\nsteps: {}\n"), "at least one step"));
        let e = errs("name: ok\nsteps:\n  a: {}\n");
        assert!(has(&e, "needs a `job`"));
        assert_eq!(e[0].line, Some(3));
    }

    #[test]
    fn needs_unknown_self_dup() {
        let e = errs("name: ok\nsteps:\n  a: { job: j, needs: [zz] }\n");
        assert!(has(&e, "unknown step `zz`"));
        assert!(has(&errs("name: ok\nsteps:\n  a: { job: j, needs: [a] }\n"), "needs itself"));
        assert!(has(&errs("name: ok\nsteps:\n  a: { job: j }\n  b: { job: j, needs: [a, a] }\n"), "twice"));
    }

    #[test]
    fn cycle_path_is_reported() {
        let e = errs("name: ok\nsteps:\n  a: { job: j, needs: [c] }\n  b: { job: j, needs: [a] }\n  c: { job: j, needs: [b] }\n");
        let c = e.iter().find(|e| e.message.contains("cycle")).unwrap();
        assert!(c.message.contains("a -> c -> b -> a"), "{}", c.message);
        assert_eq!(c.line, Some(3));
    }

    #[test]
    fn params_coherence() {
        let y = |p: &str| format!("name: ok\nparams:\n  p: {p}\nsteps:\n  a: {{ job: j }}\n");
        assert!(has(&errs(&y("{ type: choice }")), "needs `choices`"));
        assert!(has(&errs(&y("{ type: choice, choices: [a, a] }")), "twice"));
        assert!(has(&errs(&y("{ type: int, choices: [a] }")), "only applies to type choice"));
        assert!(has(&errs(&y("{ type: int, pattern: x, default: 1 }")), "only applies to type string"));
        assert!(has(&errs(&y("{ pattern: '(' }")), "invalid pattern"));
        assert!(has(&errs(&y("{ type: int, default: abc }")), "default is wrong"));
        assert!(has(&errs(&y("{ type: bool, default: yes }")), "default is wrong"));
        assert!(has(&errs(&y("{ type: choice, choices: [a, b], default: c }")), "default is wrong"));
        assert!(has(&errs(&y("{ pattern: '^a$', default: b }")), "default is wrong"));
        assert!(has(&errs(&y("{ type: int }")), "needs a default or `required: true`"));
        assert!(has(&errs(&y("{ default: \"${{ run.id }}\" }")), "can't use"));
        assert!(errs(&y("{ type: int, required: true }")).is_empty());
        assert!(errs(&y("{ pattern: '^(\\d{4})?$', default: '' }")).is_empty());
    }

    #[test]
    fn numeric_ranges() {
        let y = |s: &str| format!("name: ok\nsteps:\n  a: {{ job: j, {s} }}\n");
        assert!(has(&errs(&y("timeout: 0")), "timeout"));
        assert!(has(&errs(&y("timeout: 86401")), "timeout"));
        assert!(has(&errs(&y("retries: 21")), "retries"));
        assert!(has(&errs(&y("retries: -1")), "retries"));
        assert!(errs(&y("timeout: 86400, retries: 20")).is_empty());
    }

    #[test]
    fn when_value_is_checked_at_parse() {
        let e = parse("name: ok\nsteps:\n  a: { job: j, when: sometimes }\n").unwrap_err();
        assert!(e[0].message.contains("sometimes") || e[0].message.contains("variant"), "{:?}", e[0]);
        assert_eq!(e[0].line, Some(3));
    }

    #[test]
    fn push_branches() {
        assert!(has(&errs("name: ok\non:\n  push: {}\nsteps:\n  a: { job: j }\n"), "at least one branch"));
        assert!(has(&errs("name: ok\non:\n  push: { branches: [] }\nsteps:\n  a: { job: j }\n"), "at least one branch"));
        assert!(errs("name: ok\non:\n  push: { branches: [main, \"rel/*\"] }\nsteps:\n  a: { job: j }\n").is_empty());
    }

    #[test]
    fn pull_request_rules_match_push() {
        let y = |p: &str| format!("name: ok\non:\n  pull_request: {p}\nsteps:\n  a: {{ job: j }}\n");
        assert!(errs(&y("{ branches: [main], paths: [\"app/**\"] }")).is_empty());
        assert!(errs(&y("{ branches: [main], paths_ignore: [\"docs/**\"] }")).is_empty());
        assert!(has(&errs(&y("{}")), "on.pull_request.branches must list at least one branch"));
        assert!(has(&errs(&y("{ branches: [main], paths: [a], paths_ignore: [b] }")), "cannot be used together"));
        assert!(has(&errs(&y("{ branches: [main], paths: [\"\"] }")), "empty glob"));
        assert!(has(&errs(&y("{ branches: [\"a b\"] }")), "bad branch pattern"));
        let both = "name: ok\non:\n  push: { branches: [main] }\n  pull_request: { branches: [main] }\nsteps:\n  a: { job: j }\n";
        assert!(errs(both).is_empty());
    }

    #[test]
    fn push_paths() {
        let y = |p: &str| format!("name: ok\non:\n  push: {{ branches: [main], {p} }}\nsteps:\n  a: {{ job: j }}\n");
        assert!(errs(&y("paths: [\"admin/**\"]")).is_empty());
        assert!(errs(&y("paths_ignore: [\"docs/**\"]")).is_empty());
        assert!(has(&errs(&y("paths: [a], paths_ignore: [b]")), "cannot be used together"));
        assert!(has(&errs(&y("paths: [\"\"]")), "empty glob"));
        let long = "x".repeat(201);
        assert!(has(&errs(&y(&format!("paths_ignore: [{long}]"))), "longer than 200"));
        assert!(errs(&y(&format!("paths: [{}]", "x".repeat(200)))).is_empty());
        let many = (0..51).map(|i| format!("d{i}/**")).collect::<Vec<_>>().join(", ");
        assert!(has(&errs(&y(&format!("paths: [{many}]"))), "at most 50"));
        let fifty = (0..50).map(|i| format!("d{i}/**")).collect::<Vec<_>>().join(", ");
        assert!(errs(&y(&format!("paths: [{fifty}]"))).is_empty());
    }

    #[test]
    fn template_references() {
        let y = |s: &str| format!("name: ok\nparams:\n  p: {{ default: x }}\nsteps:\n  a: {{ job: j }}\n  b: {{ job: j, needs: [a] }}\n  c: {{ job: j, needs: [b] }}\n  d: {{ job: j, {s} }}\n");
        assert!(has(&errs(&y("with: { k: '${{ params.nope }}' }")), "unknown param"));
        assert!(has(&errs(&y("with: { k: '${{ bogus.x }}' }")), "unknown expression"));
        assert!(has(&errs(&y("with: { k: '${{ params.p' }")), "unterminated"));
        assert!(has(&errs(&y("with: { k: '${{ steps.zz.outputs.x }}' }")), "unknown step"));
        assert!(has(&errs(&y("with: { k: '${{ steps.a.outputs.x }}' }")), "doesn't (transitively) need"));
        assert!(has(&errs(&y("needs: [c], with: { k: '${{ steps.d.outputs.x }}' }")), "own outputs"));
        assert!(has(&errs(&y("with: { k: '${{ matrix.q }}' }")), "no matrix key"));
        assert!(has(&errs(&y("payload: { a: [ '${{ steps.a.outputs.x }}' ] }")), "payload.a[0]"));
        assert!(has(&errs(&y("unique: '${{ params.nope }}'")), "unique"));
        // transitive and own-matrix references are fine
        assert!(errs(&y("needs: [c], with: { k: '${{ steps.a.outputs.x }}-${{ steps.c.outputs.y }}' }")).is_empty());
        assert!(errs(&y("matrix: { m: [1, 2] }, with: { k: '${{ matrix.m }}' }")).is_empty());
        let e = errs("name: ok\nparams:\n  p: { default: x }\nsteps:\n  a: { job: '${{ params.p }}' }\n");
        assert!(has(&e, "`job` can't use"));
    }

    #[test]
    fn matrix_shapes() {
        let y = |m: &str| format!("name: ok\nsteps:\n  a: {{ job: j, matrix: {{ {m} }} }}\n");
        assert!(has(&errs(&y("s: 'plain'")), "single"));
        assert!(has(&errs(&y("s: 'x-${{ run.id }}'")), "single"));
        assert!(has(&errs(&y("s: '${{ params.q }} ${{ run.id }}'")), "single"));
        assert!(has(&errs(&y("s: ['${{ run.id }}']")), "literal list"));
        assert!(has(&errs(&y("s: '${{ matrix.s }}'")), "can't use `matrix.s`"));
        assert!(has(&errs(&y("'a-b': [x]")), "matrix key"));
        assert!(errs(&y("s: [a, b], t: [1, 2]")).is_empty());
    }

    #[test]
    fn matrix_too_big_when_literal() {
        let many: Vec<String> = (0..17).map(|i| i.to_string()).collect();
        let l = many.join(", ");
        let e = errs(&format!("name: ok\nsteps:\n  a: {{ job: j, matrix: {{ a: [{l}], b: [{l}] }} }}\n"));
        assert!(has(&e, "289 combinations"));
    }

    #[test]
    fn machine_labels_forbid_trigger() {
        let y = |runs_on: &str, field: &str| {
            format!("name: ok\nsteps:\n  a:\n    job: j\n    runs_on: [{runs_on}]\n    {field}\n")
        };
        let bad = |runs_on: &str, field: &str| has(&errs(&y(runs_on, field)), "not allowed in a step that runs on a machine");
        assert!(bad("ribs02", "with: { r: '${{ trigger.body.ref }}' }"));
        assert!(bad("pos, machine", "payload: { r: '${{ trigger.kind }}' }"));
        assert!(bad("store-vps", "unique: 'x-${{ trigger.sha }}'"));
        assert!(!bad("pos", "with: { r: '${{ trigger.body.ref }}' }"));
        assert!(errs(&y("pos", "with: { r: '${{ trigger.sha }}' }")).is_empty());
    }

    #[test]
    fn machine_steps_may_use_source_but_not_trigger_sha() {
        let y = |runs_on: &str, field: &str| {
            format!("name: ok\nsteps:\n  a:\n    job: j\n    runs_on: [{runs_on}]\n    {field}\n")
        };
        let machine = "not allowed in a step that runs on a machine";
        assert!(errs(&y("ribs02", "with: { s: '${{ source.sha }}', r: '${{ source.repo }}', f: '${{ source.ref }}' }")).is_empty());
        assert!(errs(&y("store-vps", "unique: 'x-${{ source.sha }}'")).is_empty());
        assert!(has(&errs(&y("ribs02", "with: { s: '${{ trigger.sha }}' }")), machine));
        assert!(has(&errs(&y("ribs02", "with: { s: '${{ source.sha }}-${{ trigger.sha }}' }")), machine));
        assert!(has(&errs(&y("pos", "with: { s: '${{ source.x }}' }")), "unknown expression"));
        assert!(has(&errs(&y("ribs02", "with: { s: '${{ source.shaa }}' }")), "unknown expression"));
    }

    #[test]
    fn outputs_checked() {
        let y = |o: &str| format!("name: ok\nsteps:\n  a: {{ job: j }}\noutputs:\n  {o}\n");
        assert!(errs(&y("sha: '${{ steps.a.outputs.sha }}'")).is_empty());
        assert!(has(&errs(&y("sha: '${{ steps.zz.outputs.sha }}'")), "unknown step"));
        assert!(has(&errs(&y("sha: '${{ secrets.t }}'")), "secrets"));
        assert!(has(&errs(&y("sha: '${{ matrix.t }}'")), "matrix"));
        assert!(has(&errs(&y("sha: '${{ params.q }}'")), "unknown param"));
        assert!(has(&errs(&y("'bad-name': x")), "output name"));
    }

    #[test]
    fn bad_job_fields() {
        assert!(has(&errs("name: ok\nsteps:\n  a: { job: 'has space' }\n"), "bad job name"));
        assert!(has(&errs("name: ok\nsteps:\n  a: { job: j, queue: 'a b' }\n"), "bad queue"));
        assert!(has(&errs("name: ok\nsteps:\n  a: { job: j, runs_on: [''] }\n"), "runs_on"));
    }

    fn step(body: &str) -> Vec<Error> {
        let indented: String = body.lines().map(|l| ["    ", l, "\n"].concat()).collect();
        errs(&format!("name: ok\nparams:\n  p: {{ default: x }}\nsteps:\n  a:\n{indented}"))
    }

    #[test]
    fn exactly_one_of_job_run_uses() {
        assert!(has(&step("queue: q"), "needs a `job`, `run` or `uses`"));
        assert!(has(&step("job: j\nrun: echo"), "exactly one"));
        assert!(has(&step("run: echo\nuses: tar"), "exactly one"));
        assert!(has(&step("job: j\nuses: tar"), "exactly one"));
        assert!(step("run: echo hi").is_empty());
        assert!(step("uses: tar").is_empty());
        assert!(has(&step("run: ''"), "`run` is empty"));
    }

    #[test]
    fn vars_are_known_to_validation() {
        assert!(step("run: echo \"$R\"\nenv: { R: '${{ vars.region }}' }").is_empty());
        assert!(step("uses: http\nwith: { url: 'https://x/${{ vars.region }}' }").is_empty());
        assert!(errs("name: ok\nsteps:\n  a: { job: j }\noutputs:\n  r: '${{ vars.region }}'\n").is_empty());
        assert!(has(&step("run: echo \"$R\"\nenv: { R: '${{ vars.1bad }}' }"), "unknown expression"));
        assert!(has(&step("run: echo ${{ vars.region }}"), "can't contain"));
    }

    #[test]
    fn run_is_literal() {
        assert!(has(&step("run: echo ${{ params.p }}"), "can't contain"));
        assert!(has(&step("run: |\n  echo\n  echo ${{ secrets.t }}"), "can't contain"));
        assert!(step("run: echo \"$SITE\"\nenv: { SITE: '${{ params.p }}' }").is_empty());
    }

    #[test]
    fn shell_env_network_uses_names() {
        for sh in ["bash", "deno", "lua"] {
            assert!(step(&format!("run: x\nshell: {sh}")).is_empty());
        }
        assert!(has(&step("run: x\nshell: python"), "must be bash, deno or lua"));
        assert!(has(&step("uses: tar\nshell: bash"), "only goes with `run`"));
        assert!(has(&step("job: j\nshell: bash"), "only goes with `run`"));
        assert!(has(&step("job: j\nnetwork: true"), "`network` only goes with"));
        assert!(has(&step("job: j\nenv: { A: b }"), "`env` only goes with"));
        assert!(step("run: x\nnetwork: true\nenv: { A_1: b, _X: c }").is_empty());
        for bad in ["Tar", "1tar", "ta_r", &format!("a{}", "b".repeat(41))] {
            assert!(has(&step(&format!("uses: '{bad}'")), "`uses` name"), "{bad}");
        }
        assert!(step(&format!("uses: a{}", "b".repeat(40))).is_empty());
    }

    #[test]
    fn github_token_is_job_only_read_or_write() {
        assert!(step("job: j\ngithub_token: read").is_empty());
        assert!(step("job: j\ngithub_token: write").is_empty());
        assert!(has(&step("job: j\ngithub_token: admin"), "must be `read` or `write`"));
        assert!(has(&step("job: j\ngithub_token: ''"), "must be `read` or `write`"));
        assert!(has(&step("job: j\ngithub_token: Write"), "must be `read` or `write`"));
        assert!(has(&step("run: x\ngithub_token: read"), "`github_token` only goes with `job`"));
        assert!(has(&step("uses: tar\ngithub_token: write"), "`github_token` only goes with `job`"));
    }

    #[test]
    fn env_keys() {
        for bad in ["a", "A-B", "1A", "FLOW_X", &"A".repeat(65)] {
            assert!(!step(&format!("run: x\nenv: {{ '{bad}': v }}")).is_empty(), "{bad}");
        }
        assert!(has(&step("run: x\nenv: { FLOW_X: v }"), "FLOW_"));
        assert!(step(&format!("run: x\nenv: {{ {}: v }}", "A".repeat(64))).is_empty());
        assert!(has(&step("run: x\nenv: { A: '${{ params.nope }}' }"), "unknown param"));
    }

    #[test]
    fn run_and_uses_other_fields() {
        assert!(has(&step("run: x\nwith: { a: b }"), "`with` doesn't go with `run`"));
        assert!(has(&step("uses: tar\npayload: { a: b }"), "`payload` only goes with `job`"));
        assert!(step("uses: tar\nwith: { dir: out }").is_empty());
        assert!(has(&step("uses: tar\nwith: { dir: a, DIR: b }"), "collides"));
    }

    #[test]
    fn machine_rule_covers_env_and_uses_with() {
        let y = |field: &str| step(&format!("runs_on: [ribs02]\nrun: x\n{field}"));
        assert!(has(&y("env: { A: '${{ trigger.sha }}' }"), "not allowed in a step that runs on a machine"));
        assert!(y("env: { A: '${{ source.sha }}' }").is_empty());
        let u = step("runs_on: [ribs02]\nuses: checkout\nwith: { sha: '${{ trigger.sha }}' }");
        assert!(has(&u, "not allowed in a step that runs on a machine"));
        assert!(step("runs_on: [pos]\nrun: x\nenv: { A: '${{ trigger.sha }}' }").is_empty());
    }
}
