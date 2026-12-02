#!/usr/bin/env bash
# Generates code for the sample models (an order management design and a model with every
# type) and checks that it compiles with each language's own toolchain.
#
#   scripts/codegen-check.sh [rust|typescript|python|csharp ...]
#
# Everything happens in target/codegen-check/<lang>/. A language is skipped with a message if
# its toolchain is missing. Be aware that this DOWNLOADS packages (crates.io, npm, PyPI,
# NuGet); it is not part of `cargo test` or `opi verify` and is meant to be run by hand.
# Exit status 1 if a check failed, skipped languages do not fail it.
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
OUT=$ROOT/target/codegen-check
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

langs=("$@")
[ ${#langs[@]} -eq 0 ] && langs=(rust typescript python csharp)

declare -a passed failed skipped

prepare() {
  rm -rf "$OUT/projects"
  cargo build -q -p databee || exit 2
  cargo run -q -p databee-codegen --example check_models -- "$OUT/projects" || exit 2
  DATABEE=$CARGO_TARGET_DIR/debug/databee
}

# generate <lang> <model> <dir>: code for one model into a directory
generate() {
  "$DATABEE" --project "$OUT/projects/$2" generate code --lang "$1" --output "$3" >/dev/null 2>"$OUT/generate.log" \
    || { echo "generate code --lang $1 failed for $2:"; cat "$OUT/generate.log"; return 1; }
}

check_rust() {
  command -v cargo >/dev/null || { skipped+=("rust (no cargo)"); return; }
  local d=$OUT/rust
  rm -rf "$d/src" && mkdir -p "$d/src"
  cat >"$d/Cargo.toml" <<'TOML'
[package]
name = "codegen-check"
version = "0.0.0"
edition = "2024"

[workspace]

[dependencies]
sqlx = { version = "0.9", default-features = false, features = ["derive", "postgres", "chrono", "uuid", "rust_decimal", "json"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
chrono = { version = "0.4", features = ["serde"] }
uuid = { version = "1", features = ["serde"] }
rust_decimal = { version = "1", features = ["serde"] }
TOML
  printf 'pub mod shop;\npub mod zoo;\n' >"$d/src/lib.rs"
  generate rust shop "$d/src/shop" && generate rust zoo "$d/src/zoo" || { failed+=("rust (generate)"); return; }
  if cargo check --manifest-path "$d/Cargo.toml" --target-dir "$d/target"; then
    passed+=("rust (cargo check)")
  else
    failed+=("rust (cargo check)")
  fi
}

check_typescript() {
  command -v node >/dev/null && command -v npm >/dev/null || { skipped+=("typescript (no node/npm)"); return; }
  local d=$OUT/typescript
  mkdir -p "$d" && rm -rf "$d/shop" "$d/zoo"
  cat >"$d/package.json" <<'JSON'
{
  "name": "codegen-check",
  "private": true,
  "type": "module",
  "dependencies": { "drizzle-orm": "~0.44.0" },
  "devDependencies": { "typescript": "^5.6.0" }
}
JSON
  cat >"$d/tsconfig.json" <<'JSON'
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "Bundler",
    "strict": true,
    "noEmit": true,
    "skipLibCheck": true,
    "types": [],
    "noUnusedLocals": true
  },
  "include": ["shop/*.ts", "zoo/*.ts"]
}
JSON
  generate typescript shop "$d/shop" && generate typescript zoo "$d/zoo" || { failed+=("typescript (generate)"); return; }
  (cd "$d" && npm install --no-audit --no-fund --loglevel=error) || { failed+=("typescript (npm install)"); return; }
  if (cd "$d" && npx tsc -p .); then
    passed+=("typescript (tsc)")
  else
    failed+=("typescript (tsc)")
  fi
}

check_python() {
  command -v python3 >/dev/null || { skipped+=("python (no python3)"); return; }
  python3 -c 'import sys; sys.exit(0 if sys.version_info >= (3, 10) else 1)' \
    || { skipped+=("python (needs 3.10 or newer)"); return; }
  local d=$OUT/python
  mkdir -p "$d" && rm -rf "$d/shop" "$d/zoo"
  generate python shop "$d/shop" && generate python zoo "$d/zoo" || { failed+=("python (generate)"); return; }
  [ -x "$d/venv/bin/python" ] || python3 -m venv "$d/venv" || { failed+=("python (venv)"); return; }
  "$d/venv/bin/pip" install -q "sqlalchemy>=2.0,<2.1" mypy || { failed+=("python (pip install)"); return; }
  cat >"$d/load.py" <<'PY'
"""Imports the models, configures the mappers and renders CREATE TABLE for PostgreSQL."""
import importlib

from sqlalchemy.dialects import postgresql
from sqlalchemy.orm import configure_mappers
from sqlalchemy.schema import CreateTable

for name in ("shop.models", "zoo.models"):
    module = importlib.import_module(name)
    configure_mappers()
    for table in module.Base.metadata.sorted_tables:
        CreateTable(table).compile(dialect=postgresql.dialect())
    print(name, "ok:", len(module.Base.metadata.tables), "tables")
PY
  local ok=1
  for m in shop zoo; do
    (cd "$d" && venv/bin/mypy "$m/models.py") || ok=0
  done
  if [ $ok -eq 1 ]; then passed+=("python (mypy)"); else failed+=("python (mypy)"); fi
  if (cd "$d" && venv/bin/python load.py); then
    passed+=("python (mappers and CREATE TABLE)")
  else
    failed+=("python (mappers and CREATE TABLE)")
  fi
}

check_csharp() {
  command -v dotnet >/dev/null || { skipped+=("csharp (no dotnet)"); return; }
  local major
  major=$(dotnet --version | cut -d. -f1)
  local d=$OUT/csharp
  mkdir -p "$d" && rm -rf "$d/shop" "$d/zoo"
  cat >"$d/CodegenCheck.csproj" <<XML
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net${major}.0</TargetFramework>
    <Nullable>enable</Nullable>
    <ImplicitUsings>disable</ImplicitUsings>
    <OutputType>Library</OutputType>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Npgsql.EntityFrameworkCore.PostgreSQL" Version="${major}.*" />
  </ItemGroup>
</Project>
XML
  generate csharp shop "$d/shop" && generate csharp zoo "$d/zoo" || { failed+=("csharp (generate)"); return; }
  if (cd "$d" && dotnet build --nologo -v q); then
    passed+=("csharp (dotnet build)")
  else
    failed+=("csharp (dotnet build)")
  fi
}

mkdir -p "$OUT"
prepare
for l in "${langs[@]}"; do
  case "$l" in
    rust) check_rust ;;
    typescript) check_typescript ;;
    python) check_python ;;
    csharp) check_csharp ;;
    *) echo "unknown language: $l" >&2; exit 2 ;;
  esac
done

echo
for r in "${passed[@]:-}"; do [ -n "$r" ] && echo "ok       $r"; done
for r in "${skipped[@]:-}"; do [ -n "$r" ] && echo "skipped  $r"; done
for r in "${failed[@]:-}"; do [ -n "$r" ] && echo "FAILED   $r"; done
[ ${#failed[@]} -eq 0 ]
