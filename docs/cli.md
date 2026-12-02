# TSNX CLI (Core)

The first CLI slice is intentionally thin. It discovers Cargo workspaces with
`cargo metadata`, delegates build/test/run/clean to Cargo, and scaffolds new
Rust projects.

## Install

```bash
cargo install --path apps/cli
```

The binary is named `tsnx`.

## Commands

```bash
tsnx new console Hello
tsnx new library Domain --path crates/domain

tsnx build
tsnx build --workspace
tsnx build -p tsnx-cli --release

tsnx run
tsnx run -p tsnx-cli -- --help

tsnx test
tsnx test --workspace

tsnx clean
tsnx clean --workspace

tsnx graph
tsnx graph --json

tsnx workspace list
tsnx workspace add crates/domain
```

## Behavior

- `new` creates a standalone project when there is no enclosing workspace.
  Inside a workspace it registers the new project in `[workspace].members`.
- `build`, `run`, `test`, and `clean` forward to Cargo.
- `graph` reads the resolved Cargo dependency graph and prints a dependency
  order. `--json` is intended for tooling.
- `workspace add` updates the root `Cargo.toml` with `toml_edit` and respects
  existing member globs such as `crates/*`.

## Scope

This is the CLI core only. Framework-aware commands such as `new webapi`,
OpenAPI export, and watch mode are added after the framework crates stabilize.
