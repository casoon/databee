---
title: Installation
description: Build and install the databee command line tool from the repository.
order: 1
---

databee is not published on crates.io. Install the command line tool from the Git repository:

```sh
cargo install --git https://github.com/casoon/databee databee
```

The workspace needs Rust 1.95 or newer (the SQL Server driver sets that minimum). The binary is called `databee`:

```sh
databee --version
```

## From a checkout

```sh
git clone https://github.com/casoon/databee
cd databee
cargo build --release -p databee
./target/release/databee --help
```

## What is installed

The `databee` binary contains the command line interface and the MCP server (`databee mcp serve`). It reads and writes project folders; it connects to a database only for the commands that need one: `pull`, `plan apply`, `export` with data, and `migrate`.

The visual editor, [databee Studio](../../guides/studio/), is a separate desktop app. Release builds for macOS are attached to the [GitHub releases](https://github.com/casoon/databee/releases) ([how to verify a download](https://github.com/casoon/databee#verify-the-download)), or you build it from `studio/` in the repository. `databee studio [path]` opens a project in it once it is installed.

## Next

Create a [first project](../first-project/), or [read an existing PostgreSQL database](../introspect-postgresql/).
