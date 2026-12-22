//! Finding files, reading them safely, and analysing them in parallel.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::lang::Lang;
use crate::metrics::{self, FileMetrics, Skip};

/// Paths left out unless `--no-default-excludes` is given.
const DEFAULT_EXCLUDES: [&str; 5] = [
    "node_modules/",
    "vendor/",
    "third_party/",
    "*.min.js",
    "*.bundle.js",
];

#[derive(Clone)]
pub struct Options {
    pub max_bytes: u64,
    pub parse_timeout: Duration,
    pub jobs: usize,
    pub excludes: Gitignore,
}

impl Options {
    pub fn new(
        max_bytes: u64,
        parse_timeout_ms: u64,
        jobs: usize,
        exclude: &[String],
        defaults: bool,
    ) -> Result<Self, String> {
        let mut b = GitignoreBuilder::new("");
        let defaults = defaults.then_some(DEFAULT_EXCLUDES).into_iter().flatten();
        for pattern in defaults.chain(exclude.iter().map(String::as_str)) {
            b.add_line(None, pattern)
                .map_err(|e| format!("bad --exclude pattern {pattern:?}: {e}"))?;
        }
        Ok(Options {
            max_bytes,
            parse_timeout: Duration::from_millis(parse_timeout_ms),
            jobs: if jobs == 0 {
                std::thread::available_parallelism().map_or(1, |n| n.get())
            } else {
                jobs
            },
            excludes: b.build().map_err(|e| e.to_string())?,
        })
    }

    pub fn excluded(&self, path: &[u8]) -> bool {
        let path = bytes_to_path(path);
        // A leading slash or `..` would make the matcher panic or misjudge.
        let relative: PathBuf = path
            .components()
            .filter(|c| matches!(c, std::path::Component::Normal(_)))
            .collect();
        self.excludes
            .matched_path_or_any_parents(relative, false)
            .is_ignore()
    }
}

pub struct FileReport {
    /// Raw path bytes: not necessarily UTF-8.
    pub path: Vec<u8>,
    pub lang: Lang,
    pub result: Result<FileMetrics, Skip>,
}

/// Analyse files and directories on disk. Symbolic links are never followed, except
/// when the user names one directly. `.gitignore` files are honoured.
pub fn scan_paths(paths: &[PathBuf], opts: &Options) -> Result<Vec<FileReport>, String> {
    let mut found: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut unreadable = vec![];
    for root in paths {
        if !root.exists() {
            return Err(format!("no such path: {}", root.display()));
        }
        if root.is_file() {
            found.insert(path_to_bytes(root));
            continue;
        }
        for entry in ignore::WalkBuilder::new(root)
            .follow_links(false)
            .require_git(false)
            .build()
        {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    unreadable.push(e.to_string());
                    continue;
                }
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
            if !opts.excluded(&path_to_bytes(relative)) {
                found.insert(path_to_bytes(
                    entry.path().strip_prefix("./").unwrap_or(entry.path()),
                ));
            }
        }
    }
    for e in unreadable {
        eprintln!("warning: {}", crate::output::escape(e.as_bytes()));
    }
    let files: Vec<Vec<u8>> = found
        .into_iter()
        .filter(|p| Lang::from_extension(p).is_some())
        .collect();
    let next = AtomicUsize::new(0);
    let mut reports = run_workers(opts, |out| {
        while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
            let source = read_capped(&bytes_to_path(path), opts.max_bytes);
            out.push(report(path.clone(), source, opts));
        }
    });
    reports.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(reports)
}

/// Run one copy of `work` per job and gather what they produce, in no fixed order:
/// callers sort.
pub fn run_workers<R: Send>(opts: &Options, work: impl Fn(&mut Vec<R>) + Sync) -> Vec<R> {
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..opts.jobs)
            .map(|_| {
                s.spawn(|| {
                    let mut out = vec![];
                    work(&mut out);
                    out
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("worker panicked"))
            .collect()
    })
}

pub fn report(path: Vec<u8>, source: Result<Vec<u8>, Skip>, opts: &Options) -> FileReport {
    let bytes = source.as_deref().unwrap_or(&[]);
    let lang = Lang::detect(&path, bytes).expect("callers keep only known extensions");
    let result = match source {
        Ok(s) => metrics::analyze(lang, &s, opts.parse_timeout),
        Err(skip) => Err(skip),
    };
    FileReport { path, lang, result }
}

fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>, Skip> {
    let unreadable = |e: std::io::Error| Skip::Unreadable(e.to_string());
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let len = file.metadata().map_err(unreadable)?.len();
    if len > max {
        return Err(Skip::TooLarge(len));
    }
    let mut buf = Vec::with_capacity(len as usize);
    // The file may grow after the size check.
    file.take(max + 1)
        .read_to_end(&mut buf)
        .map_err(unreadable)?;
    if buf.len() as u64 > max {
        return Err(Skip::TooLarge(buf.len() as u64));
    }
    Ok(buf)
}

#[cfg(unix)]
pub fn path_to_bytes(p: &Path) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()).to_vec()
}

#[cfg(unix)]
pub fn bytes_to_path(b: &[u8]) -> PathBuf {
    PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b))
}

#[cfg(not(unix))]
pub fn path_to_bytes(p: &Path) -> Vec<u8> {
    p.to_string_lossy().replace('\\', "/").into_bytes()
}

#[cfg(not(unix))]
pub fn bytes_to_path(b: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(b).into_owned())
}
