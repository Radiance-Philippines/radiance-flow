//! token, doctor, backup, export, import.
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use radiance_flow_server::config::{AppsToml, FlowToml};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OpenFlags};

pub fn token_new(app: &str, name: &str, scopes: &str) {
    let mut b = [0u8; 32];
    let _ = SystemRandom::new().fill(&mut b);
    let token = hex::encode(b);
    let hash = radiance_flow_core::sha256_hex(&token);
    let scopes: Vec<String> = scopes.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("\"{s}\"")).collect();
    println!("token (give it to the app once; Flow keeps only the hash):\n  {token}\n");
    println!("apps.toml:\n[[token]]\napp = \"{app}\"\nname = \"{name}\"\nsha256 = \"{hash}\"\nscopes = [{}]", scopes.join(", "));
}

/// A sign-in link for Flow's web app, signed with `[web] handoff_secret_file` like the admin signs its own: valid two
/// minutes, once.
pub fn web_handoff(config: &Path, name: &str, role: &str, user: &str) -> Result<(), String> {
    let flow = FlowToml::load(config)?;
    let web = flow.web.ok_or("no [web] section in the config")?;
    if role != "owner" && role != "staff" {
        return Err("role: owner or staff".into());
    }
    let secret = radiance_flow_server::config::read_secret(&web.handoff_secret_file).map_err(|e| e.to_string())?;
    let mut nonce = [0u8; 16];
    let _ = SystemRandom::new().fill(&mut nonce);
    let e = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) + 120;
    let body = serde_json::json!({"u": user, "n": name, "r": role, "e": e, "j": hex::encode(nonce)}).to_string();
    println!("/auth/handoff?t={}", radiance_flow_events::ticket::sign_ticket(&body, secret.as_bytes()));
    Ok(())
}

pub fn token_hash() -> Result<(), String> {
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
    println!("{}", radiance_flow_core::sha256_hex(s.trim()));
    Ok(())
}

fn check_secret(path: &Path, what: &str, problems: &mut Vec<String>) {
    match std::fs::metadata(path) {
        Ok(m) => {
            if m.permissions().mode() & 0o077 != 0 {
                problems.push(format!("{what} {} is readable by group/others (chmod 600)", path.display()));
            }
        }
        Err(e) => problems.push(format!("{what} {}: {e}", path.display())),
    }
}

/// `radiance-flow secrets-key new`: a new key file (0600, never overwritten). The key is not printed.
pub fn secrets_key_new(out: &Path) -> Result<(), String> {
    radiance_flow_core::SecretKey::write_new(out)?;
    println!("wrote {} (mode 0600). The key is not shown. Keep a copy somewhere safe: without it the saved secrets can't be read.", out.display());
    println!("flow.toml:\n[secrets_store]\nkey_file = \"{}\"", out.display());
    Ok(())
}

/// `radiance-flow secrets move-scope --from pipeline:posv3-config --to group:smtp-hello`: see
/// `radiance_flow_core::secrets::move_scope`. Prints names only, never a value.
pub fn secrets_move_scope(config: &Path, from: &str, to: &str) -> Result<(), String> {
    let flow = FlowToml::load(config)?;
    let cfg = flow.engine_config()?;
    let moved = radiance_flow_core::secrets::move_scope_in_db(&flow.db, cfg.secret_key.as_ref(), from, to, "cli").map_err(|e| e.to_string())?;
    if moved.group_created {
        println!("created group {to}");
    }
    for n in &moved.secrets {
        println!("moved secret   {n}  {from} -> {to}");
    }
    for n in &moved.variables {
        println!("moved variable {n}  {from} -> {to}");
    }
    for n in &moved.kept {
        println!("kept           {n}  (already in {to}; left as it is)");
    }
    println!("{} secret(s) and {} variable(s) moved, {} kept.", moved.secrets.len(), moved.variables.len(), moved.kept.len());
    Ok(())
}

pub fn doctor(config: &Path) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut ok = Vec::new();
    let flow = FlowToml::load(config)?;
    ok.push(format!("config {}", config.display()));
    match AppsToml::load(&flow.apps) {
        Ok(a) => {
            ok.push(format!("apps {} ({} tokens, {} ticket keys)", flow.apps.display(), a.token.len(), a.ticket.len()));
            check_secret(&flow.apps, "apps.toml", &mut problems);
            for t in &a.ticket {
                check_secret(&t.secret_file, "ticket secret", &mut problems);
            }
            for t in &a.token {
                if t.sha256.len() != 64 || !t.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                    problems.push(format!("token {}/{}: sha256 must be 64 hex characters", t.app, t.name));
                }
            }
        }
        Err(e) => problems.push(e),
    }
    if let Some(p) = &flow.compat.secret_file {
        check_secret(p, "live secret", &mut problems);
        if radiance_flow_server::config::read_secret(p).is_ok_and(|s| s.len() < 32) {
            problems.push("the live secret is shorter than 32 characters".into());
        }
    }
    if let Some(p) = &flow.github_token_file {
        check_secret(p, "GitHub token", &mut problems);
    }
    match flow.engine_config() {
        Ok(c) => ok.push(if c.secret_key.is_some() { "secrets store key loaded".to_string() } else { "secrets store: no key (secrets can't be saved in the web app)".to_string() }),
        Err(e) => problems.push(e),
    }
    if flow.db.exists() {
        match Connection::open_with_flags(&flow.db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(c) => {
                let r: Result<String, _> = c.query_row("PRAGMA quick_check", [], |r| r.get(0));
                match r {
                    Ok(s) if s == "ok" => ok.push(format!("database {} (quick_check ok)", flow.db.display())),
                    Ok(s) => problems.push(format!("database quick_check: {s}")),
                    Err(e) => problems.push(format!("database: {e}")),
                }
                let jobs: i64 = c.query_row("SELECT COUNT(*) FROM jobs WHERE state IN (1,2,3)", [], |r| r.get(0)).unwrap_or(-1);
                ok.push(format!("live jobs: {jobs}"));
            }
            Err(e) => problems.push(format!("database {}: {e}", flow.db.display())),
        }
    } else {
        ok.push(format!("database {} (not created yet)", flow.db.display()));
    }
    if flow.public.enabled {
        match (&flow.public.cert, &flow.public.key) {
            (Some(c), Some(k)) => match radiance_flow_server::tls::server_config(c.clone(), k.clone()) {
                Ok(_) => ok.push(format!("certificate {}", c.display())),
                Err(e) => problems.push(format!("certificate: {e}")),
            },
            _ => problems.push("public listener on, but cert/key missing".into()),
        }
    }
    if flow.unix_socket.is_none() && flow.tailnet.is_none() && !flow.public.enabled {
        problems.push("no listener (unix_socket, tailnet, public)".into());
    }
    for o in &ok {
        println!("ok    {o}");
    }
    for p in &problems {
        println!("FIX   {p}");
    }
    if problems.is_empty() { Ok(()) } else { Err(format!("{} problem(s)", problems.len())) }
}

pub fn backup(config: &Path, to: &Path, keep: usize) -> Result<(), String> {
    let flow = FlowToml::load(config)?;
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let stamp = chrono_stamp();
    let target = to.join(format!("flow-{stamp}.sqlite"));
    let c = Connection::open(&flow.db).map_err(|e| e.to_string())?;
    c.busy_timeout(std::time::Duration::from_secs(30)).map_err(|e| e.to_string())?;
    c.execute("VACUUM INTO ?1", [target.to_string_lossy().as_ref()]).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
    println!("{}", target.display());
    let mut copies: Vec<_> = std::fs::read_dir(to)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("flow-") && n.ends_with(".sqlite")))
        .collect();
    copies.sort();
    while copies.len() > keep.max(1) {
        let old = copies.remove(0);
        let _ = std::fs::remove_file(&old);
    }
    Ok(())
}

fn chrono_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    // UTC yyyymmdd-hhmmss without a date library
    let days = secs / 86_400;
    let (h, m, s) = ((secs % 86_400) / 3600, (secs % 3600) / 60, secs % 60);
    let (y, mo, d) = civil(days as i64);
    format!("{y:04}{mo:02}{d:02}-{h:02}{m:02}{s:02}")
}

/// Days since 1970-01-01 → (year, month, day) (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn export(config: &Path, out: &Path) -> Result<(), String> {
    let flow = FlowToml::load(config)?;
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let c = Connection::open_with_flags(&flow.db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    let mut s = c.prepare("SELECT name, yaml FROM pipelines WHERE source = 1 ORDER BY name").map_err(|e| e.to_string())?;
    let rows: Vec<(String, String)> =
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
    for (name, yaml) in &rows {
        std::fs::write(out.join(format!("{name}.yml")), yaml).map_err(|e| e.to_string())?;
    }
    let mut s = c.prepare("SELECT spec FROM schedules ORDER BY name").map_err(|e| e.to_string())?;
    let specs: Vec<serde_json::Value> = s
        .query_map([], |r| r.get::<_, Vec<u8>>(0))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter_map(|b| <radiance_flow_proto::Schedule as prost::Message>::decode(b.as_slice()).ok())
        .filter_map(|s| serde_json::to_value(&s).ok())
        .collect();
    std::fs::write(out.join("schedules.json"), serde_json::to_vec_pretty(&specs).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    println!("{} pipelines, {} schedules → {}", rows.len(), specs.len(), out.display());
    Ok(())
}

pub fn import(config: &Path, dir: &Path) -> Result<(), String> {
    let flow = FlowToml::load(config)?;
    let machine = flow.engine_config()?.machine_labels;
    let c = Connection::open(&flow.db).map_err(|e| e.to_string())?;
    c.busy_timeout(std::time::Duration::from_secs(30)).map_err(|e| e.to_string())?;
    let mut n = 0;
    let mut bad = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
        .collect();
    files.sort();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    for f in files {
        let yaml = std::fs::read_to_string(&f).map_err(|e| e.to_string())?;
        let def = match radiance_flow_pipelines::parse(&yaml) {
            Ok(d) => d,
            Err(e) => {
                bad.push(format!("{}: {}", f.display(), e.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")));
                continue;
            }
        };
        let errs = radiance_flow_pipelines::validate(&def, &radiance_flow_pipelines::ValidateOptions { machine_labels: machine.clone() });
        if !errs.is_empty() {
            bad.push(format!("{}: {}", f.display(), errs.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")));
            continue;
        }
        c.execute(
            "INSERT INTO pipelines(name, source, yaml, updated_at, updated_by) VALUES (?1, 1, ?2, ?3, 'import')
             ON CONFLICT(name) DO UPDATE SET yaml = excluded.yaml, updated_at = excluded.updated_at, updated_by = 'import'
             WHERE pipelines.source = 1",
            rusqlite::params![def.name, yaml, now],
        )
        .map_err(|e| e.to_string())?;
        n += 1;
    }
    println!("{n} pipelines imported");
    for b in &bad {
        println!("SKIP  {b}");
    }
    if bad.is_empty() { Ok(()) } else { Err(format!("{} file(s) refused", bad.len())) }
}

/// `radiance-flow pipeline expand <file> --templates name=dir`: the expanded YAML on stdout, warnings and errors on stderr.
pub fn pipeline_expand(file: &Path, templates: &[String]) -> Result<(), String> {
    use radiance_flow_pipelines as pl;
    let yaml = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    for t in templates {
        let (name, dir) = t.split_once('=').ok_or_else(|| format!("--templates {t}: expected NAME=DIR"))?;
        dirs.push((name.to_ascii_lowercase(), dir.into()));
    }
    let mut fetch = |need: &pl::Need| -> Result<pl::Fetched, String> {
        match need {
            // locally there is no commit to look up; the files come from the folder as they are
            pl::Need::Ref { .. } => Ok(pl::Fetched::Sha("0".repeat(40))),
            pl::Need::File { repo, path, .. } => {
                let short = repo.rsplit('/').next().unwrap_or(repo).to_ascii_lowercase();
                let dir = dirs.iter().find(|(n, _)| *n == short).map(|(_, d)| d).ok_or_else(|| format!("no --templates {short}=DIR given"))?;
                std::fs::read_to_string(dir.join(path)).map(pl::Fetched::File).map_err(|e| format!("{}: {e}", dir.join(path).display()))
            }
        }
    };
    let join = |e: &[pl::Error]| e.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    let out = pl::expand_with(&yaml, &pl::ExpandOptions::default(), &mut fetch).map_err(|e| join(&e))?;
    let def = pl::parse(&out.yaml).map_err(|e| join(&e))?;
    let errs = pl::validate(&def, &pl::ValidateOptions { machine_labels: vec!["ribs02".into(), "store-vps".into()] });
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    if !errs.is_empty() {
        return Err(join(&errs));
    }
    print!("{}", out.yaml);
    eprintln!("ok: {} steps", def.steps.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::civil(0), (1970, 1, 1));
        assert_eq!(super::civil(20_408), (2025, 11, 16));
    }
}
