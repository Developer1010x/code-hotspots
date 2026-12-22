//! Churn, from two passes over `git log`.
//!
//! * Per file: every non-merge commit in the window, so authors are the people who
//!   wrote the changes.
//! * Per function: the first-parent history, as patches. That history is linear, so
//!   line ranges can be carried back exactly from one commit to the one before. A
//!   merged branch counts as one change.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::process::Stdio;

use crate::git::{Git, unquote};

#[derive(Clone, Copy, Debug)]
pub struct Window {
    /// Commit time of the analysed revision.
    pub now: i64,
    pub since_days: u32,
    pub half_life_days: f64,
}

impl Window {
    /// 1 for a change made now, 0.5 for one a half-life ago.
    fn weight(&self, time: i64) -> f64 {
        let age_days = (self.now - time).max(0) as f64 / 86_400.0;
        0.5f64.powf(age_days / self.half_life_days)
    }

    fn since(&self) -> String {
        format!(
            "--since=@{}",
            self.now - i64::from(self.since_days) * 86_400
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileChurn {
    pub commits: u32,
    /// Lines added plus lines deleted.
    pub lines: u64,
    /// Sum over commits of a weight that halves every half-life.
    pub recent: f64,
    pub last_change: i64,
    pub authors: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FunctionChurn {
    pub changes: u32,
    pub recent: f64,
    pub last_change: i64,
}

/// Follow names backwards: `at[path]` is the index of the file that, at this point in
/// history, was called `path`.
struct Names {
    at: HashMap<Vec<u8>, usize>,
}

impl Names {
    fn new(paths: &[Vec<u8>]) -> Self {
        let at = paths.iter().cloned().zip(0..).collect();
        Names { at }
    }

    /// Apply one commit's renames `(old, new)` together, so that swaps work.
    fn rename(&mut self, renames: Vec<(Vec<u8>, Vec<u8>)>) {
        let moved: Vec<_> = renames
            .into_iter()
            .filter_map(|(old, new)| self.at.remove(&new).map(|i| (old, i)))
            .collect();
        for (old, i) in moved {
            self.at.entry(old).or_insert(i);
        }
    }
}

pub fn file_churn(
    git: &Git,
    commit: &str,
    paths: &[Vec<u8>],
    window: &Window,
) -> Result<Vec<FileChurn>, String> {
    let since = window.since();
    let log = git.bytes(&[
        "log",
        "--no-merges",
        "--numstat",
        "-M",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
        "--no-show-signature",
        "--no-color",
        "--format=tformat:%x01%ct%x02%aN <%aE>",
        &since,
        commit,
        "--",
    ])?;
    let mut churn = vec![FileChurn::default(); paths.len()];
    let mut authors: Vec<BTreeSet<Vec<u8>>> = vec![BTreeSet::new(); paths.len()];
    let mut names = Names::new(paths);
    let mut renames = vec![];
    let mut time = 0;
    let mut author = vec![];

    // With -z every field ends in NUL. A rename is an entry with an empty path
    // followed by the old and the new name.
    let mut fields = log.split(|&b| b == 0);
    while let Some(field) = fields.next() {
        // git puts a newline between the header and the first entry.
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        if let Some(header) = field.strip_prefix(b"\x01") {
            names.rename(std::mem::take(&mut renames));
            let split = header.iter().position(|&b| b == 2);
            let split = split.ok_or("unexpected git log header")?;
            time = parse_num(&header[..split]).ok_or("unexpected git log time")? as i64;
            author = header[split + 1..].to_vec();
            continue;
        }
        if field.is_empty() {
            continue;
        }
        let mut parts = field.splitn(3, |&b| b == b'\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err("unexpected git log --numstat entry".into());
        };
        let path = if path.is_empty() {
            let old = fields.next().ok_or("truncated rename")?.to_vec();
            let new = fields.next().ok_or("truncated rename")?.to_vec();
            renames.push((old, new.clone()));
            new
        } else {
            path.to_vec()
        };
        let Some(&i) = names.at.get(&path) else {
            continue;
        };
        let c = &mut churn[i];
        c.commits += 1;
        // Binary files report "-".
        c.lines += parse_num(added).unwrap_or(0) + parse_num(deleted).unwrap_or(0);
        c.recent += window.weight(time);
        c.last_change = c.last_change.max(time);
        authors[i].insert(author.clone());
    }
    for (c, a) in churn.iter_mut().zip(&authors) {
        c.authors = a.len() as u32;
    }
    Ok(churn)
}

fn parse_num(b: &[u8]) -> Option<u64> {
    std::str::from_utf8(b).ok()?.trim().parse().ok()
}

/// A changed region: `old_len` lines from `old_start` became `new_len` lines from
/// `new_start`. With a length of 0 the start is the line before the gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hunk {
    old_start: usize,
    old_len: usize,
    new_start: usize,
    new_len: usize,
}

/// A function's position at some point in history, or `None` once we have passed the
/// change that created it.
type Range = Option<(usize, usize)>;

/// Was the range touched by the hunks, and where was it before them?
fn step_back((start, end): (usize, usize), hunks: &[Hunk]) -> (bool, Range) {
    let mut touched = false;
    let (mut old_start, mut old_end) = (None, None);
    let mut shift = 0isize; // old line minus new line, after the hunks seen so far
    let (mut start_shift, mut end_shift) = (0, 0);
    for h in hunks {
        // Position of the hunk in the new file; an empty one sits between
        // `first - 1` and `first`.
        let first = if h.new_len == 0 {
            h.new_start + 1
        } else {
            h.new_start
        };
        let after = first + h.new_len;
        if first > end {
            break;
        }
        let old_first = if h.old_len == 0 {
            h.old_start + 1
        } else {
            h.old_start
        };
        let old_after = old_first + h.old_len;
        if h.new_len == 0 {
            touched |= start < first;
        } else {
            touched |= after > start;
        }
        if first <= start && end < after {
            // The whole function is new text. If it replaced something of similar
            // size, assume that was its previous version; if not, it starts here.
            let len = end + 1 - start;
            let similar = h.old_len * 2 >= len && len * 2 >= h.old_len;
            return (true, similar.then(|| (old_first, old_after - 1)));
        }
        if first <= start && start < after {
            old_start = Some(old_first);
        }
        if first <= end && end < after {
            old_end = Some(old_after - 1);
        }
        shift += h.old_len as isize - h.new_len as isize;
        if after <= start {
            start_shift = shift;
        }
        if after <= end {
            end_shift = shift;
        }
    }
    let s = old_start.unwrap_or_else(|| start.saturating_add_signed(start_shift));
    let e = old_end.unwrap_or_else(|| end.saturating_add_signed(end_shift));
    (touched, (s <= e && e > 0).then_some((s, e)))
}

/// `ranges[i]` holds the functions of `paths[i]` as `(first line, last line)`.
pub fn function_churn(
    git: &Git,
    commit: &str,
    paths: &[Vec<u8>],
    ranges: &[Vec<(usize, usize)>],
    window: &Window,
) -> Result<Vec<Vec<FunctionChurn>>, String> {
    let since = window.since();
    let mut child = git
        .command(&[
            "log",
            "--first-parent",
            "--diff-merges=first-parent",
            "-p",
            "-U0",
            "-M",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--no-color",
            "--no-indent-heuristic",
            "--diff-algorithm=myers",
            "--inter-hunk-context=0",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--format=tformat:%x01%ct",
            &since,
            commit,
            "--",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let mut lines = Lines {
        inner: BufReader::with_capacity(1 << 16, child.stdout.take().expect("piped")),
        buf: vec![],
    };

    let mut live: Vec<Vec<Range>> = ranges
        .iter()
        .map(|r| r.iter().copied().map(Some).collect())
        .collect();
    let mut churn: Vec<Vec<FunctionChurn>> = ranges
        .iter()
        .map(|r| vec![FunctionChurn::default(); r.len()])
        .collect();
    let mut names = Names::new(paths);
    let mut renames = vec![];
    let mut time = 0;
    let mut patch = Patch::default();
    let mut in_header = false;

    while lines.next()? {
        let line = &lines.buf[..];
        let boundary = line.starts_with(b"diff --git ") || line.first() == Some(&1);
        if boundary {
            patch.finish(&names, &mut live, &mut churn, time, window);
            in_header = true;
        }
        if let Some(t) = line.strip_prefix(b"\x01") {
            names.rename(std::mem::take(&mut renames));
            time = parse_num(t).ok_or("unexpected git log time")? as i64;
        } else if let Some(h) = line.strip_prefix(b"@@ -") {
            in_header = false;
            let h = parse_hunk(h).ok_or("unexpected hunk header")?;
            // Skip the body by count, so that file content is never read as
            // patch syntax.
            for _ in 0..h.old_len + h.new_len {
                lines.next()?;
                if lines.buf.first() == Some(&b'\\') {
                    lines.next()?;
                }
            }
            patch.hunks.push(h);
        } else if in_header {
            if let Some(p) = line.strip_prefix(b"+++ ") {
                // git appends a tab when the name contains a space.
                let p = unquote(p.strip_suffix(b"\t").unwrap_or(p));
                patch.path = p.strip_prefix(b"b/").map(<[u8]>::to_vec);
            } else if let Some(p) = line.strip_prefix(b"rename from ") {
                patch.renamed_from = Some(unquote(p));
            } else if let Some(p) = line.strip_prefix(b"rename to ")
                && let Some(old) = patch.renamed_from.take()
            {
                renames.push((old, unquote(p)));
            }
        }
    }
    patch.finish(&names, &mut live, &mut churn, time, window);
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("git log -p failed (is this a partial clone with missing objects?)".into());
    }
    Ok(churn)
}

struct Lines<R> {
    inner: R,
    buf: Vec<u8>,
}

impl<R: BufRead> Lines<R> {
    /// Read the next line, without its newline, into `buf`.
    fn next(&mut self) -> Result<bool, String> {
        self.buf.clear();
        let n = self
            .inner
            .read_until(b'\n', &mut self.buf)
            .map_err(|e| format!("reading git log: {e}"))?;
        if self.buf.last() == Some(&b'\n') {
            self.buf.pop();
        }
        Ok(n > 0)
    }
}

/// Parse `12,3 +14,2 @@ ...`, the part after `@@ -`.
fn parse_hunk(s: &[u8]) -> Option<Hunk> {
    let mut parts = s.split(|&b| b == b' ');
    let side = |p: &[u8]| -> Option<(usize, usize)> {
        let mut n = p.splitn(2, |&b| b == b',');
        let start = parse_num(n.next()?)? as usize;
        let len = n.next().map_or(Some(1), parse_num)? as usize;
        Some((start, len))
    };
    let (old_start, old_len) = side(parts.next()?)?;
    let (new_start, new_len) = side(parts.next()?.strip_prefix(b"+")?)?;
    Some(Hunk {
        old_start,
        old_len,
        new_start,
        new_len,
    })
}

#[derive(Default)]
struct Patch {
    path: Option<Vec<u8>>,
    renamed_from: Option<Vec<u8>>,
    hunks: Vec<Hunk>,
}

impl Patch {
    fn finish(
        &mut self,
        names: &Names,
        live: &mut [Vec<Range>],
        churn: &mut [Vec<FunctionChurn>],
        time: i64,
        window: &Window,
    ) {
        let patch = std::mem::take(self);
        let Some(&file) = patch.path.as_ref().and_then(|p| names.at.get(p)) else {
            return;
        };
        for (range, c) in live[file].iter_mut().zip(&mut churn[file]) {
            let Some(r) = *range else { continue };
            let (touched, before) = step_back(r, &patch.hunks);
            if touched {
                c.changes += 1;
                c.recent += window.weight(time);
                c.last_change = c.last_change.max(time);
            }
            *range = before;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(old_start: usize, old_len: usize, new_start: usize, new_len: usize) -> Hunk {
        Hunk {
            old_start,
            old_len,
            new_start,
            new_len,
        }
    }

    #[test]
    fn hunk_headers() {
        assert_eq!(parse_hunk(b"3,0 +4,2 @@ fn x()"), Some(h(3, 0, 4, 2)));
        assert_eq!(parse_hunk(b"3 +4 @@"), Some(h(3, 1, 4, 1)));
        assert_eq!(parse_hunk(b"x +4 @@"), None);
    }

    #[test]
    fn untouched_functions_shift() {
        // Two lines inserted above lines 10-20 of the new file.
        assert_eq!(
            step_back((10, 20), &[h(3, 0, 4, 2)]),
            (false, Some((8, 18)))
        );
        // Changes below do not matter.
        assert_eq!(
            step_back((10, 20), &[h(21, 1, 21, 5)]),
            (false, Some((10, 20)))
        );
        // Three lines deleted directly above the function.
        assert_eq!(
            step_back((10, 20), &[h(10, 3, 9, 0)]),
            (false, Some((13, 23)))
        );
        // Lines deleted directly below it.
        assert_eq!(
            step_back((10, 20), &[h(21, 3, 20, 0)]),
            (false, Some((10, 20)))
        );
    }

    #[test]
    fn edits_inside() {
        assert_eq!(
            step_back((10, 20), &[h(12, 1, 12, 3)]),
            (true, Some((10, 18)))
        );
        assert_eq!(
            step_back((10, 20), &[h(12, 4, 11, 0)]),
            (true, Some((10, 24)))
        );
        // First line rewritten.
        assert_eq!(
            step_back((10, 20), &[h(10, 1, 10, 1)]),
            (true, Some((10, 20)))
        );
        // Last line rewritten together with the line after it.
        assert_eq!(
            step_back((10, 20), &[h(20, 2, 20, 2)]),
            (true, Some((10, 21)))
        );
    }

    #[test]
    fn creation_and_rewrite() {
        // Inserted text: the function did not exist before.
        assert_eq!(step_back((10, 20), &[h(9, 0, 10, 12)]), (true, None));
        // Fully re-indented: same function.
        assert_eq!(
            step_back((10, 20), &[h(10, 11, 10, 11)]),
            (true, Some((10, 20)))
        );
        // A large rewrite that replaced one line.
        assert_eq!(step_back((10, 20), &[h(5, 1, 5, 100)]), (true, None));
    }

    #[test]
    fn weights_halve() {
        let w = Window {
            now: 100 * 86_400,
            since_days: 365,
            half_life_days: 50.0,
        };
        assert_eq!(w.weight(100 * 86_400), 1.0);
        assert_eq!(w.weight(50 * 86_400), 0.5);
        // Clock skew must not give a weight above 1.
        assert_eq!(w.weight(200 * 86_400), 1.0);
    }
}
