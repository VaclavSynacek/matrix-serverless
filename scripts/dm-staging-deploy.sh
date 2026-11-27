#!/usr/bin/env bash
# Run after OpenTofu has applied the disposable ARM builder stack.
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
: "${1:?Provide the generated staging profile directory}"
profiles=$1
bucket=$(tofu -chdir=infra/builder output -raw bucket)
session_builder=$(tofu -chdir=infra/builder output -raw session_builder 2>/dev/null || printf false)
digest=$(awk '{print $1}' artifacts/source.sha256)
source_path="s3://$bucket/results/$digest"
aws sts get-caller-identity >/dev/null
for ((i=1; i<=90; i++)); do
  if aws s3 cp "$source_path/status" artifacts/dm-arm-status --only-show-errors 2>artifacts/dm-builder-poll.err; then
    break
  fi
  if grep -Eq 'ExpiredToken|InvalidClientTokenId|Unable to locate credentials' artifacts/dm-builder-poll.err; then
    echo 'AWS credentials unavailable; refresh before resuming.' >&2
    exit 1
  fi
  if (( i == 90 )); then echo 'ARM build timed out; inspect the builder.' >&2; exit 1; fi
  printf 'Waiting for ARM64 build (%d/90)\n' "$i"
  sleep 10
done
aws s3 cp "$source_path/build.log" artifacts/dm-arm-build.log --only-show-errors
if [[ $(<artifacts/dm-arm-status) != 0 ]]; then
  echo 'ARM build failed; see artifacts/dm-arm-build.log' >&2
  exit 1
fi
aws s3 cp "$source_path/matrix-native.zip" artifacts/dm-matrix-native.zip --only-show-errors
aws s3 cp "$source_path/artifact.sha256" artifacts/dm-arm-artifact.sha256 --only-show-errors
test "$(sha256sum artifacts/dm-matrix-native.zip | awk '{print $1}')" = "$(awk '{print $1}' artifacts/dm-arm-artifact.sha256)"
# Keep the previous local archive for repeatable rollback inspection.
cp -n artifacts/matrix-native.zip artifacts/pre-dm-matrix-native.zip
cp artifacts/dm-matrix-native.zip artifacts/matrix-native.zip
if [[ "$session_builder" != true ]]; then
  tofu -chdir=infra/builder plan -destroy -input=false -out=tfplan -no-color > artifacts/dm-builder-destroy-plan.log
  tofu -chdir=infra/builder apply -input=false -no-color tfplan
fi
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
