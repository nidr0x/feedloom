#[path = "../db_backup.rs"]
mod db_backup;

use std::{env, error::Error, path::Path};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let _ = dotenvy::dotenv();
    let mut args = env::args().skip(1);
    let command = args.next().ok_or(
        "Usage: feedloom-db backup <output.sqlite> | check <backup.sqlite> | restore <backup.sqlite>",
    )?;
    match command.as_str() {
        "backup" => {
            let destination = args
                .next()
                .ok_or("Usage: feedloom-db backup <output.sqlite>")?;
            let database_url = env::var("DATABASE_URL")
                .unwrap_or_else(|_| "sqlite://reader.db?mode=rwc".to_owned());
            if database_url.starts_with("postgres://") || database_url.starts_with("postgresql://") {
                return Err("feedloom-db only supports SQLite databases; use pg_dump or CloudNativePG backups for PostgreSQL.".into());
            }
            let source_path = db_backup::database_path(&database_url)?;
            if !source_path.is_file() {
                return Err(format!(
                    "SQLite source database does not exist: {}",
                    source_path.display()
                )
                .into());
            }
            let pool = db_backup::open_existing_pool(&database_url).await?;
            let has_reader_schema: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'users'",
            )
            .fetch_optional(&pool)
            .await?;
            if has_reader_schema.is_none() {
                pool.close().await;
                return Err(
                    "The configured SQLite file is not an initialized Feedloom database.".into(),
                );
            }
            db_backup::create_snapshot(&pool, Path::new(&destination)).await?;
            pool.close().await;
            println!("Backup created and validated: {destination}");
        }
        "check" => {
            let source = args
                .next()
                .ok_or("Usage: feedloom-db check <backup.sqlite>")?;
            db_backup::check_snapshot(Path::new(&source)).await?;
            println!("SQLite integrity check passed: {source}");
        }
        "restore" => {
            let source = args
                .next()
                .ok_or("Usage: feedloom-db restore <backup.sqlite>")?;
            let database_url = env::var("DATABASE_URL")
                .unwrap_or_else(|_| "sqlite://reader.db?mode=rwc".to_owned());
            if database_url.starts_with("postgres://") || database_url.starts_with("postgresql://") {
                return Err("feedloom-db only supports SQLite databases; use pg_restore or CloudNativePG recovery for PostgreSQL.".into());
            }
            let target = db_backup::restore_snapshot(Path::new(&source), &database_url).await?;
            println!(
                "Database restored from validated snapshot: {}",
                target.display()
            );
        }
        _ => {
            return Err(
                "Usage: feedloom-db backup <output.sqlite> | check <backup.sqlite> | restore <backup.sqlite>"
                    .into(),
            );
        }
    }
    Ok(())
}
