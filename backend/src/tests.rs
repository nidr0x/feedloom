use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request},
    response::Response,
};
use serde::de::DeserializeOwned;
use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};
use tower::ServiceExt;

struct TestEnvironment {
    app: Router,
    pool: SqlitePool,
}

impl TestEnvironment {
    fn db(&self) -> DbPool {
        DbPool::Sqlite(self.pool.clone())
    }
}

async fn test_environment() -> TestEnvironment {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("open in-memory SQLite");
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("apply migrations");
    let http = reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .expect("build HTTP client");
    let public_url = Url::parse("http://localhost:5173").unwrap();
    let db = DbPool::Sqlite(pool.clone());
    let mcp_service = build_mcp_service(db.clone(), &public_url, None);
    let app = app_router(AppState {
        pool: db,
        oidc: None,
        local_user_id: None,
        http,
        public_origin: "http://localhost:5173".to_owned(),
        cookie_secure: false,
        poll_minutes: 20,
        mcp_remote_enabled: true,
        mcp_service,
    });
    TestEnvironment { app, pool }
}

#[test]
fn oidc_and_remote_local_auth_are_disabled_by_default() {
    assert_eq!(parse_bool_setting(None, false), Ok(false));
    assert_eq!(parse_bool_setting(Some("true"), false), Ok(true));
    assert_eq!(parse_bool_setting(Some("FALSE"), true), Ok(false));
    assert!(parse_bool_setting(Some("enabled"), false).is_err());

    let local_url = Url::parse("http://localhost:5173").unwrap();
    let loopback_ip = "127.0.0.1".parse::<IpAddr>().unwrap();
    let remote_ip = "0.0.0.0".parse::<IpAddr>().unwrap();
    let public_url = Url::parse("https://reader.example.com").unwrap();
    assert!(validate_local_auth_network(loopback_ip, &local_url, false).is_ok());
    assert!(validate_local_auth_network(remote_ip, &local_url, false).is_err());
    assert!(validate_local_auth_network(loopback_ip, &public_url, false).is_err());
    assert!(validate_local_auth_network(remote_ip, &public_url, true).is_ok());
}

#[tokio::test]
async fn local_mode_authenticates_the_persistent_local_account_without_oidc() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("open in-memory SQLite");
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("apply migrations");
    let db = DbPool::Sqlite(pool.clone());
    let user_id = ensure_local_user(&db).await.expect("create local user");
    let http = reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .expect("build HTTP client");
    let public_url = Url::parse("http://localhost:5173").unwrap();
    let mcp_service = build_mcp_service(db.clone(), &public_url, None);
    let app = app_router(AppState {
        pool: db,
        oidc: None,
        local_user_id: Some(user_id),
        http,
        public_origin: "http://localhost:5173".to_owned(),
        cookie_secure: false,
        poll_minutes: 20,
        mcp_remote_enabled: true,
        mcp_service,
    });

    let session_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/session")
                .body(Body::empty())
                .expect("build session request"),
        )
        .await
        .expect("load local session");
    assert_eq!(session_response.status(), StatusCode::OK);
    let session: serde_json::Value = response_json(session_response).await;
    assert_eq!(session["authenticated"], true);
    assert_eq!(session["oidc_configured"], false);
    assert_eq!(session["user"]["subject"], "default");

    let preferences_response = app
        .oneshot(request(
            Method::GET,
            "/api/preferences",
            "unused-cookie",
            None,
        ))
        .await
        .expect("load local preferences");
    assert_eq!(preferences_response.status(), StatusCode::OK);
}

#[tokio::test]
async fn feed_view_preferences_are_persisted_per_account_and_validated() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "view-owner").await;
    let (other_user_id, other_token) = add_user(&env.pool, "view-other").await;
    let feed_id = subscribe(
        &env.pool,
        user_id,
        "https://example.com/view-preferences.xml",
        "View preferences feed",
    )
    .await;
    sqlx::query(
        "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(other_user_id)
    .bind(&feed_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("subscribe second account to shared feed");

    let saved = env
        .app
        .clone()
        .oneshot(request(
            Method::PUT,
            &format!("/api/feeds/{feed_id}/view"),
            &token,
            Some(r#"{"layout_mode":"cards","layout_density":"compact"}"#.to_owned()),
        ))
        .await
        .expect("save feed view settings");
    assert_eq!(saved.status(), StatusCode::OK);

    let own_feeds = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/feeds", &token, None))
        .await
        .expect("list owner feeds");
    let own_feeds: Vec<serde_json::Value> = response_json(own_feeds).await;
    assert_eq!(own_feeds[0]["layout_mode"], "cards");
    assert_eq!(own_feeds[0]["layout_density"], "compact");

    let other_feeds = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/feeds", &other_token, None))
        .await
        .expect("list second account feeds");
    let other_feeds: Vec<serde_json::Value> = response_json(other_feeds).await;
    assert!(other_feeds[0]["layout_mode"].is_null());
    assert!(other_feeds[0]["layout_density"].is_null());

    let invalid = env
        .app
        .oneshot(request(
            Method::PUT,
            &format!("/api/feeds/{feed_id}/view"),
            &token,
            Some(r#"{"layout_mode":"unknown","layout_density":"wide"}"#.to_owned()),
        ))
        .await
        .expect("reject invalid feed view settings");
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

async fn add_user(pool: &SqlitePool, subject: &str) -> (i64, String) {
    let user_id = sqlx::query(
        "INSERT INTO users (issuer, subject, created_at) VALUES ('https://issuer.test', ?, ?)",
    )
    .bind(subject)
    .bind(now())
    .execute(pool)
    .await
    .expect("insert test user")
    .last_insert_rowid();
    let token = format!("test-session-{subject}");
    sqlx::query("INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?, ?, ?)")
        .bind(session_hash(&token))
        .bind(user_id)
        .bind(now() + 86_400)
        .execute(pool)
        .await
        .expect("insert test session");
    (user_id, token)
}

async fn subscribe(pool: &SqlitePool, user_id: i64, url: &str, title: &str) -> String {
    let feed_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO feeds (id, url, title) VALUES (?, ?, ?)")
        .bind(&feed_id)
        .bind(url)
        .bind(title)
        .execute(pool)
        .await
        .expect("insert test feed");
    sqlx::query(
        "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(&feed_id)
    .bind(now())
    .execute(pool)
    .await
    .expect("insert test subscription");
    feed_id
}

fn request(method: Method, uri: &str, token: &str, body: Option<String>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", format!("{SESSION_COOKIE}={token}"))
        .header("origin", "http://localhost:5173")
        .header("content-type", "application/json");
    let body = body.map(Body::from).unwrap_or_else(Body::empty);
    builder.body(body).expect("build test request")
}

async fn response_json<T: DeserializeOwned>(response: Response) -> T {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read response body");
    serde_json::from_slice(&bytes).expect("decode JSON response")
}

#[tokio::test]
async fn migrations_enable_full_text_search_pagination_and_private_fetch_blocking() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "search-user").await;
    let feed_id = subscribe(
        &env.pool,
        user_id,
        "https://example.com/search.xml",
        "Search Feed",
    )
    .await;
    let old_date = (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc3339();
    let new_date = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
    persist_entries(
        &env.db(),
        &feed_id,
        vec![
            ParsedEntry {
                guid: "older".to_owned(),
                url: Some("https://example.com/older".to_owned()),
                title: "Older story".to_owned(),
                author: None,
                summary: Some("An ordinary summary".to_owned()),
                content_html: None,
                media_url: None,
            media_type: None,
            published_at: Some(old_date),
            },
            ParsedEntry {
                guid: "newer".to_owned(),
                url: Some("http://127.0.0.1/admin".to_owned()),
                title: "Newer story".to_owned(),
                author: None,
                summary: None,
                content_html: None,
                media_url: None,
            media_type: None,
            published_at: Some(new_date),
            },
        ],
    )
    .await
    .expect("persist test entries");
    let older_id: String =
        sqlx::query_scalar("SELECT id FROM entries WHERE feed_id = ? AND guid = 'older'")
            .bind(&feed_id)
            .fetch_one(&env.pool)
            .await
            .expect("find older entry");
    let newer_id: String =
        sqlx::query_scalar("SELECT id FROM entries WHERE feed_id = ? AND guid = 'newer'")
            .bind(&feed_id)
            .fetch_one(&env.pool)
            .await
            .expect("find newer entry");
    sqlx::query(
        "INSERT INTO article_extractions (entry_id, content_html, fetched_at) VALUES (?, '<p>quartzneedle extracted article text</p>', ?)",
    )
    .bind(&older_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("insert extracted article text");

    let search_response = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=all&q=quartzneedle",
            &token,
            None,
        ))
        .await
        .expect("search request");
    assert_eq!(search_response.status(), StatusCode::OK);
    let results: Vec<serde_json::Value> = response_json(search_response).await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["id"], older_id);
    assert!(
        results[0]["full_text_html"]
            .as_str()
            .unwrap()
            .contains("quartzneedle")
    );

    let page_response = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=all&limit=1&offset=1",
            &token,
            None,
        ))
        .await
        .expect("pagination request");
    let page: Vec<serde_json::Value> = response_json(page_response).await;
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["title"], "Older story");

    let after = (chrono::Utc::now() - chrono::Duration::hours(36)).to_rfc3339();
    let encoded_after = url::form_urlencoded::byte_serialize(after.as_bytes()).collect::<String>();
    let date_response = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            &format!("/api/entries?state=all&after={encoded_after}"),
            &token,
            None,
        ))
        .await
        .expect("date filter request");
    let dated: Vec<serde_json::Value> = response_json(date_response).await;
    assert_eq!(dated.len(), 1);
    assert_eq!(dated[0]["title"], "Newer story");

    let extraction_response = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            &format!("/api/entries/{newer_id}/extract"),
            &token,
            None,
        ))
        .await
        .expect("private extraction request");
    assert_eq!(extraction_response.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn opml_preview_reports_duplicates_invalid_urls_and_imports_new_feeds() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "opml-user").await;
    subscribe(
        &env.pool,
        user_id,
        "https://example.com/existing.xml",
        "Existing",
    )
    .await;
    let opml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <opml version="2.0"><head><title>Test</title></head><body>
          <outline text="Technology" title="Technology">
            <outline type="rss" text="Rust News" title="Rust News" xmlUrl="https://example.net/rust.xml" />
            <outline type="rss" text="Existing" title="Existing" xmlUrl="https://example.com/existing.xml" />
            <outline type="rss" text="Invalid" title="Invalid" xmlUrl="ftp://example.org/feed.xml" />
          </outline>
        </body></opml>"#;
    let preview = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/opml/preview",
            &token,
            Some(opml.to_owned()),
        ))
        .await
        .expect("OPML preview request");
    assert_eq!(preview.status(), StatusCode::OK);
    let preview: serde_json::Value = response_json(preview).await;
    assert_eq!(preview["summary"]["new"], 1);
    assert_eq!(preview["summary"]["duplicates"], 1);
    assert_eq!(preview["summary"]["invalid"], 1);
    assert_eq!(preview["folders_to_create"][0], "Technology");

    let import = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/opml/import",
            &token,
            Some(opml.to_owned()),
        ))
        .await
        .expect("OPML import request");
    let imported: serde_json::Value = response_json(import).await;
    assert_eq!(imported["imported"], 1);
    assert_eq!(imported["skipped"], 2);
    let subscriptions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM subscriptions WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(&env.pool)
            .await
            .expect("count imported subscriptions");
    assert_eq!(subscriptions, 2);
}

#[tokio::test]
async fn account_backup_restores_preferences_and_pending_article_states() {
    let source = test_environment().await;
    let (source_user, source_token) = add_user(&source.pool, "backup-source").await;
    let feed_url = "https://example.com/archive.xml";
    let feed_id = subscribe(&source.pool, source_user, feed_url, "Archive Feed").await;
    sqlx::query(
        "INSERT INTO feed_view_preferences (user_id, feed_id, layout_mode, layout_density, updated_at) VALUES (?, ?, 'cards', 'compact', ?)",
    )
    .bind(source_user)
    .bind(&feed_id)
    .bind(now())
    .execute(&source.pool)
    .await
    .expect("set source feed view settings");
    persist_entries(
        &source.db(),
        &feed_id,
        vec![ParsedEntry {
            guid: "archive-guid".to_owned(),
            url: Some("https://example.com/archive-story".to_owned()),
            title: "Archive article".to_owned(),
            author: Some("Reporter".to_owned()),
            summary: Some("Summary".to_owned()),
            content_html: Some("<p>Article body</p>".to_owned()),
            media_url: None,
            media_type: None,
            published_at: Some(chrono::Utc::now().to_rfc3339()),
        }],
    )
    .await
    .expect("persist source article");
    let source_entry: String =
        sqlx::query_scalar("SELECT id FROM entries WHERE feed_id = ? AND guid = 'archive-guid'")
            .bind(&feed_id)
            .fetch_one(&source.pool)
            .await
            .expect("find source article");
    sqlx::query(
        "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, 1, 1, ?)",
    )
    .bind(source_user)
    .bind(source_entry)
    .bind(now())
    .execute(&source.pool)
    .await
    .expect("set source article state");
    let preferences = serde_json::json!({
        "theme": "dark",
        "external_images_enabled": false,
        "article_retention_days": 180,
        "keyboard_shortcuts_enabled": false,
        "feed_refresh_minutes": 60
    })
    .to_string();
    let saved_preferences = source
        .app
        .clone()
        .oneshot(request(
            Method::PUT,
            "/api/preferences",
            &source_token,
            Some(preferences),
        ))
        .await
        .expect("save source preferences");
    assert_eq!(saved_preferences.status(), StatusCode::OK);
    sqlx::query(
        "INSERT INTO retention_read_markers (user_id, feed_url, guid, updated_at) VALUES (?, 'https://example.com/pruned.xml', 'pruned-guid', ?)",
    )
    .bind(source_user)
    .bind(now())
    .execute(&source.pool)
    .await
    .expect("seed a read marker for export");
    let exported = source
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/backup/export",
            &source_token,
            None,
        ))
        .await
        .expect("export source backup");
    assert_eq!(exported.status(), StatusCode::OK);
    let backup: serde_json::Value = response_json(exported).await;
    assert_eq!(
        backup["retention_read_markers"].as_array().unwrap().len(),
        1
    );
    assert_eq!(backup["subscriptions"][0]["layout_mode"], "cards");
    assert_eq!(backup["subscriptions"][0]["layout_density"], "compact");

    let target = test_environment().await;
    let (target_user, target_token) = add_user(&target.pool, "backup-target").await;
    let imported = target
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/backup/import",
            &target_token,
            Some(backup.to_string()),
        ))
        .await
        .expect("import target backup");
    assert_eq!(imported.status(), StatusCode::OK);
    let imported: serde_json::Value = response_json(imported).await;
    assert_eq!(imported["subscriptions_added"], 1);
    assert_eq!(imported["article_states_imported"], 1);
    assert_eq!(imported["retention_read_markers_imported"], 1);
    let restored_feed_id: String = sqlx::query_scalar("SELECT id FROM feeds WHERE url = ?")
        .bind(feed_url)
        .fetch_one(&target.pool)
        .await
        .expect("find imported feed");
    let restored_view: (String, String) = sqlx::query_as(
        "SELECT layout_mode, layout_density FROM feed_view_preferences WHERE user_id = ? AND feed_id = ?",
    )
    .bind(target_user)
    .bind(restored_feed_id)
    .fetch_one(&target.pool)
    .await
    .expect("read restored view preferences");
    assert_eq!(restored_view, ("cards".to_owned(), "compact".to_owned()));
    let restored_marker_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM retention_read_markers WHERE user_id = ? AND feed_url = 'https://example.com/pruned.xml' AND guid = 'pruned-guid'",
    )
    .bind(target_user)
    .fetch_one(&target.pool)
    .await
    .expect("check imported account marker");
    assert_eq!(restored_marker_count, 1);
    let retention: i64 =
        sqlx::query_scalar("SELECT article_retention_days FROM user_preferences WHERE user_id = ?")
            .bind(target_user)
            .fetch_one(&target.pool)
            .await
            .expect("read restored retention");
    assert_eq!(retention, 180);
    let shortcuts: bool = sqlx::query_scalar(
        "SELECT keyboard_shortcuts_enabled FROM user_preferences WHERE user_id = ?",
    )
    .bind(target_user)
    .fetch_one(&target.pool)
    .await
    .expect("read restored keyboard shortcut preference");
    assert!(!shortcuts);
    let refresh_minutes: i64 =
        sqlx::query_scalar("SELECT feed_refresh_minutes FROM user_preferences WHERE user_id = ?")
            .bind(target_user)
            .fetch_one(&target.pool)
            .await
            .expect("read restored feed refresh interval");
    assert_eq!(refresh_minutes, 60);
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_entry_states WHERE user_id = ? AND feed_url = ? AND guid = 'archive-guid'",
    )
    .bind(target_user)
    .bind(feed_url)
    .fetch_one(&target.pool)
    .await
    .expect("read pending restored state");
    assert_eq!(pending, 1);

    let target_feed: String = sqlx::query_scalar("SELECT id FROM feeds WHERE url = ?")
        .bind(feed_url)
        .fetch_one(&target.pool)
        .await
        .expect("find imported feed");
    persist_entries(
        &target.db(),
        &target_feed,
        vec![ParsedEntry {
            guid: "archive-guid".to_owned(),
            url: Some("https://example.com/archive-story".to_owned()),
            title: "Archive article".to_owned(),
            author: None,
            summary: None,
            content_html: None,
            media_url: None,
            media_type: None,
            published_at: Some(chrono::Utc::now().to_rfc3339()),
        }],
    )
    .await
    .expect("persist restored article");
    let restored_state: (bool, bool) = sqlx::query_as(
        "SELECT es.is_read, es.is_saved FROM entry_states es JOIN entries e ON e.id = es.entry_id WHERE es.user_id = ? AND e.guid = 'archive-guid'",
    )
    .bind(target_user)
    .fetch_one(&target.pool)
    .await
    .expect("read restored article state");
    assert_eq!(restored_state, (true, true));
    let pending_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_entry_states WHERE user_id = ? AND guid = 'archive-guid'",
    )
    .bind(target_user)
    .fetch_one(&target.pool)
    .await
    .expect("check pending state cleanup");
    assert_eq!(pending_after, 0);
}

#[tokio::test]
async fn retention_keeps_unread_saved_recent_and_opted_out_shared_articles() {
    let env = test_environment().await;
    let (first_user, _) = add_user(&env.pool, "retention-first").await;
    let (second_user, _) = add_user(&env.pool, "retention-second").await;
    let shared_feed = subscribe(
        &env.pool,
        first_user,
        "https://example.com/shared.xml",
        "Shared Feed",
    )
    .await;
    sqlx::query(
        "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(second_user)
    .bind(&shared_feed)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("subscribe second user");
    let opted_out_feed = subscribe(
        &env.pool,
        first_user,
        "https://example.com/retention-opt-out.xml",
        "Opt out Feed",
    )
    .await;
    sqlx::query(
        "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(second_user)
    .bind(&opted_out_feed)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("subscribe second user to opt-out feed");
    for user_id in [first_user, second_user] {
        sqlx::query(
            "INSERT INTO user_preferences (user_id, theme, external_images_enabled, article_retention_days, updated_at) VALUES (?, 'light', 1, 90, ?) ON CONFLICT(user_id) DO UPDATE SET article_retention_days = 90",
        )
        .bind(user_id)
        .bind(now())
        .execute(&env.pool)
        .await
        .expect("enable retention for account");
    }
    let expired = (chrono::Utc::now() - chrono::Duration::days(120)).to_rfc3339();
    let recent = (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339();
    persist_entries(
        &env.db(),
        &shared_feed,
        vec![
            ("expired", expired.clone()),
            ("unread", expired.clone()),
            ("saved", expired.clone()),
            ("recent", recent),
        ]
        .into_iter()
        .map(|(guid, published_at)| ParsedEntry {
            guid: guid.to_owned(),
            url: None,
            title: format!("{guid} article"),
            author: None,
            summary: None,
            content_html: None,
            media_url: None,
            media_type: None,
            published_at: Some(published_at),
        })
        .collect(),
    )
    .await
    .expect("persist shared retention articles");
    for guid in ["expired", "unread", "saved", "recent"] {
        let entry_id: String = sqlx::query_scalar("SELECT id FROM entries WHERE guid = ?")
            .bind(guid)
            .fetch_one(&env.pool)
            .await
            .expect("find retention article");
        for user_id in [first_user, second_user] {
            sqlx::query(
                "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, 1, 0, ?)",
            )
            .bind(user_id)
            .bind(&entry_id)
            .bind(now())
            .execute(&env.pool)
            .await
            .expect("seed retention state");
        }
        if guid == "unread" {
            sqlx::query("UPDATE entry_states SET is_read = 0 WHERE user_id = ? AND entry_id = ?")
                .bind(first_user)
                .bind(&entry_id)
                .execute(&env.pool)
                .await
                .expect("mark retention article unread");
        }
        if guid == "saved" {
            sqlx::query("UPDATE entry_states SET is_saved = 1 WHERE user_id = ? AND entry_id = ?")
                .bind(second_user)
                .bind(&entry_id)
                .execute(&env.pool)
                .await
                .expect("save retention article");
        }
    }
    let deleted = prune_expired_articles(&env.db())
        .await
        .expect("apply article retention");
    assert_eq!(deleted, 1);
    let remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM entries WHERE guid IN ('unread', 'saved', 'recent')",
    )
    .fetch_one(&env.pool)
    .await
    .expect("count retained articles");
    assert_eq!(remaining, 3);
    let expired_remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM entries WHERE guid = 'expired'")
            .fetch_one(&env.pool)
            .await
            .expect("check expired read article");
    assert_eq!(expired_remaining, 0);

    sqlx::query("UPDATE user_preferences SET article_retention_days = 0 WHERE user_id = ?")
        .bind(second_user)
        .execute(&env.pool)
        .await
        .expect("opt out second account");
    let old_date = (chrono::Utc::now() - chrono::Duration::days(120)).to_rfc3339();
    persist_entries(
        &env.db(),
        &opted_out_feed,
        vec![ParsedEntry {
            guid: "account-opt-out".to_owned(),
            url: None,
            title: "Account opt-out article".to_owned(),
            author: None,
            summary: None,
            content_html: None,
            media_url: None,
            media_type: None,
            published_at: Some(old_date),
        }],
    )
    .await
    .expect("persist account opt-out article");
    let opted_out_entry: String =
        sqlx::query_scalar("SELECT id FROM entries WHERE feed_id = ? AND guid = 'account-opt-out'")
            .bind(&opted_out_feed)
            .fetch_one(&env.pool)
            .await
            .expect("find opt-out article");
    for user_id in [first_user, second_user] {
        sqlx::query(
            "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, 1, 0, ?)",
        )
        .bind(user_id)
        .bind(&opted_out_entry)
        .bind(now())
        .execute(&env.pool)
        .await
        .expect("seed opt-out article state");
    }
    assert_eq!(
        prune_expired_articles(&env.db())
            .await
            .expect("apply account opt-out"),
        0
    );
    let opt_out_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM entries WHERE feed_id = ? AND guid = 'account-opt-out'",
    )
    .bind(&opted_out_feed)
    .fetch_one(&env.pool)
    .await
    .expect("check opted-out article");
    assert_eq!(opt_out_count, 1);
}

#[tokio::test]
async fn retention_prune_and_refetch_restore_read_state_per_account() {
    let env = test_environment().await;
    let (first_user, _) = add_user(&env.pool, "retention-refetch-first").await;
    let (second_user, _) = add_user(&env.pool, "retention-refetch-second").await;
    let feed_id = subscribe(
        &env.pool,
        first_user,
        "https://example.com/retention-refetch.xml",
        "Retention Refetch",
    )
    .await;
    sqlx::query(
        "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(second_user)
    .bind(&feed_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("subscribe second account");
    for user_id in [first_user, second_user] {
        sqlx::query(
            "INSERT INTO user_preferences (user_id, theme, external_images_enabled, article_retention_days, updated_at) VALUES (?, 'light', 1, 90, ?) ON CONFLICT(user_id) DO UPDATE SET article_retention_days = 90",
        )
        .bind(user_id)
        .bind(now())
        .execute(&env.pool)
        .await
        .expect("set account retention");
    }
    let published_at = (chrono::Utc::now() - chrono::Duration::days(120)).to_rfc3339();
    persist_entries(
        &env.db(),
        &feed_id,
        vec![ParsedEntry {
            guid: "read-and-expired".to_owned(),
            url: None,
            title: "Read and expired".to_owned(),
            author: None,
            summary: None,
            content_html: None,
            media_url: None,
            media_type: None,
            published_at: Some(published_at.clone()),
        }],
    )
    .await
    .expect("persist expired article");
    let entry_id: String = sqlx::query_scalar(
        "SELECT id FROM entries WHERE feed_id = ? AND guid = 'read-and-expired'",
    )
    .bind(&feed_id)
    .fetch_one(&env.pool)
    .await
    .expect("find expired article");
    for user_id in [first_user, second_user] {
        sqlx::query(
            "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, 1, 0, ?)",
        )
        .bind(user_id)
        .bind(&entry_id)
        .bind(now())
        .execute(&env.pool)
        .await
        .expect("mark expired article read");
    }

    assert_eq!(prune_expired_articles(&env.db()).await.expect("prune"), 1);
    let marker_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM retention_read_markers WHERE feed_url = 'https://example.com/retention-refetch.xml' AND guid = 'read-and-expired'",
    )
    .fetch_one(&env.pool)
    .await
    .expect("count saved read markers");
    assert_eq!(marker_count, 2);

    persist_entries(
        &env.db(),
        &feed_id,
        vec![ParsedEntry {
            guid: "read-and-expired".to_owned(),
            url: None,
            title: "Read and expired again".to_owned(),
            author: None,
            summary: None,
            content_html: None,
            media_url: None,
            media_type: None,
            published_at: Some(published_at),
        }],
    )
    .await
    .expect("refetch pruned article");
    for user_id in [first_user, second_user] {
        let is_read: i64 = sqlx::query_scalar(
            "SELECT es.is_read FROM entry_states es JOIN entries e ON e.id = es.entry_id WHERE es.user_id = ? AND e.feed_id = ? AND e.guid = 'read-and-expired'",
        )
        .bind(user_id)
        .bind(&feed_id)
        .fetch_one(&env.pool)
        .await
        .expect("read restored account state");
        assert_eq!(is_read, 1);
    }
    let remaining_markers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM retention_read_markers WHERE feed_url = 'https://example.com/retention-refetch.xml' AND guid = 'read-and-expired'",
    )
    .fetch_one(&env.pool)
    .await
    .expect("count remaining markers");
    assert_eq!(remaining_markers, 0);
}

#[tokio::test]
async fn web_read_filter_and_order_are_normalized_stable_and_paginated_after_sort() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "read-sort-web").await;
    let feed_id = subscribe(
        &env.pool,
        user_id,
        "https://example.com/read-sort.xml",
        "Read sort",
    )
    .await;
    for (id, published_at, created_at, is_read) in [
        ("offset-equal", Some("2025-01-02T10:00:00+02:00"), 20, true),
        ("utc-equal", Some("2025-01-02T08:00:00Z"), 10, true),
        ("older", Some("2025-01-01T10:00:00Z"), 30, true),
        ("undated", None, 1, true),
        ("invalid-date", Some("not-a-date"), 2, true),
        ("unread", Some("2025-01-01T09:00:00Z"), 4, false),
    ] {
        sqlx::query(
            "INSERT INTO entries (id, feed_id, guid, title, published_at, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(&feed_id)
        .bind(format!("guid-{id}"))
        .bind(id)
        .bind(published_at)
        .bind(created_at)
        .execute(&env.pool)
        .await
        .expect("insert date sort fixture");
        if is_read {
            sqlx::query(
                "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, 1, 0, ?)",
            )
            .bind(user_id)
            .bind(id)
            .bind(now())
            .execute(&env.pool)
            .await
            .expect("mark fixture read");
        }
    }

    let response = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=read&sort=oldest&limit=3&offset=0",
            &token,
            None,
        ))
        .await
        .expect("request oldest read articles");
    assert_eq!(response.status(), StatusCode::OK);
    let entries: Vec<serde_json::Value> = response_json(response).await;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["older", "utc-equal", "offset-equal"]
    );

    let page = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=read&sort=oldest&limit=2&offset=3",
            &token,
            None,
        ))
        .await
        .expect("request second page after sorting");
    let page: Vec<serde_json::Value> = response_json(page).await;
    assert_eq!(
        page.iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["undated", "invalid-date"]
    );

    let invalid = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=read&sort=random",
            &token,
            None,
        ))
        .await
        .expect("reject unknown article sort");
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn read_all_counts_only_unread_transitions_and_is_account_scoped() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "read-all-transitions").await;
    let (other_user, _) = add_user(&env.pool, "read-all-other-account").await;
    let feed_id = subscribe(
        &env.pool,
        user_id,
        "https://example.com/read-all.xml",
        "Read all",
    )
    .await;
    for (id, is_read, is_saved) in [
        ("pending-a", false, false),
        ("pending-b", false, true),
        ("already-a", true, false),
        ("already-b", true, false),
        ("already-c", true, false),
    ] {
        sqlx::query(
            "INSERT INTO entries (id, feed_id, guid, title, created_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(&feed_id)
        .bind(format!("guid-{id}"))
        .bind(id)
        .bind(now())
        .execute(&env.pool)
        .await
        .expect("insert read-all fixture");
        if is_read || is_saved {
            sqlx::query(
                "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(user_id)
            .bind(id)
            .bind(is_read)
            .bind(is_saved)
            .bind(now())
            .execute(&env.pool)
            .await
            .expect("seed read-all state");
        }
        if id == "already-c" {
            sqlx::query(
                "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, 0, 0, ?)",
            )
            .bind(other_user)
            .bind(id)
            .bind(now())
            .execute(&env.pool)
            .await
            .expect("seed other account state");
        }
    }

    let first = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/entries/read-all",
            &token,
            Some(serde_json::json!({"feed_id": feed_id}).to_string()),
        ))
        .await
        .expect("mark feed read");
    let first: serde_json::Value = response_json(first).await;
    assert_eq!(first["updated"], 2);
    let second = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/entries/read-all",
            &token,
            Some(serde_json::json!({"feed_id": feed_id}).to_string()),
        ))
        .await
        .expect("repeat mark feed read");
    let second: serde_json::Value = response_json(second).await;
    assert_eq!(second["updated"], 0);
    let other_state: i64 = sqlx::query_scalar(
        "SELECT is_read FROM entry_states WHERE user_id = ? AND entry_id = 'already-c'",
    )
    .bind(other_user)
    .fetch_one(&env.pool)
    .await
    .expect("read other account state");
    assert_eq!(other_state, 0);
}

#[test]
fn refresh_leases_serialize_requests_and_reject_stale_feed_results() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("create test runtime");
    runtime.block_on(async {
        let env = test_environment().await;
        let (user_id, _) = add_user(&env.pool, "refresh-lease").await;
        let feed_id = subscribe(
            &env.pool,
            user_id,
            "https://example.com/refresh-lease.xml",
            "Original",
        )
        .await;
        let at = now();
        let db = env.db();
        let (first, second) = tokio::join!(
            acquire_refresh_lease_at(&db, &feed_id, "request-a", at + 300, at),
            acquire_refresh_lease_at(&db, &feed_id, "request-b", at + 300, at),
        );
        let first = first.expect("acquire first refresh lease");
        let second = second.expect("acquire second refresh lease");
        assert_ne!(first, second, "only one refresh may hold a feed lease");
        let old_token = if first { "request-a" } else { "request-b" };

        sqlx::query("UPDATE feeds SET refresh_lease_until = ? WHERE id = ?")
            .bind(at - 1)
            .bind(&feed_id)
            .execute(&env.pool)
            .await
            .expect("expire the old lease");
        assert!(
            acquire_refresh_lease_at(&env.db(), &feed_id, "newer-request", at + 600, at)
                .await
                .expect("replace expired lease")
        );

        let stale_update = update_feed(
            &env.db(),
            &feed_id,
            old_token,
            ParsedFeed {
                title: "Stale response".to_owned(),
                site_url: None,
                entries: Vec::new(),
                etag: Some("stale".to_owned()),
                last_modified: None,
            },
            at,
            at + 60,
        )
        .await;
        assert!(stale_update.is_err());

        update_feed(
            &env.db(),
            &feed_id,
            "newer-request",
            ParsedFeed {
                title: "Newer response".to_owned(),
                site_url: None,
                entries: Vec::new(),
                etag: Some("newer".to_owned()),
                last_modified: None,
            },
            at + 1,
            at + 61,
        )
        .await
        .expect("persist newer response");
        let title: String = sqlx::query_scalar("SELECT title FROM feeds WHERE id = ?")
            .bind(&feed_id)
            .fetch_one(&env.pool)
            .await
            .expect("read feed title");
        assert_eq!(title, "Newer response");
    });
}

#[test]
fn feed_parse_resolves_relative_urls_without_changing_generated_ids() {
    let fixture = br#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"><channel><title>Relative feed</title>
          <link>https://publisher.example/</link>
          <item><title>Linked story</title><link>stories/story.html</link><description>Summary</description></item>
          <item><title>Linkless story</title><description>A stable body</description></item>
          <item><title>Explicit story</title><guid isPermaLink="false">publisher-guid-42</guid><link>stories/explicit.html</link></item>
        </channel></rss>"#;
    let configured_url = "https://publisher.example/feeds/news.xml";
    let final_url = "https://cdn.publisher.example/content/news.xml";
    let historical = parse_feed_with_base_uri(fixture, None, None, configured_url, configured_url)
        .expect("parse using configured URL");
    let first = parse_feed_with_base_uri(fixture, None, None, configured_url, final_url)
        .expect("parse using final URL");
    let second = parse_feed_with_base_uri(fixture, None, None, configured_url, final_url)
        .expect("parse a second time");

    assert_eq!(first.entries[0].guid, historical.entries[0].guid);
    assert_eq!(first.entries[1].guid, second.entries[1].guid);
    assert_eq!(first.entries[2].guid, "publisher-guid-42");
    assert_eq!(
        first.entries[0].url.as_deref(),
        Some("https://cdn.publisher.example/content/stories/story.html")
    );
    assert_eq!(
        first.entries[2].url.as_deref(),
        Some("https://cdn.publisher.example/content/stories/explicit.html")
    );

    let xml_base_fixture = br#"<?xml version="1.0" encoding="UTF-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom" xml:base="sections/">
          <title>Atom base fixture</title><id>https://publisher.example/feed</id>
          <entry xml:base="../posts/"><id>xml-base-guid</id><title>XML base story</title><link rel="alternate" href="story.html"/></entry>
        </feed>"#;
    let with_xml_base = parse_feed_with_base_uri(
        xml_base_fixture,
        None,
        None,
        configured_url,
        "https://cdn.publisher.example/content/news.xml",
    )
    .expect("parse Atom xml:base fixture");
    assert_eq!(
        with_xml_base.entries[0].url.as_deref(),
        Some("https://cdn.publisher.example/content/posts/story.html")
    );

    let private_link_fixture = br#"<rss version="2.0"><channel><title>Unsafe link</title><item><title>Private article</title><link>http://127.0.0.1/admin</link></item></channel></rss>"#;
    let private_link =
        parse_feed_with_base_uri(private_link_fixture, None, None, configured_url, final_url)
            .expect("parse feed with private link");
    assert!(private_link.entries[0].url.is_none());
}

#[tokio::test]
async fn generated_linkless_guid_transition_keeps_existing_entry_and_read_state() {
    let env = test_environment().await;
    let (user_id, _) = add_user(&env.pool, "generated-guid-transition").await;
    let (pending_user, _) = add_user(&env.pool, "generated-guid-pending-transition").await;
    let feed_url = "https://example.com/linkless.xml";
    let feed_id = subscribe(&env.pool, user_id, feed_url, "Linkless").await;
    let legacy_guid = Uuid::new_v4().to_string();
    let legacy_entry_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO entries (id, feed_id, guid, url, title, author, summary, content_html, published_at, created_at) VALUES (?, ?, ?, NULL, 'Linkless story', NULL, NULL, NULL, NULL, ?)",
    )
    .bind(&legacy_entry_id)
    .bind(&feed_id)
    .bind(&legacy_guid)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("seed legacy random GUID entry");
    sqlx::query(
        "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, ?, 1, 1, ?)",
    )
    .bind(user_id)
    .bind(&legacy_entry_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("seed legacy read state");
    sqlx::query(
        "INSERT INTO pending_entry_states (user_id, feed_url, guid, is_read, is_saved, updated_at) VALUES (?, ?, ?, 1, 0, ?)",
    )
    .bind(pending_user)
    .bind(feed_url)
    .bind(&legacy_guid)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("seed pending legacy GUID state");
    let mut tx = DbTx::Sqlite(env.pool.begin().await.expect("begin snapshot setup"));
    upsert_saved_snapshot(&mut tx, user_id, &legacy_entry_id)
        .await
        .expect("seed legacy saved snapshot");
    tx.commit().await.expect("commit snapshot setup");

    let parsed = parse_feed_with_base_uri(
        br#"<rss version="2.0"><channel><title>Linkless</title><item><title>Linkless story</title></item></channel></rss>"#,
        None,
        None,
        feed_url,
        "https://cdn.example.com/linkless.xml",
    )
    .expect("parse linkless feed");
    let stable_guid = parsed.entries[0].guid.clone();
    persist_entries(&env.db(), &feed_id, parsed.entries)
        .await
        .expect("persist stable generated GUID");

    let (entry_count, saved_guid): (i64, String) = sqlx::query_as(
        "SELECT COUNT(*), MIN(guid) FROM entries WHERE feed_id = ? AND title = 'Linkless story'",
    )
    .bind(&feed_id)
    .fetch_one(&env.pool)
    .await
    .expect("read transitioned entry");
    assert_eq!(entry_count, 1);
    assert_eq!(saved_guid, stable_guid);
    let (entry_id, is_read): (String, i64) = sqlx::query_as(
        "SELECT e.id, es.is_read FROM entries e JOIN entry_states es ON es.entry_id = e.id WHERE e.feed_id = ? AND e.guid = ? AND es.user_id = ?",
    )
    .bind(&feed_id)
    .bind(&stable_guid)
    .bind(user_id)
    .fetch_one(&env.pool)
    .await
    .expect("read transitioned account state");
    assert_eq!(entry_id, legacy_entry_id);
    assert_eq!(is_read, 1);
    let saved_guid: String =
        sqlx::query_scalar("SELECT guid FROM saved_articles WHERE user_id = ? AND entry_id = ?")
            .bind(user_id)
            .bind(&legacy_entry_id)
            .fetch_one(&env.pool)
            .await
            .expect("read transitioned saved snapshot");
    assert_eq!(saved_guid, stable_guid);
    let (pending_guid, pending_is_read): (String, i64) = sqlx::query_as(
        "SELECT guid, is_read FROM pending_entry_states WHERE user_id = ? AND feed_url = ?",
    )
    .bind(pending_user)
    .bind(feed_url)
    .fetch_one(&env.pool)
    .await
    .expect("read transitioned pending state");
    assert_eq!(pending_guid, stable_guid);
    assert_eq!(pending_is_read, 1);
}

#[test]
fn retry_backoff_is_jittered_deterministic_and_bounded() {
    let first = retry_delay_seconds("feed-a", 0, 20);
    assert!((1_920..=2_880).contains(&first));
    assert_eq!(first, retry_delay_seconds("feed-a", 0, 20));
    let second = retry_delay_seconds("feed-a", 1, 20);
    assert!((3_840..=5_760).contains(&second));
    assert!(retry_delay_seconds("feed-a", 100, 20) <= MAX_RETRY_BACKOFF_SECONDS);
}

#[test]
fn retry_after_accepts_seconds_and_http_dates_with_local_cap() {
    assert_eq!(parse_retry_after(" 120 ", 1_000), Some(120));
    let target = UNIX_EPOCH + Duration::from_secs(2_000);
    let value = httpdate::fmt_http_date(target);
    assert_eq!(parse_retry_after(&value, 1_000), Some(1_000));
    assert_eq!(parse_retry_after(&value, 2_500), Some(0));
    assert_eq!(parse_retry_after("not a retry value", 1_000), None);
    let long_target = UNIX_EPOCH + Duration::from_secs(1_000 + MAX_RETRY_BACKOFF_SECONDS + 1_800);
    let long_http_date = httpdate::fmt_http_date(long_target);
    let long_server_delay = MAX_RETRY_BACKOFF_SECONDS + 1_800;
    assert_eq!(
        parse_retry_after(&long_http_date, 1_000),
        Some(long_server_delay)
    );
    assert_eq!(
        retry_at(1_000, 90, Some(long_server_delay)),
        1_000 + long_server_delay as i64
    );
    assert_eq!(retry_at(1_000, 90, Some(30)), 1_090);
    assert_eq!(
        retry_at(1_000, MAX_RETRY_BACKOFF_SECONDS, None),
        1_000 + MAX_RETRY_BACKOFF_SECONDS as i64
    );
    assert_eq!(retry_at(1_000, 90, Some(u64::MAX)), i64::MAX);
}

#[test]
fn full_text_extraction_removes_navigation_and_unsafe_markup() {
    let paragraph =
        "A distinctive readable article sentence with enough detail to identify the main story. "
            .repeat(12);
    let html = format!(
        "<!doctype html><html><head><title>Readable story</title></head><body><nav>Navigation only phrase</nav><article><h1>Article heading</h1><p>{paragraph}</p></article><footer>Footer only phrase</footer><script>window.bad = true;</script></body></html>"
    );
    let extracted = extract_article_content(&html, "https://example.com/story")
        .expect("extract readable article");
    assert!(extracted.contains("distinctive readable article sentence"));
    assert!(!extracted.contains("Navigation only phrase"));
    assert!(!extracted.contains("Footer only phrase"));
    assert!(!extracted.contains("window.bad"));
}

#[test]
fn readability_uses_final_redirected_document_url_for_relative_links() {
    let paragraph =
        "A distinctive readable article sentence with enough detail to identify the main story. "
            .repeat(12);
    let html = format!(
        "<html><body><article><h1>Article heading</h1><p>{paragraph}<a href='../sources/original.html'>original source</a></p></article></body></html>"
    );
    let extracted =
        extract_article_content(&html, "https://cdn.example.com/redirected/story/page.html")
            .expect("extract article using final URL");
    assert!(extracted.contains("https://cdn.example.com/redirected/sources/original.html"));
}

#[tokio::test]
async fn failed_feed_persist_keeps_previous_validators_and_pending_states() {
    let env = test_environment().await;
    let (user_id, _) = add_user(&env.pool, "atomic-refresh").await;
    let feed_id = subscribe(
        &env.pool,
        user_id,
        "https://example.com/atomic.xml",
        "Old title",
    )
    .await;
    sqlx::query("UPDATE feeds SET etag = 'old-etag', last_modified = 'old-date' WHERE id = ?")
        .bind(&feed_id)
        .execute(&env.pool)
        .await
        .expect("seed previous validators");
    sqlx::query(
        "INSERT INTO pending_entry_states (user_id, feed_url, guid, is_read, is_saved, updated_at) VALUES (?, 'https://example.com/atomic.xml', 'blocked-guid', 1, 0, ?)",
    )
    .bind(user_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("seed pending state");
    let lease_token = "atomic-test-lease";
    assert!(
        acquire_refresh_lease_at(
            &env.db(),
            &feed_id,
            lease_token,
            now() + REFRESH_LEASE_SECONDS,
            now(),
        )
        .await
        .expect("acquire atomic update lease")
    );
    sqlx::query(
        "CREATE TRIGGER reject_atomic_entry BEFORE INSERT ON entries BEGIN SELECT RAISE(ABORT, 'forced insert failure'); END",
    )
    .execute(&env.pool)
    .await
    .expect("install failure trigger");

    let result = update_feed(
        &env.db(),
        &feed_id,
        lease_token,
        ParsedFeed {
            title: "New title".to_owned(),
            site_url: Some("https://example.com".to_owned()),
            entries: vec![ParsedEntry {
                guid: "blocked-guid".to_owned(),
                url: None,
                title: "Article".to_owned(),
                author: None,
                summary: None,
                content_html: None,
                media_url: None,
            media_type: None,
            published_at: None,
            }],
            etag: Some("new-etag".to_owned()),
            last_modified: Some("new-date".to_owned()),
        },
        now() + 10,
        now() + 1200,
    )
    .await;
    assert!(result.is_err());

    let validators: (String, String, String) =
        sqlx::query_as("SELECT title, etag, last_modified FROM feeds WHERE id = ?")
            .bind(&feed_id)
            .fetch_one(&env.pool)
            .await
            .expect("read validators after rollback");
    assert_eq!(
        validators,
        (
            "Old title".to_owned(),
            "old-etag".to_owned(),
            "old-date".to_owned()
        )
    );
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_entry_states WHERE user_id = ? AND guid = 'blocked-guid'",
    )
    .bind(user_id)
    .fetch_one(&env.pool)
    .await
    .expect("read pending state after rollback");
    assert_eq!(pending, 1);

    let first_fetch = upsert_feed(
        &env.db(),
        "https://example.com/atomic-first.xml",
        "Inbox",
        user_id,
        ParsedFeed {
            title: "First title".to_owned(),
            site_url: None,
            entries: vec![ParsedEntry {
                guid: "blocked-guid".to_owned(),
                url: None,
                title: "First article".to_owned(),
                author: None,
                summary: None,
                content_html: None,
                media_url: None,
            media_type: None,
            published_at: None,
            }],
            etag: Some("first-etag".to_owned()),
            last_modified: Some("first-date".to_owned()),
        },
        20,
    )
    .await;
    assert!(first_fetch.is_err());
    let partial_first_fetch: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM feeds f JOIN subscriptions s ON s.feed_id = f.id WHERE f.url = 'https://example.com/atomic-first.xml' AND s.user_id = ?",
    )
    .bind(user_id)
    .fetch_one(&env.pool)
    .await
    .expect("check initial feed transaction rollback");
    assert_eq!(partial_first_fetch, 0);
}

#[tokio::test]
async fn saved_article_survives_unfollow_is_account_scoped_and_restores_from_backup() {
    let source = test_environment().await;
    let (source_user, source_token) = add_user(&source.pool, "saved-source").await;
    let (_other_user, other_token) = add_user(&source.pool, "saved-other").await;
    let feed_id = subscribe(
        &source.pool,
        source_user,
        "https://example.com/saved.xml",
        "Saved feed",
    )
    .await;
    let entry_id = sqlx::query(
        "INSERT INTO entries (id, feed_id, guid, url, title, summary, content_html, published_at, created_at) VALUES ('saved-entry', ?, 'saved-guid', 'https://example.com/story', 'Saved story', 'Saved summary', '<p>Saved body</p>', ?, ?)",
    )
    .bind(&feed_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(now())
    .execute(&source.pool)
    .await
    .expect("insert saved article")
    .last_insert_rowid();
    assert!(entry_id > 0);

    let saved = source
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/entries/saved-entry/save",
            &source_token,
            Some(r#"{"saved":true}"#.to_owned()),
        ))
        .await
        .expect("save article");
    assert_eq!(saved.status(), StatusCode::NO_CONTENT);
    let removed = source
        .app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/api/feeds/{feed_id}"),
            &source_token,
            None,
        ))
        .await
        .expect("unfollow source");
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);

    let saved_list = source
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=saved",
            &source_token,
            None,
        ))
        .await
        .expect("list detached saved article");
    let articles: Vec<serde_json::Value> = response_json(saved_list).await;
    assert_eq!(articles.len(), 1);
    assert_eq!(articles[0]["id"], "saved-entry");
    assert_eq!(articles[0]["content_html"], "<p>Saved body</p>");

    let foreign_list = source
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=saved",
            &other_token,
            None,
        ))
        .await
        .expect("list other account saved articles");
    let foreign_articles: Vec<serde_json::Value> = response_json(foreign_list).await;
    assert!(foreign_articles.is_empty());

    let marked_read = source
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/entries/saved-entry/read",
            &source_token,
            Some(r#"{"read":true}"#.to_owned()),
        ))
        .await
        .expect("mark detached article read");
    assert_eq!(marked_read.status(), StatusCode::NO_CONTENT);

    let exported = source
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/backup/export",
            &source_token,
            None,
        ))
        .await
        .expect("export detached saved article");
    let backup: serde_json::Value = response_json(exported).await;
    assert_eq!(backup["subscriptions"].as_array().unwrap().len(), 0);
    assert_eq!(
        backup["saved_articles"][0]["content_html"],
        "<p>Saved body</p>"
    );
    let imported = source
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/backup/import",
            &other_token,
            Some(backup.to_string()),
        ))
        .await
        .expect("restore account backup");
    assert_eq!(imported.status(), StatusCode::OK);
    let imported: serde_json::Value = response_json(imported).await;
    assert_eq!(imported["saved_articles_imported"], 1);
    assert_eq!(imported["subscriptions_added"], 0);

    let restored = source
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=saved",
            &other_token,
            None,
        ))
        .await
        .expect("read restored detached article");
    let restored: Vec<serde_json::Value> = response_json(restored).await;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0]["is_read"], true);
    assert_eq!(restored[0]["content_html"], "<p>Saved body</p>");
}

#[test]
fn autodiscovery_resolves_safe_relative_rss_atom_and_json_links() {
    let base = Url::parse("https://example.com/news/archive/index.html").unwrap();
    let html = br#"
      <html><head>
        <link rel="alternate" type="application/rss+xml; charset=utf-8" title="RSS News" href="/feeds/news.xml">
        <link type="application/atom+xml" href="../atom.xml" rel="alternate">
        <link rel="alternate" type="application/feed+json" href="feeds/news.json" title="JSON News">
        <link rel="alternate" type="application/rss+xml" href="javascript:alert(1)">
        <link rel="alternate" type="application/rss+xml" href="http://127.0.0.1/private.xml">
        <link rel="stylesheet" type="application/rss+xml" href="/not-a-feed.xml">
        <link rel="alternate" type="application/xml" href="/unsupported.xml">
      </head></html>
    "#;
    let candidates = discover_alternate_feeds(html, &base);
    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[0].url, "https://example.com/feeds/news.xml");
    assert_eq!(candidates[1].url, "https://example.com/news/atom.xml");
    assert_eq!(
        candidates[2].url,
        "https://example.com/news/archive/feeds/news.json"
    );
    assert_eq!(candidates[2].title, "JSON News");
}

#[tokio::test]
async fn sqlite_snapshot_is_consistent_validated_and_restorable() {
    let prefix = format!("feedloom-backup-{}", Uuid::new_v4());
    let root = std::env::temp_dir();
    let source = root.join(format!("{prefix}-source.sqlite"));
    let snapshot = root.join(format!("{prefix}-snapshot.sqlite"));
    let target = root.join(format!("{prefix}-target.sqlite"));
    let source_url = format!("sqlite://{}?mode=rwc", source.display());
    let target_url = format!("sqlite://{}?mode=rwc", target.display());

    let source_pool = db_backup::open_pool(&source_url).await.unwrap();
    sqlx::migrate!("./migrations")
        .run(&source_pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO users (issuer, subject, created_at) VALUES ('https://issuer.test', 'backup-snapshot-user', 1)",
    )
    .execute(&source_pool)
    .await
    .unwrap();
    db_backup::create_snapshot(&source_pool, &snapshot)
        .await
        .unwrap();
    db_backup::check_snapshot(&snapshot).await.unwrap();
    source_pool.close().await;

    let target_pool = db_backup::open_pool(&target_url).await.unwrap();
    sqlx::migrate!("./migrations")
        .run(&target_pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO users (issuer, subject, created_at) VALUES ('https://issuer.test', 'target-old-user', 1)",
    )
    .execute(&target_pool)
    .await
    .unwrap();
    target_pool.close().await;

    db_backup::restore_snapshot(&snapshot, &target_url)
        .await
        .unwrap();
    let restored = db_backup::open_pool(&target_url).await.unwrap();
    let subjects: Vec<String> = sqlx::query_scalar("SELECT subject FROM users ORDER BY subject")
        .fetch_all(&restored)
        .await
        .unwrap();
    assert_eq!(subjects, vec!["backup-snapshot-user"]);
    restored.close().await;

    for path in [source, snapshot, target] {
        let _ = std::fs::remove_file(path);
    }
}

#[tokio::test]
async fn backup_source_open_does_not_create_a_missing_database() {
    let path = std::env::temp_dir().join(format!("feedloom-missing-{}.sqlite", Uuid::new_v4()));
    let database_url = format!("sqlite://{}?mode=rwc", path.display());
    assert!(!path.exists());
    assert!(db_backup::open_existing_pool(&database_url).await.is_err());
    assert!(!path.exists());
}

#[test]
fn sqlite_database_path_rejects_memory_and_non_sqlite_urls() {
    for url in [
        "sqlite::memory:",
        "sqlite://:memory:",
        "sqlite://?mode=memory",
        "sqlite://reader.db?mode=memory",
        "postgres://reader.db",
        "https://example.com/reader.db",
    ] {
        assert!(
            db_backup::database_path(url).is_err(),
            "accepted invalid database URL: {url}"
        );
    }
    assert_eq!(
        db_backup::database_path("sqlite:///tmp/reader.db?mode=ro").unwrap(),
        std::path::PathBuf::from("/tmp/reader.db")
    );
}

#[tokio::test]
async fn folder_move_and_rename_are_account_scoped_and_keep_article_state() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "folder-owner").await;
    let (other_user, other_token) = add_user(&env.pool, "folder-other").await;
    let feed_id = subscribe(
        &env.pool,
        user_id,
        "https://example.com/folder.xml",
        "Folder feed",
    )
    .await;
    sqlx::query(
        "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(other_user)
    .bind(&feed_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("share feed with another account");
    persist_entries(
        &env.db(),
        &feed_id,
        vec![ParsedEntry {
            guid: "folder-guid".to_owned(),
            url: Some("https://example.com/folder-story".to_owned()),
            title: "Folder story".to_owned(),
            author: None,
            summary: Some("Folder summary".to_owned()),
            content_html: Some("<p>Folder body</p>".to_owned()),
            media_url: None,
            media_type: None,
            published_at: Some(chrono::Utc::now().to_rfc3339()),
        }],
    )
    .await
    .expect("persist folder article");
    let entry_id: String =
        sqlx::query_scalar("SELECT id FROM entries WHERE feed_id = ? AND guid = 'folder-guid'")
            .bind(&feed_id)
            .fetch_one(&env.pool)
            .await
            .expect("find folder article");
    set_entry_state(&env.db(), user_id, &entry_id, Some(true), Some(true))
        .await
        .expect("mark article read and saved");

    let moved = env
        .app
        .clone()
        .oneshot(request(
            Method::PATCH,
            &format!("/api/feeds/{feed_id}"),
            &token,
            Some(r#"{"folder":"Technology"}"#.to_owned()),
        ))
        .await
        .expect("move user's subscription");
    assert_eq!(moved.status(), StatusCode::NO_CONTENT);
    let own_folder: String =
        sqlx::query_scalar("SELECT folder FROM subscriptions WHERE user_id = ? AND feed_id = ?")
            .bind(user_id)
            .bind(&feed_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let other_folder: String =
        sqlx::query_scalar("SELECT folder FROM subscriptions WHERE user_id = ? AND feed_id = ?")
            .bind(other_user)
            .bind(&feed_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(own_folder, "Technology");
    assert_eq!(other_folder, "Inbox");

    let renamed = env
        .app
        .clone()
        .oneshot(request(
            Method::PATCH,
            "/api/folders",
            &token,
            Some(r#"{"from":"Technology","to":"Tech"}"#.to_owned()),
        ))
        .await
        .expect("rename user's folder");
    assert_eq!(renamed.status(), StatusCode::OK);
    let state: (bool, bool, String) = sqlx::query_as(
        "SELECT es.is_read, es.is_saved, sa.folder FROM entry_states es JOIN saved_articles sa ON sa.entry_id = es.entry_id WHERE es.user_id = ? AND es.entry_id = ?",
    )
    .bind(user_id)
    .bind(&entry_id)
    .fetch_one(&env.pool)
    .await
    .expect("check state and saved folder after rename");
    assert_eq!(state, (true, true, "Tech".to_owned()));

    let folder_articles = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=saved&folder=Tech",
            &token,
            None,
        ))
        .await
        .expect("list aggregated folder articles");
    let articles: Vec<serde_json::Value> = response_json(folder_articles).await;
    assert_eq!(articles.len(), 1);
    assert_eq!(articles[0]["id"], entry_id);
    let foreign_feeds = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/feeds", &other_token, None))
        .await
        .expect("load other account feeds");
    let feeds: Vec<serde_json::Value> = response_json(foreign_feeds).await;
    assert_eq!(feeds[0]["folder"], "Inbox");
}

#[tokio::test]
async fn resubscribing_merges_saved_snapshot_into_live_entry_without_duplicates() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "resubscribe-user").await;
    let feed_url = "https://example.com/resubscribe.xml";
    let feed_id = subscribe(&env.pool, user_id, feed_url, "Old feed title").await;
    sqlx::query(
        "INSERT INTO entries (id, feed_id, guid, title, content_html, created_at) VALUES ('old-entry', ?, 'stable-guid', 'Old title', '<p>Old body</p>', ?)",
    )
    .bind(&feed_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("insert old feed entry");
    set_entry_state(&env.db(), user_id, "old-entry", Some(true), Some(true))
        .await
        .expect("save old entry");
    sqlx::query("DELETE FROM subscriptions WHERE user_id = ? AND feed_id = ?")
        .bind(user_id)
        .bind(&feed_id)
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM feeds WHERE id = ?")
        .bind(&feed_id)
        .execute(&env.pool)
        .await
        .unwrap();

    let new_feed_id = upsert_feed(
        &env.db(),
        feed_url,
        "Inbox",
        user_id,
        ParsedFeed {
            title: "Refreshed feed title".to_owned(),
            site_url: Some("https://example.com".to_owned()),
            entries: vec![ParsedEntry {
                guid: "stable-guid".to_owned(),
                url: Some("https://example.com/story".to_owned()),
                title: "Updated story".to_owned(),
                author: None,
                summary: Some("Updated summary".to_owned()),
                content_html: Some("<p>Updated body</p>".to_owned()),
                media_url: None,
            media_type: None,
            published_at: Some(chrono::Utc::now().to_rfc3339()),
            }],
            etag: Some("reloaded".to_owned()),
            last_modified: None,
        },
        20,
    )
    .await
    .expect("resubscribe and ingest fresh entry");
    let live_entry_id: String =
        sqlx::query_scalar("SELECT id FROM entries WHERE feed_id = ? AND guid = 'stable-guid'")
            .bind(&new_feed_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_ne!(live_entry_id, "old-entry");

    let listed = env
        .app
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/entries?state=saved",
            &token,
            None,
        ))
        .await
        .expect("list saved live entry");
    let listed: Vec<serde_json::Value> = response_json(listed).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], live_entry_id);
    assert_eq!(listed[0]["title"], "Updated story");
    assert_eq!(listed[0]["is_read"], true);
    assert_eq!(listed[0]["is_saved"], true);
    let snapshots: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM saved_articles WHERE user_id = ? AND feed_url = ? AND guid = 'stable-guid'",
    )
    .bind(user_id)
    .bind(feed_url)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(snapshots, 1);
}

#[tokio::test]
async fn remove_feed_cleans_subscription_and_view_preferences_while_keeping_saved_articles() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "remove-feed-user").await;
    let feed_id = subscribe(&env.pool, user_id, "https://example.com/remove.xml", "To Remove").await;

    sqlx::query(
        "INSERT INTO feed_view_preferences (user_id, feed_id, layout_mode, layout_density, updated_at) \
         VALUES (?, ?, 'cards', 'compact', ?)",
    )
    .bind(user_id)
    .bind(&feed_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("insert feed view preference");

    sqlx::query(
        "INSERT INTO entries (id, feed_id, guid, title, content_html, created_at) \
         VALUES ('saved-before-remove', ?, 'remove-guid', 'Saved story', '<p>Keep me</p>', ?)",
    )
    .bind(&feed_id)
    .bind(now())
    .execute(&env.pool)
    .await
    .expect("insert entry");

    set_entry_state(&env.db(), user_id, "saved-before-remove", Some(true), Some(true))
        .await
        .expect("save entry before removing feed");

    let response = env
        .app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/api/feeds/{feed_id}"),
            &token,
            None,
        ))
        .await
        .expect("delete feed");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let sub_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM subscriptions WHERE user_id = ? AND feed_id = ?",
    )
    .bind(user_id)
    .bind(&feed_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(sub_count, 0);

    let pref_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM feed_view_preferences WHERE user_id = ? AND feed_id = ?",
    )
    .bind(user_id)
    .bind(&feed_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(pref_count, 0);

    let feed_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM feeds WHERE id = ?")
        .bind(&feed_id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(feed_count, 0);

    let saved_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM saved_articles WHERE user_id = ? AND guid = 'remove-guid'",
    )
    .bind(user_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(saved_count, 1);

    let repeat = env
        .app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/api/feeds/{feed_id}"),
            &token,
            None,
        ))
        .await
        .expect("repeat delete feed");
    assert_eq!(repeat.status(), StatusCode::NOT_FOUND);
}

#[test]
fn extract_article_content_prepends_og_image_without_duplicating_body_image() {
    let html_without_body_img = r#"<!doctype html>
        <html>
          <head>
            <meta property="og:image" content="/assets/hero.jpg">
          </head>
          <body>
            <article>
              <h1>Headline</h1>
              <p>This article body has enough text for Readability to extract it cleanly without any inline images inside the article element.</p>
              <p>Second paragraph adding extra context so the extracted article exceeds the minimum length requirement easily.</p>
            </article>
          </body>
        </html>"#;
    let extracted =
        extract_article_content(html_without_body_img, "https://example.com/posts/hero")
            .expect("extract article with og:image");
    assert!(extracted.contains("https://example.com/assets/hero.jpg"));

    let html_with_body_img = r#"<!doctype html>
        <html>
          <head>
            <meta property="og:image" content="https://example.com/assets/hero.jpg">
          </head>
          <body>
            <article>
              <h1>Headline</h1>
              <p><img src="https://example.com/assets/hero.jpg" alt="Hero"></p>
              <p>This article body already contains the hero image inside the article element and has plenty of text for Readability.</p>
              <p>Second paragraph adding extra context so the extracted article exceeds the minimum length requirement easily.</p>
            </article>
          </body>
        </html>"#;
    let extracted_dup =
        extract_article_content(html_with_body_img, "https://example.com/posts/hero")
            .expect("extract article with existing body image");
    assert_eq!(
        extracted_dup
            .matches("https://example.com/assets/hero.jpg")
            .count(),
        1
    );
}

#[test]
fn parse_feed_includes_media_content_or_enclosure_image_when_description_has_none() {
    let rss = br#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/">
          <channel>
            <title>Media Feed</title>
            <link>https://example.com/</link>
            <item>
              <guid>item-1</guid>
              <title>With Media</title>
              <link>https://example.com/post-1</link>
              <description>Plain summary without image.</description>
              <media:content url="https://cdn.example.com/cover.jpg" type="image/jpeg" />
            </item>
            <item>
              <guid>item-2</guid>
              <title>With Enclosure</title>
              <link>https://example.com/post-2</link>
              <description>Another summary without image.</description>
              <enclosure url="https://cdn.example.com/enclosure.png" type="image/png" length="12345" />
            </item>
          </channel>
        </rss>"#;

    let parsed = parse_feed_with_base_uri(
        rss,
        None,
        None,
        "https://example.com/feed.xml",
        "https://example.com/feed.xml",
    )
    .expect("parse RSS with media/enclosure");

    assert_eq!(parsed.entries.len(), 2);
    assert!(parsed.entries[0]
        .content_html
        .as_deref()
        .is_some_and(|html| html.contains("https://cdn.example.com/cover.jpg")));
    assert!(parsed.entries[1]
        .content_html
        .as_deref()
        .is_some_and(|html| html.contains("https://cdn.example.com/enclosure.png")));
}

#[test]
fn detects_database_kind_from_url() {
    assert_eq!(
        db::detect_kind("sqlite://./data/feedloom.db?mode=rwc"),
        db::DbKind::Sqlite
    );
    assert_eq!(
        db::detect_kind("sqlite::memory:"),
        db::DbKind::Sqlite
    );
    assert_eq!(
        db::detect_kind("postgres://feedloom:secret@pg-rw:5432/feedloom"),
        db::DbKind::Postgres
    );
    assert_eq!(
        db::detect_kind("postgresql://feedloom:secret@pg-rw:5432/feedloom"),
        db::DbKind::Postgres
    );
    assert_eq!(
        db::detect_kind("sqlite:///tmp/feedloom.db"),
        db::DbKind::Sqlite
    );
}

#[test]
fn postgres_migration_contains_no_sqlite_only_syntax() {
    let sql_init = include_str!("../migrations_postgres/0001_init.sql");
    let sql_refresh = include_str!("../migrations_postgres/0002_feed_refresh_interval.sql");
    for sql in [sql_init, sql_refresh] {
        for forbidden in ["AUTOINCREMENT", "fts5", "julianday", "sqlite_schema", "PRAGMA"] {
            assert!(
                !sql.contains(forbidden),
                "PostgreSQL migration should not contain SQLite-only keyword `{forbidden}`"
            );
        }
    }
    assert!(sql_init.contains("CREATE OR REPLACE FUNCTION feedloom_parse_timestamptz"));
    assert!(sql_init.contains("CREATE TABLE feed_view_preferences"));
    assert!(sql_refresh.contains("ADD COLUMN feed_refresh_minutes"));
}

#[tokio::test]
async fn feed_refresh_frequency_is_persisted_validated_and_reschedules_healthy_feeds() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "refresh-pref-owner").await;
    let (other_user_id, _) = add_user(&env.pool, "refresh-pref-other").await;

    let initial = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/preferences", &token, None))
        .await
        .expect("get initial preferences");
    assert_eq!(initial.status(), StatusCode::OK);
    let initial_json: serde_json::Value = response_json(initial).await;
    assert_eq!(initial_json["feed_refresh_minutes"], 0);

    for invalid in [-5, 1, 7, 45] {
        let body = serde_json::json!({
            "theme": "light",
            "external_images_enabled": true,
            "article_retention_days": 0,
            "keyboard_shortcuts_enabled": true,
            "feed_refresh_minutes": invalid
        })
        .to_string();
        let rejected = env
            .app
            .clone()
            .oneshot(request(Method::PUT, "/api/preferences", &token, Some(body)))
            .await
            .expect("reject invalid feed_refresh_minutes");
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    }

    let healthy_feed = Uuid::new_v4().to_string();
    let failing_feed = Uuid::new_v4().to_string();
    let shared_feed = Uuid::new_v4().to_string();
    let base_at = 1_700_000_000_i64;
    for (feed_id, url, failures, error) in [
        (&healthy_feed, "https://example.com/healthy.xml", 0_i64, None),
        (
            &failing_feed,
            "https://example.com/failing.xml",
            2_i64,
            Some("Could not fetch this feed. Will retry automatically."),
        ),
        (&shared_feed, "https://example.com/shared.xml", 0_i64, None),
    ] {
        sqlx::query(
            "INSERT INTO feeds (id, url, title, fetched_at, last_attempted_at, next_attempt_at, consecutive_failures, last_error) \
             VALUES (?, ?, 'Feed', ?, ?, ?, ?, ?)",
        )
        .bind(feed_id)
        .bind(url)
        .bind(base_at)
        .bind(base_at)
        .bind(base_at + 1200)
        .bind(failures)
        .bind(error)
        .execute(&env.pool)
        .await
        .expect("insert test feed");
        sqlx::query(
            "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(user_id)
        .bind(feed_id)
        .bind(base_at)
        .execute(&env.pool)
        .await
        .expect("insert user subscription");
    }
    sqlx::query(
        "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(other_user_id)
    .bind(&shared_feed)
    .bind(base_at)
    .execute(&env.pool)
    .await
    .expect("insert other user subscription to shared feed");
    sqlx::query(
        "INSERT INTO user_preferences (user_id, theme, external_images_enabled, article_retention_days, keyboard_shortcuts_enabled, feed_refresh_minutes, updated_at) \
         VALUES (?, 'light', 1, 0, 1, 15, ?)",
    )
    .bind(other_user_id)
    .bind(base_at)
    .execute(&env.pool)
    .await
    .expect("set other user refresh preference");

    let save_60 = serde_json::json!({
        "theme": "light",
        "external_images_enabled": true,
        "article_retention_days": 0,
        "keyboard_shortcuts_enabled": true,
        "feed_refresh_minutes": 60
    })
    .to_string();
    let saved = env
        .app
        .clone()
        .oneshot(request(Method::PUT, "/api/preferences", &token, Some(save_60)))
        .await
        .expect("save 60 minute refresh interval");
    assert_eq!(saved.status(), StatusCode::OK);
    let saved_json: serde_json::Value = response_json(saved).await;
    assert_eq!(saved_json["feed_refresh_minutes"], 60);

    let healthy_next: i64 =
        sqlx::query_scalar("SELECT next_attempt_at FROM feeds WHERE id = ?")
            .bind(&healthy_feed)
            .fetch_one(&env.pool)
            .await
            .expect("read healthy feed next_attempt_at");
    assert_eq!(healthy_next, base_at + 60 * 60);

    let failing_next: i64 =
        sqlx::query_scalar("SELECT next_attempt_at FROM feeds WHERE id = ?")
            .bind(&failing_feed)
            .fetch_one(&env.pool)
            .await
            .expect("read failing feed next_attempt_at");
    assert_eq!(
        failing_next,
        base_at + 1200,
        "error backoff schedule must not be overwritten"
    );

    let shared_effective = effective_feed_poll_minutes(&env.db(), &shared_feed, 20)
        .await
        .expect("compute effective shared feed interval");
    assert_eq!(
        shared_effective, 15,
        "shared feed should use shortest non-zero interval across subscribers"
    );

    let save_default = serde_json::json!({
        "theme": "light",
        "external_images_enabled": true,
        "article_retention_days": 0,
        "keyboard_shortcuts_enabled": true,
        "feed_refresh_minutes": 0
    })
    .to_string();
    let reset = env
        .app
        .clone()
        .oneshot(request(
            Method::PUT,
            "/api/preferences",
            &token,
            Some(save_default),
        ))
        .await
        .expect("reset refresh interval to server default");
    assert_eq!(reset.status(), StatusCode::OK);

    let healthy_effective = effective_feed_poll_minutes(&env.db(), &healthy_feed, 20)
        .await
        .expect("compute effective default interval");
    assert_eq!(healthy_effective, 20);
}

#[tokio::test]
async fn refresh_folder_is_account_scoped_and_reports_counts() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "folder-refresh-owner").await;
    let (other_user_id, _) = add_user(&env.pool, "folder-refresh-other").await;

    let missing = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/folders/refresh",
            &token,
            Some(r#"{"folder":"NonExistent"}"#.to_owned()),
        ))
        .await
        .expect("request missing folder refresh");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let leased_feed = Uuid::new_v4().to_string();
    let blocked_feed = Uuid::new_v4().to_string();
    let other_folder_feed = Uuid::new_v4().to_string();
    let other_user_feed = Uuid::new_v4().to_string();

    for (feed_id, url) in [
        (&leased_feed, "https://example.com/leased.xml"),
        (&blocked_feed, "http://127.0.0.1:9/blocked.xml"),
        (&other_folder_feed, "https://example.com/other-folder.xml"),
        (&other_user_feed, "https://example.com/other-user.xml"),
    ] {
        sqlx::query("INSERT INTO feeds (id, url, title) VALUES (?, ?, 'Feed')")
            .bind(feed_id)
            .bind(url)
            .execute(&env.pool)
            .await
            .expect("insert folder refresh feed");
    }

    for (uid, feed_id, folder) in [
        (user_id, &leased_feed, "Tech"),
        (user_id, &blocked_feed, "Tech"),
        (user_id, &other_folder_feed, "News"),
        (other_user_id, &other_user_feed, "Tech"),
    ] {
        sqlx::query(
            "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, ?, 1)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(uid)
        .bind(feed_id)
        .bind(folder)
        .execute(&env.pool)
        .await
        .expect("insert folder refresh subscription");
    }

    let current = now();
    assert!(
        acquire_refresh_lease_at(&env.db(), &leased_feed, "active-lease", current + 300, current)
            .await
            .expect("hold lease on one feed")
    );

    let response = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/folders/refresh",
            &token,
            Some(r#"{"folder":"Tech"}"#.to_owned()),
        ))
        .await
        .expect("refresh Tech folder");
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response_json(response).await;
    assert_eq!(body["folder"], "Tech");
    assert_eq!(body["total"], 2);
    assert_eq!(body["refreshed"], 0);
    assert_eq!(body["skipped"], 1);
    assert_eq!(body["failed"], 1);

    let other_folder_attempted: Option<i64> =
        sqlx::query_scalar("SELECT last_attempted_at FROM feeds WHERE id = ?")
            .bind(&other_folder_feed)
            .fetch_one(&env.pool)
            .await
            .expect("read other folder feed");
    assert!(other_folder_attempted.is_none());

    let other_user_attempted: Option<i64> =
        sqlx::query_scalar("SELECT last_attempted_at FROM feeds WHERE id = ?")
            .bind(&other_user_feed)
            .fetch_one(&env.pool)
            .await
            .expect("read other user feed");
    assert!(other_user_attempted.is_none());
}

#[tokio::test]
async fn feed_refresh_errors_are_descriptive_and_persisted() {
    assert_eq!(
        describe_http_status(StatusCode::FORBIDDEN),
        "HTTP 403 Forbidden (access denied or blocked by server)."
    );
    assert_eq!(
        describe_http_status(StatusCode::NOT_FOUND),
        "HTTP 404 Not Found (feed URL not found)."
    );
    assert_eq!(
        describe_http_status(StatusCode::GONE),
        "HTTP 410 Gone (feed URL not found)."
    );
    assert_eq!(
        describe_http_status(StatusCode::TOO_MANY_REQUESTS),
        "HTTP 429 Too Many Requests (rate limited)."
    );
    assert_eq!(
        describe_http_status(StatusCode::BAD_GATEWAY),
        "HTTP 502 Bad Gateway (feed server error)."
    );
    assert_eq!(
        describe_http_status(StatusCode::IM_A_TEAPOT),
        "HTTP 418 I'm a teapot."
    );

    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "descriptive-error-owner").await;
    let feed_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO feeds (id, url, title) VALUES (?, 'http://127.0.0.1/blocked.xml', 'Blocked')")
        .bind(&feed_id)
        .execute(&env.pool)
        .await
        .expect("insert blocked feed");
    sqlx::query("INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', 1)")
        .bind(Uuid::new_v4().to_string())
        .bind(user_id)
        .bind(&feed_id)
        .execute(&env.pool)
        .await
        .expect("insert subscription");

    let refreshed = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            &format!("/api/feeds/{feed_id}/refresh"),
            &token,
            None,
        ))
        .await
        .expect("refresh blocked feed");
    assert_eq!(refreshed.status(), StatusCode::BAD_GATEWAY);
    let body: serde_json::Value = response_json(refreshed).await;
    assert_eq!(
        body["error"],
        "Blocked destination (non-public address)."
    );

    let feeds_res = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/feeds", &token, None))
        .await
        .expect("list feeds");
    assert_eq!(feeds_res.status(), StatusCode::OK);
    let feeds: Vec<serde_json::Value> = response_json(feeds_res).await;
    assert_eq!(feeds.len(), 1);
    assert_eq!(
        feeds[0]["last_error"],
        "Blocked destination (non-public address)."
    );
    assert_eq!(feeds[0]["consecutive_failures"], 1);
}

#[test]
fn parse_feed_prepends_summary_featured_image_and_strips_summary_html() {
    let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
  <channel>
    <title>Example Motor</title>
    <link>https://example.com/</link>
    <description>Cars</description>
    <item>
      <title>New SUV</title>
      <link>https://example.com/new-suv</link>
      <guid>https://example.com/new-suv</guid>
      <description><![CDATA[<img width="875" height="492" src="https://cdn.example.com/featured.jpg" alt="Hero" /> Lead excerpt &amp; intro.]]></description>
      <content:encoded><![CDATA[<p>First paragraph.</p><p><img src="https://cdn.example.com/body-photo.jpg" alt="Body" /></p>]]></content:encoded>
    </item>
    <item>
      <title>Already Has Featured</title>
      <link>https://example.com/already</link>
      <guid>https://example.com/already</guid>
      <description><![CDATA[<img src="https://cdn.example.com/featured-2.jpg" alt="Hero 2" /> Summary text.]]></description>
      <content:encoded><![CDATA[<p><img src="https://cdn.example.com/featured-2.jpg" alt="Hero 2" /></p><p>Body text.</p>]]></content:encoded>
    </item>
  </channel>
</rss>"#;

    let parsed = parse_feed_with_base_uri(
        xml,
        None,
        None,
        "https://example.com/feed.xml",
        "https://example.com/feed.xml",
    )
    .expect("parse wordpress-style RSS feed");
    assert_eq!(parsed.entries.len(), 2);

    let first = &parsed.entries[0];
    assert_eq!(first.summary.as_deref(), Some("Lead excerpt & intro."));
    let first_html = first.content_html.as_deref().expect("first content_html");
    let featured_pos = first_html
        .find("https://cdn.example.com/featured.jpg")
        .expect("featured image should be prepended");
    let body_pos = first_html
        .find("First paragraph.")
        .expect("body text should remain");
    assert!(featured_pos < body_pos);
    assert!(first_html.contains("https://cdn.example.com/body-photo.jpg"));

    let second = &parsed.entries[1];
    assert_eq!(second.summary.as_deref(), Some("Summary text."));
    let second_html = second.content_html.as_deref().expect("second content_html");
    assert_eq!(
        second_html
            .matches("https://cdn.example.com/featured-2.jpg")
            .count(),
        1,
        "featured image should not be duplicated when already present in content:encoded"
    );
}

#[tokio::test]
async fn list_feeds_reports_articles_published_in_last_week() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "weekly-stats-owner").await;
    let feed_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO feeds (id, url, title) VALUES (?, 'https://example.com/weekly.xml', 'Weekly')")
        .bind(&feed_id)
        .execute(&env.pool)
        .await
        .expect("insert feed");
    sqlx::query("INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES (?, ?, ?, 'Inbox', 1)")
        .bind(Uuid::new_v4().to_string())
        .bind(user_id)
        .bind(&feed_id)
        .execute(&env.pool)
        .await
        .expect("insert subscription");

    let current = now();
    let one_day_ago = chrono::DateTime::<chrono::Utc>::from_timestamp(current - 24 * 60 * 60, 0)
        .unwrap()
        .to_rfc3339();
    let five_days_ago =
        chrono::DateTime::<chrono::Utc>::from_timestamp(current - 5 * 24 * 60 * 60, 0)
            .unwrap()
            .to_rfc3339();
    let fourteen_days_ago =
        chrono::DateTime::<chrono::Utc>::from_timestamp(current - 14 * 24 * 60 * 60, 0)
            .unwrap()
            .to_rfc3339();

    for (idx, (published_at, created_at)) in [
        (Some(one_day_ago), current),
        (Some(five_days_ago), current),
        (Some(fourteen_days_ago), current),
        (None, current - 2 * 24 * 60 * 60),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO entries (id, feed_id, guid, title, published_at, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&feed_id)
        .bind(format!("guid-{idx}"))
        .bind(format!("Title {idx}"))
        .bind(published_at)
        .bind(created_at)
        .execute(&env.pool)
        .await
        .expect("insert entry");
    }

    let response = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/feeds", &token, None))
        .await
        .expect("list feeds");
    assert_eq!(response.status(), StatusCode::OK);
    let feeds: Vec<serde_json::Value> = response_json(response).await;
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0]["articles_per_week"], 3);
}

fn mcp_request(
    token: Option<&str>,
    host: &str,
    origin: Option<&str>,
    payload: serde_json::Value,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .header(header::HOST, host)
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(origin) = origin {
        builder = builder.header(header::ORIGIN, origin);
    }
    builder
        .body(Body::from(payload.to_string()))
        .expect("build MCP request")
}

#[tokio::test]
async fn mcp_tokens_crud_is_account_scoped_and_validated() {
    let env = test_environment().await;
    let (_user_a, session_a) = add_user(&env.pool, "mcp-token-a").await;
    let (_user_b, session_b) = add_user(&env.pool, "mcp-token-b").await;

    let empty_name = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/mcp/tokens",
            &session_a,
            Some(serde_json::json!({ "name": "   " }).to_string()),
        ))
        .await
        .expect("reject empty token name");
    assert_eq!(empty_name.status(), StatusCode::BAD_REQUEST);

    let too_long = "x".repeat(65);
    let long_name = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/mcp/tokens",
            &session_a,
            Some(serde_json::json!({ "name": too_long }).to_string()),
        ))
        .await
        .expect("reject long token name");
    assert_eq!(long_name.status(), StatusCode::BAD_REQUEST);

    let created_res = env
        .app
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/mcp/tokens",
            &session_a,
            Some(serde_json::json!({ "name": "Claude Desktop" }).to_string()),
        ))
        .await
        .expect("create token");
    assert_eq!(created_res.status(), StatusCode::CREATED);
    let created: serde_json::Value = response_json(created_res).await;
    let token_id = created["id"].as_str().unwrap().to_owned();
    let raw_token = created["token"].as_str().unwrap().to_owned();
    assert!(raw_token.starts_with("flm_"));
    assert_eq!(created["name"], "Claude Desktop");
    assert_eq!(created["token_prefix"], &raw_token[..12]);

    let list_a_res = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/mcp/tokens", &session_a, None))
        .await
        .expect("list user A tokens");
    assert_eq!(list_a_res.status(), StatusCode::OK);
    let list_a: Vec<serde_json::Value> = response_json(list_a_res).await;
    assert_eq!(list_a.len(), 1);
    assert!(list_a[0].get("token").is_none());

    let list_b_res = env
        .app
        .clone()
        .oneshot(request(Method::GET, "/api/mcp/tokens", &session_b, None))
        .await
        .expect("list user B tokens");
    let list_b: Vec<serde_json::Value> = response_json(list_b_res).await;
    assert!(list_b.is_empty());

    let delete_other = env
        .app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/api/mcp/tokens/{token_id}"),
            &session_b,
            None,
        ))
        .await
        .expect("deny user B deleting user A token");
    assert_eq!(delete_other.status(), StatusCode::NOT_FOUND);

    let delete_own = env
        .app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/api/mcp/tokens/{token_id}"),
            &session_a,
            None,
        ))
        .await
        .expect("revoke own token");
    assert_eq!(delete_own.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn remote_mcp_streamable_http_authenticates_scopes_and_executes_tools() {
    let env = test_environment().await;
    let (user_a, session_a) = add_user(&env.pool, "remote-mcp-a").await;
    let (user_b, session_b) = add_user(&env.pool, "remote-mcp-b").await;

    let feed_a = subscribe(&env.pool, user_a, "https://example.com/a.xml", "Feed A").await;
    let _feed_b = subscribe(&env.pool, user_b, "https://example.com/b.xml", "Feed B").await;
    sqlx::query(
        "INSERT INTO entries (id, feed_id, guid, title, summary, content_html, published_at, created_at) \
         VALUES ('entry-a1', ?, 'guid-a1', 'Rust Remote MCP', '<p>Summary A1</p>', '<p>Full body A1</p>', '2026-12-14T10:00:00Z', 100)",
    )
    .bind(&feed_a)
    .execute(&env.pool)
    .await
    .expect("insert entry for user A");

    let missing_auth = env
        .app
        .clone()
        .oneshot(mcp_request(
            None,
            "localhost:5173",
            None,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1.0" }
                }
            }),
        ))
        .await
        .expect("reject unauthenticated MCP request");
    assert_eq!(missing_auth.status(), StatusCode::UNAUTHORIZED);
    assert!(missing_auth.headers().contains_key(header::WWW_AUTHENTICATE));

    let invalid_auth = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some("flm_invalid_token"),
            "localhost:5173",
            None,
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        ))
        .await
        .expect("reject invalid MCP token");
    assert_eq!(invalid_auth.status(), StatusCode::UNAUTHORIZED);

    let created_a: serde_json::Value = response_json(
        env.app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/mcp/tokens",
                &session_a,
                Some(serde_json::json!({ "name": "Client A" }).to_string()),
            ))
            .await
            .expect("create token A"),
    )
    .await;
    let token_a_id = created_a["id"].as_str().unwrap().to_owned();
    let token_a = created_a["token"].as_str().unwrap().to_owned();

    let created_b: serde_json::Value = response_json(
        env.app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/mcp/tokens",
                &session_b,
                Some(serde_json::json!({ "name": "Client B" }).to_string()),
            ))
            .await
            .expect("create token B"),
    )
    .await;
    let token_b = created_b["token"].as_str().unwrap().to_owned();

    let init_res = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&token_a),
            "localhost:5173",
            None,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "1.0" }
                }
            }),
        ))
        .await
        .expect("initialize MCP");
    assert_eq!(init_res.status(), StatusCode::OK);
    let init_json: serde_json::Value = response_json(init_res).await;
    assert_eq!(init_json["result"]["protocolVersion"], "2025-03-26");

    let tools_res = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&token_a),
            "localhost:5173",
            None,
            serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        ))
        .await
        .expect("list MCP tools");
    assert_eq!(tools_res.status(), StatusCode::OK);
    let tools_json: serde_json::Value = response_json(tools_res).await;
    let tool_names: Vec<&str> = tools_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(tool_names.len(), 13);
    for expected in [
        "list_feeds",
        "list_articles",
        "get_article",
        "set_article_read",
        "set_article_saved",
        "update_feed",
        "delete_feed",
        "list_boards",
        "list_board_entries",
        "save_to_board",
        "list_filter_rules",
        "create_filter_rule",
        "delete_filter_rule",
    ] {
        assert!(tool_names.contains(&expected));
    }

    let feeds_res = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&token_a),
            "localhost:5173",
            None,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "list_feeds", "arguments": {} }
            }),
        ))
        .await
        .expect("call list_feeds");
    assert_eq!(feeds_res.status(), StatusCode::OK);
    let feeds_json: serde_json::Value = response_json(feeds_res).await;
    let feeds_text = feeds_json["result"]["content"][0]["text"].as_str().unwrap();
    let feeds: Vec<serde_json::Value> = serde_json::from_str(feeds_text).unwrap();
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0]["title"], "Feed A");

    let user_b_articles: serde_json::Value = response_json(
        env.app
            .clone()
            .oneshot(mcp_request(
                Some(&token_b),
                "localhost:5173",
                None,
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": { "name": "list_articles", "arguments": { "state": "all" } }
                }),
            ))
            .await
            .expect("call list_articles as user B"),
    )
    .await;
    let user_b_text = user_b_articles["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let user_b_list: Vec<serde_json::Value> = serde_json::from_str(user_b_text).unwrap();
    assert!(user_b_list.is_empty());

    let mark_read_res = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&token_a),
            "localhost:5173",
            None,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "set_article_read", "arguments": { "entry_id": "entry-a1", "is_read": true } }
            }),
        ))
        .await
        .expect("mark read via remote MCP");
    assert_eq!(mark_read_res.status(), StatusCode::OK);

    let mark_saved_res = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&token_a),
            "localhost:5173",
            None,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "set_article_saved", "arguments": { "entry_id": "entry-a1", "is_saved": true } }
            }),
        ))
        .await
        .expect("save via remote MCP");
    assert_eq!(mark_saved_res.status(), StatusCode::OK);

    let detail_json: serde_json::Value = response_json(
        env.app
            .clone()
            .oneshot(mcp_request(
                Some(&token_a),
                "localhost:5173",
                None,
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 7,
                    "method": "tools/call",
                    "params": { "name": "get_article", "arguments": { "entry_id": "entry-a1" } }
                }),
            ))
            .await
            .expect("get article via remote MCP"),
    )
    .await;
    let detail: serde_json::Value =
        serde_json::from_str(detail_json["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(detail["is_read"], true);
    assert_eq!(detail["is_saved"], true);
    assert_eq!(detail["content_text"], "Full body A1");

    let last_used: Option<i64> =
        sqlx::query_scalar("SELECT last_used_at FROM mcp_tokens WHERE id = ?")
            .bind(&token_a_id)
            .fetch_one(&env.pool)
            .await
            .expect("fetch last_used_at");
    assert!(last_used.is_some());

    let revoke_res = env
        .app
        .clone()
        .oneshot(request(
            Method::DELETE,
            &format!("/api/mcp/tokens/{token_a_id}"),
            &session_a,
            None,
        ))
        .await
        .expect("revoke token A");
    assert_eq!(revoke_res.status(), StatusCode::NO_CONTENT);

    let after_revoke = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&token_a),
            "localhost:5173",
            None,
            serde_json::json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/list", "params": {} }),
        ))
        .await
        .expect("reject revoked token");
    assert_eq!(after_revoke.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn remote_mcp_respects_enabled_flag_and_host_origin_checks() {
    let env = test_environment().await;
    let (_user_id, session) = add_user(&env.pool, "mcp-sec-user").await;
    let created: serde_json::Value = response_json(
        env.app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/mcp/tokens",
                &session,
                Some(serde_json::json!({ "name": "Security Test" }).to_string()),
            ))
            .await
            .expect("create token"),
    )
    .await;
    let raw_token = created["token"].as_str().unwrap().to_owned();

    let bad_host = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&raw_token),
            "evil.example.com",
            None,
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        ))
        .await
        .expect("reject disallowed Host");
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);

    let bad_origin = env
        .app
        .clone()
        .oneshot(mcp_request(
            Some(&raw_token),
            "localhost:5173",
            Some("https://evil.example.com"),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        ))
        .await
        .expect("reject disallowed Origin");
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    let public_url = Url::parse("http://localhost:5173").unwrap();
    let db = DbPool::Sqlite(env.pool.clone());
    let disabled_app = app_router(AppState {
        pool: db.clone(),
        oidc: None,
        local_user_id: None,
        http: reqwest::Client::builder().redirect(Policy::none()).build().unwrap(),
        public_origin: "http://localhost:5173".to_owned(),
        cookie_secure: false,
        poll_minutes: 20,
        mcp_remote_enabled: false,
        mcp_service: build_mcp_service(db, &public_url, None),
    });
    let disabled_res = disabled_app
        .oneshot(mcp_request(
            Some(&raw_token),
            "localhost:5173",
            None,
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        ))
        .await
        .expect("return 404 when remote MCP is disabled");
    assert_eq!(disabled_res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mark_all_read_supports_older_than_days_entry_ids_and_undo_and_recently_read() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "user-granular").await;
    let cookie = format!("{SESSION_COOKIE}={token}");

    let now_ts = now();
    let old_iso = chrono::DateTime::from_timestamp(now_ts - 10 * 86_400, 0)
        .unwrap()
        .to_rfc3339();
    let mid_iso = chrono::DateTime::from_timestamp(now_ts - 2 * 86_400, 0)
        .unwrap()
        .to_rfc3339();
    let fresh_iso = chrono::DateTime::from_timestamp(now_ts - 3600, 0)
        .unwrap()
        .to_rfc3339();

    sqlx::query("INSERT INTO feeds (id, url, title) VALUES ('f-gran', 'https://gran.test/rss', 'Gran Feed')")
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES ('s-gran', ?, 'f-gran', 'Tech', 1)")
        .bind(user_id)
        .execute(&env.pool)
        .await
        .unwrap();
    for (id, title, pub_at) in [
        ("e-old", "Old Entry", &old_iso),
        ("e-mid", "Mid Entry", &mid_iso),
        ("e-fresh", "Fresh Entry", &fresh_iso),
    ] {
        sqlx::query(
            "INSERT INTO entries (id, feed_id, guid, url, title, published_at, created_at) VALUES (?, 'f-gran', ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(id)
        .bind(format!("https://gran.test/{id}"))
        .bind(title)
        .bind(pub_at)
        .bind(now_ts)
        .execute(&env.pool)
        .await
        .unwrap();
    }

    // 1. Mark older than 5 days -> should only mark e-old and return its id
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/entries/read-all")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:5173")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "feed_id": "f-gran", "older_than_days": 5 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = response_json(res).await;
    assert_eq!(body["updated"], 1);
    assert_eq!(body["entry_ids"], serde_json::json!(["e-old"]));

    // 2. Undo via /api/entries/bulk
    let undo_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/entries/bulk")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:5173")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "ids": ["e-old"], "read": false }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(undo_res.status(), StatusCode::NO_CONTENT);

    // 3. Mark specific entry_ids -> e-old and e-mid
    let ids_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/entries/read-all")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:5173")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "entry_ids": ["e-old", "e-mid"] }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ids_res.status(), StatusCode::OK);
    let ids_body: serde_json::Value = response_json(ids_res).await;
    assert_eq!(ids_body["updated"], 2);

    // Make e-old read timestamp newer than e-mid to verify recently_read ordering
    sqlx::query("UPDATE entry_states SET updated_at = ? WHERE user_id = ? AND entry_id = 'e-old'")
        .bind(now_ts + 100)
        .bind(user_id)
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE entry_states SET updated_at = ? WHERE user_id = ? AND entry_id = 'e-mid'")
        .bind(now_ts + 10)
        .bind(user_id)
        .execute(&env.pool)
        .await
        .unwrap();

    // 4. GET /api/entries?state=recently_read should return e-old before e-mid
    let recent_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/entries?state=recently_read")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(recent_res.status(), StatusCode::OK);
    let recent: Vec<serde_json::Value> = response_json(recent_res).await;
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0]["id"], "e-old");
    assert_eq!(recent[1]["id"], "e-mid");
}

#[test]
fn boolean_pattern_matching_supports_and_or_and_exclusions() {
    assert!(pattern_matches("Rust async runtime release", "rust"));
    assert!(pattern_matches("Rust async runtime release", "rust AND async"));
    assert!(!pattern_matches("Rust sync runtime release", "rust AND async"));
    assert!(pattern_matches("Go 1.24 released", "rust OR go"));
    assert!(pattern_matches("Rust 1.90 released", "rust -beta"));
    assert!(!pattern_matches("Rust 1.90 beta released", "rust -beta"));
    assert!(pattern_matches(
        "New Zig compiler release",
        "rust OR zig -nightly"
    ));
    assert!(!pattern_matches(
        "New Zig nightly release",
        "rust OR zig -nightly"
    ));
}

#[tokio::test]
async fn expired_filter_rules_ignored_and_target_board_auto_saves_on_ingestion() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "user-phase2-rules").await;
    let cookie = format!("{SESSION_COOKIE}={token}");

    sqlx::query("INSERT INTO feeds (id, url, title) VALUES ('f-p2', 'https://p2.test/rss', 'P2 Feed')")
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES ('s-p2', ?, 'f-p2', 'Tech', 1)")
        .bind(user_id)
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO boards (id, user_id, name, created_at) VALUES ('b-auto', ?, 'AutoBoard', 1)")
        .bind(user_id)
        .execute(&env.pool)
        .await
        .unwrap();

    // Expired mute rule should not hide "Secret"
    sqlx::query(
        "INSERT INTO filter_rules (id, user_id, scope_type, scope_value, match_field, pattern, action, target_board_id, expires_at, created_at) \
         VALUES ('r-exp', ?, 'global', NULL, 'title', 'secret', 'mute', NULL, ?, 1)",
    )
    .bind(user_id)
    .bind(now() - 60)
    .execute(&env.pool)
    .await
    .unwrap();

    // Active priority rule with boolean expression and target_board_id
    let create_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/rules")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:5173")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "scope_type": "global",
                        "match_field": "title",
                        "pattern": "rust -nightly",
                        "action": "priority",
                        "target_board_id": "b-auto",
                        "expires_in_days": 7
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_res.status(), StatusCode::OK);

    // Persist 3 entries: one matches auto-board, one excluded by -nightly, one has "Secret"
    persist_entries(
        &DbPool::Sqlite(env.pool.clone()),
        "f-p2",
        vec![
            ParsedEntry {
                guid: "g-1".to_owned(),
                url: Some("https://p2.test/1".to_owned()),
                title: "Rust release notes".to_owned(),
                author: Some("Alice".to_owned()),
                summary: Some("Release summary".to_owned()),
                content_html: None,
                media_url: None,
                media_type: None,
                published_at: None,
            },
            ParsedEntry {
                guid: "g-2".to_owned(),
                url: Some("https://p2.test/2".to_owned()),
                title: "Rust nightly notes".to_owned(),
                author: Some("Alice".to_owned()),
                summary: Some("Nightly".to_owned()),
                content_html: None,
                media_url: None,
                media_type: None,
                published_at: None,
            },
            ParsedEntry {
                guid: "g-3".to_owned(),
                url: Some("https://p2.test/3".to_owned()),
                title: "Secret announcement".to_owned(),
                author: Some("Bob".to_owned()),
                summary: None,
                content_html: None,
                media_url: None,
                media_type: None,
                published_at: None,
            },
        ],
    )
    .await
    .unwrap();

    // Expired mute rule did not hide "Secret announcement"
    let list_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/entries?state=unread")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_res.status(), StatusCode::OK);
    let list_body: Vec<serde_json::Value> = response_json(list_res).await;
    assert_eq!(list_body.len(), 3);

    // Only "Rust release notes" was auto-saved to AutoBoard
    let board_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/boards/b-auto/entries")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(board_res.status(), StatusCode::OK);
    let board_items: Vec<serde_json::Value> = response_json(board_res).await;
    assert_eq!(board_items.len(), 1);
    assert_eq!(board_items[0]["title"], "Rust release notes");
}

#[tokio::test]
async fn board_atom_feed_token_lifecycle_and_xml_output() {
    let env = test_environment().await;
    let (user_id, token) = add_user(&env.pool, "user-board-rss").await;
    let cookie = format!("{SESSION_COOKIE}={token}");

    sqlx::query("INSERT INTO feeds (id, url, title) VALUES ('f-br', 'https://br.test/rss', 'BR Feed')")
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO entries (id, feed_id, guid, url, title, author, summary, created_at) VALUES ('e-br', 'f-br', 'g-br', 'https://br.test/1', 'Atom & Feed Title', 'Carol', 'Body text', 1)")
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO boards (id, user_id, name, created_at) VALUES ('b-rss', ?, 'Curated Picks', 1)")
        .bind(user_id)
        .execute(&env.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO board_entries (board_id, user_id, entry_id, note, highlights_json, added_at) VALUES ('b-rss', ?, 'e-br', 'Worth reading', ?, 100)")
        .bind(user_id)
        .bind(serde_json::json!(["Key quote"]).to_string())
        .execute(&env.pool)
        .await
        .unwrap();

    // Enable feed token
    let tok_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/boards/b-rss/feed-token")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:5173")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tok_res.status(), StatusCode::OK);
    let tok_body: serde_json::Value = response_json(tok_res).await;
    let feed_token = tok_body["feed_token"].as_str().unwrap().to_owned();

    // Public Atom feed serves escaped XML including note and highlight
    let feed_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/boards/feed/{feed_token}.xml"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(feed_res.status(), StatusCode::OK);
    assert_eq!(
        feed_res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/atom+xml; charset=utf-8")
    );
    let xml = String::from_utf8(
        axum::body::to_bytes(feed_res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(xml.contains("http://www.w3.org/2005/Atom"));
    assert!(xml.contains("Atom &amp; Feed Title"));
    assert!(xml.contains("Worth reading"));
    assert!(xml.contains("Key quote"));

    // Revoke token -> 404
    let revoke_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/boards/b-rss/feed-token")
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, "http://localhost:5173")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoke_res.status(), StatusCode::NO_CONTENT);

    let gone_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/boards/feed/{feed_token}.xml"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gone_res.status(), StatusCode::NOT_FOUND);
}
