#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
tofu -chdir=infra/lifecycle init -input=false
tofu -chdir=infra/lifecycle fmt -check
tofu -chdir=infra/lifecycle validate
tofu -chdir=infra/lifecycle plan -out=tfplan
tofu -chdir=infra/lifecycle apply -auto-approve tfplan
account=$(aws sts get-caller-identity --query Account --output text)
tofu -chdir=infra/lifecycle state rm aws_s3_bucket.probe
tofu -chdir=infra/lifecycle import aws_s3_bucket.probe "matrix-g0-lifecycle-$account"
tofu -chdir=infra/lifecycle plan -detailed-exitcode
tofu -chdir=infra/lifecycle plan -var=probe_tag=two -out=tfplan
tofu -chdir=infra/lifecycle apply -auto-approve tfplan
tofu -chdir=infra/lifecycle plan -var=probe_tag=two -detailed-exitcode
tofu -chdir=infra/lifecycle plan -destroy -var=probe_tag=two -out=tfplan
tofu -chdir=infra/lifecycle apply -auto-approve tfplan
printf '{"gate":"G0","disposable_lifecycle":{"create":true,"read":true,"import":true,"update":true,"second_plan_clean":true,"destroy":true}}\n' > artifacts/g0-lifecycle-evidence.json
