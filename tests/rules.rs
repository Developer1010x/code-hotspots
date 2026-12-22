//! One test per counting rule in docs/COUNTING_RULES.md. Expected values were worked
//! out by hand; the increments are noted beside the code that causes them.

use code_hotspots::lang::Lang;
use code_hotspots::metrics::{FileMetrics, analyze};
use std::time::Duration;

fn run(lang: Lang, src: &str) -> FileMetrics {
    let m = analyze(lang, src.as_bytes(), Duration::from_secs(10)).unwrap();
    assert!(!m.parse_error, "test source must be valid:\n{src}");
    m
}

/// `expected` is `(name, cyclomatic, cognitive)` for every function, in source order.
#[track_caller]
fn check(lang: Lang, src: &str, expected: &[(&str, u64, u64)]) {
    let m = run(lang, src);
    let got: Vec<_> = m
        .functions
        .iter()
        .map(|f| (&*f.name, f.cyclomatic, f.cognitive))
        .collect();
    assert_eq!(got, expected, "\n{src}");
}

/// Wrap statements in a function `f` and check its two numbers.
#[track_caller]
fn body(lang: Lang, code: &str, cyclomatic: u64, cognitive: u64) {
    let src = match lang {
        Lang::Python => format!("def f():\n    {}\n", code.replace('\n', "\n    ")),
        Lang::Rust => format!("fn f() {{ {code} }}"),
        Lang::Go => format!("package p\nfunc f() {{\n{code}\n}}"),
        Lang::C | Lang::Cpp => format!("void f(void) {{\n{code}\n}}"),
        _ => format!("function f() {{ {code} }}"),
    };
    check(lang, &src, &[("f", cyclomatic, cognitive)]);
}

const C_LIKE: [Lang; 5] = [
    Lang::JavaScript,
    Lang::TypeScript,
    Lang::Tsx,
    Lang::C,
    Lang::Cpp,
];

// ---- rules shared by the C-like languages ----

#[test]
fn straight_line_code_and_early_exits() {
    for l in C_LIKE {
        body(l, "return;", 1, 0);
        body(l, "a(); b(); return;", 1, 0);
        // An early return adds nothing beyond the `if` that guards it.
        body(l, "if (a) return; b();", 2, 1);
        body(l, "while (a) { if (b) break; if (c) continue; }", 4, 5);
    }
}

#[test]
fn else_if_chains_are_flat() {
    for l in C_LIKE {
        body(l, "if (a) x(); else y();", 2, 2);
        body(l, "if (a) x(); else if (b) y(); else z();", 3, 3);
        body(
            l,
            "if (a) {} else if (b) {} else if (c) {} else if (d) {}",
            5,
            4,
        );
        // Braces make it an `if` nested in an `else`: 1 + 1 + 2.
        body(l, "if (a) {} else { if (b) {} }", 3, 4);
        // Bodies along the chain are all one level deep: 1, +2, +1, +2, +1, +2.
        body(
            l,
            "if (a) { if (x) {} } else if (b) { if (x) {} } else { if (x) {} }",
            6,
            9,
        );
        // A condition is not inside the branch it guards.
        body(l, "if (a ? b : c) {}", 3, 2);
    }
}

#[test]
fn loops_nest() {
    for l in C_LIKE {
        body(
            l,
            "for (;;) { while (a) { do { if (b) {} } while (c); } }",
            5,
            10,
        );
    }
    body(
        Lang::JavaScript,
        "for (const a of b) {} for (const a in b) {}",
        3,
        2,
    );
    body(Lang::Cpp, "for (auto a : b) { if (a) {} }", 3, 3);
}

#[test]
fn switches() {
    for l in C_LIKE {
        // Cyclomatic counts each label but not `default`; cognitive counts the switch.
        body(
            l,
            "switch (a) { case 1: case 2: x(); break; default: y(); }",
            3,
            1,
        );
        body(l, "switch (a) { case 1: if (b) {} }", 3, 3);
    }
}

#[test]
fn ternaries() {
    for l in C_LIKE {
        body(l, "x = a ? b : c;", 2, 1);
        // Nested in a branch: 1 + 2.
        body(l, "x = a ? b : c ? d : e;", 3, 3);
    }
}

#[test]
fn logical_operators_count_once_per_run() {
    for l in C_LIKE {
        body(l, "x = a && b;", 2, 1);
        body(l, "x = a && b && c && d;", 4, 1);
        body(l, "x = a || b && c || d;", 4, 3);
        // The two examples from the paper: 1 + 3 and 1 + 2.
        body(l, "if (a && b && c || d || e && f) {}", 7, 4);
        body(l, "if (a && !(b && c)) {}", 4, 3);
        // Parentheses alone do not start a new run.
        body(l, "x = a && (b && c);", 3, 1);
        body(l, "x = a && (b || c) && d;", 4, 3);
        // A comparison or a call in between does.
        body(l, "x = a && g(b && c);", 3, 2);
        body(l, "x = a & b | c;", 1, 0);
    }
}

// ---- Python ----

#[test]
fn python_statements() {
    let l = Lang::Python;
    body(l, "if a: pass\nelif b: pass\nelse: pass", 3, 3);
    body(
        l,
        "if a:\n    if x: pass\nelif b:\n    if x: pass\nelse:\n    if x: pass",
        6,
        9,
    );
    body(l, "if a: pass\nelif (b if c else d): pass", 4, 3);
    body(l, "for x in y:\n    while a:\n        break", 3, 3);
    body(l, "with a as b:\n    if c: pass", 2, 1);
    body(l, "assert a, b", 1, 0);
    body(l, "return a if b else c", 2, 1);
    body(l, "return a if b else (c if d else e)", 3, 3);
    body(l, "return (a if b else c) if d else e", 3, 3);
    body(l, "return a if (b if c else d) else e", 3, 2);
}

#[test]
fn python_else_on_loops_and_try() {
    let l = Lang::Python;
    // No extra cyclomatic path, but an `else` for the reader.
    body(l, "for x in y: pass\nelse: pass", 2, 2);
    body(l, "while x: pass\nelse:\n    if a: pass", 3, 4);
    body(
        l,
        "try: a()\nexcept (A, B): b()\nexcept C:\n    if x: pass\nelse: c()\nfinally: d()",
        4,
        5,
    );
}

#[test]
fn python_logic() {
    let l = Lang::Python;
    body(l, "return a and b and c", 3, 1);
    body(l, "return a and b or c and d", 4, 3);
    body(l, "return a and not (b and c)", 3, 2);
}

#[test]
fn python_comprehensions() {
    let l = Lang::Python;
    // One per `for` and one per `if`; shorthand, so free for the reader.
    body(l, "return [a for a in b]", 2, 0);
    body(l, "return {a for a in b if a if c for d in e}", 5, 0);
    body(l, "return sum(a for a in b if a and c)", 4, 1);
}

#[test]
fn python_match() {
    let l = Lang::Python;
    body(
        l,
        "match a:\n    case 1: pass\n    case 2 | 3: pass\n    case _: pass",
        3,
        1,
    );
    // A bare name is a catch-all; a guard makes it a test again.
    body(l, "match a:\n    case 1: pass\n    case x: pass", 2, 1);
    body(
        l,
        "match a:\n    case x if x > 1: pass\n    case None: pass",
        4,
        1,
    );
    body(l, "match a:\n    case A.B: pass\n    case C(): pass", 3, 1);
}

#[test]
fn python_functions() {
    let l = Lang::Python;
    check(
        l,
        "class A:\n    def m(self):\n        x = lambda a: a and b\n        def inner():\n            if x: pass\n        return inner\n",
        // The lambda folds into `m`; `inner` has its own row but still weighs on
        // `m`'s cognitive score, one level deeper.
        &[("A.m", 2, 3), ("A.m.inner", 2, 1)],
    );
    check(l, "f = lambda a: 1 if a else 2\n", &[("f", 2, 1)]);
}

#[test]
fn python_decorators_from_the_paper() {
    let l = Lang::Python;
    check(
        l,
        "def a_decorator(a, b):\n    def inner(func):\n        if condition:\n            print(b)\n        func()\n    return inner\n",
        &[("a_decorator", 1, 1), ("a_decorator.inner", 2, 1)],
    );
    check(
        l,
        "def not_a_decorator(a, b):\n    my_var = a*b\n    def inner(func):\n        if condition:\n            print(b)\n        func()\n    return inner\n",
        &[("not_a_decorator", 1, 2), ("not_a_decorator.inner", 2, 1)],
    );
    check(
        l,
        "def g(a):\n    def generator(func):\n        def decorator(func):\n            if condition:\n                print(b)\n            return func()\n        return decorator\n    return generator\n",
        &[
            ("g", 1, 1),
            ("g.generator", 1, 1),
            ("g.generator.decorator", 2, 1),
        ],
    );
}

// ---- Rust ----

#[test]
fn rust_rules() {
    let l = Lang::Rust;
    body(l, "if a { } else if b { } else { }", 3, 3);
    body(l, "if let Some(x) = a && b && c { }", 4, 2);
    body(l, "while let Some(x) = a { loop { for x in y { } } }", 4, 6);
    // `?` is a branch, but a shorthand one.
    body(l, "a()?.b()?;", 3, 0);
    body(l, "let Some(x) = a else { return };", 2, 1);
    body(l, "let Some(x) = a else { if b { } return };", 3, 3);
    body(l, "'o: loop { loop { break 'o; } }", 3, 4);
    body(l, "loop { break; }", 2, 1);
    body(l, "let x = loop { break 1; };", 2, 1);
}

#[test]
fn rust_match() {
    let l = Lang::Rust;
    body(l, "match a { 1 | 2 => x(), 3 => y(), _ => z() }", 3, 1);
    body(l, "match a { x if x > 1 => 1, _ if b => 2, _ => 3 };", 5, 1);
    body(l, "match a { None => { if b { } } Some(_) => {} }", 4, 3);
}

#[test]
fn rust_functions() {
    let l = Lang::Rust;
    check(
        l,
        "mod m { impl<T> Tr for a::B<T> { fn f(&self) { x.map(|a| if a { 1 } else { 2 }); } } }
         trait T { fn sig(&self); fn d(&self) {} }
         fn outer() { fn inner() { if a {} } }",
        &[
            ("m::B::f", 2, 3),
            ("T::d", 1, 0),
            ("outer", 1, 2),
            ("outer::inner", 2, 1),
        ],
    );
}

// ---- JavaScript and TypeScript ----

#[test]
fn js_rules() {
    for l in [Lang::JavaScript, Lang::TypeScript, Lang::Tsx] {
        // `??` and `?.` are shorthand; `??` still branches.
        body(l, "return a ?? b;", 2, 0);
        body(l, "return a?.b?.c;", 1, 0);
        body(l, "a ||= b; a &&= c; a ??= d; a += e;", 4, 0);
        body(
            l,
            "try { a() } catch (e) { if (b) {} } finally { c() }",
            3,
            3,
        );
        body(l, "o: for (;;) { for (;;) { continue o; } }", 3, 4);
    }
}

#[test]
fn js_function_names_and_rows() {
    for l in [Lang::JavaScript, Lang::TypeScript, Lang::Tsx] {
        check(
            l,
            "class A { m() { if (a) {} } #p = () => 1; }
             const g = async (x) => x && y;
             o.p.q = function () {};
             export default { k: function () {}, j() {}, 's': () => 1 };
             describe('x', () => { if (a) {} });
             const curry = a => b => a ? b : 1;",
            &[
                ("A.m", 2, 1),
                ("A.#p", 1, 0),
                ("g", 2, 1),
                ("o.p.q", 1, 0),
                ("k", 1, 0),
                ("j", 1, 0),
                ("s", 1, 0),
                ("<anonymous>", 2, 1),
                ("curry", 2, 1),
            ],
        );
    }
}

#[test]
fn js_declarative_outer_function_from_the_paper() {
    let l = Lang::JavaScript;
    check(
        l,
        "function o() { var foo; bar.myFun = function () { if (c) {} } }",
        &[("o", 1, 1), ("o.bar.myFun", 2, 1)],
    );
    check(
        l,
        "function o() { var foo; if (c) {} bar.myFun = function () { if (c) {} } }",
        &[("o", 2, 3), ("o.bar.myFun", 2, 1)],
    );
}

#[test]
fn typescript_only_syntax() {
    check(
        Lang::TypeScript,
        "namespace N { export abstract class A { private f = (x: number): number => x > 0 ? 1 : 2; abstract g(): void; h<T>(a: T) { return a as any && b; } } }
         declare function d(): void;",
        &[("N.A.f", 2, 1), ("N.A.h", 2, 1)],
    );
}

// ---- Go ----

#[test]
fn go_rules() {
    let l = Lang::Go;
    body(l, "if a { } else if b { } else { }", 3, 3);
    body(
        l,
        "if a { if x { } } else if b { if x { } } else { if x { } }",
        6,
        9,
    );
    body(l, "for i := range z { for { break } }", 3, 3);
    body(l, "switch a { case 1, 2: x(); case 3: default: y() }", 3, 1);
    body(
        l,
        "switch t := a.(type) { case int: if b { }; default: }",
        3,
        3,
    );
    body(l, "select { case <-c: case d <- 1: default: }", 3, 1);
    body(l, "L: for { for { continue L } }", 3, 4);
    body(l, "goto L; L: x()", 1, 1);
    body(l, "x := a && b || c", 3, 2);
    // Closures fold in: 1 + (nesting 1) for the `if`.
    body(l, "go func() { if a { } }()", 2, 2);
}

#[test]
fn go_names() {
    check(
        Lang::Go,
        "package p\nfunc (r *T[K]) M() {}\nfunc (T) N() {}\nvar h = func() { if a { } }\n",
        &[("T.M", 1, 0), ("T.N", 1, 0), ("h", 2, 1)],
    );
}

// ---- C and C++ ----

#[test]
fn c_rules() {
    for l in [Lang::C, Lang::Cpp] {
        body(l, "goto L; L: x();", 1, 1);
        body(l, "x = a ?: b;", 2, 1);
        // Both sides of an #if are visible, so it adds no cyclomatic path; the paper
        // counts it for the reader.
        body(
            l,
            "#if X\nif (a) {}\n#elif Y\nif (a) {}\n#else\nif (a) {}\n#endif",
            4,
            9,
        );
        body(l, "#ifdef X\na();\n#endif", 1, 1);
        // Include guards and conditional definitions outside a function are free.
        check(
            l,
            "#ifndef H\n#define H\nint f(void) { return a ? 1 : 2; }\n#endif\n",
            &[("f", 2, 1)],
        );
    }
    check(
        Lang::C,
        "static int *f(int a) { return 0; }\nint (*g(void))(int) { return 0; }\n",
        &[("f", 1, 0), ("g", 1, 0)],
    );
}

#[test]
fn cpp_rules() {
    let l = Lang::Cpp;
    body(l, "x = a and b or c;", 3, 2);
    body(
        l,
        "try { a(); } catch (A& e) { b(); } catch (...) { }",
        3,
        2,
    );
    body(l, "auto g = [&](int z) { if (z) return; };", 2, 2);
    check(
        l,
        "namespace n { struct S { S() : a(b ? 1 : 2) {} ~S() {} S(int) = default; virtual void p() = 0; bool operator==(const S&) const { return a && b; } }; }
         template <class T> int& S<T>::k(int x) { return x; }",
        &[
            ("n::S::S", 2, 1),
            ("n::S::~S", 1, 0),
            ("n::S::operator==", 2, 1),
            ("S<T>::k", 1, 0),
        ],
    );
}

// ---- recursion ----

#[test]
fn recursion_adds_one_per_function_on_a_cycle() {
    check(
        Lang::Python,
        "def a(): b()\ndef b(): a()\ndef c(): c(); c()\ndef d(): a()\n",
        &[("a", 1, 1), ("b", 1, 1), ("c", 1, 1), ("d", 1, 0)],
    );
    check(
        Lang::Python,
        "class A:\n    def f(self): self.f()\n    def g(self): f()\n    def h(self): other.h()\n",
        &[("A.f", 1, 1), ("A.g", 1, 0), ("A.h", 1, 0)],
    );
    check(
        Lang::Rust,
        "impl A { fn f(&self) { self.f() } fn g() { Self::g() } }",
        &[("A::f", 1, 1), ("A::g", 1, 1)],
    );
    check(
        Lang::JavaScript,
        "class A { f() { this.f() } }",
        &[("A.f", 1, 1)],
    );
    check(
        Lang::Go,
        "package p\nfunc (r *T) F() { r.F() }\nfunc (r *T) G() { q.G() }\n",
        &[("T.F", 1, 1), ("T.G", 1, 0)],
    );
    check(
        Lang::Cpp,
        "void A::f() { f(); }\nvoid A::g() { this->g(); }\nint h(int a) { return h(a); }\nint h(char a) { return 0; }\n",
        // Two `h`: syntax cannot tell which one is called, so neither counts.
        &[("A::f", 1, 1), ("A::g", 1, 1), ("h", 1, 0), ("h", 1, 0)],
    );
    // A recursive nested function also weighs on the one around it.
    check(
        Lang::JavaScript,
        "function o() { function i() { i(); } }",
        &[("o", 1, 1), ("o.i", 1, 1)],
    );
}

// ---- file totals ----

#[test]
fn file_totals() {
    let m = run(
        Lang::Python,
        "if a:\n    def f():\n        def g():\n            if x: pass\n        y = 1\n\n",
    );
    // Cyclomatic: f 1, g 2, and the module-level `if` 1. Cognitive: that `if` 1, and
    // f 2, which already includes g.
    assert_eq!((m.cyclomatic, m.cognitive, m.loc), (4, 3, 5));
}

// ---- worked examples printed in the paper ----

#[test]
fn paper_introduction() {
    // Java in the paper; the same control flow in JavaScript.
    check(
        Lang::JavaScript,
        "function sumOfPrimes(max) { let total = 0;
           OUT: for (let i = 1; i <= max; ++i) { for (let j = 2; j < i; ++j) { if (i % j == 0) { continue OUT; } } total += i; }
           return total; }
         function getWords(number) { switch (number) { case 1: return 'one'; case 2: return 'a couple'; case 3: return 'a few'; default: return 'lots'; } }",
        &[("sumOfPrimes", 4, 7), ("getWords", 4, 1)],
    );
}

#[test]
fn paper_appendix_c_yui() {
    let m = run(
        Lang::JavaScript,
        "x = { save: function (options, callback) {
            var self = this;
            if (typeof options === 'function') { callback = options; options = {}; }
            options || (options = {});
            self._validate(self.toJSON(), function (err) {
                if (err) { callback && callback.call(null, err); return; }
                self.sync(self.isNew() ? 'create' : 'update', options, function (err, response) {
                    var facade = { options : options, response: response }, parsed;
                    if (err) { facade.error = err; facade.src = 'save'; self.fire(EVT_ERROR, facade); }
                    else {
                        if (!self._saveEvent) { self._saveEvent = self.publish(EVT_SAVE, { preventable: false }); }
                        if (response) { parsed = facade.parsed = self._parse(response); self.setAttrs(parsed, options); }
                        self.changed = {}; self.fire(EVT_SAVE, facade);
                    }
                    callback && callback.apply(null, arguments);
                });
            });
            return self;
        } };",
    );
    assert_eq!(
        (&*m.functions[0].name, m.functions[0].cognitive),
        ("save", 20)
    );
}

#[test]
fn paper_appendix_c_java_examples() {
    // Transcribed to C++ with the control flow unchanged: 19, 35 and 20 in the paper.
    let m = run(
        Lang::Cpp,
        "S overriddenSymbolFrom(T classType) {
            if (classType.isUnknown()) { return unknown; }
            bool unknownFound = false;
            for (auto overrideSymbol : symbols) {
                if (overrideSymbol.isKind(MTH) && !overrideSymbol.isStatic()) {
                    if (canOverride(m)) {
                        if (overriding == null) { if (!unknownFound) { unknownFound = true; } }
                        else if (overriding) { return m; }
                    }
                }
            }
            if (unknownFound) { return unknown; }
            return null;
        }
        void addVersion(E entry, T txn) {
            while (true) {
                try {
                    {
                        if (frst != null) {
                            if (frst.getVersion() > entry.getVersion()) { throw R(); }
                            if (txn.isActive()) {
                                for (E e = frst; e != null; e = e.getPrevious()) {
                                    if (depends == TIMED_OUT) { throw W(version); }
                                    if (depends != 0 && depends != ABORTED) { throw R(); }
                                }
                            }
                        }
                        frst = entry;
                        break;
                    }
                } catch (W re) {
                    try { if (depends != 0 && depends != ABORTED) { throw R(); } }
                    catch (I ie) { throw P(ie); }
                } catch (I ie) { throw P(ie); }
            }
        }
        S toRegexp(S antPattern, S directorySeparator) {
            int i = antPattern.startsWith(a) || antPattern.startsWith(b) ? 1 : 0;
            while (i < antPattern.length()) {
                if (SPECIAL_CHARS.indexOf(ch) != -1) { x(); }
                else if (ch == '*') {
                    if (i + 1 < antPattern.length() && antPattern.charAt(i + 1) == '*') {
                        if (i + 2 < antPattern.length() && isSlash(antPattern.charAt(i + 2))) { i += 2; }
                        else { i += 1; }
                    } else { y(); }
                } else if (ch == '?') { z(); }
                else if (isSlash(ch)) { z(); }
                else { w(); }
                i++;
            }
            return s;
        }",
    );
    let got: Vec<_> = m.functions.iter().map(|f| f.cognitive).collect();
    assert_eq!(got, [19, 35, 20]);
}
