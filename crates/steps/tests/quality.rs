#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The code quality steps end to end: files in, the `flow.quality` output out. Real-looking reports of every format,
//! malformed and oversized ones, the scanners replaced by small scripts, diff coverage against a mock GitHub.
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use axum::Router;
use axum::http::Uri;
use axum::response::IntoResponse;
use radiance_flow_proto::quality_wire;
use radiance_flow_proto::v1::QualityPart;
use radiance_flow_steps::{Ctx, run};

fn ctx(dir: &Path, vars: &[(&str, &str)]) -> Ctx {
    let mut m: HashMap<String, String> = vars.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    m.insert("FLOW_OUTPUT".into(), dir.join("flow-output").to_string_lossy().into_owned());
    Ctx { vars: m, cwd: dir.to_path_buf(), poll_interval: Duration::from_millis(10) }
}

fn report(dir: &Path) -> (QualityPart, HashMap<String, String>) {
    let text = std::fs::read_to_string(dir.join("flow-output")).unwrap();
    let o: HashMap<String, String> = text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
    (quality_wire::decode(&o["flow.quality"]).unwrap(), o)
}

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn script(dir: &Path, name: &str, body: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.display().to_string()
}

const JUNIT_A: &str = r#"<testsuites><testsuite name="a" tests="2"><testcase classname="x" name="ok" time="0.1"/><testcase classname="x" name="bad" file="src/x.rs" line="3"><failure message="boom"/></testcase></testsuite></testsuites>"#;
const JUNIT_B: &str = r#"<testsuite name="b"><testcase name="s"><skipped/></testcase><testcase name="p"/></testsuite>"#;

#[tokio::test]
async fn test_report_adds_up_many_files() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "reports/a.xml", JUNIT_A);
    write(d.path(), "reports/b.xml", JUNIT_B);
    run(&ctx(d.path(), &[("FLOW_WITH_FILES", "reports/*.xml")]), "test-report").await.unwrap();
    let (p, o) = report(d.path());
    let t = p.tests.unwrap();
    assert_eq!((t.passed, t.failed, t.skipped), (2, 1, 1));
    assert_eq!(p.findings.len(), 1);
    assert_eq!((o["passed"].as_str(), o["failed"].as_str()), ("2", "1"));
}

#[tokio::test]
async fn bad_inputs_are_plain_errors() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "bad.xml", "<oops");
    write(d.path(), "other.xml", "<html/>");
    for (step, vars, want) in [
        ("test-report", vec![], "missing input 'files'"),
        ("test-report", vec![("FLOW_WITH_FILES", "nothing/*.xml")], "no file matches"),
        ("test-report", vec![("FLOW_WITH_FILES", "bad.xml")], "bad.xml: not valid XML"),
        ("test-report", vec![("FLOW_WITH_FILES", "other.xml")], "not a JUnit report"),
        ("test-report", vec![("FLOW_WITH_FILES", "../etc/passwd")], "inside the working directory"),
        ("coverage", vec![("FLOW_WITH_FILES", "bad.xml")], "bad.xml"),
        ("coverage", vec![("FLOW_WITH_FILES", "bad.xml"), ("FLOW_WITH_FORMAT", "zip")], "unknown coverage format"),
        ("sast", vec![("FLOW_WITH_SARIF", "bad.xml")], "not valid JSON"),
        ("sast", vec![("FLOW_WITH_KIND", "weird")], "kind must be"),
        ("sast", vec![("FLOW_WITH_KIND", "lint")], "only imports a SARIF"),
        ("scan-deps", vec![], "no lockfile found"),
        ("scan-secrets", vec![("FLOW_WITH_MODE", "x")], "mode must be"),
        ("scan-secrets", vec![("FLOW_WITH_PATH", "/etc")], "relative"),
        ("scan-secrets", vec![("FLOW_WITH_BIN", "/nonexistent/gitleaks")], "cannot start gitleaks"),
    ] {
        let err = run(&ctx(d.path(), &vars), step).await.unwrap_err();
        assert!(err.contains(want), "{step}: {err}");
        assert!(!err.contains('\n'), "{err}");
    }
    assert!(!d.path().join("flow-output").exists());
}

#[tokio::test]
async fn an_oversized_report_is_refused_before_it_is_read() {
    let d = tempfile::tempdir().unwrap();
    let f = std::fs::File::create(d.path().join("big.xml")).unwrap();
    f.set_len(20 * 1024 * 1024 + 1).unwrap();
    let err = run(&ctx(d.path(), &[("FLOW_WITH_FILES", "big.xml")]), "test-report").await.unwrap_err();
    assert!(err.contains("over 20 MB"), "{err}");
}

#[tokio::test]
async fn a_huge_findings_report_is_capped_and_still_fits() {
    let d = tempfile::tempdir().unwrap();
    // 12 000 results: over the 10 000 cap
    let results: Vec<String> = (0..12_000)
        .map(|i| format!(r#"{{"ruleId":"r{}","level":"note","message":{{"text":"finding {i}"}},"locations":[{{"physicalLocation":{{"artifactLocation":{{"uri":"src/f{i}.php"}},"region":{{"startLine":{}}}}}}}]}}"#, i % 50, i % 900 + 1))
        .collect();
    write(d.path(), "out.sarif", &format!(r#"{{"runs":[{{"tool":{{"driver":{{"name":"phpstan"}}}},"results":[{}]}}]}}"#, results.join(",")));
    run(&ctx(d.path(), &[("FLOW_WITH_SARIF", "out.sarif"), ("FLOW_WITH_KIND", "lint")]), "sast").await.unwrap();
    let (p, o) = report(d.path());
    assert_eq!(p.kind, "lint");
    assert_eq!(p.findings.len() as i64 + p.findings_dropped, 12_000);
    assert!(p.findings_dropped >= 2000);
    assert!(o["flow.quality"].len() <= quality_wire::ENCODED_MAX);
}

const LCOV: &str = "SF:src/a.rs\nDA:1,1\nDA:2,0\nDA:3,1\nend_of_record\nSF:src/b.rs\nDA:1,0\nend_of_record\n";

#[tokio::test]
async fn coverage_reads_every_format() {
    let d = tempfile::tempdir().unwrap();
    let cwd = d.path().display().to_string();
    write(d.path(), "lcov.info", &LCOV.replace("src/", &format!("{cwd}/src/")));
    write(d.path(), "cobertura.xml", r#"<coverage><packages><package><classes><class filename="src/a.ts"><lines><line number="1" hits="1"/><line number="2" hits="0"/></lines></class></classes></package></packages></coverage>"#);
    write(d.path(), "clover.xml", &format!(r#"<coverage generated="1"><project><file name="{cwd}/app/U.php"><line num="1" type="stmt" count="1"/><line num="2" type="stmt" count="0"/><line num="3" type="cond" truecount="1" falsecount="1"/></file></project></coverage>"#));
    write(d.path(), "llvm.json", r#"{"data":[{"files":[{"filename":"src/l.rs","segments":[],"summary":{"lines":{"count":10,"covered":9},"branches":{"count":0,"covered":0}}}]}],"type":"llvm.coverage.json.export"}"#);
    for (file, fmt, total, hit, tool) in [("lcov.info", "auto", 4, 2, "lcov"), ("cobertura.xml", "auto", 2, 1, "cobertura"), ("clover.xml", "auto", 3, 2, "clover"), ("llvm.json", "llvm-cov", 10, 9, "llvm-cov")] {
        let c = ctx(d.path(), &[("FLOW_WITH_FILES", file), ("FLOW_WITH_FORMAT", fmt)]);
        let _ = std::fs::remove_file(d.path().join("flow-output"));
        run(&c, "coverage").await.unwrap();
        let (p, o) = report(d.path());
        let c = p.coverage.unwrap();
        assert_eq!((c.lines_total, c.lines_hit, p.tool.as_str()), (total, hit, tool), "{file}");
        assert!(!c.has_diff);
        assert!(!o["lines_pct"].is_empty());
        if file == "lcov.info" {
            // workspace paths are made relative
            assert_eq!(p.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>().len(), 2);
            assert!(p.files.iter().all(|f| f.path.starts_with("src/")), "{:?}", p.files);
        }
    }
}

async fn github() -> u16 {
    async fn files(uri: Uri) -> impl IntoResponse {
        assert!(uri.path().ends_with("/repos/Acme/app/pulls/7/files"), "{uri}");
        // src/a.rs lines 2 and 3 are new (2 uncovered, 3 covered); README has a patch with no code
        let patch = "@@ -1,1 +1,3 @@\n a\n+b\n+c";
        axum::Json(serde_json::json!([
            {"filename": "src/a.rs", "status": "modified", "patch": patch},
            {"filename": "README.md", "status": "modified", "patch": "@@ -1 +1,2 @@\n x\n+y"},
            {"filename": "logo.png", "status": "added"}
        ]))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, Router::new().fallback(files)).await.unwrap() });
    port
}

#[tokio::test]
async fn diff_coverage_uses_the_changed_lines_of_the_pull_request() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "lcov.info", LCOV);
    let api = format!("http://127.0.0.1:{}", github().await);
    let c = ctx(d.path(), &[("FLOW_WITH_FILES", "lcov.info"), ("FLOW_WITH_REPO", "Acme/app"), ("FLOW_WITH_REF", "refs/pull/7/head"), ("GITHUB_TOKEN", "ghs_test"), ("FLOW_GITHUB_API", &api)]);
    run(&c, "coverage").await.unwrap();
    let (p, o) = report(d.path());
    let cov = p.coverage.unwrap();
    assert!(cov.has_diff);
    assert_eq!((cov.diff_total, cov.diff_hit), (2, 1));
    assert_eq!(o["diff_lines"], "2");
    // not a pull request: no diff and no GitHub call
    let _ = std::fs::remove_file(d.path().join("flow-output"));
    run(&ctx(d.path(), &[("FLOW_WITH_FILES", "lcov.info"), ("FLOW_WITH_REF", "refs/heads/main")]), "coverage").await.unwrap();
    assert!(!report(d.path()).0.coverage.unwrap().has_diff);
    // GitHub unreachable: the totals still come, without the diff
    let _ = std::fs::remove_file(d.path().join("flow-output"));
    let c = ctx(d.path(), &[("FLOW_WITH_FILES", "lcov.info"), ("FLOW_WITH_REPO", "Acme/app"), ("FLOW_WITH_PR", "7"), ("GITHUB_TOKEN", "t"), ("FLOW_GITHUB_API", "http://127.0.0.1:1")]);
    run(&c, "coverage").await.unwrap();
    let cov = report(d.path()).0.coverage.unwrap();
    assert!(!cov.has_diff);
    assert_eq!(cov.lines_total, 4);
}

#[tokio::test]
async fn diff_min_fails_a_pull_request_below_it_but_never_gates_main() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "lcov.info", LCOV);
    let api = format!("http://127.0.0.1:{}", github().await);
    let pr = |min: &str| {
        ctx(
            d.path(),
            &[("FLOW_WITH_FILES", "lcov.info"), ("FLOW_WITH_REPO", "Acme/app"), ("FLOW_WITH_REF", "refs/pull/7/head"), ("FLOW_WITH_DIFF_MIN", min), ("GITHUB_TOKEN", "ghs_test"), ("FLOW_GITHUB_API", &api)],
        )
    };
    // 1 of the 2 changed lines is covered: 50%
    let err = run(&pr("80"), "coverage").await.unwrap_err();
    assert!(err.contains("diff coverage 50.0%") && err.contains("below the minimum 80%"), "{err}");
    // the result is still reported before the step fails
    assert_eq!(report(d.path()).0.coverage.unwrap().diff_total, 2);
    run(&pr("50"), "coverage").await.unwrap();
    assert!(run(&pr("eighty"), "coverage").await.unwrap_err().contains("must be a number"));
    // main: no pull request, nothing to gate, lines_pct still reported
    let _ = std::fs::remove_file(d.path().join("flow-output"));
    run(&ctx(d.path(), &[("FLOW_WITH_FILES", "lcov.info"), ("FLOW_WITH_REF", "refs/heads/main"), ("FLOW_WITH_DIFF_MIN", "80")]), "coverage").await.unwrap();
    assert!(!report(d.path()).1["lines_pct"].is_empty());
    // a diff that cannot be read fails the gate
    let _ = std::fs::remove_file(d.path().join("flow-output"));
    let c = ctx(d.path(), &[("FLOW_WITH_FILES", "lcov.info"), ("FLOW_WITH_REPO", "Acme/app"), ("FLOW_WITH_PR", "7"), ("FLOW_WITH_DIFF_MIN", "80"), ("GITHUB_TOKEN", "t"), ("FLOW_GITHUB_API", "http://127.0.0.1:1")]);
    assert!(run(&c, "coverage").await.unwrap_err().contains("cannot be checked"));
}

#[tokio::test]
async fn scan_secrets_runs_gitleaks_and_keeps_no_secret() {
    let d = tempfile::tempdir().unwrap();
    let bin = script(
        d.path(),
        "fake-gitleaks",
        r#"[ "$1" = "dir" ] || exit 2
while [ $# -gt 0 ]; do case "$1" in --report-path) out="$2";; --redact) red=1;; esac; shift; done
[ -n "$red" ] || exit 3
printf '[{"RuleID":"github-pat","Description":"GitHub PAT","StartLine":4,"File":"src/c.rs","Secret":"ghp_SUPERSECRETVALUE","Match":"token = ghp_SUPERSECRETVALUE","Fingerprint":"src/c.rs:github-pat:4"}]' > "$out""#,
    );
    run(&ctx(d.path(), &[("FLOW_WITH_BIN", &bin)]), "scan-secrets").await.unwrap();
    let text = std::fs::read_to_string(d.path().join("flow-output")).unwrap();
    let (p, _) = report(d.path());
    assert_eq!((p.kind.as_str(), p.tool.as_str(), p.findings.len()), ("security", "gitleaks", 1));
    assert_eq!((p.findings[0].path.as_str(), p.findings[0].line, p.findings[0].severity.as_str()), ("src/c.rs", 4, "high"));
    assert!(!text.contains("SUPERSECRET") && !serde_json::to_string(&p).unwrap().contains("SUPERSECRET"));
    // the scratch report is gone
    assert!(std::fs::read_dir(d.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".flow-quality")));
    // a scanner that fails is an error with its own words
    let fail = script(d.path(), "fail", "echo 'config is broken' >&2; exit 5");
    let err = run(&ctx(d.path(), &[("FLOW_WITH_BIN", &fail)]), "scan-secrets").await.unwrap_err();
    assert!(err.contains("gitleaks exited with 5: config is broken"), "{err}");
}

#[tokio::test]
async fn scan_deps_runs_osv_scanner_over_the_lockfiles_that_exist() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "Cargo.lock", "# lock");
    write(d.path(), "composer.lock", "{}");
    let bin = script(
        d.path(),
        "fake-osv",
        r#"echo "$@" > args.txt
while [ $# -gt 0 ]; do [ "$1" = "--output-file" ] && out="$2"; shift; done
printf '{"results":[{"source":{"path":"Cargo.lock"},"packages":[{"package":{"name":"regex","version":"1.5.1","ecosystem":"crates.io"},"vulnerabilities":[{"id":"RUSTSEC-2022-0013","summary":"DoS"}],"groups":[{"ids":["RUSTSEC-2022-0013"],"max_severity":"7.5"}]}]}]}' > "$out"
exit 1"#,
    );
    run(&ctx(d.path(), &[("FLOW_WITH_BIN", &bin)]), "scan-deps").await.unwrap();
    let (p, o) = report(d.path());
    assert_eq!(p.findings.len(), 1);
    assert_eq!((p.findings[0].severity.as_str(), p.findings[0].path.as_str()), ("high", "Cargo.lock"));
    assert_eq!(o["lockfiles"], "2");
    let args = std::fs::read_to_string(d.path().join("args.txt")).unwrap();
    assert!(args.starts_with("scan source --format json --output-file "), "{args}");
    assert!(args.contains("--lockfile Cargo.lock") && args.contains("--lockfile composer.lock") && !args.contains("package-lock"), "{args}");
    // exit 128 (no packages) is an error
    let none = script(d.path(), "none", "exit 128");
    assert!(run(&ctx(d.path(), &[("FLOW_WITH_BIN", &none)]), "scan-deps").await.unwrap_err().contains("exited with 128"));
}

#[tokio::test]
async fn sast_runs_opengrep_or_imports_sarif() {
    let d = tempfile::tempdir().unwrap();
    let bin = script(
        d.path(),
        "fake-opengrep",
        r#"[ "$1" = "scan" ] || exit 2
for a in "$@"; do case "$a" in --sarif-output=*) out="${a#--sarif-output=}";; esac; done
printf '{"runs":[{"tool":{"driver":{"name":"opengrep","rules":[{"id":"php.eval","properties":{"security-severity":"9.0"}}]}},"results":[{"ruleId":"php.eval","level":"error","message":{"text":"eval()"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"app/x.php"},"region":{"startLine":9}}}]}]}]}' > "$out""#,
    );
    run(&ctx(d.path(), &[("FLOW_WITH_BIN", &bin), ("FLOW_WITH_CONFIG", "rules")]), "sast").await.unwrap();
    let (p, _) = report(d.path());
    assert_eq!((p.kind.as_str(), p.tool.as_str(), p.findings[0].severity.as_str()), ("security", "opengrep", "critical"));
    // clippy / phpstan as SARIF, imported as lint
    let _ = std::fs::remove_file(d.path().join("flow-output"));
    write(d.path(), "phpstan.sarif", r#"{"runs":[{"tool":{"driver":{"name":"PHPStan"}},"results":[{"ruleId":"x","level":"error","message":{"text":"bad"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"app/y.php"},"region":{"startLine":2}}}]},{"ruleId":"y","level":"warning","message":{"text":"meh"}}]}]}"#);
    run(&ctx(d.path(), &[("FLOW_WITH_SARIF", "phpstan.sarif"), ("FLOW_WITH_KIND", "lint")]), "sast").await.unwrap();
    let (p, _) = report(d.path());
    assert_eq!((p.kind.as_str(), p.tool.as_str(), p.findings.len()), ("lint", "PHPStan", 2));
    // both ways at once is refused
    assert!(run(&ctx(d.path(), &[("FLOW_WITH_SARIF", "phpstan.sarif"), ("FLOW_WITH_CONFIG", "r")]), "sast").await.is_err());
}
