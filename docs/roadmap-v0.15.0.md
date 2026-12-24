# RustNX v0.15.0 Roadmap — Real-World Data and Access: Upserts, Raw SQL, API Keys, and Plan Limits

- **Status:** Released in 0.15.0 (2026-12-24)
- **Date:** 2026-12-23
- **Scope:** `rustnx-data`, `rustnx-auth`, `rustnx-web`, `rustnx` (additive; no breaking changes)
- **Follows:** the [v0.14.1 roadmap](./roadmap-v0.14.1.md). Model snapshots and generated migrations, planned for 0.15.0, move to 0.16.0.

## Summary

A team building a market-data API on RustNX reported that the web, DI, and OpenAPI layers hold up, but real data and access-control work still falls back to hand-written code: 15 raw sqlx queries in their store crate, a custom API key authenticator, and a hand-built per-plan rate limiter. 0.15.0 closes those gaps:

1. **Upserts on natural keys** that report whether each row was inserted or updated.
2. **`distinct_on`** for "latest row per key" queries on PostgreSQL.
3. **An official raw-SQL path**: typed pool access and raw queries that map rows to entities.
4. **Reusable filters**: one filter expression usable in the fluent API and in raw SQL.
5. **Custom column types**, with a PostGIS geometry example.
6. **Database-backed API keys**: an `ApiKeyStore` with hashing, prefixes, and caching, resolved from the request's DI scope.
7. **Per-plan rate limits** read from a claim.
8. **Leaner builds**: sea-query backends follow the enabled drivers.

These come first because each one currently pushes users out of RustNX into raw sqlx or custom middleware, and the workarounds (`xmax = 0`, `"plan|caller"` partition strings, a `DbContext` built by hand inside an authenticator) are easy to get wrong.

## Feedback and current state

| # | Report | Current state | 0.15.0 |
|---|---|---|---|
| 1a | Upsert conflicts only on the primary key | `DbSet::upsert` / `upsert_many` use the primary key and return a row count | D1 `upsert_on` |
| 1b | No way to tell inserted rows from updated ones (`xmax = 0` workaround) | Not available | D1 `UpsertOutcome` |
| 1c | No `DISTINCT ON`, CTEs, or free subqueries | Subqueries only through navigations (0.14.0) | D2 `distinct_on`; CTEs deferred, D3 covers the rest |
| 1d | No PostGIS types; geometry entities become read models | No extension point for column types | D5 |
| 2 | Raw queries need `db.pool().as_postgres()` and a custom `UnsupportedBackend` error | `DbPool::as_postgres()` returns `Option` | D3 |
| 3 | Filters must be bound to `sqlx::Query` by hand, so one filter cannot serve both paths | Expressions render only inside the query builder | D4 |
| 4 | API key validation, hashing, prefixes, and cache are hand-written; the authenticator builds its own `DbContext` | `ApiKeyOptions::with_validator` receives only the key string, not the request or its services | D6 |
| 5 | Per-plan limits need a `"plan\|caller"` partition key that is parsed again | `with_partition_key` returns one string; one limiter configuration for all partitions | D7 |
| 6 | Long builds and an 11 GB `target/` | Drivers are optional in `rustnx`; `rustnx-data` defaults to `sqlite`, and sea-query always compiles all three backends | D8, plus `rustnx target` from 0.14.1 |

## Goals

- Every report above has a supported path that needs no raw sqlx and no hand-built middleware.
- All additions are additive: existing signatures and behavior stay as they are, and cargo-semver-checks stays green.
- Backend differences are explicit: a feature a backend cannot support fails with a clear error, never silently differs.

## Non-goals (0.15.0)

- General CTEs (`WITH ...`) and window functions in the fluent API. D3 makes them usable through raw SQL with entity mapping.
- Built-in PostGIS support. D5 adds the extension point and a documented example; a `rustnx-postgis` crate can follow.
- Distributed rate limiting (Redis). The limiters stay in-process.
- Model snapshots and generated migrations (0.16.0).

## Decisions

### D1. `upsert_on` and `UpsertOutcome`

```rust
let outcome = db.prices
    .upsert_on((Price::INSTRUMENT_ID, Price::DAY))
    .update((Price::CLOSE, Price::VOLUME))   // optional: default updates every column outside the target and the primary key
    .execute(&price)                         // or execute_many(&prices)
    .await?;
outcome.inserted;  // u64
outcome.updated;   // u64
```

- The conflict target is a tuple of columns that must match the primary key or a unique index in the context's model. Columns without one fail with the entity and columns named before any statement runs, because PostgreSQL and SQLite would reject the statement anyway. Without a model, the database checks it.
- `execute_many` takes a slice and is split into statements of at most 30,000 parameters.
- Counting per backend:
  - **PostgreSQL:** `RETURNING (xmax = 0)` and counting the true values.
  - **MySQL:** the affected-row count cannot be used, because sqlx connects with `CLIENT_FOUND_ROWS` (an unchanged row reports 1, like an insert). The existing keys are read first with `SELECT ... FOR UPDATE` in the same transaction, which also locks the gaps of missing keys. MySQL has no conflict target, so any unique key can match; the docs say so.
  - **SQLite:** `RETURNING` cannot tell the two cases apart. The split is computed with a key lookup in the same transaction (`SELECT` of the conflicting keys, then the upsert). This costs one extra query, and the docs mark it as such.
- The existing `upsert` / `upsert_many` keep their primary-key behavior and `u64` result.

### D2. `distinct_on`

`query.distinct_on(&[Price::INSTRUMENT_ID]).order_by(...)` renders `SELECT DISTINCT ON (...)` on PostgreSQL. The `ORDER BY` must start with the `DISTINCT ON` columns, so they are prepended when missing. MySQL and SQLite return `Error::UnsupportedBackend` with a pointer to D3, instead of emulating it with a window function that would behave differently with ties.

### D3. Official raw SQL

- `DbContext::postgres()`, `mysql()`, `sqlite()` return `Result<&PgPool, Error>` (and the other pools), with a typed `UnsupportedBackend` error, so callers stop writing their own.
- `db.sql_query::<Price>("SELECT ... WHERE day >= $1").bind(day)` returns entities, mapped with the same model metadata as the fluent API (column names, converters, and the store types from 0.13.0). Missing columns fail with the column name; extra columns are ignored.
- `db.sql_query_as::<T>` maps by position to tuples and `#[derive(FromRow)]` types for read models; `sql_execute` runs statements with bound values.
- Raw queries run inside the current transaction when there is one, and they apply no global query filters. The docs say so.

### D4. Filters reusable in raw SQL

`DbSet::filter_sql` renders a filter expression (`ColumnExpr`) to a SQL fragment with numbered parameters:

```rust
let filter = Price::DAY.gte(day) & Price::INSTRUMENT_ID.is_in(ids);
let prices = db.prices().filter(filter.clone()).to_list().await?;
let fragment = db.prices.filter_sql(filter, 2)?;   // ("day" >= $2 AND ...), params
let rows = db.sql_query::<Price>(&format!("SELECT ... WHERE {}", fragment.sql))
    .bind(x)
    .bind_all(fragment.params)
    .fetch_all()
    .await?;
```

The fragment renders against the context's backend and model, so navigation filters (correlated subqueries) work too. Columns are unqualified, so the fragment fits `FROM prices` and `FROM prices p`. Navigation subqueries name the table, so they need `FROM prices` without an alias.

### D5. Custom column types

A `CustomColumnType` trait (`store_type(backend)`, `encode`, `decode`, optional `parameter_cast(backend)`; `ColumnType` is already the store-type enum, which gains `Custom`) lets an entity field use a type RustNX does not know. The model records the store type for migrations, and an unsupported backend fails when the context is built. The docs include a complete PostGIS `Geometry` example. No `ST_AsBinary` / `ST_GeomFromWKB` wrapping is needed: PostGIS reads `bytea` parameters into `geometry` and sends `geometry` as EWKB, which `DbRow::raw_bytes` reads, and filters cast the parameter (`CAST($1 AS geometry)`). Geometry entities can then be full entities instead of read models.

### D6. Database-backed API keys

```rust
pub trait ApiKeyStore: Send + Sync + 'static {
    /// Looks up a key by its public id; returns the stored hash and the principal.
    fn find<'a>(&'a self, id: &'a str) -> ApiKeyStoreFuture<'a>;   // boxed future, no async-trait dependency
}
```

- **Key format:** `<tag>_<id>_<secret>`, with a configurable tag (`rnx_live`, `with_key_tag`) and a random public id. Only the id is used for lookup.
- **Hashing:** the secret is compared as SHA-256 in constant time.
  - `ApiKey::generate(tag)` returns the key once, plus the id and hash to store.
  - Argon2 is not used, because API keys are high-entropy random strings.
- **Caching:** a positive and negative cache with a TTL (default 60 s), keyed by scheme and id, in the `ApiKeyCache` DI singleton, with `invalidate(id)` for revocation.
- **DI:** `with_store::<S>()` resolves the store from the request's DI scope during authentication. A store that uses `DbContext` therefore gets the request's scoped context and does not build its own.
- **Validators with services:** `with_service_validator(|key, services| ...)` gives a closure the request's service provider, so custom validators can resolve services too.
- The existing `with_validator` stays.
- Verified: handlers are singletons, and `RequestContext::services()` is the request scope (`app.rs` creates `RequestScope` per request), so the store is resolved per request; a test checks that each request's lookup runs in its own scope.

### D7. Per-claim rate limit policies

```rust
RateLimitPolicy::per_claim("plan")                    // rustnx-auth ClaimRateLimitExt; per user (sub)
    .limit("free", TokenBucketLimiter::per_minute(60))
    .limit("pro", TokenBucketLimiter::per_minute(1_000))
    .fallback(TokenBucketLimiter::per_minute(10))     // anonymous or unknown plan
    .partition_by(|ctx| ...)                          // optional: another caller key
```

`rustnx-web` has the claim-free core, `RateLimitPolicy::per_tier(|ctx| ...)`, since it does not know `ClaimsPrincipal`.

The plan and the caller are separate typed parts of the partition, so nothing is parsed back out of a string. Responses include `RateLimit-Policy` / `RateLimit` headers naming the plan's limit. A plan missing from the policy falls back with a log warning.

### D8. Leaner builds

- sea-query backends follow the driver features (`sqlite` → `backend-sqlite`, ...) instead of always compiling all three.
- The docs recommend `rustnx = { version = "0.15", default-features = false, features = [...] }` and list each feature's dependency cost.
- `rustnx-data`'s default stays `sqlite` (changing it would be breaking). `rustnx` already depends on it with `default-features = false`, so `data-postgres` builds no SQLite.
- Measured: sea-query with one dialect compiles in about 1.5 s instead of 2.3 s, and its debug rlib shrinks from 12.3 MB to 8.9 MB. Most of a data build is still sqlx and its driver.

## Milestones

### Phase 1 — Upserts and `distinct_on` (3–4 days)

D1, D2.

Acceptance: inserted/updated counts are correct on all three backends for new rows, changed rows, and unchanged rows (documented per backend); a conflict target without a unique index fails at build; `distinct_on` SQL snapshots and a "latest price per instrument" test on PostgreSQL.

### Phase 2 — Raw SQL and reusable filters (3–4 days)

D3, D4.

Acceptance: `sql_query::<Entity>` maps the same rows as the fluent query, including converters and nullable columns; a filter gives the same rows through `filter()` and through `filter_sql()` in raw SQL on every backend; raw queries join an open transaction.

### Phase 3 — API keys (2–3 days)

D6.

Acceptance: generated keys authenticate; a wrong secret, an unknown prefix, and a revoked key fail in constant-time comparison; the cache serves repeats and `invalidate` takes effect; a store using a scoped `DbContext` sees the request's scope; the existing validator API is unchanged.

### Phase 4 — Plan limits and custom column types (3 days)

D7, D5.

Acceptance: free and pro callers get their own limits and the anonymous fallback applies; headers name the plan; the PostGIS example round-trips a geometry on PostgreSQL with PostGIS (CI image `postgis/postgis`).

### Phase 5 — Builds, docs, release (1–2 days)

D8, guides for each feature (with the tester's cases as examples), CHANGELOG, semver check, all gates, and benchmarks for the request path touched by D6/D7.

Total: about 12–16 working days.

## Risks

| Risk | Mitigation |
|---|---|
| MySQL upserts match any unique key, not the chosen columns | Document it; check at build that the chosen columns are unique; return counts as MySQL reports them. |
| The SQLite inserted/updated split costs an extra query | Only `upsert_on` with outcome does it. Document the cost. |
| `filter_sql` fragments get combined with untrusted strings | Fragments always use parameters, and the docs show `bind_all`. Identifiers come from the model, never from input. |
| API key caching delays revocation | Short default TTL, `invalidate(prefix)`, and a documented setting of TTL 0 for "check every request". |
| A PostGIS CI image slows CI | Run the PostGIS test only in the PostgreSQL job, with the image cached. |
