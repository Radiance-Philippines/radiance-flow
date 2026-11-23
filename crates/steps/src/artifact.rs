//! `upload-artifact`: checks the `.html` files a pipeline wants to keep and lists them in `flow.artifacts`.
//!
//! The step runs in the sandbox and cannot write to the runner's artifact folder; it does the checking (so a wrong file
//! fails the step with a readable error) and the worker copies the files after the step, checking again.
use std::io::Read as _;

use radiance_flow_proto::artifact_wire::{self as aw, Entry};

use crate::{Ctx, archive::file_sha256, glob};

/// A text file has no NUL byte near its start.
fn looks_binary(p: &std::path::Path) -> Result<bool, String> {
    let mut f = std::fs::File::open(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    let mut buf = [0u8; 4096];
    let n = f.read(&mut buf).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    Ok(buf[..n].contains(&0))
}

pub async fn run(ctx: &Ctx) -> Result<(), String> {
    let files = glob::expand(ctx, ctx.required("files")?)?;
    if files.len() > aw::MAX_PER_RUN {
        return Err(format!("{} files match; at most {} artifacts per run", files.len(), aw::MAX_PER_RUN));
    }
    let chosen = ctx.with("name");
    if chosen.is_some() && files.len() != 1 {
        return Err("'name' only works with one file; with several, each artifact is named after its file".into());
    }
    let root = std::fs::canonicalize(&ctx.cwd).map_err(|e| format!("cannot read the working directory: {e}"))?;
    let mut entries: Vec<Entry> = Vec::new();
    for p in files {
        let file_name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let meta = std::fs::symlink_metadata(&p).map_err(|e| format!("cannot read '{file_name}': {e}"))?;
        if !meta.is_file() {
            return Err(format!("'{file_name}' is not a regular file"));
        }
        let real = std::fs::canonicalize(&p).map_err(|e| format!("cannot read '{file_name}': {e}"))?;
        let rel = real.strip_prefix(&root).map_err(|_| format!("'{file_name}' is outside the working directory"))?;
        aw::check_file(&file_name, meta.len())?;
        if looks_binary(&real)? {
            return Err(format!("'{file_name}' does not look like an HTML text file"));
        }
        let name = aw::clean_name(chosen.unwrap_or(&file_name))?;
        if entries.iter().any(|e| e.name == name) {
            return Err(format!("two files would both be named '{name}'"));
        }
        let sha256 = file_sha256(&real)?;
        entries.push(Entry { name, path: rel.to_string_lossy().into_owned(), size: meta.len(), sha256, key: String::new() });
    }
    let total: u64 = entries.iter().map(|e| e.size).sum();
    ctx.output(&[(aw::OUTPUT_KEY, aw::encode(&entries)?), ("count", entries.len().to_string()), ("bytes", total.to_string())])
}
