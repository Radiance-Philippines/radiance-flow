//! `coverage`: lcov, Cobertura XML, Clover XML (PHPUnit) and cargo-llvm-cov JSON, with the diff coverage of a pull
//! request's changed lines.
use std::collections::{BTreeMap, HashMap, HashSet};

use radiance_flow_proto::v1::{CoverageTotals, FileCoverage, QualityPart};
use serde_json::Value;

use super::junit::parse_xml;
use super::{diff, each_file, emit};
use crate::Ctx;

/// One file's coverage: line hits (only instrumented lines are present) and branch counts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileCov {
    pub path: String,
    pub lines: BTreeMap<u32, u64>,
    pub br_total: i64,
    pub br_hit: i64,
    /// Totals the tool itself reported, when the format has no line map (llvm-cov's summary).
    pub told: Option<(i64, i64)>,
}

impl FileCov {
    fn add_line(&mut self, n: u32, hits: u64) {
        let e = self.lines.entry(n).or_insert(0);
        *e = e.saturating_add(hits);
    }

    pub fn lines_total(&self) -> i64 {
        self.told.map_or(self.lines.len() as i64, |t| t.0)
    }

    pub fn lines_hit(&self) -> i64 {
        self.told.map_or_else(|| self.lines.values().filter(|h| **h > 0).count() as i64, |t| t.1)
    }
}

const MAX_FILES: usize = 50_000;

fn merge(files: Vec<FileCov>) -> Vec<FileCov> {
    let mut by: BTreeMap<String, FileCov> = BTreeMap::new();
    for f in files {
        match by.get_mut(&f.path) {
            Some(e) => {
                for (n, h) in f.lines {
                    e.add_line(n, h);
                }
                e.br_total += f.br_total;
                e.br_hit += f.br_hit;
            }
            None => {
                by.insert(f.path.clone(), f);
            }
        }
    }
    by.into_values().collect()
}

// ---- lcov ----------------------------------------------------------------------------------------------------------

pub fn parse_lcov(text: &str) -> Result<Vec<FileCov>, String> {
    let mut out = Vec::new();
    let mut cur: Option<FileCov> = None;
    let mut any = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(p) = line.strip_prefix("SF:") {
            any = true;
            if let Some(c) = cur.take() {
                out.push(c);
            }
            cur = Some(FileCov { path: p.to_owned(), ..Default::default() });
        } else if let Some(d) = line.strip_prefix("DA:") {
            let mut it = d.split(',');
            if let (Some(c), Some(Ok(n)), Some(Ok(h))) = (cur.as_mut(), it.next().map(str::parse::<u32>), it.next().map(|x| x.trim().parse::<u64>())) {
                c.add_line(n, h);
            }
        } else if let Some(b) = line.strip_prefix("BRDA:") {
            let taken = b.rsplit(',').next().unwrap_or("-");
            if let Some(c) = cur.as_mut() {
                c.br_total += 1;
                if taken != "-" && taken.parse::<u64>().is_ok_and(|t| t > 0) {
                    c.br_hit += 1;
                }
            }
        } else if line == "end_of_record"
            && let Some(c) = cur.take()
        {
            out.push(c);
        }
        if out.len() > MAX_FILES {
            return Err("too many files in the report".into());
        }
    }
    if let Some(c) = cur.take() {
        out.push(c);
    }
    if !any {
        return Err("not an lcov report (no SF: records)".into());
    }
    Ok(out)
}

// ---- Cobertura -----------------------------------------------------------------------------------------------------

/// "50% (1/2)" -> (hit, total)
fn condition(s: &str) -> Option<(i64, i64)> {
    let inner = s.split('(').nth(1)?.split(')').next()?;
    let (h, t) = inner.split_once('/')?;
    Some((h.trim().parse().ok()?, t.trim().parse().ok()?))
}

pub fn parse_cobertura(text: &str) -> Result<Vec<FileCov>, String> {
    let doc = parse_xml(text)?;
    if doc.root_element().tag_name().name() != "coverage" {
        return Err("not a Cobertura report (no <coverage>)".into());
    }
    let mut out = Vec::new();
    for class in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "class") {
        let Some(name) = class.attribute("filename") else { continue };
        let mut f = FileCov { path: name.to_owned(), ..Default::default() };
        for l in class.descendants().filter(|n| n.is_element() && n.tag_name().name() == "line") {
            let (Some(n), Some(h)) = (l.attribute("number").and_then(|v| v.parse::<u32>().ok()), l.attribute("hits").and_then(|v| v.parse::<u64>().ok())) else { continue };
            f.add_line(n, h);
            if let Some((h, t)) = l.attribute("condition-coverage").and_then(condition) {
                f.br_hit += h;
                f.br_total += t;
            }
        }
        out.push(f);
        if out.len() > MAX_FILES {
            return Err("too many files in the report".into());
        }
    }
    if out.is_empty() {
        return Err("no classes in the Cobertura report".into());
    }
    Ok(merge(out))
}

// ---- Clover (PHPUnit) ----------------------------------------------------------------------------------------------

pub fn parse_clover(text: &str) -> Result<Vec<FileCov>, String> {
    let doc = parse_xml(text)?;
    if doc.root_element().tag_name().name() != "coverage" {
        return Err("not a Clover report (no <coverage>)".into());
    }
    let mut out = Vec::new();
    for file in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "file") {
        let Some(name) = file.attribute("name").or_else(|| file.attribute("path")) else { continue };
        let mut f = FileCov { path: name.to_owned(), ..Default::default() };
        for l in file.children().filter(|n| n.is_element() && n.tag_name().name() == "line") {
            let Some(n) = l.attribute("num").and_then(|v| v.parse::<u32>().ok()) else { continue };
            let num = |k: &str| l.attribute(k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            match l.attribute("type") {
                Some("cond") => {
                    let (t, fl) = (num("truecount"), num("falsecount"));
                    f.add_line(n, t + fl);
                    f.br_total += 2;
                    f.br_hit += i64::from(t > 0) + i64::from(fl > 0);
                }
                Some("method") => {} // the declaration line of a method: its `stmt` lines carry the counts
                _ => f.add_line(n, num("count")),
            }
        }
        out.push(f);
        if out.len() > MAX_FILES {
            return Err("too many files in the report".into());
        }
    }
    if out.is_empty() {
        return Err("no files in the Clover report".into());
    }
    Ok(merge(out))
}

// ---- cargo-llvm-cov JSON -------------------------------------------------------------------------------------------

pub fn parse_llvm_cov(text: &str) -> Result<Vec<FileCov>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let files = v["data"][0]["files"].as_array().ok_or("not a cargo-llvm-cov report (no data[0].files)")?;
    let mut out = Vec::new();
    for f in files.iter().take(MAX_FILES) {
        let Some(name) = f["filename"].as_str() else { continue };
        let mut c = FileCov { path: name.to_owned(), ..Default::default() };
        let count = |k: &str, j: &str| f["summary"][k][j].as_i64().unwrap_or(0).max(0);
        c.told = Some((count("lines", "count"), count("lines", "covered").min(count("lines", "count"))));
        c.br_total = count("branches", "count");
        c.br_hit = count("branches", "covered").min(c.br_total);
        // the line map for diff coverage, from the region segments [line, col, count, has_count, is_entry, is_gap]:
        // a region covers the lines from its start to the next segment's start. This is an approximation of llvm-cov's
        // own line rule; the totals above are the tool's exact numbers.
        let segs: Vec<(u32, u64, bool, bool, bool)> = f["segments"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| {
                        let s = s.as_array()?;
                        let flag = |i: usize| s.get(i).and_then(Value::as_bool).unwrap_or(false);
                        Some((u32::try_from(s.first()?.as_u64()?).ok()?, s.get(2)?.as_u64().unwrap_or(0), flag(3), flag(5), flag(4)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // a line that a counted region starts on has the highest count of those regions; any other line has the count of the
        // region that wraps it
        let mut starts: BTreeMap<u32, u64> = BTreeMap::new();
        for (line, count, has, gap, entry) in &segs {
            if *has && !*gap && *entry {
                let e = starts.entry(*line).or_insert(0);
                *e = (*e).max(*count);
            }
        }
        let mut wrapped: BTreeMap<u32, u64> = BTreeMap::new();
        for w in segs.windows(2) {
            let (line, count, has, gap, _) = w[0];
            if !has || gap {
                continue;
            }
            for n in line.saturating_add(1)..=w[1].0.min(line.saturating_add(100_000)) {
                let e = wrapped.entry(n).or_insert(0);
                *e = (*e).max(count);
            }
        }
        c.lines = wrapped;
        c.lines.extend(starts);
        out.push(c);
    }
    if out.is_empty() {
        return Err("no files in the llvm-cov report".into());
    }
    Ok(merge(out))
}

pub fn detect(text: &str) -> &'static str {
    let t = text.trim_start();
    if t.starts_with('{') {
        "llvm-cov"
    } else if t.starts_with('<') {
        if t.contains("<project") || t.contains("generated=") && t.contains("<metrics") { "clover" } else { "cobertura" }
    } else {
        "lcov"
    }
}

pub fn parse(format: &str, text: &str) -> Result<(&'static str, Vec<FileCov>), String> {
    let f = if format == "auto" || format.is_empty() { detect(text) } else { format };
    match f {
        "lcov" => Ok(("lcov", parse_lcov(text)?)),
        "cobertura" => Ok(("cobertura", parse_cobertura(text)?)),
        "clover" => Ok(("clover", parse_clover(text)?)),
        "llvm-cov" => Ok(("llvm-cov", parse_llvm_cov(text)?)),
        other => Err(format!("unknown coverage format '{other}' (lcov, cobertura, clover, llvm-cov, auto)")),
    }
}

/// A report path as the repository knows it: the workspace and any `strip` prefix removed, `./` and `/` trimmed.
pub fn normalize(path: &str, strips: &[String]) -> String {
    let mut p = path.replace('\\', "/");
    for s in strips {
        let s = s.replace('\\', "/");
        let s = s.trim_end_matches('/');
        if !s.is_empty() && let Some(rest) = p.strip_prefix(s) && rest.starts_with('/') {
            p = rest.to_owned();
            break;
        }
    }
    p.trim_start_matches("./").trim_start_matches('/').to_owned()
}

/// Diff coverage of changed lines: (instrumented changed lines, covered ones). A report path matches a changed path
/// when they are equal or one ends with `/` + the other (a report written from a sub-folder).
pub fn diff_coverage(files: &[FileCov], changed: &HashMap<String, HashSet<u32>>) -> (i64, i64) {
    let (mut total, mut hit) = (0, 0);
    for f in files {
        let lines = changed.iter().find(|(p, _)| **p == f.path || f.path.ends_with(&format!("/{p}")) || p.ends_with(&format!("/{}", f.path))).map(|(_, l)| l);
        let Some(lines) = lines else { continue };
        for n in lines {
            if let Some(h) = f.lines.get(n) {
                total += 1;
                hit += i64::from(*h > 0);
            }
        }
    }
    (total, hit)
}

pub async fn run(ctx: &Ctx) -> Result<(), String> {
    let format = ctx.with("format").unwrap_or("auto").to_owned();
    let mut strips: Vec<String> = ctx.with("strip").map(|s| s.split_whitespace().map(str::to_owned).collect()).unwrap_or_default();
    strips.push(ctx.cwd.display().to_string());
    if let Ok(real) = ctx.cwd.canonicalize() {
        strips.push(real.display().to_string());
    }
    let mut seen = "lcov";
    let parsed = each_file(ctx, "files", |_, text| {
        let (f, files) = parse(&format, text)?;
        seen = f;
        Ok(files)
    })?;
    let mut files: Vec<FileCov> = parsed.into_iter().flatten().collect();
    for f in &mut files {
        f.path = normalize(&f.path, &strips);
    }
    let files = merge(files.into_iter().filter(|f| !f.path.is_empty()).collect());
    if files.len() > MAX_FILES {
        return Err("too many files in the reports".into());
    }
    let mut totals = CoverageTotals { format: seen.into(), ..Default::default() };
    for f in &files {
        totals.lines_total += f.lines_total();
        totals.lines_hit += f.lines_hit();
        totals.branches_total += f.br_total;
        totals.branches_hit += f.br_hit;
    }
    // `diff_min` (percent): on a pull request the step fails, after reporting, when the changed lines are covered less
    // than that. Off a pull request nothing is gated. A diff that cannot be read fails it too: a gate that cannot
    // look must not pass.
    let diff_min: Option<f64> = match ctx.with("diff_min") {
        None => None,
        Some(t) => Some(t.trim().parse::<f64>().ok().filter(|v| (0.0..=100.0).contains(v)).ok_or_else(|| format!("diff_min `{t}` must be a number from 0 to 100"))?),
    };
    let mut diff_err = None;
    let mut extra = Vec::new();
    match diff::changed_lines(ctx).await {
        Ok(Some(changed)) => {
            let (t, h) = diff_coverage(&files, &changed);
            totals.has_diff = true;
            totals.diff_total = t;
            totals.diff_hit = h;
            extra.push(("diff_lines", t.to_string()));
            extra.push(("diff_covered", h.to_string()));
        }
        Ok(None) => {}
        // the numbers are still good: say why the diff is missing, never fail the step for it
        Err(e) => {
            eprintln!("coverage: diff coverage skipped: {e}");
            diff_err = Some(e);
        }
    }
    let pct = |h: i64, t: i64| if t > 0 { format!("{:.2}", h as f64 * 100.0 / t as f64) } else { String::new() };
    extra.push(("lines_pct", pct(totals.lines_hit, totals.lines_total)));
    extra.push(("branches_pct", pct(totals.branches_hit, totals.branches_total)));
    let per_file = files
        .iter()
        .map(|f| FileCoverage { path: f.path.clone(), lines_total: f.lines_total(), lines_hit: f.lines_hit(), branches_total: f.br_total, branches_hit: f.br_hit })
        .collect();
    let verdict = diff_min.map(|min| {
        if let Some(e) = &diff_err {
            return Err(format!("diff coverage could not be read, so the minimum {min}% cannot be checked: {e}"));
        }
        if totals.has_diff && totals.diff_total > 0 && (totals.diff_hit as f64) * 100.0 < min * (totals.diff_total as f64) {
            let got = totals.diff_hit as f64 * 100.0 / totals.diff_total as f64;
            return Err(format!("diff coverage {got:.1}% ({} of {} changed lines) is below the minimum {min}%", totals.diff_hit, totals.diff_total));
        }
        Ok(())
    });
    emit(ctx, QualityPart { kind: "coverage".into(), tool: seen.into(), coverage: Some(totals), files: per_file, ..Default::default() }, &extra)?;
    verdict.unwrap_or(Ok(()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const LCOV: &str = "TN:\nSF:/ws/src/a.rs\nFN:1,main\nDA:1,3\nDA:2,0\nDA:3,1\nBRDA:2,0,0,1\nBRDA:2,0,1,-\nLF:3\nLH:2\nend_of_record\nSF:/ws/src/b.rs\nDA:10,0\nend_of_record\n";

    const COBERTURA: &str = r#"<?xml version="1.0" ?><coverage line-rate="0.5" branch-rate="0.5" version="1.9" timestamp="1">
<sources><source>/ws</source></sources><packages><package name="p"><classes>
<class name="a" filename="src/a.ts"><lines><line number="1" hits="2"/><line number="2" hits="0" branch="true" condition-coverage="50% (1/2)"/></lines></class>
</classes></package></packages></coverage>"#;

    const CLOVER: &str = r#"<?xml version="1.0" encoding="UTF-8"?><coverage generated="1"><project timestamp="1">
<file name="/ws/app/Models/User.php"><class name="User" namespace="App"><metrics methods="1"/></class>
<line num="10" type="method" name="x" count="2"/><line num="11" type="stmt" count="2"/><line num="12" type="stmt" count="0"/>
<line num="13" type="cond" truecount="1" falsecount="0"/><metrics loc="20"/></file></project></coverage>"#;

    const LLVM: &str = r#"{"data":[{"files":[{"filename":"/ws/src/lib.rs","segments":[[1,1,5,true,true,false],[3,2,0,true,true,false],[5,1,0,false,false,false]],
"summary":{"lines":{"count":5,"covered":3,"percent":60},"branches":{"count":4,"covered":1,"percent":25}}}],"totals":{}}],"type":"llvm.coverage.json.export","version":"2.0.1"}"#;

    #[test]
    fn lcov_lines_and_branches() {
        let f = parse_lcov(LCOV).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].lines_total(), f[0].lines_hit(), f[0].br_total, f[0].br_hit), (3, 2, 2, 1));
        assert_eq!((f[1].lines_total(), f[1].lines_hit()), (1, 0));
    }

    #[test]
    fn cobertura() {
        let f = parse_cobertura(COBERTURA).unwrap();
        assert_eq!((f[0].path.as_str(), f[0].lines_total(), f[0].lines_hit(), f[0].br_total, f[0].br_hit), ("src/a.ts", 2, 1, 2, 1));
    }

    #[test]
    fn clover_phpunit() {
        let f = parse_clover(CLOVER).unwrap();
        assert_eq!((f[0].lines_total(), f[0].lines_hit(), f[0].br_total, f[0].br_hit), (3, 2, 2, 1));
        assert_eq!(normalize(&f[0].path, &["/ws".into()]), "app/Models/User.php");
    }

    #[test]
    fn llvm_cov_uses_the_tools_totals() {
        let f = parse_llvm_cov(LLVM).unwrap();
        assert_eq!((f[0].lines_total(), f[0].lines_hit(), f[0].br_total, f[0].br_hit), (5, 3, 4, 1));
        assert!(f[0].lines.get(&1).copied().unwrap_or(0) > 0);
        assert_eq!(f[0].lines.get(&3).copied(), Some(0));
    }

    #[test]
    fn detection() {
        assert_eq!(detect(LCOV), "lcov");
        assert_eq!(detect(COBERTURA), "cobertura");
        assert_eq!(detect(CLOVER), "clover");
        assert_eq!(detect(LLVM), "llvm-cov");
        assert_eq!(parse("auto", LLVM).unwrap().0, "llvm-cov");
    }

    #[test]
    fn malformed_reports_are_errors() {
        assert!(parse_lcov("hello world").is_err());
        assert!(parse_cobertura("<a/>").is_err());
        assert!(parse_clover("<coverage>").is_err());
        assert!(parse_llvm_cov("{\"data\":[]}").is_err());
        assert!(parse_llvm_cov("nope").is_err());
        assert!(parse("zip", "x").is_err());
        // hostile numbers are skipped, not trusted
        let f = parse_lcov("SF:a\nDA:99999999999999,1\nDA:1,-5\nDA:2,1\nend_of_record").unwrap();
        assert_eq!(f[0].lines_total(), 1);
    }

    #[test]
    fn paths_are_made_relative() {
        let s = vec!["/ws".to_string()];
        assert_eq!(normalize("/ws/src/a.rs", &s), "src/a.rs");
        assert_eq!(normalize("./src/a.rs", &s), "src/a.rs");
        assert_eq!(normalize("/wsx/a.rs", &s), "wsx/a.rs");
    }

    #[test]
    fn diff_coverage_counts_only_instrumented_changed_lines() {
        let files = parse_lcov(LCOV).unwrap().into_iter().map(|mut f| {
            f.path = normalize(&f.path, &["/ws".into()]);
            f
        }).collect::<Vec<_>>();
        let mut changed = HashMap::new();
        changed.insert("src/a.rs".to_string(), HashSet::from([1, 2, 50])); // 50 is not instrumented
        changed.insert("README.md".to_string(), HashSet::from([1]));
        assert_eq!(diff_coverage(&files, &changed), (2, 1));
    }
}
