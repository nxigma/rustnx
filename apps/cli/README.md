# rustnx-cli

The `rustnx` command: project templates, Cargo commands across a workspace, file watching, the package graph, changed-package detection for CI, crate boundary checks, and `target/` maintenance.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust.

## Install

```bash
cargo install rustnx-cli
```

## Commands

```bash
rustnx new webapi OrdersApi --path apps/orders-api   # also: console, library
rustnx build --workspace                              # build, run, test, check, clean, restore
rustnx watch run -p orders-api                        # rerun on change
rustnx graph                                          # workspace package graph (--json)
rustnx affected --base origin/main                    # packages changed since a base
rustnx test --affected                                # test only what changed
rustnx boundaries                                     # check allowed crate dependencies
rustnx target size                                    # what fills target/
rustnx target gc --older-than 14d                     # drop stale build artifacts
rustnx target tune                                    # lighter debug builds
```

## Documentation

- [CLI reference](https://github.com/nxigma/rustnx/blob/main/docs/cli.md)
- [API reference](https://docs.rs/rustnx-cli)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
