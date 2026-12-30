#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

APP_NAME="Bespoke"
STAGED_APP="target/release/bundle/$APP_NAME.app"

if [[ "${1:-}" != "--no-build" ]]; then
  CMAKE_POLICY_VERSION_MINIMUM=3.5 cargo build --release
fi

scripts/bundle-app.sh

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

scripts/replace-installed-app.sh "$STAGED_APP"
echo "Installed and launched $APP_NAME $VERSION."
