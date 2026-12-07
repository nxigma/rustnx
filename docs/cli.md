# RustNX CLI

`rustnx` discovers Cargo workspaces with `cargo metadata`, scaffolds Rust projects, manages workspace members and inter-crate references, and delegates build/test/run/check/watch workflows to Cargo.

## Install

```bash
cargo install --path apps/cli
```

The binary is named `rustnx`.

## Commands

```bash
rustnx new console Hello
rustnx new library Domain --path crates/domain
rustnx new webapi OrdersApi --path apps/orders-api

rustnx build
rustnx build --workspace
rustnx build -p rustnx-cli --release

rustnx run
rustnx run -p rustnx-cli -- --help

rustnx test
rustnx test --workspace

rustnx check --workspace --all-targets
rustnx restore
rustnx clean --workspace

rustnx watch run -p orders-api
rustnx watch test --workspace

rustnx graph
rustnx graph --json

rustnx workspace init --members crates/*
rustnx workspace list
rustnx workspace add crates/domain
rustnx workspace remove crates/domain

rustnx ref add domain --project orders-api
rustnx ref list orders-api
rustnx ref remove domain --project orders-api

rustnx db add create_orders
rustnx db status
rustnx db migrate --dry-run
rustnx db migrate --lock-timeout 30 --statement-timeout 60 --ddl-lock-timeout 5
rustnx db rollback --steps 1
```

## Behavior

- `new` supports `console`, `library` (`lib`), and `webapi` (`web`) templates. Inside a workspace (including newly initialized virtual workspaces), it automatically registers the new project in `[workspace].members`.
- `build`, `run`, `test`, `check`, `restore` (`cargo fetch`), and `clean` forward directly to Cargo.
- `watch` polls `.rs`, `Cargo.toml`, `Cargo.lock`, and `appsettings*.json` files and restarts `cargo <run|test|build|check>` when changes are detected.
- `graph` reads the resolved Cargo dependency graph and prints the topological build order (`--json` for tooling).
- `workspace` initializes (`init`), lists (`list`), adds (`add`), and removes (`remove`) workspace members using `toml_edit`, respecting existing member globs such as `crates/*`.
- `ref` adds, removes, and lists inter-crate path dependencies in `Cargo.toml` and rejects changes that would introduce a dependency cycle.
- `db` scaffolds non-overwriting timestamped `.up.sql` / `.down.sql` migrations (`add`) and runs `status` (including `[checksum mismatch]` and `[missing]`), `migrate` (`--dry-run`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`, `--allow-out-of-order`, `--allow-missing-applied`, `--no-verify-checksums`), and `rollback` (`--steps`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`) using `--connection` or `Database:ConnectionString` from `appsettings.json`.
