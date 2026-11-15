//! /etc/passwd and the current ids, without libc calls.

use std::path::Path;

use crate::{Result, err};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

#[derive(Debug, Clone, Default)]
pub struct Passwd {
    users: Vec<User>,
}

impl Passwd {
    /// Parses passwd text (`name:x:uid:gid:gecos:home:shell`); bad lines are skipped.
    pub fn parse(text: &str) -> Self {
        let users = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                if f.len() < 6 {
                    return None;
                }
                Some(User { name: f[0].to_string(), uid: f[2].parse().ok()?, gid: f[3].parse().ok()?, home: f[5].to_string() })
            })
            .collect();
        Self { users }
    }

    pub fn load() -> Result<Self> {
        Self::load_from(Path::new("/etc/passwd"))
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| err(format!("cannot read {}: {e}", path.display())))?;
        Ok(Self::parse(&text))
    }

    pub fn by_name(&self, name: &str) -> Option<&User> {
        self.users.iter().find(|u| u.name == name)
    }

    pub fn by_uid(&self, uid: u32) -> Option<&User> {
        self.users.iter().find(|u| u.uid == uid)
    }
}

/// The process's effective uid and gid, from /proc/self/status.
pub fn current_ids() -> Result<(u32, u32)> {
    let text = std::fs::read_to_string("/proc/self/status").map_err(|e| err(format!("cannot read /proc/self/status: {e}")))?;
    parse_ids(&text).ok_or_else(|| err("cannot find Uid/Gid in /proc/self/status"))
}

fn parse_ids(status: &str) -> Option<(u32, u32)> {
    let field = |key: &str| -> Option<u32> {
        // "Uid:\treal\teffective\tsaved\tfs"
        status.lines().find_map(|l| l.strip_prefix(key))?.split_whitespace().nth(1)?.parse().ok()
    };
    Some((field("Uid:")?, field("Gid:")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_passwd() {
        let p = Passwd::parse("root:x:0:0:root:/root:/bin/bash\n# c\nradmin:x:1001:1002:R:/home/radmin:/bin/bash\nbad\n");
        assert_eq!(p.by_name("radmin").unwrap(), &User { name: "radmin".into(), uid: 1001, gid: 1002, home: "/home/radmin".into() });
        assert_eq!(p.by_uid(0).unwrap().name, "root");
        assert!(p.by_name("bad").is_none());
    }

    #[test]
    fn parses_status() {
        assert_eq!(parse_ids("Name:\tx\nUid:\t1000\t1001\t1000\t1000\nGid:\t100\t200\t100\t100\n"), Some((1001, 200)));
        assert_eq!(parse_ids("nothing"), None);
    }

    #[test]
    fn current_ids_work() {
        assert!(current_ids().is_ok());
    }
}
