#!/usr/bin/env bash
# The sections of the start page below the hero, from real runs on the fixtures of the test
# suite. Called by capture.sh with the binary and a scratch directory; writes out/.
set -euo pipefail

out="$(cd "$(dirname "$0")" && pwd)"
databee="$1"
work="$2"
fx="$out/../../tests/fixtures"
o="$out/out"
mkdir -p "$o"
cd "$work"

cp -R "$fx/orders_pg_model" orders
cp -R "$fx/shop_mysql_model" mysql
# Paths and JSON pointers at the end of a finding are dropped to keep lines short.
trim() { sed -E 's/ \((schema|plans)\/[^)]*\)//'; }

# Diagrams, rendered by databee itself.
"$databee" --project orders visualize render --format svg --theme light --output "$o/erd-light.svg" > /dev/null
"$databee" --project orders visualize render --format svg --theme dark --output "$o/erd-dark.svg" > /dev/null

# Lint and its fix, with the colours of the terminal (links to files removed: they hold local paths).
nolink() { perl -pe 's/\e\]8;;[^\e]*\e\\//g'; }
cp -R orders lintdemo
(cd lintdemo && "$databee" --color always lint | nolink > "$o/lint.ansi" || true)
(cd lintdemo && "$databee" --color always lint --fix | nolink > "$o/lint-fix.ansi")

# One change: the changeset, the model file diff, the ALTER plan, undo.
cp -R "$fx/orders_pg_model" plan
"$databee" --project plan snapshot before > /dev/null
rev="$("$databee" --project plan revision)"
cat > plan.cs.json <<EOF
{"base_revision":"$rev","ops":[
 {"op":"add_field","entity":"shop.orders","field":{"name":"shipped_at","type":{"kind":"timestamp","tz":true},"nullable":true}},
 {"op":"add_field","entity":"shop.orders","field":{"name":"currency","type":{"kind":"text"},"default":"'EUR'"}},
 {"op":"drop_field","field":"shop.products.price"}
]}
EOF
sed "s/$rev/<revision>/" plan.cs.json > "$o/changeset.json"
"$databee" --project plan changeset apply plan.cs.json > "$o/apply.txt" 2>&1 || true
head -1 "$o/apply.txt" > "$o/apply1.txt"
diff -u "$fx/orders_pg_model/schema/shop/orders.json" plan/schema/shop/orders.json | sed -n '3,/^ *}$/p' > "$o/model-diff.txt" || true
"$databee" --project plan generate alter --name ship-orders > /dev/null
(cd plan && "$databee" --color always plan show ship-orders | nolink | sed -n '/Plan `/,/Risks/p' > "$o/plan.ansi")
sed -n 1,26p "$fx/orders_pg_model/schema/shop/customers.json" > "$o/model-file.json"
"$databee" --project plan undo > "$o/undo.txt"

# Code for the same model in four languages (the customers table).
for l in rust typescript python csharp; do
  "$databee" --project orders generate code --lang "$l" --output "gen-$l" > /dev/null 2>&1
done
sed -n '/^pub struct Customers /,/^}/p' gen-rust/shop.rs > "$o/code-rust.txt"
awk '/^export const customers /,/^\);/' gen-typescript/schema.ts > "$o/code-typescript.txt"
sed -n '/^class Customers(/,/created_at/p' gen-python/models.py > "$o/code-python.txt"
sed -n '/^public class Customers/,/^}/p' gen-csharp/Customers.cs > "$o/code-csharp.txt"

# Synthetic data and a masked export profile.
"$databee" --project orders generate data --rows 3 --seed 1 --format csv --output gen-data > /dev/null
head -4 gen-data/data/shop.customers.csv > "$o/data.txt"
mkdir -p orders/exports
cat > orders/exports/masked.toml <<EOF
connection = "shop"

[[data]]
entities = ["shop.customers"]
format = "ndjson"

[data.mask]
email = { fake = "email" }
name = { fake = "name" }
EOF
cp orders/exports/masked.toml "$o/export-profile.toml"
"$databee" --project orders export check masked > "$o/export-check.txt" || true

# Another database: the conversion report and the fit.
"$databee" --project mysql analyze compatibility --to postgres | trim > compat.full || true
head -2 compat.full > "$o/compat-summary.txt"
grep -E 'DB-TRF-(001|008|009|014):' compat.full | awk '!seen[$2]++' | sed 's/;.*//' > "$o/compat-lines.txt" || true
"$databee" --project mysql analyze fit | grep -E '^[a-z]+: [0-9]+ ' > "$o/fit.txt"

# MCP: the tools of each profile and a real changeset dry run.
node "$out/mcp-capture.mjs" "$databee" "$work/orders" > "$o/mcp.json"
