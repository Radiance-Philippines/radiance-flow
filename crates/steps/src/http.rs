//! `http` (one request) and `wait-http` (poll until it answers).
use std::time::{Duration, Instant};

use crate::{Ctx, valid_url};

const METHODS: [&str; 6] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("radiance-flow-step")
        .build()
        .map_err(|e| format!("cannot start the http client: {e}"))
}

fn expect(ctx: &Ctx) -> Result<u16, String> {
    match ctx.with("expect") {
        None => Ok(200),
        Some(s) => s.parse::<u16>().ok().filter(|c| (100..=599).contains(c)).ok_or_else(|| format!("expect '{s}' is not an http status")),
    }
}

fn url(ctx: &Ctx) -> Result<&str, String> {
    let u = ctx.required("url")?;
    if valid_url(u) { Ok(u) } else { Err(format!("url '{u}' is not an http(s) url")) }
}

pub async fn request(ctx: &Ctx) -> Result<(), String> {
    let method = ctx.with("method").unwrap_or("GET").to_ascii_uppercase();
    if !METHODS.contains(&method.as_str()) {
        return Err(format!("method '{method}' is not one of {}", METHODS.join(", ")));
    }
    let url = url(ctx)?;
    let want = expect(ctx)?;
    let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut req = client(Duration::from_secs(60))?.request(m, url);
    if let Some(b) = ctx.with("body") {
        req = req.body(b.to_string());
    }
    let status = req.send().await.map_err(|e| format!("{method} {url} failed: {}", short(e)))?.status().as_u16();
    ctx.output(&[("status", status.to_string())])?;
    if status == want { Ok(()) } else { Err(format!("{method} {url} answered {status}, expected {want}")) }
}

pub async fn wait(ctx: &Ctx) -> Result<(), String> {
    let url = url(ctx)?;
    let want = expect(ctx)?;
    let timeout = match ctx.with("timeout") {
        None => 120,
        Some(s) => s.parse::<u64>().ok().filter(|t| (1..=3600).contains(t)).ok_or_else(|| format!("timeout '{s}' is not 1 to 3600 seconds"))?,
    };
    let client = client(Duration::from_secs(10))?;
    let start = Instant::now();
    let limit = Duration::from_secs(timeout);
    let mut last: String;
    loop {
        match client.get(url).send().await {
            Ok(r) => {
                let status = r.status().as_u16();
                if status == want {
                    return ctx.output(&[("status", status.to_string()), ("seconds", start.elapsed().as_secs().to_string())]);
                }
                last = format!("answered {status}");
            }
            Err(e) => last = short(e),
        }
        if start.elapsed() + ctx.poll_interval > limit {
            return Err(format!("{url} did not answer {want} within {timeout}s (last: {last})"));
        }
        tokio::time::sleep(ctx.poll_interval).await;
    }
}

/// The reqwest error without its url (it may carry a query string).
fn short(e: reqwest::Error) -> String {
    e.without_url().to_string()
}
