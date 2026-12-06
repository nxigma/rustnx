use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use rustnx_data_build::generate_to;

fn temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rustnx_data_build_{label}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn generates_sorted_registry_with_rust_and_embedded_sql_migrations() {
    let dir = temp_dir("gen");
    let migrations = dir.join("migrations");
    fs::create_dir_all(&migrations).unwrap();

    fs::write(
        migrations.join("0002_create_orders.up.sql"),
        "CREATE TABLE orders (id INT);",
    )
    .unwrap();
    fs::write(
        migrations.join("0002_create_orders.down.sql"),
        "DROP TABLE orders;",
    )
    .unwrap();
    fs::write(
        migrations.join("0001_create_users.rs"),
        "pub struct Migration;\n",
    )
    .unwrap();

    let out = dir.join("migration_registry.rs");
    generate_to(&migrations, &out, false).unwrap();

    let generated = fs::read_to_string(&out).unwrap();
    assert!(generated.contains("#[path ="));
    assert!(generated.contains("pub mod m_0001_create_users;"));
    assert!(generated.contains("Box::new(m_0001_create_users::Migration)"));
    assert!(generated.contains("SqlFileMigration::embedded(\"0002_create_orders\""));
    assert!(generated.contains("version: \"0001\", name: \"create_users\""));
    assert!(generated.contains("version: \"0002\", name: \"create_orders\""));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_duplicate_migration_versions_at_build_time() {
    let dir = temp_dir("dup");
    let migrations = dir.join("migrations");
    fs::create_dir_all(&migrations).unwrap();

    fs::write(
        migrations.join("0001_create_users.rs"),
        "pub struct Migration;\n",
    )
    .unwrap();
    fs::write(
        migrations.join("0001_create_products.rs"),
        "pub struct Migration;\n",
    )
    .unwrap();

    let out = dir.join("migration_registry.rs");
    let err = generate_to(&migrations, &out, false).unwrap_err();
    assert!(err.contains("duplicate migration version '0001'"));

    let _ = fs::remove_dir_all(&dir);
}
