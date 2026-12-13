use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    str::FromStr,
};

use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

type BackupResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub async fn create_snapshot(pool: &SqlitePool, destination: &Path) -> BackupResult<()> {
    if destination.exists() {
        return Err(format!("Destination already exists: {}", destination.display()).into());
    }
    if let Some(parent) = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let result = sqlx::query("VACUUM INTO ?")
        .bind(destination.to_string_lossy().as_ref())
        .execute(pool)
        .await;
    if let Err(error) = result {
        let _ = fs::remove_file(destination);
        return Err(error.into());
    }
    if let Err(error) = restrict_permissions(destination) {
        let _ = fs::remove_file(destination);
        return Err(error);
    }
    if let Err(error) = check_snapshot(destination).await {
        let _ = fs::remove_file(destination);
        return Err(error);
    }
    Ok(())
}

pub async fn check_snapshot(path: &Path) -> BackupResult<()> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let result: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&pool)
        .await?;
    pool.close().await;
    if result != "ok" {
        return Err(format!("SQLite integrity check failed: {result}").into());
    }
    Ok(())
}

pub async fn restore_snapshot(source: &Path, database_url: &str) -> BackupResult<PathBuf> {
    check_snapshot(source).await?;
    let target = database_path(database_url)?;
    if source == target {
        return Err("Snapshot and database paths must be different.".into());
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let staged = target.with_extension("restore.tmp");
    if staged.exists() {
        return Err(format!("Restore staging path already exists: {}", staged.display()).into());
    }
    fs::copy(source, &staged)?;
    let permissions = fs::metadata(&target)
        .map(|metadata| metadata.permissions())
        .or_else(|_| fs::metadata(source).map(|metadata| metadata.permissions()))?;
    fs::set_permissions(&staged, permissions)?;
    if let Err(error) = check_snapshot(&staged).await {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    let wal = PathBuf::from(format!("{}-wal", target.display()));
    let shm = PathBuf::from(format!("{}-shm", target.display()));
    if wal.exists() {
        fs::remove_file(wal)?;
    }
    if shm.exists() {
        fs::remove_file(shm)?;
    }
    fs::rename(&staged, &target)?;
    check_snapshot(&target).await?;
    Ok(target)
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> BackupResult<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> BackupResult<()> {
    Ok(())
}

pub fn database_path(database_url: &str) -> BackupResult<PathBuf> {
    let sqlite_url = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))
        .ok_or("Restore requires a SQLite DATABASE_URL.")?;
    let (raw, query) = sqlite_url.split_once('?').unwrap_or((sqlite_url, ""));
    if raw.is_empty() || raw == ":memory:" || raw.starts_with("file:") {
        return Err("Restore requires a file-backed SQLite DATABASE_URL.".into());
    }
    if url::form_urlencoded::parse(query.as_bytes()).any(|(key, value)| {
        key.eq_ignore_ascii_case("mode") && value.eq_ignore_ascii_case("memory")
    }) {
        return Err("Restore requires a file-backed SQLite DATABASE_URL.".into());
    }
    let decoded = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| "DATABASE_URL contains an invalid path encoding")?;
    Ok(PathBuf::from(decoded.as_ref()))
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn open_pool(database_url: &str) -> BackupResult<SqlitePool> {
    let options = SqliteConnectOptions::from_str(database_url)?;
    Ok(SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?)
}

pub async fn open_existing_pool(database_url: &str) -> BackupResult<SqlitePool> {
    let options = SqliteConnectOptions::from_str(database_url)?.create_if_missing(false);
    Ok(SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?)
}
