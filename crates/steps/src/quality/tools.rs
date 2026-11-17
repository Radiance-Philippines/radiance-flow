//! `scan-secrets` (gitleaks), `scan-deps` (osv-scanner) and `sast` (Opengrep, or a SARIF file from any tool). The
//! scanners are compiled programs installed in `/opt/flow-tools/bin` by `deploy/ribs02/install-quality-tools.sh`;
//! the steps run them with an argument list (never a shell), read their JSON report with the size cap, and keep only
//! what a finding needs: never the text a scanner matched.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use radiance_flow_proto::v1::{QualityFinding, QualityPart};
use serde_json::Value;

use super::cover::normalize;
use super::sarif::{self, score_severity};
use super::{each_file, emit, fingerprint, one_line, read_text};
use crate::Ctx;

const TOOL_DIR: &str = "/opt/flow-tools/bin";
const DEFAULT_TIMEOUT: u64 = 900;

/// The program for a tool: the input `bin`, else `/opt/flow-tools/bin/<name>` when it is there, else the name (PATH).
fn program(ctx: &Ctx, name: &str) -> String {
    if let Some(b) = ctx.with("bin") {
        return b.to_owned();
    }
    let p = Path::new(TOOL_DIR).join(name);
    if p.exists() { p.display().to_string() } else { name.to_owned() }
}

fn strips(ctx: &Ctx) -> Vec<String> {
    let mut s = vec![ctx.cwd.display().to_string()];
    if let Ok(real) = ctx.cwd.canonicalize() {
        s.push(real.display().to_string());
    }
    s
}

fn timeout(ctx: &Ctx) -> Result<Duration, String> {
    let secs = ctx.with("timeout").map_or(Ok(DEFAULT_TIMEOUT), |t| t.trim().parse::<u64>().map_err(|_| "timeout must be a number of seconds".to_string()))?;
    if !(1..=7200).contains(&secs) {
        return Err("timeout must be 1 to 7200 seconds".into());
    }
    Ok(Duration::from_secs(secs))
}

/// A report file in the workspace that is removed again whatever happens.
struct Scratch(PathBuf);

impl Scratch {
    fn new(ctx: &Ctx, tool: &str) -> Self {
        Self(ctx.cwd.join(format!(".flow-quality-{tool}-{}.json", std::process::id())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Runs a tool; `ok` lists the exit codes that mean "ran fine" (some scanners exit 1 when they find something).
async fn exec(prog: &str, args: &[String], cwd: &Path, ok: &[i32], limit: Duration, what: &str) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| format!("cannot start {what} ({prog}): {e}; install it with deploy/ribs02/install-quality-tools.sh"))?;
    let out = tokio::time::timeout(limit, child.wait_with_output()).await.map_err(|_| format!("{what} ran longer than {} s", limit.as_secs()))?.map_err(|e| format!("{what}: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    if ok.contains(&code) {
        return Ok(());
    }
    let err = one_line(&String::from_utf8_lossy(&out.stderr[out.stderr.len().saturating_sub(2000)..]), 300);
    Err(format!("{what} exited with {code}{}", if err.is_empty() { String::new() } else { format!(": {err}") }))
}

// ---- gitleaks ------------------------------------------------------------------------------------------------------

/// gitleaks' JSON: an array of leaks. `Secret` and `Match` are never read.
pub fn parse_gitleaks(text: &str, strips: &[String]) -> Result<Vec<QualityFinding>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let list = match &v {
        Value::Array(a) => a.as_slice(),
        Value::Null => &[],
        _ => return Err("not a gitleaks report (expected a JSON array)".into()),
    };
    let mut out = Vec::new();
    for l in list {
        let rule = l["RuleID"].as_str().unwrap_or("secret");
        let path = normalize(l["File"].as_str().unwrap_or(""), strips);
        let line = l["StartLine"].as_i64().unwrap_or(0).max(0);
        let fp = l["Fingerprint"].as_str().map_or_else(|| fingerprint(&["gitleaks", rule, &path, &line.to_string()]), |f| fingerprint(&["gitleaks", f]));
        out.push(QualityFinding {
            kind: "security".into(),
            tool: "gitleaks".into(),
            rule: rule.into(),
            severity: "high".into(),
            message: one_line(l["Description"].as_str().unwrap_or("A secret in the code"), 300),
            path,
            line,
            fingerprint: fp,
        });
    }
    Ok(out)
}

pub async fn scan_secrets(ctx: &Ctx) -> Result<(), String> {
    let path = ctx.with("path").unwrap_or(".");
    crate::safe_rel("path", path)?;
    let mode = ctx.with("mode").unwrap_or("dir");
    if !matches!(mode, "dir" | "git") {
        return Err("mode must be dir (the files) or git (the history)".into());
    }
    let out = Scratch::new(ctx, "gitleaks");
    let mut args: Vec<String> = vec![mode.into(), path.into(), "--report-format".into(), "json".into(), "--report-path".into(), out.0.display().to_string()];
    args.extend(["--redact".into(), "--no-banner".into(), "--exit-code".into(), "0".into()]);
    if let Some(c) = ctx.with("config") {
        crate::safe_rel("config", c)?;
        args.extend(["--config".into(), c.into()]);
    }
    exec(&program(ctx, "gitleaks"), &args, &ctx.cwd, &[0], timeout(ctx)?, "gitleaks").await?;
    let text = read_text(&out.0).map_err(|_| "gitleaks wrote no report".to_string())?;
    let findings = parse_gitleaks(&text, &strips(ctx))?;
    let n = findings.len();
    emit(ctx, QualityPart { kind: "security".into(), tool: "gitleaks".into(), findings, ..Default::default() }, &[("findings", n.to_string())])
}

// ---- osv-scanner ---------------------------------------------------------------------------------------------------

fn osv_severity(group_max: Option<&str>, vulns: &[&Value]) -> &'static str {
    if let Some(s) = group_max.and_then(|s| s.trim().parse::<f64>().ok()).filter(|n| n.is_finite()) {
        return score_severity(s);
    }
    for v in vulns {
        match v["database_specific"]["severity"].as_str().map(str::to_ascii_uppercase).as_deref() {
            Some("CRITICAL") => return "critical",
            Some("HIGH") => return "high",
            Some("MODERATE" | "MEDIUM") => return "medium",
            Some("LOW") => return "low",
            _ => {}
        }
    }
    "medium"
}

/// osv-scanner's JSON (one finding per vulnerability group of each package of each lockfile).
pub fn parse_osv(text: &str, strips: &[String]) -> Result<Vec<QualityFinding>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    if v.get("results").is_some_and(|r| !r.is_array() && !r.is_null()) {
        return Err("not an osv-scanner report".into());
    }
    let mut out = Vec::new();
    for res in v["results"].as_array().map_or(&[][..], Vec::as_slice) {
        let path = normalize(res["source"]["path"].as_str().unwrap_or(""), strips);
        for p in res["packages"].as_array().map_or(&[][..], Vec::as_slice) {
            let (name, ver, eco) = (p["package"]["name"].as_str().unwrap_or("?"), p["package"]["version"].as_str().unwrap_or("?"), p["package"]["ecosystem"].as_str().unwrap_or(""));
            let vulns: Vec<&Value> = p["vulnerabilities"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
            let groups: Vec<(Vec<String>, Option<String>)> = p["groups"]
                .as_array()
                .map(|g| g.iter().map(|g| (g["ids"].as_array().map(|i| i.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default(), g["max_severity"].as_str().map(str::to_owned))).collect())
                .unwrap_or_default();
            let groups = if groups.is_empty() { vulns.iter().filter_map(|v| v["id"].as_str()).map(|i| (vec![i.to_owned()], None)).collect() } else { groups };
            for (ids, max) in groups {
                let Some(first) = ids.first() else { continue };
                let mine: Vec<&Value> = vulns.iter().copied().filter(|v| v["id"].as_str().is_some_and(|i| ids.iter().any(|x| x == i))).collect();
                let summary = mine.iter().find_map(|v| v["summary"].as_str()).unwrap_or("");
                out.push(QualityFinding {
                    kind: "security".into(),
                    tool: "osv-scanner".into(),
                    rule: first.clone(),
                    severity: osv_severity(max.as_deref(), &mine).into(),
                    message: one_line(&format!("{name}@{ver} ({eco}) {}: {summary}", ids.join(", ")), 400),
                    path: path.clone(),
                    line: 0,
                    fingerprint: fingerprint(&["osv", &path, name, ver, first]),
                });
            }
        }
    }
    Ok(out)
}

pub async fn scan_deps(ctx: &Ctx) -> Result<(), String> {
    let wanted = ctx.with("lockfiles").unwrap_or("Cargo.lock package-lock.json composer.lock");
    // named lockfiles that exist; a pattern (a glob) must match something
    let mut files: Vec<String> = Vec::new();
    for pat in wanted.split_whitespace() {
        crate::safe_rel("lockfile", pat)?;
        if pat.contains(['*', '?']) {
            for p in crate::glob::expand(ctx, pat)? {
                files.push(p.strip_prefix(&ctx.cwd).unwrap_or(&p).display().to_string());
            }
        } else if ctx.cwd.join(pat).is_file() {
            files.push(pat.to_owned());
        }
    }
    files.dedup();
    if files.is_empty() {
        return Err(format!("no lockfile found ({wanted})"));
    }
    if files.len() > 50 {
        return Err("more than 50 lockfiles".into());
    }
    let out = Scratch::new(ctx, "osv");
    let mut args: Vec<String> = vec!["scan".into(), "source".into(), "--format".into(), "json".into(), "--output-file".into(), out.0.display().to_string()];
    for f in &files {
        args.push("--lockfile".into());
        args.push(f.clone());
    }
    // 0: nothing vulnerable, 1: vulnerabilities found
    exec(&program(ctx, "osv-scanner"), &args, &ctx.cwd, &[0, 1], timeout(ctx)?, "osv-scanner").await?;
    let text = read_text(&out.0).map_err(|_| "osv-scanner wrote no report".to_string())?;
    let findings = parse_osv(&text, &strips(ctx))?;
    let n = findings.len();
    emit(ctx, QualityPart { kind: "security".into(), tool: "osv-scanner".into(), findings, ..Default::default() }, &[("findings", n.to_string()), ("lockfiles", files.len().to_string())])
}

// ---- sast ----------------------------------------------------------------------------------------------------------

pub async fn sast(ctx: &Ctx) -> Result<(), String> {
    let kind = ctx.with("kind").unwrap_or("security");
    if !matches!(kind, "security" | "lint") {
        return Err("kind must be security or lint".into());
    }
    let (findings, tool) = if ctx.with("sarif").is_some() {
        if ctx.with("config").is_some() {
            return Err("give either 'sarif' (import a report) or 'config' (run Opengrep), not both".into());
        }
        let parsed = each_file(ctx, "sarif", |_, t| sarif::import(t, kind))?;
        let mut tools: Vec<String> = Vec::new();
        let mut all = Vec::new();
        for i in parsed {
            for t in i.tools {
                if !tools.contains(&t) {
                    tools.push(t);
                }
            }
            all.extend(i.findings);
        }
        (all, tools.join("+"))
    } else {
        if kind == "lint" {
            return Err("kind lint only imports a SARIF file ('sarif')".into());
        }
        let rules = ctx.with("config").unwrap_or("/opt/flow-tools/rules/opengrep-rules");
        let path = ctx.with("path").unwrap_or(".");
        crate::safe_rel("path", path)?;
        let out = Scratch::new(ctx, "opengrep");
        let args: Vec<String> = vec!["scan".into(), "--config".into(), rules.into(), format!("--sarif-output={}", out.0.display()), "--quiet".into(), path.into()];
        exec(&program(ctx, "opengrep"), &args, &ctx.cwd, &[0], timeout(ctx)?, "opengrep").await?;
        let text = read_text(&out.0).map_err(|_| "opengrep wrote no report".to_string())?;
        (sarif::import(&text, "security")?.findings, "opengrep".to_owned())
    };
    let strips = strips(ctx);
    let findings: Vec<QualityFinding> = findings.into_iter().map(|mut f| {
        f.path = normalize(&f.path, &strips);
        f
    }).collect();
    let n = findings.len();
    let tool = if tool.is_empty() { "sarif".to_owned() } else { tool };
    emit(ctx, QualityPart { kind: kind.into(), tool, findings, ..Default::default() }, &[("findings", n.to_string())])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const GITLEAKS: &str = r#"[{"RuleID":"aws-access-token","Description":"Identified an AWS Access Key","StartLine":12,"EndLine":12,"StartColumn":5,"EndColumn":30,
      "Match":"REDACTED","Secret":"REDACTED","File":"/ws/src/config.rs","SymlinkFile":"","Commit":"","Entropy":3.5,"Author":"","Email":"","Date":"","Message":"","Tags":[],"Fingerprint":"src/config.rs:aws-access-token:12"},
      {"RuleID":"generic-api-key","File":"deploy/.env","StartLine":1}]"#;

    const OSV: &str = r#"{"results":[{"source":{"path":"/ws/Cargo.lock","type":"lockfile"},"packages":[
      {"package":{"name":"regex","version":"1.5.1","ecosystem":"crates.io"},
       "vulnerabilities":[{"id":"GHSA-m5pq-gvj9-9vr8","aliases":["CVE-2022-24713"],"summary":"Regexes can lead to denial of service","database_specific":{"severity":"HIGH"}},{"id":"RUSTSEC-2022-0013","aliases":[]}],
       "groups":[{"ids":["GHSA-m5pq-gvj9-9vr8","RUSTSEC-2022-0013"],"max_severity":"7.5"}]},
      {"package":{"name":"left-pad","version":"1.0.0","ecosystem":"npm"},"vulnerabilities":[{"id":"GHSA-x","summary":"s","database_specific":{"severity":"MODERATE"}}],"groups":[]}]}]}"#;

    #[test]
    fn gitleaks_drops_the_secret() {
        let f = parse_gitleaks(GITLEAKS, &["/ws".into()]).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].path.as_str(), f[0].line, f[0].severity.as_str(), f[0].rule.as_str()), ("src/config.rs", 12, "high", "aws-access-token"));
        assert_eq!(f[1].path, "deploy/.env");
        let json = serde_json::to_string(&f).unwrap_or_default();
        assert!(!json.contains("REDACTED"));
        assert_eq!(parse_gitleaks("[]", &[]).unwrap().len(), 0);
        assert_eq!(parse_gitleaks("null", &[]).unwrap().len(), 0);
    }

    #[test]
    fn gitleaks_bad_input() {
        assert!(parse_gitleaks("{\"a\":1}", &[]).is_err());
        assert!(parse_gitleaks("", &[]).is_err());
    }

    #[test]
    fn osv_groups_and_severity() {
        let f = parse_osv(OSV, &["/ws".into()]).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].path.as_str(), f[0].rule.as_str(), f[0].severity.as_str()), ("Cargo.lock", "GHSA-m5pq-gvj9-9vr8", "high"));
        assert!(f[0].message.starts_with("regex@1.5.1 (crates.io)"));
        assert_eq!((f[1].severity.as_str(), f[1].rule.as_str()), ("medium", "GHSA-x"));
        assert_eq!(parse_osv("{\"results\":[]}", &[]).unwrap().len(), 0);
        assert_eq!(parse_osv("{}", &[]).unwrap().len(), 0);
    }

    #[test]
    fn osv_bad_input() {
        assert!(parse_osv("{\"results\":5}", &[]).is_err());
        assert!(parse_osv("nope", &[]).is_err());
    }
}
