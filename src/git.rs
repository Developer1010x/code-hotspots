//! Running git on a repository we do not trust.
//!
//! A repository can carry a `.git/config` that names programs to run: pagers,
//! diff drivers, text conversion filters, a filesystem monitor, a GPG binary, hooks.
//! Every call here goes through `Git::command`, which starts git directly (no shell),
//! with a cleared environment and those settings overridden, and uses only plumbing
//! or log commands that never touch the working tree.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub struct Git {
    repo: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    pub path: Vec<u8>,
    pub oid: String,
    pub size: u64,
}

/// One changed file between two trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
}

impl Git {
    pub fn open(repo: &Path) -> Result<Git, String> {
        let git = Git { repo: repo.into() };
        git.text(&["rev-parse", "--git-dir"])
            .map_err(|e| format!("{} is not a usable git repository: {e}", repo.display()))?;
        Ok(git)
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        c.env_clear();
        for key in ["PATH", "HOME", "XDG_CONFIG_HOME", "SystemRoot", "TMPDIR"] {
            if let Some(v) = std::env::var_os(key) {
                c.env(key, v);
            }
        }
        c.env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            // A partial clone would otherwise fetch missing objects through a
            // transport the repository's config chooses.
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "none")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        c.arg("--no-pager").arg("-C").arg(&self.repo);
        for setting in [
            "core.fsmonitor=false",
            "core.hooksPath=/dev/null",
            "core.quotePath=true",
            "log.showSignature=false",
            "log.mailmap=true",
            "diff.renameLimit=2000",
            "diff.orderFile=/dev/null",
            "diff.suppressBlankEmpty=false",
        ] {
            c.arg("-c").arg(setting);
        }
        c.args(args).stdin(Stdio::null());
        c
    }

    pub fn bytes(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let out = self
            .command(args)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args[0],
                crate::output::escape(out.stderr.trim_ascii())
            ));
        }
        Ok(out.stdout)
    }

    fn text(&self, args: &[&str]) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.bytes(args)?).trim().into())
    }

    /// Resolve user input to a full commit id. Everything later uses the id, so user
    /// input never reaches another git command.
    pub fn resolve(&self, rev: &str) -> Result<String, String> {
        self.text(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ])
        .map_err(|_| format!("{rev:?} does not name a commit"))
    }

    pub fn merge_base(&self, a: &str, b: &str) -> Result<String, String> {
        self.text(&["merge-base", a, b])
            .map_err(|_| "the two commits share no history (is this a shallow clone?)".into())
    }

    pub fn is_shallow(&self) -> Result<bool, String> {
        Ok(self.text(&["rev-parse", "--is-shallow-repository"])? == "true")
    }

    pub fn commit_time(&self, commit: &str) -> Result<i64, String> {
        let t = self.text(&["show", "-s", "--no-show-signature", "--format=%ct", commit])?;
        t.parse().map_err(|_| format!("bad commit time {t:?}"))
    }

    /// Regular files in a commit. Symbolic links and submodules are left out.
    pub fn files(&self, commit: &str) -> Result<Vec<Blob>, String> {
        let out = self.bytes(&["ls-tree", "-r", "-l", "-z", "--full-tree", commit])?;
        let mut blobs = vec![];
        for record in out.split(|&b| b == 0).filter(|r| !r.is_empty()) {
            let tab = record.iter().position(|&b| b == b'\t');
            let tab = tab.ok_or("unexpected ls-tree output")?;
            let meta = String::from_utf8_lossy(&record[..tab]);
            let mut meta = meta.split_ascii_whitespace();
            let (mode, _, oid, size) = (meta.next(), meta.next(), meta.next(), meta.next());
            if !matches!(mode, Some("100644" | "100755" | "100664")) {
                continue;
            }
            blobs.push(Blob {
                path: record[tab + 1..].to_vec(),
                oid: oid.ok_or("unexpected ls-tree output")?.into(),
                size: size.and_then(|s| s.parse().ok()).unwrap_or(0),
            });
        }
        Ok(blobs)
    }

    /// Files that differ between two commits, with renames paired up.
    pub fn changes(&self, base: &str, head: &str) -> Result<Vec<Change>, String> {
        let out = self.bytes(&[
            "diff-tree",
            "-r",
            "-z",
            "-M",
            "--name-status",
            "--no-ext-diff",
            "--no-textconv",
            base,
            head,
        ])?;
        let mut fields = out.split(|&b| b == 0).filter(|f| !f.is_empty());
        let mut changes = vec![];
        while let Some(status) = fields.next() {
            let mut path = || {
                fields
                    .next()
                    .map(<[u8]>::to_vec)
                    .ok_or("unexpected diff-tree output")
            };
            let (old, new) = match status[0] {
                b'A' => (None, Some(path()?)),
                b'D' => (Some(path()?), None),
                b'R' => (Some(path()?), Some(path()?)),
                _ => {
                    let p = path()?;
                    (Some(p.clone()), Some(p))
                }
            };
            changes.push(Change { old, new });
        }
        Ok(changes)
    }

    /// Read many objects through one `git cat-file --batch` process, which returns
    /// stored bytes without running any filter.
    pub fn reader<'a>(&self, blobs: &'a [Blob]) -> Result<BlobReader<'a>, String> {
        let mut child = self
            .command(&["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = BufReader::new(child.stdout.take().expect("piped"));
        Ok(BlobReader {
            child,
            stdin: Some(stdin),
            stdout,
            blobs,
            next: 0,
        })
    }
}

pub struct BlobReader<'a> {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    blobs: &'a [Blob],
    next: usize,
}

impl<'a> BlobReader<'a> {
    pub fn next_blob(&mut self) -> Result<Option<(&'a Blob, Vec<u8>)>, String> {
        let Some(blob) = self.blobs.get(self.next) else {
            return Ok(None);
        };
        self.next += 1;
        self.read(&blob.oid)
            .map(|data| Some((blob, data)))
            .map_err(|e| format!("git cat-file: {e}"))
    }

    fn read(&mut self, oid: &str) -> std::io::Result<Vec<u8>> {
        let stdin = self.stdin.as_mut().expect("open until drop");
        writeln!(stdin, "{oid}")?;
        stdin.flush()?;
        let mut header = String::new();
        self.stdout.read_line(&mut header)?;
        // "<oid> blob <size>" or "<oid> missing".
        let size: usize = header
            .trim()
            .rsplit(' ')
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| std::io::Error::other(format!("object {oid} is not available")))?;
        let mut data = vec![0; size + 1];
        self.stdout.read_exact(&mut data)?;
        data.pop();
        Ok(data)
    }
}

impl Drop for BlobReader<'_> {
    fn drop(&mut self) {
        self.stdin = None; // end of input: git exits
        let _ = self.child.wait();
    }
}

/// Undo git's C-style quoting of a path in a patch header.
pub fn unquote(s: &[u8]) -> Vec<u8> {
    let Some(inner) = s.strip_prefix(b"\"").and_then(|s| s.strip_suffix(b"\"")) else {
        return s.to_vec();
    };
    let mut out = vec![];
    let mut i = 0;
    while i < inner.len() {
        if inner[i] != b'\\' || i + 1 == inner.len() {
            out.push(inner[i]);
            i += 1;
            continue;
        }
        let c = inner[i + 1];
        i += 2;
        out.push(match c {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'0'..=b'3' if i + 2 <= inner.len() => {
                let v = (c - b'0') as u32 * 64
                    + inner[i].wrapping_sub(b'0') as u32 * 8
                    + inner[i + 1].wrapping_sub(b'0') as u32;
                i += 2;
                v as u8
            }
            other => other,
        });
    }
    out
}

pub type PathMap<T> = BTreeMap<Vec<u8>, T>;

#[cfg(test)]
mod tests {
    use super::unquote;

    #[test]
    fn unquoting() {
        assert_eq!(unquote(b"a/plain"), b"a/plain");
        assert_eq!(
            unquote(br#""a/\303\251 \"q\"\t\\""#),
            "a/é \"q\"\t\\".as_bytes()
        );
    }
}
