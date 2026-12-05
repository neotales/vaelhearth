#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

REQUIRED_SUBMODULES=(
  "submodules/rs-ospm"
  "submodules/rs-vaults"
)

for sub in "${REQUIRED_SUBMODULES[@]}"; do
  if [[ ! -d "$sub/.git" && ! -f "$sub/.git" ]]; then
    echo "error: submodule '$sub' is missing or uninitialized" >&2
    exit 1
  fi
  if [[ -n "$(git -C "$sub" status --porcelain)" ]]; then
    echo "error: submodule '$sub' has uncommitted changes" >&2
    git -C "$sub" status --short >&2
    exit 1
  fi
  line="$(git submodule status -- "$sub")"
  prefix="${line:0:1}"
  if [[ "$prefix" != " " ]]; then
    echo "error: submodule '$sub' gitlink state is '$prefix' ($line)" >&2
    exit 1
  fi
  echo "ok: submodule $sub (${line# })"
done
