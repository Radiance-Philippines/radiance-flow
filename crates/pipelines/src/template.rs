//! `${{ expr }}` templates: parsing and rendering.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::def::PipelineDef;
use crate::plan::{RunState, StepRun, StepState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Expr {
    Param(String),
    StepOutput { step: String, key: String },
    Matrix(String),
    Trigger(Vec<String>),
    Source(SourceKey),
    RunId,
    RunNumber,
    PipelineName,
    Secret(String),
    Var(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceKey {
    Repo,
    Ref,
    Sha,
    BaseSha,
    BaseRef,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Part {
    Lit(String),
    Expr(Expr),
}

pub(crate) fn contains_template(s: &str) -> bool {
    s.contains("${{")
}

/// Split a string into literal text and expressions.
pub(crate) fn parse_template(s: &str) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("${{") {
        if start > 0 {
            parts.push(Part::Lit(rest[..start].to_owned()));
        }
        let after = &rest[start + 3..];
        let Some(end) = after.find("}}") else {
            return Err(format!("unterminated `${{{{` in `{s}`"));
        };
        parts.push(Part::Expr(parse_expr(after[..end].trim())?));
        rest = &after[end + 2..];
    }
    if !rest.is_empty() {
        parts.push(Part::Lit(rest.to_owned()));
    }
    Ok(parts)
}

fn valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_output_key(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !s.starts_with('.')
        && !s.ends_with('.')
}

fn parse_expr(e: &str) -> Result<Expr, String> {
    let unknown = || format!("unknown expression `{e}`");
    let segs: Vec<&str> = e.split('.').collect();
    match segs.as_slice() {
        ["params", name] if valid_ident(name) => Ok(Expr::Param((*name).to_owned())),
        ["matrix", key] if valid_ident(key) => Ok(Expr::Matrix((*key).to_owned())),
        ["secrets", name] if valid_ident(name) => Ok(Expr::Secret((*name).to_owned())),
        ["vars", name] if valid_ident(name) => Ok(Expr::Var((*name).to_owned())),
        ["run", "id"] => Ok(Expr::RunId),
        ["run", "number"] => Ok(Expr::RunNumber),
        ["pipeline", "name"] => Ok(Expr::PipelineName),
        ["steps", step, "outputs", rest @ ..] if !rest.is_empty() => {
            let key = rest.join(".");
            if step.is_empty() || !valid_output_key(&key) {
                return Err(unknown());
            }
            Ok(Expr::StepOutput { step: (*step).to_owned(), key })
        }
        ["source", "repo"] => Ok(Expr::Source(SourceKey::Repo)),
        ["source", "ref"] => Ok(Expr::Source(SourceKey::Ref)),
        ["source", "sha"] => Ok(Expr::Source(SourceKey::Sha)),
        ["source", "base_sha"] => Ok(Expr::Source(SourceKey::BaseSha)),
        ["source", "base_ref"] => Ok(Expr::Source(SourceKey::BaseRef)),
        ["trigger", path @ ..] if !path.is_empty() && path.iter().all(|s| !s.is_empty()) => {
            Ok(Expr::Trigger(path.iter().map(|s| (*s).to_owned()).collect()))
        }
        _ => Err(unknown()),
    }
}

/// What rendering touched: used to taint a job and to mask secrets.
#[derive(Debug, Default)]
pub(crate) struct Acc {
    pub tainted: bool,
    pub secrets: BTreeSet<String>,
    /// `secrets.*` is a render error (a run of unmerged pull request code).
    pub deny_secrets: bool,
}

impl Acc {
    pub(crate) fn new(state: &RunState) -> Self {
        Acc { deny_secrets: state.untrusted_source, ..Acc::default() }
    }
}

pub(crate) struct Ctx<'a> {
    pub def: &'a PipelineDef,
    pub state: &'a RunState,
    pub secrets: &'a BTreeMap<String, String>,
    pub matrix: &'a BTreeMap<String, String>,
    /// Matrix keys whose values came from a tainted source.
    pub matrix_tainted: &'a BTreeSet<String>,
}

impl Ctx<'_> {
    pub(crate) fn render(&self, text: &str, acc: &mut Acc) -> Result<String, String> {
        if !contains_template(text) {
            return Ok(text.to_owned());
        }
        let mut out = String::new();
        for part in parse_template(text)? {
            match part {
                Part::Lit(l) => out.push_str(&l),
                Part::Expr(e) => out.push_str(&self.eval(&e, acc)?),
            }
        }
        Ok(out)
    }

    /// Render every string inside a JSON value (object keys are left alone).
    pub(crate) fn render_value(&self, v: &Value, acc: &mut Acc) -> Result<Value, String> {
        Ok(match v {
            Value::String(s) => Value::String(self.render(s, acc)?),
            Value::Array(a) => {
                Value::Array(a.iter().map(|x| self.render_value(x, acc)).collect::<Result<Vec<_>, _>>()?)
            }
            Value::Object(o) => {
                let mut m = serde_json::Map::new();
                for (k, x) in o {
                    m.insert(k.clone(), self.render_value(x, acc)?);
                }
                Value::Object(m)
            }
            other => other.clone(),
        })
    }

    fn eval(&self, e: &Expr, acc: &mut Acc) -> Result<String, String> {
        match e {
            Expr::Param(n) => self.state.params.get(n).cloned().ok_or_else(|| format!("unknown param `{n}`")),
            Expr::Matrix(k) => {
                if self.matrix_tainted.contains(k) {
                    acc.tainted = true;
                }
                self.matrix.get(k).cloned().ok_or_else(|| format!("no matrix value `{k}` here"))
            }
            Expr::Secret(n) => {
                if acc.deny_secrets {
                    return Err(format!(
                        "secrets.{n} is not allowed here: on a pull request a secret may only be in the env of a `uses` step"
                    ));
                }
                // store secrets are keyed in upper case; flow.toml's keep the case they were written in
                let v = self.secrets.get(&n.to_ascii_uppercase()).or_else(|| self.secrets.get(n)).ok_or_else(|| format!("unknown secret `{n}`"))?;
                if !v.is_empty() {
                    acc.secrets.insert(v.clone());
                }
                Ok(v.clone())
            }
            // not secret: no masking, and fine on a pull request
            Expr::Var(n) => self.state.vars.get(&n.to_ascii_uppercase()).cloned().ok_or_else(|| format!("unknown variable `{n}`")),
            Expr::RunId => Ok(self.state.run_id.clone()),
            Expr::RunNumber => Ok(self.state.number.to_string()),
            Expr::PipelineName => Ok(self.def.name.clone()),
            Expr::Source(k) => {
                // Trusted (Flow fetched the definition itself), so no taint; but never render a malformed value.
                let (s, _) = self.state.source.checked();
                Ok(match k {
                    SourceKey::Repo => s.repo,
                    SourceKey::Ref => s.git_ref,
                    SourceKey::Sha => s.sha,
                    SourceKey::BaseSha => s.base_sha,
                    SourceKey::BaseRef => s.base_ref,
                })
            }
            Expr::Trigger(path) => {
                acc.tainted = true;
                Ok(json_text(lookup(&self.state.trigger, path)))
            }
            Expr::StepOutput { step, key } => self.step_output(step, key, acc),
        }
    }

    fn step_output(&self, step: &str, key: &str, acc: &mut Acc) -> Result<String, String> {
        let sd = self.def.steps.get(step).ok_or_else(|| format!("unknown step `{step}`"))?;
        let runs = self.state.steps.iter().filter(|r| r.step == step);
        if sd.matrix.is_empty() {
            let Some(run) = runs.into_iter().next() else {
                return Err(format!("step `{step}` has not run"));
            };
            if run.untrusted_outputs {
                acc.tainted = true;
            }
            return match run.outputs.get(key) {
                Some(v) => Ok(v.clone()),
                None if run.state == StepState::Succeeded => Err(format!("step `{step}` has no output `{key}`")),
                None => Ok(String::new()),
            };
        }
        let children: Vec<&StepRun> = runs.filter(|r| !r.matrix.is_empty()).collect();
        if children.iter().any(|r| r.untrusted_outputs) {
            acc.tainted = true;
        }
        let arr: Vec<Value> = children
            .iter()
            .map(|r| r.outputs.get(key).map_or(Value::Null, |v| Value::String(v.clone())))
            .collect();
        Ok(Value::Array(arr).to_string())
    }
}

fn lookup<'a>(root: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path {
        cur = match cur {
            Value::Object(o) => o.get(seg)?,
            Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn json_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::def::parse;
    use crate::plan::{RunState, StepRun, StepState};

    fn def() -> PipelineDef {
        parse(
            "name: t\nparams:\n  p: { default: pv }\nsteps:\n  a: { job: j }\n  m:\n    job: j\n    matrix: { s: [x, y] }\n",
        )
        .unwrap()
    }

    fn run(key: &str, step: &str, matrix: &[(&str, &str)], out: &[(&str, &str)], st: StepState) -> StepRun {
        StepRun {
            key: key.into(),
            step: step.into(),
            matrix: matrix.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
            state: st,
            outputs: out.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
            ..StepRun::default()
        }
    }

    fn state() -> RunState {
        RunState {
            run_id: "r1".into(),
            number: 7,
            params: [("p".to_owned(), "pv".to_owned())].into(),
            trigger: json!({"kind": "push", "body": {"ref": "refs/heads/main", "n": 3, "o": {"a": [1, 2]}}}),
            steps: vec![
                run("a", "a", &[], &[("sha", "abc")], StepState::Succeeded),
                run("m[s=x]", "m", &[("s", "x")], &[("v", "1")], StepState::Succeeded),
                run("m[s=y]", "m", &[("s", "y")], &[], StepState::Succeeded),
            ],
            ..RunState::default()
        }
    }

    fn render(text: &str, secrets: &[(&str, &str)]) -> (Result<String, String>, Acc) {
        let d = def();
        let st = state();
        let secrets: BTreeMap<String, String> = secrets.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
        let matrix: BTreeMap<String, String> = [("s".to_owned(), "x".to_owned())].into();
        let mt = BTreeSet::new();
        let ctx = Ctx { def: &d, state: &st, secrets: &secrets, matrix: &matrix, matrix_tainted: &mt };
        let mut acc = Acc::default();
        let r = ctx.render(text, &mut acc);
        (r, acc)
    }

    #[test]
    fn several_expressions_in_one_string() {
        let (r, acc) = render("${{ params.p }}-${{steps.a.outputs.sha}}-${{ matrix.s }}-${{ run.id }}#${{ run.number }}@${{ pipeline.name }}", &[]);
        assert_eq!(r.unwrap(), "pv-abc-x-r1#7@t");
        assert!(!acc.tainted);
    }

    #[test]
    fn trigger_renders_scalars_and_compact_json_and_taints() {
        let (r, acc) = render("${{ trigger.body.ref }}|${{ trigger.body.n }}|${{ trigger.body.o }}|${{ trigger.nothing }}", &[]);
        assert_eq!(r.unwrap(), "refs/heads/main|3|{\"a\":[1,2]}|");
        assert!(acc.tainted);
        let (r, _) = render("${{ trigger.body.o.a.1 }}", &[]);
        assert_eq!(r.unwrap(), "2");
    }

    #[test]
    fn source_renders_trusted_values_and_never_taints() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let d = def();
        let mut st = state();
        st.source = crate::plan::Source { repo: "Acme/app".into(), git_ref: "refs/heads/main".into(), sha: sha.into(), ..Default::default() };
        let (secrets, matrix, mt) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        let ctx = Ctx { def: &d, state: &st, secrets: &secrets, matrix: &matrix, matrix_tainted: &mt };
        let mut acc = Acc::default();
        let r = ctx.render("${{ source.repo }}|${{ source.ref }}|${{ source.sha }}", &mut acc).unwrap();
        assert_eq!(r, format!("Acme/app|refs/heads/main|{sha}"));
        assert!(!acc.tainted);
        // a DB pipeline: all empty
        let (r, acc) = render("[${{ source.repo }}${{ source.ref }}${{ source.sha }}]", &[]);
        assert_eq!(r.unwrap(), "[]");
        assert!(!acc.tainted);
    }

    #[test]
    fn source_base_renders_for_a_pull_request_and_is_empty_otherwise() {
        let base = "fedcba9876543210fedcba9876543210fedcba98";
        let d = def();
        let (secrets, matrix, mt) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        let mut st = state();
        st.source = crate::plan::Source { repo: "Acme/app".into(), base_sha: base.into(), base_ref: "release/1.x".into(), ..Default::default() };
        let ctx = Ctx { def: &d, state: &st, secrets: &secrets, matrix: &matrix, matrix_tainted: &mt };
        let mut acc = Acc::default();
        assert_eq!(ctx.render("${{ source.base_sha }}|${{ source.base_ref }}", &mut acc).unwrap(), format!("{base}|release/1.x"));
        assert!(!acc.tainted);
        // push / manual: empty
        assert_eq!(render("[${{ source.base_sha }}${{ source.base_ref }}]", &[]).0.unwrap(), "[]");
        // malformed values are dropped, never rendered
        for (sha, r) in [("$(id)", "a b"), (&base.to_uppercase()[..], "x;y"), ("abc", "")] {
            st.source = crate::plan::Source { base_sha: sha.into(), base_ref: r.into(), ..Default::default() };
            let ctx = Ctx { def: &d, state: &st, secrets: &secrets, matrix: &matrix, matrix_tainted: &mt };
            assert_eq!(ctx.render("[${{ source.base_sha }}${{ source.base_ref }}]", &mut Acc::default()).unwrap(), "[]");
        }
    }

    #[test]
    fn source_rejects_unknown_keys_and_drops_malformed_values() {
        for bad in ["${{ source }}", "${{ source.x }}", "${{ source.sha.y }}", "${{ source.url }}", "${{ source.base }}", "${{ source.changed_files }}"] {
            assert!(render(bad, &[]).0.is_err(), "{bad}");
        }
        let d = def();
        let mut st = state();
        let (secrets, matrix, mt) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        for (git_ref, sha) in [
            ("refs/tags/v1", "0123456789ABCDEF0123456789abcdef01234567"),
            ("refs/heads/", "0123456789abcdef0123456789abcdef0123456"),
            ("refs/heads/a b;rm", "0123456789abcdef0123456789abcdef012345678"),
            ("main", "$(id)"),
        ] {
            st.source = crate::plan::Source { repo: "x y".into(), git_ref: git_ref.into(), sha: sha.into(), ..Default::default() };
            let ctx = Ctx { def: &d, state: &st, secrets: &secrets, matrix: &matrix, matrix_tainted: &mt };
            let r = ctx.render("[${{ source.repo }}${{ source.ref }}${{ source.sha }}]", &mut Acc::default()).unwrap();
            assert_eq!(r, "[]", "{git_ref} {sha}");
            assert_eq!(st.source.checked().1.len(), 3);
        }
        let long = format!("refs/heads/{}", "a".repeat(201));
        assert!(crate::plan::Source { git_ref: long, ..Default::default() }.checked().0.git_ref.is_empty());
        let ok = format!("refs/heads/{}", "a/b-c.d_e".repeat(20));
        assert_eq!(crate::plan::Source { git_ref: ok.clone(), ..Default::default() }.checked().0.git_ref, ok);
    }

    #[test]
    fn matrix_output_is_a_json_array_with_null_for_missing() {
        let (r, _) = render("${{ steps.m.outputs.v }}", &[]);
        assert_eq!(r.unwrap(), r#"["1",null]"#);
    }

    #[test]
    fn secrets_are_listed_and_unknown_ones_fail() {
        let (r, acc) = render("t=${{ secrets.tok }}", &[("tok", "s3cret")]);
        assert_eq!(r.unwrap(), "t=s3cret");
        assert_eq!(acc.secrets.iter().collect::<Vec<_>>(), ["s3cret"]);
        let (r, _) = render("${{ secrets.nope }}", &[]);
        assert!(r.unwrap_err().contains("unknown secret"));
    }

    #[test]
    fn untrusted_outputs_taint() {
        let d = def();
        let mut st = state();
        st.steps[0].untrusted_outputs = true;
        let secrets = BTreeMap::new();
        let matrix = BTreeMap::new();
        let mt = BTreeSet::new();
        let ctx = Ctx { def: &d, state: &st, secrets: &secrets, matrix: &matrix, matrix_tainted: &mt };
        let mut acc = Acc::default();
        ctx.render("${{ steps.a.outputs.sha }}", &mut acc).unwrap();
        assert!(acc.tainted);
    }

    #[test]
    fn errors_not_panics() {
        for bad in ["${{ nope }}", "${{ params }}", "${{ steps.a.outputs }}", "${{ }}", "${{ params.p", "${{ params.zz }}"] {
            assert!(render(bad, &[]).0.is_err(), "{bad}");
        }
        assert!(render("${{ steps.a.outputs.missing }}", &[]).0.unwrap_err().contains("no output"));
        assert!(render("${{ steps.zz.outputs.x }}", &[]).0.unwrap_err().contains("unknown step"));
    }

    #[test]
    fn json_payload_strings_are_templated() {
        let d = def();
        let st = state();
        let secrets = BTreeMap::new();
        let matrix = BTreeMap::new();
        let mt = BTreeSet::new();
        let ctx = Ctx { def: &d, state: &st, secrets: &secrets, matrix: &matrix, matrix_tainted: &mt };
        let mut acc = Acc::default();
        let v = ctx
            .render_value(&json!({"a": "${{ params.p }}", "b": [1, "x-${{ run.number }}"], "c": {"d": true}}), &mut acc)
            .unwrap();
        assert_eq!(v, json!({"a": "pv", "b": [1, "x-7"], "c": {"d": true}}));
    }
}
