#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Offline tests: input validation, checkout against a local bare repo, tar/sha256, release and http against a mock.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use radiance_flow_steps::{Ctx, run, valid_repo, valid_sha, valid_tag, valid_url};

fn ctx(dir: &Path, vars: &[(&str, &str)]) -> Ctx {
    let mut m: HashMap<String, String> = vars.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    m.insert("FLOW_OUTPUT".into(), dir.join("flow-output").to_string_lossy().into_owned());
    Ctx { vars: m, cwd: dir.to_path_buf(), poll_interval: Duration::from_millis(20) }
}

fn outputs(dir: &Path) -> HashMap<String, String> {
    let text = std::fs::read_to_string(dir.join("flow-output")).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

// ---- validators ----

#[test]
fn validators() {
    assert!(valid_repo("Radiance-Philippines/radiance-flow"));
    assert!(valid_repo("a.b_c/d-e.f"));
    for bad in ["x", "a/b/c", "/b", "a/", "a b/c", "a/b;c", "../b", "a/..", &format!("{}/b", "a".repeat(101)), "a/$(x)"] {
        assert!(!valid_repo(bad), "{bad}");
    }
    assert!(valid_repo(&format!("{}/{}", "a".repeat(100), "b".repeat(100))));
    assert!(valid_sha(&"a1".repeat(20)));
    for bad in [&"A1".repeat(20), &"a1".repeat(19), &"g1".repeat(20), "HEAD", ""] {
        assert!(!valid_sha(bad), "{bad}");
    }
    assert!(valid_tag("deploy-20261117-abc.1_x"));
    for bad in ["", "a/b", "a b", "v1;rm", &"t".repeat(101)] {
        assert!(!valid_tag(bad), "{bad}");
    }
    assert!(valid_url("http://127.0.0.1:1/x?y=1"));
    assert!(valid_url("https://example.com"));
    for bad in ["file:///etc/passwd", "ftp://x.y", "javascript:alert(1)", "example.com", "http://", ""] {
        assert!(!valid_url(bad), "{bad}");
    }
}

#[tokio::test]
async fn validation_of_every_step() {
    let d = tempfile::tempdir().unwrap();
    let sha = "a1".repeat(20);
    let cases: Vec<(&str, Vec<(&str, &str)>, &str)> = vec![
        ("nope", vec![], "unknown step"),
        ("checkout", vec![], "missing input 'repo'"),
        ("checkout", vec![("FLOW_WITH_REPO", "bad"), ("FLOW_WITH_SHA", &sha)], "not owner/name"),
        ("checkout", vec![("FLOW_WITH_REPO", "a/b"), ("FLOW_WITH_SHA", "HEAD")], "40 lowercase hex"),
        ("checkout", vec![("FLOW_WITH_REPO", "a/b"), ("FLOW_WITH_SHA", &sha), ("FLOW_WITH_PATH", "../x")], "inside the working directory"),
        ("checkout", vec![("FLOW_WITH_REPO", "a/b"), ("FLOW_WITH_SHA", &sha), ("FLOW_WITH_PATH", "/tmp/x")], "relative"),
        ("tar", vec![], "missing input 'dir'"),
        ("tar", vec![("FLOW_WITH_DIR", "../x")], "inside the working directory"),
        ("tar", vec![("FLOW_WITH_DIR", "/etc")], "relative"),
        ("tar", vec![("FLOW_WITH_DIR", "src"), ("FLOW_WITH_OUT", "../o.tgz")], "inside the working directory"),
        ("tar", vec![("FLOW_WITH_DIR", "nodir")], "not a directory"),
        ("sha256", vec![], "missing input 'files'"),
        ("sha256", vec![("FLOW_WITH_FILES", "../x")], "inside the working directory"),
        ("sha256", vec![("FLOW_WITH_FILES", "/etc/passwd")], "relative"),
        ("sha256", vec![("FLOW_WITH_FILES", "none*")], "no file matches"),
        ("release", vec![("FLOW_WITH_TAG", "v1"), ("FLOW_WITH_FILES", "x")], "missing input 'repo'"),
        ("release", vec![("FLOW_WITH_REPO", "bad"), ("FLOW_WITH_TAG", "v1"), ("FLOW_WITH_FILES", "x")], "not owner/name"),
        ("release", vec![("FLOW_WITH_REPO", "a/b"), ("FLOW_WITH_TAG", "v 1"), ("FLOW_WITH_FILES", "x")], "tag"),
        ("release", vec![("FLOW_WITH_REPO", "a/b"), ("FLOW_WITH_TAG", "v1"), ("FLOW_WITH_FILES", "../x")], "inside the working directory"),
        ("http", vec![], "missing input 'url'"),
        ("http", vec![("FLOW_WITH_URL", "file:///etc/passwd")], "not an http(s) url"),
        ("http", vec![("FLOW_WITH_URL", "http://127.0.0.1:1"), ("FLOW_WITH_METHOD", "TRACE")], "method"),
        ("http", vec![("FLOW_WITH_URL", "http://127.0.0.1:1"), ("FLOW_WITH_EXPECT", "abc")], "not an http status"),
        ("wait-http", vec![("FLOW_WITH_URL", "ftp://x")], "not an http(s) url"),
        ("wait-http", vec![("FLOW_WITH_URL", "http://127.0.0.1:1"), ("FLOW_WITH_TIMEOUT", "0")], "timeout"),
        ("wait-http", vec![("FLOW_WITH_URL", "http://127.0.0.1:1"), ("FLOW_WITH_TIMEOUT", "99999")], "timeout"),
    ];
    for (name, vars, want) in cases {
        let err = run(&ctx(d.path(), &vars), name).await.unwrap_err();
        assert!(err.contains(want), "{name} {vars:?}: '{err}' lacks '{want}'");
        assert!(!err.contains('\n'), "one line: {err}");
    }
    // release without a token fails after the inputs pass
    std::fs::write(d.path().join("x"), "x").unwrap();
    let err = run(&ctx(d.path(), &[("FLOW_WITH_REPO", "a/b"), ("FLOW_WITH_TAG", "v1"), ("FLOW_WITH_FILES", "x")]), "release").await.unwrap_err();
    assert!(err.contains("GITHUB_TOKEN"), "{err}");
}

// ---- checkout ----

#[tokio::test]
async fn checkout_local_bare_repo() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().join("remote");
    let bare = base.join("acme/widget.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare"]);
    let work = d.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    std::fs::write(work.join("a.txt"), "one").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "one"]);
    let first = git(&work, &["rev-parse", "HEAD"]);
    std::fs::write(work.join("a.txt"), "two").unwrap();
    git(&work, &["commit", "-q", "-am", "two"]);
    let second = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"]);

    let url = format!("file://{}", base.display());
    for (sha, content) in [(&second, "two"), (&first, "one")] {
        let cwd = tempfile::tempdir().unwrap();
        let c = ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", sha), ("FLOW_WITH_PATH", "src/w")]);
        run(&c, "checkout").await.unwrap();
        assert_eq!(std::fs::read_to_string(cwd.path().join("src/w/a.txt")).unwrap(), content);
        assert_eq!(git(&cwd.path().join("src/w"), &["rev-parse", "HEAD"]), *sha);
        assert_eq!(outputs(cwd.path())["sha"], *sha);
    }
    // a second checkout into the same folder moves it to the other commit
    let cwd = tempfile::tempdir().unwrap();
    for (sha, content) in [(&first, "one"), (&second, "two")] {
        let c = ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", sha)]);
        run(&c, "checkout").await.unwrap();
        assert_eq!(std::fs::read_to_string(cwd.path().join("a.txt")).unwrap(), content);
    }
    // an unknown commit fails with one line, a token never shows up
    let c = ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("GITHUB_TOKEN", "sekret-token"), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &"b2".repeat(20))]);
    let err = run(&c, "checkout").await.unwrap_err();
    assert!(err.contains("git fetch failed"), "{err}");
    assert!(!err.contains("sekret") && !err.contains('\n'));
}

#[tokio::test]
async fn checkout_depth_and_base_sha_for_change_aware_ci() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().join("remote");
    let bare = base.join("acme/widget.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare"]);
    let work = d.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    let mut shas = Vec::new();
    for (i, f) in ["a.txt", "b.txt", "c.txt", "d.txt"].iter().enumerate() {
        std::fs::write(work.join(f), i.to_string()).unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", f]);
        shas.push(git(&work, &["rev-parse", "HEAD"]));
    }
    // a pull request branched at commit 2 (index 1), with two commits of its own; main moved on to commit 4
    git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"]);
    git(&work, &["checkout", "-q", "-b", "pr", &shas[1]]);
    for f in ["p1.txt", "p2.txt"] {
        std::fs::write(work.join(f), f).unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", f]);
    }
    let head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/pr"]);
    let url = format!("file://{}", base.display());
    let count = |dir: &std::path::Path| git(dir, &["rev-list", "--count", "HEAD"]);

    // default: one commit, no base
    let cwd = tempfile::tempdir().unwrap();
    run(&ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &head)]), "checkout").await.unwrap();
    assert_eq!(count(cwd.path()), "1");
    // an empty base_sha (a push run) changes nothing
    let cwd = tempfile::tempdir().unwrap();
    run(&ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &head), ("FLOW_WITH_BASE_SHA", "")]), "checkout").await.unwrap();
    assert_eq!(count(cwd.path()), "1");

    // base_sha: the base commit is fetched with enough history for a merge base and a three-dot diff
    let base_sha = &shas[3];
    let cwd = tempfile::tempdir().unwrap();
    let c = ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &head), ("FLOW_WITH_BASE_SHA", base_sha)]);
    run(&c, "checkout").await.unwrap();
    assert_eq!(git(cwd.path(), &["rev-parse", "HEAD"]), head);
    assert_eq!(git(cwd.path(), &["merge-base", base_sha, "HEAD"]), shas[1]);
    let changed = git(cwd.path(), &["diff", "--name-only", &format!("{base_sha}...HEAD")]);
    assert_eq!(changed.lines().collect::<Vec<_>>(), ["p1.txt", "p2.txt"]);

    // an explicit depth is honoured; 0 is the whole history
    let cwd = tempfile::tempdir().unwrap();
    run(&ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &head), ("FLOW_WITH_DEPTH", "2")]), "checkout").await.unwrap();
    assert_eq!(count(cwd.path()), "2");
    let cwd = tempfile::tempdir().unwrap();
    run(&ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &head), ("FLOW_WITH_DEPTH", "0")]), "checkout").await.unwrap();
    assert_eq!(count(cwd.path()), "4");

    // bad values fail in one line before any git runs
    let cwd = tempfile::tempdir().unwrap();
    for (k, v, want) in [("FLOW_WITH_DEPTH", "-1", "depth"), ("FLOW_WITH_DEPTH", "abc", "depth"), ("FLOW_WITH_DEPTH", "10001", "depth"), ("FLOW_WITH_BASE_SHA", "main", "base_sha")] {
        let err = run(&ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &head), (k, v)]), "checkout").await.unwrap_err();
        assert!(err.contains(want) && !err.contains('\n'), "{k}={v}: {err}");
    }
    // a base commit the remote does not have fails the fetch
    let err = run(&ctx(cwd.path(), &[("FLOW_GITHUB_GIT", &url), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_SHA", &head), ("FLOW_WITH_BASE_SHA", &"b2".repeat(20))]), "checkout").await.unwrap_err();
    assert!(err.contains("git fetch failed"), "{err}");
}

// ---- tar and sha256 ----

#[tokio::test]
async fn tar_and_sha256_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    std::fs::create_dir_all(p.join("site/sub")).unwrap();
    std::fs::write(p.join("site/index.html"), "<h1>hi</h1>").unwrap();
    std::fs::write(p.join("site/sub/app.js"), "console.log(1)").unwrap();

    run(&ctx(p, &[("FLOW_WITH_DIR", "site"), ("FLOW_WITH_OUT", "dist/site.tar.gz")]), "tar").await.unwrap();
    let o = outputs(p);
    assert_eq!(o["file"], "dist/site.tar.gz");
    assert_eq!(o["sha256"].len(), 64);

    // sha256 step agrees with the tar step and with the system sha256sum
    let _ = std::fs::remove_file(p.join("flow-output"));
    run(&ctx(p, &[("FLOW_WITH_FILES", "dist/*.tar.gz site/*.html")]), "sha256").await.unwrap();
    let h = outputs(p);
    assert_eq!(h["site.tar.gz"], o["sha256"]);
    let sys = std::process::Command::new("sha256sum").arg("dist/site.tar.gz").current_dir(p).output().unwrap();
    assert!(String::from_utf8_lossy(&sys.stdout).starts_with(&o["sha256"]));
    assert_eq!(h["all"].split("\\n").count(), 2);
    assert!(h["all"].starts_with(&format!("{}  dist/site.tar.gz", o["sha256"])));
    // known vector
    std::fs::write(p.join("abc.txt"), "abc").unwrap();
    run(&ctx(p, &[("FLOW_WITH_FILES", "abc.txt")]), "sha256").await.unwrap();
    assert_eq!(outputs(p)["abc.txt"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");

    // untar and compare the content
    let x = p.join("x");
    std::fs::create_dir_all(&x).unwrap();
    let st = std::process::Command::new("tar").args(["-xzf", "dist/site.tar.gz", "-C", "x"]).current_dir(p).status().unwrap();
    assert!(st.success());
    assert_eq!(std::fs::read_to_string(x.join("sub/app.js")).unwrap(), "console.log(1)");
    assert_eq!(std::fs::read_to_string(x.join("index.html")).unwrap(), "<h1>hi</h1>");

    // default out name, and out inside dir is refused
    run(&ctx(p, &[("FLOW_WITH_DIR", "site")]), "tar").await.unwrap();
    assert!(p.join("out.tar.gz").is_file());
    let err = run(&ctx(p, &[("FLOW_WITH_DIR", "site"), ("FLOW_WITH_OUT", "site/o.tgz")]), "tar").await.unwrap_err();
    assert!(err.contains("inside dir"), "{err}");
}

// ---- mock server ----

#[derive(Debug, Clone)]
struct Rec {
    method: String,
    uri: String,
    auth: Option<String>,
    body: Vec<u8>,
}

#[derive(Clone)]
struct Mock {
    port: u16,
    calls: Arc<Mutex<Vec<Rec>>>,
    release_exists: bool,
    hits: Arc<Mutex<u32>>,
}

async fn handler(State(m): State<Mock>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> axum::response::Response {
    m.calls.lock().unwrap().push(Rec {
        method: method.to_string(),
        uri: uri.to_string(),
        auth: headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string),
        body: body.to_vec(),
    });
    let path = uri.path().to_string();
    let rel = |assets: &str| {
        format!(
            r#"{{"id":7,"html_url":"https://github.com/acme/widget/releases/tag/v1","upload_url":"http://127.0.0.1:{}/uploads/acme/widget/releases/7/assets{{?name,label}}","assets":{assets}}}"#,
            m.port
        )
    };
    let json = |code: StatusCode, s: String| (code, [("content-type", "application/json")], s).into_response();
    match (method.as_str(), path.as_str()) {
        ("GET", "/repos/acme/widget/releases/tags/v1") if m.release_exists => json(StatusCode::OK, rel(r#"[{"id":55,"name":"a.bin"}]"#)),
        ("GET", "/repos/acme/widget/releases/tags/v1") => json(StatusCode::NOT_FOUND, r#"{"message":"Not Found"}"#.into()),
        ("POST", "/repos/acme/widget/releases") => json(StatusCode::CREATED, rel("[]")),
        ("DELETE", "/repos/acme/widget/releases/assets/55") => StatusCode::NO_CONTENT.into_response(),
        ("POST", "/uploads/acme/widget/releases/7/assets") => json(StatusCode::CREATED, r#"{"id":1}"#.into()),
        ("GET", "/ok") => "ok".into_response(),
        ("POST", "/echo") => (StatusCode::CREATED, body).into_response(),
        ("GET", "/teapot") => StatusCode::IM_A_TEAPOT.into_response(),
        ("GET", "/redirect") => (StatusCode::FOUND, [("location", "/ok")]).into_response(),
        ("GET", "/slow") => {
            let mut h = m.hits.lock().unwrap();
            *h += 1;
            if *h >= 3 { StatusCode::OK.into_response() } else { StatusCode::SERVICE_UNAVAILABLE.into_response() }
        }
        _ => json(StatusCode::NOT_FOUND, r#"{"message":"no route"}"#.into()),
    }
}

async fn mock(release_exists: bool) -> Mock {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m = Mock { port: l.local_addr().unwrap().port(), calls: Arc::default(), release_exists, hits: Arc::default() };
    let app = Router::new().fallback(handler).with_state(m.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    m
}

// ---- release ----

#[tokio::test]
async fn release_creates_and_uploads() {
    let m = mock(false).await;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.bin"), vec![7u8; 200_000]).unwrap();
    std::fs::write(d.path().join("a.sha256"), "abc  a.bin\n").unwrap();
    let api = format!("http://127.0.0.1:{}", m.port);
    let c = ctx(
        d.path(),
        &[("FLOW_GITHUB_API", &api), ("GITHUB_TOKEN", "tok123"), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_TAG", "v1"), ("FLOW_WITH_FILES", "a.* "), ("FLOW_WITH_NOTES", "hello notes")],
    );
    run(&c, "release").await.unwrap();
    assert_eq!(outputs(d.path())["url"], "https://github.com/acme/widget/releases/tag/v1");

    let calls = m.calls.lock().unwrap().clone();
    let seq: Vec<String> = calls.iter().map(|r| format!("{} {}", r.method, r.uri)).collect();
    assert_eq!(
        seq,
        [
            "GET /repos/acme/widget/releases/tags/v1",
            "POST /repos/acme/widget/releases",
            "POST /uploads/acme/widget/releases/7/assets?name=a.bin",
            "POST /uploads/acme/widget/releases/7/assets?name=a.sha256",
        ]
    );
    assert!(calls.iter().all(|r| r.auth.as_deref() == Some("Bearer tok123")));
    let created: serde_json::Value = serde_json::from_slice(&calls[1].body).unwrap();
    assert_eq!(created["tag_name"], "v1");
    assert_eq!(created["body"], "hello notes");
    assert_eq!(calls[2].body, vec![7u8; 200_000]);
    assert_eq!(calls[3].body, b"abc  a.bin\n");
}

#[tokio::test]
async fn release_reuses_existing_tag_and_replaces_asset() {
    let m = mock(true).await;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.bin"), "new").unwrap();
    let api = format!("http://127.0.0.1:{}/", m.port);
    let c = ctx(d.path(), &[("FLOW_GITHUB_API", &api), ("GITHUB_TOKEN", "t"), ("FLOW_WITH_REPO", "acme/widget"), ("FLOW_WITH_TAG", "v1"), ("FLOW_WITH_FILES", "a.bin")]);
    run(&c, "release").await.unwrap();
    let seq: Vec<String> = m.calls.lock().unwrap().iter().map(|r| format!("{} {}", r.method, r.uri)).collect();
    assert_eq!(
        seq,
        ["GET /repos/acme/widget/releases/tags/v1", "DELETE /repos/acme/widget/releases/assets/55", "POST /uploads/acme/widget/releases/7/assets?name=a.bin"]
    );
}

#[tokio::test]
async fn release_api_failure_is_one_line() {
    let m = mock(false).await;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.bin"), "x").unwrap();
    let api = format!("http://127.0.0.1:{}", m.port);
    // another repo: the mock answers 404 on create
    let c = ctx(d.path(), &[("FLOW_GITHUB_API", &api), ("GITHUB_TOKEN", "t"), ("FLOW_WITH_REPO", "other/repo"), ("FLOW_WITH_TAG", "v1"), ("FLOW_WITH_FILES", "a.bin")]);
    let err = run(&c, "release").await.unwrap_err();
    assert!(err.contains("404"), "{err}");
    assert!(!err.contains('\n'));
}

// ---- http and wait-http ----

#[tokio::test]
async fn http_step() {
    let m = mock(false).await;
    let d = tempfile::tempdir().unwrap();
    let u = |p: &str| format!("http://127.0.0.1:{}{p}", m.port);

    run(&ctx(d.path(), &[("FLOW_WITH_URL", &u("/ok"))]), "http").await.unwrap();
    assert_eq!(outputs(d.path())["status"], "200");

    run(&ctx(d.path(), &[("FLOW_WITH_URL", &u("/echo")), ("FLOW_WITH_METHOD", "post"), ("FLOW_WITH_BODY", "payload"), ("FLOW_WITH_EXPECT", "201")]), "http").await.unwrap();
    assert_eq!(m.calls.lock().unwrap().last().unwrap().body, b"payload");

    // a redirect is not followed, so expect can name it
    run(&ctx(d.path(), &[("FLOW_WITH_URL", &u("/redirect")), ("FLOW_WITH_EXPECT", "302")]), "http").await.unwrap();

    let err = run(&ctx(d.path(), &[("FLOW_WITH_URL", &u("/teapot"))]), "http").await.unwrap_err();
    assert!(err.contains("418") && err.contains("expected 200"), "{err}");
    assert_eq!(outputs(d.path())["status"], "418");

    // nothing listens there
    let err = run(&ctx(d.path(), &[("FLOW_WITH_URL", "http://127.0.0.1:1/")]), "http").await.unwrap_err();
    assert!(err.contains("failed") && !err.contains('\n'), "{err}");
}

#[tokio::test]
async fn wait_http_step() {
    let m = mock(false).await;
    let d = tempfile::tempdir().unwrap();
    let u = |p: &str| format!("http://127.0.0.1:{}{p}", m.port);

    run(&ctx(d.path(), &[("FLOW_WITH_URL", &u("/slow")), ("FLOW_WITH_TIMEOUT", "30")]), "wait-http").await.unwrap();
    assert_eq!(*m.hits.lock().unwrap(), 3, "two 503 answers, then 200");
    let o = outputs(d.path());
    assert_eq!(o["status"], "200");
    assert!(o["seconds"].parse::<u64>().is_ok());

    // expect something other than 200
    run(&ctx(d.path(), &[("FLOW_WITH_URL", &u("/teapot")), ("FLOW_WITH_EXPECT", "418")]), "wait-http").await.unwrap();

    // never answers the expected status: times out
    let mut c = ctx(d.path(), &[("FLOW_WITH_URL", &u("/teapot")), ("FLOW_WITH_TIMEOUT", "1")]);
    c.poll_interval = Duration::from_millis(100);
    let err = run(&c, "wait-http").await.unwrap_err();
    assert!(err.contains("did not answer 200 within 1s") && err.contains("418"), "{err}");
}
