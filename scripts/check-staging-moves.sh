#!/usr/bin/env bash
# Read-only check that the staging refactor will not replace AWS resources.
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
vars=$(realpath "${1:?Provide the existing staging tfvars JSON path}")
mkdir -p artifacts
plan="$PWD/artifacts/staging-module-moves.tfplan"
tofu -chdir=infra/g0 plan -input=false -no-color -var-file="$vars" -out="$plan" > artifacts/staging-module-moves.log
tofu -chdir=infra/g0 show -json "$plan" | jq -e '
  [.resource_changes[] | select(.mode=="managed" and (.change.actions | any(.=="delete" or .=="create")))] as $unsafe
  | if ($unsafe|length)>0 then
      error("Plan would add or delete resources: " + ($unsafe|map(.address)|join(", ")))
    else {checked: true, moves: [.resource_changes[] | select(.previous_address) | {from:.previous_address, to:.address}]} end'
