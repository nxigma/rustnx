# TSNX CLI

`tsnx` discovers Cargo workspaces with `cargo metadata`, scaffolds Rust projects, manages workspace members and inter-crate references, and delegates build/test/run/check/watch workflows to Cargo.

## Install

```bash
cargo install --path apps/cli
```

The binary is named `tsnx`.

## Commands

```bash
tsnx new console Hello
tsnx new library Domain --path crates/domain
tsnx new webapi OrdersApi --path apps/orders-api

tsnx build
tsnx build --workspace
tsnx build -p tsnx-cli --release

tsnx run
tsnx run -p tsnx-cli -- --help

tsnx test
tsnx test --workspace

tsnx check --workspace --all-targets
tsnx restore
tsnx clean --workspace

tsnx watch run -p orders-api
tsnx watch test --workspace

tsnx graph
tsnx graph --json

tsnx workspace init --members crates/*
tsnx workspace list
tsnx workspace add crates/domain
tsnx workspace remove crates/domain

tsnx ref add domain --project orders-api
tsnx ref list orders-api
tsnx ref remove domain --project orders-api

tsnx db add create_orders
tsnx db status
tsnx db migrate
tsnx db rollback
```

## Behavior

- `new` supports `console`, `library` (`lib`), and `webapi` (`web`) templates. Inside a workspace (including newly initialized virtual workspaces), it automatically registers the new project in `[workspace].members`.
- `build`, `run`, `test`, `check`, `restore` (`cargo fetch`), and `clean` forward directly to Cargo.
- `watch` polls `.rs`, `Cargo.toml`, `Cargo.lock`, and `appsettings*.json` files and restarts `cargo <run|test|build|check>` when changes are detected.
- `graph` reads the resolved Cargo dependency graph and prints the topological build order (`--json` for tooling).
- `workspace` initializes (`init`), lists (`list`), adds (`add`), and removes (`remove`) workspace members using `toml_edit`, respecting existing member globs such as `crates/*`.
- `ref` adds, removes, and lists inter-crate path dependencies in `Cargo.toml` and rejects changes that would introduce a dependency cycle.
- `db` scaffolds timestamped `.up.sql` / `.down.sql` migrations (`add`) and runs `status`, `migrate`, and `rollback` using `--connection` or `Database:ConnectionString` from `appsettings.json`.
