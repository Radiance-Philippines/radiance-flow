//! `test-report`: JUnit XML (one file or many; `<testsuites>` or a bare `<testsuite>`), as written by cargo-nextest,
//! vitest, PHPUnit, pytest and most other runners.
use radiance_flow_proto::v1::{QualityFinding, QualityPart, TestTotals};
use roxmltree::{Document, Node, ParsingOptions};

use super::{each_file, emit, fingerprint, one_line};
use crate::Ctx;

/// Parses XML without DTDs (no entity tricks) and with a node limit.
pub fn parse_xml(text: &str) -> Result<Document<'_>, String> {
    let opts = ParsingOptions { allow_dtd: false, nodes_limit: 4_000_000 };
    Document::parse_with_options(text, opts).map_err(|e| format!("not valid XML: {e}"))
}

fn secs_ms(s: Option<&str>) -> i64 {
    s.and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0).map_or(0, |v| (v * 1000.0).min(1e12) as i64)
}

fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

/// One report's totals and its failed tests.
pub fn parse(text: &str) -> Result<(TestTotals, Vec<QualityFinding>), String> {
    let doc = parse_xml(text)?;
    let root = doc.root_element();
    if !matches!(root.tag_name().name(), "testsuites" | "testsuite") {
        return Err("not a JUnit report (no <testsuites> or <testsuite>)".into());
    }
    let mut t = TestTotals::default();
    let mut failed = Vec::new();
    for case in root.descendants().filter(|n| n.is_element() && n.tag_name().name() == "testcase") {
        t.duration_ms += secs_ms(case.attribute("time"));
        let bad = child(case, "failure").or_else(|| child(case, "error"));
        if let Some(b) = bad {
            t.failed += 1;
            let class = case.attribute("classname").unwrap_or("");
            let name = case.attribute("name").unwrap_or("");
            let full = if class.is_empty() { name.to_owned() } else { format!("{class}::{name}") };
            let why = b.attribute("message").map(str::to_owned).or_else(|| b.text().map(str::to_owned)).unwrap_or_default();
            let path = case.attribute("file").or_else(|| b.attribute("file")).unwrap_or("").to_owned();
            let line = case.attribute("line").and_then(|l| l.trim().parse::<i64>().ok()).unwrap_or(0);
            failed.push(QualityFinding {
                kind: "test".into(),
                tool: "junit".into(),
                rule: "test-failure".into(),
                severity: "error".into(),
                path,
                line,
                message: one_line(&format!("{full}: {why}"), 500),
                fingerprint: fingerprint(&["junit", &full]),
            });
        } else if child(case, "skipped").is_some() {
            t.skipped += 1;
        } else {
            t.passed += 1;
        }
    }
    Ok((t, failed))
}

pub async fn run(ctx: &Ctx) -> Result<(), String> {
    let parsed = each_file(ctx, "files", |_, text| parse(text))?;
    let mut totals = TestTotals::default();
    let mut findings = Vec::new();
    for (t, f) in parsed {
        totals.passed += t.passed;
        totals.failed += t.failed;
        totals.skipped += t.skipped;
        totals.duration_ms += t.duration_ms;
        findings.extend(f);
    }
    let extra = [("passed", totals.passed.to_string()), ("failed", totals.failed.to_string()), ("skipped", totals.skipped.to_string())];
    emit(ctx, QualityPart { kind: "tests".into(), tool: "junit".into(), tests: Some(totals), findings, ..Default::default() }, &extra)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const NEXTEST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="4" failures="1" errors="0" time="1.5">
  <testsuite name="radiance-flow-core" tests="4" disabled="0" errors="0" failures="1">
    <testcase name="a_passes" classname="radiance-flow-core" time="0.5"/>
    <testcase name="b_passes" classname="radiance-flow-core" time="0.25"/>
    <testcase name="c_skipped" classname="radiance-flow-core" time="0"><skipped/></testcase>
    <testcase name="d_fails" classname="radiance-flow-core" file="crates/core/src/x.rs" line="42" time="0.75">
      <failure message="assertion failed: left == right">stack
trace</failure>
    </testcase>
  </testsuite>
</testsuites>"#;

    #[test]
    fn nextest_style() {
        let (t, f) = parse(NEXTEST).unwrap();
        assert_eq!((t.passed, t.failed, t.skipped, t.duration_ms), (2, 1, 1, 1500));
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].path.as_str(), f[0].line), ("crates/core/src/x.rs", 42));
        assert!(f[0].message.starts_with("radiance-flow-core::d_fails: assertion failed"));
        assert!(!f[0].message.contains('\n'));
    }

    #[test]
    fn phpunit_bare_testsuite_with_error_element() {
        let x = r#"<testsuite name="Feature" tests="2"><testcase name="t1" class="X" classname="Tests.Feature.X" file="/app/tests/X.php" line="10" time="0.01"/>
        <testcase name="t2" classname="Tests.Feature.X" time="0.02"><error type="RuntimeException">boom</error></testcase></testsuite>"#;
        let (t, f) = parse(x).unwrap();
        assert_eq!((t.passed, t.failed), (1, 1));
        assert!(f[0].message.contains("boom"));
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        assert!(parse("").is_err());
        assert!(parse("<testsuite><testcase").is_err());
        assert!(parse("<html><body/></html>").unwrap_err().contains("not a JUnit"));
        // a DTD (entity expansion) is refused
        let bomb = r#"<?xml version="1.0"?><!DOCTYPE lolz [<!ENTITY a "aaaa"><!ENTITY b "&a;&a;&a;&a;">]><testsuite>&b;</testsuite>"#;
        assert!(parse(bomb).is_err());
    }

    #[test]
    fn odd_numbers_do_not_break_it() {
        let x = r#"<testsuite><testcase name="a" time="-5"/><testcase name="b" time="nan"/><testcase name="c" time="1e999"/></testsuite>"#;
        let (t, _) = parse(x).unwrap();
        assert_eq!(t.passed, 3);
        assert!(t.duration_ms >= 0);
    }
}
