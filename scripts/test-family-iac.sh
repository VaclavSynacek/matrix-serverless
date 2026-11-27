#!/usr/bin/env bash
# All applies/plans in these test files use a mock AWS provider.
set -euo pipefail
cd "$(dirname "$0")/.."
export TF_PLUGIN_CACHE_DIR="${TF_PLUGIN_CACHE_DIR:-$PWD/artifacts/tofu-provider-cache}"
mkdir -p "$TF_PLUGIN_CACHE_DIR"
for module in storage family; do
  root="infra/modules/$module"
  tofu -chdir="$root" fmt -check -recursive
  tofu -chdir="$root" init -backend=false -input=false -lockfile=readonly -no-color
  tofu -chdir="$root" validate -no-color
  tofu -chdir="$root" test -no-color
done
