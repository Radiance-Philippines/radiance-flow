#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The runner's artifact folder: what `store` accepts, retention and the read-only listener.
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use radiance_flow_proto::artifact_wire::{self as aw, Entry};
use radiance_flow_worker::ArtifactsConfig;
use radiance_flow_worker::artifacts::{cleanup, open_beneath, parse_request, select_expired, serve_on, store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn cfg(root: &Path) -> ArtifactsConfig {
    ArtifactsConfig { root: root.to_path_buf(), listen: None, secret_file: None, keep_days: 30 }
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes))
}

/// A workspace with these files and the `flow.artifacts` output a step would have written for them.
fn step(ws: &Path, files: &[(&str, &[u8])]) -> HashMap<String, String> {
    let mut entries = Vec::new();
    for (rel, data) in files {
        let p = ws.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        let name = aw::clean_name(rel).unwrap();
        entries.push(Entry { name, path: (*rel).to_string(), size: data.len() as u64, sha256: sha(data), key: String::new() });
    }
    HashMap::from([(aw::OUTPUT_KEY.to_string(), aw::encode(&entries).unwrap())])
}

#[test]
fn stores_under_pipeline_and_run_number_with_mode_0640() {
    let d = tempfile::tempdir().unwrap();
    let (ws, root) = (d.path().join("ws"), d.path().join("art"));
    let mut out = step(&ws, &[("out/evidence.html", b"<html>ok</html>")]);
    store(&cfg(&root), "826 ci/../x", 7, &ws, &mut out).unwrap();
    let got = aw::decode(&out[aw::OUTPUT_KEY]).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].key, aw::key("826 ci/../x", 7, "evidence"));
    assert!(got[0].path.is_empty());
    let file = root.join(&got[0].key);
    assert_eq!(std::fs::read(&file).unwrap(), b"<html>ok</html>");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
    // nothing escaped the root
    assert!(!d.path().join("x").exists());
    assert!(root.join(&got[0].key).is_file());
}

#[test]
fn checks_again_what_the_step_said() {
    let d = tempfile::tempdir().unwrap();
    let (ws, root) = (d.path().join("ws"), d.path().join("art"));
    let c = cfg(&root);
    // not html
    let mut o = step(&ws, &[("a.png", b"x")]);
    assert!(store(&c, "p", 1, &ws, &mut o).unwrap_err().contains("only .html"));
    // the file changed after the step hashed it
    let mut o = step(&ws, &[("a.html", b"one")]);
    std::fs::write(ws.join("a.html"), b"two").unwrap();
    assert!(store(&c, "p", 1, &ws, &mut o).unwrap_err().contains("changed after"));
    assert!(!root.join(aw::key("p", 1, "a")).exists());
    // a path that climbs out, an absolute one, an unclean name
    for path in ["../secret.html", "/etc/passwd.html"] {
        let e = Entry { name: "x".into(), path: path.into(), size: 1, sha256: sha(b"x"), key: String::new() };
        let mut o = HashMap::from([(aw::OUTPUT_KEY.to_string(), aw::encode(&[e]).unwrap())]);
        assert!(store(&c, "p", 1, &ws, &mut o).unwrap_err().contains("bad path"), "{path}");
    }
    let e = Entry { name: "../x".into(), path: "a.html".into(), size: 1, sha256: sha(b"x"), key: String::new() };
    let mut o = HashMap::from([(aw::OUTPUT_KEY.to_string(), aw::encode(&[e]).unwrap())]);
    assert!(store(&c, "p", 1, &ws, &mut o).unwrap_err().contains("not clean"));
    // a symlink in the workspace pointing at a root-only file is not followed
    std::fs::write(d.path().join("secret.html"), b"s").unwrap();
    std::os::unix::fs::symlink(d.path().join("secret.html"), ws.join("link.html")).unwrap();
    let e = Entry { name: "link".into(), path: "link.html".into(), size: 1, sha256: sha(b"s"), key: String::new() };
    let mut o = HashMap::from([(aw::OUTPUT_KEY.to_string(), aw::encode(&[e]).unwrap())]);
    assert!(store(&c, "p", 1, &ws, &mut o).unwrap_err().contains("plain file"));
    // no run number, no output
    assert!(store(&c, "p", 0, &ws, &mut HashMap::new()).is_err());
}

#[test]
fn ten_per_run_across_steps_and_a_same_name_is_replaced() {
    let d = tempfile::tempdir().unwrap();
    let (ws, root) = (d.path().join("ws"), d.path().join("art"));
    let c = cfg(&root);
    let first: Vec<(String, Vec<u8>)> = (0..8).map(|i| (format!("a{i}.html"), vec![b'x'; i + 1])).collect();
    let first_ref: Vec<(&str, &[u8])> = first.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    store(&c, "p", 3, &ws, &mut step(&ws, &first_ref)).unwrap();
    // three more would be 11
    let more = [("b0.html", &b"1"[..]), ("b1.html", b"2"), ("b2.html", b"3")];
    assert!(store(&c, "p", 3, &ws, &mut step(&ws, &more)).unwrap_err().contains("at most 10"));
    // replacing a0 and adding one is 9
    let again = [("a0.html", &b"new"[..]), ("b0.html", b"1")];
    store(&c, "p", 3, &ws, &mut step(&ws, &again)).unwrap();
    assert_eq!(std::fs::read(root.join(aw::key("p", 3, "a0"))).unwrap(), b"new");
    // another run has its own count
    store(&c, "p", 4, &ws, &mut step(&ws, &more)).unwrap();
}

#[test]
fn a_non_text_file_is_refused_even_if_the_step_missed_it() {
    let d = tempfile::tempdir().unwrap();
    let (ws, root) = (d.path().join("ws"), d.path().join("art"));
    let mut o = step(&ws, &[("a.html", &[0x7f, b'E', b'L', b'F', 0, 0])]);
    assert!(store(&cfg(&root), "p", 1, &ws, &mut o).unwrap_err().contains("HTML text"));
    assert!(std::fs::read_dir(root.join(aw::clean_pipeline("p")).join("1")).unwrap().next().is_none(), "no partial file is left");
}

#[test]
fn retention_picks_only_folders_older_than_the_limit() {
    let now = SystemTime::now();
    let day = Duration::from_secs(86_400);
    let runs = vec![
        ("old".into(), now - 31 * day),
        ("edge".into(), now - 30 * day + Duration::from_secs(60)),
        ("new".into(), now - day),
        ("future".into(), now + day),
    ];
    assert_eq!(select_expired(&runs, now, 30), [Path::new("old")]);
    assert_eq!(select_expired(&runs, now, 1).len(), 2);
}

#[test]
fn cleanup_removes_old_runs_counts_them_and_keeps_the_rest() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("art");
    let (ws, c) = (d.path().join("ws"), cfg(&root));
    store(&c, "p", 1, &ws, &mut step(&ws, &[("a.html", b"aaaa"), ("b.html", b"bb")])).unwrap();
    store(&c, "p", 2, &ws, &mut step(&ws, &[("c.html", b"c")])).unwrap();
    store(&c, "q", 1, &ws, &mut step(&ws, &[("d.html", b"d")])).unwrap();
    // nothing is old yet
    assert_eq!(cleanup(&root, SystemTime::now(), 30).runs, 0);
    // 31 days later everything is: 3 runs, 4 files, 8 bytes; the empty pipeline folders go too
    let later = SystemTime::now() + 31 * Duration::from_secs(86_400);
    let got = cleanup(&root, later, 30);
    assert_eq!((got.runs, got.files, got.bytes), (3, 4, 8));
    assert!(!root.join(aw::clean_pipeline("p")).exists() && !root.join(aw::clean_pipeline("q")).exists());
    assert!(root.exists());
}

#[test]
fn the_listener_asks_for_the_secret_and_a_clean_key() {
    let ok = "GET /a/p/1/e.html HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer s3\r\n\r\n";
    assert_eq!(parse_request(ok, "s3").unwrap(), "p/1/e.html");
    assert_eq!(parse_request(&ok.replace("s3", "no"), "s3").unwrap_err(), "401 Unauthorized");
    assert_eq!(parse_request("GET /a/p/1/e.html HTTP/1.1\r\n\r\n", "s3").unwrap_err(), "401 Unauthorized");
    assert_eq!(parse_request(&ok.replace("GET", "POST"), "s3").unwrap_err(), "405 Method Not Allowed");
    for bad in ["/a/../1/e.html", "/a/p/1/../e.html", "/a/p/1/e.txt", "/a/p/x/e.html", "/a/%2e%2e/1/e.html"] {
        assert_eq!(parse_request(&ok.replace("/a/p/1/e.html", bad), "s3").unwrap_err(), "400 Bad Request", "{bad}");
    }
    assert_eq!(parse_request(&ok.replace("/a/", "/b/"), "s3").unwrap_err(), "404 Not Found");
}

async fn fetch(addr: std::net::SocketAddr, path: &str, bearer: Option<&str>) -> (String, Vec<u8>) {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let auth = bearer.map(|b| format!("Authorization: Bearer {b}\r\n")).unwrap_or_default();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n{auth}\r\n").as_bytes()).await.unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.unwrap();
    let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (String::from_utf8_lossy(&all[..split]).lines().next().unwrap().to_string(), all[split + 4..].to_vec())
}

#[tokio::test]
async fn the_listener_serves_one_file_and_nothing_else() {
    let d = tempfile::tempdir().unwrap();
    let (ws, root) = (d.path().join("ws"), d.path().join("art"));
    store(&cfg(&root), "p", 1, &ws, &mut step(&ws, &[("e.html", b"<b>hi</b>")])).unwrap();
    std::fs::write(d.path().join("outside.html"), "secret").unwrap();
    std::os::unix::fs::symlink(d.path().join("outside.html"), root.join(aw::clean_pipeline("p")).join("1/evil.html")).unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(serve_on(l, root, "s3".into()));
    let k = aw::key("p", 1, "e");
    let pd = aw::clean_pipeline("p");
    let (status, body) = fetch(addr, &format!("/a/{k}"), Some("s3")).await;
    assert_eq!((status.as_str(), body.as_slice()), ("HTTP/1.1 200 OK", &b"<b>hi</b>"[..]));
    assert!(fetch(addr, &format!("/a/{k}"), None).await.0.contains("401"));
    assert!(fetch(addr, &format!("/a/{k}"), Some("wrong")).await.0.contains("401"));
    assert!(fetch(addr, &format!("/a/{pd}/1/none.html"), Some("s3")).await.0.contains("404"));
    assert!(fetch(addr, "/a/p/1/../../x.html", Some("s3")).await.0.contains("400"));
    // a symlink inside the folder is not followed
    let (status, body) = fetch(addr, &format!("/a/{pd}/1/evil.html"), Some("s3")).await;
    assert!(status.contains("404") && body.is_empty());
}

#[test]
fn a_file_swapped_for_a_link_after_the_check_is_not_followed() {
    let d = tempfile::tempdir().unwrap();
    let (ws, root) = (d.path().join("ws"), d.path().join("art"));
    let secret = d.path().join("shadow");
    std::fs::write(&secret, "root:x:secret").unwrap();
    // the step checked a plain file and hashed it ...
    let mut out = step(&ws, &[("out/a.html", b"<b>fine</b>")]);
    // ... and before the worker copies it, the file is replaced by a link to a file only the worker may read
    std::fs::remove_file(ws.join("out/a.html")).unwrap();
    std::os::unix::fs::symlink(&secret, ws.join("out/a.html")).unwrap();
    let e = store(&cfg(&root), "p", 1, &ws, &mut out).unwrap_err();
    assert!(e.contains("plain file"), "{e}");
    assert!(!root.join(aw::key("p", 1, "a")).exists(), "nothing was copied");
    // the same with a folder on the way: out/ becomes a link to a folder that holds the secret under the same name
    let mut out = step(&ws, &[("sub/b.html", b"<b>fine</b>")]);
    let elsewhere = d.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("b.html"), "root:x:secret").unwrap();
    std::fs::remove_dir_all(ws.join("sub")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, ws.join("sub")).unwrap();
    let e = store(&cfg(&root), "p", 1, &ws, &mut out).unwrap_err();
    assert!(e.contains("plain file"), "{e}");
    assert!(!root.join(aw::key("p", 1, "b")).exists());
}

#[test]
fn open_beneath_refuses_links_anywhere_and_reads_plain_files() {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path().join("ws");
    std::fs::create_dir_all(ws.join("a/b")).unwrap();
    std::fs::write(ws.join("a/b/c.html"), "ok").unwrap();
    std::fs::write(d.path().join("outside.html"), "no").unwrap();
    std::os::unix::fs::symlink(d.path().join("outside.html"), ws.join("a/l.html")).unwrap();
    std::os::unix::fs::symlink(d.path(), ws.join("up")).unwrap();
    std::os::unix::fs::symlink("b", ws.join("a/bb")).unwrap();
    let read = |rel: &str| -> Result<String, String> {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut open_beneath(&ws, Path::new(rel))?, &mut s).map_err(|e| e.to_string())?;
        Ok(s)
    };
    assert_eq!(read("a/b/c.html").unwrap(), "ok");
    for bad in ["a/l.html", "up/outside.html", "a/bb/c.html", "../outside.html", "/etc/hosts", "a/b", ""] {
        assert!(read(bad).is_err(), "{bad}");
    }
}
