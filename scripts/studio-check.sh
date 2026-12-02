#!/usr/bin/env bash
# Checks of databee studio (studio/): Rust shell and Svelte UI. Not part of the main workspace.
set -euo pipefail
cd "$(dirname "$0")/../studio"

echo "== studio/src-tauri: fmt, clippy, test"
(
  cd src-tauri
  # The Tauri build needs the UI output to exist.
  [ -d ../ui/dist ] || (cd ../ui && pnpm install --frozen-lockfile && pnpm build)
  cargo fmt --check
  cargo clippy --all-targets -- -D warnings
  cargo test
)

echo "== studio/ui: svelte-check, vitest, vite build"
(
  cd ui
  pnpm install --frozen-lockfile
  pnpm check
  pnpm test
  pnpm build
)
