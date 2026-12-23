//! Native database types and domain types tour for `rustnx-data`.
//!
//! Uses `DATABASE_URL_POSTGRES` when set, otherwise runs on in-memory SQLite:
//!
//! ```bash
//! cargo run -p rustnx-data --all-features --example native_types
//! ```

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rustnx_data::{DbBackend, DbContext, DbContextOptions, DbPool, DbValue, Entity, Json};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, DbValue)]
#[db_value(rename_all = "snake_case")]
enum InvoiceStatus {
    Draft,
    Issued,
    Paid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InvoiceMeta {
    source: String,
    line_count: u32,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "invoices")]
struct Invoice {
    #[key]
    id: Uuid,
    status: InvoiceStatus,
    #[column(precision = 18, scale = 2)]
    total: Decimal,
    issued_at: DateTime<Utc>,
    meta: Json<InvoiceMeta>,
}

#[tokio::main]
async fn main() -> rustnx_data::Result<()> {
    let url = std::env::var("DATABASE_URL_POSTGRES").unwrap_or_else(|_| "sqlite::memory:".into());
    let pool = DbPool::connect(&DbContextOptions::new(url)).await?;
    let db = DbContext::new(pool);

    let ddl = match db.pool().backend() {
        DbBackend::Postgres => {
            "CREATE TABLE IF NOT EXISTS invoices (
                id UUID PRIMARY KEY,
                status VARCHAR(32) NOT NULL,
                total NUMERIC(18, 2) NOT NULL,
                issued_at TIMESTAMPTZ NOT NULL,
                meta JSONB NOT NULL
            )"
        }
        DbBackend::Mysql => {
            "CREATE TABLE IF NOT EXISTS invoices (
                id BINARY(16) PRIMARY KEY,
                status VARCHAR(32) NOT NULL,
                total DECIMAL(18, 2) NOT NULL,
                issued_at DATETIME(6) NOT NULL,
                meta JSON NOT NULL
            )"
        }
        DbBackend::Sqlite => {
            "CREATE TABLE IF NOT EXISTS invoices (
                id BLOB PRIMARY KEY,
                status VARCHAR(32) NOT NULL,
                total TEXT NOT NULL,
                issued_at TEXT NOT NULL,
                meta TEXT NOT NULL
            )"
        }
        other => unreachable!("unexpected backend {other:?}"),
    };
    db.execute_raw(ddl).await?;

    let id = Uuid::from_u128(0x0194_0000_0000_7000_8000_0000_0000_0001);
    let invoice = Invoice {
        id,
        status: InvoiceStatus::Issued,
        total: "199.95".parse().expect("valid decimal"),
        issued_at: Utc::now(),
        meta: Json(InvoiceMeta {
            source: "cli-example".to_string(),
            line_count: 3,
        }),
    };

    db.set::<Invoice>().upsert(&invoice).await?;

    let loaded = db
        .set::<Invoice>()
        .as_no_tracking()
        .filter(Invoice::STATUS.eq(InvoiceStatus::Issued))
        .first_or_default()
        .await?
        .expect("invoice exists");

    println!(
        "Loaded invoice {} ({:?}) total={} source={}",
        loaded.id, loaded.status, loaded.total, loaded.meta.source
    );

    Ok(())
}
