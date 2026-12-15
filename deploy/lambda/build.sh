#!/usr/bin/env sh
# Build the Lambda `bootstrap` for template.yaml: a static arm64 binary of
# fox-lambda's `hello` example (or EXAMPLE=...) in deploy/lambda/build/.
#
#   ./build.sh                      # cargo-zigbuild (cargo install cargo-zigbuild; needs zig)
#   BUILDER="cargo build" ./build.sh   # plain cargo with a musl cross linker configured
#   TARGET=x86_64-unknown-linux-musl ./build.sh   # x86_64 (also change Architectures)
#
# The target must be installed: rustup target add aarch64-unknown-linux-musl
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
target=${TARGET:-aarch64-unknown-linux-musl}
example=${EXAMPLE:-hello}
builder=${BUILDER:-cargo zigbuild}

cd "$root"
$builder --release --locked --target "$target" -p fox-lambda --example "$example"
mkdir -p "$here/build"
cp "target/$target/release/examples/$example" "$here/build/bootstrap"
chmod 755 "$here/build/bootstrap"
echo "built $here/build/bootstrap ($target)"
