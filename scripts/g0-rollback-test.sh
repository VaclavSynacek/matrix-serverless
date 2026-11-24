#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
base=https://d3v7nopy54pvz6.cloudfront.net
curl --fail --silent --show-error --max-time 15 -D artifacts/g0-before-rollback-headers.txt "$base/health/live" > artifacts/g0-before-rollback-body.txt
tofu -chdir=infra/g0 plan -var=use_rollback=true -out=tfplan
tofu -chdir=infra/g0 apply -auto-approve tfplan
curl --fail --silent --show-error --max-time 15 -D artifacts/g0-rollback-headers.txt "$base/health/live" > artifacts/g0-rollback-body.txt
tofu -chdir=infra/g0 plan -var=use_rollback=false -out=tfplan
tofu -chdir=infra/g0 apply -auto-approve tfplan
curl --fail --silent --show-error --max-time 15 -D artifacts/g0-restored-headers.txt "$base/health/live" > artifacts/g0-restored-body.txt
tofu -chdir=infra/g0 plan -detailed-exitcode
node --input-type=module - <<'JS'
import fs from 'node:fs';
import assert from 'node:assert/strict';
const revision=phase=>fs.readFileSync(`artifacts/g0-${phase}-headers.txt`,'utf8').match(/lambda-web-logstream:.*?\[(rev-[^\]]+)\]/i)?.[1];
const before=revision('before-rollback'),rollback=revision('rollback'),restored=revision('restored');
assert.ok(before && rollback && restored);assert.notEqual(before,rollback);assert.equal(restored,before);
fs.writeFileSync('artifacts/g0-rollback-evidence.json',JSON.stringify({gate:'G0',passed:true,before,rollback,restored,second_plan_clean:true},null,2));
JS
