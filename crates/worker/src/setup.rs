//! `sudo radiance-flow worker setup --url … --name …`: trades the one-time registration code for a runner token.

use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use radiance_flow_client::Client;
use radiance_flow_client::proto::v1::RegisterRequest;

use crate::config::Config;
use crate::run::hostname;
use crate::{Result, err};

/// Reads the code from stdin (never argv, so it stays out of the process list and the shell history), registers,
/// writes `<dir>/worker.token` (0600) and a `worker.toml` skeleton when there is none.
pub async fn setup(url: &str, name: &str, dir: &Path) -> Result<()> {
    let code = tokio::task::spawn_blocking(|| {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            eprint!("Registration code (from admin.radianceph.com > Flow > Runners > Register a runner): ");
            let _ = std::io::stderr().flush();
        }
        read_code(stdin.lock())
    })
    .await
    .map_err(|e| err(format!("cannot read stdin: {e}")))??;
    setup_with_code(url, name, dir, &code).await
}

/// The first non-empty line, trimmed.
pub fn read_code(mut r: impl BufRead) -> Result<String> {
    let mut line = String::new();
    while r.read_line(&mut line)? > 0 {
        if !line.trim().is_empty() {
            return Ok(line.trim().to_string());
        }
        line.clear();
    }
    Err(err("no registration code on stdin"))
}

/// `setup` with the code in hand (tests, or a caller that read it another way).
pub async fn setup_with_code(url: &str, name: &str, dir: &Path, code: &str) -> Result<()> {
    if code.trim().is_empty() {
        return Err(err("the registration code is empty"));
    }
    let toml_path = dir.join("worker.toml");
    // Tell Flow what this machine allows, when a worker.toml is already there.
    let job_names = std::fs::read_to_string(&toml_path).ok().and_then(|t| Config::parse(&t).ok()).map(|c| c.job_names()).unwrap_or_default();
    let host = if name.trim().is_empty() { hostname() } else { name.trim().to_string() };

    let client = Client::connect(url, None).await?;
    let resp = client
        .work()
        .register(RegisterRequest {
            code: code.trim().to_string(),
            host,
            version: env!("CARGO_PKG_VERSION").to_string(),
            job_names,
        })
        .await
        .map_err(|s| err(format!("registration refused: {}: {}", s.code(), s.message())))?
        .into_inner();
    if resp.token.is_empty() {
        return Err(err("Flow answered without a token"));
    }

    std::fs::DirBuilder::new().recursive(true).mode(0o755).create(dir)?;
    let token_path = dir.join("worker.token");
    write_private(&token_path, &format!("{}\n", resp.token))?;
    if !toml_path.exists() {
        let skeleton = skeleton(url, &token_path);
        // create_new: a worker.toml written meanwhile is never overwritten
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&toml_path) {
            f.write_all(skeleton.as_bytes())?;
            println!("Wrote {} (add your [[job]] entries).", toml_path.display());
        }
    }
    println!("Registered runner {:?} ({}). The token is in {} (mode 600).", resp.name, resp.runner_id, token_path.display());
    println!("The runner now waits for the owner's approval in admin.radianceph.com -> Flow -> Runners.");
    Ok(())
}

/// Writes a 0600 file next to the target and renames it into place, so the token is never readable by others.
fn write_private(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("token.new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn skeleton(url: &str, token_file: &Path) -> String {
    format!(
        r#"# Radiance Flow worker. This file is the allow-list: only the jobs named here run on this machine.
url = "{url}"
token_file = "{token}"   # mode 600; the worker refuses to start if group or other can read it
capacity = 2
# kill_grace = 10   # seconds between SIGTERM and SIGKILL on cancel or timeout
# drain = 60        # seconds running jobs get to finish when the worker is stopped

# Commands run directly (argv, never through a shell) and never as root.
# Parameters reach the command as FLOW_PARAM_<NAME> and in FLOW_PARAMS (JSON), never on the command line.
# The command may write key=value lines to $FLOW_OUTPUT and its checkpoint to $FLOW_CHECKPOINT.
#
# [[job]]
# name = "ribs.backup"
# command = ["/usr/local/bin/ribs-backup", "--quiet"]   # the first element is an absolute path
# user = "radmin"             # required; root is refused
# workdir = "/srv/build"
# timeout = 3600              # seconds
# env = {{ NICE = "19" }}
#
# [job.params.day]
# type = "string"             # string | int | bool | choice
# pattern = '^\d{{4}}-\d{{2}}-\d{{2}}$'
# required = false
"#,
        token = token_file.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_first_non_empty_line() {
        assert_eq!(read_code(&b"\n  \n  abc-123  \nsecond\n"[..]).unwrap(), "abc-123");
        assert!(read_code(&b"\n\n"[..]).is_err());
        assert!(read_code(&b""[..]).is_err());
    }

    #[test]
    fn the_skeleton_is_a_valid_worker_toml() {
        let t = skeleton("http://100.115.18.3:50052", Path::new("/etc/radiance-flow/worker.token"));
        let c = Config::parse(&t).unwrap();
        assert!(c.jobs.is_empty());
        assert_eq!(c.capacity, 2);
        // and the commented example is valid once uncommented
        let live: String = t
            .lines()
            .map(|l| l.strip_prefix("# ").filter(|r| r.starts_with('[') || r.contains(" = ") && !r.starts_with("kill_grace") && !r.starts_with("drain")).unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n");
        let c = Config::parse(&live).unwrap();
        assert_eq!(c.jobs[0].name, "ribs.backup");
        assert!(!c.jobs[0].params["day"].required);
    }
}
