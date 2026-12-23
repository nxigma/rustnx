# RustNX v0.14.0 Roadmap — Relations in Queries

- **Status:** Implemented on `feat/relations`; release (version bump, publish) pending
- **Date:** 2026-12-23
- **Scope:** `rustnx-data`, `rustnx-data-macros` (data-only)
- **Design:** [ADR 0002](./decisions/0002-ef-core-style-data-model-and-typed-queries.md); follows the [v0.13.0 roadmap](./roadmap-v0.13.0.md)

## Summary

Since 0.12, `#[navigation]` fields and `has_one(..).with_many(..).has_foreign_key(..)` are recorded in the model, but queries never use them: navigation fields always load empty. 0.14.0 makes relations usable: eager loading with `include` and filtered `include_with` (EF Core `Include` with split queries), navigations inside filters and projections, aggregates and `any` over collections, and complete relation configuration. It also does the stability work that lets 0.15.0 ship without breaking changes.

## Goals

- Load related entities with a fixed number of queries per navigation, never one query per row.
- Apply global query filters to everything a query reads, including related entities and subqueries, so a tenant filter cannot be bypassed through a relation.
- Keep queries without navigations generating the same SQL as 0.13.
- Report relation configuration mistakes when the model is built.
- Make public metadata types and enums `#[non_exhaustive]` and check semver in CI, so 0.15.0 can be additive.

## Non-goals (0.14.0)

- Single-query `include` through JOINs (Cartesian explosion on collections); split queries only.
- Lazy loading or loading proxies.
- Saving object graphs: `order.items.push(item)` followed by `save_changes()` does not insert `item`; children are added through their own `DbSet`.
- Many-to-many without a join entity (model it as two one-to-many relations).
- Composite foreign keys.
- Model snapshots and generated migrations (0.15.0).

## Design decisions

### D1. Navigation handles carry a typed setter

`#[derive(Entity)]` generates `Order::ITEMS: Navigation<Order, OrderItem>` with a function pointer that stores loaded entities in the field (`fn(&mut Order, Vec<OrderItem>)`; a reference navigation keeps the first). Loading needs no `Any` or reflection. `Navigation::new` keeps working for hand-written entities; including a navigation without a setter fails with a clear error.

### D2. Split queries, chunked

`include` runs the root query, collects the join values, and loads each navigation with one `WHERE <column> IN (...)` query per chunk of 1,000 values, then assigns the results. Results are matched on normalized key values (an `INTEGER` foreign key matches a `BIGINT` key). A reference shared by several parents is cloned into each.

### D3. Nested and filtered includes use the child query

There is no `then_include`. `include_with` hands the navigation's own `DbQuery<T>` to a closure, which can filter, order, and include further:

```rust
db.orders.query()
    .include(Order::CUSTOMER)
    .include_with(Order::ITEMS, |items| {
        items.filter(OrderItem::QUANTITY.gt(0))
            .order_by(OrderItem::LINE_NO)
            .include(OrderItem::PRODUCT)
    })
    .to_list()
    .await?;
```

A `then_include` chain would need a second type parameter on `DbQuery` (the last included type), which would break extension traits written for `DbQuery<Order>`. The closure covers EF Core's `ThenInclude` and filtered `Include` with one concept. `skip` / `take` (per-parent limits) and grouping are rejected inside `include_with`.

### D4. Included entities follow the root query

Tracking and `ignore_query_filters()` are taken from the root query when it runs; global query filters of the included entity apply. Tracked queries attach included entities as `Unchanged` and leave entities that are already tracked (and possibly modified) alone. `stream()` with includes fails instead of silently skipping them.

### D5. Relations are resolved when the model is built

The model pairs each navigation with its inverse and stores the join (`owner column = target column`):

- a reference with a foreign key on its own entity (`Order.customer` via `orders.customer_id`) joins to the target's principal key;
- a collection (`Customer.orders`) or a reference without a foreign key (the principal side of a one-to-one) joins its principal key to the foreign key on the target, configured on either side.

New configuration: `has_many(Customer::ORDERS).with_one(Order::CUSTOMER).has_foreign_key(Order::CUSTOMER_ID)` from the principal side, `with_one` for one-to-one, and `has_principal_key` for alternate keys. A relation whose join cannot be resolved, or whose foreign key and principal key types differ in kind (integer vs text), fails the build. A navigation to an entity outside the model fails only when it is used.

### D6. Navigation expressions are correlated subqueries

`Order::CUSTOMER.then(Customer::NAME)` (a value of type `Option<String>`), `Customer::ORDERS.count()`, `.sum(..)`, `.min(..)`, `.max(..)`, `.avg(..)`, `.count_where(pred)`, `.any()`, `.any_where(pred)`, and `.all(pred)` render as correlated subqueries (`(SELECT ...)`, `EXISTS (...)`) on an aliased table, resolved against the model when the query runs. They work in `filter`, `select`, `having`, and ordering, and include the target's global query filters. Subqueries keep the root query unaliased and unchanged, so queries without navigations render exactly as in 0.13; JOIN rewriting is left for a later optimization.

### D7. `is_in` / `not_in`

`Order::STATUS.is_in(["paid", "shipped"])` (LINQ `Contains`), also used by `include`. An empty list renders as a false predicate instead of invalid SQL.

### D8. Stability

`#[non_exhaustive]` on `ColumnMetadata`, `EntityMetadata`, `KeyMetadata`, `IndexMetadata`, `RelationMetadata`, `PropertyConfig`, `PendingChange`, `DataError`, `CommandKind`, `RelationKind`, `DeleteBehavior`, `ColumnType`, and `DbBackend`, with constructors for code that builds metadata by hand (the derives use them). New methods on public traits get default bodies. CI runs `cargo-semver-checks` against the last release.

### D9. `insert_ignore`

`db.tags.insert_ignore(&tag)` / `insert_ignore_many(&[..])` insert rows and skip those that collide with an existing key (`ON CONFLICT DO NOTHING` on SQLite and PostgreSQL, `INSERT IGNORE` on MySQL), returning the number of rows inserted. Like `upsert`, it runs immediately and does not touch the change tracker.

### D10. Row locks

`DbQuery::for_update()` and `for_share()`, refined with `skip_locked()` or `no_wait()`, render `FOR UPDATE` / `FOR SHARE` (`LOCK IN SHARE MODE` is not used; MySQL 8 accepts `FOR SHARE`). Locks only make sense inside a transaction and are documented that way. SQLite has no row locks, so a locking query fails there with a clear error instead of silently running unlocked. Locks are rejected together with `include` (included rows are loaded by separate, unlocked queries).

## Milestones

### Phase 1 — Relation configuration and resolution (2–3 days)

`has_many`, `with_one`, `has_principal_key`; relation resolution and validation (D5); `is_in` / `not_in` (D7); typed setters in the derive (D1).

Acceptance: one-to-many from either side, one-to-one, alternate keys, and self-references resolve; misconfigurations fail the build with the relation named; SQL snapshots for `is_in`.

### Phase 2 — `include` (3–4 days)

`include` for references and collections on `to_list` and `first_or_default`, chunking, value normalization, tracking, global filters (D2, D4).

Acceptance: the number of queries is 1 + one per navigation (per chunk); shared references, missing targets, `NULL` foreign keys, tenant filters on included entities, and tracking behave as specified on SQLite, PostgreSQL, and MySQL.

### Phase 3 — `include_with` (1–2 days)

Filtered, ordered, and nested includes through the child query (D3).

Acceptance: three-level includes load correctly; filters and ordering apply per parent; `skip` / `take` inside `include_with` are rejected.

### Phase 4 — Navigation expressions (4–5 days)

`then`, collection aggregates, `any` / `all` in filters, projections, `having`, and ordering (D6).

Acceptance: SQL snapshots per backend; results match the equivalent hand-written SQL; global filters apply inside subqueries; self-referencing relations alias correctly.

### Phase 4b — `insert_ignore` and row locks (1 day)

D9 and D10.

Acceptance: duplicate keys are skipped and counted correctly on every backend; `FOR UPDATE SKIP LOCKED` lets two transactions take different rows on PostgreSQL and MySQL; SQLite rejects locks.

### Phase 5 — Stability, docs, release (2–3 days)

D8; `docs/data.md` relations section and LINQ table; example `crates/data/examples/relations.rs`; skill references; CHANGELOG 0.14.0; version bump; all gates including `cargo-semver-checks`.

Total: about 13–18 working days.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| Large `IN` lists exceed parameter limits | Chunk at 1,000 values per query. |
| Correlated subqueries are slower than JOINs on large tables | Document it; recommend indexes on foreign keys; JOIN rewriting can come later without API changes. |
| A relation reaches data the root's tenant filter would hide | Global filters apply to included entities and inside subqueries; tests cover it. |
| Foreign key and key types differ (`i32` vs `i64`) | Normalize values when matching; reject only kind mismatches at build. |
| `#[non_exhaustive]` breaks code that builds metadata or matches enums exhaustively | One-time change, listed under Breaking with constructors and `_ =>` guidance. |
