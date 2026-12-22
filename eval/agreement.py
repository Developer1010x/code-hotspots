"""Compare code-hotspots with independent tools on real code.

    HOTSPOTS_REPOS=<dir> uv run python agreement.py

* radon 6.0.1: cyclomatic complexity, Python.
* lizard 1.26.2: cyclomatic complexity, all languages. It works on tokens, not a tree.
* cognitive_complexity 1.3.0: cognitive complexity, Python.
* SonarSource's own annotated fixture for its Python analyser, downloaded at a pinned
  commit (it is LGPL, so it is not copied into this repository).

Functions are matched by file, first line and name.
"""

import ast
import hashlib
import re
import statistics
import tempfile
import urllib.request
import warnings
from collections import Counter, defaultdict
from pathlib import Path

import lizard
from cognitive_complexity.api import get_cognitive_complexity
from radon.visitors import ComplexityVisitor

from common import git, repos_dir, save, tool, worktree

CORPUS = {
    "scrapy_scrapy": "python",
    "pytest-dev_pytest": "python",
    "libuv_libuv": "c",
    "redis_redis": "c",
    "fmtlib_fmt": "cpp",
    "axios_axios": "javascript",
    "vuejs_core": "typescript",
    "caddyserver_caddy": "go",
    "tokio-rs_tokio": "rust",
}

SONAR_SHA = "9ae0129e3f7b41be37b3b128e4b6447b467c278a"
SONAR_URL = (
    f"https://raw.githubusercontent.com/SonarSource/sonar-python/{SONAR_SHA}"
    "/python-frontend/src/test/resources/metrics/cognitive-complexities.py"
)

FUNC = (ast.FunctionDef, ast.AsyncFunctionDef)


def own_nodes(func):
    """Nodes that belong to `func` itself: not to a nested named function."""
    todo = list(ast.iter_child_nodes(func))
    while todo:
        node = todo.pop()
        yield node
        if not isinstance(node, FUNC):
            todo.extend(ast.iter_child_nodes(node))


def decisions(node) -> int:
    """Cyclomatic decisions inside an expression."""
    total = 0
    for n in ast.walk(node):
        if isinstance(n, ast.BoolOp):
            total += len(n.values) - 1
        elif isinstance(n, ast.IfExp):
            total += 1
        elif isinstance(n, ast.comprehension):
            total += 1 + len(n.ifs)
    return total


def radon_rule_difference(func) -> int:
    """radon minus code-hotspots, predicted only from the documented rule differences.

    Computed from Python's own `ast`, so it shares no code with either tool.
    """
    d = 0
    for n in own_nodes(func):
        if isinstance(n, ast.Assert):
            d += 1 - decisions(n)  # radon: +1 for the assert, does not look inside
        elif isinstance(n, (ast.For, ast.AsyncFor, ast.While, ast.Try)) and n.orelse:
            d += 1  # radon: +1 for else on a loop or try
        elif isinstance(n, ast.match_case) and n.guard:
            d -= 1  # radon: guards are free
    args = func.args
    for default in [*args.defaults, *(x for x in args.kw_defaults if x)]:
        d -= decisions(default)  # radon: does not look at default values
    return d


def radon_functions(source: str):
    found = {}

    def add(f):
        found[(f.lineno, f.name)] = f.complexity
        for c in f.closures:
            add(c)

    visitor = ComplexityVisitor.from_code(source)

    def add_class(c):
        for m in c.methods:
            add(m)
        for inner in c.inner_classes:
            add_class(inner)

    for f in visitor.functions:
        add(f)
    for c in visitor.classes:
        add_class(c)
    return found


def summary(pairs) -> dict:
    """`pairs` is a list of (ours, theirs)."""
    n = len(pairs)
    if not n:
        return {"functions": 0}
    diff = [a - b for a, b in pairs]
    branching = [(a, b) for a, b in pairs if max(a, b) > 1]
    return {
        "functions": n,
        "exact": sum(d == 0 for d in diff) / n,
        "within_1": sum(abs(d) <= 1 for d in diff) / n,
        # Most functions have no branches and agree trivially.
        "exact_among_branching": sum(a == b for a, b in branching) / max(1, len(branching)),
        "branching": len(branching),
        "mean_difference": sum(diff) / n,
        "correlation": statistics.correlation(*zip(*pairs)) if n > 2 else None,
    }


def python_checks(tree: Path, ours: dict):
    cyclomatic, adjusted, cognitive = [], [], []
    unexplained, unmatched, cog_examples, plain = [], 0, [], []
    for file in ours["files"]:
        path = tree / file["path"]
        try:
            source = path.read_text("utf-8")
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                module = ast.parse(source)
        except (SyntaxError, UnicodeDecodeError):
            continue
        mine = {(f["start_line"], f["name"].rsplit(".")[-1]): f for f in file["functions"]}
        radon = radon_functions(source)
        recursive = maybe_recursive(module)
        for node in ast.walk(module):
            if not isinstance(node, FUNC):
                continue
            key = (node.lineno, node.name)
            f = mine.get(key)
            if f is None:
                unmatched += 1
                continue
            where = f"{file['path']}:{node.lineno} {node.name}"
            if key in radon:
                cyclomatic.append((f["cyclomatic"], radon[key]))
                expected = f["cyclomatic"] + radon_rule_difference(node)
                adjusted.append((expected, radon[key]))
                if expected != radon[key]:
                    unexplained.append(f"{where}: ours+rules {expected}, radon {radon[key]}")
            theirs = get_cognitive_complexity(node)
            why = cognitive_reasons(node, node in recursive)
            cognitive.append((f["cognitive"], theirs))
            if not why:
                plain.append((f["cognitive"], theirs))
            if f["cognitive"] != theirs:
                cog_examples.append((where, f["cognitive"], theirs, why))
    return cyclomatic, adjusted, cognitive, unexplained, unmatched, cog_examples, plain


def cognitive_reasons(func, on_cycle: bool) -> list[str]:
    """Constructs on which the cognitive_complexity package departs from the paper.

    Found by reading its source (utils/ast.py). Each is a property of the function's
    text; a function with none of them that still disagrees would be a real question.
    """
    why = {"recursion"} if on_cycle else set()
    for n in ast.walk(func):
        if isinstance(n, ast.If) and len(n.orelse) == 1 and isinstance(n.orelse[0], ast.If):
            why.add("body of an if that has an elif is not nested")
        if isinstance(n, ast.BoolOp):
            inner = [m for m in ast.walk(n) if m is not n]
            if any(isinstance(m, (ast.BoolOp, ast.IfExp, ast.Lambda)) for m in inner):
                why.add("mixed or nested logical operators")
        if isinstance(n, ast.Try) and n.orelse:
            why.add("try/else not counted")
        if isinstance(n, (ast.Match, ast.AsyncFor, ast.TryStar)):
            why.add("match, async for and except* not counted")
        if n is not func and isinstance(n, FUNC):
            why.add("nested function")
        header = getattr(n, "test", None) or getattr(n, "iter", None)
        if isinstance(n, (ast.If, ast.For, ast.While)) and any(
            isinstance(m, ast.IfExp) for m in ast.walk(header)
        ):
            why.add("ternary in a condition is nested")
    for d in [*func.args.defaults, *(x for x in func.args.kw_defaults if x), *func.decorator_list]:
        if any(isinstance(m, (ast.BoolOp, ast.IfExp, ast.Lambda)) for m in ast.walk(d)):
            why.add("logic in defaults or decorators")
    return sorted(why)


def maybe_recursive(module) -> set:
    """Functions that can reach a function of their own name through calls in the file.

    Deliberately generous: calls are followed by bare name, whatever the object.
    """
    functions = [n for n in ast.walk(module) if isinstance(n, FUNC)]
    calls = defaultdict(set)
    for f in functions:
        for n in ast.walk(f):
            if isinstance(n, ast.Call):
                name = getattr(n.func, "id", None) or getattr(n.func, "attr", None)
                calls[f.name].add(name)
    found = set()
    for f in functions:
        seen, todo = set(), list(calls[f.name])
        while todo:
            name = todo.pop()
            if name not in seen:
                seen.add(name)
                todo.extend(calls.get(name, ()))
        if f.name in seen:
            found.add(f)
    return found


def simple_name(name: str) -> str:
    name = re.sub(r"<.*>", "", name.split("(")[0])
    return re.split(r"::|\.", name)[-1].strip(" *&")


def lizard_check(tree: Path, ours: dict):
    pairs, rows, missing_theirs, total_theirs = [], [], 0, 0
    for file in ours["files"]:
        path = tree / file["path"]
        try:
            theirs = lizard.analyze_file(str(path)).function_list
        except Exception as e:  # noqa: BLE001 - lizard raises plain exceptions
            print(f"lizard failed on {file['path']}: {e!r}")
            continue
        by_name = defaultdict(list)
        for t in theirs:
            by_name[simple_name(t.name)].append(t)
        total_theirs += len(theirs)
        for f in file["functions"]:
            candidates = by_name.get(simple_name(f["name"]), [])
            # Lizard starts a C function at its name, which may follow the return type.
            near = [t for t in candidates if 0 <= t.start_line - f["start_line"] <= 3]
            if not near:
                missing_theirs += 1
                continue
            t = min(near, key=lambda t: t.start_line)
            candidates.remove(t)
            pairs.append(((f["cyclomatic"], t.cyclomatic_complexity), (file["path"], f)))
            if f["cyclomatic"] != t.cyclomatic_complexity:
                where = f"{file['path']}:{f['start_line']} {f['name']}"
                rows.append((where, f, t, path))
    return pairs, rows, missing_theirs, total_theirs


def finally_clauses(tree: Path, ours: dict) -> dict:
    """(path, line) -> number of `finally` clauses that belong to that function."""
    out = {}
    for file in ours["files"]:
        try:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                module = ast.parse((tree / file["path"]).read_bytes())
        except (SyntaxError, ValueError):
            continue
        for f in ast.walk(module):
            if isinstance(f, FUNC):
                tries = (n for n in own_nodes(f) if isinstance(n, (ast.Try, ast.TryStar)))
                out[file["path"], f.lineno] = sum(bool(n.finalbody) for n in tries)
    return out


NESTED_JS = (r"=>|\bfunction\b", "nested functions, default values or optional parameters")
JS_PARAMETER_DEFAULTS = re.compile(r"\A[^(]*\([^)]*[=?]")  # lizard: +1 for each
# Constructs that the two tools treat differently by design, found by reading samples of
# the disagreements. The pattern is searched for in the text of a function.
COMPLICATIONS = {
    "c": (r"^\s*#", "preprocessor lines"),
    "cpp": (r"^\s*#", "preprocessor lines"),
    "javascript": NESTED_JS,
    "typescript": NESTED_JS,
    "go": (r"\bfunc\b", "nested functions"),
    "rust": (r"\bfn\b|\|[^|\n]*\||\bwhere\b|\bmatch\b|\w!\s*[(\[{]",
             "nested functions, closures, where, match or macro calls"),
}  # fmt: skip


def is_simple(language: str, path: Path, f: dict) -> bool:
    lines = path.read_bytes().decode("utf-8", "replace").split("\n")
    lines = lines[f["start_line"] - 1 : f["end_line"]]
    pattern = re.compile(COMPLICATIONS[language][0], re.MULTILINE)
    if COMPLICATIONS[language] is NESTED_JS and JS_PARAMETER_DEFAULTS.match("\n".join(lines)):
        return False
    # The function's own `func`, `fn`, `function` or `=>`.
    own = 1 if pattern.search(lines[0]) and language not in ("c", "cpp") else 0
    return len(pattern.findall("\n".join(lines))) <= own


def sonar_fixture() -> dict:
    source = urllib.request.urlopen(SONAR_URL, timeout=60).read()
    expected = {}
    for number, line in enumerate(source.decode().splitlines(), 1):
        if m := re.search(r"def (\w+).*# =(\d+)", line):
            expected[(number, m[1])] = int(m[2])
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "fixture.py"
        path.write_bytes(source)
        functions = tool("scan", str(path))["files"][0]["functions"]
    got = {(f["start_line"], f["name"].rsplit(".")[-1]): f["cognitive"] for f in functions}
    differ = [
        f"{k[1]}: Sonar {v}, ours {got.get(k)}" for k, v in expected.items() if got.get(k) != v
    ]
    return {
        "url": SONAR_URL,
        "sha256": hashlib.sha256(source).hexdigest(),
        "functions": len(expected),
        "equal": len(expected) - len(differ),
        "differences": differ,
    }


def main():
    out = {"sonar_fixture": sonar_fixture(), "lizard": {}, "lizard_differences": {}}
    python = [[], [], [], [], 0, [], []]
    for name, language in CORPUS.items():
        repo = repos_dir() / f"{name}.git"
        if not repo.with_suffix(".git.ok").exists():
            print("missing, skipped:", name)
            continue
        commit = git(repo, "rev-parse", "HEAD").strip()
        tree = worktree(repo, commit)
        ours = tool("scan", str(tree))
        for f in ours["files"]:
            f["path"] = str(Path(f["path"]).relative_to(tree))
        wanted = {"cpp": {"cpp", "c"}, "typescript": {"typescript", "tsx"}}
        ours["files"] = [
            f for f in ours["files"] if f["language"] in wanted.get(language, {language})
        ]
        if language == "python":
            result = python_checks(tree, ours)
            python = [a + b for a, b in zip(python, result)]
        pairs_info, rows, missing, total = lizard_check(tree, ours)
        pairs = [p for p, _ in pairs_info]
        count = sum(len(f["functions"]) for f in ours["files"])
        finally_count = finally_clauses(tree, ours) if language == "python" else {}
        plain, where = [], []
        for (a, b), (path, f) in pairs_info:
            if language == "python":
                # lizard: +1 for `finally`
                a += finally_count.get((path, f["start_line"]), 0)
            elif not is_simple(language, tree / path, f):
                continue
            plain.append((a, b))
            if a != b:
                where.append(f"{path}:{f['start_line']} {f['name']}: ours {a}, lizard {b}")
        out["lizard"][name] = {
            "language": language,
            "commit": commit,
            "our_functions": count,
            "lizard_functions": total,
            "ours_without_a_match": missing,
            **summary(pairs),
        }
        if language == "python":
            out["lizard"][name]["comparable"] = "all, with +1 per finally clause as in lizard"
        else:
            out["lizard"][name]["comparable"] = f"functions without {COMPLICATIONS[language][1]}"
        out["lizard"][name]["agreement_on_comparable"] = summary(plain)
        print(name, out["lizard"][name])
        rows.sort(key=lambda r: r[0])
        step = max(1, len(rows) // 25)
        out["lizard_differences"][name] = {
            "histogram_ours_minus_lizard": dict(
                Counter(str(f["cyclomatic"] - t.cyclomatic_complexity) for _, f, t, _ in rows)
            ),
            "comparable_but_different": where[:25],
            "sample": [
                f"{w}: ours {f['cyclomatic']}, lizard {t.cyclomatic_complexity}"
                for w, f, t, _ in rows[::step][:25]
            ],
        }
    cyclomatic, adjusted, cognitive, unexplained, unmatched, cog, plain = python
    reasons = Counter(r for *_, why in cog for r in (why or ["none of the known reasons"]))
    out["radon"] = {
        "raw": summary(cyclomatic),
        "after_documented_rule_differences": summary(adjusted),
        "unexplained": unexplained,
        "functions_we_did_not_report": unmatched,
    }
    out["cognitive_complexity_package"] = {
        **summary(cognitive),
        "functions_without_those_constructs": summary(plain),
        "disagreements": len(cog),
        "constructs_present_in_disagreements": dict(reasons),
        "without_a_known_reason": [f"{w}: ours {a}, theirs {b}" for w, a, b, y in cog if not y],
        "sample": [f"{w}: ours {a}, theirs {b} ({'; '.join(y)})" for w, a, b, y in cog[::15]],
    }
    print("radon", out["radon"])
    print("cognitive", out["cognitive_complexity_package"])
    print("sonar", out["sonar_fixture"])
    save("agreement", out)


if __name__ == "__main__":
    main()
