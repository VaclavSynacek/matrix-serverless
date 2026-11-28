#!/usr/bin/env bash
# Run only in the disposable Amazon Linux 2023 ARM64 build container.
set -euo pipefail
umask 022
commit=${1:?Specify the full source commit SHA}
[[ $commit =~ ^[a-f0-9]{40}$ ]]
[[ $(uname -m) == aarch64 ]]
[[ -d /source && -d /out ]]
export HOME=/root CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup AWS_EC2_METADATA_DISABLED=true

# AL2023 keeps the native binary compatible with the Lambda runtime's glibc.
dnf install -y gcc gcc-c++ make zip tar gzip xz libatomic binutils
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"

node_version=v26.13.1
node_archive="node-$node_version-linux-arm64.tar.xz"
curl --fail --silent --show-error --location --retry 3 --output "$node_archive" "https://nodejs.org/dist/$node_version/$node_archive"
printf '89e1853138db51e8b82d3e98ba9c0d3f2956a28e5e55ea1b7e12d25aae92d5dd  %s\n' "$node_archive" | sha256sum --check
mkdir node
tar -xf "$node_archive" -C node --strip-components=1

curl --fail --silent --show-error --location --retry 3 --output rustup-init \
  'https://static.rust-lang.org/rustup/archive/1.28.2/aarch64-unknown-linux-gnu/rustup-init'
printf 'e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c  rustup-init\n' | sha256sum --check
chmod 0700 rustup-init
./rustup-init -y --profile minimal --default-toolchain 1.98.0 --no-modify-path
export PATH="$work/node/bin:$CARGO_HOME/bin:$PATH"
node --version
rustc --version

mkdir build
cd build
cp /source/Cargo.toml /source/Cargo.lock .
cp -R /source/crates /source/workers .
mkdir -p bootstrap scripts target/debug
cp /source/bootstrap/index.js bootstrap/
cp /source/scripts/{test-native.cjs,package-push-worker.sh} scripts/
cargo build --release --locked -p matrix-native --lib
cargo test --release --locked -p matrix-native --lib
readelf -h target/release/libmatrix_native.so | grep -E 'Machine:.*AArch64'
cp target/release/libmatrix_native.so target/debug/libmatrix_native.so
node scripts/test-native.cjs
(cd bootstrap && zip -q -X /out/matrix-native.zip index.js matrix_native.node)
bash scripts/package-push-worker.sh /out/matrix-push-worker.zip
printf '%s\n' "$commit" > /out/source-commit.txt
(cd /out && sha256sum matrix-native.zip matrix-push-worker.zip source-commit.txt > SHA256SUMS)
