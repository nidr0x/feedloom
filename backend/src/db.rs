#![allow(dead_code, unused_macros, unused_imports)]

use std::{error::Error, str::FromStr, time::Duration};

use sqlx::{
    PgConnection, PgPool, Postgres, Sqlite, SqliteConnection, SqlitePool,
    postgres::PgPoolOptions,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbKind {
    Sqlite,
    Postgres,
}

#[derive(Clone)]
pub enum DbPool {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

pub enum DbTx<'a> {
    Sqlite(sqlx::Transaction<'a, Sqlite>),
    Postgres(sqlx::Transaction<'a, Postgres>),
}

pub enum DbRef<'a> {
    SqlitePool(&'a SqlitePool),
    PostgresPool(&'a PgPool),
    SqliteConn(&'a mut SqliteConnection),
    PostgresConn(&'a mut PgConnection),
}

pub trait IntoDbRef<'a> {
    fn into_db_ref(self) -> DbRef<'a>;
}

impl<'a> IntoDbRef<'a> for &'a DbPool {
    fn into_db_ref(self) -> DbRef<'a> {
        match self {
            DbPool::Sqlite(pool) => DbRef::SqlitePool(pool),
            DbPool::Postgres(pool) => DbRef::PostgresPool(pool),
        }
    }
}

impl<'a, 't> IntoDbRef<'a> for &'a mut DbTx<'t> {
    fn into_db_ref(self) -> DbRef<'a> {
        match self {
            DbTx::Sqlite(tx) => DbRef::SqliteConn(tx),
            DbTx::Postgres(tx) => DbRef::PostgresConn(tx),
        }
    }
}

pub fn detect_kind(database_url: &str) -> DbKind {
    if database_url.starts_with("postgres://") || database_url.starts_with("postgresql://") {
        DbKind::Postgres
    } else {
        DbKind::Sqlite
    }
}

pub async fn connect(database_url: &str, max_connections: u32) -> Result<DbPool, Box<dyn Error>> {
    match detect_kind(database_url) {
        DbKind::Postgres => {
            let pool = PgPoolOptions::new()
                .max_connections(max_connections)
                .connect(database_url)
                .await?;
            sqlx::migrate!("./migrations_postgres").run(&pool).await?;
            Ok(DbPool::Postgres(pool))
        }
        DbKind::Sqlite => {
            let options = SqliteConnectOptions::from_str(database_url)?
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5))
                .foreign_keys(true);
            let pool = SqlitePoolOptions::new()
                .max_connections(max_connections)
                .connect_with(options)
                .await?;
            sqlx::migrate!("./migrations").run(&pool).await?;
            Ok(DbPool::Sqlite(pool))
        }
    }
}

impl DbPool {
    pub fn kind(&self) -> DbKind {
        match self {
            DbPool::Sqlite(_) => DbKind::Sqlite,
            DbPool::Postgres(_) => DbKind::Postgres,
        }
    }

    pub async fn begin(&self) -> Result<DbTx<'_>, sqlx::Error> {
        match self {
            DbPool::Sqlite(pool) => Ok(DbTx::Sqlite(pool.begin().await?)),
            DbPool::Postgres(pool) => Ok(DbTx::Postgres(pool.begin().await?)),
        }
    }

    #[cfg(test)]
    pub fn as_sqlite(&self) -> &SqlitePool {
        match self {
            DbPool::Sqlite(pool) => pool,
            DbPool::Postgres(_) => panic!("Expected SQLite pool in test helper"),
        }
    }
}

impl<'a> DbTx<'a> {
    pub fn kind(&self) -> DbKind {
        match self {
            DbTx::Sqlite(_) => DbKind::Sqlite,
            DbTx::Postgres(_) => DbKind::Postgres,
        }
    }

    pub async fn commit(self) -> Result<(), sqlx::Error> {
        match self {
            DbTx::Sqlite(tx) => tx.commit().await,
            DbTx::Postgres(tx) => tx.commit().await,
        }
    }
}

macro_rules! db_execute {
    ($target:expr, $sql:expr $(, $arg:expr)* $(,)?) => {{
        match $crate::db::IntoDbRef::into_db_ref($target) {
            $crate::db::DbRef::SqlitePool(pool) => {
                sqlx::query($sql)$(.bind($arg))*.execute(pool).await.map(|r| r.rows_affected())
            }
            $crate::db::DbRef::PostgresPool(pool) => {
                sqlx::query($sql)$(.bind($arg))*.execute(pool).await.map(|r| r.rows_affected())
            }
            $crate::db::DbRef::SqliteConn(conn) => {
                sqlx::query($sql)$(.bind($arg))*.execute(conn).await.map(|r| r.rows_affected())
            }
            $crate::db::DbRef::PostgresConn(conn) => {
                sqlx::query($sql)$(.bind($arg))*.execute(conn).await.map(|r| r.rows_affected())
            }
        }
    }};
}

macro_rules! db_fetch_one {
    ($target:expr, $ty:ty, $sql:expr $(, $arg:expr)* $(,)?) => {{
        match $crate::db::IntoDbRef::into_db_ref($target) {
            $crate::db::DbRef::SqlitePool(pool) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_one(pool).await
            }
            $crate::db::DbRef::PostgresPool(pool) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_one(pool).await
            }
            $crate::db::DbRef::SqliteConn(conn) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_one(conn).await
            }
            $crate::db::DbRef::PostgresConn(conn) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_one(conn).await
            }
        }
    }};
}

macro_rules! db_fetch_optional {
    ($target:expr, $ty:ty, $sql:expr $(, $arg:expr)* $(,)?) => {{
        match $crate::db::IntoDbRef::into_db_ref($target) {
            $crate::db::DbRef::SqlitePool(pool) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(pool).await
            }
            $crate::db::DbRef::PostgresPool(pool) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(pool).await
            }
            $crate::db::DbRef::SqliteConn(conn) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(conn).await
            }
            $crate::db::DbRef::PostgresConn(conn) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(conn).await
            }
        }
    }};
}

macro_rules! db_fetch_all {
    ($target:expr, $ty:ty, $sql:expr $(, $arg:expr)* $(,)?) => {{
        match $crate::db::IntoDbRef::into_db_ref($target) {
            $crate::db::DbRef::SqlitePool(pool) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_all(pool).await
            }
            $crate::db::DbRef::PostgresPool(pool) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_all(pool).await
            }
            $crate::db::DbRef::SqliteConn(conn) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_all(conn).await
            }
            $crate::db::DbRef::PostgresConn(conn) => {
                sqlx::query_as::<_, $ty>($sql)$(.bind($arg))*.fetch_all(conn).await
            }
        }
    }};
}

macro_rules! db_fetch_scalar {
    ($target:expr, $ty:ty, $sql:expr $(, $arg:expr)* $(,)?) => {{
        match $crate::db::IntoDbRef::into_db_ref($target) {
            $crate::db::DbRef::SqlitePool(pool) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_one(pool).await
            }
            $crate::db::DbRef::PostgresPool(pool) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_one(pool).await
            }
            $crate::db::DbRef::SqliteConn(conn) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_one(conn).await
            }
            $crate::db::DbRef::PostgresConn(conn) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_one(conn).await
            }
        }
    }};
}

macro_rules! db_fetch_optional_scalar {
    ($target:expr, $ty:ty, $sql:expr $(, $arg:expr)* $(,)?) => {{
        match $crate::db::IntoDbRef::into_db_ref($target) {
            $crate::db::DbRef::SqlitePool(pool) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(pool).await
            }
            $crate::db::DbRef::PostgresPool(pool) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(pool).await
            }
            $crate::db::DbRef::SqliteConn(conn) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(conn).await
            }
            $crate::db::DbRef::PostgresConn(conn) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_optional(conn).await
            }
        }
    }};
}

macro_rules! db_fetch_all_scalar {
    ($target:expr, $ty:ty, $sql:expr $(, $arg:expr)* $(,)?) => {{
        match $crate::db::IntoDbRef::into_db_ref($target) {
            $crate::db::DbRef::SqlitePool(pool) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_all(pool).await
            }
            $crate::db::DbRef::PostgresPool(pool) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_all(pool).await
            }
            $crate::db::DbRef::SqliteConn(conn) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_all(conn).await
            }
            $crate::db::DbRef::PostgresConn(conn) => {
                sqlx::query_scalar::<_, $ty>($sql)$(.bind($arg))*.fetch_all(conn).await
            }
        }
    }};
}

pub(crate) use {
    db_execute, db_fetch_all, db_fetch_all_scalar, db_fetch_one, db_fetch_optional,
    db_fetch_optional_scalar, db_fetch_scalar,
};
