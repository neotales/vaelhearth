#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

"$REPO_ROOT/eng/validate.sh"

cargo_flags=()
if [[ "${CARGO_NET_OFFLINE:-false}" == "true" ]]; then
  cargo_flags+=(--offline)
fi

VAELHEARTH_REQUIRE_DOCKER_E2E=1 \
VAELHEARTH_REQUIRE_PWSH_E2E=1 \
cargo test "${cargo_flags[@]}" -p vhearth --test e2e_tasks_runners --test e2e_docker_ssh -- --nocapture
