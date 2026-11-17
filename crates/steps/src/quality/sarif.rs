//! SARIF 2.1.0 import, for `sast` (Opengrep's own output, or any tool's: clippy via `cargo clippy --message-format=json`
//! + clippy-sarif, phpstan, eslint with the SARIF formatter, ...). Results become security findings or lint findings.
use std::collections::HashMap;

use radiance_flow_proto::v1::QualityFinding;
use serde_json::Value;

use super::{fingerprint, one_line};

/// Findings of one SARIF file and the names of the tools that made them.
pub struct Imported {
    pub findings: Vec<QualityFinding>,
    pub tools: Vec<String>,
}

/// CVSS-style score → severity word.
pub fn score_severity(score: f64) -> &'static str {
    if score >= 9.0 {
        "critical"
    } else if score >= 7.0 {
        "high"
    } else if score >= 4.0 {
        "medium"
    } else if score > 0.0 {
        "low"
    } else {
        "info"
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).filter(|n| n.is_finite())
}

fn uri_path(uri: &str) -> String {
    let u = uri.strip_prefix("file://").unwrap_or(uri);
    u.trim_start_matches("./").trim_start_matches('/').to_owned()
}

/// Parses SARIF. `kind` is `security` (levels and `security-severity` give the severity) or `lint`
/// (error / warning / note).
pub fn import(text: &str, kind: &str) -> Result<Imported, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let runs = v["runs"].as_array().ok_or("not a SARIF file (no runs)")?;
    let mut findings = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    for run in runs {
        let driver = &run["tool"]["driver"];
        let tool = driver["name"].as_str().map_or_else(|| "sarif".to_owned(), |n| one_line(n, 60));
        if !tools.contains(&tool) {
            tools.push(tool.clone());
        }
        let mut rule_score: HashMap<&str, f64> = HashMap::new();
        let rules: Vec<&Value> = driver["rules"].as_array().map(|r| r.iter().collect()).unwrap_or_default();
        for r in &rules {
            if let (Some(id), Some(s)) = (r["id"].as_str(), num(&r["properties"]["security-severity"])) {
                rule_score.insert(id, s);
            }
        }
        for res in run["results"].as_array().map_or(&[][..], Vec::as_slice) {
            let rule = res["ruleId"].as_str().map(str::to_owned).or_else(|| res["ruleIndex"].as_u64().and_then(|i| rules.get(i as usize)).and_then(|r| r["id"].as_str()).map(str::to_owned)).unwrap_or_default();
            let level = res["level"].as_str().unwrap_or("warning");
            let severity = if kind == "lint" {
                match level {
                    "error" => "error",
                    "warning" => "warning",
                    _ => "note",
                }
            } else if let Some(s) = num(&res["properties"]["security-severity"]).or_else(|| rule_score.get(rule.as_str()).copied()) {
                score_severity(s)
            } else {
                match level {
                    "error" => "high",
                    "warning" => "medium",
                    "note" => "low",
                    _ => "info",
                }
            };
            let loc = &res["locations"][0]["physicalLocation"];
            let path = uri_path(loc["artifactLocation"]["uri"].as_str().unwrap_or(""));
            let line = loc["region"]["startLine"].as_i64().unwrap_or(0).max(0);
            let message = one_line(res["message"]["text"].as_str().or_else(|| res["message"]["markdown"].as_str()).unwrap_or(""), 600);
            let fp = res["partialFingerprints"].as_object().and_then(|m| m.values().find_map(Value::as_str)).map(str::to_owned);
            findings.push(QualityFinding {
                kind: kind.into(),
                tool: tool.clone(),
                rule: rule.clone(),
                severity: severity.into(),
                fingerprint: fp.map_or_else(|| fingerprint(&[&tool, &rule, &path, &line.to_string(), &message]), |f| fingerprint(&[&tool, &rule, &f])),
                path,
                line,
                message,
            });
            if findings.len() > 50_000 {
                return Err("too many results in the SARIF file".into());
            }
        }
    }
    Ok(Imported { findings, tools })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const PHPSTAN: &str = r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"PHPStan","rules":[]}},"results":[
      {"ruleId":"argument.type","level":"error","message":{"text":"Parameter #1 $x expects int,\n string given."},
       "locations":[{"physicalLocation":{"artifactLocation":{"uri":"file:///app/Http/Foo.php"},"region":{"startLine":12}}}]},
      {"level":"warning","message":{"text":"w"},"locations":[]}]}]}"#;

    const OPENGREP: &str = r#"{"runs":[{"tool":{"driver":{"name":"opengrep","rules":[
      {"id":"php.lang.security.eval-use","properties":{"security-severity":"9.1"}},{"id":"js.weak","properties":{}}]}},"results":[
      {"ruleId":"php.lang.security.eval-use","level":"error","message":{"text":"eval"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"a.php"},"region":{"startLine":3}}}],"partialFingerprints":{"matchBasedId/v1":"abc"}},
      {"ruleId":"js.weak","level":"warning","message":{"text":"weak"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"./b.js"},"region":{"startLine":1}}}]},
      {"ruleIndex":1,"level":"note","message":{"text":"idx"},"locations":[]}]}]}"#;

    #[test]
    fn lint_levels() {
        let i = import(PHPSTAN, "lint").unwrap();
        assert_eq!(i.tools, vec!["PHPStan"]);
        assert_eq!(i.findings.len(), 2);
        assert_eq!((i.findings[0].severity.as_str(), i.findings[0].line, i.findings[0].path.as_str()), ("error", 12, "app/Http/Foo.php"));
        assert!(!i.findings[0].message.contains('\n'));
        assert_eq!(i.findings[1].severity, "warning");
    }

    #[test]
    fn security_uses_the_score_then_the_level() {
        let i = import(OPENGREP, "security").unwrap();
        let sev: Vec<_> = i.findings.iter().map(|f| f.severity.as_str()).collect();
        assert_eq!(sev, vec!["critical", "medium", "low"]);
        assert_eq!(i.findings[2].rule, "js.weak");
        assert_eq!(i.findings[1].path, "b.js");
    }

    #[test]
    fn bad_sarif_is_an_error() {
        assert!(import("{}", "security").is_err());
        assert!(import("[", "lint").is_err());
        assert_eq!(import(r#"{"runs":[{"results":[]}]}"#, "lint").unwrap().findings.len(), 0);
    }

    #[test]
    fn scores() {
        assert_eq!(score_severity(9.8), "critical");
        assert_eq!(score_severity(7.0), "high");
        assert_eq!(score_severity(5.5), "medium");
        assert_eq!(score_severity(0.1), "low");
        assert_eq!(score_severity(0.0), "info");
    }
}
