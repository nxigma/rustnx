# Data Access (`rustnx::data`)

`rustnx::data` (enable `data-sqlite`, `data-postgres`, or `data-mysql` on `rustnx`) is an EF Core-style data layer built on `sqlx` (`AnyPool`) and `sea-query`: entities and model configuration, application contexts with typed `DbSet` fields, a typed query DSL (the LINQ equivalent), change tracking with partial updates and concurrency tokens, interceptors, global query filters, transactions, and migrations.

A runnable tour of this page: `cargo run -p rustnx-data --example typed_queries`. Design notes and the LINQ mapping: [ADR 0002](decisions/0002-ef-core-style-data-model-and-typed-queries.md).

## Entities

`#[derive(Entity)]` maps a struct to a table and generates a typed column handle per field (`Order::TOTAL_CENTS`), used by queries, configuration, and writes instead of column-name strings.

```rust
use rustnx::data::Entity;

#[derive(Debug, Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer_id: i64,
    #[column(max_length = 16)]
    status: String,
    #[column(name = "total_cents", precision = 18, scale = 2)]
    total: i64,
    #[concurrency_token]
    version: i64,
    deleted_at: Option<i64>,
    #[column(skip)]
    cached_label: String, // not mapped; filled with `Default::default()` when loaded
    #[navigation]
    customer: Option<Customer>, // relation metadata only; loaded queries come in 0.14
}
```

| Attribute | Meaning |
|---|---|
| `#[entity(table = "...")]` | Table name (required). |
| `#[key]` | Primary key. Put it on several fields for a composite key; `Entity::Key` is then a tuple. |
| `#[column(name, max_length, precision, scale)]` | Column name and facets. |
| `#[column(skip)]` | Field is not mapped. |
| `#[concurrency_token]` | Checked by `UPDATE` / `DELETE` against the value that was loaded (EF `[ConcurrencyCheck]`). |
| `#[navigation]` | Relation field (`Option<T>`, `Option<Box<T>>` for self-references, or `Vec<T>`), configured with `has_one` / `has_many`; see [Relations](#relations). |

`Option<T>` fields are nullable columns. Hand-written `impl Entity` (with `columns`, `to_values`, `from_row`) keeps working; use `Column::<E, T>::new("name")` to get typed columns for it.

Column values implement `DbValue`, supporting primitives (`bool`, `i16`, `i32`, `i64`, `f32`, `f64`, `String`, `Vec<u8>`), `Option<T>`, optional native types (`Uuid`, `chrono`, `time`, `Decimal`, `serde_json::Value`, `Json<T>`), and domain types (`#[derive(DbValue)]` or `ValueConverter`). See [Native Database Types](#native-database-types) and [Domain Types](#domain-types-derivedbvalue--valueconverter) below.

## Model Configuration

The EF Core `IEntityTypeConfiguration<T>` equivalent is `EntityTypeConfiguration`:

```rust
use rustnx::data::{DeleteBehavior, EntityTypeBuilder, EntityTypeConfiguration};

impl EntityTypeConfiguration for Order {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder.property(Order::STATUS).has_max_length(32);
        builder.property(Order::TOTAL).has_precision(18, 2);
        builder.has_index((Order::CUSTOMER_ID, Order::STATUS));
        builder
            .has_one(Order::CUSTOMER)
            .with_many(Customer::ORDERS)
            .has_foreign_key(Order::CUSTOMER_ID)
            .on_delete(DeleteBehavior::Restrict);
    }
}
```

`has_unique_index` and `has_key((A, B))` (composite keys) are also available. The model is validated when it is built: duplicate columns or tables, key and index columns that are not mapped, facet mismatches (`max_length` on non-string or `precision`/`scale` on non-numeric providers), and relations with a missing or unknown foreign key return `DataError::InvalidEntity`. Foreign keys and navigations of the wrong entity do not compile. The metadata is for validation and future migration generation (0.15); `#[derive(Entity)]` does not create tables automatically.

## Application Contexts

`#[derive(DbContext)]` turns a struct with `DbSet` fields into an application context (EF Core `class AppDbContext : DbContext`). Every `DbSet` field's entity, with its `EntityTypeConfiguration` if it has one, is added to the model; `OnModelCreating` adds the rest. The model is built once per context type and cached.

```rust
use rustnx::data::{DbSet, ModelBuilder, OnModelCreating};

#[derive(rustnx::data::DbContext)]
struct ShopDb {
    orders: DbSet<Order>,
    customers: DbSet<Customer>,
}

impl OnModelCreating for ShopDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_default_schema("sales");
        model.has_query_filter::<Order>(|_| Ok(Order::DELETED_AT.is_null()));
    }
}
```

The derive adds `ShopDb::new(DbContext)`, `core()` (the underlying `DbContext`: `save_changes`, transactions, `execute_raw`), `pool()`, `set::<E>()`, and `model()`, and implements `DbContextBase`. `OnModelCreating` is optional.

### Registering contexts

```rust
use rustnx::data::{DataServiceCollectionExt, DbContext};
use rustnx::web::{FromServices, Results, WebApplication};

let mut builder = WebApplication::builder();
builder.services().add_db_context::<ShopDb>(|options| {
    options.connection_string = "sqlite://shop.db?mode=rwc".to_string();
});
// Or bind from Configuration ("ShopDatabase"):
// builder.services().add_db_context_from_configuration::<ShopDb>("ShopDatabase");

let mut app = builder.build();
app.map_post("/orders", |FromServices(db): FromServices<ShopDb>| async move {
    db.orders.add(&new_order());
    db.core().save_changes().await.unwrap();
    Results::ok()
})?;
```

Like `AddDbContext<TContext>`, the context type is required:

| Call | Registers | Options type |
|---|---|---|
| `add_db_context::<ShopDb>(...)` | `ContextPool<ShopDb>` (singleton) and `ShopDb` (scoped) | `DbContextOptions<ShopDb>` |
| `add_db_context::<DbContext>(...)` | `DbPool` (singleton) and `DbContext` (scoped) | `DbContextOptions<DbContext>` |
| `add_db_context::<()>(...)` | `DbPool` and `DbContext`, as before 0.12 | `DbContextOptions` |

Each context type has its own options and pool, so one application can use several databases (`add_db_context::<SalesDb>` and `add_db_context::<BillingDb>`). A scoped context is one unit of work and `ChangeTracker` per HTTP request.

`DbContextOptions::default()` uses `max_connections = 10` and `min_connections = 1`; unshared in-memory SQLite always gets a single connection so queries and transactions share the database. `options.query_tracking_behavior` sets the default tracking (below) and `options.add_interceptor(...)` adds a `SaveChangesInterceptor`.

### SQLite pragmas

`options.sqlite` sets `PRAGMA journal_mode`, `synchronous` and `busy_timeout` on every new pool connection. Unset values keep the SQLite/sqlx defaults (`delete`, `full`, 5 s). For a file database written by concurrent requests, WAL with `synchronous = normal` lets readers run alongside a writer:

```rust
use rustnx::data::{SqliteJournalMode, SqliteSynchronous};

builder.services().add_db_context::<ShopDb>(|options| {
    options.connection_string = "sqlite://app.db?mode=rwc".to_string();
    options.sqlite.journal_mode = Some(SqliteJournalMode::Wal);
    options.sqlite.synchronous = Some(SqliteSynchronous::Normal);
    options.sqlite.busy_timeout_ms = Some(5_000);
});
```

From configuration (`add_db_context_from_configuration::<ShopDb>("Database")`):

```json
{
  "Database": {
    "connection_string": "sqlite://app.db?mode=rwc",
    "sqlite": { "journal_mode": "wal", "synchronous": "normal", "busy_timeout_ms": 5000 }
  }
}
```

`journal_mode` persists in the database file; an in-memory database stays in `memory` mode. The `sqlite` options are ignored for PostgreSQL and MySQL.

## Typed Queries

`db.orders.query()` (or `db.set::<Order>().query()`) returns a `DbQuery<Order>`, the `IQueryable<T>` equivalent: it builds SQL and runs nothing until a terminal method (`to_list`, `first_or_default`, `count`, `any`, `stream`). The results are a `Vec` (the `IEnumerable<T>`); materializing is always explicit.

```rust
use rustnx::data::{FromRow, count};

// where / orderby / take
let big: Vec<Order> = db
    .orders
    .query()
    .filter(Order::STATUS.eq("paid").and(Order::TOTAL.ge(1000)))
    .order_by_desc(Order::TOTAL)
    .then_by(Order::ID)
    .take(20)
    .to_list()
    .await?;

// select into a tuple or a #[derive(FromRow)] DTO (fields in select order)
let ids: Vec<(i64, i64)> = db.orders.query().select((Order::ID, Order::TOTAL)).to_list().await?;

#[derive(FromRow)]
struct CustomerRevenue {
    customer_id: i64,
    orders: i64,
    revenue: i64,
}

// group by with aggregates and having
let revenue: Vec<CustomerRevenue> = db
    .orders
    .query()
    .group_by(Order::CUSTOMER_ID)
    .having(count::<Order>().ge(2))
    .select((Order::CUSTOMER_ID, count::<Order>(), Order::TOTAL.sum()))
    .to_list()
    .await?;
```

| LINQ | RustNX |
|---|---|
| `Where(o => o.Total >= 1000 && o.Status == "paid")` | `.filter(Order::TOTAL.ge(1000).and(Order::STATUS.eq("paid")))` |
| `OrderBy` / `OrderByDescending` / `ThenBy` | `.order_by(col)` / `.order_by_desc(col)` / `.then_by(col)` / `.then_by_desc(col)` |
| `Skip(n)` / `Take(n)` | `.skip(n)` / `.take(n)` |
| `Select(o => new { o.Id, o.Total })` | `.select((Order::ID, Order::TOTAL))` |
| `GroupBy(o => o.CustomerId).Select(g => new { g.Key, Sum = g.Sum(o => o.Total) })` | `.group_by(Order::CUSTOMER_ID).select((Order::CUSTOMER_ID, Order::TOTAL.sum()))` |
| `Count()` / `Any()` / `FirstOrDefault()` | `.count()` / `.any()` / `.first_or_default()` |
| `AsAsyncEnumerable()` | `.stream()` |
| `AsNoTracking()` / `IgnoreQueryFilters()` | `.as_no_tracking()` / `.ignore_query_filters()` |
| `ToQueryString()` | `.to_query_string()?` |

- **Filters**: `eq`, `ne`, `gt`, `ge`, `lt`, `le`, `is_null`, `is_not_null`, and for strings `like`, `starts_with`, `ends_with`, `ilike` (PostgreSQL); combine with `.and(...)` / `.or(...)`. The column's entity and value type are checked at compile time: `Customer::NAME` in a `DbQuery<Order>`, or `Order::TOTAL.eq("x")`, does not compile.
- **Case-insensitive search**: `Customer::NAME.ilike("%ann%")` renders `ILIKE` with the pattern as a parameter; `%` and `_` are wildcards, as in `like`. It exists with the `postgres` feature, and queries on SQLite or MySQL fail with `DataError::UnsupportedBackend`: their `LIKE` already ignores case (SQLite for ASCII letters only, MySQL with its default `_ci` collations). A B-tree index does not serve `ILIKE '%ann%'`; on large tables, add a GIN index with `gin_trgm_ops` (extension `pg_trgm`).
- **Aggregates**: `count::<E>()`; `count`, `count_distinct`, `min`, and `max` on any column; `sum` and `avg` on numeric columns; use them in `select`, `having`, and ordering. For `CASE WHEN`, use `case()`. For it and for paged lists of groups, see [Aggregate a Fine-Grain Table on a Paged List](#aggregate-a-fine-grain-table-on-a-paged-list).
- **Streaming**: `.stream()` yields rows as they arrive instead of collecting them; nothing runs until it is polled and dropping it stops the query. Tracked streams attach each entity as it is yielded.
- **Reusable fragments**: write an extension trait on `DbQuery<E>` (the pattern of C# extension methods on `IQueryable<T>`):

  ```rust
  trait OrderQueries {
      fn paid(self) -> Self;
  }
  impl OrderQueries for DbQuery<Order> {
      fn paid(self) -> Self {
          self.filter(Order::STATUS.eq("paid"))
      }
  }
  let paid = db.orders.query().paid().to_list().await?;
  ```

- `try_order_by("column", Order::Asc)` takes a column name, for sort keys chosen at run time; unmapped names fail with `DataError::InvalidEntity`.
- `filter(Order::STATUS.is_in(["paid", "shipped"]))` (LINQ `list.Contains(o.Status)`) and `not_in`; an empty list matches no rows (`not_in`: every row). Negate any predicate with `.not()` or `!`.
- `distinct_on(Price::INSTRUMENT_ID)` (PostgreSQL `SELECT DISTINCT ON`) keeps the first row of each group of equal columns, chosen by the `ORDER BY`: `.distinct_on(Price::INSTRUMENT_ID).order_by_desc(Price::DAY)` returns the latest price per instrument. The distinct columns are put in front of the `ORDER BY` (ascending) unless they already lead it. SQLite and MySQL return `DataError::UnsupportedBackend`; `count`, `any`, and set-based writes refuse it.
- Projections are never tracked.

### Keyset Pagination

`skip(n)` reads and discards `n` rows, so deep pages get slower, and rows inserted meanwhile shift the pages. For large tables, continue after the last row of the previous page instead:

```rust
use rustnx::data::row;

// Newest first; `last` is the last row of the previous page.
let page: Vec<Event> = db
    .events
    .query()
    .filter(row((Event::OCCURRED_AT, Event::ID)).lt((last.occurred_at, last.id)))
    .order_by_desc(Event::OCCURRED_AT)
    .then_by_desc(Event::ID)
    .take(20)
    .to_list()
    .await?;
```

- `row((a, b)).lt((x, y))` renders `(a, b) < (x, y)` on every backend, with the values as parameters. It takes two to six columns and has `lt`, `le`, `gt`, and `ge`; use `gt` for ascending order. Column and value types are checked at compile time.
- List the columns in `ORDER BY` order, and index them in that order. The last one must be unique, and none may be `NULL`.
- Leave the filter out for the first page. There is no jump to page N; use `skip` when the list needs page numbers.
- A row value needs all columns sorted in the same direction. For mixed directions, write the comparison out and choose it per column. The same form can help on MySQL, whose optimizer may not use an index range for row values (check with `EXPLAIN`):

  ```rust
  // occurred_at DESC, id ASC
  Event::OCCURRED_AT
      .le(last.occurred_at)
      .and(Event::OCCURRED_AT.lt(last.occurred_at).or(Event::ID.gt(last.id)))
  ```

### Aggregate a Fine-Grain Table on a Paged List

A read model is often stored at a finer grain than the list shows: one stock row per item and warehouse, listed per item. The page then has to count and limit *items*, not rows. One repository method can serve both shapes (this example is compiled and run by `crates/data/tests/paged_aggregates.rs`):

```rust
use rustnx::data::{DbContext, Entity, FromRow, Result};

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "stock_levels")]
struct StockLevel {
    #[key]
    id: i64,
    item_id: i64,
    warehouse_id: i64,
    available: i64,
    min_stock: i64,
}

/// One list row, for a single warehouse row or for an item summed over its warehouses.
#[derive(Debug, PartialEq, FromRow)]
struct StockRow {
    item_id: i64,
    available: i64,
    min_stock: i64,
}

/// Returns one page and the total number of rows in the whole list.
async fn stock_page(
    db: &DbContext,
    warehouses: Vec<i64>,
    per_item: bool,
    skip: u64,
    take: u64,
) -> Result<(Vec<StockRow>, i64)> {
    let query = db
        .set::<StockLevel>()
        .query()
        .filter(StockLevel::WAREHOUSE_ID.is_in(warehouses));

    if !per_item {
        // Grain level: one row per (item, warehouse).
        let total = query.clone().count().await?;
        let rows = query
            .select((
                StockLevel::ITEM_ID,
                StockLevel::AVAILABLE,
                StockLevel::MIN_STOCK,
            ))
            .order_by(StockLevel::AVAILABLE)
            .then_by(StockLevel::ID)
            .skip(skip)
            .take(take)
            .to_list()
            .await?;
        return Ok((rows, total));
    }

    // Parent level: the total is the number of distinct items ...
    let total = query
        .clone()
        .select(StockLevel::ITEM_ID.count_distinct())
        .first_or_default::<i64>()
        .await?
        .unwrap_or(0);
    // ... and LIMIT/OFFSET apply to the groups, ordered by an aggregate.
    let rows = query
        .group_by(StockLevel::ITEM_ID)
        .select((
            StockLevel::ITEM_ID,
            StockLevel::AVAILABLE.sum(),
            StockLevel::MIN_STOCK.min(),
        ))
        .order_by(StockLevel::AVAILABLE.sum())
        .then_by(StockLevel::ITEM_ID)
        .skip(skip)
        .take(take)
        .to_list()
        .await?;
    Ok((rows, total))
}
```

- **Total:** use `count_distinct()` on the grouping column, without `group_by`. Do not call `.count()` on the grouped query: it counts the rows of the first group, not the groups. `count_distinct()` skips `NULL`, while `GROUP BY` makes a group of them. With several grouping columns or a `having`, count the groups with raw SQL: `SELECT COUNT(*) FROM (SELECT item_id FROM ... GROUP BY item_id HAVING ...) t`; `filter_sql` keeps it on the same filter, but does not add the global query filters.
- **Ordering:** pass the aggregate itself (`.order_by(StockLevel::AVAILABLE.sum())`); there are no column aliases to refer to. End with a unique column, or rows can repeat or go missing between pages.
- **Casts:** none are needed in the typed query. `sum()` is cast back to the integer type of the column (PostgreSQL returns `NUMERIC`, MySQL `DECIMAL`), `avg()` is always an `f64`, and `min()` / `max()` already have the column's type. The sum of an `i32` column is therefore an `i32`, and PostgreSQL reports an error when it does not fit.

**Computed columns.** `case()` builds a `CASE` over aggregates or columns, so a status can be selected, sorted, and filtered (`having`) in the database:

```rust
use rustnx::data::case;

/// Items with the worst stock condition first: 2 is out of stock, 1 is low, 0 is fine.
async fn stock_conditions(db: &DbContext, take: u64) -> Result<Vec<(i64, i64, i32)>> {
    let available = StockLevel::AVAILABLE.sum();
    let condition = case()
        .when(available.clone().le(0), 2)
        .when(available.clone().le_expr(StockLevel::MIN_STOCK.min()), 1)
        .otherwise(0);

    db.set::<StockLevel>()
        .query()
        .group_by(StockLevel::ITEM_ID)
        .select((StockLevel::ITEM_ID, available, condition.clone()))
        .order_by_desc(condition)
        .then_by(StockLevel::ITEM_ID)
        .take(take)
        .to_list()
        .await
}
```

- The first matching branch wins, and `otherwise` is required. All values have one type, the type to select the column as. Use `Some(..)` / `None` for a nullable result, and a `#[derive(DbValue)]` enum for named states.
- `eq_expr`, `ne_expr`, `gt_expr`, `ge_expr`, `lt_expr`, and `le_expr` compare two aggregates. A `NULL` on either side does not match, so the branch is skipped.
- Reuse an expression by cloning it, instead of a column alias. The database gets it once per use.

What still needs [raw SQL](#raw-sql): counting groups with several keys or a `having` (see above), window functions, and arithmetic between columns.

## Relations

Navigations are declared on the entity with `#[navigation]` and configured in the model, from either side (EF Core `HasOne` / `HasMany` / `WithOne` / `WithMany`):

```rust
#[derive(Debug, Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    customer_id: Option<i64>,
    #[navigation]
    customer: Option<Customer>,
    #[navigation]
    items: Vec<OrderItem>,
}

impl EntityTypeConfiguration for Order {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        // many-to-one, from the dependent side: the foreign key is on Order
        builder.has_one(Order::CUSTOMER).with_many(Customer::ORDERS).has_foreign_key(Order::CUSTOMER_ID);
        // one-to-many, from the principal side: the foreign key is on OrderItem
        builder.has_many(Order::ITEMS).has_foreign_key(OrderItem::ORDER_ID);
    }
}

impl EntityTypeConfiguration for OrderItem {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        // a foreign key that references an alternate key
        builder.has_one(OrderItem::PRODUCT).has_foreign_key(OrderItem::PRODUCT_SKU).has_principal_key(Product::SKU);
    }
}
```

- **One-to-one**: `has_one(Profile::CUSTOMER).with_one(Customer::PROFILE).has_foreign_key(Profile::CUSTOMER_ID)`, configured on the side that holds the foreign key.
- **Self-references**: declare the reference as `Option<Box<Employee>>`: `has_one(Employee::MANAGER).with_many(Employee::REPORTS).has_foreign_key(Employee::MANAGER_ID)`.
- **Validation**: the model build fails, naming the relation, when a reference has no foreign key, a column is unknown, or the joined columns have different kinds of types (integers of any width match each other). A navigation to an entity outside the model, or a collection never given a foreign key, fails only when a query uses it.

### Loading related data (`include`)

```rust
let orders = db
    .orders
    .query()
    .include(Order::CUSTOMER)
    .include_with(Order::ITEMS, |items| {
        items
            .filter(OrderItem::QUANTITY.gt(0))
            .order_by(OrderItem::LINE_NO)
            .include(OrderItem::PRODUCT)
    })
    .to_list()
    .await?;
```

Each navigation loads with one extra query, `WHERE <foreign key> IN (...)` over the results' keys (1,000 values per query), like EF Core's `AsSplitQuery`. `include_with` is EF Core's filtered `Include` and `ThenInclude` in one: shape the related query with `filter`, ordering, and nested `include` (`skip`, `take`, and grouping are rejected there, because they would apply to all parents together).

- Included entities follow the root query: tracked when it is tracked (already-tracked entities are left as they are), and filtered by the target's global query filters unless the query calls `ignore_query_filters()`. A tenant filter therefore applies to related rows too.
- A reference whose target is missing or filtered out stays `None`; a shared reference (two orders, one customer) is cloned into each parent.
- `include` applies to `to_list` and `first_or_default`; `stream()` with includes fails, and projections (`select`) do not load navigations.

### Navigations in queries

Navigation expressions work in `filter`, `select`, `having`, and ordering. They become correlated subqueries, which include the target's global query filters; queries without navigations render exactly as before.

```rust
// o.Customer.Name == "alice"
db.orders.query().filter(Order::CUSTOMER.then(Customer::NAME).eq("alice"));
// c.Orders.Any(o => o.Total > 1000), c.Orders.All(...), !c.Orders.Any()
db.customers.query().filter(Customer::ORDERS.any_where(Order::TOTAL.gt(1000)));
db.customers.query().filter(!Customer::ORDERS.any());
// order by c.Orders.Count() descending, and project it
db.customers
    .query()
    .order_by_desc(Customer::ORDERS.count())
    .select((Customer::ID, Customer::ORDERS.count(), Customer::ORDERS.sum(Order::TOTAL)))
    .to_list::<(i64, i64, i64)>()
    .await?;
```

| LINQ | RustNX |
|---|---|
| `Include(o => o.Customer)` | `.include(Order::CUSTOMER)` |
| `Include(o => o.Items.Where(..).OrderBy(..)).ThenInclude(i => i.Product)` | `.include_with(Order::ITEMS, \|q\| q.filter(..).order_by(..).include(OrderItem::PRODUCT))` |
| `o.Customer.Name` | `Order::CUSTOMER.then(Customer::NAME)` |
| `c.Orders.Any()` / `Any(pred)` / `All(pred)` | `Customer::ORDERS.any()` / `.any_where(pred)` / `.all(pred)` |
| `c.Orders.Count()` / `Count(pred)` | `Customer::ORDERS.count()` / `.count_where(pred)` |
| `c.Orders.Sum(o => o.Total)` / `Min` / `Max` / `Average` | `Customer::ORDERS.sum(Order::TOTAL)` / `.min(..)` / `.max(..)` / `.avg(..)` |

- `then` needs a reference navigation and is `NULL` when there is no related row (select it into an `Option`). `sum` is `0` for no rows; `min`, `max`, and `avg` are `NULL`.
- Subqueries are correlated on the foreign key: index foreign key columns. MySQL rejects `execute_update` / `execute_delete` whose navigation predicate reads the table being changed (a self-reference).

## Change Tracking & Writes

- **Unit of work**: `add`, `update`, `remove`, and `remove_by_key` record `Added`, `Modified`, and `Deleted` states in the `ChangeTracker` (`add` then `update` on the same key keeps `Added`, so the `INSERT` uses the updated values). `db.core().save_changes().await?` runs all pending statements in one SQL transaction and rolls back on error.
- **Partial updates**: entities loaded by a tracked query or `find` keep their original values; `UPDATE` writes only the columns that changed (including `NULL` transitions), and an entity with no changes sends no statement. Detached entities passed to `update` write every column.
- **Concurrency tokens**: `UPDATE` and `DELETE` check `#[concurrency_token]` columns against the loaded value (or the value the detached entity carries). A changed or deleted row affects 0 rows and `save_changes` returns `DataError::ConcurrencyConflict`; nothing is saved. Change the token yourself when you edit (for example `order.version += 1`), or bump it with an interceptor.
- **No tracking**: `.as_no_tracking()`, `find_no_tracking(id)`, or `options.query_tracking_behavior = QueryTrackingBehavior::NoTracking` (overridden per query with `.as_tracking()`).
- **Upsert**: `db.orders.upsert(&order).await?` and `upsert_many(&[...])` run one `INSERT ... ON CONFLICT (key) DO UPDATE` (MySQL: `ON DUPLICATE KEY UPDATE`) immediately and return the affected row count.
- **Upsert on a natural key**: `upsert_on` uses a unique index instead of the primary key as the conflict target and reports what happened:

  ```rust
  let outcome = db
      .prices
      .upsert_on((Price::INSTRUMENT_ID, Price::DAY))
      .update((Price::CLOSE, Price::VOLUME)) // optional
      .execute_many(&prices)
      .await?;
  println!("{} new, {} updated", outcome.inserted, outcome.updated);
  ```

  - Without `update`, every column outside the conflict target and the primary key is overwritten, so an existing row keeps its id.
  - When the context has a model, the columns must be the primary key or a `has_unique_index`; otherwise the call fails with `DataError::InvalidEntity` before any statement runs.
  - `updated` counts rows whose key already existed, including rows whose values did not change. Rows with a `NULL` in the conflict target never conflict and count as inserted.
  - PostgreSQL reads the counts from `RETURNING (xmax = 0)`. SQLite and MySQL read the existing keys first, in the same transaction (`SELECT ... FOR UPDATE` on MySQL); a transaction is opened for the call when none is active.
  - MySQL's `ON DUPLICATE KEY UPDATE` has no conflict target: a row that collides with another unique index is updated there, but counted as inserted.
  - Large batches are split into statements of at most 30,000 parameters.
- **Insert, ignoring duplicates**: `db.tags.insert_ignore(&tag).await?` and `insert_ignore_many(&[...])` skip rows that collide with an existing key or unique index (`ON CONFLICT DO NOTHING`; MySQL: `INSERT IGNORE`, which also downgrades other row errors to warnings) and return the number of rows inserted.
- **Set-based writes** (EF `ExecuteUpdate` / `ExecuteDelete`): run one statement for every row the query's filters match, without loading entities, inside the active transaction if one is open:

  ```rust
  let archived = db
      .orders
      .query()
      .filter(Order::TOTAL.lt(1000))
      .execute_update(|s| {
          s.set(Order::STATUS, "archived");
      })
      .await?;
  let purged = db.orders.query().filter(Order::DELETED_AT.is_not_null()).execute_delete().await?;
  ```

  They do not update tracked entities, and they fail on queries with `skip`, `take`, `group_by`, or `having`.

## Interceptors

A `SaveChangesInterceptor` (EF Core `SaveChangesInterceptor`) runs around `save_changes` and around every write command: the statements of `save_changes`, `upsert`, `execute_update`, and `execute_delete`. Add it with `options.add_interceptor(...)` when registering a context, or `DbContext::with_interceptor(...)`; interceptors run in the order they were added.

```rust
use rustnx::data::{EntityState, InterceptorFuture, SaveChangesEvent, SaveChangesInterceptor};

struct Audit;

impl SaveChangesInterceptor for Audit {
    fn before_save<'a>(&'a self, event: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
        Box::pin(async move {
            let now = unix_now();
            event.for_each_entry(|entry| {
                if entry.state() == EntityState::Deleted && entry.has_column("deleted_at") {
                    entry.set_state(EntityState::Modified)?; // soft delete
                    entry.set("deleted_at", now)?;
                    return Ok(());
                }
                if entry.state() == EntityState::Added && entry.has_column("created_at") {
                    entry.set("created_at", now)?;
                }
                if entry.has_column("updated_at") {
                    entry.set("updated_at", now)?;
                }
                Ok(())
            })
        })
    }
}
```

| Hook | Runs | An error |
|---|---|---|
| `before_save(event)` | before any statement; `event.changes()` lists the pending entities, `for_each_entry` edits them | cancels the save |
| `before_command(command)` | before each statement; `command.sql`, `table`, `kind` (`CommandKind`) | rolls the save back (or the command is not sent) |
| `after_command(command, rows)` | after each statement | rolls the save back |
| `after_save(event, rows)` | after the commit | is returned, but the changes are committed |

`for_each_entry` gives an `EntityEntryMut` per pending entity: `table`, `state`, `key`, `is::<E>()`, `has_column`, `current_value`, `set("column", value)`, the typed `set_column(Order::UPDATED_AT, value)`, and `set_state` (only `Deleted` → `Modified` for soft deletes, and `Modified` → `Deleted`). Key columns, unmapped columns, and entities removed with `remove_by_key` (which carry no values) are rejected. Values set here are saved and tracked, but the entity structs you hold are copies and do not change; reload the entity to read them.

## Global Query Filters

`has_query_filter` (EF Core `HasQueryFilter`) adds a condition to every query of an entity: `to_list`, `find`, `count`, `any`, `first_or_default`, `stream`, projections, `to_query_string`, `execute_update`, and `execute_delete`. Several filters on one entity are combined with `AND`; `.ignore_query_filters()` skips them for one query.

```rust
use rustnx::data::{ModelBuilder, OnModelCreating};

#[derive(Clone)]
struct TenantId(String);

impl OnModelCreating for ShopDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        // Soft delete
        model.has_query_filter::<Order>(|_| Ok(Order::DELETED_AT.is_null()));
        // Multi-tenancy: reads a value set on the context for the current request
        model.has_query_filter::<Order>(|f| Ok(Order::TENANT.eq(f.require::<TenantId>()?.0.clone())));
    }
}

// Once per request, for example in middleware or the endpoint:
db.core().set_filter_value(TenantId(claims.tenant_id.clone()));
```

The filters are part of the cached model; the values they read are per context. `FilterContext::get::<T>()` returns `Option<&T>`, and `require::<T>()` fails the query with `DataError::InvalidEntity` when the value was never set, so a missing tenant returns an error instead of every tenant's rows. `set_filter_value` is shared by every handle of the context and copied into `unit_of_work_new`. A filter for an entity outside the model fails the model build.

## Explicit Transactions, Savepoints & Nested Unit of Work

- **EF Core-style explicit transaction (`DbTransaction`)**: Call `let tx = db.begin_transaction().await?;` to share a single SQL transaction across `DbSet` queries, `execute_raw()`, and multiple `save_changes()` calls. Use `tx.create_savepoint("sp")`, `tx.rollback_to_savepoint("sp")`, `tx.release_savepoint("sp")`, and `tx.commit().await?`. Automatic savepoints wrap each `save_changes()` inside an open transaction (`auto_savepoints_enabled`, default `true`).
- **Nested Unit of Work (`unit_of_work`)**: `db.unit_of_work(|uow| async move { ... }).await?` opens a transaction on the outer scope, automatically creates a SQL `SAVEPOINT` + `ChangeTracker` checkpoint on nested calls, flushes `save_changes()` on `Ok`, and rolls back only the failing inner scope (plus restores `ChangeTracker`) on `Err`.
- **Isolated transaction (`unit_of_work_new`)**: `db.unit_of_work_new(|isolated_db| async move { ... }).await?` runs work inside a fresh `DbContext` and independent transaction (`RequiresNew`) so audit/side-effect writes can commit even if an outer `unit_of_work` rolls back.
- **Sequential usage & error handling**: A single `DbContext` instance is intended for sequential operations — do not run concurrent nested `unit_of_work` calls (for example via `tokio::join!`) on the same `&DbContext`; use `unit_of_work_new()` when isolated/concurrent scopes are needed. For non-critical inner scopes, handle or log errors explicitly (e.g. `if let Err(err) = ...`) rather than silently discarding them with `let _ =`; if an internal savepoint rollback fails, the active transaction is marked poisoned and cannot commit.

### Row locks

Inside a transaction, `for_update()` (`SELECT ... FOR UPDATE`) and `for_share()` lock the selected rows until it ends; add `skip_locked()` to skip rows other transactions hold (work queues) or `no_wait()` to fail at once instead of waiting:

```rust
let tx = db.core().begin_transaction().await?;
let job = db
    .jobs
    .query()
    .filter(Job::STATUS.eq("queued"))
    .order_by(Job::ID)
    .for_update()
    .skip_locked()
    .first_or_default()
    .await?;
// ... process, save_changes, then
tx.commit().await?;
```

PostgreSQL and MySQL only: SQLite has no row locks (its transactions lock the database) and fails the query. Locks cannot be combined with `include`, whose rows load in separate, unlocked queries.

## Migrations & Health Checks

- **Code-first**: Implement `Migration` (`id`, `up`, `down`, optional `transactional()` / `defer_foreign_keys()`) using `SchemaManager` (`create_table`, `drop_table`, `execute`, `defer_foreign_keys`), and run `Migrator::new(pool, migrations).migrate().await?` (tracked in `__rustnx_migrations`). Each `migrate()` / `rollback_last()` step applies DDL and updates `__rustnx_migrations` (`checksum`, `applied_at`, `execution_ms`) atomically in a single transaction while holding a database-level migration lock (PostgreSQL advisory lock, MySQL per-database `GET_LOCK`, or SQLite `BEGIN IMMEDIATE`, configurable via `Migrator::with_lock_timeout` and `Migrator::with_lock_key`). Use `with_statement_timeout` and `with_ddl_lock_timeout` so slow DDL fails fast instead of queueing production traffic. Override `transactional() -> false` (or place `-- rustnx:no-transaction` at the top of a `.sql` migration) for non-transactional operations like PostgreSQL `CREATE INDEX CONCURRENTLY` or `VACUUM`. On SQLite, toggling `PRAGMA foreign_keys` inside a `BEGIN IMMEDIATE` transaction is ignored by SQLite — override `defer_foreign_keys() -> true` (or `-- rustnx:defer-foreign-keys`) to execute `PRAGMA defer_foreign_keys = ON` within the migration transaction. Duplicate/invalid IDs, tampered checksums (`with_verify_checksums`), missing applied migrations (`with_allow_missing_applied`), out-of-order pending migrations (`with_allow_out_of_order`), and orphaned `.down.sql` files are rejected fail-closed by default.
- **Several modules, one database**: modules can share `__rustnx_migrations`, each with a `Migrator` that registers only its own migrations and sets `with_allow_missing_applied(true)`. IDs are the primary key of the shared table, so they must be unique across modules: prefix them (`billing_20261230_001_invoices`). A reused ID counts as already applied and its migration never runs (or fails the checksum check, when both have a checksum). `rollback_last()` then rolls back the module's own latest migration and leaves the records of other modules alone; it returns `None` when the module has nothing applied. "Latest" is the highest ID, not the latest `applied_at`. Migrations you deleted from the code are skipped the same way, so enable the option only for a shared history. Without it, `rollback_last()` fails when the latest record is not registered.
- **Compile-time discovery (`rustnx-data-build`)**: Call `rustnx_data_build::generate("src/migrations").unwrap();` in `build.rs` to validate duplicate versions, sort, compute checksums, and emit `OUT_DIR/migration_registry.rs` (`#[path = "..."]` modules, `MIGRATION_METADATA`, and `migrations()`), then include it with `rustnx::data::include_migrations!()` (bringing `use rustnx::data as rustnx_data;` into scope when depending only on `rustnx`).
- **SQL-file & CLI**: Load `<id>.up.sql` / `<id>.down.sql` pairs via `Migrator::from_dir(pool, "migrations")?` (or inspect/dry-run via `status_detailed()` and `plan_migrate()`, with structured `tracing` migration logs), or manage them from the terminal with `rustnx db add <name>` (fails rather than overwriting existing files), `rustnx db status` (reporting `[applied]`, `[pending]`, `[checksum mismatch]`, and `[missing]`), `rustnx db migrate` (`--dry-run`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`, `--allow-out-of-order`, `--allow-missing-applied`, `--no-verify-checksums`), and `rustnx db rollback` (`--steps`, `--lock-timeout`, `--statement-timeout`, `--ddl-lock-timeout`, `--lock-key`).
- Register `DatabaseHealthCheck::new(pool)` with `rustnx::health_checks` for `SELECT 1` readiness probes (raw database error messages are logged via `tracing::warn!` and hidden from public health payloads unless `.with_error_details(true)` is enabled).


## Native Database Types

`rustnx-data` dispatches directly to `sqlx::SqlitePool`, `PgPool`, and `MySqlPool` (configured via the existing `sqlite`, `postgres`, and `mysql` features). Native column types are gated behind optional features (also exposed on `rustnx` as `data-<feature>`):

| Feature | Crate | Rust types |
|---|---|---|
| `uuid` | `uuid` 1 | `Uuid` |
| `chrono` | `chrono` 0.4 | `DateTime<Utc>`, `NaiveDateTime`, `NaiveDate`, `NaiveTime` |
| `time` | `time` 0.3 | `OffsetDateTime`, `PrimitiveDateTime`, `Date`, `Time` |
| `decimal` | `rust_decimal` 1 | `Decimal` |
| `json` | `serde_json` 1 | `serde_json::Value`, `Json<T>` |

Backend store type mapping:

| Rust | PostgreSQL | MySQL | SQLite |
|---|---|---|---|
| `bool` | `BOOLEAN` | `TINYINT(1)` / `BOOL` | `INTEGER` (0/1) |
| `Uuid` | `UUID` | `BINARY(16)` | `BLOB` |
| `DateTime<Utc>` / `OffsetDateTime` | `TIMESTAMPTZ` | `DATETIME(6)` | `TEXT` (RFC 3339) |
| `Decimal` | `NUMERIC(p, s)` | `DECIMAL(p, s)` | `TEXT` |
| `Json<T>` / `serde_json::Value` | `JSONB` | `JSON` | `TEXT` |

Run the native types tour (uses `DATABASE_URL_POSTGRES` when set, otherwise in-memory SQLite):

```bash
cargo run -p rustnx-data --all-features --example native_types
```

## Domain Types (`#[derive(DbValue)]` & `ValueConverter`)

- **Owned newtypes & unit enums** derive `DbValue`:

  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, DbValue)]
  struct OrderId(i64);

  #[derive(Debug, Clone, Copy, PartialEq, Eq, DbValue)]
  #[db_value(rename_all = "snake_case")]
  enum OrderStatus {
      New,
      InReview,
      #[db_value(rename = "paid_full")]
      Paid,
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq, DbValue)]
  #[db_value(repr = i32)]
  enum Priority {
      Low = 1,
      High = 2,
  }
  ```

- **External types** implement `ValueConverter` and attach with `#[column(converter = ...)]`:

  ```rust
  struct EndpointAsText;
  impl ValueConverter for EndpointAsText {
      type Model = Endpoint;
      type Provider = String;
      fn to_provider(model: &Endpoint) -> String { format!("{}:{}", model.host, model.port) }
      fn from_provider(raw: String) -> Result<Endpoint> { /* ... */ }
  }

  #[derive(Clone, Entity)]
  #[entity(table = "webhooks")]
  struct Webhook {
      #[key]
      id: OrderId,
      #[column(converter = EndpointAsText, max_length = 128)]
      target: Endpoint,
  }
  ```

  `Webhook::TARGET` has type `Column<Webhook, Converted<EndpointAsText>>`, and queries still accept `Endpoint` directly (`Webhook::TARGET.eq(endpoint)`). Model validation rejects facets that do not match the provider's store type (e.g. `max_length` on a non-string provider or `precision`/`scale` on a non-numeric provider).

## Custom Column Types (PostGIS and Other Extension Types)

For a database type RustNX does not know, implement `CustomColumnType`. It then works like a built-in type in entities, filters, projections, and writes. This PostGIS point is a full entity field, not a read model:

```rust
use rustnx::data::{ColumnRef, CustomColumnType, DbBackend, DbRow, Result, Value};

/// A geometry as EWKB, the bytes PostGIS sends for `geometry` values.
#[derive(Debug, Clone, PartialEq)]
pub struct Geometry(pub Vec<u8>);

impl CustomColumnType for Geometry {
    fn store_type(backend: DbBackend) -> Option<&'static str> {
        (backend == DbBackend::Postgres).then_some("geometry(Point, 4326)")
    }
    fn encode(&self) -> Value {
        Value::Bytes(Some(Box::new(self.0.clone())))
    }
    fn decode(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        row.raw_bytes(column).map(Geometry)
    }
    fn parameter_cast(_: DbBackend) -> Option<&'static str> {
        Some("geometry")
    }
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "places")]
pub struct Place {
    #[key]
    pub id: i64,
    pub name: String,
    pub location: Geometry,
    pub area: Option<Geometry>,
}

db.places.add(&Place { id: 1, name: "Monas".into(), location: Geometry(ewkb.clone()), area: None });
db.core().save_changes().await?;
let here = db.places.query().filter(Place::LOCATION.eq(Geometry(ewkb))).to_list().await?;
```

- **Store type.** `store_type(backend)` is recorded on the column (`ColumnType::Custom`, with `store_type(backend)` on the metadata) for schema generation.
- **Unsupported backends.** A context whose model uses the type on a backend where `store_type` returns `None` fails to build with `DataError::UnsupportedBackend`. A geometry entity on SQLite fails when the context is created, not on the first query.
- **Reading.** `DbRow::raw_bytes(column)` reads a column's bytes without checking its SQL type. sqlx rejects types it does not know, such as `geometry`, and PostGIS sends those as EWKB. Known types read with `row.get` / `row.get_at`.
- **Writing.** `encode` gives the bound value. PostGIS reads `bytea` parameters into `geometry` columns, so inserts and updates need no SQL wrapping.
- **Filters.** `parameter_cast(backend)` casts filter values (`eq`, `ne`, comparisons, `is_in`) when the database cannot infer the type. PostgreSQL finds `geometry = bytea` ambiguous, so filters render `location = CAST($1 AS geometry)`.
- **Limitations.**
  - Do not use custom types as keys or concurrency tokens: the change tracker compares those without the cast.
  - For spatial functions (`ST_DWithin`, `ST_Distance`), use raw SQL or a `sea_query` expression.
- **`NULL`.** `null_value()` (default `Value::Bytes(None)`) is the typed `NULL` bound for `Option<T>` fields.
## Raw SQL

For queries the fluent API cannot express (window functions, CTEs, vendor syntax), write SQL and keep the model's row mapping, the active transaction, and the same typed filters. Placeholders follow the backend: `$1, $2, ...` on PostgreSQL, `?` on SQLite and MySQL.

```rust
// Rows mapped to an entity with the model's mapping (column names, converters, NULLs).
let recent: Vec<Price> = db
    .core()
    .sql_query::<Price>("SELECT * FROM prices WHERE day >= $1 ORDER BY id")
    .bind(day)
    .to_list()
    .await?;

// Rows mapped by position to a tuple or a #[derive(FromRow)] type.
let totals: Vec<(String, i64)> = db
    .core()
    .sql_query_as::<(String, i64)>("SELECT instrument, SUM(volume) FROM prices GROUP BY instrument")
    .to_list()
    .await?;

// A statement with bound values; returns the affected rows.
let n = db.core().sql_execute("UPDATE prices SET note = $1 WHERE day < $2").bind("old").bind(day).execute().await?;
```

- **Mapping:** `sql_query::<E>` decodes columns by name: select every mapped column (`SELECT *` or a list). Extra columns are ignored, and a missing one fails with `DataError::Database` naming it. `sql_query_as::<T>` decodes by position.
- **Binding:** `bind(value)` takes anything `sea_query::Value` converts from. `bind_value(&domain_value)` takes a `DbValue`, including types with a `ValueConverter`. `bind_all(values)` binds a list in order.
- **Injection:** pass values with `bind`, `bind_value`, and `bind_all`, never by formatting them into the SQL text. `filter_sql` fragments contain only placeholders and column names from the model, so appending one is safe; anything else spliced into the SQL string must not come from input.
- **Transactions:** raw queries and commands run inside the transaction opened with `begin_transaction`, if one is open.
- **What does not apply:** global query filters and change tracking. Command interceptors see `sql_execute` as `CommandKind::Sql`.

**One filter for both paths.** `filter_sql` renders a typed filter to a SQL condition and its parameters, so the filter written for `query().filter(...)` also serves raw SQL:

```rust
let filter = Price::DAY.ge(day).and(Price::INSTRUMENT_ID.is_in(ids));
let page = db.prices.query().filter(filter.clone()).to_list().await?;

let fragment = db.prices.filter_sql(filter, 2)?; // PostgreSQL placeholders start at $2
let latest: Vec<Price> = db
    .core()
    .sql_query::<Price>(format!(
        "SELECT * FROM (SELECT p.*, row_number() OVER (PARTITION BY instrument_id ORDER BY day DESC) AS rn \
         FROM prices p WHERE p.close > $1 AND ({})) t WHERE rn = 1",
        fragment.sql
    ))
    .bind(0)
    .bind_all(fragment.params)
    .to_list()
    .await?;
```

- **Placeholders:** values are always parameters and are never inlined. On SQLite and MySQL the placeholders are `?`, so bind in the order they appear in the SQL.
- **Columns:** they render unqualified (`"day"`), so the fragment works with `FROM prices` and `FROM prices p` alike.
- **Navigations:** navigation filters render as correlated subqueries that name the table. Use them with `FROM prices`, without an alias.
- **Global filters:** the model's global query filters are not added.

## Raw `sqlx` Access

`db.core().postgres()`, `mysql()`, and `sqlite()` return the sqlx pool, or `DataError::UnsupportedBackend` on another backend. Statements sent through the pool do not join a transaction opened with `begin_transaction`; use `sql_query` / `sql_execute` inside one.

The `Option`-returning accessors on `DbPool` and `DbRow` remain:

```rust
if let Some(pg) = pool.as_postgres() {
    // &sqlx::PgPool
}
if let Some(sqlite) = pool.as_sqlite() {
    // &sqlx::SqlitePool
}
if let Some(mysql) = pool.as_mysql() {
    // &sqlx::MySqlPool
}
```

## Migrating from 0.13

1. **`#[non_exhaustive]` metadata and enums:** `ColumnMetadata`, `EntityMetadata`, `KeyMetadata`, `IndexMetadata`, `RelationMetadata`, `PropertyConfig`, and `PendingChange` can no longer be built with struct literals outside `rustnx-data`; use `ColumnMetadata::new(..).with_nullable(..)`, `EntityMetadata::new(table, columns, KeyMetadata::new(keys))`, `IndexMetadata::new`, `RelationMetadata::new`, or `PropertyConfig::default()`. A `match` on `DataError`, `CommandKind`, `RelationKind`, `DeleteBehavior`, `ColumnType`, or `DbBackend` needs a `_ =>` arm. `#[derive(Entity)]` updates automatically.
2. **`order_by` / `then_by` take `impl OrderKey<E>`:** calls with a column compile unchanged; only an explicit `order_by::<T>(..)` turbofish needs removing.
3. **Relations:** a `has_one` reference without a foreign key is now allowed when its inverse supplies one (one-to-one); relation errors are reported by the model build instead of the entity build, with the same messages.
4. **`ColumnExpr::into_simple_expr` / `AggregateExpr::into_simple_expr`** panic for navigation expressions, which only resolve inside a query.

## Migrating from 0.12

1. **Hand-written `Entity::from_row`:** change `fn from_row(row: &sqlx::any::AnyRow) -> Result<Self>` to `fn from_row(row: &rustnx_data::DbRow) -> Result<Self>`. `#[derive(Entity)]` and `#[derive(FromRow)]` update automatically.
2. **`DbPool::inner()` removed:** `sqlx::AnyPool` is replaced by driver-specific pools. Replace `pool.inner()` with `pool.as_sqlite()`, `pool.as_postgres()`, or `pool.as_mysql()`.
3. **`Column<E, T>` requires `T: DbValue`:** custom column types must derive `DbValue` or use `#[column(converter = ...)]`.
4. **Native types:** enable `uuid`, `chrono`, `time`, `decimal`, or `json` on `rustnx-data` (or `data-uuid`, `data-chrono`, `data-time`, `data-decimal`, `data-json` on `rustnx`).
