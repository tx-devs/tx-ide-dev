#!/usr/bin/env bash
# Builds the named plugins, or every one, and installs each as a user plugin of tx-ide:
# <config>/plugins/<id>/{plugin.yaml, bin/, harness/}. `tx update` then publishes their agents
# and skills; this script does not run it.
#
#   ./install.sh [bench] [dev] [record]
#
# TX_APPNAME=<name> ./install.sh installs into the tx instance <name>.
set -euo pipefail

REPOSITORY=$(cd "$(dirname "$0")" && pwd)
cd "$REPOSITORY"

# As in tx: directories inherited from another instance do not count.
if [ "${TX_APPNAME:-tx-ide}" != "${TX_ORIGIN_APPNAME:-${TX_APPNAME:-tx-ide}}" ]; then
  unset TX_CONFIG_DIR
fi
PLUGINS="${TX_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/${TX_APPNAME:-tx-ide}}/plugins"
TARGET="${CARGO_TARGET_DIR:-$REPOSITORY/target}"

[ $# -gt 0 ] || set -- bench dev record
packages=()
for id in "$@"; do
  if [ ! -f "$id/plugin.yaml" ]; then
    echo "install.sh: no plugin \"$id\" here" >&2
    exit 2
  fi
  packages+=(-p "tx-$id")
done

cargo build --release "${packages[@]}"

for id in "$@"; do
  plugin="$PLUGINS/$id"
  mkdir -p "$plugin/bin"
  rm -rf "$plugin/harness"
  if [ -d "$id/harness" ]; then
    cp -R "$id/harness" "$plugin/harness"
  fi
  cp "$id/plugin.yaml" "$plugin/plugin.yaml"
  # A new file under the old name: a program that is running keeps the binary it started from.
  cp "$TARGET/release/tx-$id" "$plugin/bin/tx-$id.new"
  mv "$plugin/bin/tx-$id.new" "$plugin/bin/tx-$id"
  echo "installed $plugin"
done
echo "now run: tx update"
