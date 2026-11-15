//! Typed parameters: what Flow may pass, checked against the job's definition in worker.toml.
//! Error texts name the parameter, never its value (it may be a secret).

use std::collections::HashMap;

use serde_json::Value;

use crate::config::{JobConfig, ParamConfig, ParamType};

const STRING_MAX: usize = 4096;

/// One accepted parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    /// What goes in `FLOW_PARAM_<NAME>`.
    pub value: String,
    /// What goes in `FLOW_PARAMS` (typed).
    pub json: Value,
}

/// Checks the given parameters; unknown ones, missing required ones and bad values are errors.
pub fn validate_params<S: std::hash::BuildHasher>(
    job: &JobConfig,
    given: &HashMap<String, String, S>,
) -> Result<Vec<Param>, String> {
    let mut unknown: Vec<&String> = given.keys().filter(|k| !job.params.contains_key(*k)).collect();
    unknown.sort();
    if let Some(k) = unknown.first() {
        return Err(format!("unknown param '{k}'"));
    }
    let mut out = Vec::new();
    for (name, def) in &job.params {
        match given.get(name) {
            None if def.required => return Err(format!("missing required param '{name}'")),
            None => {}
            Some(v) => out.push(check(name, def, v)?),
        }
    }
    Ok(out)
}

fn check(name: &str, def: &ParamConfig, v: &str) -> Result<Param, String> {
    if v.contains('\0') {
        return Err(format!("param '{name}' contains a NUL byte"));
    }
    let json = match def.kind {
        ParamType::String => {
            if v.len() > STRING_MAX {
                return Err(format!("param '{name}' is longer than {STRING_MAX} bytes"));
            }
            let ok = def.regex.as_ref().is_some_and(|re| re.is_match(v));
            if !ok {
                return Err(format!("param '{name}' does not match its pattern"));
            }
            Value::from(v)
        }
        ParamType::Int => {
            let n: i64 = v.parse().map_err(|_| format!("param '{name}' is not an integer"))?;
            if def.min.is_some_and(|m| n < m) || def.max.is_some_and(|m| n > m) {
                return Err(format!("param '{name}' is out of range"));
            }
            Value::from(n)
        }
        ParamType::Bool => match v {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => return Err(format!("param '{name}' must be true or false")),
        },
        ParamType::Choice => {
            if !def.choices.iter().any(|c| c == v) {
                return Err(format!("param '{name}' is not one of its choices"));
            }
            Value::from(v)
        }
    };
    let value = match &json {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    Ok(Param { name: name.to_string(), value, json })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn job() -> JobConfig {
        let cfg = Config::parse(
            r#"
url = "http://h:1"
token_file = "/t"
[[job]]
name = "j"
command = ["/bin/true"]
user = "u"
[job.params.day]
type = "string"
pattern = '\d{4}-\d{2}-\d{2}'
[job.params.n]
type = "int"
min = 1
max = 10
[job.params.dry]
type = "bool"
[job.params.mode]
type = "choice"
choices = ["full", "incr"]
required = true
"#,
        )
        .unwrap();
        cfg.jobs[0].clone()
    }

    fn given(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    #[test]
    fn accepts_valid_and_types_json() {
        let p = validate_params(&job(), &given(&[("day", "2026-11-16"), ("n", "5"), ("dry", "true"), ("mode", "full")])).unwrap();
        let by = |n: &str| p.iter().find(|x| x.name == n).unwrap().clone();
        assert_eq!(by("day").value, "2026-11-16");
        assert_eq!(by("n").json, Value::from(5));
        assert_eq!(by("n").value, "5");
        assert_eq!(by("dry").json, Value::Bool(true));
        assert_eq!(by("mode").json, Value::from("full"));
    }

    #[test]
    fn optional_may_be_absent_required_may_not() {
        assert_eq!(validate_params(&job(), &given(&[("mode", "incr")])).unwrap().len(), 1);
        assert!(validate_params(&job(), &given(&[])).unwrap_err().contains("missing required param 'mode'"));
    }

    #[test]
    fn refuses_unknown_and_bad_values_without_echoing_them() {
        let e = validate_params(&job(), &given(&[("mode", "full"), ("extra", "x")])).unwrap_err();
        assert!(e.contains("unknown param 'extra'"));
        for (k, v) in [
            ("day", "2026-11-16; rm -rf /"),
            ("day", "x2026-11-16"),
            ("day", "2026-11-16\n"),
            ("n", "0"),
            ("n", "11"),
            ("n", "five"),
            ("dry", "yes"),
            ("mode", "weekly"),
        ] {
            let e = validate_params(&job(), &given(&[("mode", "full"), (k, v)])).unwrap_err();
            assert!(e.contains(k), "{k}={v}: {e}");
            assert!(!e.contains(v) || v.len() < 2, "the value leaked: {e}");
        }
        assert!(validate_params(&job(), &given(&[("mode", "fu\0ll")])).is_err());
    }

    #[test]
    fn string_pattern_is_a_full_match() {
        let j = job();
        assert!(validate_params(&j, &given(&[("mode", "full"), ("day", "2026-11-16-extra")])).is_err());
    }
}
