//! Tiny glob: `*` and `?` inside one path component; hidden files only match a pattern that starts with a dot.
use std::path::PathBuf;

use crate::{Ctx, safe_rel};

fn matches(p: &[char], s: &[char]) -> bool {
    match p.split_first() {
        None => s.is_empty(),
        Some(('*', rest)) => (0..=s.len()).any(|i| matches(rest, &s[i..])),
        Some(('?', rest)) => !s.is_empty() && matches(rest, &s[1..]),
        Some((c, rest)) => s.first() == Some(c) && matches(rest, &s[1..]),
    }
}

/// The paths a whitespace-separated list of patterns names, sorted per pattern, without duplicates.
/// A pattern with no match is an error.
pub fn expand(ctx: &Ctx, patterns: &str) -> Result<Vec<PathBuf>, String> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut any = false;
    for pat in patterns.split_whitespace() {
        any = true;
        safe_rel("path", pat)?;
        let mut cur = vec![ctx.cwd.clone()];
        for comp in pat.split('/').filter(|c| !c.is_empty() && *c != ".") {
            let mut next = Vec::new();
            for base in &cur {
                if comp.contains(['*', '?']) {
                    let pc: Vec<char> = comp.chars().collect();
                    let Ok(rd) = std::fs::read_dir(base) else { continue };
                    let mut names: Vec<String> = rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
                    names.sort();
                    for n in names {
                        let nc: Vec<char> = n.chars().collect();
                        if (!n.starts_with('.') || comp.starts_with('.')) && matches(&pc, &nc) {
                            next.push(base.join(n));
                        }
                    }
                } else {
                    let p = base.join(comp);
                    if p.exists() {
                        next.push(p);
                    }
                }
            }
            cur = next;
        }
        if cur.is_empty() {
            return Err(format!("no file matches '{pat}'"));
        }
        for p in cur {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    if !any {
        return Err("no files given".into());
    }
    Ok(out)
}
