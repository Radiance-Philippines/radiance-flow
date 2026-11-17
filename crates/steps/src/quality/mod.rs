//! The code quality steps (radiance-flow#23): `test-report`, `coverage`, `scan-secrets`, `scan-deps` and `sast`.
//!
//! Each one reads a tool's report, turns it into a `QualityPart` (proto/radiance/flow/v1/quality.proto) and writes it
//! as the one-line output `flow.quality` (gzip + base64, see `radiance_flow_proto::quality_wire`). Flow takes it from
//! the step's outputs when the step ends and keeps it per repository and commit. Tool output is untrusted: every
//! report is read with a size cap (20 MB), parsed defensively (no DTDs, bounded nodes), capped at 10 000 findings, and
//! nothing from it is ever rendered as HTML (Flow shows text only).
use std::path::Path;

use radiance_flow_proto::quality_wire;
use radiance_flow_proto::v1::{QualityFinding, QualityPart};

use crate::Ctx;

pub mod cover;
pub mod diff;
pub mod junit;
pub mod sarif;
pub mod tools;

/// The largest report file a step reads.
pub const MAX_REPORT_BYTES: u64 = 20 * 1024 * 1024;
/// The most findings a step keeps (more are counted in `findings_dropped`).
pub const MAX_FINDINGS: usize = 10_000;

/// Reads a report file, refusing one over [`MAX_REPORT_BYTES`] before it is read.
pub fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    let name = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot read {name}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{name} is not a file"));
    }
    if meta.len() > MAX_REPORT_BYTES {
        return Err(format!("{name} is over 20 MB"));
    }
    std::fs::read(path).map_err(|e| format!("cannot read {name}: {e}"))
}

pub fn read_text(path: &Path) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&read_capped(path)?).into_owned())
}

/// How bad a finding is, for ordering (worst first).
pub fn rank(f: &QualityFinding) -> u8 {
    match (f.kind.as_str(), f.severity.as_str()) {
        (_, "critical") => 5,
        (_, "high") | ("lint", "error") | ("test", _) => 4,
        (_, "medium") | ("lint", "warning") => 3,
        (_, "low") => 2,
        _ => 1,
    }
}

pub fn sort_findings(v: &mut [QualityFinding]) {
    v.sort_by(|a, b| rank(b).cmp(&rank(a)).then_with(|| a.path.cmp(&b.path)).then_with(|| a.line.cmp(&b.line)).then_with(|| a.rule.cmp(&b.rule)));
}

pub fn fingerprint(parts: &[&str]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, parts.join("\u{1f}").as_bytes());
    hex::encode(&d.as_ref()[..12])
}

/// Cuts a long text to `max` characters on one line (reports are text only; a line break never goes into a finding).
pub fn one_line(s: &str, max: usize) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

/// Shrinks the report until it fits what Flow keeps of a step's outputs: the worst findings and the least covered
/// files stay, the rest is counted.
fn shrink(mut part: QualityPart) -> Result<String, String> {
    sort_findings(&mut part.findings);
    if part.findings.len() > MAX_FINDINGS {
        part.findings_dropped += (part.findings.len() - MAX_FINDINGS) as i64;
        part.findings.truncate(MAX_FINDINGS);
    }
    part.files.sort_by(|a, b| {
        let pa = a.lines_hit as f64 / a.lines_total.max(1) as f64;
        let pb = b.lines_hit as f64 / b.lines_total.max(1) as f64;
        pa.partial_cmp(&pb).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.path.cmp(&b.path))
    });
    loop {
        let encoded = quality_wire::encode(&part)?;
        if encoded.len() <= quality_wire::ENCODED_MAX {
            return Ok(encoded);
        }
        if !part.findings.is_empty() {
            let keep = part.findings.len() * 3 / 4;
            part.findings_dropped += (part.findings.len() - keep) as i64;
            part.findings.truncate(keep);
        } else if !part.files.is_empty() {
            let keep = part.files.len() * 3 / 4;
            part.files_dropped += (part.files.len() - keep) as i64;
            part.files.truncate(keep);
        } else {
            return Err("the quality report does not fit in Flow's outputs".into());
        }
    }
}

/// Writes the report (and a few plain outputs for the next steps) to `$FLOW_OUTPUT`.
pub fn emit(ctx: &Ctx, part: QualityPart, extra: &[(&str, String)]) -> Result<(), String> {
    let encoded = shrink(part)?;
    let mut pairs: Vec<(&str, String)> = vec![(quality_wire::OUTPUT_KEY, encoded)];
    pairs.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
    ctx.output(&pairs)
}

/// The files an input names (whitespace-separated globs), each read and parsed by `f`; at most 200 files.
pub fn each_file<T>(ctx: &Ctx, key: &str, mut f: impl FnMut(&Path, &str) -> Result<T, String>) -> Result<Vec<T>, String> {
    let patterns = ctx.with(key).ok_or_else(|| format!("missing input '{key}'"))?;
    let files = crate::glob::expand(ctx, patterns)?;
    if files.len() > 200 {
        return Err(format!("'{key}' matches {} files; the most is 200", files.len()));
    }
    let mut out = Vec::new();
    for p in files {
        let text = read_text(&p)?;
        let rel = p.strip_prefix(&ctx.cwd).unwrap_or(&p).display().to_string();
        out.push(f(&p, &text).map_err(|e| format!("{rel}: {e}"))?);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn finding(i: usize, sev: &str) -> QualityFinding {
        QualityFinding {
            kind: "security".into(),
            tool: "t".into(),
            rule: format!("rule-{}", i % 7),
            severity: sev.into(),
            path: format!("src/some/long/path/file{i}.rs"),
            line: i as i64 + 1,
            message: format!("a message that is long enough to matter number {i} with {}", fingerprint(&[&i.to_string()])),
            fingerprint: fingerprint(&["x", &i.to_string()]),
        }
    }

    #[test]
    fn a_big_report_shrinks_to_fit_and_keeps_the_worst() {
        let mut findings: Vec<_> = (0..9000).map(|i| finding(i, "low")).collect();
        findings.push(finding(99_999, "critical"));
        let part = QualityPart { kind: "security".into(), tool: "t".into(), findings, ..Default::default() };
        let encoded = shrink(part).unwrap();
        assert!(encoded.len() <= quality_wire::ENCODED_MAX);
        let back = quality_wire::decode(&encoded).unwrap();
        assert_eq!(back.findings[0].severity, "critical");
        assert_eq!(back.findings.len() as i64 + back.findings_dropped, 9001);
    }

    #[test]
    fn more_than_ten_thousand_findings_are_counted_not_kept() {
        let part = QualityPart { kind: "security".into(), findings: (0..10_500).map(|i| finding(i, "info")).collect(), ..Default::default() };
        let back = quality_wire::decode(&shrink(part).unwrap()).unwrap();
        assert_eq!(back.findings.len() as i64 + back.findings_dropped, 10_500);
        assert!(back.findings.len() <= MAX_FINDINGS);
    }

    #[test]
    fn one_line_has_no_breaks() {
        assert_eq!(one_line("a\n b\t\tc", 10), "a b c");
        assert_eq!(one_line(&"x".repeat(50), 5).len(), 5);
    }
}
