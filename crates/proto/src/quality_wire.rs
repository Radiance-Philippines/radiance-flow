//! How a quality step's report travels from the step to Flow: the proto3 JSON of a `QualityPart`, gzipped, base64,
//! behind a `z1:` prefix, in the one-line output `flow.quality` (the step's `$FLOW_OUTPUT`). Both ends use these
//! functions so the format lives in one place. Flow keeps at most 64 KB of outputs per job, so a step shrinks its
//! report to [`ENCODED_MAX`] before it writes it (and says how much it dropped).
use std::io::{Read, Write};

use base64::Engine as _;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::v1::QualityPart;

/// The output key a quality step writes.
pub const OUTPUT_KEY: &str = "flow.quality";
const PREFIX: &str = "z1:";
/// A report's encoded size a step aims for (the job's outputs are capped at 64 KB in all).
pub const ENCODED_MAX: usize = 48 * 1024;
/// The most Flow will inflate: a decompression bomb stops here.
pub const DECODED_MAX: usize = 20 * 1024 * 1024;
/// The longest encoded value Flow looks at.
pub const ENCODED_LIMIT: usize = 96 * 1024;

pub fn encode(part: &QualityPart) -> Result<String, String> {
    let json = serde_json::to_vec(part).map_err(|e| format!("cannot encode the report: {e}"))?;
    let mut gz = GzEncoder::new(Vec::new(), Compression::best());
    gz.write_all(&json).map_err(|e| format!("cannot compress the report: {e}"))?;
    let bytes = gz.finish().map_err(|e| format!("cannot compress the report: {e}"))?;
    Ok(format!("{PREFIX}{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

pub fn decode(text: &str) -> Result<QualityPart, String> {
    if text.len() > ENCODED_LIMIT {
        return Err("quality report is too big".into());
    }
    let b64 = text.strip_prefix(PREFIX).ok_or("quality report has no z1: prefix")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| "quality report is not base64".to_string())?;
    let mut json = Vec::new();
    // one byte over the cap tells a bomb from a report that is exactly at it
    GzDecoder::new(bytes.as_slice()).take(DECODED_MAX as u64 + 1).read_to_end(&mut json).map_err(|_| "quality report is not gzip".to_string())?;
    if json.len() > DECODED_MAX {
        return Err("quality report is too big when unpacked".into());
    }
    serde_json::from_slice(&json).map_err(|e| format!("quality report is not valid: {e}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::v1::QualityFinding;

    fn part(n: usize) -> QualityPart {
        QualityPart {
            kind: "security".into(),
            tool: "gitleaks".into(),
            findings: (0..n)
                .map(|i| QualityFinding {
                    kind: "security".into(),
                    tool: "gitleaks".into(),
                    rule: "aws-key".into(),
                    severity: "high".into(),
                    path: format!("src/f{i}.rs"),
                    line: i as i64,
                    message: "x".into(),
                    fingerprint: format!("fp{i}"),
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn round_trip_and_compression() {
        let p = part(2000);
        let s = encode(&p).unwrap();
        assert!(s.len() < 64 * 1024, "{}", s.len());
        assert_eq!(decode(&s).unwrap(), p);
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode("nope").is_err());
        assert!(decode("z1:!!!").is_err());
        assert!(decode("z1:AAAA").is_err());
        assert!(decode(&format!("z1:{}", "A".repeat(ENCODED_LIMIT))).is_err());
    }

    #[test]
    fn a_bomb_stops_at_the_cap() {
        let mut gz = GzEncoder::new(Vec::new(), Compression::best());
        gz.write_all(&vec![b' '; DECODED_MAX + 10]).unwrap();
        let s = format!("z1:{}", base64::engine::general_purpose::STANDARD.encode(gz.finish().unwrap()));
        assert!(decode(&s).unwrap_err().contains("too big"));
    }
}
