//! Text, JSON and SARIF.

use std::fmt::Write;

use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use crate::diff::{Diff, Limits};
use crate::hotspots::Hotspots;
use crate::metrics::{FileMetrics, Function};
use crate::scan::FileReport;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const URL: &str = "https://github.com/Developer1010x/code-hotspots";
const SCHEMA: &str =
    "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";

/// Make repository-controlled bytes safe to print. File names may hold terminal escape
/// sequences, newlines, bidirectional overrides or bytes that are not UTF-8.
pub fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            let reorders = matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
            if c == '\\' {
                out.push_str("\\\\");
            } else if c.is_control() || reorders {
                out.extend(c.escape_unicode());
            } else {
                out.push(c);
            }
        }
        for b in chunk.invalid() {
            let _ = write!(out, "\\x{b:02x}");
        }
    }
    out
}

pub fn as_escaped<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&escape(bytes))
}

/// Percent-encode a path as a relative URI reference.
fn uri(path: &[u8]) -> String {
    let mut out = String::new();
    for &b in path {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Warnings for files that were skipped or only partly understood.
pub fn file_warnings<'a>(reports: impl Iterator<Item = &'a FileReport>) -> Vec<String> {
    let mut out = vec![];
    let mut partial = 0;
    for r in reports {
        match &r.result {
            Err(skip) => out.push(format!("skipped {}: {skip}", escape(&r.path))),
            Ok(m) if m.parse_error => partial += 1,
            Ok(_) => {}
        }
    }
    if partial > 0 {
        out.push(format!(
            "{partial} file(s) contain syntax the grammar does not accept; their numbers may be low"
        ));
    }
    out
}

#[derive(Serialize)]
struct FunctionRow<'a> {
    #[serde(serialize_with = "as_escaped")]
    path: &'a [u8],
    #[serde(flatten)]
    function: &'a Function,
}

// ---- scan ----

/// Functions by falling cognitive, then cyclomatic complexity.
pub fn scan_rows(reports: &[FileReport]) -> Vec<(&FileReport, &FileMetrics, &Function)> {
    let mut rows: Vec<_> = reports
        .iter()
        .filter_map(|r| r.result.as_ref().ok().map(|m| (r, m)))
        .flat_map(|(r, m)| m.functions.iter().map(move |f| (r, m, f)))
        .collect();
    // Stable: ties stay in path and line order.
    rows.sort_by_key(|(_, _, f)| std::cmp::Reverse((f.cognitive, f.cyclomatic)));
    rows
}

pub fn scan_text(reports: &[FileReport], top: usize) -> String {
    let rows = scan_rows(reports);
    let mut out = String::from("cognitive  cyclomatic  lines  function\n");
    for (r, _, f) in rows.iter().take(top) {
        let _ = writeln!(
            out,
            "{:>9}  {:>10}  {:>5}  {}  {}:{}",
            f.cognitive,
            f.cyclomatic,
            f.end_line + 1 - f.start_line,
            escape(f.name.as_bytes()),
            escape(&r.path),
            f.start_line,
        );
    }
    let ok = reports.iter().filter(|r| r.result.is_ok()).count();
    let _ = writeln!(out, "\n{} functions in {ok} files", rows.len());
    out
}

pub fn scan_json(reports: &[FileReport], warnings: &[String]) -> Value {
    let files: Vec<Value> = reports
        .iter()
        .filter_map(|r| {
            let m = r.result.as_ref().ok()?;
            Some(json!({
                "path": escape(&r.path), "language": r.lang, "loc": m.loc,
                "cyclomatic": m.cyclomatic, "cognitive": m.cognitive,
                "parse_error": m.parse_error, "functions": m.functions,
            }))
        })
        .collect();
    json!({"tool": "code-hotspots", "version": VERSION, "mode": "scan", "warnings": warnings, "files": files})
}

pub fn scan_sarif(reports: &[FileReport], threshold: u64, warnings: &[String]) -> Value {
    let results = scan_rows(reports)
        .into_iter()
        .filter(|(_, _, f)| f.cognitive > threshold)
        .map(|(r, _, f)| {
            let text = format!(
                "{} has cognitive complexity {} (limit {threshold}) and cyclomatic complexity {}.",
                escape(f.name.as_bytes()),
                f.cognitive,
                f.cyclomatic
            );
            result("complex-function", "warning", text, &r.path, f)
        })
        .collect();
    sarif(results, warnings)
}

// ---- hotspots ----

pub fn hotspots_text(h: &Hotspots, top: usize) -> String {
    let mut out = format!("Functions at {}\n", &h.commit[..10.min(h.commit.len())]);
    out.push_str(" score  cognitive  cyclomatic  changes  authors*  function\n");
    for p in h.ranked_functions().iter().take(top) {
        let file = &h.files[p.file];
        let Ok(m) = &file.report.result else { continue };
        let (f, c) = (&m.functions[p.function], &file.functions[p.function]);
        let _ = writeln!(
            out,
            "{:>6.2}  {:>9}  {:>10}  {:>7}  {:>8}  {}  {}:{}",
            p.score,
            f.cognitive,
            f.cyclomatic,
            c.changes,
            file.churn.authors,
            escape(f.name.as_bytes()),
            escape(&file.report.path),
            f.start_line,
        );
    }
    out.push_str("* authors of the whole file\n\nFiles\n");
    out.push_str(" score  cognitive  cyclomatic  commits  authors    loc  file\n");
    for (i, score) in h.ranked_files().into_iter().take(top) {
        let file = &h.files[i];
        let Ok(m) = &file.report.result else { continue };
        let _ = writeln!(
            out,
            "{score:>6.2}  {:>9}  {:>10}  {:>7}  {:>7}  {:>5}  {}",
            m.cognitive,
            m.cyclomatic,
            file.churn.commits,
            file.churn.authors,
            m.loc,
            escape(&file.report.path),
        );
    }
    out
}

pub fn hotspots_json(h: &Hotspots, warnings: &[String]) -> Value {
    let files: Vec<Value> = h
        .ranked_files()
        .into_iter()
        .filter_map(|(i, score)| {
            let f = &h.files[i];
            let m = f.report.result.as_ref().ok()?;
            Some(json!({
                "path": escape(&f.report.path), "language": f.report.lang, "score": score,
                "loc": m.loc, "cyclomatic": m.cyclomatic, "cognitive": m.cognitive,
                "commits": f.churn.commits, "lines_changed": f.churn.lines,
                "recent": f.churn.recent, "authors": f.churn.authors,
                "last_change": f.churn.last_change, "parse_error": m.parse_error,
            }))
        })
        .collect();
    let functions: Vec<Value> = h
        .ranked_functions()
        .into_iter()
        .filter_map(|p| {
            let file = &h.files[p.file];
            let m = file.report.result.as_ref().ok()?;
            let c = &file.functions[p.function];
            let row = FunctionRow {
                path: &file.report.path,
                function: &m.functions[p.function],
            };
            let mut v = serde_json::to_value(row).expect("plain data");
            let extra = json!({
                "score": p.score, "changes": c.changes, "recent": c.recent,
                "last_change": c.last_change, "file_authors": file.churn.authors,
            });
            if let (Value::Object(v), Value::Object(extra)) = (&mut v, extra) {
                v.extend(extra);
            }
            Some(v)
        })
        .collect();
    json!({
        "tool": "code-hotspots", "version": VERSION, "mode": "hotspots",
        "commit": h.commit, "commit_time": h.commit_time, "shallow": h.shallow,
        "warnings": warnings, "files": files, "functions": functions,
    })
}

pub fn hotspots_sarif(h: &Hotspots, top: usize, warnings: &[String]) -> Value {
    let results = h
        .ranked_functions()
        .iter()
        .take(top)
        .enumerate()
        .filter(|(_, p)| p.score > 0.0)
        .filter_map(|(rank, p)| {
            let file = &h.files[p.file];
            let f = &file.report.result.as_ref().ok()?.functions[p.function];
            let text = format!(
                "Hotspot {}: {} has cognitive complexity {}, cyclomatic complexity {} and {} recent change(s).",
                rank + 1,
                escape(f.name.as_bytes()),
                f.cognitive,
                f.cyclomatic,
                file.functions[p.function].changes
            );
            Some(result("hotspot", "note", text, &file.report.path, f))
        })
        .collect();
    sarif(results, warnings)
}

// ---- diff ----

pub fn diff_text(d: &Diff, limits: &Limits) -> String {
    let mut out = String::new();
    for e in &d.entries {
        let f = &e.function;
        let mark = if e.over_limit { "FAIL" } else { "  ok" };
        let change = match e.before {
            Some((cyc, cog)) => format!(
                "cognitive {cog} -> {}, cyclomatic {cyc} -> {}",
                f.cognitive, f.cyclomatic
            ),
            None => format!(
                "new, cognitive {}, cyclomatic {}",
                f.cognitive, f.cyclomatic
            ),
        };
        let _ = writeln!(
            out,
            "{mark}  {}  {}:{}  {change}",
            escape(f.name.as_bytes()),
            escape(&e.path),
            f.start_line
        );
    }
    let failing = d.entries.iter().filter(|e| e.over_limit).count();
    let _ = writeln!(
        out,
        "{} function(s) more complex, {failing} over the limit (rise > {}, or new and > {})",
        d.entries.len(),
        limits.max_increase,
        limits.max_new
    );
    out
}

pub fn diff_json(d: &Diff, limits: &Limits) -> Value {
    let entries: Vec<Value> = d
        .entries
        .iter()
        .map(|e| {
            let row = FunctionRow {
                path: &e.path,
                function: &e.function,
            };
            let mut v = serde_json::to_value(row).expect("plain data");
            v["before"] = match e.before {
                Some((cyc, cog)) => json!({"cyclomatic": cyc, "cognitive": cog}),
                None => Value::Null,
            };
            v["over_limit"] = e.over_limit.into();
            v
        })
        .collect();
    json!({
        "tool": "code-hotspots", "version": VERSION, "mode": "diff",
        "base": d.base, "head": d.head,
        "max_increase": limits.max_increase, "max_new": limits.max_new,
        "warnings": d.warnings, "functions": entries,
    })
}

pub fn diff_sarif(d: &Diff) -> Value {
    let results = d
        .entries
        .iter()
        .map(|e| {
            let f = &e.function;
            let name = escape(f.name.as_bytes());
            let text = match e.before {
                Some((cyc, cog)) => format!(
                    "{name}: cognitive complexity {cog} -> {}, cyclomatic complexity {cyc} -> {}.",
                    f.cognitive, f.cyclomatic
                ),
                None => format!(
                    "New function {name} has cognitive complexity {}.",
                    f.cognitive
                ),
            };
            let level = if e.over_limit { "error" } else { "note" };
            result("complexity-increase", level, text, &e.path, f)
        })
        .collect();
    sarif(results, &d.warnings)
}

// ---- SARIF ----

const RULES: [(&str, &str); 3] = [
    (
        "complex-function",
        "Function whose cognitive complexity is over the limit",
    ),
    ("hotspot", "Complex function that changes often"),
    (
        "complexity-increase",
        "Function made more complex by this change",
    ),
];

fn result(rule: &str, level: &str, text: String, path: &[u8], f: &Function) -> Value {
    json!({
        "ruleId": rule,
        "ruleIndex": RULES.iter().position(|(id, _)| *id == rule),
        "level": level,
        "message": {"text": text},
        "locations": [{
            "physicalLocation": {
                "artifactLocation": {"uri": uri(path), "uriBaseId": "%SRCROOT%"},
                "region": {"startLine": f.start_line, "endLine": f.end_line},
            },
            "logicalLocations": [{"fullyQualifiedName": f.name, "kind": "function"}],
        }],
        "partialFingerprints": {"function/v1": format!("{}#{}", uri(path), f.name)},
    })
}

fn sarif(results: Vec<Value>, warnings: &[String]) -> Value {
    let rules: Vec<Value> = RULES
        .iter()
        .map(|(id, text)| json!({"id": id, "shortDescription": {"text": text}, "helpUri": URL}))
        .collect();
    let notes: Vec<Value> = warnings
        .iter()
        .map(|w| json!({"level": "warning", "message": {"text": w}}))
        .collect();
    json!({
        "$schema": SCHEMA,
        "version": "2.1.0",
        "runs": [{
            "tool": {"driver": {
                "name": "code-hotspots", "version": VERSION, "informationUri": URL, "rules": rules,
            }},
            "invocations": [{"executionSuccessful": true, "toolExecutionNotifications": notes}],
            "columnKind": "utf16CodeUnits",
            "results": results,
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_are_escaped() {
        assert_eq!(
            escape("na\u{ef}ve file.py".as_bytes()),
            "na\u{ef}ve file.py"
        );
        assert_eq!(escape(b"a\x1b[31m\n\xff"), "a\\u{1b}[31m\\u{a}\\xff");
        assert_eq!(escape("\u{202e}x".as_bytes()), "\\u{202e}x");
        assert_eq!(uri(b"a b/\xff%.c"), "a%20b/%FF%25.c");
    }
}
