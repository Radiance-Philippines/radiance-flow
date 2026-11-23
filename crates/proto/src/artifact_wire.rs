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

/// A pipeline name as one folder name (same alphabet, never empty, never starts with a dot).
pub fn clean_pipeline(raw: &str) -> String {
    let s: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    let s: String = s.trim_start_matches('.').chars().take(MAX_PART).collect();
    if s.is_empty() { "pipeline".into() } else { s }
}

/// `<pipeline>/<run number>/<name>.html`: where a file lives under the artifact root.
pub fn key(pipeline: &str, number: i64, name: &str) -> String {
    format!("{}/{}/{}.html", clean_pipeline(pipeline), number.max(0), name)
}

/// Checks a key as a request path: three parts, a clean pipeline, digits, a clean name ending in `.html`.
pub fn valid_key(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    let [p, n, f] = parts.as_slice() else { return false };
    !p.is_empty()
        && clean_pipeline(p) == *p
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
        assert_eq!(clean_pipeline("../x y"), "_x_y");
        assert_eq!(clean_pipeline("..."), "pipeline");
        assert_eq!(clean_pipeline("826 ci/prod"), "826_ci_prod");
    }

    #[test]
    fn keys() {
        assert_eq!(key("826 ci", 12, "evidence"), "826_ci/12/evidence.html");
        assert!(valid_key("826_ci/12/evidence.html"));
        for bad in ["../12/a.html", "p/../a.html", "p/1/a.txt", "p/x/a.html", "p/1/../a.html", "p//a.html", "/p/1/a.html", "p/1/a/b.html", "p/1/.a.html", "p/1/a b.html"] {
            assert!(!valid_key(bad), "{bad}");
        }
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
