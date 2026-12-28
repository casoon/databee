<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/databee-wordmark-dark.svg">
    <img src="assets/logo/databee-wordmark.svg" alt="databee" height="48">
  </picture>
</p>

<p align="center">
  Database design as files you can diff, validate and review, with a CLI, an MCP server and a visual editor.
</p>

<p align="center">
  <a href="LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue"></a>
  <a href="https://github.com/casoon/databee/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/casoon/databee/actions/workflows/ci.yml/badge.svg"></a>
</p>

databee keeps a database schema as plain JSON files in your repository. Read it from a live database or design it by hand, in Studio or through an AI agent; then validate it, draw it, and generate SQL, code and ALTER plans from it. Nothing destructive runs without a human approval for that exact plan.

## What it does

- Reads PostgreSQL, MySQL, MariaDB, SQLite, SQL Server and MongoDB into a model with stable IDs that survive renames.
- Validates and lints the model (offline), with safe automatic fixes and SARIF output for CI.
- Draws deterministic ER diagrams (Mermaid, DOT, SVG, HTML), including a diff against a snapshot.
- Generates DDL, DBML, and code for Rust (sqlx), TypeScript (Drizzle), Python (SQLAlchemy) and C# (EF Core).
- Plans ALTER statements for PostgreSQL with locks and risks listed; runs them only after approval.
- Converts models between dialects with every loss reported, and migrates data into PostgreSQL.
- Exports data with subsets and masking, and generates synthetic test data.
- Changes the model through all-or-nothing changesets with undo, from the CLI, MCP or Studio.

## Install

databee is not on crates.io. Rust 1.95 or newer is required.

```sh
cargo install --git https://github.com/casoon/databee databee
```

## Quickstart

```sh
databee init --name shop
databee pull --url postgres://localhost/shop
databee lint --fix
databee visualize render --format html --open
databee generate ddl
```

## MCP server

```sh
claude mcp add databee -- databee mcp serve --transport stdio --project <path-to-project> --profile designer
```

Profiles (`reader` by default, `designer`, `generator`, `planner`, `operator`, `exporter`) decide which tools exist. No tool can approve a plan. The agent skill is in [`skills/databee/SKILL.md`](skills/databee/SKILL.md).

## Studio

databee Studio, the visual editor, is a Tauri 2 app in `studio/`. Building it needs `wasm-pack`, pnpm and the Tauri CLI:

```sh
cd studio/src-tauri && cargo tauri build
```

Then `databee studio <project>` opens a project in it.

Release builds of databee Studio are attached to the [GitHub releases](https://github.com/casoon/databee/releases) as signed and notarized disk images for macOS (`aarch64` for Apple Silicon, `x86_64` for Intel).

### Verify the download

Official binaries come only from the GitHub releases of `casoon/databee`, built there by the release workflow. Download `SHA256SUMS` next to the disk image, then check the hash and the signed build provenance:

```sh
shasum -a 256 -c SHA256SUMS --ignore-missing
gh attestation verify databee-studio_<version>_<arch>.dmg --repo casoon/databee
```

## Status

Pre-1.0: minor versions may break. PostgreSQL is the reference. The other adapters support only what their capability matrix says and a real server test confirms.

## Documentation

- [Getting started](https://casoon.github.io/databee/docs/getting-started/installation/)
- [Capability matrix](https://casoon.github.io/databee/docs/concepts/capability-matrix/)
- [MCP server and agent skill](https://casoon.github.io/databee/docs/guides/mcp-server/)
- [Safety model](https://casoon.github.io/databee/docs/concepts/safety/)
- [Reference overview](https://casoon.github.io/databee/docs/reference/overview/)
- [Changelog](CHANGELOG.md)

## Contributing

Run `cargo fmt`, `cargo clippy` and `cargo test` before sending a change. Integration tests against PostgreSQL need `DATABEE_TEST_PG_URL`; `scripts/db-matrix.sh` runs them against several server versions in Docker.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
