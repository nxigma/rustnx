//! The paged aggregate-on-read example of `docs/data.md` ("Aggregate a Fine-Grain Table on a
//! Paged List"). Keep both in sync.

mod common;

use rustnx_data::{DbContext, Entity, FromRow, Result, case};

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

async fn seeded_context(test_db: &common::TestDb) -> DbContext {
    let db = test_db.context().await;
    db.execute_raw(
        "CREATE TABLE stock_levels (id BIGINT PRIMARY KEY, item_id BIGINT NOT NULL, \
         warehouse_id BIGINT NOT NULL, available BIGINT NOT NULL, min_stock BIGINT NOT NULL)",
    )
    .await
    .unwrap();
    db.execute_raw(
        "INSERT INTO stock_levels (id, item_id, warehouse_id, available, min_stock) VALUES \
         (1, 10, 1, 5, 4), (2, 10, 2, 7, 3), (3, 20, 1, 2, 5), (4, 20, 2, 1, 6), \
         (5, 30, 1, 0, 2), (6, 40, 3, 90, 1)",
    )
    .await
    .unwrap();
    db
}

fn row(item_id: i64, available: i64, min_stock: i64) -> StockRow {
    StockRow {
        item_id,
        available,
        min_stock,
    }
}

#[tokio::test]
async fn pages_over_the_grain_or_the_aggregated_parent() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(&test_db).await;

        // Warehouse 3 (item 40) is filtered out of the rows and of both totals.
        let (rows, total) = stock_page(&db, vec![1, 2], false, 1, 2).await.unwrap();
        assert_eq!(rows, [row(20, 1, 6), row(20, 2, 5)]);
        assert_eq!(total, 5);

        let (rows, total) = stock_page(&db, vec![1, 2], true, 0, 2).await.unwrap();
        assert_eq!(rows, [row(30, 0, 2), row(20, 3, 5)]);
        assert_eq!(total, 3);
        let (rows, total) = stock_page(&db, vec![1, 2], true, 2, 2).await.unwrap();
        assert_eq!(rows, [row(10, 12, 3)]);
        assert_eq!(total, 3);
    })
    .await;
}

#[tokio::test]
async fn sorts_by_a_condition_computed_from_aggregates() {
    common::for_each_backend(|test_db| async move {
        let db = seeded_context(&test_db).await;
        let rows = stock_conditions(&db, 3).await.unwrap();
        assert_eq!(rows, [(30, 0, 2), (20, 3, 1), (10, 12, 0)]);
    })
    .await;
}
