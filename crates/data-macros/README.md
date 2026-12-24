# rustnx-data-macros

The derive macros of [`rustnx-data`](https://crates.io/crates/rustnx-data): `Entity`, `DbContext`, `FromRow`, and `DbValue`.

Part of [RustNX](https://github.com/nxigma/rustnx), an ASP.NET Core-style backend framework for Rust. Do not depend on this crate directly: `rustnx-data` re-exports every macro (`rustnx_data::Entity`, `rustnx::data::Entity`) and the paths the generated code needs.

```rust,ignore
use rustnx_data::{DbSet, Entity};

#[derive(Debug, Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    #[column(max_length = 16)]
    status: String,
}

#[derive(rustnx_data::DbContext)]
struct ShopDb {
    orders: DbSet<Order>,
}
```

## Documentation

- [Entities](https://github.com/nxigma/rustnx/blob/main/docs/data.md#entities)
- [Application contexts](https://github.com/nxigma/rustnx/blob/main/docs/data.md#application-contexts)
- [Domain types](https://github.com/nxigma/rustnx/blob/main/docs/data.md#domain-types-derivedbvalue--valueconverter)
- [API reference](https://docs.rs/rustnx-data-macros)
- [Changelog](https://github.com/nxigma/rustnx/blob/main/CHANGELOG.md) · [Security policy](https://github.com/nxigma/rustnx/blob/main/SECURITY.md)

## License

MIT
