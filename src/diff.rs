//! Which functions did a change make more complex?

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use serde::Serialize;

use crate::git::{Blob, Git, PathMap};
use crate::hotspots::analyze_blobs;
use crate::lang::Lang;
use crate::metrics::Function;
use crate::scan::Options;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Largest accepted rise in cognitive complexity of an existing function.
    pub max_increase: u64,
    /// Largest accepted cognitive complexity of a new function.
    pub max_new: u64,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    #[serde(serialize_with = "crate::output::as_escaped")]
    pub path: Vec<u8>,
    pub function: Function,
    /// `(cyclomatic, cognitive)` before the change; `None` for a new function.
    pub before: Option<(u64, u64)>,
    pub over_limit: bool,
}

pub struct Diff {
    pub base: String,
    pub head: String,
    pub entries: Vec<Entry>,
    pub warnings: Vec<String>,
}

struct Side {
    functions: Vec<Function>,
    /// Hash of the source text, to recognise a function that only moved.
    hashes: Vec<u64>,
}

pub fn diff(
    repo: &Path,
    base: &str,
    head: &str,
    limits: Limits,
    opts: &Options,
) -> Result<Diff, String> {
    let git = Git::open(repo)?;
    let head = git.resolve(head)?;
    // Compare with the fork point, so that work merged into the base branch in the
    // meantime is not blamed on this change.
    let base = git.merge_base(&git.resolve(base)?, &head)?;
    let mut warnings = vec![];
    if git.is_shallow()? {
        warnings.push("shallow clone: the merge base may be wrong; fetch full history".into());
    }

    let mut changes = git.changes(&base, &head)?;
    let relevant = |p: &Option<Vec<u8>>| {
        p.as_ref()
            .is_some_and(|p| Lang::from_extension(p).is_some() && !opts.excluded(p))
    };
    changes.retain(|c| relevant(&c.old) || relevant(&c.new));

    let mut load = |commit: &str, side: fn(&crate::git::Change) -> &Option<Vec<u8>>| {
        let wanted: std::collections::HashSet<&Vec<u8>> = changes
            .iter()
            .filter(|c| relevant(side(c)))
            .filter_map(|c| side(c).as_ref())
            .collect();
        let blobs: Vec<Blob> = git
            .files(commit)?
            .into_iter()
            .filter(|b| wanted.contains(&b.path))
            .collect();
        let sources = read_all(&git, &blobs, opts)?;
        let mut out: PathMap<Side> = PathMap::new();
        for r in analyze_blobs(&git, &blobs, opts)? {
            match r.result {
                Ok(m) => {
                    let src = sources.get(&r.path).map_or(&[][..], Vec::as_slice);
                    let hashes = m
                        .functions
                        .iter()
                        .map(|f| {
                            let mut h = DefaultHasher::new();
                            src[f.bytes.0..f.bytes.1].hash(&mut h);
                            h.finish()
                        })
                        .collect();
                    out.insert(
                        r.path,
                        Side {
                            functions: m.functions,
                            hashes,
                        },
                    );
                }
                Err(skip) => warnings.push(format!(
                    "skipped {} at {}: {skip}",
                    crate::output::escape(&r.path),
                    &commit[..10.min(commit.len())]
                )),
            }
        }
        Ok::<_, String>(out)
    };
    let old = load(&base, |c| &c.old)?;
    let new = load(&head, |c| &c.new)?;

    let empty = Side {
        functions: vec![],
        hashes: vec![],
    };
    // First pass: pair functions inside each (possibly renamed) file.
    let mut unmatched_new = vec![];
    let mut unmatched_old: Vec<(&Side, usize)> = vec![];
    let mut pairs = vec![];
    for c in &changes {
        let before = c.old.as_ref().and_then(|p| old.get(p)).unwrap_or(&empty);
        let Some((path, after)) = c.new.as_ref().and_then(|p| new.get_key_value(p)) else {
            unmatched_old.extend((0..before.functions.len()).map(|i| (before, i)));
            continue;
        };
        let matched = pair(before, after);
        let mut used = vec![false; before.functions.len()];
        for (i, m) in matched.iter().enumerate() {
            match m {
                Some(j) => {
                    used[*j] = true;
                    pairs.push((path, &after.functions[i], &before.functions[*j]));
                }
                None => unmatched_new.push((path, after, i)),
            }
        }
        unmatched_old.extend((0..used.len()).filter(|&j| !used[j]).map(|j| (before, j)));
    }
    // Second pass: functions moved to another file, by identical text or by a
    // qualified name that is unique on both sides.
    let mut by_hash: HashMap<u64, Vec<&Function>> = HashMap::new();
    let mut by_name: HashMap<&str, Vec<&Function>> = HashMap::new();
    for (side, i) in unmatched_old {
        let f = &side.functions[i];
        by_hash.entry(side.hashes[i]).or_default().push(f);
        by_name.entry(&f.name).or_default().push(f);
    }
    let mut new_names: HashMap<&str, usize> = HashMap::new();
    for (_, side, i) in &unmatched_new {
        *new_names.entry(&side.functions[*i].name).or_default() += 1;
    }
    let mut entries = vec![];
    for (path, side, i) in unmatched_new {
        let f = &side.functions[i];
        if by_hash.contains_key(&side.hashes[i]) {
            continue; // moved without change
        }
        match by_name.get(&*f.name).map(Vec::as_slice) {
            Some([g]) if new_names[&*f.name] == 1 => pairs.push((path, f, g)),
            _ if f.cognitive > limits.max_new => entries.push(Entry {
                path: path.clone(),
                function: f.clone(),
                before: None,
                over_limit: true,
            }),
            _ => {}
        }
    }
    for (path, after, before) in pairs {
        if after.cognitive > before.cognitive || after.cyclomatic > before.cyclomatic {
            let rise = after.cognitive.saturating_sub(before.cognitive);
            entries.push(Entry {
                path: path.clone(),
                function: after.clone(),
                before: Some((before.cyclomatic, before.cognitive)),
                over_limit: rise > limits.max_increase,
            });
        }
    }
    entries.sort_by(|a, b| {
        (&a.path, a.function.start_line, &a.function.name).cmp(&(
            &b.path,
            b.function.start_line,
            &b.function.name,
        ))
    });
    Ok(Diff {
        base,
        head,
        entries,
        warnings,
    })
}

fn read_all(git: &Git, blobs: &[Blob], opts: &Options) -> Result<PathMap<Vec<u8>>, String> {
    let small: Vec<Blob> = blobs
        .iter()
        .filter(|b| b.size <= opts.max_bytes)
        .cloned()
        .collect();
    let mut reader = git.reader(&small)?;
    let mut out = PathMap::new();
    while let Some((blob, data)) = reader.next_blob()? {
        out.insert(blob.path.clone(), data);
    }
    Ok(out)
}

/// For each function in `after`, its counterpart in `before`: same name and same text
/// first, then same name in order of appearance (C files repeat names under `#if`),
/// then same text under a new name.
fn pair(before: &Side, after: &Side) -> Vec<Option<usize>> {
    let mut result = vec![None; after.functions.len()];
    let mut used = vec![false; before.functions.len()];
    let mut assign = |key_old: &dyn Fn(usize) -> (String, u64),
                      key_new: &dyn Fn(usize) -> (String, u64)| {
        let mut waiting: HashMap<(String, u64), Vec<usize>> = HashMap::new();
        for j in (0..used.len()).rev().filter(|&j| !used[j]) {
            waiting.entry(key_old(j)).or_default().push(j);
        }
        for (i, slot) in result.iter_mut().enumerate().filter(|(_, s)| s.is_none()) {
            if let Some(j) = waiting.get_mut(&key_new(i)).and_then(Vec::pop) {
                *slot = Some(j);
                used[j] = true;
            }
        }
    };
    let name = |s: &Side, i: usize| s.functions[i].name.clone();
    assign(&|j| (name(before, j), before.hashes[j]), &|i| {
        (name(after, i), after.hashes[i])
    });
    assign(&|j| (name(before, j), 0), &|i| (name(after, i), 0));
    assign(&|j| (String::new(), before.hashes[j]), &|i| {
        (String::new(), after.hashes[i])
    });
    result
}
