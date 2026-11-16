//! `release`: a GitHub Release (created, or the existing one for that tag) with every file as an asset.
use std::path::PathBuf;
use std::time::Duration;

use reqwest::{Body, Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use crate::{Ctx, github_api, glob, token, valid_repo, valid_tag};

fn base(c: &Client, tok: &str, method: reqwest::Method, url: &str) -> RequestBuilder {
    c.request(method, url)
        .bearer_auth(tok)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
}

async fn json_of(r: reqwest::Response, what: &str) -> Result<Value, String> {
    r.json::<Value>().await.map_err(|e| format!("{what}: bad answer from GitHub: {}", e.without_url()))
}

async fn fail(r: reqwest::Response, what: &str) -> String {
    let status = r.status();
    let msg = r.json::<Value>().await.ok().and_then(|v| v["message"].as_str().map(str::to_string)).unwrap_or_default();
    format!("{what} failed: {status} {msg}").trim().to_string()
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
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent("radiance-flow-step")
        .build()
        .map_err(|e| format!("cannot start the http client: {e}"))?;

    // reuse the release of an existing tag, else create it
    let r = base(&client, tok, reqwest::Method::GET, &format!("{api}/repos/{repo}/releases/tags/{tag}")).send().await.map_err(|e| format!("GitHub: {}", e.without_url()))?;
    let rel = match r.status() {
        StatusCode::OK => json_of(r, "find release").await?,
        StatusCode::NOT_FOUND => {
            let body = json!({"tag_name": tag, "name": tag, "body": notes});
            let r = base(&client, tok, reqwest::Method::POST, &format!("{api}/repos/{repo}/releases")).json(&body).send().await.map_err(|e| format!("GitHub: {}", e.without_url()))?;
            if r.status() != StatusCode::CREATED {
                return Err(fail(r, "create release").await);
            }
            json_of(r, "create release").await?
        }
        _ => return Err(fail(r, "find release").await),
    };
    let html_url = rel["html_url"].as_str().ok_or("GitHub answered no html_url")?.to_string();
    let upload = rel["upload_url"].as_str().ok_or("GitHub answered no upload_url")?;
    let upload = upload.split('{').next().unwrap_or(upload).to_string();
    let existing: Vec<(String, u64)> = rel["assets"].as_array().map(|a| a.iter().filter_map(|x| Some((x["name"].as_str()?.to_string(), x["id"].as_u64()?))).collect()).unwrap_or_default();

    for f in files {
        let name = f.file_name().and_then(|n| n.to_str()).ok_or("a file name is not UTF-8")?.to_string();
        // re-running a release replaces an asset of the same name
        if let Some((_, id)) = existing.iter().find(|(n, _)| *n == name) {
            let r = base(&client, tok, reqwest::Method::DELETE, &format!("{api}/repos/{repo}/releases/assets/{id}")).send().await.map_err(|e| format!("GitHub: {}", e.without_url()))?;
            if r.status() != StatusCode::NO_CONTENT {
                return Err(fail(r, &format!("replace asset {name}")).await);
            }
        }
        let len = std::fs::metadata(&f).map_err(|e| format!("cannot read {name}: {e}"))?.len();
        let file = tokio::fs::File::open(&f).await.map_err(|e| format!("cannot read {name}: {e}"))?;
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
        let r = base(&client, tok, reqwest::Method::POST, &upload)
            .query(&[("name", name.as_str())])
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", len)
            .body(Body::wrap_stream(stream))
            .send()
            .await
            .map_err(|e| format!("upload {name}: {}", e.without_url()))?;
        if r.status() != StatusCode::CREATED {
            return Err(fail(r, &format!("upload {name}")).await);
        }
    }
    ctx.output(&[("url", html_url)])
}
