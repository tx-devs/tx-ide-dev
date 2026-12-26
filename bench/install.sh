#!/usr/bin/env bash
# Builds tx-bench and installs it as the `bench` user plugin of tx-ide:
# <config>/plugins/bench/{plugin.yaml, bin/tx-bench}. After it, `tx bench ui` runs the new build.
set -euo pipefail

SOURCE=$(cd "$(dirname "$0")" && pwd)
PLUGIN="${TX_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/tx-ide}/plugins/bench"

cargo build --release --manifest-path "$SOURCE/Cargo.toml"

mkdir -p "$PLUGIN/bin"
cp "$SOURCE/plugin.yaml" "$PLUGIN/plugin.yaml"
# A new file under the old name: a tx-bench that is running keeps the binary it started from.
cp "$SOURCE/target/release/tx-bench" "$PLUGIN/bin/tx-bench.new"
mv "$PLUGIN/bin/tx-bench.new" "$PLUGIN/bin/tx-bench"

echo "installed $PLUGIN (tx bench ui)"
