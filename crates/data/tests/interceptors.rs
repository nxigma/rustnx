mod common;

use std::sync::{Arc, Mutex};

use common::TestDb;
use futures_util::StreamExt;
use rustnx_data::{
    CommandEvent, CommandKind, DataError, DataServiceCollectionExt, DbBackend, DbContext, DbPool,
    DbSet, Entity, EntityState, InterceptorFuture, ModelBuilder, OnModelCreating, SaveChangesEvent,
    SaveChangesInterceptor,
};
use rustnx_hosting::ServiceCollection;

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "notes")]
struct Note {
    #[key]
    id: i64,
    tenant: String,
    body: String,
    deleted_at: Option<i64>,
}

fn note(id: i64, tenant: &str, body: &str) -> Note {
    Note {
        id,
        tenant: tenant.to_string(),
        body: body.to_string(),
        deleted_at: None,
    }
}

/// Tenant of the current request, read by the tenant filter.
#[derive(Debug, Clone)]
struct TenantId(String);

#[derive(rustnx_data::DbContext)]
struct NotesDb {
    notes: DbSet<Note>,
}

impl OnModelCreating for NotesDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_query_filter::<Note>(|_| Ok(Note::DELETED_AT.is_null()));
        model.has_query_filter::<Note>(|f| Ok(Note::TENANT.eq(f.require::<TenantId>()?.0.clone())));
    }
}

/// A context with no query filters, to seed and inspect rows directly.
#[derive(rustnx_data::DbContext)]
struct RawDb {
    notes: DbSet<Note>,
}

type Log = Arc<Mutex<Vec<String>>>;

/// Records every hook call as `"<name>:<hook>..."`.
struct Recorder {
    name: &'static str,
    log: Log,
}

impl Recorder {
    fn push(&self, entry: String) {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:{entry}", self.name));
    }
}

fn kind(kind: CommandKind) -> &'static str {
    match kind {
        CommandKind::Insert => "insert",
        CommandKind::Update => "update",
        CommandKind::Delete => "delete",
        CommandKind::Upsert => "upsert",
        CommandKind::ExecuteUpdate => "execute_update",
        CommandKind::ExecuteDelete => "execute_delete",
        _ => "other",
    }
}

impl SaveChangesInterceptor for Recorder {
    fn before_save<'a>(&'a self, event: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
        self.push(format!("before_save({})", event.changes().len()));
        Box::pin(async { Ok(()) })
    }

    fn after_save<'a>(&'a self, _: &'a SaveChangesEvent<'a>, rows: usize) -> InterceptorFuture<'a> {
        self.push(format!("after_save({rows})"));
        Box::pin(async { Ok(()) })
    }

    fn before_command<'a>(&'a self, command: &'a CommandEvent<'a>) -> InterceptorFuture<'a> {
        self.push(format!("before_{}({})", kind(command.kind), command.table));
        Box::pin(async { Ok(()) })
    }

    fn after_command<'a>(
        &'a self,
        command: &'a CommandEvent<'a>,
        rows: u64,
    ) -> InterceptorFuture<'a> {
        self.push(format!("after_{}({rows})", kind(command.kind)));
        Box::pin(async { Ok(()) })
    }
}

/// Fails the hook named `at` (`"save"` or the n-th command, counting from 1).
struct FailAt {
    at: &'static str,
    commands: Mutex<usize>,
}

impl SaveChangesInterceptor for FailAt {
    fn before_save<'a>(&'a self, _: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
        let fail = self.at == "save";
        Box::pin(async move {
            if fail {
                return Err(DataError::InvalidEntity(
                    "rejected by interceptor".to_string(),
                ));
            }
            Ok(())
        })
    }

    fn before_command<'a>(&'a self, _: &'a CommandEvent<'a>) -> InterceptorFuture<'a> {
        let mut count = self.commands.lock().unwrap();
        *count += 1;
        let fail = self.at.parse::<usize>().ok() == Some(*count);
        Box::pin(async move {
            if fail {
                return Err(DataError::InvalidEntity("command rejected".to_string()));
            }
            Ok(())
        })
    }
}

async fn pool(test_db: &TestDb) -> DbPool {
    let pool = test_db.pool().await;
    DbContext::new(pool.clone())
        .execute_raw(
            "CREATE TABLE notes (id BIGINT PRIMARY KEY, tenant VARCHAR(64) NOT NULL, body VARCHAR(255) NOT NULL, deleted_at BIGINT)",
        )
        .await
        .unwrap();
    pool
}

async fn raw_count(pool: &DbPool) -> i64 {
    RawDb::new(DbContext::new(pool.clone()))
        .unwrap()
        .notes
        .count()
        .await
        .unwrap()
}

#[tokio::test]
async fn hooks_run_in_registration_order_around_each_command() {
    common::for_each_backend(|test_db| async move {
        let pool = pool(&test_db).await;
        let log = Log::default();
        let db = DbContext::new(pool)
            .with_interceptor(Recorder {
                name: "a",
                log: log.clone(),
            })
            .with_interceptor(Recorder {
                name: "b",
                log: log.clone(),
            });
        let notes = db.set::<Note>();
        notes.add(&note(1, "t1", "one"));
        notes.add(&note(2, "t1", "two"));
        db.save_changes().await.unwrap();
        log.lock().unwrap().clear();

        // One real change, one no-op update (no statement), and a delete.
        let mut one = notes.find(1).await.unwrap().unwrap();
        one.body = "uno".to_string();
        notes.update(&one);
        let two = notes.find(2).await.unwrap().unwrap();
        notes.update(&two);
        notes.add(&note(3, "t1", "three"));
        notes.remove(&two);
        assert_eq!(db.save_changes().await.unwrap(), 3);

        assert_eq!(
            *log.lock().unwrap(),
            [
                "a:before_save(3)",
                "b:before_save(3)",
                "a:before_update(notes)",
                "b:before_update(notes)",
                "a:after_update(1)",
                "b:after_update(1)",
                "a:before_delete(notes)",
                "b:before_delete(notes)",
                "a:after_delete(1)",
                "b:after_delete(1)",
                "a:before_insert(notes)",
                "b:before_insert(notes)",
                "a:after_insert(1)",
                "b:after_insert(1)",
                "a:after_save(3)",
                "b:after_save(3)",
            ]
        );
    })
    .await;
}

#[tokio::test]
async fn set_based_writes_and_upserts_reach_command_hooks() {
    common::for_each_backend(|test_db| async move {
        let pool = pool(&test_db).await;
        let log = Log::default();
        let db = DbContext::new(pool).with_interceptor(Recorder {
            name: "a",
            log: log.clone(),
        });
        let notes = db.set::<Note>();

        notes
            .upsert_many(&[note(1, "t1", "one"), note(2, "t1", "two")])
            .await
            .unwrap();
        notes
            .query()
            .filter(Note::ID.eq(1))
            .execute_update(|s| {
                s.set(Note::BODY, "uno");
            })
            .await
            .unwrap();
        notes.query().execute_delete().await.unwrap();

        assert_eq!(
            *log.lock().unwrap(),
            [
                "a:before_upsert(notes)",
                "a:after_upsert(2)",
                "a:before_execute_update(notes)",
                "a:after_execute_update(1)",
                "a:before_execute_delete(notes)",
                "a:after_execute_delete(2)",
            ]
        );
    })
    .await;
}

#[tokio::test]
async fn before_save_error_cancels_the_save() {
    common::for_each_backend(|test_db| async move {
        let pool = pool(&test_db).await;
        let db = DbContext::new(pool.clone()).with_interceptor(FailAt {
            at: "save",
            commands: Mutex::new(0),
        });
        db.set::<Note>().add(&note(1, "t1", "one"));

        assert!(matches!(
            db.save_changes().await,
            Err(DataError::InvalidEntity(_))
        ));
        assert_eq!(raw_count(&pool).await, 0);
        assert_eq!(db.state_of::<Note>(&1), Some(EntityState::Added));
    })
    .await;
}

#[tokio::test]
async fn before_command_error_rolls_back_the_whole_save() {
    common::for_each_backend(|test_db| async move {
        let pool = pool(&test_db).await;
        let db = DbContext::new(pool.clone()).with_interceptor(FailAt {
            at: "2",
            commands: Mutex::new(0),
        });
        db.set::<Note>().add(&note(1, "t1", "one"));
        db.set::<Note>().add(&note(2, "t1", "two"));
        assert!(db.save_changes().await.is_err());
        assert_eq!(
            raw_count(&pool).await,
            0,
            "the first insert was rolled back"
        );

        // Inside an explicit transaction the save's savepoint is rolled back.
        let db = DbContext::new(pool.clone()).with_interceptor(FailAt {
            at: "2",
            commands: Mutex::new(0),
        });
        let tx = db.begin_transaction().await.unwrap();
        db.set::<Note>().add(&note(1, "t1", "one"));
        db.set::<Note>().add(&note(2, "t1", "two"));
        assert!(db.save_changes().await.is_err());
        tx.commit().await.unwrap();
        assert_eq!(raw_count(&pool).await, 0);
    })
    .await;
}

#[tokio::test]
async fn interceptors_from_options_apply_to_scoped_contexts() {
    common::for_each_backend(|test_db| async move {
        let log = Log::default();
        let recorder_log = log.clone();
        let conn = test_db.connection_string().to_string();
        let mut services = ServiceCollection::new();
        services.add_db_context::<RawDb>(move |options| {
            options.connection_string = conn.clone();
            options.add_interceptor(Recorder {
                name: "di",
                log: recorder_log.clone(),
            });
        });
        let provider = services.build();
        let scope = provider.create_scope();
        let db = scope.get::<RawDb>().unwrap();
        db.core()
            .execute_raw(
                "CREATE TABLE notes (id BIGINT PRIMARY KEY, tenant VARCHAR(64) NOT NULL, body VARCHAR(255) NOT NULL, deleted_at BIGINT)",
            )
            .await
            .unwrap();

        db.notes.add(&note(1, "t1", "one"));
        db.core().save_changes().await.unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            [
                "di:before_save(1)",
                "di:before_insert(notes)",
                "di:after_insert(1)",
                "di:after_save(1)"
            ]
        );
    })
    .await;
}

async fn seeded_notes(test_db: &TestDb) -> DbPool {
    let pool = pool(test_db).await;
    let raw = RawDb::new(DbContext::new(pool.clone())).unwrap();
    let mut gone = note(3, "t1", "gone");
    gone.deleted_at = Some(1_700_000_000);
    raw.notes
        .upsert_many(&[
            note(1, "t1", "first"),
            note(2, "t1", "second"),
            gone,
            note(4, "t2", "other tenant"),
        ])
        .await
        .unwrap();
    pool
}

fn notes_for(pool: &DbPool, tenant: &str) -> NotesDb {
    let db = NotesDb::new(DbContext::new(pool.clone())).unwrap();
    db.core().set_filter_value(TenantId(tenant.to_string()));
    db
}

#[tokio::test]
async fn global_filters_apply_to_every_query_operation() {
    common::for_each_backend(|test_db| async move {
        let pool = seeded_notes(&test_db).await;
        let db = notes_for(&pool, "t1");

        let ids: Vec<i64> = db
            .notes
            .query()
            .order_by(Note::ID)
            .to_list()
            .await
            .unwrap()
            .iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(ids, [1, 2]);
        assert_eq!(db.notes.count().await.unwrap(), 2);
        assert!(db.notes.find(3).await.unwrap().is_none(), "soft-deleted");
        assert!(db.notes.find(4).await.unwrap().is_none(), "other tenant");
        assert_eq!(
            db.notes
                .query()
                .order_by_desc(Note::ID)
                .first_or_default()
                .await
                .unwrap()
                .map(|n| n.id),
            Some(2)
        );
        let streamed: Vec<i64> = db
            .notes
            .query()
            .stream()
            .map(|n| n.unwrap().id)
            .collect()
            .await;
        assert_eq!(streamed.len(), 2);
        let bodies: Vec<String> = db
            .notes
            .query()
            .select(Note::BODY)
            .order_by(Note::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(bodies, ["first", "second"]);

        let sql = db.notes.query().to_query_string().unwrap();
        let expected_tail = match pool.backend() {
            DbBackend::Sqlite => r#"WHERE "deleted_at" IS NULL AND "tenant" = ?"#,
            DbBackend::Postgres => r#"WHERE "deleted_at" IS NULL AND "tenant" = $1"#,
            DbBackend::Mysql => "WHERE `deleted_at` IS NULL AND `tenant` = ?",
            other => unreachable!("unexpected backend {other:?}"),
        };
        assert!(sql.ends_with(expected_tail), "{sql}");

        // Set-based writes are filtered too: other tenants' and deleted rows are untouched.
        let updated = db
            .notes
            .query()
            .execute_update(|s| {
                s.set(Note::BODY, "edited");
            })
            .await
            .unwrap();
        assert_eq!(updated, 2);
        assert_eq!(db.notes.query().execute_delete().await.unwrap(), 2);
        assert_eq!(raw_count(&pool).await, 2);
    })
    .await;
}

#[tokio::test]
async fn ignore_query_filters_bypasses_them() {
    common::for_each_backend(|test_db| async move {
        let pool = seeded_notes(&test_db).await;
        let db = notes_for(&pool, "t1");

        let all = db
            .notes
            .query()
            .ignore_query_filters()
            .count()
            .await
            .unwrap();
        assert_eq!(all, 4);
        let deleted = db
            .notes
            .query()
            .ignore_query_filters()
            .filter(Note::DELETED_AT.is_not_null())
            .select(Note::ID)
            .to_list::<i64>()
            .await
            .unwrap();
        assert_eq!(deleted, [3]);
    })
    .await;
}

#[tokio::test]
async fn tenants_see_only_their_rows() {
    common::for_each_backend(|test_db| async move {
        let pool = seeded_notes(&test_db).await;
        let t1 = notes_for(&pool, "t1");
        let t2 = notes_for(&pool, "t2");

        let t2_rows = t2.notes.to_list().await.unwrap();
        assert_eq!(t2_rows, [note(4, "t2", "other tenant")]);
        assert_eq!(t1.notes.count().await.unwrap(), 2);

        // The value is read when the query runs, and is shared by every handle of the context.
        t1.core().set_filter_value(TenantId("t2".to_string()));
        assert_eq!(t1.notes.clone().count().await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_missing_filter_value_fails_instead_of_leaking_rows() {
    common::for_each_backend(|test_db| async move {
        let pool = seeded_notes(&test_db).await;
        let db = NotesDb::new(DbContext::new(pool.clone())).unwrap();

        let listed = db.notes.to_list().await;
        assert!(matches!(listed, Err(DataError::InvalidEntity(m)) if m.contains("TenantId")));
        let streamed: Vec<_> = db.notes.query().stream().collect().await;
        assert!(matches!(
            streamed.as_slice(),
            [Err(DataError::InvalidEntity(_))]
        ));
        assert!(db.notes.query().execute_delete().await.is_err());
        assert_eq!(raw_count(&pool).await, 4);

        // Bypassing the filters does not need the value.
        assert_eq!(
            db.notes
                .query()
                .ignore_query_filters()
                .count()
                .await
                .unwrap(),
            4
        );
    })
    .await;
}

#[tokio::test]
async fn isolated_units_of_work_keep_filter_values() {
    common::for_each_backend(|test_db| async move {
        let pool = seeded_notes(&test_db).await;
        let db = notes_for(&pool, "t2");
        let count = db
            .core()
            .unit_of_work_new(|isolated| async move { isolated.set::<Note>().count().await })
            .await
            .unwrap();
        assert_eq!(count, 1);
    })
    .await;
}

#[test]
fn a_filter_for_an_entity_outside_the_model_is_rejected() {
    let mut model = ModelBuilder::new();
    model.has_query_filter::<Note>(|_| Ok(Note::DELETED_AT.is_null()));
    let err = model.build().unwrap_err();
    assert!(
        err.to_string().contains("query filter for table 'notes'"),
        "{err}"
    );
}

#[derive(Debug, Clone, PartialEq, Entity)]
#[entity(table = "docs")]
struct Doc {
    #[key]
    id: i64,
    title: String,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    deleted_at: Option<i64>,
}

fn doc(id: i64, title: &str) -> Doc {
    Doc {
        id,
        title: title.to_string(),
        created_at: None,
        updated_at: None,
        deleted_at: None,
    }
}

#[derive(rustnx_data::DbContext)]
struct DocsDb {
    docs: DbSet<Doc>,
}

impl OnModelCreating for DocsDb {
    fn on_model_creating(model: &mut ModelBuilder) {
        model.has_query_filter::<Doc>(|_| Ok(Doc::DELETED_AT.is_null()));
    }
}

/// Fills audit columns and turns deletes into soft deletes, at a fixed time.
struct Audit {
    now: i64,
}

impl SaveChangesInterceptor for Audit {
    fn before_save<'a>(&'a self, event: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
        Box::pin(async move {
            event.for_each_entry(|entry| {
                if entry.state() == EntityState::Deleted && entry.has_column("deleted_at") {
                    entry.set_state(EntityState::Modified)?;
                    entry.set("deleted_at", self.now)?;
                    return Ok(());
                }
                if entry.state() == EntityState::Added && entry.has_column("created_at") {
                    entry.set("created_at", self.now)?;
                }
                if entry.has_column("updated_at") {
                    entry.set("updated_at", self.now)?;
                }
                Ok(())
            })?;
            // `changes()` reflects the edits.
            assert!(
                event
                    .changes()
                    .iter()
                    .all(|change| change.state != EntityState::Deleted)
            );
            Ok(())
        })
    }
}

async fn docs_pool(test_db: &TestDb) -> DbPool {
    let pool = test_db.pool().await;
    DbContext::new(pool.clone())
        .execute_raw(
            "CREATE TABLE docs (id BIGINT PRIMARY KEY, title VARCHAR(255) NOT NULL, created_at BIGINT, updated_at BIGINT, deleted_at BIGINT)",
        )
        .await
        .unwrap();
    if pool.backend() == DbBackend::Sqlite {
        for sql in [
            "CREATE TABLE assigned (col TEXT NOT NULL)",
            "CREATE TRIGGER assigned_title AFTER UPDATE OF title ON docs BEGIN INSERT INTO assigned VALUES ('title'); END",
            "CREATE TRIGGER assigned_created AFTER UPDATE OF created_at ON docs BEGIN INSERT INTO assigned VALUES ('created_at'); END",
            "CREATE TRIGGER assigned_updated AFTER UPDATE OF updated_at ON docs BEGIN INSERT INTO assigned VALUES ('updated_at'); END",
            "CREATE TRIGGER assigned_deleted AFTER UPDATE OF deleted_at ON docs BEGIN INSERT INTO assigned VALUES ('deleted_at'); END",
        ] {
            DbContext::new(pool.clone()).execute_raw(sql).await.unwrap();
        }
    }
    pool
}

async fn assigned(db: &DbContext) -> Vec<String> {
    #[cfg(not(feature = "sqlite"))]
    {
        let _ = db;
        unreachable!("only called on SQLite")
    }
    #[cfg(feature = "sqlite")]
    {
        let mut columns: Vec<String> = sqlx::query_scalar("SELECT col FROM assigned")
            .fetch_all(db.pool().as_sqlite().expect("sqlite pool"))
            .await
            .unwrap();
        db.execute_raw("DELETE FROM assigned").await.unwrap();
        columns.sort();
        columns
    }
}

fn audited_docs(pool: &DbPool, now: i64) -> DocsDb {
    DocsDb::new(DbContext::new(pool.clone()).with_interceptor(Audit { now })).unwrap()
}

#[tokio::test]
async fn before_save_fills_audit_columns() {
    common::for_each_backend(|test_db| async move {
        let pool = docs_pool(&test_db).await;
        let is_sqlite = pool.backend() == DbBackend::Sqlite;
        let db = audited_docs(&pool, 100);
        db.docs.add(&doc(1, "draft"));
        db.core().save_changes().await.unwrap();

        let stored = db.docs.find_no_tracking(1).await.unwrap().unwrap();
        assert_eq!(
            (stored.created_at, stored.updated_at),
            (Some(100), Some(100))
        );

        // A later edit in a new context: only the changed column and updated_at are written.
        let db = audited_docs(&pool, 200);
        let mut loaded = db.docs.find(1).await.unwrap().unwrap();
        loaded.title = "final".to_string();
        db.docs.update(&loaded);
        db.core().save_changes().await.unwrap();
        if is_sqlite {
            assert_eq!(assigned(db.core()).await, ["title", "updated_at"]);
        }
        let stored = db.docs.find_no_tracking(1).await.unwrap().unwrap();
        assert_eq!(
            (stored.title.as_str(), stored.created_at, stored.updated_at),
            ("final", Some(100), Some(200))
        );
    })
    .await;
}

#[tokio::test]
async fn before_save_turns_deletes_into_soft_deletes() {
    common::for_each_backend(|test_db| async move {
        let pool = docs_pool(&test_db).await;
        let is_sqlite = pool.backend() == DbBackend::Sqlite;
        let db = audited_docs(&pool, 100);
        db.docs
            .upsert_many(&[doc(1, "keep"), doc(2, "remove")])
            .await
            .unwrap();

        let removed = db.docs.find(2).await.unwrap().unwrap();
        db.docs.remove(&removed);
        db.core().save_changes().await.unwrap();
        if is_sqlite {
            assert_eq!(assigned(db.core()).await, ["deleted_at"]);
        }

        // The row is kept, and the global filter hides it.
        assert_eq!(db.docs.count().await.unwrap(), 1);
        let all = db
            .docs
            .query()
            .ignore_query_filters()
            .order_by(Doc::ID)
            .to_list()
            .await
            .unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].deleted_at, Some(100));
    })
    .await;
}

#[tokio::test]
async fn entries_removed_by_key_cannot_become_soft_deletes() {
    common::for_each_backend(|test_db| async move {
        let pool = docs_pool(&test_db).await;
        let db = audited_docs(&pool, 100);
        db.docs.upsert(&doc(1, "doc")).await.unwrap();

        db.docs.remove_by_key(&1);
        let result = db.core().save_changes().await;
        assert!(
            matches!(result, Err(DataError::InvalidEntity(m)) if m.contains("Deleted to Modified"))
        );
        assert_eq!(
            db.docs
                .query()
                .ignore_query_filters()
                .count()
                .await
                .unwrap(),
            1
        );
    })
    .await;
}

/// Applies `edit` to each entry in `before_save` and stores the error it returns, if any.
struct Probe<F> {
    edit: F,
    error: Mutex<Option<String>>,
}

impl<F> SaveChangesInterceptor for Probe<F>
where
    F: Fn(&mut rustnx_data::EntityEntryMut<'_>) -> rustnx_data::Result<()> + Send + Sync + 'static,
{
    fn before_save<'a>(&'a self, event: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
        Box::pin(async move {
            if let Err(err) = event.for_each_entry(|entry| (self.edit)(entry)) {
                *self.error.lock().unwrap() = Some(err.to_string());
            }
            Ok(())
        })
    }
}

async fn probe_error<F>(pool: &DbPool, edit: F) -> Option<String>
where
    F: Fn(&mut rustnx_data::EntityEntryMut<'_>) -> rustnx_data::Result<()> + Send + Sync + 'static,
{
    let probe = Arc::new(Probe {
        edit,
        error: Mutex::new(None),
    });
    struct Shared<F>(Arc<Probe<F>>);
    impl<F> SaveChangesInterceptor for Shared<F>
    where
        F: Fn(&mut rustnx_data::EntityEntryMut<'_>) -> rustnx_data::Result<()>
            + Send
            + Sync
            + 'static,
    {
        fn before_save<'a>(&'a self, event: &'a SaveChangesEvent<'a>) -> InterceptorFuture<'a> {
            self.0.before_save(event)
        }
    }
    let db = DbContext::new(pool.clone()).with_interceptor(Shared(probe.clone()));
    db.execute_raw("DELETE FROM docs").await.unwrap();
    db.set::<Doc>().add(&doc(1, "doc"));
    db.save_changes().await.unwrap();
    probe.error.lock().unwrap().clone()
}

#[tokio::test]
async fn entry_edits_are_validated() {
    common::for_each_backend(|test_db| async move {
        let pool = docs_pool(&test_db).await;
        assert!(probe_error(&pool, |e| e.set("title", "ok")).await.is_none());
        assert!(
            probe_error(&pool, |e| e.set("missing", 1))
                .await
                .unwrap()
                .contains("no mapped column 'missing'")
        );
        assert!(
            probe_error(&pool, |e| e.set("id", 2))
                .await
                .unwrap()
                .contains("part of the key")
        );
        assert!(
            probe_error(&pool, |e| e.set_column(Note::BODY, "x"))
                .await
                .unwrap()
                .contains("is not a")
        );
        assert!(
            probe_error(&pool, |e| e.set_column(Doc::TITLE, "typed"))
                .await
                .is_none()
        );
        assert!(
            probe_error(&pool, |e| e.set_state(EntityState::Unchanged))
                .await
                .unwrap()
                .contains("from Added to Unchanged")
        );
    })
    .await;
}
