//! `tar` (the system tar, run by argv) and `sha256` (ring).
use std::io::Read as _;
use std::path::Path;

use ring::digest;

use crate::{Ctx, glob};

pub fn file_sha256(p: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    let mut ctx = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex::encode(ctx.finish()))
}

async fn hash_file(p: std::path::PathBuf) -> Result<String, String> {
    tokio::task::spawn_blocking(move || file_sha256(&p)).await.map_err(|e| e.to_string())?
}

pub async fn sha256(ctx: &Ctx) -> Result<(), String> {
    let files = glob::expand(ctx, ctx.required("files")?)?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut all: Vec<String> = Vec::new();
    for p in files {
        if !p.is_file() {
            return Err(format!("{} is not a file", p.display()));
        }
        let rel = p.strip_prefix(&ctx.cwd).unwrap_or(&p).to_string_lossy().into_owned();
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let h = hash_file(p).await?;
        all.push(format!("{h}  {rel}"));
        pairs.push((name, h));
    }
    // `all` is a sha256sum file; a line break cannot live in one `key=value` line, so it is written as a literal `\n`
    pairs.push(("all".into(), all.join("\\n")));
    let view: Vec<(&str, String)> = pairs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    ctx.output(&view)
}

pub async fn tar(ctx: &Ctx) -> Result<(), String> {
    let dir_in = ctx.required("dir")?;
    let out_in = ctx.with("out").unwrap_or("out.tar.gz");
    let dir = ctx.resolve("dir", dir_in)?;
    let out = ctx.resolve("out", out_in)?;
    if !dir.is_dir() {
        return Err(format!("dir '{dir_in}' is not a directory"));
    }
    let parent = out.parent().unwrap_or(&ctx.cwd);
    std::fs::create_dir_all(parent).map_err(|e| format!("cannot create the folder of out: {e}"))?;
    let cd = std::fs::canonicalize(&dir).map_err(|e| e.to_string())?;
    let cp = std::fs::canonicalize(parent).map_err(|e| e.to_string())?;
    if cp.starts_with(&cd) {
        return Err(format!("out '{out_in}' is inside dir '{dir_in}'"));
    }
    // the system tar, by argv (never a shell); `-C` makes the members relative to dir. Both paths are absolute,
    // so a leading dash in a name is never read as an option.
    let res = tokio::process::Command::new("tar")
        .arg("-czf")
        .arg(&out)
        .arg("-C")
        .arg(&dir)
        .arg(".")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("cannot run tar: {e}"))?;
    if !res.status.success() {
        let _ = std::fs::remove_file(&out);
        return Err(format!("tar failed: {}", String::from_utf8_lossy(&res.stderr).lines().next().unwrap_or("")));
    }
    let h = hash_file(out).await?;
    ctx.output(&[("file", out_in.to_string()), ("sha256", h)])
}
