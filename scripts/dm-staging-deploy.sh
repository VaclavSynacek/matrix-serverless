#!/usr/bin/env bash
# Deploy an approved GitHub Actions build to disposable staging.
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
if [[ $# != 2 ]]; then
  echo "Usage: bash $0 <staging-profile-directory> <approved-source-commit-sha>" >&2
  exit 2
fi
profiles=$(realpath "$1")
test -f "$profiles/staging.tfvars.json"
aws sts get-caller-identity >/dev/null
build="artifacts/staging-ci-$2"
bash scripts/download-arm64-build.sh "$2" "$build"
# Keep the previous local archive for repeatable rollback inspection.
if [[ -f artifacts/matrix-native.zip && ! -e artifacts/pre-dm-matrix-native.zip ]]; then
  cp artifacts/matrix-native.zip artifacts/pre-dm-matrix-native.zip
fi
cp "$build/matrix-native.zip" artifacts/matrix-native.zip
tofu -chdir=infra/g0 plan -input=false -var-file="$profiles/staging.tfvars.json" -out=tfplan -no-color > artifacts/dm-staging-plan.log
tofu -chdir=infra/g0 apply -input=false -no-color tfplan
url=$(tofu -chdir=infra/g0 output -raw public_url)
if node -e 'const v=require(process.argv[1]); process.exit(v.experimental_rooms && v.dm_test_server_name === "unassigned-fixture.cloudfront.net" ? 0 : 1)' "$profiles/staging.tfvars.json"; then
  node scripts/dm-staging-managed-users.mjs bind "$profiles" "$url"
  tofu -chdir=infra/g0 plan -input=false -var-file="$profiles/staging.tfvars.json" -out=tfplan -no-color > artifacts/dm-staging-bind-plan.log
  tofu -chdir=infra/g0 apply -input=false -no-color tfplan
  test "$(tofu -chdir=infra/g0 output -raw public_url)" = "$url"
fi
curl -fsS --retry 5 --retry-all-errors --retry-delay 3 --max-time 20 "$url/health/live"
printf '\n'
if node -e 'process.exit(require(process.argv[1]).experimental_rooms === true ? 0 : 1)' "$profiles/staging.tfvars.json"; then
  table=$(tofu -chdir=infra/g0 output -raw dm_test_table)
  node scripts/dm-staging-managed-users.mjs issue "$profiles" "$table"
  node scripts/dm-staging-commander.mjs "$url" "$profiles" --created-room
  if [[ ${DM_TEST_MEDIA:-0} == 1 ]]; then
    node scripts/dm-staging-media.mjs "$url" "$profiles"
  fi
elif node -e 'process.exit(require(process.argv[1]).dm_test_encrypted === true ? 0 : 1)' "$profiles/staging.tfvars.json"; then
  node scripts/dm-staging-commander.mjs "$url" "$profiles" --encrypted
else
  node scripts/dm-staging-smoke.mjs "$url" "$profiles"
fi
