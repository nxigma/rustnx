# Working on RustNX Itself

Use this reference when the task changes the framework or CLI, not only an application built with it.

## Workspace Layout

| Crate | Path | Depends on |
| --- | --- | --- |
| `rustnx-hosting` | `crates/hosting` | base: DI, config, options, host |
| `rustnx-web` | `crates/web` | hosting |
| `rustnx-auth` | `crates/auth` | hosting, web |
| `rustnx-health-checks` | `crates/health-checks` | hosting, web |
| `rustnx-data` | `crates/data` | hosting, web, health-checks |
| `rustnx-data-build` | `crates/data-build` | build script helper |
| `rustnx-openapi` | `crates/openapi` | hosting, web, optional auth |
| `rustnx-core` | `crates/core` | Cargo workspace graph helpers |
| `rustnx-cli` | `apps/cli` | core, data, hosting |
| `rustnx` | `crates/rustnx` | facade with feature-gated re-exports |

Keep the dependency direction. Do not make `hosting` or `web` depend on higher-level feature crates. The facade stays thin: re-export modules and prelude items, not new logic.

## Toolchain and Style

- Edition 2024; MSRV 1.88 (`rust-version` in the workspace, checked in CI).
- `rust-toolchain.toml` pins `stable` with `rustfmt` and `clippy`.
- Follow surrounding patterns. Prefer small, focused modules and explicit error types.
- Public behavior should be fail-closed: validate configuration/policies at build or startup when possible.
- Feature additions must be additive; do not require a feature to compile existing code.

## Tests

- Unit tests live beside source; integration tests live in `crates/<crate>/tests/`.
- HTTP behavior is tested in-process with `app.handle(Request::builder()...build()).await`, not by binding a real port.
- OpenAPI snapshots use `insta` (`crates/openapi/tests/snapshots`). Update snapshots intentionally and review the diff.
- Data tests use in-memory SQLite; auth tests use `issue_hs256_token`; config tests use memory providers.
- Add a regression test for every bug fix.

Run:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For a focused change, start with `cargo test -p <crate>`. CI runs the three commands above on every push and pull request.

## Public API Contract

- `rustnx-openapi` consumes only public introspection APIs from `rustnx-web` (`endpoints`, `EndpointInfo`, `RouteMetadata`, `register_startup_check`); do not reach into private internals.
- Optional feature integration must compile with the feature off (`cargo check -p <crate> --no-default-features` where applicable).
- Keep the `prelude` exports in sync when adding a type that applications commonly need.
- Document behavior and limits in `docs/` next to the code change.

## Documentation

- `docs/*.md` are canonical. Update the matching page for behavior, API, or limitation changes.
- Update `README.md` for headline feature changes and `CHANGELOG.md` for user-visible changes.
- If you add/remove a docs page or skill reference, update `llms.txt` and `skills/rustnx/SKILL.md`.
- Keep examples in `skills/rustnx/examples/` compiling against the current API.

## Releases

Pull requests target `main`; a release is a tag on `main`. Read `docs/releasing.md` before preparing one: it says when a benchmark or a release candidate is required.

## CLI Changes

- `crates/core` holds workspace discovery and graph logic; `crates/data` holds migration logic; `apps/cli` wires commands.
- Preserve command behavior documented in `docs/cli.md`; add flags and tests together in `apps/cli/tests/cli.rs`.
- Use `toml_edit` for manifest edits and keep existing member globs intact.
- Migration commands must never overwrite existing SQL files.
