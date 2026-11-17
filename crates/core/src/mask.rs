//! Secret masking (issue #24).
//!
//! A job that is given a secret must never leave it behind in anything Flow stores or emits for that job: its log
//! chunks and live events, the final output tail, step outputs, error texts and GitHub check-run summaries. Every
//! occurrence of a secret value becomes `***`.
//!
//! Rules (documented here because they are a deliberate trade-off):
//! * A value shorter than [`MIN_SECRET_LEN`] bytes is **not** masked: masking `1` or `ab` would wipe ordinary text
//!   from every log. Such a value is a poor secret anyway.
//! * Only the exact value is masked. A transformed copy (base64, URL-encoded, split with a separator) is not.
//! * The longest secret wins where two overlap at one position.
//!
//! A secret's value never reaches the database as such: a pipeline step's job spec is stored with a
//! [`sentinel`] where the secret goes, and the real value is put in only at the moment the job is handed to a runner
//! (see `Engine::arm_picks`). The mask set lives in memory next to the lease and is rebuilt from the secret store
//! whenever a lease is (re)created, including after a restart.
use std::collections::BTreeMap;
use std::sync::Arc;

/// What a masked value is replaced with.
pub const MASK: &str = "***";
/// Values shorter than this many bytes are not masked.
pub const MIN_SECRET_LEN: usize = 4;

const OPEN: &str = "\u{27e6}flow-secret:";
const CLOSE: &str = "\u{27e7}";

/// The placeholder stored in a job spec in place of the secret called `name`.
#[must_use]
pub fn sentinel(name: &str) -> String {
    format!("{OPEN}{name}{CLOSE}")
}

/// True when `s` holds at least one placeholder.
#[must_use]
pub fn has_sentinel(s: &str) -> bool {
    s.contains(OPEN)
}

/// Replaces each placeholder in `s` by `f(name)` (an unknown name gives `None`: the placeholder is dropped).
fn replace_sentinels(s: &str, mut f: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i]);
        let after = &rest[i + OPEN.len()..];
        if let Some(j) = after.find(CLOSE) {
            if let Some(v) = f(&after[..j]) {
                out.push_str(&v);
            }
            rest = &after[j + CLOSE.len()..];
        } else {
            out.push_str(&rest[i..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// The names of the placeholders in `s`.
#[must_use]
pub fn sentinel_names(s: &str) -> Vec<String> {
    let mut names = Vec::new();
    replace_sentinels(s, |n| {
        names.push(n.to_owned());
        None
    });
    names
}

/// `s` with each placeholder replaced by its secret from `secrets` (by the exact name).
#[must_use]
pub fn fill(s: &str, secrets: &BTreeMap<String, String>) -> String {
    replace_sentinels(s, |n| secrets.get(n).cloned())
}

/// `s` with each placeholder replaced by `***` (for places that must show a secret was there: run outputs).
#[must_use]
pub fn scrub_sentinels(s: &str) -> String {
    replace_sentinels(s, |_| Some(MASK.to_owned()))
}

/// The set of secret values to hide.
#[derive(Debug, Default)]
pub struct Masker {
    /// Longest first.
    secrets: Vec<Vec<u8>>,
}

impl Masker {
    /// Builds a masker; values shorter than [`MIN_SECRET_LEN`] bytes are left out, duplicates are folded.
    pub fn new<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut v: Vec<Vec<u8>> =
            values.into_iter().map(|s| s.as_ref().as_bytes().to_vec()).filter(|b| b.len() >= MIN_SECRET_LEN).collect();
        v.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        v.dedup();
        Self { secrets: v }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }

    /// The length of the longest secret (0 = none).
    #[must_use]
    pub fn max_len(&self) -> usize {
        self.secrets.first().map_or(0, Vec::len)
    }

    /// A match of a whole secret at the start of `at`: its length.
    fn full_match(&self, at: &[u8]) -> Option<usize> {
        self.secrets.iter().find(|s| at.starts_with(s)).map(Vec::len)
    }

    /// True when `at` (shorter than the secret) could be the start of a secret that the next chunk completes.
    fn partial_match(&self, at: &[u8]) -> bool {
        self.secrets.iter().any(|s| at.len() < s.len() && s.starts_with(at))
    }

    /// `data` with every secret replaced (nothing is held back: use it on a complete text).
    #[must_use]
    pub fn mask_bytes(&self, data: &[u8]) -> Vec<u8> {
        self.scan(data, false).0
    }

    /// `text` with every secret replaced.
    #[must_use]
    pub fn mask_str(&self, text: &str) -> String {
        if self.is_empty() {
            return text.to_owned();
        }
        String::from_utf8_lossy(&self.mask_bytes(text.as_bytes())).into_owned()
    }

    /// Masks every value of a map (keys are left alone).
    #[must_use]
    pub fn mask_map(&self, m: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        m.iter().map(|(k, v)| (k.clone(), self.mask_str(v))).collect()
    }

    /// One pass. With `hold`, a tail that could be the start of a secret is returned unemitted (at most the longest
    /// secret's length minus one byte).
    fn scan(&self, data: &[u8], hold: bool) -> (Vec<u8>, Vec<u8>) {
        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        while i < data.len() {
            let rest = &data[i..];
            if let Some(n) = self.full_match(rest) {
                out.extend_from_slice(MASK.as_bytes());
                i += n;
            } else if hold && self.partial_match(rest) {
                return (out, rest.to_vec());
            } else {
                out.push(data[i]);
                i += 1;
            }
        }
        (out, Vec::new())
    }
}

/// Masks a log as it arrives in chunks. A value split across two chunks is caught: the tail of a chunk that could
/// begin a secret (never more than the longest secret minus one byte) is held back and joined to the next chunk.
#[derive(Debug)]
pub struct StreamMask {
    masker: Arc<Masker>,
    carry: Vec<u8>,
}

impl StreamMask {
    #[must_use]
    pub fn new(masker: Arc<Masker>) -> Self {
        Self { masker, carry: Vec::new() }
    }

    #[must_use]
    pub fn masker(&self) -> &Arc<Masker> {
        &self.masker
    }

    /// The masked bytes that are safe to store and emit now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.masker.is_empty() {
            return chunk.to_vec();
        }
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(chunk);
        let (out, carry) = self.masker.scan(&buf, true);
        self.carry = carry;
        out
    }

    /// The held-back tail once the log is over (it can no longer become a whole secret).
    pub fn finish(&mut self) -> Vec<u8> {
        let tail = std::mem::take(&mut self.carry);
        self.masker.mask_bytes(&tail)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn m(v: &[&str]) -> Arc<Masker> {
        Arc::new(Masker::new(v.iter().copied()))
    }

    #[test]
    fn masks_every_occurrence_and_short_values_are_left() {
        let k = Masker::new(["hunter2!", "abc", ""]);
        assert_eq!(k.mask_str("a hunter2! b hunter2!"), "a *** b ***");
        assert_eq!(k.mask_str("abc stays"), "abc stays", "under 4 bytes is not masked");
        assert_eq!(Masker::new(["abcd"]).mask_str("abcd"), "***", "4 bytes is");
    }

    #[test]
    fn the_longest_secret_wins() {
        let k = Masker::new(["token", "token-long"]);
        assert_eq!(k.mask_str("x token-long y"), "x *** y");
    }

    #[test]
    fn a_value_split_across_chunks_is_masked_and_nothing_is_held_needlessly() {
        let mut s = StreamMask::new(m(&["s3cr3t-value"]));
        let mut all = Vec::new();
        for c in ["line one\nthe val", "ue is s3cr", "3t-val", "ue ok\n", "end"] {
            all.extend(s.push(c.as_bytes()));
        }
        all.extend(s.finish());
        assert_eq!(String::from_utf8(all).unwrap(), "line one\nthe value is *** ok\nend");
        let mut s = StreamMask::new(m(&["s3cr3t-value"]));
        assert_eq!(s.push(b"plain text"), b"plain text", "no secret prefix at the end: nothing is held");
        assert_eq!(s.push(b"s3cr"), b"", "a possible prefix is held");
        assert_eq!(s.finish(), b"s3cr");
    }

    #[test]
    fn every_split_point_is_masked() {
        let text = "xx s3cr3t-value yy s3cr3t-value";
        for cut in 0..=text.len() {
            let mut s = StreamMask::new(m(&["s3cr3t-value"]));
            let mut out = s.push(&text.as_bytes()[..cut]);
            out.extend(s.push(&text.as_bytes()[cut..]));
            out.extend(s.finish());
            assert_eq!(String::from_utf8(out).unwrap(), "xx *** yy ***", "cut at {cut}");
        }
    }

    #[test]
    fn sentinels_round_trip() {
        let t = format!("a {} b {} c {}", sentinel("tok"), sentinel("OTHER"), sentinel("gone"));
        assert!(has_sentinel(&t));
        assert_eq!(sentinel_names(&t), ["tok", "OTHER", "gone"]);
        let secrets: BTreeMap<String, String> = [("tok".to_owned(), "T0K".to_owned()), ("OTHER".to_owned(), "o".to_owned())].into();
        assert_eq!(fill(&t, &secrets), "a T0K b o c ");
        assert_eq!(scrub_sentinels(&t), "a *** b *** c ***");
        assert_eq!(fill("no placeholder", &secrets), "no placeholder");
    }
}
