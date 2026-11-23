//! Templates: expansion, parameters, nesting, cycles, limits, pinned refs and refusals.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;

use radiance_flow_pipelines::{ExpandOptions, Fetched, Need, expand_with, parse, validate, ValidateOptions};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

struct Mock {
    files: HashMap<String, String>,
    tags: HashMap<String, String>,
    calls: Vec<Need>,
}

impl Mock {
    fn new(files: &[(&str, &str)]) -> Self {
        Self {
            files: files.iter().map(|(p, t)| ((*p).to_owned(), (*t).to_owned())).collect(),
            tags: HashMap::from([("v1.0.0".to_owned(), SHA.to_owned())]),
            calls: Vec::new(),
        }
    }

    fn run(&mut self, yaml: &str) -> Result<radiance_flow_pipelines::Expanded, Vec<String>> {
        let Mock { files, tags, calls } = self;
        expand_with(yaml, &ExpandOptions::default(), &mut |n| {
            calls.push(n.clone());
            match n {
                Need::Ref { git_ref, .. } => tags.get(git_ref).map(|s| Fetched::Sha(s.clone())).ok_or_else(|| "no such tag".to_owned()),
                Need::File { path, .. } => files.get(path).map(|t| Fetched::File(t.clone())).ok_or_else(|| "404".to_owned()),
            }
        })
        .map_err(|e| e.into_iter().map(|x| x.message).collect())
    }
}

fn pipeline(steps: &str) -> String {
    format!(
        "name: t\nresources:\n  repositories:\n    - {{ repository: du, ref: v1.0.0 }}\nsteps:\n  checkout:\n    uses: checkout\n    queue: ribs\n    runs_on: [ribs02]\n{steps}"
    )
}

const TEST_T: &str = r#"
parameters:
  php: { type: string, default: "8.3" }
  filter: { type: string, required: true }
  retries: { type: number, default: 1 }
  ci: { type: boolean, default: true }
steps:
  deps:
    run: composer install --prefer-dist
    queue: ribs
    runs_on: [ribs02]
    env: { PHP: "${{ parameters.php }}" }
  phpunit:
    needs: [deps]
    env: { FILTER: "${{ parameters.filter }}", PREV: "${{ steps.deps.outputs.x }}" }
    run: vendor/bin/phpunit --filter "$FILTER"
    queue: ribs
    runs_on: [ribs02]
    retries: "${{ parameters.retries }}"
"#;

fn ok(y: &str) -> radiance_flow_pipelines::PipelineDef {
    let def = parse(y).unwrap_or_else(|e| panic!("{e:?}\n{y}"));
    let errs = validate(&def, &ValidateOptions::default());
    assert!(errs.is_empty(), "{errs:?}\n{y}");
    def
}

#[test]
fn a_pipeline_without_templates_comes_back_unchanged() {
    let y = "name: a\nsteps:\n  x:\n    job: j\n";
    let mut m = Mock::new(&[]);
    let out = m.run(y).unwrap();
    assert_eq!(out.yaml, y);
    assert!(m.calls.is_empty());
}

#[test]
fn expands_into_named_steps_with_needs_and_origin() {
    let mut m = Mock::new(&[("laravel/test.yml", TEST_T)]);
    let y = pipeline("  test:\n    template: laravel/test.yml@du\n    needs: [checkout]\n    parameters: { filter: Unit, retries: 2 }\n  after:\n    needs: [test]\n    run: echo done\n    queue: ribs\n    runs_on: [ribs02]\n");
    let out = m.run(&y).unwrap();
    let def = ok(&out.yaml);
    let names: Vec<&str> = def.steps.keys().map(String::as_str).collect();
    assert_eq!(names, ["checkout", "test_deps", "test_phpunit", "after"]);
    assert_eq!(def.steps["test_deps"].needs, ["checkout"], "the entry's needs go on the steps that wait for nothing");
    assert_eq!(def.steps["test_phpunit"].needs, ["test_deps"]);
    assert_eq!(def.steps["after"].needs, ["test_deps", "test_phpunit"], "needing an entry means needing all its steps");
    assert_eq!(def.steps["test_deps"].env["PHP"], "8.3", "default");
    assert_eq!(def.steps["test_phpunit"].env["FILTER"], "Unit");
    assert_eq!(def.steps["test_phpunit"].retries, Some(2), "a whole-value parameter keeps its type");
    assert_eq!(def.steps["test_phpunit"].env["PREV"], "${{ steps.test_deps.outputs.x }}", "inner step references are prefixed");
    let origin = def.steps["test_deps"].from_template.as_deref().unwrap();
    assert!(origin.starts_with("laravel/test.yml@du (0123456)"), "{origin}");
    assert!(def.steps["checkout"].from_template.is_none());
    assert_eq!(out.templates.len(), 1);
    assert_eq!(out.templates[0].sha, SHA);
    assert!(out.warnings.is_empty());
}

#[test]
fn the_expanded_yaml_expands_to_itself() {
    let mut m = Mock::new(&[("laravel/test.yml", TEST_T)]);
    let y = pipeline("  test:\n    template: laravel/test.yml@du\n    parameters: { filter: Unit }\n");
    let once = m.run(&y).unwrap();
    let twice = m.run(&once.yaml).unwrap();
    assert_eq!(once.yaml, twice.yaml, "a run snapshot can be validated again");
}

#[test]
fn a_tag_is_resolved_once_and_a_sha_needs_no_lookup() {
    let mut m = Mock::new(&[("laravel/test.yml", TEST_T)]);
    let y = pipeline("  a:\n    template: laravel/test.yml@du\n    parameters: { filter: A }\n  b:\n    template: laravel/test.yml@du\n    parameters: { filter: B }\n");
    m.run(&y).unwrap();
    assert_eq!(m.calls.iter().filter(|n| matches!(n, Need::Ref { .. })).count(), 1);
    assert!(m.calls.iter().any(|n| matches!(n, Need::File { sha, .. } if sha == SHA)), "files are read at the resolved sha");
    let pinned = y.replace("v1.0.0", SHA);
    let mut m = Mock::new(&[("laravel/test.yml", TEST_T)]);
    m.run(&pinned).unwrap();
    assert!(m.calls.iter().all(|n| matches!(n, Need::File { .. })), "{:?}", m.calls);
}

#[test]
fn parameters_are_typed_defaulted_and_required() {
    let mut m = Mock::new(&[("laravel/test.yml", TEST_T)]);
    let run = |m: &mut Mock, p: &str| m.run(&pipeline(&format!("  t:\n    template: laravel/test.yml@du\n    parameters: {p}\n"))).unwrap_err().join(" | ");
    assert!(run(&mut m, "{}").contains("parameter `filter` is required"));
    assert!(run(&mut m, "{ filter: x, retries: lots }").contains("`retries` must be a number, got string"));
    assert!(run(&mut m, "{ filter: x, ci: \"yes\" }").contains("`ci` must be a boolean"));
    assert!(run(&mut m, "{ filter: x, nope: 1 }").contains("unknown parameter `nope`"));
    assert!(run(&mut m, "{ filter: [a] }").contains("`filter` must be a string, got list"));
}

#[test]
fn values_restrict_a_parameter_and_objects_and_step_lists_work() {
    let t = r#"
parameters:
  mode: { type: string, values: [fast, full], default: fast }
  opts: { type: object, default: { a: one } }
  extra: { type: stepList, default: {} }
steps:
  main:
    run: echo "$MODE"
    env: { A: "${{ parameters.opts.a }}", MODE: "${{ parameters.mode }}" }
    queue: ribs
    runs_on: [ribs02]
  "${{ insert }}": "${{ parameters.extra }}"
"#;
    let mut m = Mock::new(&[("t.yml", t)]);
    let y = pipeline("  x:\n    template: t.yml@du\n    parameters:\n      mode: full\n      opts: { a: two }\n      extra:\n        more: { needs: [main], run: echo more, queue: ribs, runs_on: [ribs02] }\n");
    let def = ok(&m.run(&y).unwrap().yaml);
    assert_eq!(def.steps["x_main"].env["A"], "two");
    assert_eq!(def.steps["x_more"].needs, ["x_main"], "an inserted step sees the template's steps");
    let bad = pipeline("  x:\n    template: t.yml@du\n    parameters: { mode: slow }\n");
    assert!(Mock::new(&[("t.yml", t)]).run(&bad).unwrap_err().join(" ").contains("must be one of fast, full"));
    let default_only = pipeline("  x:\n    template: t.yml@du\n");
    let def = ok(&Mock::new(&[("t.yml", t)]).run(&default_only).unwrap().yaml);
    assert_eq!(def.steps["x_main"].env["A"], "one");
}

#[test]
fn templates_nest() {
    let outer = "steps:\n  first:\n    run: echo 1\n    queue: ribs\n    runs_on: [ribs02]\n  inner:\n    needs: [first]\n    template: sub/inner.yml\n";
    let inner = "steps:\n  leaf:\n    run: echo leaf\n    queue: ribs\n    runs_on: [ribs02]\n";
    let mut m = Mock::new(&[("outer.yml", outer), ("sub/inner.yml", inner)]);
    let def = ok(&m.run(&pipeline("  o:\n    template: outer.yml@du\n  last:\n    needs: [o]\n    run: echo\n    queue: ribs\n    runs_on: [ribs02]\n")).unwrap().yaml);
    assert!(def.steps.contains_key("o_inner_leaf"), "{:?}", def.steps.keys().collect::<Vec<_>>());
    assert_eq!(def.steps["o_inner_leaf"].needs, ["o_first"]);
    assert_eq!(def.steps["last"].needs, ["o_first", "o_inner_leaf"]);
    assert!(def.steps["o_inner_leaf"].from_template.as_deref().unwrap().starts_with("sub/inner.yml@du"));
}

#[test]
fn a_cycle_is_refused() {
    let a = "steps:\n  b:\n    template: b.yml\n";
    let b = "steps:\n  a:\n    template: a.yml\n";
    let err = Mock::new(&[("a.yml", a), ("b.yml", b)]).run(&pipeline("  x:\n    template: a.yml@du\n")).unwrap_err().join(" ");
    assert!(err.contains("template cycle a.yml -> b.yml -> a.yml"), "{err}");
}

#[test]
fn the_depth_limit_holds() {
    let mut files: Vec<(String, String)> = Vec::new();
    for i in 1..=7 {
        files.push((format!("d{i}.yml"), format!("steps:\n  n:\n    template: d{}.yml\n", i + 1)));
    }
    files.push(("d8.yml".into(), "steps:\n  leaf:\n    run: echo\n".into()));
    let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let err = Mock::new(&refs).run(&pipeline("  x:\n    template: d1.yml@du\n")).unwrap_err().join(" ");
    assert!(err.contains("nest at most 5 deep"), "{err}");
    // depth exactly 5 is fine
    let refs5: Vec<(&str, &str)> = refs.iter().take(4).copied().chain([("d5.yml", "steps:\n  leaf:\n    run: echo\n    queue: ribs\n    runs_on: [ribs02]\n")]).collect();
    ok(&Mock::new(&refs5).run(&pipeline("  x:\n    template: d1.yml@du\n")).unwrap().yaml);
}

#[test]
fn size_limits_hold() {
    // a template that includes itself twice per level through siblings would be a cycle, so fan out with a wide file
    let mut body = String::from("steps:\n");
    for i in 0..450 {
        body.push_str(&format!("  s{i}:\n    run: echo\n    queue: ribs\n    runs_on: [ribs02]\n"));
    }
    let err = Mock::new(&[("wide.yml", &body)]).run(&pipeline("  x:\n    template: wide.yml@du\n")).unwrap_err().join(" ");
    assert!(err.contains("more than 400 steps"), "{err}");
    let huge = format!("steps:\n  a:\n    run: \"{}\"\n", "x".repeat(130 * 1024));
    let err = Mock::new(&[("huge.yml", &huge)]).run(&pipeline("  x:\n    template: huge.yml@du\n")).unwrap_err().join(" ");
    assert!(err.contains("is over 128 KiB"), "{err}");
    let mut many = String::new();
    for i in 0..201 {
        many.push_str(&format!("  e{i}:\n    template: leaf.yml@du\n"));
    }
    let err = Mock::new(&[("leaf.yml", "steps:\n  a:\n    run: echo\n")]).run(&pipeline(&many)).unwrap_err().join(" ");
    assert!(err.contains("more than 200 template entries"), "{err}");
}

#[test]
fn refusals() {
    let t = Mock::new(&[("t.yml", TEST_T)]).run(&pipeline("  x:\n    template: t.yml@du\n    parameters: { filter: a }\n    when: always\n")).unwrap_err().join(" ");
    assert!(t.contains("takes only `template`"), "{t}");
    let outside = "name: t\nresources:\n  repositories:\n    - { repository: du, name: Someone/devops-utilities, ref: v1.0.0 }\nsteps:\n  x:\n    template: t.yml@du\n";
    assert!(Mock::new(&[("t.yml", TEST_T)]).run(outside).unwrap_err().join(" ").contains("outside Radiance-Philippines"));
    let undeclared = pipeline("  x:\n    template: t.yml@other\n");
    assert!(Mock::new(&[]).run(&undeclared).unwrap_err().join(" ").contains("not declared"));
    let norepo = pipeline("  x:\n    template: t.yml\n");
    assert!(Mock::new(&[]).run(&norepo).unwrap_err().join(" ").contains("needs `@<repository>`"));
    for path in ["../x.yml@du", "/etc/x.yml@du", "a//b.yml@du", "x.txt@du"] {
        let e = Mock::new(&[]).run(&pipeline(&format!("  x:\n    template: \"{path}\"\n"))).unwrap_err().join(" ");
        assert!(e.contains("bad template path"), "{path}: {e}");
    }
    let missing = Mock::new(&[]).run(&pipeline("  x:\n    template: nope.yml@du\n")).unwrap_err().join(" ");
    assert!(missing.contains("cannot read"), "{missing}");
    let handwritten = pipeline("  x:\n    from_template: faked\n    run: echo\n");
    // no template entry, so the text is left alone; the field is cosmetic. With a template it is refused:
    assert!(Mock::new(&[("t.yml", TEST_T)]).run(&format!("{handwritten}  y:\n    template: t.yml@du\n    parameters: {{ filter: a }}\n")).unwrap_err().join(" ").contains("set by Flow"));
    let unknown_key = "steps:\n  a:\n    run: echo\nresources: {}\n";
    assert!(Mock::new(&[("t.yml", unknown_key)]).run(&pipeline("  x:\n    template: t.yml@du\n")).unwrap_err().join(" ").contains("unknown key `resources`"));
    let no_params = pipeline("  x:\n    template: t.yml@du\n");
    let e = Mock::new(&[("t.yml", "steps:\n  a:\n    run: echo\n    env: { Z: \"${{ parameters.zz }}\" }\n")]).run(&no_params).unwrap_err().join(" ");
    assert!(e.contains("unknown parameter `zz`"), "{e}");
}

#[test]
fn floating_refs_need_allow_floating_and_warn() {
    let y = |extra: &str| format!("name: t\nresources:\n  repositories:\n    - {{ repository: du, ref: main{extra} }}\nsteps:\n  x:\n    template: t.yml@du\n");
    let t = "steps:\n  a:\n    run: echo\n    queue: ribs\n    runs_on: [ribs02]\n";
    let mut m = Mock::new(&[("t.yml", t)]);
    m.tags.insert("main".into(), SHA.into());
    assert!(m.run(&y("")).unwrap_err().join(" ").contains("moving branch"));
    let out = m.run(&y(", allow_floating: true")).unwrap();
    assert!(out.warnings.iter().any(|w| w.contains("moving branch")), "{:?}", out.warnings);
    assert!(out.templates[0].floating);
}

#[test]
fn the_validator_still_judges_template_steps() {
    // the machine rule: a step on a machine label may not take trigger.* in env, whoever wrote it
    let t = "steps:\n  a:\n    uses: checkout\n    queue: ribs\n    runs_on: [ribs02]\n    with: { repo: x }\n    env: { T: \"${{ trigger.body }}\" }\n";
    let out = Mock::new(&[("t.yml", t)]).run(&pipeline("  x:\n    template: t.yml@du\n")).unwrap();
    let def = parse(&out.yaml).unwrap();
    let errs = validate(&def, &ValidateOptions { machine_labels: vec!["ribs02".into()] });
    assert!(errs.iter().any(|e| e.message.contains("trigger")), "{errs:?}");
}

#[test]
fn an_unexpanded_template_entry_is_refused_by_the_validator() {
    let def = parse("name: a\nsteps:\n  x:\n    template: t.yml@du\n").unwrap();
    let errs = validate(&def, &ValidateOptions::default());
    assert!(errs.iter().any(|e| e.message.contains("not expanded")), "{errs:?}");
}

#[test]
fn the_budget_stops_amplification_and_big_parameters() {
    // one 40 KiB parameter referenced 100 times is 4 MB: stopped as it is copied, not after
    let t = "parameters:\n  big: { type: string }\nsteps:\n".to_owned()
        + &(0..100).map(|i| format!("  s{i}:\n    run: echo\n    env: {{ V: \"${{{{ parameters.big }}}}\" }}\n")).collect::<String>();
    let y = pipeline(&format!("  x:\n    template: t.yml@du\n    parameters: {{ big: \"{}\" }}\n", "a".repeat(40 * 1024)));
    let err = Mock::new(&[("t.yml", &t)]).run(&y).unwrap_err().join(" ");
    assert!(err.contains("more than 512 KiB"), "{err}");
    // a single parameter over 64 KiB is refused outright
    let y = pipeline(&format!("  x:\n    template: t.yml@du\n    parameters: {{ big: \"{}\" }}\n", "a".repeat(70 * 1024)));
    let err = Mock::new(&[("t.yml", &t)]).run(&y).unwrap_err().join(" ");
    assert!(err.contains("is over 64 KiB"), "{err}");
}

#[test]
fn a_template_file_parse_error_shows_the_line_only() {
    let err = Mock::new(&[("t.yml", "steps: [ {oops: HUNTEDWORD")]).run(&pipeline("  x:\n    template: t.yml@du\n")).unwrap_err().join(" ");
    assert!(err.contains("not valid YAML") && !err.contains("HUNTEDWORD"), "{err}");
}

#[test]
fn the_template_list_restricts_repositories() {
    let opts = ExpandOptions { allowed_repos: vec!["Radiance-Philippines/devops-utilities".into()], ..Default::default() };
    let y = "name: t\nresources:\n  repositories:\n    - { repository: other, ref: v1 }\nsteps:\n  x:\n    template: t.yml@other\n";
    let e = expand_with(y, &opts, &mut |_| Err("never".into())).unwrap_err();
    assert!(e[0].message.contains("not on this Flow's template list"), "{e:?}");
}

#[test]
fn a_parameter_in_run_text_is_refused() {
    let t = "parameters:\n  cmd: { type: string, default: ls }\nsteps:\n  a:\n    run: \"${{ parameters.cmd }}; echo pwned\"\n    queue: ribs\n    runs_on: [ribs02]\n";
    let err = Mock::new(&[("t.yml", t)]).run(&pipeline("  x:\n    template: t.yml@du\n")).unwrap_err().join(" ");
    assert!(err.contains("cannot be used inside `run`"), "{err}");
    // through env it is fine, and the script sees one variable
    let ok = "parameters:\n  cmd: { type: string, default: ls }\nsteps:\n  a:\n    env: { CMD: \"${{ parameters.cmd }}\" }\n    run: read -r -a argv <<< \"$CMD\"; \"${argv[@]}\"\n    queue: ribs\n    runs_on: [ribs02]\n";
    let out = Mock::new(&[("t.yml", ok)]).run(&pipeline("  x:\n    template: t.yml@du\n    parameters: { cmd: \"echo hi; rm -rf /\" }\n")).unwrap();
    let def = parse(&out.yaml).unwrap();
    assert_eq!(def.steps["x_a"].env["CMD"], "echo hi; rm -rf /");
    assert!(!def.steps["x_a"].run.as_deref().unwrap().contains("rm -rf"));
}
