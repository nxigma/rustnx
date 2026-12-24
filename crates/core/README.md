# rustnx-core

The library behind the [`rustnx` CLI](https://crates.io/crates/rustnx-cli): Cargo workspace discovery, the dependency graph between workspace packages, changed-package detection (`affected`), crate boundary rules, manifest editing, and project scaffolding.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Applications do not need it; it is for tools built around RustNX workspaces.

## Install

```toml
[dependencies]
rustnx-core = "0.15"
```

## Example

```rust,no_run
use rustnx_core::Workspace;

fn main() -> rustnx_core::Result<()> {
    let workspace = Workspace::discover(".")?;
    for package in workspace.packages() {
        println!("{}", package.name);
    }
    let graph = workspace.graph()?;
    println!("{graph:?}");
    Ok(())
}
```

## Documentation

- [CLI](https://github.com/nxigma/rustnx/blob/main/docs/cli.md)
- [API reference](https://docs.rs/rustnx-core)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
