#!/bin/bash
# On the session builder: sudo matrix-build-next <source SHA-256>
set -euo pipefail
export HOME=/root
export PATH=/opt/matrix-build/node/bin:/root/.cargo/bin:$PATH
export CARGO_TARGET_DIR=/opt/matrix-build/target
umask 077
sha=${1:-}
[[ $sha =~ ^[0-9a-f]{64}$ ]] || { echo 'Expected a source SHA-256' >&2; exit 2; }
root=/opt/matrix-build
[[ -f $root/ready ]] || { echo 'Bootstrap still running; check /var/log/matrix-builder-bootstrap.log' >&2; exit 1; }
exec 9>"$root/build.lock"
flock -n 9 || { echo 'Build already running' >&2; exit 1; }
bucket=$(<"$root/bucket")
result="s3://$bucket/results/$sha"
work=$(mktemp -d "$root/build.XXXXXX")
log="$root/$sha.log"
finish() {
  code=$?
  trap - EXIT
  printf '%s\n' "$code" >"$work/status"
  aws s3 cp "$log" "$result/build.log" --only-show-errors || true
  aws s3 cp "$work/status" "$result/status" --only-show-errors || true
  rm -rf -- "$work"
  exit "$code"
}
trap finish EXIT
exec > >(tee "$log") 2>&1
cd "$work"
aws s3 cp "s3://$bucket/source/$sha.tar.gz" source.tar.gz --only-show-errors
printf '%s  source.tar.gz\n' "$sha" | sha256sum --check
tar xzf source.tar.gz
cargo build --release --locked
cp "$CARGO_TARGET_DIR/release/libmatrix_native.so" bootstrap/matrix_native.node
mkdir -p target/debug
cp "$CARGO_TARGET_DIR/release/libmatrix_native.so" target/debug/libmatrix_native.so
node --version
node scripts/test-native.cjs
(cd bootstrap && zip ../matrix-native.zip index.js matrix_native.node)
sha256sum matrix-native.zip >artifact.sha256
aws s3 cp matrix-native.zip "$result/matrix-native.zip" --only-show-errors
aws s3 cp artifact.sha256 "$result/artifact.sha256" --only-show-errors
