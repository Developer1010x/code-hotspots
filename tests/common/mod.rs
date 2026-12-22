//! Scratch directories and git repositories for the integration tests.
#![allow(dead_code)] // each test binary uses a different part

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

pub const DAY: i64 = 86_400;
/// Commit dates are counted from here.
pub const T0: i64 = 1_700_000_000;

pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new(name: &str) -> Dir {
        let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }

    pub fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let p = self.0.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    /// A git repository that ignores the developer's own configuration.
    pub fn repo(name: &str) -> Dir {
        let d = Dir::new(name);
        d.git(&["init", "-q", "-b", "main"]);
        d
    }

    pub fn git(&self, args: &[&str]) -> String {
        self.git_as("Ann", T0, args)
    }

    pub fn git_as(&self, who: &str, time: i64, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(&self.0)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", who)
            .env("GIT_COMMITTER_NAME", who)
            .env("GIT_AUTHOR_EMAIL", format!("{who}@example.org"))
            .env("GIT_COMMITTER_EMAIL", format!("{who}@example.org"))
            .env("GIT_AUTHOR_DATE", format!("@{time} +0000"))
            .env("GIT_COMMITTER_DATE", format!("@{time} +0000"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
        text(&out.stdout).trim().to_string()
    }

    /// Commit everything as `who`, `day` days after `T0`.
    pub fn commit(&self, who: &str, day: i64) {
        self.git(&["add", "-A"]);
        self.git_as(
            who,
            T0 + day * DAY,
            &["commit", "-q", "--allow-empty", "-m", "c"],
        );
    }

    /// Run the program here.
    pub fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_code-hotspots"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    pub fn json(&self, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.extend(["--format", "json"]);
        let out = self.run(&args);
        assert!(out.status.code() < Some(2), "{}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

pub fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The row of `rows` whose `key` equals `value`.
#[track_caller]
pub fn row<'a>(rows: &'a Value, key: &str, value: &str) -> &'a Value {
    let found = rows.as_array().unwrap().iter().find(|r| r[key] == value);
    found.unwrap_or_else(|| panic!("no {key}={value} in {rows:#}"))
}
