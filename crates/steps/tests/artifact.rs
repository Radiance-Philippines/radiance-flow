#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `upload-artifact`: only `.html`, size and count limits, names, the workspace boundary.
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use radiance_flow_proto::artifact_wire::{self as aw, Entry};
use radiance_flow_steps::{Ctx, run};

fn ctx(dir: &Path, vars: &[(&str, &str)]) -> Ctx {
    let mut m: HashMap<String, String> = vars.iter().map(|(k, v)| (format!("FLOW_WITH_{k}"), (*v).to_string())).collect();
    m.insert("FLOW_OUTPUT".into(), dir.join("flow-output").to_string_lossy().into_owned());
    Ctx { vars: m, cwd: dir.to_path_buf(), poll_interval: Duration::from_millis(5) }
}

fn entries(dir: &Path) -> Vec<Entry> {
    let text = std::fs::read_to_string(dir.join("flow-output")).unwrap();
    let line = text.lines().rev().find_map(|l| l.strip_prefix("flow.artifacts=")).unwrap();
    aw::decode(line).unwrap()
}

#[tokio::test]
async fn accepts_html_and_reports_metadata() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join("out")).unwrap();
    std::fs::write(d.path().join("out/evidence.html"), "<html>hi</html>").unwrap();
    run(&ctx(d.path(), &[("FILES", "out/*.html")]), "upload-artifact").await.unwrap();
    let e = entries(d.path());
    assert_eq!(e.len(), 1);
    assert_eq!((e[0].name.as_str(), e[0].path.as_str(), e[0].size), ("evidence", "out/evidence.html", 15));
    assert_eq!(e[0].sha256.len(), 64);
    // an explicit name for one file
    run(&ctx(d.path(), &[("FILES", "out/evidence.html"), ("NAME", "826 report")]), "upload-artifact").await.unwrap();
    assert_eq!(entries(d.path())[0].name, "826-report");
}

#[tokio::test]
async fn refuses_anything_but_html() {
    let d = tempfile::tempdir().unwrap();
    for f in ["shot.png", "page.htm", "page.html.txt", "report"] {
        std::fs::write(d.path().join(f), "<html></html>").unwrap();
        let e = run(&ctx(d.path(), &[("FILES", f)]), "upload-artifact").await.unwrap_err();
        assert!(e.contains("only .html"), "{f}: {e}");
    }
    // a binary pretending to be html
    std::fs::write(d.path().join("bin.html"), [0x89u8, b'P', 0, 0, 1]).unwrap();
    assert!(run(&ctx(d.path(), &[("FILES", "bin.html")]), "upload-artifact").await.unwrap_err().contains("HTML text"));
}

#[tokio::test]
async fn limits_on_count_size_and_paths() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..11 {
        std::fs::write(d.path().join(format!("a{i}.html")), "x").unwrap();
    }
    assert!(run(&ctx(d.path(), &[("FILES", "*.html")]), "upload-artifact").await.unwrap_err().contains("at most 10"));
    // ten is fine
    std::fs::remove_file(d.path().join("a10.html")).unwrap();
    run(&ctx(d.path(), &[("FILES", "*.html")]), "upload-artifact").await.unwrap();
    assert_eq!(entries(d.path()).len(), 10);
    // a name with several files
    assert!(run(&ctx(d.path(), &[("FILES", "*.html"), ("NAME", "n")]), "upload-artifact").await.unwrap_err().contains("one file"));
    // too big (sparse file, no real disk)
    let big = std::fs::File::create(d.path().join("big.html")).unwrap();
    big.set_len(aw::MAX_FILE_BYTES + 1).unwrap();
    assert!(run(&ctx(d.path(), &[("FILES", "big.html")]), "upload-artifact").await.unwrap_err().contains("at most 50 MB"));
    // outside the workspace
    assert!(run(&ctx(d.path(), &[("FILES", "../x.html")]), "upload-artifact").await.is_err());
    assert!(run(&ctx(d.path(), &[("FILES", "/etc/hosts")]), "upload-artifact").await.is_err());
    // a symlink out of the workspace is refused
    std::os::unix::fs::symlink("/etc/hostname", d.path().join("link.html")).unwrap();
    assert!(run(&ctx(d.path(), &[("FILES", "link.html")]), "upload-artifact").await.unwrap_err().contains("regular file"));
}
