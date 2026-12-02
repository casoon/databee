#!/usr/bin/env bash
# Regenerates the terminal captures of the start page from real runs of the CLI on a small
# project (fixture/shop.changeset.json); sections.sh adds the rest. Needs a built binary:
#   cargo build -p databee && site/captures/capture.sh
# Rebuild the scenes afterwards (make-hero.mjs wrote the .terminal.yaml files):
#   cd site/captures && for f in hero hero-narrow; do
#     npx -y -p @casoon/castwright@0.6.0 -p shiki castwright build "$f.terminal.yaml" --format svg -o .; done
set -euo pipefail

out="$(cd "$(dirname "$0")" && pwd)"
databee="$out/../../target/debug/databee"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"

"$databee" init --project shop --name shop > /dev/null
rev="$("$databee" --project shop revision)"
sed "s/REVISION/$rev/" "$out/fixture/shop.changeset.json" > cs.json
"$databee" --project shop changeset apply cs.json > /dev/null

# The hero scene: what a terminal shows (databee colours terminals by itself, so the scene types
# plain commands and the output is captured with --color always).
nolink() { perl -pe 's/\e\]8;;[^\e]*\e\\//g'; }
(cd shop && "$databee" --color always lint | nolink > "$out/lint-report.ansi" || true)
(cd shop && "$databee" --color always lint --fix | nolink > "$out/lint-fixed.ansi")
node "$out/make-hero.mjs"

"$out/sections.sh" "$databee" "$work"
