#!/usr/bin/env bash
# Fetch public CI artifacts into a deployment's ignored artifacts directory.
# Requires GitHub CLI authentication, but no AWS credentials.
set -euo pipefail
umask 077
usage() { echo "Usage: bash $0 <full-source-commit-sha> <deployment-artifacts-directory>" >&2; exit 2; }
[[ $# == 2 && $1 =~ ^[a-f0-9]{40}$ && -n $2 ]] || usage
commit=$1
out=$2
repo=VaclavSynacek/matrix-serverless
workflow=arm64-build.yml
name="matrix-linux-arm64-$commit"

runs=$(gh run list --repo "$repo" --workflow "$workflow" --branch master --event push \
  --commit "$commit" --status success --limit 20 --json databaseId,headSha,headBranch,event,conclusion)
run=$(jq -er --arg commit "$commit" 'first(.[]|select(.headSha==$commit and .headBranch=="master" and .event=="push" and .conclusion=="success")|.databaseId) // empty' <<< "$runs") || {
  echo 'No successful master-push build for this exact commit. Check GitHub Actions.' >&2
  exit 1
}
[[ $run =~ ^[0-9]+$ ]]

mkdir -p -- "$out"
work=$(mktemp -d -- "$out/.matrix-ci.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
gh run download "$run" --repo "$repo" --name "$name" --dir "$work"
(
  cd "$work"
  for file in matrix-native.zip matrix-push-worker.zip source-commit.txt SHA256SUMS; do
    [[ -f $file && ! -L $file ]]
  done
  [[ $(<source-commit.txt) == "$commit" ]]
  # Do not follow paths from arbitrary manifest lines.
  [[ $(wc -l < SHA256SUMS) -eq 3 ]]
  for file in matrix-native.zip matrix-push-worker.zip source-commit.txt; do
    [[ $(grep -Fxc "$(sha256sum "$file")" SHA256SUMS) -eq 1 ]]
  done
)
for file in matrix-native.zip matrix-push-worker.zip source-commit.txt SHA256SUMS; do
  mv -f -- "$work/$file" "$out/$file"
done
printf 'Verified ARM64 deployment ZIPs for %s (GitHub Actions run %s) in %s\n' "$commit" "$run" "$out"
