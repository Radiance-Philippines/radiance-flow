//! Parses the `FLOW_OUTPUT` file: GitHub Actions' `$GITHUB_OUTPUT` style.
//!
//! ```text
//! key=value
//! multi<<EOF
//! line one
//! line two
//! EOF
//! ```

use std::collections::BTreeMap;

/// Flow keeps at most 64 KB of outputs per job.
pub const OUTPUTS_MAX: usize = 64 * 1024;

/// Parses the file's text. Lines that are neither `key=value` nor `key<<DELIM` are ignored; the last write of a key wins.
pub fn parse_outputs(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut lines = text.lines().map(|l| l.strip_suffix('\r').unwrap_or(l));
    while let Some(line) = lines.next() {
        let eq = line.find('=');
        let heredoc = line.find("<<");
        match (eq, heredoc) {
            (_, Some(h)) if eq.is_none_or(|e| h < e) => {
                let (key, delim) = (&line[..h], &line[h + 2..]);
                if key.is_empty() || delim.is_empty() {
                    continue;
                }
                let mut value = Vec::new();
                for l in lines.by_ref() {
                    if l == delim {
                        break;
                    }
                    value.push(l);
                }
                out.insert(key.to_string(), value.join("\n"));
            }
            (Some(e), _) if e > 0 => {
                out.insert(line[..e].to_string(), line[e + 1..].to_string());
            }
            _ => {}
        }
    }
    out
}

/// The total size Flow counts: keys plus values.
pub fn outputs_size(o: &BTreeMap<String, String>) -> usize {
    o.iter().map(|(k, v)| k.len() + v.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_lines() {
        let o = parse_outputs("a=1\nb=two words\nc=\nd=x=y\n\nnoise\n=novalue\n");
        assert_eq!(o["a"], "1");
        assert_eq!(o["b"], "two words");
        assert_eq!(o["c"], "");
        assert_eq!(o["d"], "x=y");
        assert_eq!(o.len(), 4);
    }

    #[test]
    fn multiline() {
        let o = parse_outputs("before=1\nlog<<EOF\nline1\n\nline3 = x\nEOF\nafter=2\n");
        assert_eq!(o["log"], "line1\n\nline3 = x");
        assert_eq!(o["before"], "1");
        assert_eq!(o["after"], "2");
    }

    #[test]
    fn custom_delimiter_crlf_and_last_wins() {
        let o = parse_outputs("k<<END_9\r\na\r\nEOF\r\nEND_9\r\nk2=a\r\nk2=b\r\n");
        assert_eq!(o["k"], "a\nEOF");
        assert_eq!(o["k2"], "b");
    }

    #[test]
    fn unterminated_heredoc_takes_the_rest() {
        let o = parse_outputs("k<<EOF\nx\ny");
        assert_eq!(o["k"], "x\ny");
    }

    #[test]
    fn equals_before_heredoc_marker_is_a_plain_pair() {
        let o = parse_outputs("a=b<<EOF\n");
        assert_eq!(o["a"], "b<<EOF");
    }

    #[test]
    fn size() {
        assert_eq!(outputs_size(&parse_outputs("ab=cd\nx=y\n")), 6);
    }
}
