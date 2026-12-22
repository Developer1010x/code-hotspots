"""Time code-hotspots, with lizard on the same files for scale.

    HOTSPOTS_REPOS=<dir> uv run python bench.py

Wall-clock medians of whole processes, files already in the page cache.
"""

import os
import platform
import statistics
import subprocess
import sys
import time

from common import TOOL, git, repos_dir, save, tool, worktree

REPOS = ["redis_redis", "tokio-rs_tokio", "scrapy_scrapy"]
RUNS = 10


def median_seconds(command: list, runs: int) -> dict:
    times = []
    for i in range(runs + 1):
        start = time.perf_counter()
        # lizard exits with 1 when it has warnings to give.
        subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
        if i:  # the first run warms the cache
            times.append(time.perf_counter() - start)
    return {"median": statistics.median(times), "min": min(times), "max": max(times), "runs": runs}


def main():
    cores = os.cpu_count()
    out = {"machine": platform.platform(), "cores": cores, "load_before": os.getloadavg()}
    for name in REPOS:
        repo = repos_dir() / f"{name}.git"
        tree = worktree(repo, git(repo, "rev-parse", "HEAD").strip())
        files = tool("scan", str(tree))["files"]
        scan = [TOOL, "scan", tree, "--format", "json"]
        lizard = [sys.executable, "-m", "lizard", "--csv", *(f["path"] for f in files)]
        row = {
            "files": len(files),
            "nonblank_lines": sum(f["loc"] for f in files),
            "functions": sum(len(f["functions"]) for f in files),
            "scan": median_seconds([*scan, "-j", str(cores)], RUNS),
            "scan_one_thread": median_seconds([*scan, "-j", "1"], RUNS),
            "hotspots": median_seconds([TOOL, "hotspots", repo, "--format", "json"], 5),
            "lizard": median_seconds([*lizard, "-t", str(cores)], 2),
        }
        out[name] = row
        print(name, row)
    out["load_after"] = os.getloadavg()
    print(out["load_before"], out["load_after"])
    save("bench", out)


if __name__ == "__main__":
    main()
