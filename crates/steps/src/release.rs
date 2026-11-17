//! `release`: a GitHub Release (created, or the existing one for that tag) with every file as an asset.
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use radiance_flow_ghclient::{Cred, GhClient, Req, Resp};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use crate::{Ctx, github_api, glob, token, valid_repo, valid_tag};

/// One GitHub client for the whole process: every release call of a token goes through its one queue and keeps
/// GitHub's rate-limit rules (issue #25).
fn client() -> &'static GhClient {
    static CLIENT: OnceLock<GhClient> = OnceLock::new();
    CLIENT.get_or_init(GhClient::default)
}

/// The queue's name is a short digest of the token, never the token.
fn cred(tok: &str) -> Cred {
    let d = ring::digest::digest(&ring::digest::SHA256, tok.as_bytes());
    Cred::new(format!("step:{}", hex::encode(&d.as_ref()[..6])), tok)
}

fn json_of(r: &Resp, what: &str) -> Result<Value, String> {
    r.json::<Value>().map_err(|e| format!("{what}: {e}"))
}

fn fail(r: &Resp, what: &str) -> String {
    format!("{what} failed: {} {}", r.status, r.message()).trim().to_string()
}

/// An upload body that is made again whenever the client has to send it again.
fn file_body(path: PathBuf) -> Arc<dyn Fn() -> reqwest::Body + Send + Sync> {
    Arc::new(move || {
        let Ok(file) = std::fs::File::open(&path) else { return reqwest::Body::from(Vec::new()) };
        let file = tokio::fs::File::from_std(file);
        let stream = futures_util::stream::unfold(file, |mut file| async move {
            let mut buf = vec![0u8; 64 * 1024];
            match file.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buf)), file))
                }
                Err(e) => Some((Err(e), file)),
            }
        });
        reqwest::Body::wrap_stream(stream)
    })
}

pub async fn run(ctx: &Ctx) -> Result<(), String> {
    let repo = ctx.required("repo")?;
    let tag = ctx.required("tag")?;
    let files_in = ctx.required("files")?;
    let notes = ctx.with("notes").unwrap_or("");
    if !valid_repo(repo) {
        return Err(format!("repo '{repo}' is not owner/name"));
    }
    if !valid_tag(tag) {
        return Err(format!("tag '{tag}' must match [A-Za-z0-9._-]{{1,100}}"));
    }
    let files: Vec<PathBuf> = glob::expand(ctx, files_in)?;
    for f in &files {
        if !f.is_file() {
            return Err(format!("{} is not a file", f.display()));
        }
    }
    let api = github_api(ctx)?;
    let tok = token(ctx)?;
    let gh = client();
    let cred = cred(tok);
    let call = |req: Req| async { gh.send(&cred, req).await.map_err(|e| e.to_string()) };

    // reuse the release of an existing tag, else create it (read fresh: a "not found" a moment ago may be stale)
    let r = call(Req::get(format!("{api}/repos/{repo}/releases/tags/{tag}")).fresh()).await?;
    let rel = match r.status {
        200 => json_of(&r, "find release")?,
        404 => {
            let body = json!({"tag_name": tag, "name": tag, "body": notes});
            let r = call(Req::post(format!("{api}/repos/{repo}/releases")).json(body)).await?;
            if r.status != 201 {
                return Err(fail(&r, "create release"));
            }
            json_of(&r, "create release")?
        }
        _ => return Err(fail(&r, "find release")),
    };
    let html_url = rel["html_url"].as_str().ok_or("GitHub answered no html_url")?.to_string();
    // GitHub's `upload_url` is a URI template (`...assets{?name,label}`): its variable part is dropped, `name` is added
    let upload = rel["upload_url"].as_str().ok_or("GitHub answered no upload_url")?;
    let upload = upload.split('{').next().unwrap_or(upload).to_string();
    let existing: Vec<(String, u64)> = rel["assets"].as_array().map(|a| a.iter().filter_map(|x| Some((x["name"].as_str()?.to_string(), x["id"].as_u64()?))).collect()).unwrap_or_default();

    for f in files {
        let name = f.file_name().and_then(|n| n.to_str()).ok_or("a file name is not UTF-8")?.to_string();
        // re-running a release replaces an asset of the same name
        if let Some((_, id)) = existing.iter().find(|(n, _)| *n == name) {
            let r = call(Req::delete(format!("{api}/repos/{repo}/releases/assets/{id}"))).await?;
            if r.status != 204 {
                return Err(fail(&r, &format!("replace asset {name}")));
            }
        }
        let len = std::fs::metadata(&f).map_err(|e| format!("cannot read {name}: {e}"))?.len();
        std::fs::File::open(&f).map_err(|e| format!("cannot read {name}: {e}"))?;
        let req = Req::post(upload.clone())
            .query("name", name.as_str())
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", &len.to_string())
            .stream(file_body(f.clone()))
            .timeout(Duration::from_secs(30 * 60));
        let r = call(req).await.map_err(|e| format!("upload {name}: {e}"))?;
        if r.status != 201 {
            return Err(fail(&r, &format!("upload {name}")));
        }
    }
    ctx.output(&[("url", html_url)])
}
