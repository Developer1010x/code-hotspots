"""Shared helpers: running the tool, and checking out trees from the bare clones."""

import json
import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = ROOT / "target" / "release" / "code-hotspots"
RESULTS = ROOT / "eval" / "results"


def repos_dir() -> Path:
    """Where fetch_repos.sh put the clones. Kept outside the project on purpose."""
    path = os.environ.get("HOTSPOTS_REPOS")
    if not path:
        raise SystemExit("set HOTSPOTS_REPOS to the directory given to fetch_repos.sh")
    return Path(path)


def git(repo: Path, *args: str) -> str:
    out = subprocess.run(["git", "-C", repo, *args], check=True, capture_output=True)
    return out.stdout.decode("utf-8", "replace")


def tool(*args: str) -> dict:
    out = subprocess.run([TOOL, *args, "--format", "json"], check=True, capture_output=True)
    return json.loads(out.stdout)


def worktree(repo: Path, commit: str) -> Path:
    """Unpack one commit beside the clone. `git archive` runs no hooks."""
    dest = repo.parent / "trees" / f"{repo.stem}-{commit[:10]}"
    if not dest.exists():
        partial = dest.with_suffix(".partial")
        partial.mkdir(parents=True, exist_ok=True)
        archive = subprocess.Popen(
            ["git", "-C", repo, "archive", "--format=tar", commit], stdout=subprocess.PIPE
        )
        subprocess.run(["tar", "-x", "-C", partial], stdin=archive.stdout, check=True)
        if archive.wait() != 0:
            raise SystemExit(f"git archive failed for {repo}")
        partial.rename(dest)
    return dest


def save(name: str, data) -> None:
    RESULTS.mkdir(exist_ok=True)
    path = RESULTS / f"{name}.json"
    path.write_text(json.dumps(data, indent=1, sort_keys=True) + "\n")
    print(f"wrote {path.relative_to(ROOT)}")
