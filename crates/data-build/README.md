# rustnx-data-build

Compile-time migration discovery for [`rustnx-data`](https://crates.io/crates/rustnx-data). In `build.rs`, it reads a migrations directory, checks for duplicate versions, sorts the migrations, computes checksums, and generates a registry that the application embeds.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust.

## Install

```toml
[build-dependencies]
rustnx-data-build = "0.15"
```

## Example

```rust,ignore
// build.rs
fn main() {
    rustnx_data_build::generate("src/migrations").unwrap();
}
```

```rust,ignore
// src/main.rs: brings the generated `migrations()` into scope.
rustnx_data::include_migrations!();
```

With only the `rustnx` facade as a dependency, add `use rustnx::data as rustnx_data;` before the macro.

## Documentation

- [Migrations and health checks](https://github.com/nxigma/rustnx/blob/main/docs/data.md#migrations--health-checks)
- [API reference](https://docs.rs/rustnx-data-build)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
