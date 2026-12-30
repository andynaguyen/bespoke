#!/usr/bin/env bash
# Quits Bespoke, replaces /Applications/Bespoke.app with the app at $1 and opens it.
set -euo pipefail

APP_NAME="Bespoke"
NEW_APP="$1"
INSTALLED_APP="/Applications/$APP_NAME.app"

if [[ ! -x "$NEW_APP/Contents/MacOS/bespoke" || "$NEW_APP" -ef "$INSTALLED_APP" ]]; then
  echo "Not a new copy of $APP_NAME: $NEW_APP" >&2
  exit 1
fi

if pgrep -xq bespoke; then
  echo "Quitting $APP_NAME..."
  osascript -e "quit app \"$APP_NAME\"" || true
  for _ in {1..20}; do
    pgrep -xq bespoke || break
    sleep 0.25
  done
  if pgrep -xq bespoke; then
    pkill -x bespoke
    sleep 1
  fi
fi

echo "Installing to $INSTALLED_APP..."
rm -rf "$INSTALLED_APP"
ditto "$NEW_APP" "$INSTALLED_APP"

open "$INSTALLED_APP"
