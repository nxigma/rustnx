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

rustnx affected
rustnx affected --base origin/main --json
rustnx test --affected
rustnx check --affected --base HEAD~1 --all-targets
rustnx boundaries
rustnx boundaries --json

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
- `graph` reads the resolved Cargo dependency graph and prints a `Workspace Project Graph: "<name>"` header, the topological build order with package kinds, and per-project dependency/dependent details (`--json` for tooling).
- `affected` lists the packages a change touches and everything that depends on them, with the reason for each (`--json` for CI); `build`, `check`, and `test` accept `--affected` (and `--base <ref>`) to run Cargo with one `-p` per affected package, or nothing when no package is affected. See [Affected packages](#affected-packages).
- `boundaries` checks every workspace dependency against the `[boundaries]` rules in `rustnx.toml` and exits 1 on a violation (`--json` for CI); `ref add` warns when the new reference breaks a rule. See [Crate boundaries](#crate-boundaries).
- `workspace` initializes (`init`), lists (`list`), adds (`add`), and removes (`remove`) workspace members using `toml_edit`, respecting existing member globs such as `crates/*`.
- `workspace init` defaults to `apps/*` and `crates/*` members, creates both directories, and writes `Cargo.toml`, `rustnx.toml`, `AGENTS.md`, `.agents/skills/rustnx/SKILL.md`, `rust-toolchain.toml`, and `.gitignore`. Existing files are not overwritten.
- `ref` adds, removes, and lists inter-crate path dependencies in `Cargo.toml` and rejects changes that would introduce a dependency cycle. `ref add`/`remove` print the source, target, manifest path, and added dependency spec.
- `db` scaffolds non-overwriting timestamped `.up.sql` / `.down.sql` migrations (`add`) and runs `status` (including `[checksum mismatch]` and `[missing]`), `migrate` (`--dry-run`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`, `--allow-out-of-order`, `--allow-missing-applied`, `--no-verify-checksums`), and `rollback` (`--steps`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`) using `--connection` or `Database:ConnectionString` from `appsettings.json`.

## Affected packages

`rustnx affected` compares the current checkout with a git base and reports:

- **Changed files**: commits on this branch since the base (`git diff <base>...HEAD`), plus staged, unstaged, and untracked files.
- **Changed packages**: the package whose directory contains each file (the innermost one for nested packages).
- **Dependents**: every workspace package that depends on a changed package, transitively, including dev-dependencies, because their tests can break.
- **Workspace-wide files**: a change to the root `Cargo.toml`, `Cargo.lock`, `rustnx.toml`, `rust-toolchain(.toml)`, or `.cargo/config(.toml)` affects every package. Files outside all packages (`docs/`, `README.md`) affect nothing.

The base is `--base <ref>`, else `[affected] base` in `rustnx.toml`, else `origin/develop`; a base that is not a commit is an error. In CI, fetch enough history for the base (for example `actions/checkout` with `fetch-depth: 0`).

```toml
# rustnx.toml
[affected]
base = "origin/main"
# Files outside packages that every package reads (include_str!, build scripts, ...)
global = ["shared/**", "proto/*.proto"]
```

```bash
rustnx affected --json   # {"base", "changed_files", "packages": [{"name", "reason": {"kind": "changed" | "global_file" | "depends_on", ...}}]}
rustnx test --affected -- --nocapture
```

Dependencies Cargo does not know about, such as a file read by another crate's build script, are not detected; list those files in `global`.

## Crate boundaries

`[boundaries]` in `rustnx.toml` restricts which workspace packages a package may depend on, and which external crates it must not use (the ArchUnit / NetArchTest rule "the domain must not depend on the ORM"):

```toml
[boundaries]
# List form: the allowed workspace dependencies of packages under crates/domain
"crates/domain" = ["crates/shared"]
"apps/*" = ["crates/*"]

# Table form, adding external crates the package must not depend on directly
[boundaries."crates/application"]
allow = ["crates/domain", "crates/shared"]
deny-external = ["sqlx", "sea-query", "rustnx-web"]

[boundaries.options]
check-dev = true   # also check dev-dependencies (default: false)
```

- Keys and `allow` entries are globs over package directories relative to the workspace root; `*` does not cross `/` (use `**`). `deny-external` entries are globs over crate names.
- A package matched by one or more keys may depend only on workspace packages allowed by those rules; packages matched by no key are unrestricted. Normal and build dependencies are checked; dev-dependencies only with `check-dev = true`. Only direct external dependencies are checked; for bans across the whole dependency tree use `cargo-deny`.
- A key or `allow` glob that matches no package, an unknown key, or a value of the wrong type is an error, so a typo cannot switch a rule off.

Run the same check as a test, so `cargo test` fails on a violation:

```rust
#[test]
fn architecture() {
    rustnx_core::boundaries::check_workspace(env!("CARGO_MANIFEST_DIR")).unwrap();
}
```

`check_workspace` also fails when `rustnx.toml` has no `[boundaries]` table, and its error lists every violation.
