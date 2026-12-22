"""Does the hotspot rank find the files that will need bug fixes?

    HOTSPOTS_REPOS=<dir> uv run python predict.py

For each repository: rank the source files as they were at the cut-off, using only the
history of the year before it. Then count how often each file was touched by a bug-fix
commit in the following year, and ask how many of those touches fall in the files that
each ranking puts first.
"""

import json
import re
import sys
from collections import Counter
from pathlib import Path

import numpy as np

from common import git, repos_dir, save, tool

CUTOFF = "2025-12-01T00:00:00Z"
END = "2026-12-01T00:00:00Z"
TOP = 0.20
MAX_FILES = 30  # a commit touching more source files than this is a sweep, not a fix
TIE_BREAKS = 200
BOOTSTRAPS = 5000
SEED = 20251201

FIX = re.compile(
    r"\b(fix(es|ed|ing)?|bugs?|bugfix(es)?|regressions?|crash(es|ed|ing)?|leaks?|deadlocks?"
    r"|races?|overflows?|incorrect(ly)?|wrong(ly)?|broken|resolve[sd]?)\b",
    re.IGNORECASE,
)
# Words that mark a commit as a repair of something other than behaviour. Fixes to
# tests, docs and CI need no word here: they touch no file that is counted.
NOT_FIX = re.compile(
    r"\b(typos?|spelling|grammar|lint(er|ing|s)?|clippy|warnings?|comments?|flaky|bump)\b",
    re.IGNORECASE,
)
# Not production code: left out of the ranking and of the outcome.
NOT_PRODUCTION = re.compile(
    r"(^|/)(tests?|testing|__tests__|spec|e2e|benches|benchmarks?|bench|examples?|docs?|scripts"
    r"|fixtures|testdata|test-[^/]*|tests-[^/]*|deps|support|extras|utils/generate[^/]*)/"
    r"|(^|/)(test_[^/]*|tests?\.[^/.]+|conftest\.py|[^/]*(_test|\.test|\.spec|-test)\.[^/.]+)$"
)

RANKINGS = {
    "combined": lambda f: f["score"],
    "churn": lambda f: f["commits"],
    "recent churn": lambda f: f["recent"],
    "complexity": lambda f: f["cyclomatic"] + f["cognitive"],
    "lines of code": lambda f: f["loc"],
    "random": lambda f: 0,  # all tied, so ties are broken at random
}


def is_fix(subject: str) -> bool:
    return bool(FIX.search(subject)) and not NOT_FIX.search(subject)


def later_fixes(repo: Path, cutoff: str, known: set[str]) -> tuple[list[dict], int]:
    """Bug-fix commits after the cut-off, with the cut-off names of the files they touch."""
    log = git(
        repo, "log", "--reverse", "--topo-order", "--no-merges", "--name-status", "-M", "-z",
        "--format=%x01%H%x02%s", f"--until={END}", f"{cutoff}..HEAD", "--",
    )  # fmt: skip
    original = {p: p for p in known}  # current name -> name at the cut-off
    commits, total = [], 0
    for record in log.split("\x01")[1:]:
        header, *fields = record.split("\0")
        sha, subject = header.split("\x02", 1)
        total += 1
        touched, i = set(), 0
        fields = [f.strip("\n") for f in fields]
        while i < len(fields):
            status = fields[i]
            if not status:
                i += 1
                continue
            if status[0] == "R":
                old, new = fields[i + 1], fields[i + 2]
                i += 3
                if old in original:
                    original[new] = original.pop(old)
            else:
                new = fields[i + 1]
                i += 2
            if new in original:
                touched.add(original[new])
                if status[0] == "D":
                    del original[new]
        if touched and is_fix(subject):
            commits.append({"sha": sha, "subject": subject, "files": sorted(touched)})
    return commits, total


def top_probability(values: np.ndarray, cost: np.ndarray, rng) -> np.ndarray:
    """Chance that each file is in the top TOP share of total cost, over random orders of
    tied files. The file on the boundary counts for the part that fits."""
    budget = TOP * cost.sum()
    taken = np.zeros(len(values))
    for _ in range(TIE_BREAKS):
        order = np.lexsort((rng.random(len(values)), -values))
        before = np.concatenate([[0], np.cumsum(cost[order])[:-1]])
        taken[order] += np.clip((budget - before) / cost[order], 0, 1)
    return taken / TIE_BREAKS


def interval(samples) -> list[float]:
    return [float(x) for x in np.percentile(samples, [2.5, 97.5])]


def study(repo: Path, rng) -> dict | None:
    cutoff = git(repo, "rev-list", "-1", "--first-parent", f"--before={CUTOFF}", "HEAD").strip()
    report = tool("hotspots", str(repo), "--rev", cutoff)
    files = [f for f in report["files"] if not NOT_PRODUCTION.search(f["path"]) and f["loc"]]
    index = {f["path"]: i for i, f in enumerate(files)}
    fixes, total = later_fixes(repo, cutoff, set(index))
    kept = [c for c in fixes if len(c["files"]) <= MAX_FILES]
    loc = np.array([f["loc"] for f in files], float)

    out = {
        "cutoff": cutoff,
        "head": git(repo, "rev-parse", "HEAD").strip(),
        "files": len(files),
        "commits_after": total,
        "fix_commits": len(kept),
        "sweeps_dropped": len(fixes) - len(kept),
        "fix_touches": sum(len(c["files"]) for c in kept),
        "files_fixed": len({p for c in kept for p in c["files"]}),
        "metrics": {},
    }
    # For each fix commit: how many files it touched, and how many of those each ranking
    # had in its top share. Resampling commits keeps files fixed together together.
    size = np.array([len(c["files"]) for c in kept], float)
    hits = {}
    for metric, cost in {"files": np.ones(len(files)), "lines": loc}.items():
        for name, key in RANKINGS.items():
            values = np.array([key(f) for f in files], float)
            p = top_probability(values, cost, rng)
            hits[metric, name] = np.array(
                [sum(p[index[path]] for path in c["files"]) for c in kept], float
            )
    draws = rng.integers(0, len(kept), (BOOTSTRAPS, len(kept)))
    for (metric, name), h in hits.items():
        out["metrics"].setdefault(metric, {})[name] = {
            "recall": float(h.sum() / size.sum()),
            "ci95": interval(h[draws].sum(1) / size[draws].sum(1)),
        }
    return out | {"_hits": hits, "_size": size, "_commits": kept}


def pooled(studies: list[dict], rng) -> dict:
    """Mean recall over repositories. The interval resamples repositories, then commits
    inside each, so it covers the choice of repositories as well."""
    out = {}
    n = len(studies)
    for metric in ("files", "lines"):
        samples = {name: np.zeros(BOOTSTRAPS) for name in RANKINGS}
        for b in range(BOOTSTRAPS):
            for r in rng.integers(0, n, n):
                s = studies[r]
                draw = rng.integers(0, len(s["_size"]), len(s["_size"]))
                total = s["_size"][draw].sum()
                for name in RANKINGS:
                    samples[name][b] += s["_hits"][metric, name][draw].sum() / total / n
        point = {
            name: float(np.mean([s["metrics"][metric][name]["recall"] for s in studies]))
            for name in RANKINGS
        }
        out[metric] = {}
        for name in RANKINGS:
            out[metric][name] = {"recall": point[name], "ci95": interval(samples[name])}
            if name != "combined":
                wins = [
                    s["metrics"][metric]["combined"]["recall"]
                    > s["metrics"][metric][name]["recall"]
                    for s in studies
                ]
                out[metric][name]["combined_minus_this"] = point["combined"] - point[name]
                out[metric][name]["difference_ci95"] = interval(samples["combined"] - samples[name])
                out[metric][name]["combined_better_in"] = f"{sum(wins)}/{n}"
    return out


def main():
    rng = np.random.default_rng(SEED)
    studies, results = [], {}
    for repo in sorted(repos_dir().glob("*.git")):
        if not repo.with_suffix(".git.ok").exists():
            continue
        s = study(repo, rng)
        studies.append(s)
        results[repo.stem] = {k: v for k, v in s.items() if not k.startswith("_")}
        line = "  ".join(f"{k} {v['recall']:.2f}" for k, v in s["metrics"]["files"].items())
        print(f"{repo.stem:24} files {s['files']:5} fixes {s['fix_commits']:4}  {line}")
    if "--sample" in sys.argv:
        everything = [(r, c) for r, s in zip(results, studies) for c in s["_commits"]]
        for i in rng.choice(len(everything), 60, replace=False):
            r, c = everything[i]
            print(json.dumps([r, c["sha"][:10], c["subject"], c["files"][:4]]))
        return
    out = {
        "settings": {
            "cutoff": CUTOFF, "end": END, "top": TOP, "max_files": MAX_FILES,
            "bootstraps": BOOTSTRAPS, "tie_breaks": TIE_BREAKS, "seed": SEED,
            "fix": FIX.pattern, "not_fix": NOT_FIX.pattern, "not_production": NOT_PRODUCTION.pattern,
        },
        "repositories": results,
        "pooled": pooled(studies, rng),
    }  # fmt: skip
    print(json.dumps(out["pooled"], indent=1))
    print(Counter({k: v["fix_commits"] for k, v in results.items()}))
    save("prediction", out)


if __name__ == "__main__":
    main()
