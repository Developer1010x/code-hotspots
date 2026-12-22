mod common;

use common::{Dir, text};
use serde_json::Value;

const COMPLEX: &str = "def f(a):\n    if a:\n        if a:\n            if a:\n                if a:\n                    if a:\n                        if a: pass\n";

/// The OASIS schema, unmodified, from
/// https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json
fn assert_valid_sarif(v: &Value) {
    let schema: Value = serde_json::from_str(include_str!("data/sarif-schema-2.1.0.json")).unwrap();
    let validator = jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap();
    let errors: Vec<String> = validator
        .iter_errors(v)
        .map(|e| format!("{}: {e}", e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{errors:#?}\n{v:#}");
}

fn sarif(d: &Dir, args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.extend(["--format", "sarif"]);
    let v: Value = serde_json::from_slice(&d.run(&args).stdout).unwrap();
    assert_valid_sarif(&v);
    v
}

#[test]
fn sarif_matches_the_published_schema() {
    let d = Dir::repo("sarif");
    d.write("a b/\u{e9}#1.py", COMPLEX.replace("if a: pass", "pass"));
    d.commit("Ann", 0);
    d.write("a b/\u{e9}#1.py", COMPLEX);
    d.write("big.py", "#".repeat(2000));
    d.commit("Ann", 1);

    for args in [
        &["scan", "--max-bytes", "1000"][..],
        &["hotspots", "--max-bytes", "1000"],
        &["diff", "HEAD~1", "--max-bytes", "1000"],
    ] {
        let v = sarif(&d, args);
        let run = &v["runs"][0];
        let results = run["results"].as_array().unwrap();
        assert_eq!(results.len(), 1, "{args:?} {v:#}");
        let at = &results[0]["locations"][0]["physicalLocation"];
        assert_eq!(at["artifactLocation"]["uri"], "a%20b/%C3%A9%231.py");
        assert_eq!(at["region"]["startLine"], 1);
        let index = results[0]["ruleIndex"].as_u64().unwrap() as usize;
        assert_eq!(
            run["tool"]["driver"]["rules"][index]["id"],
            results[0]["ruleId"]
        );
        let notes = &run["invocations"][0]["toolExecutionNotifications"];
        assert!(
            notes[0]["message"]["text"]
                .as_str()
                .unwrap()
                .contains("big.py")
        );
    }
    // An empty result set is valid too.
    let empty = sarif(&d, &["diff", "HEAD"]);
    assert_eq!(empty["runs"][0]["results"], Value::Array(vec![]));
}

/// Guards the test above: the validator must be able to say no.
#[test]
#[should_panic(expected = "level")]
fn schema_rejects_bad_sarif() {
    assert_valid_sarif(&serde_json::json!({
        "version": "2.1.0",
        "runs": [{"tool": {"driver": {"name": "x"}}, "results": [{"level": "awful", "message": {"text": "x"}}]}],
    }));
}

#[test]
fn output_does_not_depend_on_thread_count() {
    let d = Dir::repo("order");
    for i in 0..60 {
        d.write(
            &format!("d{}/f{i}.py", i % 7),
            format!("{COMPLEX}\ndef g{i}(): pass\n"),
        );
    }
    d.commit("Ann", 0);
    for mode in ["scan", "hotspots"] {
        for format in ["text", "json", "sarif"] {
            let one = d.run(&[mode, "--format", format, "-j", "1"]).stdout;
            assert!(!one.is_empty());
            for _ in 0..5 {
                assert_eq!(
                    text(&d.run(&[mode, "--format", format, "-j", "8"]).stdout),
                    text(&one)
                );
            }
        }
    }
}

#[test]
fn scan_threshold_and_excludes() {
    let d = Dir::new("scan");
    d.write("a.py", COMPLEX);
    d.write("node_modules/x.js", "function x() {}");
    d.write("gen/y.go", "package p\nfunc y() {}\n");
    d.write("ignored/z.c", "int z(void) { return 0; }");
    d.write(".gitignore", "ignored/\n");
    let paths = |args: &[&str]| -> Vec<String> {
        let v = d.json(args);
        let files = v["files"].as_array().unwrap();
        files
            .iter()
            .map(|f| f["path"].as_str().unwrap().into())
            .collect()
    };
    assert_eq!(paths(&["scan"]), ["a.py", "gen/y.go"]);
    assert_eq!(paths(&["scan", "--exclude", "gen/"]), ["a.py"]);
    assert_eq!(
        paths(&["scan", "--no-default-excludes"]),
        ["a.py", "gen/y.go", "node_modules/x.js"]
    );
    assert_eq!(d.run(&["scan"]).status.code(), Some(0));
    assert_eq!(d.run(&["scan", "--fail"]).status.code(), Some(1));
    assert_eq!(
        d.run(&["scan", "--fail", "--threshold", "21"])
            .status
            .code(),
        Some(0)
    );
}
