#![allow(dead_code)]

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustnx_data::{DbBackend, DbContext, DbContextOptions, DbPool};

static NEXT_DB_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestBackend {
    Sqlite,
    Postgres,
    Mysql,
}

impl TestBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
        }
    }

    pub fn as_db_backend(self) -> DbBackend {
        match self {
            Self::Sqlite => DbBackend::Sqlite,
            Self::Postgres => DbBackend::Postgres,
            Self::Mysql => DbBackend::Mysql,
        }
    }

    pub fn is_enabled(self) -> bool {
        match self {
            Self::Sqlite => cfg!(feature = "sqlite"),
            Self::Postgres => cfg!(feature = "postgres"),
            Self::Mysql => cfg!(feature = "mysql"),
        }
    }
}

pub fn configured_backends() -> Vec<TestBackend> {
    let raw = std::env::var("RUSTNX_TEST_DATABASES").unwrap_or_default();
    let names: Vec<&str> = if raw.trim().is_empty() {
        vec!["sqlite"]
    } else {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    };

    let mut backends = Vec::new();
    for name in names {
        let backend = match name.to_ascii_lowercase().as_str() {
            "sqlite" => TestBackend::Sqlite,
            "postgres" | "postgresql" => TestBackend::Postgres,
            "mysql" => TestBackend::Mysql,
            other => panic!(
                "unknown backend `{other}` in RUSTNX_TEST_DATABASES (expected sqlite, postgres, mysql)"
            ),
        };
        if backend.is_enabled() && !backends.contains(&backend) {
            backends.push(backend);
        }
    }
    backends
}

pub struct TestDb {
    backend: TestBackend,
    connection_string: String,
    admin_url: Option<String>,
    db_name: Option<String>,
}

impl TestDb {
    pub async fn create(backend: TestBackend) -> Self {
        match backend {
            TestBackend::Sqlite => Self {
                backend,
                connection_string: "sqlite::memory:".to_string(),
                admin_url: None,
                db_name: None,
            },
            TestBackend::Postgres => {
                let admin_url = std::env::var("DATABASE_URL_POSTGRES").expect(
                    "DATABASE_URL_POSTGRES must be set when `postgres` is in RUSTNX_TEST_DATABASES",
                );
                let db_name = unique_db_name();
                let admin_pool = connect_admin(&admin_url).await;
                admin_pool
                    .execute_raw(&format!("CREATE DATABASE \"{db_name}\""))
                    .await
                    .expect("create postgres test database");
                admin_pool.close().await;
                let connection_string = replace_url_database(&admin_url, &db_name);
                Self {
                    backend,
                    connection_string,
                    admin_url: Some(admin_url),
                    db_name: Some(db_name),
                }
            }
            TestBackend::Mysql => {
                let admin_url = std::env::var("DATABASE_URL_MYSQL").expect(
                    "DATABASE_URL_MYSQL must be set when `mysql` is in RUSTNX_TEST_DATABASES",
                );
                let db_name = unique_db_name();
                let admin_pool = connect_admin(&admin_url).await;
                admin_pool
                    .execute_raw(&format!("CREATE DATABASE `{db_name}`"))
                    .await
                    .expect("create mysql test database");
                admin_pool.close().await;
                let connection_string = replace_url_database(&admin_url, &db_name);
                Self {
                    backend,
                    connection_string,
                    admin_url: Some(admin_url),
                    db_name: Some(db_name),
                }
            }
        }
    }

    pub fn backend(&self) -> TestBackend {
        self.backend
    }

    pub fn connection_string(&self) -> &str {
        &self.connection_string
    }

    pub fn options(&self) -> DbContextOptions {
        DbContextOptions::new(self.connection_string.clone())
    }

    pub async fn pool(&self) -> DbPool {
        DbPool::connect(&self.options())
            .await
            .unwrap_or_else(|err| panic!("connect {} test pool: {err}", self.backend.name()))
    }

    pub async fn context(&self) -> DbContext {
        DbContext::new(self.pool().await)
    }

    pub async fn cleanup(&self) {
        let (Some(admin_url), Some(db_name)) = (&self.admin_url, &self.db_name) else {
            return;
        };
        let admin_pool = connect_admin(admin_url).await;
        let sql = match self.backend {
            TestBackend::Postgres => format!("DROP DATABASE IF EXISTS \"{db_name}\" WITH (FORCE)"),
            TestBackend::Mysql => format!("DROP DATABASE IF EXISTS `{db_name}`"),
            TestBackend::Sqlite => return,
        };
        let _ = admin_pool.execute_raw(&sql).await;
        admin_pool.close().await;
    }
}

pub async fn for_each_backend<F, Fut>(f: F)
where
    F: Fn(Arc<TestDb>) -> Fut,
    Fut: Future<Output = ()>,
{
    for backend in configured_backends() {
        let db = Arc::new(TestDb::create(backend).await);
        f(Arc::clone(&db)).await;
        db.cleanup().await;
    }
}

async fn connect_admin(url: &str) -> DbPool {
    let mut options = DbContextOptions::new(url.to_string());
    options.max_connections = 1;
    options.min_connections = 1;
    DbPool::connect(&options)
        .await
        .unwrap_or_else(|err| panic!("connect admin database `{url}`: {err}"))
}

fn unique_db_name() -> String {
    let id = NEXT_DB_ID.fetch_add(1, Ordering::Relaxed);
    format!("rsnx_t_{}_{}", std::process::id(), id)
}

fn replace_url_database(url: &str, db_name: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (url, None),
    };
    let scheme_end = base.find("://").expect("database URL must contain ://") + 3;
    let prefix = match base[scheme_end..].rfind('/') {
        Some(idx) => &base[..scheme_end + idx],
        None => base,
    };
    match query {
        Some(q) => format!("{prefix}/{db_name}?{q}"),
        None => format!("{prefix}/{db_name}"),
    }
}
