//! Combining complexity and history into a rank.

use std::path::Path;
use std::sync::Mutex;

use serde::Serialize;

use crate::git::{Blob, Git};
use crate::history::{self, FileChurn, FunctionChurn, Window};
use crate::lang::Lang;
use crate::metrics::Skip;
use crate::scan::{self, FileReport, Options};

/// `ln(1 + complexity) * ln(1 + recent) * ln(1 + authors)`.
///
/// * complexity: cyclomatic plus cognitive.
/// * recent: number of changes, each weighted by 0.5^(age / half-life).
/// * authors: distinct authors of the file in the window, at least 1.
///
/// Logs because all three are heavily skewed. No fitted weights: this formula was
/// fixed before the evaluation was run and was not adjusted afterwards.
pub fn score(complexity: u64, recent: f64, authors: u32) -> f64 {
    (complexity as f64).ln_1p() * recent.ln_1p() * f64::from(authors.max(1)).ln_1p()
}

pub struct FileHotspot {
    pub report: FileReport,
    pub churn: FileChurn,
    /// Parallel to `report`'s functions.
    pub functions: Vec<FunctionChurn>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Position {
    pub file: usize,
    pub function: usize,
    pub score: f64,
}

pub struct Hotspots {
    pub commit: String,
    pub commit_time: i64,
    pub shallow: bool,
    pub files: Vec<FileHotspot>,
}

pub fn hotspots(
    repo: &Path,
    rev: &str,
    since_days: u32,
    half_life_days: f64,
    opts: &Options,
) -> Result<Hotspots, String> {
    let git = Git::open(repo)?;
    let commit = git.resolve(rev)?;
    let commit_time = git.commit_time(&commit)?;
    let shallow = git.is_shallow()?;
    let window = Window {
        now: commit_time,
        since_days,
        half_life_days,
    };

    let blobs: Vec<Blob> = git
        .files(&commit)?
        .into_iter()
        .filter(|b| Lang::from_extension(&b.path).is_some() && !opts.excluded(&b.path))
        .collect();
    // The per-file log does not depend on the analysis, so run them side by side.
    let paths: Vec<Vec<u8>> = {
        let mut p: Vec<_> = blobs.iter().map(|b| b.path.clone()).collect();
        p.sort();
        p
    };
    let (reports, churn) = std::thread::scope(|s| {
        let log = s.spawn(|| history::file_churn(&git, &commit, &paths, &window));
        let reports = analyze_blobs(&git, &blobs, opts);
        (reports, log.join().expect("log thread panicked"))
    });
    let (reports, churn) = (reports?, churn?);

    let ranges: Vec<Vec<(usize, usize)>> = reports
        .iter()
        .map(|r| match &r.result {
            Ok(m) => m
                .functions
                .iter()
                .map(|f| (f.start_line, f.end_line))
                .collect(),
            Err(_) => vec![],
        })
        .collect();
    let functions = history::function_churn(&git, &commit, &paths, &ranges, &window)?;
    let files = reports
        .into_iter()
        .zip(churn)
        .zip(functions)
        .map(|((report, churn), functions)| FileHotspot {
            report,
            churn,
            functions,
        })
        .collect();
    Ok(Hotspots {
        commit,
        commit_time,
        shallow,
        files,
    })
}

/// Read blobs through one git process and analyse them on all workers. The result is
/// sorted by path.
pub fn analyze_blobs(git: &Git, blobs: &[Blob], opts: &Options) -> Result<Vec<FileReport>, String> {
    let (small, large): (Vec<Blob>, Vec<Blob>) = blobs
        .iter()
        .cloned()
        .partition(|b| b.size <= opts.max_bytes);
    let reader = Mutex::new(git.reader(&small)?);
    let results = scan::run_workers(opts, |out: &mut Vec<Result<FileReport, String>>| {
        loop {
            let next = reader.lock().expect("no panic while reading").next_blob();
            match next {
                Ok(None) => return,
                Ok(Some((blob, data))) => {
                    out.push(Ok(scan::report(blob.path.clone(), Ok(data), opts)));
                }
                Err(e) => {
                    out.push(Err(e));
                    return;
                }
            }
        }
    });
    let mut reports = results.into_iter().collect::<Result<Vec<_>, _>>()?;
    for b in large {
        reports.push(scan::report(b.path, Err(Skip::TooLarge(b.size)), opts));
    }
    reports.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(reports)
}

impl Hotspots {
    /// Files by falling score. Ties fall back to complexity, then to path.
    pub fn ranked_files(&self) -> Vec<(usize, f64)> {
        let mut rows: Vec<(usize, f64, u64)> = self
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let m = f.report.result.as_ref().ok()?;
                let c = m.cyclomatic + m.cognitive;
                Some((i, score(c, f.churn.recent, f.churn.authors), c))
            })
            .collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
        rows.into_iter().map(|(i, s, _)| (i, s)).collect()
    }

    /// Functions by falling score, with the file's author count.
    pub fn ranked_functions(&self) -> Vec<Position> {
        let mut rows: Vec<(Position, u64)> = vec![];
        for (file, f) in self.files.iter().enumerate() {
            let Ok(m) = &f.report.result else { continue };
            for (function, (metrics, churn)) in m.functions.iter().zip(&f.functions).enumerate() {
                let c = metrics.cyclomatic + metrics.cognitive;
                let position = Position {
                    file,
                    function,
                    score: score(c, churn.recent, f.churn.authors),
                };
                rows.push((position, c));
            }
        }
        rows.sort_by(|(a, ac), (b, bc)| {
            b.score
                .total_cmp(&a.score)
                .then(bc.cmp(ac))
                .then((a.file, a.function).cmp(&(b.file, b.function)))
        });
        rows.into_iter().map(|(p, _)| p).collect()
    }
}
