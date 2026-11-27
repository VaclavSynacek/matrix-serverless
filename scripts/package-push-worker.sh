#!/usr/bin/env bash
# Package only runtime sources; the Lambda runtime supplies AWS SDK v3.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p artifacts
archive=$(realpath -m "${1:-artifacts/matrix-push-worker.zip}")
# Never update a prior ZIP in place: an obsolete entry could survive.
work=$(mktemp -d "$PWD/artifacts/push-package.XXXXXX")
trap 'rm -rf "$work"' EXIT
(cd workers/push && zip -q -X "$work/worker.zip" index.mjs consume.mjs dispatch.mjs gateway.mjs resolve.mjs store.mjs)
mv -- "$work/worker.zip" "$archive"
printf '%s\n' "$archive"
