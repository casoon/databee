#!/usr/bin/env bash
# PostgreSQL only: scripts/db-matrix.sh with the versions 15 to 19 (or the ones given).
# Usage: scripts/pg-matrix.sh [version ...]
# PG_MATRIX_CARGO_ARGS (or DB_MATRIX_CARGO_ARGS) narrows the run.
exec "$(dirname "$0")/db-matrix.sh" "${@:-postgres}"
