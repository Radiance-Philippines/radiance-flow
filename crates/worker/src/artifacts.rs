//! Artifacts kept on this runner (docs/STEPS.md, `upload-artifact`).
//!
//! * [`store`]: after an `upload-artifact` step the worker copies the files the step named into
//!   `<root>/<pipeline>/<run number>/<name>.html` (the worker's own files, mode 0640). The step ran as an unprivileged
//!   user in a sandbox, so everything it said is checked again here: names, `.html`, size, the hash, symlinks, the count.
//! * [`cleanup`]: folders older than `keep_days` (30) are deleted; the caller logs the counts.
//! * [`serve`]: a tiny read-only HTTP listener on the mesh. Flow (on another machine) fetches one file at a time with a
//!   bearer secret; the bytes never stay on Flow's machine.
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use radiance_flow_proto::artifact_wire::{self as aw, Entry};
use ring::digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::ArtifactsConfig;

fn real_dir(p: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(format!("{} is not a plain folder", p.display())),
        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
    }
}

fn make_dir(p: &Path) -> Result<(), String> {
    match std::fs::DirBuilder::new().mode(0o750).create(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => real_dir(p),
        Err(e) => Err(format!("cannot create {}: {e}", p.display())),
    }
}

/// Opens a file the job user controls: no symlink as the last part, a regular file.
fn open_untrusted(p: &Path) -> Result<std::fs::File, String> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
        .map_err(|e| format!("cannot open {}: {e}", p.display()))?;
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!("{} is not a regular file", p.display()));
    }
    Ok(f)
}

/// Opens `rel` under the workspace `ws` without ever following a symlink, in any component, and without a window between
/// a check and the open: the workspace belongs to an unprivileged user who can swap a file for a link at any moment, and
/// this process may read more than that user may. The directory is opened first (`O_NOFOLLOW | O_DIRECTORY`), then each
/// name is opened relative to the directory already held, as `/proc/self/fd/<held>/<name>` (the held directory is the
/// one magic link that is followed; the name never is: `O_NOFOLLOW`, and `O_DIRECTORY` for every part but the last).
/// That is `openat` with no unsafe code. A link anywhere under `ws` fails the open (ELOOP / ENOTDIR).
pub fn open_beneath(ws: &Path, rel: &Path) -> Result<std::fs::File, String> {
    let mut names = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => names.push(n),
            _ => return Err("the path must be plain names".into()),
        }
    }
    if names.is_empty() {
        return Err("empty path".into());
    }
    let open = |p: &Path, flags: i32| std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | flags).open(p);
    let mut held = open(ws, libc::O_DIRECTORY).map_err(|e| format!("workspace: {e}"))?;
    let last = names.len() - 1;
    for (i, name) in names.iter().enumerate() {
        let via = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd())).join(name);
        let next = open(&via, if i == last { libc::O_NONBLOCK } else { libc::O_DIRECTORY }).map_err(|e| format!("{}: {e}", name.to_string_lossy()))?;
        held = next;
    }
    if !held.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    Ok(held)
}

/// Copies the artifacts named in `outputs[flow.artifacts]` (paths are relative to `ws`) and replaces that output with
/// the final list (`key`, no `path`). An error fails the step.
#[allow(clippy::implicit_hasher)]
pub fn store(cfg: &ArtifactsConfig, pipeline: &str, number: i64, ws: &Path, outputs: &mut HashMap<String, String>) -> Result<(), String> {
    let Some(text) = outputs.get(aw::OUTPUT_KEY) else { return Err("the upload-artifact step reported no files".into()) };
    let entries = aw::decode(text)?;
    if entries.is_empty() {
        return Err("the upload-artifact step reported no files".into());
    }
    if number < 1 {
        return Err("this step has no run number to file its artifacts under".into());
    }
    // the artifact root is the operator's folder; the two folders below it are ours
    std::fs::create_dir_all(&cfg.root).map_err(|e| format!("cannot create {}: {e}", cfg.root.display()))?;
    let pdir = cfg.root.join(aw::clean_pipeline(pipeline));
    let dir = pdir.join(number.to_string());
    make_dir(&pdir)?;
    make_dir(&dir)?;
    let mut done: Vec<Entry> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for e in &entries {
        if aw::clean_name(&e.name).as_deref() != Ok(e.name.as_str()) {
            return Err(format!("artifact name '{}' is not clean", e.name));
        }
        if names.contains(&e.name) {
            return Err(format!("two artifacts are named '{}'", e.name));
        }
        names.push(e.name.clone());
    }
    // at most 10 per run, counting the ones an earlier step already stored (a same name is replaced, not added)
    let kept = std::fs::read_dir(&dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .filter_map(|d| d.ok()?.file_name().into_string().ok())
        .filter(|f| aw::is_html_name(f) && !names.iter().any(|n| format!("{n}.html") == *f))
        .count();
    if kept + entries.len() > aw::MAX_PER_RUN {
        return Err(format!("this run would have {} artifacts; at most {} per run", kept + entries.len(), aw::MAX_PER_RUN));
    }
    for e in entries {
        let rel = Path::new(&e.path);
        if e.path.is_empty() || rel.is_absolute() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(format!("artifact '{}' has a bad path", e.name));
        }
        let file_name = rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut src = open_beneath(ws, rel).map_err(|err| format!("artifact '{}' is not a plain file inside the workspace ({err})", e.name))?;
        let len = src.metadata().map_err(|e| e.to_string())?.len();
        aw::check_file(&file_name, len)?;
        let tmp = dir.join(format!(".{}.tmp", e.name));
        let _ = std::fs::remove_file(&tmp);
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o640).open(&tmp).map_err(|err| format!("cannot write {}: {err}", tmp.display()))?;
        let copied = (|| -> Result<(u64, String, bool), String> {
            let mut h = digest::Context::new(&digest::SHA256);
            let (mut buf, mut total, mut nul) = (vec![0u8; 64 * 1024], 0u64, false);
            loop {
                let want = buf.len().min((aw::MAX_FILE_BYTES + 1 - total) as usize);
                let n = Read::read(&mut src, &mut buf[..want]).map_err(|e| format!("cannot read the artifact: {e}"))?;
                if n == 0 {
                    break;
                }
                if total < 4096 && buf[..n.min((4096 - total) as usize)].contains(&0) {
                    nul = true;
                }
                h.update(&buf[..n]);
                out.write_all(&buf[..n]).map_err(|e| format!("cannot write the artifact: {e}"))?;
                total += n as u64;
                if total > aw::MAX_FILE_BYTES {
                    break;
                }
            }
            Ok((total, hex::encode(h.finish()), nul))
        })();
        let (total, sha, nul) = match copied {
            Ok(v) => v,
            Err(m) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(m);
            }
        };
        let bad = if total > aw::MAX_FILE_BYTES {
            Some(format!("artifact '{}' is over {} MB", e.name, aw::MAX_FILE_BYTES / 1024 / 1024))
        } else if nul {
            Some(format!("artifact '{}' does not look like an HTML text file", e.name))
        } else if sha != e.sha256 || total != e.size {
            Some(format!("artifact '{}' changed after the step checked it", e.name))
        } else {
            None
        };
        if let Some(m) = bad {
            let _ = std::fs::remove_file(&tmp);
            return Err(m);
        }
        std::fs::rename(&tmp, dir.join(format!("{}.html", e.name))).map_err(|err| format!("cannot store artifact '{}': {err}", e.name))?;
        done.push(Entry { name: e.name.clone(), path: String::new(), size: total, sha256: sha, key: aw::key(pipeline, number, &e.name) });
    }
    outputs.insert(aw::OUTPUT_KEY.into(), aw::encode(&done)?);
    Ok(())
}

// ---- retention ----

/// What a cleanup removed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Cleanup {
    pub runs: usize,
    pub files: usize,
    pub bytes: u64,
}

/// Which run folders are old enough: `(folder, last change)` older than `keep_days` before `now`.
pub fn select_expired(runs: &[(PathBuf, SystemTime)], now: SystemTime, keep_days: i64) -> Vec<PathBuf> {
    let max = Duration::from_secs(keep_days.max(1) as u64 * 86_400);
    runs.iter().filter(|(_, t)| now.duration_since(*t).is_ok_and(|age| age > max)).map(|(p, _)| p.clone()).collect()
}

/// Deletes the run folders under `root` that [`select_expired`] picks, then empty pipeline folders.
pub fn cleanup(root: &Path, now: SystemTime, keep_days: i64) -> Cleanup {
    let mut out = Cleanup::default();
    let Ok(pipes) = std::fs::read_dir(root) else { return out };
    for pipe in pipes.filter_map(Result::ok) {
        let pp = pipe.path();
        if real_dir(&pp).is_err() {
            continue;
        }
        let runs: Vec<(PathBuf, SystemTime)> = std::fs::read_dir(&pp)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|r| {
                let p = r.path();
                real_dir(&p).ok()?;
                // the newest change of the folder or of anything in it
                let mut t = std::fs::symlink_metadata(&p).ok()?.modified().ok()?;
                for f in std::fs::read_dir(&p).into_iter().flatten().filter_map(Result::ok) {
                    if let Some(ft) = f.metadata().ok().and_then(|m| m.modified().ok()) {
                        t = t.max(ft);
                    }
                }
                Some((p, t))
            })
            .collect();
        for dir in select_expired(&runs, now, keep_days) {
            for f in std::fs::read_dir(&dir).into_iter().flatten().filter_map(Result::ok) {
                out.files += 1;
                out.bytes += f.metadata().map_or(0, |m| m.len());
            }
            if std::fs::remove_dir_all(&dir).is_ok() {
                out.runs += 1;
            }
        }
        // `remove_dir` only removes an empty folder
        let _ = std::fs::remove_dir(&pp);
    }
    out
}

// ---- the read-only listener ----

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

async fn reply(s: &mut tokio::net::TcpStream, status: &str, len: u64) -> std::io::Result<()> {
    s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n").as_bytes()).await
}

/// What a request asks of the listener: `Ok(key)` for an allowed `GET /a/<key>`, or the status line to answer.
pub fn parse_request(head: &str, secret: &str) -> Result<String, &'static str> {
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let (method, path, _) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
    let auth = lines.find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("authorization")).map(|(_, v)| v.trim().to_owned()));
    let good = auth.as_deref().and_then(|a| a.strip_prefix("Bearer ")).is_some_and(|t| same(t.as_bytes(), secret.as_bytes()));
    if !good {
        return Err("401 Unauthorized");
    }
    if method != "GET" {
        return Err("405 Method Not Allowed");
    }
    let key = path.strip_prefix("/a/").ok_or("404 Not Found")?;
    if !aw::valid_key(key) {
        return Err("400 Bad Request");
    }
    Ok(key.to_owned())
}

async fn one(mut s: tokio::net::TcpStream, root: &Path, secret: &str) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = s.read(&mut buf).await?;
        if n == 0 || head.len() > 8192 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let key = match parse_request(&text, secret) {
        Ok(k) => k,
        Err(status) => return reply(&mut s, status, 0).await,
    };
    let file = open_untrusted(&root.join(&key));
    let Ok(file) = file else { return reply(&mut s, "404 Not Found", 0).await };
    let len = file.metadata().map_or(0, |m| m.len());
    reply(&mut s, "200 OK", len).await?;
    let mut f = tokio::fs::File::from_std(file);
    tokio::io::copy(&mut f, &mut s).await?;
    s.shutdown().await
}

/// Serves `GET /a/<pipeline>/<run>/<name>.html` on an already bound listener until the task is dropped.
pub async fn serve_on(l: tokio::net::TcpListener, root: PathBuf, secret: String) {
    loop {
        let Ok((s, _)) = l.accept().await else { continue };
        let (root, secret) = (root.clone(), secret.clone());
        tokio::spawn(async move {
            // a stalled peer cannot hold a task for long
            let _ = tokio::time::timeout(Duration::from_secs(120), one(s, &root, &secret)).await;
        });
    }
}

/// Binds `cfg.listen` and serves (the caller spawns this). At boot the mesh address may not exist yet (os error 99,
/// "Cannot assign requested address"), so a failed bind is retried with a growing pause (5 s up to 60 s) instead of
/// giving up: on 2026-11-25 the listener never started after a reboot and every artifact link answered "unavailable".
pub async fn serve(cfg: ArtifactsConfig, secret: String) -> Result<(), String> {
    let Some(addr) = cfg.listen.clone() else { return Ok(()) };
    let mut pause = std::time::Duration::from_secs(5);
    let mut tries: u32 = 0;
    let l = loop {
        match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => break l,
            Err(e) => {
                tries += 1;
                if tries == 1 || tries % 10 == 0 {
                    tracing::warn!(%addr, tries, "[artifacts] cannot listen yet: {e}; retrying");
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(std::time::Duration::from_secs(60));
            }
        }
    };
    tracing::info!(%addr, root = %cfg.root.display(), "artifact listener");
    serve_on(l, cfg.root, secret).await;
    Ok(())
}
