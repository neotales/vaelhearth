#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

"$REPO_ROOT/eng/check-submodules.sh"

cargo_flags=()
if [[ "${CARGO_NET_OFFLINE:-false}" == "true" ]]; then
  cargo_flags+=(--offline)
fi

cargo fmt --all -- --check
cargo clippy "${cargo_flags[@]}" --workspace --all-targets -- -D warnings
cargo test "${cargo_flags[@]}" --workspace
