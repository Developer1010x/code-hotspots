mod common;

use common::{DAY, Dir, T0, row, text};

const THREE: &str = "def a():\n    return 1\n\n\ndef b(x):\n    if x:\n        return 1\n    return 2\n\n\ndef c():\n    return 3\n";

#[test]
fn churn_is_counted_per_function() {
    let d = Dir::repo("per_function");
    d.write("m.py", THREE);
    d.commit("Ann", 0);
    // Insert above everything: line numbers move, `b` and `c` do not change.
    d.write("m.py", format!("import os\nimport re\n{THREE}"));
    d.commit("Ann", 10);
    d.write(
        "m.py",
        format!("import os\nimport re\n{THREE}").replace("return 2", "return 22"),
    );
    d.commit("Bob", 20);
    // A new function in the middle.
    d.write(
        "m.py",
        format!("import os\nimport re\n{THREE}")
            .replace("return 2", "return 22")
            .replace("def c", "def n():\n    pass\n\n\ndef c"),
    );
    d.commit("Bob", 30);

    let v = d.json(&["hotspots"]);
    let changes = |n: &str| row(&v["functions"], "name", n)["changes"].as_u64().unwrap();
    assert_eq!(
        [changes("a"), changes("b"), changes("c"), changes("n")],
        [1, 2, 1, 1]
    );
    let b = row(&v["functions"], "name", "b");
    assert_eq!(b["last_change"], T0 + 20 * DAY);
    // Weights: 30 days old and 10 days old, half-life 90.
    let recent = 0.5f64.powf(30.0 / 90.0) + 0.5f64.powf(10.0 / 90.0);
    assert!((b["recent"].as_f64().unwrap() - recent).abs() < 1e-9);

    let f = &v["files"][0];
    assert_eq!((&f["commits"], &f["authors"]), (&4.into(), &2.into()));
    assert_eq!(
        v["functions"][0]["name"], "b",
        "the complex, changing one is first"
    );
}

#[test]
fn renames_are_followed() {
    let d = Dir::repo("renames");
    d.write("old name.py", THREE);
    d.commit("Ann", 0);
    d.write("old name.py", THREE.replace("return 3", "return 33"));
    d.commit("Bob", 1);
    d.git(&["mv", "old name.py", "new\tname \"q\" é.py"]);
    d.commit("Cat", 2);
    // Rename and edit at once.
    std::fs::create_dir(d.0.join("pkg")).unwrap();
    d.git(&["mv", "new\tname \"q\" é.py", "pkg/final.py"]);
    d.write("pkg/final.py", THREE.replace("return 3", "return 34"));
    d.commit("Ann", 3);

    let v = d.json(&["hotspots"]);
    let f = row(&v["files"], "path", "pkg/final.py");
    assert_eq!((&f["commits"], &f["authors"]), (&4.into(), &3.into()));
    assert_eq!(row(&v["functions"], "name", "c")["changes"], 3);
    assert_eq!(row(&v["functions"], "name", "a")["changes"], 1);
}

#[test]
fn swapped_names() {
    let d = Dir::repo("swap");
    d.write("a.py", THREE);
    d.write("b.go", "package p\nfunc f() {}\n");
    d.write(
        "c.py",
        "class Unrelated:\n    x = [1, 2, 3]\n    y = 'something else entirely'\n",
    );
    d.commit("Ann", 0);
    d.write("a.py", THREE.replace("return 1", "return 11"));
    d.commit("Bob", 1);
    d.git(&["mv", "a.py", "t"]);
    d.git(&["mv", "c.py", "a.py"]);
    d.git(&["mv", "t", "c.py"]);
    d.commit("Ann", 2);
    // `-M` pairs a file with itself first, so git reports a swap as two rewrites.
    // What matters is that this neither fails nor mixes up unrelated files.
    let v = d.json(&["hotspots"]);
    assert_eq!(row(&v["files"], "path", "b.go")["commits"], 1);
    assert_eq!(row(&v["files"], "path", "c.py")["commits"], 2);
}

#[test]
fn merges_count_once_per_function_but_authors_are_real() {
    let d = Dir::repo("merges");
    d.write("m.py", THREE);
    d.commit("Ann", 0);
    d.git(&["switch", "-q", "-c", "topic"]);
    for (i, day) in [(4, 1), (5, 2)] {
        d.write("m.py", THREE.replace("return 3", &format!("return {i}")));
        d.commit("Bob", day);
    }
    d.git(&["switch", "-q", "main"]);
    d.git_as(
        "Ann",
        T0 + 3 * DAY,
        &["merge", "-q", "--no-ff", "-m", "m", "topic"],
    );
    let v = d.json(&["hotspots"]);
    assert_eq!(
        row(&v["functions"], "name", "c")["changes"],
        2,
        "create, then merge"
    );
    let f = &v["files"][0];
    assert_eq!((&f["commits"], &f["authors"]), (&3.into(), &2.into()));
}

#[test]
fn window_and_revision() {
    let d = Dir::repo("window");
    d.write("m.py", THREE);
    d.commit("Ann", 0);
    d.write("m.py", THREE.replace("return 3", "return 4"));
    d.commit("Bob", 100);
    d.write("m.py", "def z():\n    pass\n");
    d.commit("Bob", 200);
    let v = d.json(&["hotspots", "--rev", "HEAD~1", "--since-days", "50"]);
    assert_eq!(v["files"][0]["commits"], 1);
    assert_eq!(v["functions"].as_array().unwrap().len(), 3);
    assert_eq!(v["commit"], d.git(&["rev-parse", "HEAD~1"]));
}

/// File content that looks like patch or log syntax must not confuse the parser.
#[test]
fn content_cannot_forge_history() {
    let d = Dir::repo("forge");
    d.write("m.py", THREE);
    d.write("evil.txt", "x\n");
    d.commit("Ann", 0);
    d.write(
        "evil.txt",
        "\x011700000000\ndiff --git a/m.py b/m.py\n--- a/m.py\n+++ b/m.py\n@@ -1,9 +1,9 @@\n\\ No newline at end of file\n@@ -11 +11 @@",
    );
    d.commit("Ann", 1);
    d.write("evil.txt", "++ b/m.py\n@@ -1,99999999 +1 @@\n");
    d.commit("Ann", 2);
    let v = d.json(&["hotspots"]);
    for n in ["a", "b", "c"] {
        assert_eq!(row(&v["functions"], "name", n)["changes"], 1);
    }
}

#[test]
fn shallow_clone_warns() {
    let d = Dir::repo("shallow_src");
    d.write("m.py", THREE);
    d.commit("Ann", 0);
    d.write("m.py", THREE.replace("return 3", "return 4"));
    d.commit("Ann", 1);
    let clone = Dir::new("shallow_dst");
    let url = format!("file://{}", d.0.display());
    clone.git(&["clone", "-q", "--depth=1", &url, "c"]);
    let out = clone.run(&["hotspots", "c"]);
    assert!(out.status.success());
    assert!(text(&out.stderr).contains("warning: shallow clone"));
    let v = clone.json(&["hotspots", "c"]);
    assert_eq!(v["shallow"], true);
    assert!(v["warnings"][0].as_str().unwrap().contains("shallow"));
    assert_eq!(d.json(&["hotspots"])["shallow"], false);
}

// ---- diff ----

fn nested(depth: usize) -> String {
    let mut s = String::from("def deep(x):\n");
    for i in 0..depth {
        s += &format!("{}if x:\n", "    ".repeat(i + 1));
    }
    s + &format!("{}pass\n", "    ".repeat(depth + 1))
}

#[test]
fn diff_gate() {
    let d = Dir::repo("diff");
    d.write("m.py", format!("{THREE}\n\n{}", nested(2)));
    d.write("gone.py", "def moved(x):\n    if x:\n        return 1\n");
    d.commit("Ann", 0);
    d.git(&["switch", "-q", "-c", "topic"]);
    // `deep` goes from 3 to 10, `a` gains one branch, `b` gets simpler.
    d.write(
        "m.py",
        format!("{THREE}\n\n{}", nested(4))
            .replacen("return 1", "return 1 if y else 2", 1)
            .replace("    if x:\n        return 1\n    return 2", "    return x"),
    );
    d.git(&["rm", "-q", "gone.py"]);
    d.write("here.py", "def moved(x):\n    if x:\n        return 1\n");
    d.write(
        "new.py",
        format!("{}\n\ndef small(x):\n    if x: pass\n", nested(6)).replace("deep", "fresh"),
    );
    d.commit("Bob", 1);
    // Work on main after the fork must not be blamed on the topic.
    d.git(&["switch", "-q", "main"]);
    d.write("m.py", "def b(x):\n    return x\n");
    d.commit("Ann", 2);
    d.git(&["switch", "-q", "topic"]);

    let out = d.run(&["diff", "main"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let v = d.json(&["diff", "main"]);
    let names: Vec<_> = v["functions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["name"].as_str().unwrap(),
                f["over_limit"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(names, [("a", false), ("deep", true), ("fresh", true)]);
    let deep = row(&v["functions"], "name", "deep");
    assert_eq!(
        (&deep["before"]["cognitive"], &deep["cognitive"]),
        (&3.into(), &10.into())
    );
    assert!(row(&v["functions"], "name", "fresh")["before"].is_null());

    // Looser limits pass, and still report.
    let out = d.run(&["diff", "main", "--max-increase", "7", "--max-new", "21"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stdout).contains("cognitive 3 -> 10"));
    // Errors are distinct from a failed gate.
    for bad in ["nope", "--upload-pack=x", ""] {
        assert_eq!(d.run(&["diff", "--", bad]).status.code(), Some(2), "{bad}");
    }
}

#[test]
fn diff_follows_renames_and_repeated_names() {
    let d = Dir::repo("diff_rename");
    let c = "#if A\nint f(int x) { return x ? 1 : 2; }\n#else\nint f(int x) { return 0; }\n#endif\nint pad(void) { return 12345; }\n";
    d.write("a.c", c);
    d.commit("Ann", 0);
    d.git(&["mv", "a.c", "b.c"]);
    // Only the second `f` changes.
    d.write("b.c", c.replace("return 0", "return x && 1"));
    d.commit("Ann", 1);
    let v = d.json(&["diff", "HEAD~1"]);
    let rows = v["functions"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{v:#}");
    assert_eq!(
        (&rows[0]["start_line"], &rows[0]["before"]["cyclomatic"]),
        (&4.into(), &1.into())
    );
}
