#!/usr/bin/env bash
# Starts a built program and checks that it answers and carries the web page.
# Usage: smoke.sh PROGRAM VERSION
set -euo pipefail
program=$1
version=$2
export WHOOPSQL_LISTEN=127.0.0.1:18306

found=$("$program" --version)
if [ "$found" != "whoopsql $version" ]; then
  echo "Wrong version: $found"
  exit 1
fi

"$program" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT

for _ in $(seq 20); do
  if "$program" --health; then break; fi
  sleep 0.5
done
"$program" --health

page=$(curl -fsS "http://$WHOOPSQL_LISTEN/")
script=$(grep -om1 '/assets/[^"]*\.js' <<<"$page")
curl -fsS -o /dev/null "http://$WHOOPSQL_LISTEN$script"
echo "OK $found"
