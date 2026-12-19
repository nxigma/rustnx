#![cfg(feature = "data-sqlite")]

//! The data derives, configuration, and typed queries work through `rustnx::data`.
//! (A crate that depends only on `rustnx` resolves the generated paths to `::rustnx::data`.)

use rustnx::data::{
    DataServiceCollectionExt, DbSet, Entity, EntityTypeBuilder, EntityTypeConfiguration, FromRow,
};
use rustnx::hosting::ServiceCollection;

#[derive(Clone, Debug, PartialEq, Entity)]
#[entity(table = "notes")]
struct Note {
    #[key]
    id: i64,
    title: String,
}

impl EntityTypeConfiguration for Note {
    fn configure(builder: &mut EntityTypeBuilder<Self>) {
        builder.property(Self::TITLE).has_max_length(80);
    }
}

#[derive(rustnx::data::DbContext)]
struct NotesDbContext {
    notes: DbSet<Note>,
}

#[derive(Debug, PartialEq, FromRow)]
struct NoteTitle {
    title: String,
}

#[tokio::test]
async fn derives_resolve_through_the_facade() {
    let mut services = ServiceCollection::new();
    services.add_db_context::<NotesDbContext>(|options| {
        options.connection_string = "sqlite::memory:".to_string();
    });
    let provider = services.build();
    let scope = provider.create_scope();
    let db = scope.get::<NotesDbContext>().unwrap();

    db.core()
        .execute_raw("CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL)")
        .await
        .unwrap();
    db.notes.add(&Note {
        id: 1,
        title: "hello".to_string(),
    });
    db.core().save_changes().await.unwrap();

    let titles: Vec<NoteTitle> = db
        .notes
        .query()
        .select(Note::TITLE)
        .to_list()
        .await
        .unwrap();
    assert_eq!(
        titles,
        [NoteTitle {
            title: "hello".to_string()
        }]
    );
    assert!(db.model().unwrap().entity("notes").is_some());
}
