//! `radiance-flow secrets get <path>` (radiance-flow#41): an app reads its own secret from Flow by path, e.g. from a
//! systemd `ExecStartPre=` into `$RUNTIME_DIRECTORY` (a tmpfs), so the app never keeps a secret on disk.
//!
//! The token comes from a file (`--token-file`, or `$FLOW_TOKEN_FILE`), never from the command line. The value is
//! printed only when the caller asks for it (no `--out`): with `--out FILE` it goes to a file created 0600, and
//! nothing here ever writes a value to the log or to stderr.
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where the mesh listener is, unless `--url` or `$FLOW_URL` says otherwise. `unix:/run/radiance-flow/grpc.sock` reads
/// over the local socket (an app on store-vps itself).
const DEFAULT_URL: &str = "http://100.115.18.3:50052";

pub struct Args {
    pub path: String,
    pub url: Option<String>,
    pub token_file: Option<PathBuf>,
    pub out: Option<PathBuf>,
    pub env: Option<String>,
}

pub async fn run(a: Args) -> Result<(), String> {
    if let Some(n) = &a.env
        && !valid_env_name(n)
    {
        return Err(format!("--env {n}: an environment variable name is letters, digits and _, not starting with a digit"));
    }
    let token_file = a
        .token_file
        .clone()
        .or_else(|| std::env::var_os("FLOW_TOKEN_FILE").map(PathBuf::from))
        .ok_or("a token is needed: --token-file FILE (or $FLOW_TOKEN_FILE)")?;
    let token = std::fs::read_to_string(&token_file).map_err(|e| format!("{}: {e}", token_file.display()))?;
    let token = token.trim();
    if token.is_empty() {
        return Err(format!("{}: the token file is empty", token_file.display()));
    }
    let url = a.url.clone().or_else(|| std::env::var("FLOW_URL").ok()).unwrap_or_else(|| DEFAULT_URL.to_string());
    let value = fetch(&url, &a.path, token).await?;
    // what is written: the bare value, or `NAME=value` for an EnvironmentFile / `eval`
    let text = match &a.env {
        Some(name) => env_line(name, &value)?,
        None => value,
    };
    match &a.out {
        Some(file) => write_private(file, text.as_bytes()),
        None => {
            // the caller asked for it on stdout (no --out)
            let mut o = std::io::stdout().lock();
            o.write_all(text.as_bytes()).and_then(|()| o.write_all(b"\n")).map_err(|e| e.to_string())
        }
    }
}

fn valid_env_name(n: &str) -> bool {
    let mut c = n.chars();
    !n.is_empty() && c.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `NAME='value'` in POSIX single quotes, each `'` in the value written as `'\''`: sourced by a shell, `$(...)`,
/// backticks, `$VAR`, `\` and `"` stay plain text. A value with a line break can't be one line: refused, nothing written.
pub fn env_line(name: &str, value: &str) -> Result<String, String> {
    if value.contains(['\n', '\r']) {
        return Err("the value has a line break: it cannot be written as NAME='value' (use --out without --env)".into());
    }
    Ok(format!("{name}='{}'", value.replace('\'', "'\\''")))
}

/// Writes `data` to `file` with mode 0600: a new file next to it, then a rename over it, so a half-written secret is
/// never visible. Refuses when `file` is a symbolic link (it would redirect the secret), and when it is a directory.
pub fn write_private(file: &Path, data: &[u8]) -> Result<(), String> {
    match std::fs::symlink_metadata(file) {
        Ok(m) if m.file_type().is_symlink() => return Err(format!("{}: is a symbolic link: refusing to write a secret through it", file.display())),
        Ok(m) if m.is_dir() => return Err(format!("{}: is a directory", file.display())),
        _ => {}
    }
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = file.file_name().ok_or_else(|| format!("{}: not a file name", file.display()))?;
    let tmp = dir.join(format!(".{}.{}.tmp", name.to_string_lossy(), std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let done = f
        .write_all(data)
        .and_then(|()| f.sync_all())
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)))
        .and_then(|()| std::fs::rename(&tmp, file));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", file.display()));
    }
    Ok(())
}

/// The path with anything outside the URL-safe set percent-encoded (a pipeline name may hold a space); slashes stay.
fn encode_path(path: &str) -> String {
    let mut o = String::new();
    for b in path.trim_start_matches('/').bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            o.push(char::from(b));
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

async fn fetch(url: &str, path: &str, token: &str) -> Result<String, String> {
    let rest = format!("/v1/secrets/{}", encode_path(path));
    let (status, body) = match url.strip_prefix("unix:") {
        Some(sock) => over_unix(Path::new(sock), &rest, token).await?,
        None => {
            let c = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| format!("cannot start the http client: {e}"))?;
            let r = c
                .get(format!("{}{rest}", url.trim_end_matches('/')))
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| format!("{}: {}", url.trim_end_matches('/'), e.without_url()))?;
            (r.status().as_u16(), r.text().await.map_err(|e| e.without_url().to_string())?)
        }
    };
    parse_answer(status, &body, path)
}

/// HTTP/1.0 over the unix socket (the answer has a Content-Length and the connection closes after it).
async fn over_unix(sock: &Path, rest: &str, token: &str) -> Result<(u16, String), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let work = async {
        let mut s = tokio::net::UnixStream::connect(sock).await.map_err(|e| format!("{}: {e}", sock.display()))?;
        let req = format!("GET {rest} HTTP/1.0\r\nHost: flow\r\nAuthorization: Bearer {token}\r\nAccept: application/json\r\n\r\n");
        s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(buf)
    };
    let buf = tokio::time::timeout(Duration::from_secs(15), work).await.map_err(|_| format!("{}: timed out", sock.display()))??;
    let text = String::from_utf8(buf).map_err(|_| "the answer is not text".to_string())?;
    let (head, body) = text.split_once("\r\n\r\n").ok_or("the answer has no header")?;
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()).ok_or("the answer has no status")?;
    Ok((status, body.to_string()))
}

/// 200 with `{"value": ...}` gives the value; anything else is an error that names the status and Flow's message.
pub fn parse_answer(status: u16, body: &str, path: &str) -> Result<String, String> {
    let json = serde_json::from_str::<serde_json::Value>(body).ok();
    if status == 200 {
        return json
            .as_ref()
            .and_then(|j| j.get("value"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| "the answer has no value".to_string());
    }
    let msg = json.as_ref().and_then(|j| j.get("message")).and_then(|m| m.as_str()).unwrap_or("");
    let what = match status {
        401 => "the token is not known",
        403 => "this token may not read it (it needs the scope secret.get:<path>)",
        404 => "no such secret, or not reachable from here (secrets are answered on the mesh and the unix socket only)",
        429 => "too many reads: slow down",
        _ => "Flow could not answer",
    };
    Err(format!("{path}: {what} (HTTP {status}{}{msg})", if msg.is_empty() { "" } else { ": " }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn env_lines_are_single_quoted_so_nothing_in_the_value_is_live() {
        assert_eq!(env_line("A", "abc-123").unwrap(), "A='abc-123'");
        assert_eq!(env_line("A", "").unwrap(), "A=''");
        assert_eq!(env_line("A", "it's").unwrap(), "A='it'\\''s'");
        for v in ["$(id)", "`id`", "a'b", "a\"b", "a\\b", "$HOME ${X}", "'; rm -rf /; '", "\\'"] {
            let line = env_line("A", v).unwrap();
            let body = line.strip_prefix("A='").unwrap().strip_suffix('\'').unwrap();
            // read back the way a shell reads it: the value returns exactly, and no bare quote is left
            assert_eq!(body.replace("'\\''", "'"), v, "{line}");
            assert!(!body.replace("'\\''", "").contains('\''), "{line}");
        }
        for v in ["x\ny", "x\ry", "\n", "$(id)\n`id`"] {
            assert!(env_line("A", v).is_err());
        }
        assert!(valid_env_name("HEADPLANE_OIDC_SECRET") && !valid_env_name("1A") && !valid_env_name("A-B") && !valid_env_name(""));
    }

    #[test]
    fn paths_are_encoded_and_answers_parsed_without_leaking() {
        assert_eq!(encode_path("pipeline/deploy site/KEY"), "pipeline/deploy%20site/KEY");
        assert_eq!(encode_path("/group/x/A"), "group/x/A");
        assert_eq!(parse_answer(200, r#"{"path":"p","value":"v1","version":1,"updated_at":1}"#, "p").unwrap(), "v1");
        let e = parse_answer(403, r#"{"code":"permission_denied","message":"this token may not read p"}"#, "p").unwrap_err();
        assert!(e.contains("403") && e.contains("secret.get"), "{e}");
        assert!(parse_answer(404, "", "p").is_err() && parse_answer(200, "{}", "p").is_err());
    }

    #[test]
    fn the_file_is_0600_replaced_whole_and_never_written_through_a_symlink() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("secret");
        write_private(&f, b"first").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        // an existing, looser file is replaced and ends 0600
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&f, b"second").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "second");
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        // a symlink (even a dangling one) is refused and its target is untouched
        let target = d.path().join("target");
        std::fs::write(&target, "keep").unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(write_private(&link, b"nope").unwrap_err().contains("symbolic link"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        let dangling = d.path().join("dangling");
        std::os::unix::fs::symlink(d.path().join("missing"), &dangling).unwrap();
        assert!(write_private(&dangling, b"nope").is_err() && !d.path().join("missing").exists());
        // no temp file is left behind
        assert!(std::fs::read_dir(d.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
    }
}
