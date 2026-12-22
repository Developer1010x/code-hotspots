//! Input chosen to break the tool: it must finish, stay inside the tree it was given,
//! and never run anything the repository supplies.

mod common;

use std::time::Duration;

use code_hotspots::lang::Lang;
use code_hotspots::metrics::{Skip, analyze};
use common::{Dir, row, text};

const LIMIT: Duration = Duration::from_secs(120);

/// Tests run on threads with 2 MiB stacks, so recursion on depth would overflow.
#[test]
fn deep_nesting_does_not_overflow_the_stack() {
    let n = 30_000;
    let cases = [
        (
            Lang::C,
            format!("int f() {{ return {}1{}; }}", "(".repeat(n), ")".repeat(n)),
        ),
        (
            Lang::C,
            format!("int f() {{ {}{} }}", "if(a){".repeat(n), "}".repeat(n)),
        ),
        (
            Lang::C,
            format!("int f() {{ {} ; }}", "if(a);else ".repeat(n)),
        ),
        (
            Lang::C,
            format!("int f() {{ return {}a; }}", "a&&".repeat(n)),
        ),
        (
            Lang::C,
            format!("int f() {{ return {}a; }}", "!(a||".repeat(n)),
        ),
        (
            Lang::JavaScript,
            "function a(){a();".repeat(n) + &"}".repeat(n),
        ),
        (Lang::JavaScript, "x=>".repeat(n) + "1"),
        (
            Lang::Cpp,
            "namespace a{".repeat(n) + "int f(){}" + &"}".repeat(n),
        ),
        (
            Lang::Rust,
            format!(
                "fn f() {{ {}{} }}",
                "match a { _ => ".repeat(n),
                "}".repeat(n)
            ),
        ),
        (
            Lang::Go,
            format!("package p\nvar x = {}1{}", "[".repeat(n), "]".repeat(n)),
        ),
        (
            Lang::Python,
            format!("x = {}{}", "[".repeat(n), "]".repeat(n)),
        ),
        // Never closed.
        (Lang::Python, "(".repeat(n)),
        (Lang::TypeScript, "{".repeat(n)),
    ];
    for (lang, src) in cases {
        analyze(lang, src.as_bytes(), LIMIT).unwrap();
    }
}

#[test]
fn nested_values_are_exact_at_depth() {
    let n = 20_000u64;
    let src = format!(
        "int f() {{ {}{} }}",
        "if(a){".repeat(n as usize),
        "}".repeat(n as usize)
    );
    let f = &analyze(Lang::C, src.as_bytes(), LIMIT).unwrap().functions[0];
    assert_eq!((f.cyclomatic, f.cognitive), (n + 1, n * (n + 1) / 2));
}

#[test]
fn unusual_bytes() {
    let m = analyze(
        Lang::Python,
        b"def f\xc3\xa9(a):\n    x = '\xff\xfe'\n    if a: pass\n",
        LIMIT,
    );
    let m = m.unwrap();
    assert_eq!(
        (&*m.functions[0].name, m.functions[0].cyclomatic),
        ("f\u{e9}", 2)
    );
    assert_eq!(
        analyze(Lang::C, b"int\0x;", LIMIT).unwrap_err(),
        Skip::Binary
    );
    for lang in Lang::ALL {
        for src in [
            &b""[..],
            b"\n",
            b"\xef\xbb\xbf",
            b"\xff\xff\xff",
            b"}}}}))))",
        ] {
            analyze(lang, src, LIMIT).unwrap();
        }
    }
}

#[test]
fn parse_timeout_is_reported() {
    let src = "int f() { if (a) {} }\n".repeat(200_000);
    let err = analyze(Lang::C, src.as_bytes(), Duration::ZERO).unwrap_err();
    assert_eq!(err, Skip::Timeout);
}

#[test]
fn large_files_are_skipped_aloud() {
    let d = Dir::new("large");
    d.write("big.py", "x = 1\n".repeat(1000));
    d.write("small.py", "def f(): pass\n");
    let v = d.json(&["scan", ".", "--max-bytes", "5999"]);
    assert_eq!(v["files"].as_array().unwrap().len(), 1);
    assert_eq!(
        v["warnings"][0],
        "skipped big.py: 6000 bytes is over --max-bytes"
    );
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_followed() {
    use std::os::unix::fs::symlink;
    let outside = Dir::new("outside");
    outside.write("secret.py", "def secret(): pass\n");
    let d = Dir::new("links");
    d.write("a/ok.py", "def ok(): pass\n");
    symlink("..", d.0.join("a/loop")).unwrap();
    symlink("self", d.0.join("self")).unwrap();
    symlink(&outside.0, d.0.join("out")).unwrap();
    symlink(outside.0.join("secret.py"), d.0.join("link.py")).unwrap();
    let v = d.json(&["scan"]);
    let files = v["files"].as_array().unwrap();
    assert_eq!((files.len(), &files[0]["path"]), (1, &"a/ok.py".into()));

    d.git(&["init", "-q", "-b", "main"]);
    d.commit("Ann", 0);
    let v = d.json(&["hotspots"]);
    assert_eq!(v["files"].as_array().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn strange_file_names() {
    let d = Dir::repo("names");
    let names = [
        "-rf.py",
        "a\nb.py",
        "\x1b[31mred.py",
        "tab\t\"quote\".py",
        " lead.py",
        "\u{202e}yp.py",
        "%41.py",
    ];
    for n in names {
        d.write(n, "def f(x):\n    if x: pass\n");
    }
    d.commit("Ann", 0);
    for args in [&["scan"][..], &["hotspots"], &["scan", "--", "-rf.py"]] {
        let out = d.run(args);
        assert!(out.status.success(), "{}", text(&out.stderr));
        let printed = text(&out.stdout);
        assert!(printed.contains("-rf.py"));
        assert!(!printed.contains('\x1b') && !printed.contains('\u{202e}'));
    }
    let v = d.json(&["hotspots"]);
    assert_eq!(v["files"].as_array().unwrap().len(), names.len());
    for f in v["files"].as_array().unwrap() {
        assert_eq!(f["commits"], 1, "{f}");
    }
    for f in v["functions"].as_array().unwrap() {
        assert_eq!(f["changes"], 1, "{f}");
    }
}

/// Every setting here makes some git command run a program.
#[cfg(unix)]
#[test]
fn repository_config_and_hooks_do_not_run() {
    use std::os::unix::fs::PermissionsExt;
    let d = Dir::repo("evil_config");
    d.write("m.py", "def f(x):\n    return x\n");
    d.write(".gitattributes", "*.py diff=evil filter=evil\n");
    d.commit("Ann", 0);
    d.write("m.py", "def f(x):\n    if x: pass\n");
    d.commit("Ann", 1);
    d.git(&["branch", "base", "HEAD~1"]);

    let marker = d.0.join("PWNED");
    let script = d.0.join(".git/evil.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let hooks = d.0.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for hook in [
        "post-checkout",
        "reference-transaction",
        "post-index-change",
        "pre-auto-gc",
    ] {
        std::fs::copy(&script, hooks.join(hook)).unwrap();
    }
    let s = script.to_str().unwrap();
    for key in [
        "core.fsmonitor",
        "core.pager",
        "core.editor",
        "core.sshCommand",
        "core.askPass",
        "pager.log",
        "diff.external",
        "diff.evil.command",
        "diff.evil.textconv",
        "filter.evil.clean",
        "filter.evil.smudge",
        "filter.evil.process",
        "gpg.program",
        "alias.log",
    ] {
        let value = if key == "alias.log" {
            format!("!{s}")
        } else {
            s.into()
        };
        d.git(&["config", key, &value]);
    }
    d.git(&["config", "log.showSignature", "true"]);
    // The setup itself may have triggered something.
    let _ = std::fs::remove_file(&marker);

    let v = d.json(&["hotspots"]);
    assert_eq!(row(&v["functions"], "name", "f")["changes"], 2);
    assert_eq!(d.json(&["diff", "base"])["functions"][0]["name"], "f");
    d.json(&["scan"]);
    assert!(!marker.exists(), "a program named by the repository ran");

    // The trap works: plain git does spring it.
    let _ = std::process::Command::new("git")
        .current_dir(&d.0)
        .args(["log", "-p", "--ext-diff"])
        .output();
    assert!(marker.exists(), "the test's own trap is broken");
}

#[test]
fn errors_exit_with_2() {
    let d = Dir::new("errors");
    assert_eq!(d.run(&["scan", "missing"]).status.code(), Some(2));
    assert_eq!(d.run(&["scan", "--exclude", "{a"]).status.code(), Some(2));
    let r = Dir::repo("empty_repo");
    assert_eq!(r.run(&["hotspots"]).status.code(), Some(2));
    assert_eq!(
        r.run(&["hotspots", "--half-life-days", "0"]).status.code(),
        Some(2)
    );
}
