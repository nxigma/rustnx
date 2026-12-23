#![cfg(all(
    feature = "uuid",
    feature = "chrono",
    feature = "time",
    feature = "decimal",
    feature = "json"
))]

mod common;

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use rust_decimal::Decimal;
use rustnx_data::{ColumnType, DataError, DbBackend, Entity, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{
    Date as TimeDate, OffsetDateTime, PrimitiveDateTime, Time as TimeTime,
    macros::{date, datetime, time},
};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Payload {
    kind: String,
    retries: u32,
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "native_events")]
struct NativeEvent {
    #[key]
    id: Uuid,
    #[column(precision = 18, scale = 4)]
    amount: Decimal,
    #[concurrency_token]
    occurred_at: DateTime<Utc>,
    local_dt: NaiveDateTime,
    event_date: NaiveDate,
    event_time: NaiveTime,
    offset_dt: OffsetDateTime,
    prim_dt: PrimitiveDateTime,
    t_date: TimeDate,
    t_time: TimeTime,
    raw_json: serde_json::Value,
    typed_json: Json<Payload>,
    opt_uuid: Option<Uuid>,
    opt_decimal: Option<Decimal>,
    opt_dt: Option<DateTime<Utc>>,
    opt_json: Option<Json<Payload>>,
}

fn create_table_sql(backend: DbBackend) -> &'static str {
    match backend {
        DbBackend::Sqlite => {
            "CREATE TABLE native_events (
                id BLOB PRIMARY KEY,
                amount TEXT NOT NULL,
                occurred_at TEXT NOT NULL,
                local_dt TEXT NOT NULL,
                event_date TEXT NOT NULL,
                event_time TEXT NOT NULL,
                offset_dt TEXT NOT NULL,
                prim_dt TEXT NOT NULL,
                t_date TEXT NOT NULL,
                t_time TEXT NOT NULL,
                raw_json TEXT NOT NULL,
                typed_json TEXT NOT NULL,
                opt_uuid BLOB,
                opt_decimal TEXT,
                opt_dt TEXT,
                opt_json TEXT
            )"
        }
        DbBackend::Postgres => {
            "CREATE TABLE native_events (
                id UUID PRIMARY KEY,
                amount NUMERIC(18, 4) NOT NULL,
                occurred_at TIMESTAMPTZ NOT NULL,
                local_dt TIMESTAMP NOT NULL,
                event_date DATE NOT NULL,
                event_time TIME NOT NULL,
                offset_dt TIMESTAMPTZ NOT NULL,
                prim_dt TIMESTAMP NOT NULL,
                t_date DATE NOT NULL,
                t_time TIME NOT NULL,
                raw_json JSONB NOT NULL,
                typed_json JSONB NOT NULL,
                opt_uuid UUID,
                opt_decimal NUMERIC(18, 4),
                opt_dt TIMESTAMPTZ,
                opt_json JSONB
            )"
        }
        DbBackend::Mysql => {
            "CREATE TABLE native_events (
                id BINARY(16) PRIMARY KEY,
                amount DECIMAL(18, 4) NOT NULL,
                occurred_at DATETIME(6) NOT NULL,
                local_dt DATETIME(6) NOT NULL,
                event_date DATE NOT NULL,
                event_time TIME(6) NOT NULL,
                offset_dt DATETIME(6) NOT NULL,
                prim_dt DATETIME(6) NOT NULL,
                t_date DATE NOT NULL,
                t_time TIME(6) NOT NULL,
                raw_json JSON NOT NULL,
                typed_json JSON NOT NULL,
                opt_uuid BINARY(16),
                opt_decimal DECIMAL(18, 4),
                opt_dt DATETIME(6),
                opt_json JSON
            )"
        }
        other => unreachable!("unexpected backend {other:?}"),
    }
}

fn sample_event(id: Uuid, amount: &str, occurred_at: DateTime<Utc>, nullable: bool) -> NativeEvent {
    let opt_id = Uuid::from_u128(0x0194_0000_0000_7000_8000_0000_0000_0099);
    NativeEvent {
        id,
        amount: amount.parse().unwrap(),
        occurred_at,
        local_dt: NaiveDateTime::new(
            NaiveDate::from_ymd_opt(2026, 12, 20).unwrap(),
            NaiveTime::from_hms_micro_opt(11, 30, 45, 123_456).unwrap(),
        ),
        event_date: NaiveDate::from_ymd_opt(2026, 12, 20).unwrap(),
        event_time: NaiveTime::from_hms_micro_opt(11, 30, 45, 123_456).unwrap(),
        offset_dt: datetime!(2026-12-20 04:30:45.123456 UTC),
        prim_dt: datetime!(2026-12-20 11:30:45.123456),
        t_date: date!(2026 - 12 - 20),
        t_time: time!(11:30:45.123456),
        raw_json: json!({ "source": "api", "ok": true }),
        typed_json: Json(Payload {
            kind: "checkout".to_string(),
            retries: 2,
        }),
        opt_uuid: nullable.then_some(opt_id),
        opt_decimal: nullable.then(|| "9.5000".parse().unwrap()),
        opt_dt: nullable.then_some(occurred_at),
        opt_json: nullable.then(|| {
            Json(Payload {
                kind: "optional".to_string(),
                retries: 1,
            })
        }),
    }
}

#[test]
fn native_column_metadata_records_store_types() {
    let meta = NativeEvent::metadata();
    assert_eq!(
        meta.column("id").unwrap().column_type,
        Some(ColumnType::Uuid)
    );
    assert_eq!(
        meta.column("amount").unwrap().column_type,
        Some(ColumnType::Decimal(Some((18, 4))))
    );
    assert_eq!(
        meta.column("occurred_at").unwrap().column_type,
        Some(ColumnType::DateTime)
    );
    assert_eq!(
        meta.column("event_date").unwrap().column_type,
        Some(ColumnType::Date)
    );
    assert_eq!(
        meta.column("event_time").unwrap().column_type,
        Some(ColumnType::Time)
    );
    assert_eq!(
        meta.column("raw_json").unwrap().column_type,
        Some(ColumnType::Json)
    );
    assert_eq!(
        meta.column("typed_json").unwrap().column_type,
        Some(ColumnType::Json)
    );
}

#[tokio::test]
async fn native_types_round_trip_filter_upsert_update_and_concurrency() {
    common::for_each_backend(|test_db| async move {
        let db = test_db.context().await;
        db.execute_raw(create_table_sql(db.pool().backend()))
            .await
            .unwrap();

        let id1 = Uuid::from_u128(0x0194_0000_0000_7000_8000_0000_0000_0001);
        let id2 = Uuid::from_u128(0x0194_0000_0000_7000_8000_0000_0000_0002);
        let ts1 = DateTime::from_timestamp(1_797_740_000, 123_456_000).unwrap();
        let ts2 = DateTime::from_timestamp(1_797_740_500, 654_321_000).unwrap();

        let e1 = sample_event(id1, "125.7500", ts1, true);
        let e2 = sample_event(id2, "40.2500", ts2, false);

        let events = db.set::<NativeEvent>();
        events.add(&e1);
        events.add(&e2);
        db.save_changes().await.unwrap();
        db.clear_tracker();

        // Round-trip & ordering
        let loaded = events
            .as_no_tracking()
            .order_by(NativeEvent::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(loaded, [e1.clone(), e2.clone()]);

        // Filters on Uuid, Decimal, DateTime<Utc>, and NULL
        let by_id = events
            .as_no_tracking()
            .filter(NativeEvent::ID.eq(id1))
            .first_or_default()
            .await
            .unwrap();
        assert_eq!(by_id, Some(e1.clone()));

        let later = events
            .as_no_tracking()
            .filter(NativeEvent::OCCURRED_AT.ge(ts2))
            .to_list()
            .await
            .unwrap();
        assert_eq!(later, std::slice::from_ref(&e2));

        if db.pool().backend() != DbBackend::Sqlite {
            let big = events
                .as_no_tracking()
                .filter(NativeEvent::AMOUNT.ge("100.0000".parse::<Decimal>().unwrap()))
                .to_list()
                .await
                .unwrap();
            assert_eq!(big, std::slice::from_ref(&e1));
        }

        let nulls = events
            .as_no_tracking()
            .filter(NativeEvent::OPT_UUID.is_null())
            .to_list()
            .await
            .unwrap();
        assert_eq!(nulls, std::slice::from_ref(&e2));

        // Aggregate SUM over Decimal returns Decimal
        if db.pool().backend() != DbBackend::Sqlite {
            let total: Decimal = events
                .query()
                .select(NativeEvent::AMOUNT.sum())
                .first_or_default()
                .await
                .unwrap()
                .unwrap();
            assert_eq!(total, "166.0000".parse::<Decimal>().unwrap());
        }

        // Upsert updates existing row with native types
        let mut e2_upserted = e2.clone();
        e2_upserted.amount = "50.0000".parse().unwrap();
        e2_upserted.typed_json = Json(Payload {
            kind: "upserted".to_string(),
            retries: 5,
        });
        events.upsert(&e2_upserted).await.unwrap();

        let after_upsert = events.find_no_tracking(id2).await.unwrap().unwrap();
        assert_eq!(after_upsert.amount, "50.0000".parse::<Decimal>().unwrap());
        assert_eq!(after_upsert.typed_json.kind, "upserted");

        // execute_update over native types
        let updated = events
            .query()
            .filter(NativeEvent::ID.eq(id2))
            .execute_update(|s| {
                s.set(NativeEvent::AMOUNT, "75.5000".parse::<Decimal>().unwrap())
                    .set(NativeEvent::RAW_JSON, json!({ "updated": true }));
            })
            .await
            .unwrap();
        assert_eq!(updated, 1);

        // Timestamp concurrency token check
        let mut tracked = events.find(id1).await.unwrap().unwrap();
        let stale_ts = DateTime::from_timestamp(1_797_740_999, 0).unwrap();
        events
            .query()
            .filter(NativeEvent::ID.eq(id1))
            .execute_update(|s| {
                s.set(NativeEvent::OCCURRED_AT, stale_ts);
            })
            .await
            .unwrap();

        tracked.amount = "999.0000".parse().unwrap();
        tracked.occurred_at = DateTime::from_timestamp(1_797_741_111, 0).unwrap();
        events.update(&tracked);
        let conflict = db.save_changes().await;
        assert!(matches!(conflict, Err(DataError::ConcurrencyConflict(_))));
    })
    .await;
}
