# Releasing RustNX

RustNX uses trunk-based development. Pull requests target `main`, and a release is a tag on `main`. All crates share one version and are published together.

## Choosing the Version

| Change since the last release | Version |
| --- | --- |
| Fixes, docs, and compatible CLI or API additions | Patch (`0.16.1`) |
| Breaking changes, or a headline feature | Minor (`0.17.0`) |
| A large change that needs real use before it is final | Release candidate first (`0.17.0-rc.1`) |

The `semver` job in CI only reports breaking changes on pull requests, but must pass on `main`. A pull request with a breaking change therefore also bumps the version.

## When a Benchmark Is Required

| Change since the last release | Before the release |
| --- | --- |
| Leaves the request path alone (docs, CLI, data, OpenAPI generation) | No benchmark; say so, with the reason, in the changelog |
| Touches the request path | Paired A/B of the last release and the candidate |
| Supports a public performance claim | The full benchmark suite |

The request path is the server, routing, `RequestContext`, the middleware pipeline, `rustnx-hosting`, and `rustnx-http`. To see what changed:

```bash
git diff --stat <last-tag>..main -- crates/web crates/hosting crates/http
```

If the request path changed and the A/B has not been run, publish a release candidate instead of a stable version. Run the A/B during the candidate phase.

Run benchmarks on an idle machine, with no builds or tests at the same time, and compare only numbers from the same run. Do not gate on timings from shared CI runners: they vary too much.

## Release Candidates

- There is one pre-release stage, `-rc.N`. There are no alpha, beta, or nightly releases; to try unreleased code, depend on the repository with `git = "https://github.com/nxigma/rustnx"`.
- Cargo selects a pre-release only when it is named: `rustnx = "0.17"` never resolves to `0.17.0-rc.1`, but `rustnx = "0.17.0-rc.1"` does.
- A pre-release means the version is still being tested. A stable release without a benchmark is not a pre-release when the table above does not require one.

## Steps

1. **Prepare.** In a pull request titled `chore(release): prepare vX.Y.Z`:
   - bump the workspace version and the internal dependency versions, then run `cargo update --workspace`;
   - move the `[Unreleased]` entries of `CHANGELOG.md` to a dated section, including the benchmark result or why there is none;
   - for a new minor version, update the install snippets, `README.md`, `SECURITY.md`, `llms.txt`, and `skills/rustnx/SKILL.md`.
2. **Merge** when CI is green, and wait for CI on `main`.
3. **Tag** the merge commit: `git tag -a vX.Y.Z -m "RustNX vX.Y.Z: ..."`, then `git push origin vX.Y.Z`. New workspaces link to the docs at this tag, so do not skip it.
4. **Dry-run** from the tag: `cargo publish --workspace --dry-run --locked`.
5. **Publish** from the tag: `cargo publish --workspace --locked`. A published version cannot be replaced or deleted, only yanked. If publishing stops halfway, publish the remaining crates from the same tag.

## Fixing a Release

Fix the problem on `main` and publish a patch release. Yank a version only when it is broken or unsafe to use. Create a `release/X.Y` branch from the tag only when an older minor version needs a fix that `main` cannot ship.
