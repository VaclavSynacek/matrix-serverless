#!/usr/bin/env bash
# Disposable staging only: replace the runtime revision while preserving all data.
set -euo pipefail
cd "$(dirname "$0")/.."
profiles=$(realpath "${1:?Provide the disposable staging profile directory}")
url=$(tofu -chdir=infra/g0 output -raw public_url)
node -e 'const u=new URL(process.argv[2]);const v=require(process.argv[1]);if(u.protocol!=="https:" || !u.hostname.endsWith(".cloudfront.net") || v.dm_test_server_name!==u.hostname || !v.experimental_rooms)process.exit(1)' "$profiles/staging.tfvars.json" "$url"
test ! -e "$profiles/revision-continuity.json"
read_revision() {
  curl -fsS --max-time 15 -D - -o /dev/null "$url/health/live" | node -e '
    const match=require("node:fs").readFileSync(0,"utf8").match(/^lambda-web-logstream:.*?\[(rev-[^\]]+)\]/im);
    if(!match)process.exit(1);console.log(match[1]);'
}
before=$(read_revision)
node scripts/dm-revision-continuity.mjs before "$url" "$profiles" --managed
plan="$PWD/artifacts/dm-staging-revision.tfplan"
tofu -chdir=infra/g0 plan -input=false -var-file="$profiles/staging.tfvars.json" -replace=aws_lambdaweb_function_revision.probe -out="$plan" -no-color > artifacts/dm-staging-revision-plan.log
tofu -chdir=infra/g0 show -json "$plan" | jq -e '
  [.resource_changes[] | select(.mode=="managed" and .change.actions!=["no-op"]) | {address, actions:.change.actions}]
  | sort_by(.address) == [
     {address:"aws_lambdaweb_function_endpoint.probe",actions:["update"]},
     {address:"aws_lambdaweb_function_revision.probe",actions:["create","delete"]}]' >/dev/null
tofu -chdir=infra/g0 apply -input=false -no-color "$plan"
for attempt in {1..15}; do
  after=$(read_revision) || after=''
  if [[ -n $after && $after != "$before" ]]; then
    node scripts/dm-revision-continuity.mjs after "$url" "$profiles" --managed
    printf 'PASS: observed a new Lambda Web Function revision through CloudFront (%s → %s)\n' "$before" "$after"
    exit 0
  fi
  sleep 2
done
printf 'CloudFront did not serve the replacement revision\n' >&2
exit 1
