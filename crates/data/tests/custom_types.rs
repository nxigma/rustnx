mod common;

use common::{TestBackend, TestDb, for_each_backend};
use rustnx_data::{
    ColumnRef, ColumnType, CustomColumnType, DataError, DbBackend, DbContext, DbRow, DbSet, Entity,
    Result, Value,
};

/// A point stored as `"x,y"` text: a custom type every backend supports.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Coord {
    x: f64,
    y: f64,
}

impl CustomColumnType for Coord {
    fn store_type(backend: DbBackend) -> Option<&'static str> {
        Some(match backend {
            DbBackend::Mysql => "VARCHAR(64)",
            _ => "TEXT",
        })
    }

    fn encode(&self) -> Value {
        Value::String(Some(Box::new(format!("{},{}", self.x, self.y))))
    }

    fn decode(row: &DbRow, column: ColumnRef<'_>) -> Result<Self> {
        let text: String = match column {
            ColumnRef::Name(name) => row.get(name)?,
            ColumnRef::Index(index) => row.get_at(index)?,
        };
        let (x, y) = text
            .split_once(',')
            .ok_or_else(|| DataError::InvalidEntity(format!("bad coord {text:?}")))?;
        let parse = |v: &str| {
            v.parse::<f64>()
                .map_err(|e| DataError::InvalidEntity(e.to_string()))
        };
        Ok(Coord {
            x: parse(x)?,
            y: parse(y)?,
        })
    }

    fn null_value() -> Value {
        Value::String(None)
    }
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "stops")]
struct Stop {
    #[key]
    id: i64,
    at: Coord,
    previous: Option<Coord>,
}

#[derive(rustnx_data::DbContext)]
struct StopsDb {
    stops: DbSet<Stop>,
}

/// A PostGIS point as EWKB with SRID 4326, which is what PostGIS sends for `geometry`.
#[derive(Debug, Clone, PartialEq)]
struct Geometry(Vec<u8>);

impl Geometry {
    #[cfg_attr(not(feature = "postgres"), allow(dead_code))]
    fn point(x: f64, y: f64) -> Self {
        let mut ewkb = vec![1u8]; // little endian
        ewkb.extend_from_slice(&0x2000_0001u32.to_le_bytes()); // Point with SRID
        ewkb.extend_from_slice(&4326u32.to_le_bytes());
        ewkb.extend_from_slice(&x.to_le_bytes());
        ewkb.extend_from_slice(&y.to_le_bytes());
        Self(ewkb)
    }
}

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
struct Place {
    #[key]
    id: i64,
    name: String,
    location: Geometry,
    area: Option<Geometry>,
}

#[derive(rustnx_data::DbContext)]
struct PlacesDb {
    places: DbSet<Place>,
}

async fn stops_db(db: &TestDb) -> StopsDb {
    let core: DbContext = db.context().await;
    let backend = db.backend().as_db_backend();
    let coord = Coord::store_type(backend).unwrap();
    core.pool()
        .execute_raw(&format!(
            "CREATE TABLE stops (id BIGINT PRIMARY KEY, at {coord} NOT NULL, previous {coord})"
        ))
        .await
        .unwrap();
    StopsDb::new(core).unwrap()
}

#[tokio::test]
async fn custom_types_round_trip_filter_and_record_their_store_type() {
    for_each_backend(|db| async move {
        let ctx = stops_db(&db).await;
        let backend = db.backend().as_db_backend();

        let column = ctx
            .core()
            .model()
            .unwrap()
            .entity("stops")
            .unwrap()
            .columns
            .iter()
            .find(|c| c.name == "at")
            .unwrap()
            .clone();
        let Some(ColumnType::Custom(custom)) = column.column_type else {
            panic!("{:?}", column.column_type);
        };
        assert!(custom.type_name().ends_with("Coord"));
        assert_eq!(custom.store_type(backend), Coord::store_type(backend));

        let a = Stop {
            id: 1,
            at: Coord { x: 1.5, y: -2.0 },
            previous: None,
        };
        let b = Stop {
            id: 2,
            at: Coord { x: 3.0, y: 4.25 },
            previous: Some(Coord { x: 1.5, y: -2.0 }),
        };
        ctx.stops.add(&a);
        ctx.stops.add(&b);
        ctx.core().save_changes().await.unwrap();

        let all = ctx
            .stops
            .query()
            .order_by(Stop::ID)
            .as_no_tracking()
            .to_list()
            .await
            .unwrap();
        assert_eq!(all, vec![a.clone(), b.clone()], "{backend:?}");

        let found = ctx
            .stops
            .query()
            .filter(Stop::AT.eq(Coord { x: 3.0, y: 4.25 }))
            .as_no_tracking()
            .to_list()
            .await
            .unwrap();
        assert_eq!(found, vec![b.clone()]);
        let without_previous = ctx
            .stops
            .query()
            .filter(Stop::PREVIOUS.is_null())
            .as_no_tracking()
            .to_list()
            .await
            .unwrap();
        assert_eq!(without_previous, vec![a]);
    })
    .await;
}

#[tokio::test]
async fn unsupported_backends_fail_when_the_context_is_built() {
    for_each_backend(|db| async move {
        let result = PlacesDb::new(db.context().await);
        if db.backend() == TestBackend::Postgres {
            assert!(result.is_ok());
        } else {
            let Err(DataError::UnsupportedBackend { backend, feature }) = result else {
                panic!("expected UnsupportedBackend on {:?}", db.backend());
            };
            assert_eq!(backend, db.backend().as_db_backend());
            assert!(feature.ends_with("Geometry"), "{feature}");
        }
    })
    .await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgis_geometries_are_full_entities() {
    for_each_backend(|db| async move {
        if db.backend() != TestBackend::Postgres {
            return;
        }
        let core = db.context().await;
        if core
            .pool()
            .execute_raw("CREATE EXTENSION IF NOT EXISTS postgis")
            .await
            .is_err()
        {
            eprintln!("skipping: PostGIS is not installed on this PostgreSQL server");
            return;
        }
        core.pool()
            .execute_raw(
                "CREATE TABLE places (id BIGINT PRIMARY KEY, name TEXT NOT NULL, \
                 location geometry(Point, 4326) NOT NULL, area geometry(Point, 4326))",
            )
            .await
            .unwrap();
        let ctx = PlacesDb::new(core).unwrap();

        let monas = Place {
            id: 1,
            name: "Monas".into(),
            location: Geometry::point(106.8272, -6.1754),
            area: None,
        };
        ctx.places.add(&monas);
        ctx.core().save_changes().await.unwrap();

        // Read back as an entity: the EWKB PostGIS sends equals what was written.
        let loaded = ctx.places.query().as_no_tracking().to_list().await.unwrap();
        assert_eq!(loaded, vec![monas.clone()]);

        // PostGIS stored a real geometry, not bytes.
        let pg = ctx.core().pool().as_postgres().unwrap();
        let (text, srid): (String, i32) =
            sqlx::query_as("SELECT ST_AsText(location), ST_SRID(location) FROM places")
                .fetch_one(pg)
                .await
                .unwrap();
        assert_eq!(text, "POINT(106.8272 -6.1754)");
        assert_eq!(srid, 4326);

        // Filters and updates bind the geometry too.
        let mut tracked = ctx
            .places
            .query()
            .filter(Place::LOCATION.eq(Geometry::point(106.8272, -6.1754)))
            .first_or_default()
            .await
            .unwrap()
            .expect("filter by geometry");
        tracked.area = Some(Geometry::point(1.0, 2.0));
        ctx.places.update(&tracked);
        ctx.core().save_changes().await.unwrap();
        let area: String = sqlx::query_scalar("SELECT ST_AsText(area) FROM places")
            .fetch_one(pg)
            .await
            .unwrap();
        assert_eq!(area, "POINT(1 2)");
    })
    .await;
}

#[tokio::test]
async fn row_values_cast_custom_parameters() {
    for_each_backend(|db| async move {
        let core: DbContext = db.context().await;
        let sql = core
            .set::<Place>()
            .query()
            .filter(
                rustnx_data::row((Place::LOCATION, Place::ID)).lt((Geometry::point(1.0, 2.0), 7)),
            )
            .to_query_string()
            .unwrap();
        let expected = match db.backend() {
            TestBackend::Sqlite => r#"("location", "id") < (CAST(? AS geometry), ?)"#,
            TestBackend::Postgres => r#"("location", "id") < (CAST($1 AS geometry), $2)"#,
            TestBackend::Mysql => "(`location`, `id`) < (CAST(? AS geometry), ?)",
        };
        assert!(sql.ends_with(expected), "{sql}");
    })
    .await;
}
