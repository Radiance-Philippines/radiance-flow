//! Run parameters: defaults, type checks and the hash an approval is tied to.

use std::collections::BTreeMap;

use regex::RegexBuilder;
use ring::digest;

use crate::def::{ParamDef, ParamType, PipelineDef};
use crate::error::Error;

/// Is `value` a legal value for this param (type, choices, pattern)?
pub(crate) fn check_value(p: &ParamDef, value: &str) -> Result<(), String> {
    match p.kind {
        ParamType::String => {
            if let Some(pattern) = &p.pattern {
                let re = RegexBuilder::new(pattern)
                    .size_limit(1 << 20)
                    .build()
                    .map_err(|e| format!("invalid pattern `{pattern}`: {e}"))?;
                if !re.is_match(value) {
                    return Err(format!("value `{value}` does not match pattern `{pattern}`"));
                }
            }
            Ok(())
        }
        ParamType::Int => {
            value.parse::<i64>().map(|_| ()).map_err(|_| format!("value `{value}` is not an integer"))
        }
        ParamType::Bool => {
            if value == "true" || value == "false" {
                Ok(())
            } else {
                Err(format!("value `{value}` is not a bool (true or false)"))
            }
        }
        ParamType::Choice => {
            if p.choices.iter().any(|c| c == value) {
                Ok(())
            } else {
                Err(format!("value `{value}` is not one of [{}]", p.choices.join(", ")))
            }
        }
    }
}

/// Apply defaults, check required, type, choices and pattern, and refuse unknown params.
///
/// A required string must be present and non-empty. An optional string without a default resolves to `""`.
pub fn resolve_params(
    def: &PipelineDef,
    given: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, Vec<Error>> {
    let mut errors = Vec::new();
    let mut out = BTreeMap::new();
    for name in given.keys() {
        if !def.params.contains_key(name) {
            errors.push(Error::new(format!("unknown param `{name}`")));
        }
    }
    for (name, p) in &def.params {
        let line = def.param_line(name);
        let value = match given.get(name) {
            Some(v) if !(p.required && p.kind == ParamType::String && v.is_empty()) => v.clone(),
            _ if p.required => {
                errors.push(Error::at(line, format!("param `{name}` is required")));
                continue;
            }
            _ => match (&p.default, p.kind) {
                (Some(d), _) => d.clone(),
                (None, ParamType::String) => String::new(),
                (None, kind) => {
                    errors.push(Error::at(line, format!("param `{name}` ({kind}) has no value and no default")));
                    continue;
                }
            },
        };
        if let Err(e) = check_value(p, &value) {
            errors.push(Error::at(line, format!("param `{name}`: {e}")));
            continue;
        }
        out.insert(name.clone(), value);
    }
    if errors.is_empty() { Ok(out) } else { Err(errors) }
}

/// Hex SHA-256 over a canonical encoding of the resolved params: a version tag, then for every key in sorted order
/// the key and the value, each as a big-endian u64 length followed by the bytes.
pub fn params_hash(resolved: &BTreeMap<String, String>) -> String {
    let mut ctx = digest::Context::new(&digest::SHA256);
    ctx.update(b"radiance-flow/params/v1\0");
    ctx.update(&(resolved.len() as u64).to_be_bytes());
    for (k, v) in resolved {
        for s in [k, v] {
            ctx.update(&(s.len() as u64).to_be_bytes());
            ctx.update(s.as_bytes());
        }
    }
    hex::encode(ctx.finish())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::def::parse;

    const Y: &str = "name: p
params:
  day: { type: string, default: \"\", pattern: '^(\\d{4}-\\d{2}-\\d{2})?$' }
  dry_run: { type: bool, default: \"false\" }
  target: { type: choice, choices: [demo, shops], required: true }
  limit: { type: int, default: \"10\" }
steps:
  a: { job: j }
";

    fn given(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn defaults_applied() {
        let def = parse(Y).unwrap();
        let r = resolve_params(&def, &given(&[("target", "demo")])).unwrap();
        assert_eq!(r["day"], "");
        assert_eq!(r["dry_run"], "false");
        assert_eq!(r["limit"], "10");
        assert_eq!(r["target"], "demo");
    }

    #[test]
    fn errors_are_collected() {
        let def = parse(Y).unwrap();
        let errs = resolve_params(
            &def,
            &given(&[("day", "tomorrow"), ("dry_run", "yes"), ("limit", "ten"), ("target", "moon"), ("zzz", "1")]),
        )
        .unwrap_err();
        let text: Vec<String> = errs.iter().map(ToString::to_string).collect();
        assert_eq!(errs.len(), 5, "{text:?}");
        assert!(text.iter().any(|e| e.contains("unknown param `zzz`")));
        assert!(text.iter().any(|e| e.contains("does not match pattern")));
        assert!(text.iter().any(|e| e.contains("not a bool")));
        assert!(text.iter().any(|e| e.contains("not an integer")));
        assert!(text.iter().any(|e| e.contains("not one of [demo, shops]")));
    }

    #[test]
    fn required_missing() {
        let def = parse(Y).unwrap();
        let errs = resolve_params(&def, &given(&[])).unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("`target` is required"));
        assert_eq!(errs[0].line, Some(5));
    }

    #[test]
    fn hash_is_stable_and_sensitive() {
        let a = params_hash(&given(&[("a", "1"), ("b", "2")]));
        assert_eq!(a, params_hash(&given(&[("b", "2"), ("a", "1")])));
        assert_eq!(a.len(), 64);
        assert_ne!(a, params_hash(&given(&[("a", "1"), ("b", "3")])));
        // length prefixes: moving a character between key and value changes the hash
        assert_ne!(params_hash(&given(&[("ab", "c")])), params_hash(&given(&[("a", "bc")])));
        assert_ne!(params_hash(&given(&[])), params_hash(&given(&[("", "")])));
    }
}
