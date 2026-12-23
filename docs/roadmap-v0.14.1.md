# RustNX v0.14.1 Roadmap — Workspace Tooling: Affected Builds, Boundaries, and `target/` Size

- **Status:** Released in 0.14.1 (2026-12-23)
- **Date:** 2026-12-23
- **Scope:** `rustnx-cli`, `rustnx-core` (additive; no change to the framework crates)
- **Follows:** the [v0.14.0 roadmap](./roadmap-v0.14.0.md); 0.15.0 covers [real-world data and access](./roadmap-v0.15.0.md); model snapshots and generated migrations move to 0.16.0

## Summary

Three workspace features for the CLI, all additive, so they ship as a patch release instead of waiting for 0.15.0:

1. `--affected`: build, check, and test only the packages a change touches, and everything that depends on them.
2. Crate boundary checks: enforce the `[boundaries]` rules that `rustnx new` already writes to `rustnx.toml` but nothing reads yet.
3. `rustnx target`: measure `target/`, remove artifacts no build can use anymore, and apply a dev profile that keeps it small.

## Motivation

- **CI time.** `cargo test --workspace` rebuilds and runs every crate for a one-line change in a leaf crate. The dependency graph (`rustnx-core::DependencyGraph`) already knows the dependents.
- **Layering.** `rustnx.toml` says "Boundary enforcement is planned". Without a check, the intended layering erodes silently.
- **Disk.** One `cargo test --no-run` + `cargo clippy` cycle on this workspace produces 7.2 GB in `target/`. Repeated cycles, `--release` builds, other feature sets, and artifacts of old dependency versions (Cargo never removes them) push it past 20 GB. Measured breakdown of that cycle:

  | Category | Size | Share |
  |---|---|---|
  | Executables (169, mostly test binaries) | 2.73 GiB | 36% |
  | Dependency `.rlib` | 1.88 GiB | 25% |
  | `incremental/` | 1.46 GiB | 19% |
  | `.rmeta` | 0.71 GiB | 9.5% |
  | Proc-macro `.so` | 0.48 GiB | 6.5% |

  Dropping debuginfo for dependencies alone cut the same cycle to 4.1 GB and made clippy 40% faster (applied to this repository in #36).

## Goals

- Every feature works on any Cargo workspace created by `rustnx new` or `rustnx workspace init`, and on plain Cargo workspaces where it can.
- Nothing is deleted or rewritten without `--dry-run` support and a summary; `tune` asks before editing `Cargo.toml`.
- Machine-readable output (`--json`) for CI.

## Non-goals (0.14.1)

- Remote or distributed build caches (use `sccache`).
- Running affected tests at a finer grain than a package (test selection inside a crate).
- Rewriting test layouts automatically (merging `tests/*.rs` into one binary is documented, not automated).
- Tag-based boundary rules (`tags` + constraints in the style of Nx); considered for a later release.
- Module-level architecture rules inside a crate (see D2).

## Design decisions

### D1. Affected packages

`rustnx affected` lists them; `rustnx build`, `check`, and `test` accept `--affected`.

- **Changed files**: `git diff --name-only <base>...HEAD` plus staged, unstaged, and untracked files. The base defaults to `origin/develop`; override with `--base <ref>` or `[affected] base = "..."` in `rustnx.toml`. When the base cannot be resolved the command fails instead of guessing.
- **Files to packages**: the package whose directory is the longest prefix of the path.
- **Global files** make every package affected: the root `Cargo.toml`, `Cargo.lock`, `rustnx.toml`, `rust-toolchain.toml`, and `.cargo/config.toml`, plus any glob in `[affected] global = [...]`. Files outside every package (`docs/`, `README.md`) affect nothing unless listed there.
- **Dependents**: every package that depends on an affected one, transitively, including dev-dependencies (their tests can break).
- **Running**: `rustnx test --affected` runs `cargo test -p a -p b ...` once, so Cargo still schedules the build; with no affected packages it prints that and exits 0.
- `rustnx affected --json` prints `{"base", "changed_files", "packages", "reason"}` per package (changed directly, global file, or dependent of X).

### D2. Boundary rules

`[boundaries]` keeps the format `rustnx new` already writes:

```toml
[boundaries]
"crates/domain" = ["crates/shared"]
"apps/*" = ["crates/*"]
```

- Keys and values are workspace-relative path globs. A package matched by a key may depend only on workspace packages matched by its values; packages matched by no key are unrestricted.
- **External dependencies per layer** (the most common ArchUnit / NetArchTest rule, "the domain must not depend on the ORM") use the table form; the list form above stays valid:

  ```toml
  [boundaries."crates/domain"]
  allow = ["crates/shared"]
  deny-external = ["sqlx", "rustnx-web", "rustnx-data"]
  ```

  `deny-external` names crates.io packages (globs allowed) that the package must not depend on directly. Transitive external dependencies are not checked; bans across the whole dependency tree are `cargo-deny`'s job.
- Normal and build dependencies are checked; dev-dependencies are skipped unless `[boundaries.options] check-dev = true`.
- `rustnx boundaries` exits 1 and lists each violation as `crates/domain -> crates/web (not allowed by "crates/domain")`; `--json` for CI. `rustnx ref add` warns when the new reference breaks a rule.
- Unknown keys, globs that match nothing, and a malformed `rustnx.toml` are errors, so a typo cannot disable a rule.
- **Architecture tests**: `rustnx_core::boundaries::check_workspace(path)` returns the same violations as a `Result`, so the rules can also fail `cargo test` without the CLI:

  ```rust
  #[test]
  fn architecture() {
      rustnx_core::boundaries::check_workspace(env!("CARGO_MANIFEST_DIR")).unwrap();
  }
  ```

  Module-level rules inside a crate (an ArchUnit-style library parsing `use` paths) are out of scope: crates are the unit Rust enforces, visibility covers the rest, and source analysis misses macros, re-exports, and glob imports.

### D3. `rustnx target`

- **`rustnx target size`**: the breakdown above for any workspace (per profile and category, plus the largest packages), with `--json`. It notes when the filesystem compresses files (btrfs), because `du` then over-reports.
- **`rustnx target gc`** removes only what no current build can use: artifacts of packages and versions absent from `Cargo.lock`, artifacts built by a different `rustc` than the active toolchain, and all but the newest `incremental/` session per crate. `--older-than 14d` also removes artifacts not rebuilt in that time. `--dry-run` lists what would go and the space it frees. It refuses to run while another Cargo process holds the build lock.
- **`rustnx target tune`** shows and, after confirmation (`--yes` to skip), writes to the workspace `Cargo.toml`:

  ```toml
  [profile.dev]
  debug = "line-tables-only"

  [profile.dev.package."*"]
  debug = false
  ```

  (`split-debuginfo = "unpacked"`, used in this repository, is left out: it is unstable on Windows MSVC, and the measured saving comes from the dependency setting.) Existing settings are kept and reported. `rustnx new` and `rustnx workspace init` write these settings from the start. The docs also explain merging `tests/*.rs` into one test binary per crate, the largest remaining item.

### D4. Cargo layout

`target/` layout is not a stable Cargo interface (it changed with Cargo's `build-dir`). `gc` identifies artifacts through the `.fingerprint` directory and recognises both the classic `deps/` layout and the `build-dir` layout; an unrecognised layout makes `gc` stop with a message instead of deleting by guess.

## Milestones

### Phase 1 — `--affected` (1–2 days)

`rustnx-core`: changed-file collection (shelling out to `git`), file-to-package mapping, transitive dependents. `rustnx-cli`: `affected`, `--affected` on `build` / `check` / `test`, `--json`.

Acceptance: tests on a temporary git workspace cover a leaf change, a shared crate change (its dependents included), a global file, a docs-only change (nothing affected), and an unresolvable base.

### Phase 2 — Boundaries (2–3 days)

Rule parsing and validation in `rustnx-core`, `deny-external`, `check_workspace` for tests, `rustnx boundaries`, the warning in `rustnx ref add`.

Acceptance: allowed and forbidden edges, denied external crates, unrestricted packages, dev-dependencies on and off, and every configuration error are tested; `check_workspace` fails a `#[test]` with the same messages; the `rustnx.toml` template comment no longer says "planned".

### Phase 3 — `rustnx target` (2–3 days)

`size`, `gc` (with `--dry-run`, `--older-than`, and the lock check), `tune`, and the new templates.

Acceptance: `gc` on a workspace whose dependency was downgraded removes the old version's artifacts and nothing the next build needs (the next `cargo build` is a no-op); `tune` is idempotent and keeps existing settings.

### Phase 4 — Docs and release (1 day)

`docs/cli.md`, the skill reference, CHANGELOG 0.14.1, version bump, all gates.

Total: about 6–9 working days.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| `gc` deletes something a build still needs | Delete only provably unusable artifacts by default; `--dry-run`; stop on unknown layouts; refuse while Cargo holds the lock. A wrong deletion costs a rebuild, never source data. |
| Cargo changes the `target/` layout again | D4: recognise known layouts, refuse otherwise; covered by tests against the active Cargo. |
| `--affected` misses a dependency that Cargo metadata does not show (`include_str!` of a file in another crate, build scripts reading other paths) | Document it; `[affected] global` lists such files. |
| The default base `origin/develop` does not exist in other repositories | Clear error naming `--base` and `[affected] base`; `rustnx new` writes the base explicitly. |
