//! Artifacts (docs/STEPS.md, `upload-artifact`): one `.html` file per entry, kept on the runner's disk.
//!
//! The step lists what it found in the one-line output `flow.artifacts` (a JSON array of [`Entry`]); the worker copies
//! the files to its artifact folder and rewrites the output with the final `key`; Flow keeps only that metadata. The
//! rules (what is accepted, how names are cleaned, where a file lives) are here so the step, the worker and Flow
//! agree on them.
use serde::{Deserialize, Serialize};

/// The output key.
pub const OUTPUT_KEY: &str = "flow.artifacts";
/// The largest file (owner, 2026-11-23: 50 MB each).
pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// The most artifacts one run keeps (10 per run).
pub const MAX_PER_RUN: usize = 10;
/// How long a run's artifacts are kept.
pub const KEEP_DAYS: i64 = 30;
/// The longest name or folder part.
pub const MAX_PART: usize = 80;

/// One artifact. The step fills `name`, `path` (relative to the workspace), `size` and `sha256`; the worker answers with
/// `name`, `size`, `sha256` and `key` (`path` empty).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Entry {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
}

/// Only `.html` is accepted (not `.htm`, not `.html.txt`, not a file with no extension).
pub fn is_html_name(file_name: &str) -> bool {
    file_name.len() > ".html".len() && file_name.to_ascii_lowercase().ends_with(".html")
}

/// An artifact's name from a file name or a chosen name: the `.html` is cut, anything but `[A-Za-z0-9._-]` becomes `-`,
/// leading dots go, at most [`MAX_PART`] characters. Empty after cleaning is an error.
pub fn clean_name(raw: &str) -> Result<String, String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let base = if is_html_name(base) { &base[..base.len() - 5] } else { base };
    let s: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    let s = s.trim_start_matches('.').chars().take(MAX_PART).collect::<String>();
    if s.is_empty() || s.chars().all(|c| matches!(c, '.' | '-')) {
        return Err(format!("artifact name '{raw}' has nothing usable in it (letters, digits, . _ -)"));
    }
    Ok(s)
}

/// A pipeline name as one folder name: a readable prefix (cleaned, at most 40 characters) and `-` and 16 hex digits of
/// the SHA-256 of the EXACT name. The cleaning loses information (`a b` and `a_b` look alike, a long name is cut), so the
/// hash is what keeps two pipelines apart; the prefix is only for people reading the folder.
pub fn clean_pipeline(raw: &str) -> String {
    let s: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    let s: String = s.trim_start_matches('.').chars().take(40).collect();
    let s = if s.is_empty() { "pipeline".to_owned() } else { s };
    let h = ring::digest::digest(&ring::digest::SHA256, raw.as_bytes());
    let hex: String = h.as_ref().iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{s}-{hex}")
}

/// Is this a folder name [`clean_pipeline`] could have made (the shape only: the alphabet, no leading dot)?
fn pipeline_segment(p: &str) -> bool {
    !p.is_empty() && p.len() <= MAX_PART && !p.starts_with('.') && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `<pipeline>/<run number>/<name>.html`: where a file lives under the artifact root.
pub fn key(pipeline: &str, number: i64, name: &str) -> String {
    format!("{}/{}/{}.html", clean_pipeline(pipeline), number.max(0), name)
}

/// Checks a key as a request path: three parts, a clean pipeline, digits, a clean name ending in `.html`.
pub fn valid_key(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    let [p, n, f] = parts.as_slice() else { return false };
    pipeline_segment(p)
        && !n.is_empty()
        && n.len() <= 12
        && n.bytes().all(|b| b.is_ascii_digit())
        && is_html_name(f)
        && clean_name(f).is_ok_and(|c| format!("{c}.html") == *f)
}

/// Size and kind of one file a step wants to upload.
pub fn check_file(file_name: &str, size: u64) -> Result<(), String> {
    if !is_html_name(file_name) {
        return Err(format!("'{file_name}' is not an .html file: only .html files can be uploaded as artifacts"));
    }
    if size > MAX_FILE_BYTES {
        return Err(format!("'{file_name}' is {} MB; an artifact may be at most {} MB", size.div_ceil(1024 * 1024), MAX_FILE_BYTES / 1024 / 1024));
    }
    Ok(())
}

pub fn encode(entries: &[Entry]) -> Result<String, String> {
    serde_json::to_string(entries).map_err(|e| e.to_string())
}

pub fn decode(text: &str) -> Result<Vec<Entry>, String> {
    if text.len() > 64 * 1024 {
        return Err("flow.artifacts is too big".into());
    }
    let v: Vec<Entry> = serde_json::from_str(text).map_err(|e| format!("flow.artifacts is not valid: {e}"))?;
    if v.len() > MAX_PER_RUN {
        return Err(format!("{} artifacts; at most {MAX_PER_RUN} per run", v.len()));
    }
    Ok(v)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn only_html() {
        assert!(is_html_name("evidence.html") && is_html_name("A.HTML"));
        assert!(!is_html_name("a.htm") && !is_html_name("a.html.txt") && !is_html_name(".html") && !is_html_name("a.png"));
        assert!(check_file("shot.png", 1).unwrap_err().contains("only .html"));
        assert!(check_file("a.html", MAX_FILE_BYTES).is_ok());
        assert!(check_file("a.html", MAX_FILE_BYTES + 1).unwrap_err().contains("at most 50 MB"));
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("evidence.html").unwrap(), "evidence");
        assert_eq!(clean_name("../../etc/passwd.html").unwrap(), "passwd");
        assert_eq!(clean_name("my report (1).html").unwrap(), "my-report--1-");
        assert_eq!(clean_name(".hidden.html").unwrap(), "hidden");
        assert!(clean_name("...").is_err());
        assert!(clean_name("").is_err());
        assert_eq!(clean_name(&"a".repeat(300)).unwrap().len(), MAX_PART);
        assert!(clean_pipeline("../x y").starts_with("_x_y-"));
        assert!(clean_pipeline("...").starts_with("pipeline-"));
        assert!(clean_pipeline("826 ci/prod").starts_with("826_ci_prod-"));
        assert!(pipeline_segment(&clean_pipeline("../../etc")) && !clean_pipeline("../../etc").contains('/'));
    }

    #[test]
    fn keys() {
        let k = key("826 ci", 12, "evidence");
        assert!(k.starts_with("826_ci-") && k.ends_with("/12/evidence.html"), "{k}");
        assert!(valid_key(&k));
        assert!(valid_key("826_ci-0123456789abcdef/12/evidence.html"));
        for bad in ["../12/a.html", "p/../a.html", "p/1/a.txt", "p/x/a.html", "p/1/../a.html", "p//a.html", "/p/1/a.html", "p/1/a/b.html", "p/1/.a.html", "p/1/a b.html"] {
            assert!(!valid_key(bad), "{bad}");
        }
    }

    #[test]
    fn two_pipelines_never_share_a_folder() {
        // names that clean to the same text, a name cut at 40 characters, dots and slashes
        let names = ["a b", "a_b", "a/b", "a.b", &"x".repeat(60), &format!("{}y", "x".repeat(60)), "..", "...", "", "pipeline", "CI", "ci"];
        let mut seen = std::collections::HashSet::new();
        for n in names {
            let c = clean_pipeline(n);
            assert!(pipeline_segment(&c), "{n:?} -> {c}");
            assert!(seen.insert(c.clone()), "{n:?} collides: {c}");
        }
        assert_eq!(clean_pipeline("a b"), clean_pipeline("a b"), "the same name is always the same folder");
        // two names that differ only in case are different folders too (a case-insensitive disk is not assumed)
        assert_ne!(key("CI", 1, "n"), key("ci", 1, "n"));
    }

    #[test]
    fn wire_roundtrip_and_limits() {
        let e = Entry { name: "a".into(), path: "out/a.html".into(), size: 3, sha256: "ab".into(), key: String::new() };
        let t = encode(std::slice::from_ref(&e)).unwrap();
        assert_eq!(decode(&t).unwrap(), vec![e.clone()]);
        let many = encode(&vec![e; MAX_PER_RUN + 1]).unwrap();
        assert!(decode(&many).unwrap_err().contains("at most 10"));
        assert!(decode("nope").is_err());
    }
}
