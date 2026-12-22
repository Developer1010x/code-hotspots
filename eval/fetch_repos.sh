#!/usr/bin/env bash
# Fetch the evaluation repositories, at the exact commits used, as bare clones.
#
#   ./fetch_repos.sh <directory outside this project>
#
# Only history since 2024-11-15 is fetched. The evaluation reads commits from
# 2024-12-01 on, so the cut does not affect it.
set -euo pipefail

dest=${1:?usage: fetch_repos.sh <directory>}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$dest"

while read -r slug sha; do
  dir="$dest/${slug/\//_}.git"
  [ -e "$dir.ok" ] && continue
  rm -rf "$dir"
  git init -q --bare "$dir"
  git -C "$dir" fetch -q --no-tags --shallow-since=2024-11-15 \
    "https://github.com/$slug" "$sha:refs/heads/eval"
  git -C "$dir" symbolic-ref HEAD refs/heads/eval
  touch "$dir.ok"
  echo "$slug $sha"
done < "$here/repos.txt"
