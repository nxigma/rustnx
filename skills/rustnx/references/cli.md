# RustNX CLI

Binary: `rustnx` (crate `rustnx-cli`).

Canonical doc: `docs/cli.md`.

The CLI discovers Cargo workspaces with `cargo metadata`, scaffolds projects, manages workspace members and inter-crate path references, and delegates build/test/run/check/watch to Cargo.

## Install

```bash
cargo install --path apps/cli
```

Inside this repository, use `cargo run -p rustnx-cli -- <command>`.

## Scaffolding

```bash
rustnx new console Hello
rustnx new library Domain --path crates/domain
rustnx new webapi OrdersApi --path apps/orders-api
```

Templates: `console`, `library` (`lib`), and `webapi` (`web`). Inside a workspace (including a newly initialized virtual workspace), the new project is registered in `[workspace].members`; outside one, its `Cargo.toml` gets the lean dev profile (see Target Directory).

## Build and Run

```bash
rustnx build
rustnx build --workspace
rustnx build -p rustnx-cli --release
rustnx run
rustnx run -p rustnx-cli -- --help
rustnx test --workspace
rustnx check --workspace --all-targets
rustnx restore
rustnx clean --workspace
```

`restore` maps to `cargo fetch`. Extra arguments are forwarded to Cargo.

## Watch

```bash
rustnx watch run -p orders-api
rustnx watch test --workspace
```

Polls `.rs`, `Cargo.toml`, `Cargo.lock`, and `appsettings*.json` and restarts `cargo <run|test|build|check>` on change.

## Workspace

```bash
rustnx workspace init --members 'crates/*'
rustnx workspace list
rustnx workspace add crates/domain
rustnx workspace remove crates/domain
```

`workspace init` defaults to `apps/*` and `crates/*`, creates both directories, and writes
`Cargo.toml`, `rustnx.toml`, `AGENTS.md`, `.agents/skills/rustnx/SKILL.md`,
`rust-toolchain.toml`, and `.gitignore` without overwriting existing files. Other workspace
commands edit `Cargo.toml` with `toml_edit` and respect existing member globs such as `crates/*`.

## Inter-Crate References

```bash
rustnx ref add domain --project orders-api
rustnx ref list orders-api
rustnx ref remove domain --project orders-api
```

Adds, lists, and removes path dependencies in `Cargo.toml`. Rejects changes that would create a dependency cycle. `ref add` / `ref remove` print the source, target, and manifest path; `ref add` also prints the dependency spec.

## Dependency Graph

```bash
rustnx graph
rustnx graph --json
```

Reads the resolved Cargo graph and prints `Workspace Project Graph: "<name>"`, the topological build order with package kinds, and per-project dependency details.

## Affected Packages

```bash
rustnx affected                    # base: --base, else [affected] base in rustnx.toml, else the remote's default branch
rustnx affected --base origin/main --json
rustnx test --affected
rustnx check --affected --base HEAD~1 --all-targets
```

Changed files (`git diff <base>...HEAD`, plus staged, unstaged, and untracked) map to the innermost package; transitive dependents, including dev-dependents, are added. Root `Cargo.toml`, `Cargo.lock`, `rustnx.toml`, toolchain files, Cargo config, and `[affected] global = [globs]` affect every package; files outside packages affect none. `--affected` conflicts with `-p` / `--workspace` and exits 0 when nothing is affected. CI needs the base in history (`fetch-depth: 0`).

## Crate Boundaries

```toml
# rustnx.toml
[boundaries]
"crates/domain" = ["crates/shared"]          # allowed workspace dependencies (path globs; * does not cross /)

[boundaries."crates/application"]
allow = ["crates/domain", "crates/shared"]
deny-external = ["sqlx", "rustnx-web"]       # direct external crates, name globs

[boundaries.options]
check-dev = true                             # default false
```

```bash
rustnx boundaries          # exit 1 on violations
rustnx boundaries --json
```

Packages matched by no key are unrestricted. A key or glob matching no package and unknown keys are errors. `rustnx ref add` warns when the new reference breaks a rule. As a test:

```rust
#[test]
fn architecture() {
    rustnx_core::boundaries::check_workspace(env!("CARGO_MANIFEST_DIR")).unwrap();
}
```

`check_workspace` also fails when there are no `[boundaries]` rules.

## Target Directory

```bash
rustnx target size                 # per profile, category, and largest packages; --json
rustnx target gc --dry-run         # what would go and the space freed
rustnx target gc --older-than 14d
rustnx target tune                 # asks; --yes to skip
```

- `gc` removes artifacts of packages and versions missing from `Cargo.lock`, artifacts of another `rustc`, and all but the newest incremental session; `--older-than` also removes artifacts not rebuilt within that time (fresh artifacts in use are then rebuilt once). It refuses while Cargo holds the build lock, stops on an unrecognised layout, keeps unknown packages when `target/` is outside the workspace, and runs on Unix only.
- `tune` adds `[profile.dev] debug = "line-tables-only"` and `[profile.dev.package."*"] debug = false` to the root `Cargo.toml`, keeping existing values. `rustnx new` (standalone) and `workspace init` write them already.

## Database Migrations

```bash
rustnx db add create_orders
rustnx db status
rustnx db migrate --dry-run
rustnx db migrate --lock-timeout 30 --statement-timeout 60 --ddl-lock-timeout 5
rustnx db rollback --steps 1
```

- `add` creates timestamped, non-overwriting `<id>.up.sql` / `<id>.down.sql` files.
- `status` reports `[applied]`, `[pending]`, `[checksum mismatch]`, and `[missing]`.
- `migrate` flags: `--dry-run`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`, `--allow-out-of-order`, `--allow-missing-applied`, `--no-verify-checksums`.
- `rollback` accepts `--steps` plus the lock/timeout flags.
- Connection comes from `--connection` or `Database:ConnectionString` in `appsettings.json`.

## Agent Notes

- Prefer `cargo run -p rustnx-cli -- ...` when working in this repository.
- Check `rustnx workspace list` before adding a crate to avoid duplicate members.
- Run `rustnx graph` after changing cross-crate dependencies, and `rustnx boundaries` when `rustnx.toml` has rules.
- Prefer `rustnx test --affected` over `--workspace` for a quick check of a branch.
- Never delete `target/` subdirectories by hand to save space; use `rustnx target gc --dry-run` first.
- `db add` never overwrites files; choose a new name instead of editing timestamps.
