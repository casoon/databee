#!/usr/bin/env bash
# Fails if the pure crates pull in tokio or sqlx (the adapters are checked without `live`).
set -euo pipefail
cd "$(dirname "$0")/.."
status=0
for crate in databee-model databee-validate databee-lint databee-adapter databee-postgres databee-mysql databee-mssql databee-sqlite databee-mongodb databee-diff databee-viz databee-render databee-route-wasm databee-changeset databee-codegen databee-export databee-transform databee-migrate; do
  if cargo tree -p "$crate" -e normal --prefix none | grep -E '^(tokio|sqlx)[ -]'; then
    echo "error: $crate depends on tokio or sqlx" >&2
    status=1
  fi
done
exit $status
