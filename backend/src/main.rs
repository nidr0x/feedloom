use std::{
    borrow::Cow,
    error::Error,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ammonia::Builder as HtmlBuilder;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use dom_smoothie::{Config as ReadabilityConfig, Readability};
use feed_rs::{model::Feed as ParsedFeedModel, parser};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointMaybeSet, EndpointNotSet,
    EndpointSet, IssuerUrl, Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope,
    TokenResponse,
    core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata},
    reqwest::{self, redirect::Policy},
};
use opml::{OPML, Outline};
use scraper::{Html as ScrapedHtml, Selector};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Postgres, QueryBuilder, Sqlite};
use tokio::net::lookup_host;
use tower_http::{
    services::{ServeDir, ServeFile},
    trace::TraceLayer,
};
use url::{Host, Url};
use uuid::Uuid;

mod db;
#[allow(dead_code)]
mod db_backup;
mod mcp;
mod search;

use db::{
    DbPool, DbTx, db_execute, db_fetch_all, db_fetch_all_scalar, db_fetch_one, db_fetch_optional,
    db_fetch_optional_scalar, db_fetch_scalar,
};

const SESSION_COOKIE: &str = "feedloom_session";
const OIDC_STATE_COOKIE: &str = "feedloom_oidc_state";
const SESSION_SECONDS: i64 = 14 * 24 * 60 * 60;
const MAX_FEED_BYTES: usize = 6 * 1024 * 1024;
const MAX_ARTICLE_BYTES: usize = 6 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_RETRY_BACKOFF_SECONDS: u64 = 6 * 60 * 60;
const REFRESH_LEASE_SECONDS: i64 = 5 * 60;
const POLL_CONCURRENCY: usize = 4;

type OidcCoreClient = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

type McpHttpService = rmcp::transport::streamable_http_server::StreamableHttpService<
    mcp::FeedloomMcp,
    rmcp::transport::streamable_http_server::session::never::NeverSessionManager,
>;

#[derive(Clone)]
struct AppState {
    pool: DbPool,
    oidc: Option<Arc<OidcContext>>,
    local_user_id: Option<i64>,
    http: reqwest::Client,
    public_origin: String,
    cookie_secure: bool,
    poll_minutes: u64,
    mcp_remote_enabled: bool,
    mcp_service: Arc<McpHttpService>,
}

struct OidcContext {
    client: OidcCoreClient,
    http: reqwest::Client,
    issuer: String,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: Cow<'static, str>,
}

#[derive(Serialize)]
struct ErrorBody {
    error: Cow<'static, str>,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The request could not be completed.",
        )
    }

    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "Authentication is required.")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

#[derive(Serialize)]
struct SessionInfo {
    authenticated: bool,
    oidc_configured: bool,
    remote_mcp_enabled: bool,
    remote_mcp_url: String,
    user: Option<SessionUser>,
}

#[derive(Serialize, FromRow)]
struct McpTokenDto {
    id: String,
    name: String,
    token_prefix: String,
    created_at: i64,
    last_used_at: Option<i64>,
}

#[derive(Deserialize)]
struct CreateMcpTokenInput {
    name: String,
}

#[derive(Serialize)]
struct CreatedMcpTokenDto {
    id: String,
    name: String,
    token_prefix: String,
    token: String,
    created_at: i64,
}

#[derive(FromRow)]
struct McpTokenAuthRow {
    id: String,
    user_id: i64,
    last_used_at: Option<i64>,
}

#[derive(Serialize)]
struct SessionUser {
    id: i64,
    subject: String,
}

#[derive(Serialize, FromRow)]
struct FeedRow {
    id: String,
    title: String,
    url: String,
    site_url: Option<String>,
    folder: String,
    unread_count: i64,
    last_updated_at: Option<i64>,
    last_attempted_at: Option<i64>,
    next_attempt_at: Option<i64>,
    last_error: Option<String>,
    consecutive_failures: i64,
    articles_per_week: i64,
    latest_entry_at: Option<String>,
    layout_mode: Option<String>,
    layout_density: Option<String>,
}

#[derive(Serialize)]
struct FeedDto {
    id: String,
    title: String,
    url: String,
    site_url: Option<String>,
    folder: String,
    folders: Vec<String>,
    unread_count: i64,
    last_updated_at: Option<i64>,
    last_attempted_at: Option<i64>,
    next_attempt_at: Option<i64>,
    last_error: Option<String>,
    consecutive_failures: i64,
    articles_per_week: i64,
    latest_entry_at: Option<String>,
    layout_mode: Option<String>,
    layout_density: Option<String>,
}

#[derive(Serialize)]
struct FeedViewPreferenceDto {
    layout_mode: String,
    layout_density: String,
}

#[derive(Deserialize)]
struct FeedViewPreferenceInput {
    layout_mode: String,
    layout_density: String,
}

#[derive(Serialize, FromRow)]
struct EntryDto {
    id: String,
    feed_id: String,
    feed_title: String,
    title: String,
    url: Option<String>,
    author: Option<String>,
    summary: Option<String>,
    content_html: Option<String>,
    full_text_html: Option<String>,
    media_url: Option<String>,
    media_type: Option<String>,
    published_at: Option<String>,
    is_read: bool,
    is_saved: bool,
    #[sqlx(default)]
    is_priority: bool,
    #[sqlx(default)]
    duplicate_count: i64,
}

#[derive(Deserialize)]
struct AddFeedInput {
    url: String,
    folder: Option<String>,
    folders: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct DiscoverFeedInput {
    url: String,
}

#[derive(Serialize)]
struct FeedCandidate {
    url: String,
    title: String,
    mime_type: String,
}

#[derive(Serialize)]
struct DiscoverFeedResult {
    candidates: Vec<FeedCandidate>,
}

#[derive(Deserialize)]
struct EntryQuery {
    feed_id: Option<String>,
    folder: Option<String>,
    state: Option<String>,
    q: Option<String>,
    after: Option<String>,
    sort: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
}

#[derive(Serialize, FromRow)]
struct PreferencesDto {
    theme: String,
    external_images_enabled: bool,
    article_retention_days: i64,
    keyboard_shortcuts_enabled: bool,
    feed_refresh_minutes: i64,
    mark_read_on_scroll: bool,
    dedup_enabled: bool,
}

#[derive(Deserialize)]
struct PreferencesInput {
    theme: String,
    external_images_enabled: bool,
    #[serde(default)]
    article_retention_days: i64,
    #[serde(default = "default_true")]
    keyboard_shortcuts_enabled: bool,
    #[serde(default)]
    feed_refresh_minutes: i64,
    #[serde(default)]
    mark_read_on_scroll: bool,
    #[serde(default)]
    dedup_enabled: bool,
}

#[derive(Serialize, FromRow)]
struct ExtractedTextDto {
    full_text_html: String,
    fetched_at: i64,
}

#[derive(Serialize)]
struct OpmlPreviewItem {
    url: String,
    title: String,
    folder: String,
    status: String,
}

#[derive(Deserialize)]
struct ImageQuery {
    url: String,
}

#[derive(Deserialize)]
struct ReadInput {
    read: bool,
}

#[derive(Deserialize)]
struct SaveInput {
    saved: bool,
}

#[derive(Deserialize)]
struct BulkEntryInput {
    ids: Vec<String>,
    read: Option<bool>,
    saved: Option<bool>,
}

#[derive(Deserialize)]
struct ReadAllInput {
    feed_id: Option<String>,
    folder: Option<String>,
    older_than_days: Option<i64>,
    entry_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct MoveFeedInput {
    folder: Option<String>,
    folders: Option<Vec<String>>,
    auto_full_text: Option<bool>,
}

#[derive(Serialize, FromRow)]
struct BoardDto {
    id: String,
    name: String,
    created_at: i64,
    entry_count: i64,
    feed_token: Option<String>,
}

#[derive(Deserialize)]
struct CreateBoardInput {
    name: String,
}

#[derive(Deserialize)]
struct BoardEntryInput {
    note: Option<String>,
    highlights: Option<Vec<String>>,
}

#[derive(Serialize)]
struct BoardEntryDto {
    #[serde(flatten)]
    entry: EntryDto,
    note: Option<String>,
    highlights: Vec<String>,
    added_at: i64,
}

#[derive(Serialize, FromRow)]
struct FilterRuleDto {
    id: String,
    scope_type: String,
    scope_value: Option<String>,
    match_field: String,
    pattern: String,
    action: String,
    target_board_id: Option<String>,
    expires_at: Option<i64>,
    created_at: i64,
}

#[derive(Deserialize)]
struct CreateFilterRuleInput {
    scope_type: Option<String>,
    scope_value: Option<String>,
    match_field: Option<String>,
    pattern: String,
    action: Option<String>,
    target_board_id: Option<String>,
    expires_in_days: Option<i64>,
}

#[derive(Deserialize)]
struct BulkDeleteFeedsInput {
    feed_ids: Vec<String>,
}

#[derive(Deserialize)]
struct RenameFolderInput {
    from: String,
    to: String,
}

#[derive(Deserialize)]
struct RefreshFolderInput {
    folder: String,
}

#[derive(Serialize)]
struct RefreshFolderResult {
    folder: String,
    total: usize,
    refreshed: usize,
    skipped: usize,
    failed: usize,
}

#[derive(Serialize, Deserialize)]
struct BackupPreferences {
    theme: String,
    external_images_enabled: bool,
    #[serde(default)]
    article_retention_days: i64,
    #[serde(default = "default_true")]
    keyboard_shortcuts_enabled: bool,
    #[serde(default)]
    feed_refresh_minutes: i64,
}

#[derive(Serialize, Deserialize)]
struct BackupSubscription {
    url: String,
    title: String,
    site_url: Option<String>,
    folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout_density: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct BackupEntryState {
    feed_url: String,
    guid: String,
    is_read: bool,
    is_saved: bool,
}

#[derive(Serialize, Deserialize)]
struct BackupRetentionReadMarker {
    feed_url: String,
    guid: String,
}

#[derive(Serialize, Deserialize)]
struct BackupSavedArticle {
    feed_url: String,
    feed_title: String,
    folder: String,
    guid: String,
    url: Option<String>,
    title: String,
    author: Option<String>,
    summary: Option<String>,
    content_html: Option<String>,
    full_text_html: Option<String>,
    published_at: Option<String>,
    is_read: bool,
}

#[derive(Serialize, Deserialize)]
struct BackupDocument {
    version: u32,
    exported_at: String,
    preferences: BackupPreferences,
    subscriptions: Vec<BackupSubscription>,
    article_states: Vec<BackupEntryState>,
    #[serde(default)]
    retention_read_markers: Vec<BackupRetentionReadMarker>,
    #[serde(default)]
    saved_articles: Vec<BackupSavedArticle>,
}

#[derive(Serialize, FromRow)]
struct BackupExportSubscription {
    url: String,
    title: String,
    site_url: Option<String>,
    folder: String,
    layout_mode: Option<String>,
    layout_density: Option<String>,
}

#[derive(Serialize, FromRow)]
struct BackupExportEntryState {
    feed_url: String,
    guid: String,
    is_read: bool,
    is_saved: bool,
}

#[derive(Serialize, FromRow)]
struct BackupExportSavedArticle {
    feed_url: String,
    feed_title: String,
    folder: String,
    guid: String,
    url: Option<String>,
    title: String,
    author: Option<String>,
    summary: Option<String>,
    content_html: Option<String>,
    full_text_html: Option<String>,
    published_at: Option<String>,
    is_read: bool,
}

#[derive(Deserialize)]
struct OidcCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

#[derive(FromRow)]
struct PendingOidcState {
    nonce: String,
    pkce_verifier: String,
    created_at: i64,
}

#[derive(Clone, FromRow)]
struct FeedForPoll {
    id: String,
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    consecutive_failures: i64,
}

struct ParsedEntry {
    guid: String,
    url: Option<String>,
    title: String,
    author: Option<String>,
    summary: Option<String>,
    content_html: Option<String>,
    media_url: Option<String>,
    media_type: Option<String>,
    published_at: Option<String>,
}

struct ParsedFeed {
    title: String,
    site_url: Option<String>,
    entries: Vec<ParsedEntry>,
    etag: Option<String>,
    last_modified: Option<String>,
}

enum FetchBody {
    NotModified,
    Body(Vec<u8>, Option<String>, Option<String>, Url),
}

#[derive(Debug)]
struct FetchError {
    message: String,
    retry_after_seconds: Option<u64>,
}

impl FetchError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_after_seconds: None,
        }
    }
}

impl From<&'static str> for FetchError {
    fn from(message: &'static str) -> Self {
        Self::new(message)
    }
}

impl From<String> for FetchError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

struct FetchedResource {
    bytes: Vec<u8>,
    content_type: String,
    final_url: Url,
}

#[derive(FromRow)]
struct CurrentUser {
    id: i64,
    subject: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let database_url =
        std::env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite://reader.db?mode=rwc".to_owned());
    let max_connections = match db::detect_kind(&database_url) {
        db::DbKind::Postgres => 10,
        db::DbKind::Sqlite => 5,
    };
    let pool = db::connect(&database_url, max_connections).await?;

    let http = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15))
        .user_agent("Feedloom/0.1")
        .build()?;
    let oidc_enabled = parse_bool_setting(std::env::var("OIDC_ENABLED").ok().as_deref(), false)
        .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))?;
    let oidc = load_oidc(oidc_enabled).await?;
    let public_url =
        std::env::var("APP_PUBLIC_URL").unwrap_or_else(|_| "http://localhost:5173".to_owned());
    let public_url = Url::parse(&public_url)?;
    if !matches!(public_url.scheme(), "http" | "https") || public_url.host().is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "APP_PUBLIC_URL must be an HTTP or HTTPS URL with a host",
        )
        .into());
    }
    let public_origin = public_url.origin().ascii_serialization();
    let listen_default = if oidc_enabled { "0.0.0.0" } else { "127.0.0.1" };
    let listen_ip = std::env::var("LISTEN_ADDR")
        .unwrap_or_else(|_| listen_default.to_owned())
        .parse::<IpAddr>()
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "LISTEN_ADDR must be an IP address",
            )
        })?;
    let allow_remote_local_auth = parse_bool_setting(
        std::env::var("LOCAL_AUTH_ALLOW_REMOTE").ok().as_deref(),
        false,
    )
    .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))?;
    if !oidc_enabled {
        validate_local_auth_network(listen_ip, &public_url, allow_remote_local_auth).map_err(
            |message| std::io::Error::new(std::io::ErrorKind::PermissionDenied, message),
        )?;
        if allow_remote_local_auth && (!listen_ip.is_loopback() || !is_loopback_url(&public_url)) {
            tracing::warn!(
                "Local authentication is reachable beyond localhost; restrict access to a trusted network or proxy"
            );
        }
    }
    let local_user_id = if oidc_enabled {
        None
    } else {
        Some(ensure_local_user(&pool).await?)
    };
    let cookie_secure = std::env::var("SESSION_COOKIE_SECURE")
        .map(|value| value.eq_ignore_ascii_case("true"))
        .unwrap_or(true);
    let poll_minutes = std::env::var("FEED_POLL_MINUTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value >= 5)
        .unwrap_or(20);
    let mcp_remote_enabled =
        parse_bool_setting(std::env::var("MCP_REMOTE_ENABLED").ok().as_deref(), true)
            .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))?;
    let mcp_allowed_hosts_env = std::env::var("MCP_ALLOWED_HOSTS").ok();
    let mcp_service = build_mcp_service(
        pool.clone(),
        &public_url,
        mcp_allowed_hosts_env.as_deref(),
    );

    let state = AppState {
        pool,
        oidc,
        local_user_id,
        http,
        public_origin,
        cookie_secure,
        poll_minutes,
        mcp_remote_enabled,
        mcp_service,
    };

    tokio::spawn(poll_loop(state.clone()));
    tokio::spawn(retention_loop(state.pool.clone()));

    let app = app_router(state.clone());

    let port = std::env::var("PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(8080);
    let listen_addr = SocketAddr::new(listen_ip, port);
    let listener = tokio::net::TcpListener::bind(listen_addr).await?;
    tracing::info!(%listen_addr, "Feedloom server started");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("Feedloom server shutting down");
}

fn app_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/session", get(get_session))
        .route(
            "/api/preferences",
            get(get_preferences).put(save_preferences),
        )
        .route("/api/image", get(proxy_image))
        .route("/api/favicon", get(proxy_favicon))
        .route("/api/feeds", get(list_feeds).post(add_feed))
        .route("/api/feeds/discover", post(discover_feed))
        .route("/api/feeds/bulk-delete", post(bulk_remove_feeds))
        .route(
            "/api/feeds/{feed_id}/view",
            axum::routing::put(save_feed_view_preference),
        )
        .route(
            "/api/feeds/{feed_id}",
            axum::routing::patch(move_feed).delete(remove_feed),
        )
        .route("/api/feeds/{feed_id}/refresh", post(refresh_feed))
        .route("/api/folders", axum::routing::patch(rename_folder))
        .route("/api/folders/refresh", post(refresh_folder))
        .route("/api/entries", get(list_entries))
        .route("/api/entries/bulk", post(update_entries_bulk))
        .route("/api/entries/read-all", post(mark_all_read))
        .route("/api/entries/{entry_id}/read", post(set_read))
        .route("/api/entries/{entry_id}/save", post(set_saved))
        .route("/api/entries/{entry_id}/extract", post(extract_full_text))
        .route("/api/backup/export", get(export_backup))
        .route(
            "/api/backup/import",
            post(import_backup).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/api/opml/import", post(import_opml))
        .route("/api/opml/preview", post(preview_opml))
        .route("/api/opml/export", get(export_opml))
        .route("/api/mcp/tokens", get(list_mcp_tokens).post(create_mcp_token))
        .route("/api/mcp/tokens/{token_id}", axum::routing::delete(revoke_mcp_token))
        .route("/api/boards", get(list_boards).post(create_board))
        .route("/api/boards/feed/{token}", get(serve_board_atom_feed))
        .route("/api/boards/{board_id}", axum::routing::delete(delete_board))
        .route(
            "/api/boards/{board_id}/feed-token",
            post(create_board_feed_token).delete(revoke_board_feed_token),
        )
        .route("/api/boards/{board_id}/entries", get(list_board_entries))
        .route(
            "/api/boards/{board_id}/entries/{entry_id}",
            post(upsert_board_entry).delete(remove_board_entry),
        )
        .route("/api/rules", get(list_filter_rules).post(create_filter_rule))
        .route("/api/rules/{rule_id}", axum::routing::delete(delete_filter_rule))
        .route("/mcp", axum::routing::any(handle_remote_mcp))
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
        .fallback_service(
            ServeDir::new("frontend/dist").fallback(ServeFile::new("frontend/dist/index.html")),
        )
        .layer(TraceLayer::new_for_http().make_span_with(trace_http_request))
        .with_state(state)
}

async fn load_oidc(enabled: bool) -> Result<Option<Arc<OidcContext>>, Box<dyn Error>> {
    if !enabled {
        tracing::info!("OIDC is disabled; using the local account");
        return Ok(None);
    }

    let issuer = std::env::var("OIDC_ISSUER_URL").unwrap_or_default();
    let client_id = std::env::var("OIDC_CLIENT_ID").unwrap_or_default();
    let client_secret = std::env::var("OIDC_CLIENT_SECRET").unwrap_or_default();
    let redirect_uri = std::env::var("OIDC_REDIRECT_URI").unwrap_or_default();

    if [
        issuer.as_str(),
        client_id.as_str(),
        client_secret.as_str(),
        redirect_uri.as_str(),
    ]
    .iter()
    .any(|value| value.is_empty())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "OIDC_ENABLED=true requires OIDC_ISSUER_URL, OIDC_CLIENT_ID, OIDC_CLIENT_SECRET and OIDC_REDIRECT_URI",
        )
        .into());
    }

    let issuer_url = IssuerUrl::new(issuer.clone())?;
    let redirect_url = RedirectUrl::new(redirect_uri)?;
    let http = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    let metadata = CoreProviderMetadata::discover_async(issuer_url, &http).await?;
    let client = CoreClient::from_provider_metadata(
        metadata,
        ClientId::new(client_id),
        Some(ClientSecret::new(client_secret)),
    )
    .set_redirect_uri(redirect_url);

    Ok(Some(Arc::new(OidcContext {
        client,
        http,
        issuer,
    })))
}

fn parse_bool_setting(value: Option<&str>, default: bool) -> Result<bool, &'static str> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(_) => Err("Boolean environment settings must be 'true' or 'false'"),
    }
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => {
            domain.eq_ignore_ascii_case("localhost") || domain.ends_with(".localhost")
        }
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

fn validate_local_auth_network(
    listen_ip: IpAddr,
    public_url: &Url,
    allow_remote: bool,
) -> Result<(), &'static str> {
    if allow_remote || (listen_ip.is_loopback() && is_loopback_url(public_url)) {
        Ok(())
    } else {
        Err(
            "Local authentication is limited to loopback by default; set LOCAL_AUTH_ALLOW_REMOTE=true only behind a trusted network or access proxy",
        )
    }
}

async fn ensure_local_user(pool: &DbPool) -> Result<i64, sqlx::Error> {
    db_execute!(pool, "INSERT INTO users (issuer, subject, created_at) VALUES ('local', 'default', $1) ON CONFLICT(issuer, subject) DO NOTHING", now())?;
    db_fetch_scalar!(pool, _, "SELECT id FROM users WHERE issuer = 'local' AND subject = 'default'")
}

async fn healthz() -> &'static str {
    "ok"
}

async fn get_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SessionInfo>, ApiError> {
    let user = current_user(&state, &headers).await?;
    Ok(Json(SessionInfo {
        authenticated: user.is_some(),
        oidc_configured: state.oidc.is_some(),
        remote_mcp_enabled: state.mcp_remote_enabled,
        remote_mcp_url: format!("{}/mcp", state.public_origin),
        user: user.map(|user| SessionUser {
            id: user.id,
            subject: user.subject,
        }),
    }))
}

fn build_mcp_allowed_hosts(public_url: &Url, extra_hosts: Option<&str>) -> Vec<String> {
    let mut hosts = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    if let Some(host) = public_url.host_str() {
        let normalized = host.trim_start_matches('[').trim_end_matches(']');
        if !normalized.is_empty() && !hosts.iter().any(|existing| existing == normalized) {
            hosts.push(normalized.to_owned());
        }
        if let Some(port) = public_url.port() {
            let host_port = format!("{host}:{port}");
            if !hosts.iter().any(|existing| existing == &host_port) {
                hosts.push(host_port);
            }
        }
    }
    if let Some(raw) = extra_hosts {
        for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if !hosts.iter().any(|existing| existing == entry) {
                hosts.push(entry.to_owned());
            }
        }
    }
    hosts
}

fn build_mcp_allowed_origins(public_url: &Url) -> Vec<String> {
    if let (Some(host), Some(port)) = (public_url.host_str(), public_url.port_or_known_default()) {
        vec![format!("{}://{host}:{port}", public_url.scheme())]
    } else {
        vec![public_url.origin().ascii_serialization()]
    }
}

fn build_mcp_service(
    pool: DbPool,
    public_url: &Url,
    extra_hosts: Option<&str>,
) -> Arc<McpHttpService> {
    Arc::new(mcp::streamable_http_service(
        pool,
        build_mcp_allowed_hosts(public_url, extra_hosts),
        build_mcp_allowed_origins(public_url),
    ))
}

async fn list_mcp_tokens(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<McpTokenDto>>, ApiError> {
    let user = require_user(&state, &headers).await?;
    let tokens = db_fetch_all!(
        &state.pool,
        McpTokenDto,
        "SELECT id, name, token_prefix, created_at, last_used_at FROM mcp_tokens WHERE user_id = $1 ORDER BY created_at DESC",
        user.id,
    )
    .map_err(|_| ApiError::internal())?;
    Ok(Json(tokens))
}

async fn create_mcp_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateMcpTokenInput>,
) -> Result<(StatusCode, Json<CreatedMcpTokenDto>), ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let name = input.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Token name must be between 1 and 64 characters.",
        ));
    }

    let existing_count = db_fetch_scalar!(
        &state.pool,
        i64,
        "SELECT COUNT(*) FROM mcp_tokens WHERE user_id = $1",
        user.id,
    )
    .map_err(|_| ApiError::internal())?;
    if existing_count >= 20 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Maximum of 20 MCP tokens per account reached.",
        ));
    }

    let id = Uuid::new_v4().to_string();
    let raw_token = format!("flm_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let token_prefix = raw_token.chars().take(12).collect::<String>();
    let token_hash = session_hash(&raw_token);
    let created_at = now();

    db_execute!(
        &state.pool,
        "INSERT INTO mcp_tokens (id, user_id, name, token_prefix, token_hash, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
        &id,
        user.id,
        &name,
        &token_prefix,
        &token_hash,
        created_at,
    )
    .map_err(|_| ApiError::internal())?;

    Ok((
        StatusCode::CREATED,
        Json(CreatedMcpTokenDto {
            id,
            name,
            token_prefix,
            token: raw_token,
            created_at,
        }),
    ))
}

async fn revoke_mcp_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let affected = db_execute!(
        &state.pool,
        "DELETE FROM mcp_tokens WHERE id = $1 AND user_id = $2",
        &token_id,
        user.id,
    )
    .map_err(|_| ApiError::internal())?;
    if affected == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "MCP token not found."));
    }
    Ok(StatusCode::NO_CONTENT)
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

fn mcp_unauthorized(error: Option<&str>) -> Response {
    let header_value = match error {
        Some(err) => format!("Bearer realm=\"Feedloom MCP\", error=\"{err}\""),
        None => "Bearer realm=\"Feedloom MCP\"".to_owned(),
    };
    let mut response = ApiError::unauthorized().into_response();
    if let Ok(value) = HeaderValue::from_str(&header_value) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

async fn handle_remote_mcp(
    State(state): State<AppState>,
    mut request: axum::extract::Request,
) -> Response {
    if !state.mcp_remote_enabled {
        return StatusCode::NOT_FOUND.into_response();
    }

    let Some(token) = extract_bearer_token(request.headers()) else {
        return mcp_unauthorized(None);
    };
    let token_hash = session_hash(token);
    let auth_row = match db_fetch_optional!(
        &state.pool,
        McpTokenAuthRow,
        "SELECT id, user_id, last_used_at FROM mcp_tokens WHERE token_hash = $1",
        &token_hash,
    ) {
        Ok(Some(row)) => row,
        Ok(None) => return mcp_unauthorized(Some("invalid_token")),
        Err(_) => return ApiError::internal().into_response(),
    };

    let current_time = now();
    if auth_row
        .last_used_at
        .is_none_or(|last| current_time - last >= 60)
    {
        let _ = db_execute!(
            &state.pool,
            "UPDATE mcp_tokens SET last_used_at = $1 WHERE id = $2",
            current_time,
            &auth_row.id,
        );
    }

    request
        .extensions_mut()
        .insert(mcp::McpUserId(auth_row.user_id));

    let response = state.mcp_service.handle(request).await;
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, axum::body::Body::new(body))
}

async fn get_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<PreferencesDto>, ApiError> {
    let user = require_user(&state, &headers).await?;
    db_execute!(&state.pool, "INSERT INTO user_preferences (user_id) VALUES ($1) ON CONFLICT(user_id) DO NOTHING", user.id)
    .map_err(|_| ApiError::internal())?;
    let preferences = db_fetch_one!(&state.pool, PreferencesDto, "SELECT theme, external_images_enabled, article_retention_days, keyboard_shortcuts_enabled, feed_refresh_minutes, mark_read_on_scroll, dedup_enabled FROM user_preferences WHERE user_id = $1", user.id)
    .map_err(|_| ApiError::internal())?;
    Ok(Json(preferences))
}

async fn save_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PreferencesInput>,
) -> Result<Json<PreferencesDto>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    if input.theme != "light" && input.theme != "dark" {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Theme must be light or dark.",
        ));
    }
    if !matches!(input.article_retention_days, 0 | 90 | 180 | 365) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Article retention must be 0, 90, 180 or 365 days.",
        ));
    }
    if !is_valid_feed_refresh_minutes(input.feed_refresh_minutes) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Feed refresh interval is invalid.",
        ));
    }
    db_execute!(&state.pool, "INSERT INTO user_preferences (user_id, theme, external_images_enabled, article_retention_days, keyboard_shortcuts_enabled, feed_refresh_minutes, mark_read_on_scroll, dedup_enabled, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT(user_id) DO UPDATE SET theme = excluded.theme, external_images_enabled = excluded.external_images_enabled, article_retention_days = excluded.article_retention_days, keyboard_shortcuts_enabled = excluded.keyboard_shortcuts_enabled, feed_refresh_minutes = excluded.feed_refresh_minutes, mark_read_on_scroll = excluded.mark_read_on_scroll, dedup_enabled = excluded.dedup_enabled, updated_at = excluded.updated_at", user.id, &input.theme, input.external_images_enabled, input.article_retention_days, input.keyboard_shortcuts_enabled, input.feed_refresh_minutes, input.mark_read_on_scroll, input.dedup_enabled, now())
    .map_err(|_| ApiError::internal())?;
    reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(PreferencesDto {
        theme: input.theme,
        external_images_enabled: input.external_images_enabled,
        article_retention_days: input.article_retention_days,
        keyboard_shortcuts_enabled: input.keyboard_shortcuts_enabled,
        feed_refresh_minutes: input.feed_refresh_minutes,
        mark_read_on_scroll: input.mark_read_on_scroll,
        dedup_enabled: input.dedup_enabled,
    }))
}

async fn proxy_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ImageQuery>,
) -> Result<Response, ApiError> {
    let _user = require_user(&state, &headers).await?;
    fetch_proxied_image(&query.url, true).await
}

async fn proxy_favicon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ImageQuery>,
) -> Result<Response, ApiError> {
    let _user = require_user(&state, &headers).await?;
    let raw_url = validate_feed_url(&query.url)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid favicon URL."))?;
    let parsed = Url::parse(&raw_url).map_err(|_| ApiError::internal())?;
    let host = parsed
        .host_str()
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "Invalid favicon host."))?
        .to_string();

    if let Ok(resp) = fetch_proxied_image(&raw_url, false).await {
        return Ok(resp);
    }

    let ddg_url = format!("https://icons.duckduckgo.com/ip3/{host}.ico");
    if let Ok(resp) = fetch_proxied_image(&ddg_url, false).await {
        return Ok(resp);
    }

    let google_url = format!("https://www.google.com/s2/favicons?domain={host}&sz=32");
    fetch_proxied_image(&google_url, false).await
}

async fn fetch_proxied_image(raw_url: &str, check_tracking: bool) -> Result<Response, ApiError> {
    let raw_url = validate_feed_url(raw_url)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid image URL."))?;
    let mut image_url = Url::parse(&raw_url).map_err(|_| ApiError::internal())?;
    image_url.set_fragment(None);

    if check_tracking && is_tracking_image_url(&image_url) {
        return transparent_image();
    }

    for hop in 0..=MAX_REDIRECTS {
        let client = pinned_client(&image_url).await.map_err(|_| {
            ApiError::new(StatusCode::BAD_REQUEST, "Image destination was blocked.")
        })?;
        let mut response = client
            .get(image_url.clone())
            .header(
                reqwest::header::ACCEPT,
                "image/avif,image/webp,image/apng,image/*;q=0.8",
            )
            .send()
            .await
            .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "Image could not be fetched."))?;

        if response.status().is_redirection() {
            if hop == MAX_REDIRECTS {
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "Image has too many redirects.",
                ));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    ApiError::new(StatusCode::BAD_GATEWAY, "Image redirect is invalid.")
                })?;
            image_url = image_url.join(location).map_err(|_| {
                ApiError::new(StatusCode::BAD_GATEWAY, "Image redirect is invalid.")
            })?;
            let validated = validate_feed_url(image_url.as_str()).map_err(|_| {
                ApiError::new(StatusCode::BAD_REQUEST, "Image destination was blocked.")
            })?;
            image_url = Url::parse(&validated).map_err(|_| ApiError::internal())?;
            image_url.set_fragment(None);
            if is_tracking_image_url(&image_url) {
                return transparent_image();
            }
            continue;
        }

        if !response.status().is_success() {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "Image server returned an error.",
            ));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(
            content_type.as_str(),
            "image/avif"
                | "image/bmp"
                | "image/gif"
                | "image/jpeg"
                | "image/png"
                | "image/tiff"
                | "image/vnd.microsoft.icon"
                | "image/webp"
                | "image/x-icon"
        ) {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Unsupported image format.",
            ));
        }

        if response
            .content_length()
            .is_some_and(|length| length > MAX_IMAGE_BYTES as u64)
        {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Image is too large.",
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "Image download failed."))?
        {
            if body.len() + chunk.len() > MAX_IMAGE_BYTES {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Image is too large.",
                ));
            }
            body.extend_from_slice(&chunk);
        }

        let dimensions = imagesize::blob_size(&body).map_err(|_| {
            ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Image data is invalid.")
        })?;
        if dimensions.width <= 2 || dimensions.height <= 2 {
            return transparent_image();
        }
        return image_response(&body, &content_type);
    }

    Err(ApiError::new(
        StatusCode::BAD_GATEWAY,
        "Image could not be fetched.",
    ))
}

fn is_tracking_image_url(url: &Url) -> bool {
    const TRACKING_SEGMENTS: &[&str] = &[
        "pixel",
        "track",
        "tracking",
        "beacon",
        "open",
        "impression",
        "collect",
    ];
    const TRACKING_QUERY_KEYS: &[&str] =
        &["pixel", "track", "tracking", "beacon", "open", "impression"];

    let host_is_tracking = url
        .host_str()
        .unwrap_or_default()
        .split('.')
        .any(|label| TRACKING_SEGMENTS.contains(&label.to_ascii_lowercase().as_str()));
    let path_is_tracking = url.path_segments().into_iter().flatten().any(|segment| {
        segment
            .split('.')
            .next()
            .is_some_and(|stem| TRACKING_SEGMENTS.contains(&stem.to_ascii_lowercase().as_str()))
    });
    let query_is_tracking = url
        .query_pairs()
        .any(|(key, _)| TRACKING_QUERY_KEYS.contains(&key.to_ascii_lowercase().as_str()));
    host_is_tracking || path_is_tracking || query_is_tracking
}

fn image_response(body: &[u8], content_type: &str) -> Result<Response, ApiError> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, max-age=86400")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header("Content-Security-Policy", "default-src 'none'; sandbox")
        .body(axum::body::Body::from(body.to_vec()))
        .map_err(|_| ApiError::internal())
}

fn transparent_image() -> Result<Response, ApiError> {
    const TRANSPARENT_GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
    image_response(TRANSPARENT_GIF, "image/gif")
}

async fn login(State(state): State<AppState>) -> Result<Response, ApiError> {
    let Some(oidc) = state.oidc.as_ref() else {
        if state.local_user_id.is_some() {
            return Ok(Redirect::to("/").into_response());
        }
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Pocket ID OIDC is not configured.",
        ));
    };

    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (auth_url, csrf, nonce) = oidc
        .client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("profile".to_owned()))
        .add_scope(Scope::new("email".to_owned()))
        .set_pkce_challenge(challenge)
        .url();

    db_execute!(&state.pool, "DELETE FROM oidc_states WHERE created_at < $1", now() - 600)
        .map_err(|_| ApiError::internal())?;
    db_execute!(&state.pool, "INSERT INTO oidc_states (state, nonce, pkce_verifier, created_at) VALUES ($1, $2, $3, $4)", csrf.secret(), nonce.secret(), verifier.secret(), now())
    .map_err(|_| ApiError::internal())?;

    let mut response = Redirect::to(auth_url.as_str()).into_response();
    let cookie = cookie_header(OIDC_STATE_COOKIE, csrf.secret(), 600, state.cookie_secure);
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OidcCallback>,
) -> Result<Response, ApiError> {
    let oidc = state.oidc.as_ref().ok_or(ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "Pocket ID OIDC is not configured.",
    ))?;
    if query.error.is_some() {
        return Ok(clear_oidc_cookie(
            Redirect::to("/?login=cancelled"),
            state.cookie_secure,
        ));
    }
    let state_value = query.state.ok_or(ApiError::new(
        StatusCode::BAD_REQUEST,
        "Missing OIDC state.",
    ))?;
    let code = query.code.ok_or(ApiError::new(
        StatusCode::BAD_REQUEST,
        "Missing authorization code.",
    ))?;
    if cookie_value(&headers, OIDC_STATE_COOKIE).as_deref() != Some(state_value.as_str()) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "OIDC state validation failed.",
        ));
    }

    let pending = db_fetch_optional!(&state.pool, PendingOidcState, "SELECT nonce, pkce_verifier, created_at FROM oidc_states WHERE state = $1", &state_value)
    .map_err(|_| ApiError::internal())?
    .ok_or(ApiError::new(
        StatusCode::BAD_REQUEST,
        "OIDC state has expired.",
    ))?;
    db_execute!(&state.pool, "DELETE FROM oidc_states WHERE state = $1", &state_value)
        .map_err(|_| ApiError::internal())?;
    if now() - pending.created_at > 600 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "OIDC state has expired.",
        ));
    }

    let token_response = oidc
        .client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|_| ApiError::new(StatusCode::UNAUTHORIZED, "Pocket ID authorization failed."))?
        .set_pkce_verifier(PkceCodeVerifier::new(pending.pkce_verifier))
        .request_async(&oidc.http)
        .await
        .map_err(|_| ApiError::new(StatusCode::UNAUTHORIZED, "Pocket ID authorization failed."))?;
    let id_token = token_response.id_token().ok_or(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "Pocket ID did not return an ID token.",
    ))?;
    let nonce = Nonce::new(pending.nonce);
    let claims = id_token
        .claims(&oidc.client.id_token_verifier(), &nonce)
        .map_err(|_| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "The OIDC ID token could not be verified.",
            )
        })?;
    let subject = claims.subject().as_str().to_owned();

    db_execute!(&state.pool, "INSERT INTO users (issuer, subject, created_at) VALUES ($1, $2, $3) ON CONFLICT(issuer, subject) DO NOTHING", &oidc.issuer, &subject, now())
        .map_err(|_| ApiError::internal())?;
    let user_id: i64 = db_fetch_scalar!(&state.pool, _, "SELECT id FROM users WHERE issuer = $1 AND subject = $2", &oidc.issuer, &subject)
        .map_err(|_| ApiError::internal())?;

    let token = Uuid::new_v4().simple().to_string();
    db_execute!(&state.pool, "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES ($1, $2, $3)", session_hash(&token), user_id, now() + SESSION_SECONDS)
        .map_err(|_| ApiError::internal())?;

    let mut response = Redirect::to("/").into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie_header(
            SESSION_COOKIE,
            &token,
            SESSION_SECONDS,
            state.cookie_secure,
        ))
        .map_err(|_| ApiError::internal())?,
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&clear_cookie(OIDC_STATE_COOKIE, state.cookie_secure))
            .map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    if state.local_user_id.is_some() {
        return Ok(Redirect::to("/").into_response());
    }
    if let Some(token) = cookie_value(&headers, SESSION_COOKIE) {
        db_execute!(&state.pool, "DELETE FROM sessions WHERE token_hash = $1", session_hash(&token))
            .map_err(|_| ApiError::internal())?;
    }
    let mut response = Redirect::to("/").into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&clear_cookie(SESSION_COOKIE, state.cookie_secure))
            .map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

fn normalize_folders(single: Option<&str>, multiple: Option<&[String]>) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(items) = multiple {
        for raw in items {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cleaned = clean_folder(trimmed);
            if seen.insert(cleaned.to_ascii_lowercase()) {
                result.push(cleaned);
            }
        }
    }
    if result.is_empty()
        && let Some(raw) = single
        && !raw.trim().is_empty()
    {
        let cleaned = clean_folder(raw);
        if seen.insert(cleaned.to_ascii_lowercase()) {
            result.push(cleaned);
        }
    }
    if result.is_empty() {
        result.push("Inbox".to_owned());
    }
    result
}

async fn set_subscription_folders(
    tx: &mut DbTx<'_>,
    user_id: i64,
    feed_id: &str,
    folders: &[String],
) -> Result<(), sqlx::Error> {
    db_execute!(
        &mut *tx,
        "DELETE FROM subscription_folders WHERE user_id = $1 AND feed_id = $2",
        user_id,
        feed_id
    )?;
    let ts = now();
    for folder in folders {
        db_execute!(
            &mut *tx,
            "INSERT INTO subscription_folders (user_id, feed_id, folder, created_at) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (user_id, feed_id, folder) DO NOTHING",
            user_id,
            feed_id,
            folder,
            ts
        )?;
    }
    Ok(())
}

#[derive(FromRow)]
struct SubscriptionFolderRow {
    feed_id: String,
    folder: String,
}

async fn fetch_user_feeds(
    pool: &DbPool,
    user_id: i64,
    feed_id: Option<&str>,
) -> Result<Vec<FeedDto>, sqlx::Error> {
    let week_ago = now().saturating_sub(7 * 24 * 60 * 60);
    let rows = match pool {
        DbPool::Sqlite(sqlite_pool) => {
            let mut query = QueryBuilder::<Sqlite>::new(
                "SELECT f.id, f.title, f.url, f.site_url, s.folder, \
                 COUNT(CASE WHEN COALESCE(es.is_read, FALSE) = FALSE THEN 1 END) AS unread_count, \
                 f.fetched_at AS last_updated_at, f.last_attempted_at, f.next_attempt_at, \
                 f.last_error, f.consecutive_failures, \
                 COUNT(CASE WHEN (e.published_at IS NOT NULL AND datetime(e.published_at) IS NOT NULL AND datetime(e.published_at) >= datetime('now', '-7 days')) \
                              OR (e.id IS NOT NULL AND (e.published_at IS NULL OR datetime(e.published_at) IS NULL) AND e.created_at >= ",
            );
            query.push_bind(week_ago);
            query.push(
                ") THEN 1 END) AS articles_per_week, \
                 MAX(e.published_at) AS latest_entry_at, \
                 v.layout_mode, v.layout_density \
                 FROM subscriptions s JOIN feeds f ON f.id = s.feed_id \
                 LEFT JOIN entries e ON e.feed_id = f.id \
                 LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                 LEFT JOIN feed_view_preferences v ON v.feed_id = f.id AND v.user_id = s.user_id \
                 WHERE s.user_id = ",
            );
            query.push_bind(user_id);
            if let Some(feed_id) = feed_id {
                query.push(" AND f.id = ").push_bind(feed_id);
            }
            query.push(
                " GROUP BY s.id, f.id, f.title, f.url, f.site_url, s.folder, f.fetched_at, f.last_attempted_at, f.next_attempt_at, f.last_error, f.consecutive_failures, v.layout_mode, v.layout_density \
                 ORDER BY s.folder, f.title",
            );
            query.build_query_as::<FeedRow>().fetch_all(sqlite_pool).await?
        }
        DbPool::Postgres(pg_pool) => {
            let mut query = QueryBuilder::<Postgres>::new(
                "SELECT f.id, f.title, f.url, f.site_url, s.folder, \
                 COUNT(CASE WHEN COALESCE(es.is_read, FALSE) = FALSE THEN 1 END) AS unread_count, \
                 f.fetched_at AS last_updated_at, f.last_attempted_at, f.next_attempt_at, \
                 f.last_error, f.consecutive_failures, \
                 COUNT(CASE WHEN e.id IS NOT NULL AND COALESCE(feedloom_parse_timestamptz(e.published_at), to_timestamp(e.created_at)) >= NOW() - INTERVAL '7 days' THEN 1 END) AS articles_per_week, \
                 MAX(e.published_at) AS latest_entry_at, \
                 v.layout_mode, v.layout_density \
                 FROM subscriptions s JOIN feeds f ON f.id = s.feed_id \
                 LEFT JOIN entries e ON e.feed_id = f.id \
                 LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                 LEFT JOIN feed_view_preferences v ON v.feed_id = f.id AND v.user_id = s.user_id \
                 WHERE s.user_id = ",
            );
            query.push_bind(user_id);
            if let Some(feed_id) = feed_id {
                query.push(" AND f.id = ").push_bind(feed_id);
            }
            query.push(
                " GROUP BY s.id, f.id, f.title, f.url, f.site_url, s.folder, f.fetched_at, f.last_attempted_at, f.next_attempt_at, f.last_error, f.consecutive_failures, v.layout_mode, v.layout_density \
                 ORDER BY s.folder, f.title",
            );
            query.build_query_as::<FeedRow>().fetch_all(pg_pool).await?
        }
    };
    let folder_rows = db_fetch_all!(
        pool,
        SubscriptionFolderRow,
        "SELECT feed_id, folder FROM subscription_folders WHERE user_id = $1 ORDER BY folder",
        user_id
    )?;
    let mut folders_by_feed: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for item in folder_rows {
        folders_by_feed
            .entry(item.feed_id)
            .or_default()
            .push(item.folder);
    }
    Ok(rows
        .into_iter()
        .map(|row| {
            let mut folders = folders_by_feed.remove(&row.id).unwrap_or_default();
            if folders.is_empty() {
                folders.push(row.folder.clone());
            }
            FeedDto {
                id: row.id,
                title: row.title,
                url: row.url,
                site_url: row.site_url,
                folder: folders.first().cloned().unwrap_or(row.folder),
                folders,
                unread_count: row.unread_count,
                last_updated_at: row.last_updated_at,
                last_attempted_at: row.last_attempted_at,
                next_attempt_at: row.next_attempt_at,
                last_error: row.last_error,
                consecutive_failures: row.consecutive_failures,
                articles_per_week: row.articles_per_week,
                latest_entry_at: row.latest_entry_at,
                layout_mode: row.layout_mode,
                layout_density: row.layout_density,
            }
        })
        .collect())
}

async fn list_feeds(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<FeedDto>>, ApiError> {
    let user = require_user(&state, &headers).await?;
    let feeds = fetch_user_feeds(&state.pool, user.id, None)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(feeds))
}

async fn save_feed_view_preference(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(feed_id): Path<String>,
    Json(input): Json<FeedViewPreferenceInput>,
) -> Result<Json<FeedViewPreferenceDto>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    if !matches!(input.layout_mode.as_str(), "compact" | "magazine" | "cards") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Layout mode must be compact, magazine or cards.",
        ));
    }
    if !matches!(input.layout_density.as_str(), "compact" | "comfortable") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Layout density must be compact or comfortable.",
        ));
    }
    let subscribed: bool = db_fetch_scalar!(&state.pool, _, "SELECT EXISTS (SELECT 1 FROM subscriptions WHERE user_id = $1 AND feed_id = $2)", user.id, &feed_id)
    .map_err(|_| ApiError::internal())?;
    if !subscribed {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Feed not found."));
    }
    db_execute!(&state.pool, "INSERT INTO feed_view_preferences (user_id, feed_id, layout_mode, layout_density, updated_at) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT(user_id, feed_id) DO UPDATE SET layout_mode = excluded.layout_mode, layout_density = excluded.layout_density, updated_at = excluded.updated_at", user.id, feed_id, &input.layout_mode, &input.layout_density, now())
    .map_err(|_| ApiError::internal())?;
    Ok(Json(FeedViewPreferenceDto {
        layout_mode: input.layout_mode,
        layout_density: input.layout_density,
    }))
}

fn discover_platform_feeds(url: &Url, html: Option<&[u8]>) -> Vec<FeedCandidate> {
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push_candidate = |raw_url: String, title: String, mime_type: &str| {
        if let Some(safe) = safe_discovered_feed_url(&raw_url)
            && seen.insert(safe.clone())
        {
            candidates.push(FeedCandidate {
                url: safe,
                title,
                mime_type: mime_type.to_owned(),
            });
        }
    };
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let segments: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    // YouTube
    if matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com"
    ) {
        if let Some(playlist_id) = url
            .query_pairs()
            .find(|(k, _)| k == "list")
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty())
        {
            push_candidate(
                format!("https://www.youtube.com/feeds/videos.xml?playlist_id={playlist_id}"),
                "YouTube Playlist".to_owned(),
                "application/atom+xml",
            );
        }
        if segments.len() >= 2 && segments[0] == "channel" {
            let channel_id = segments[1];
            push_candidate(
                format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"),
                "YouTube Channel".to_owned(),
                "application/atom+xml",
            );
        } else if let Some(body) = html {
            let text = String::from_utf8_lossy(body);
            if let Some(channel_id) = extract_youtube_channel_id(&text) {
                push_candidate(
                    format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"),
                    "YouTube Channel".to_owned(),
                    "application/atom+xml",
                );
            }
        }
    }

    // Reddit
    if matches!(
        host.as_str(),
        "reddit.com" | "www.reddit.com" | "old.reddit.com" | "new.reddit.com"
    ) {
        if segments.len() >= 2 && segments[0].eq_ignore_ascii_case("r") {
            let sub = segments[1];
            push_candidate(
                format!("https://www.reddit.com/r/{sub}/.rss"),
                format!("r/{sub}"),
                "application/atom+xml",
            );
        } else if segments.len() >= 2
            && (segments[0].eq_ignore_ascii_case("user") || segments[0].eq_ignore_ascii_case("u"))
        {
            let user = segments[1];
            push_candidate(
                format!("https://www.reddit.com/user/{user}/.rss"),
                format!("u/{user}"),
                "application/atom+xml",
            );
        }
    }

    // GitHub
    if matches!(host.as_str(), "github.com" | "www.github.com") {
        let reserved = [
            "features",
            "explore",
            "topics",
            "trending",
            "collections",
            "events",
            "sponsors",
            "pricing",
            "enterprise",
            "team",
            "login",
            "signup",
            "settings",
            "marketplace",
            "notifications",
            "orgs",
            "search",
            "about",
            "security",
        ];
        if !segments.is_empty() && !reserved.contains(&segments[0].to_ascii_lowercase().as_str()) {
            if segments.len() >= 2 {
                let owner = segments[0];
                let repo = segments[1].trim_end_matches(".git");
                push_candidate(
                    format!("https://github.com/{owner}/{repo}/releases.atom"),
                    format!("{owner}/{repo} — Releases"),
                    "application/atom+xml",
                );
                push_candidate(
                    format!("https://github.com/{owner}/{repo}/commits.atom"),
                    format!("{owner}/{repo} — Commits"),
                    "application/atom+xml",
                );
                push_candidate(
                    format!("https://github.com/{owner}/{repo}/tags.atom"),
                    format!("{owner}/{repo} — Tags"),
                    "application/atom+xml",
                );
            } else {
                let user = segments[0];
                push_candidate(
                    format!("https://github.com/{user}.atom"),
                    format!("GitHub — {user}"),
                    "application/atom+xml",
                );
            }
        }
    }

    candidates
}

fn extract_youtube_channel_id(html: &str) -> Option<String> {
    if let Some(pos) = html.find("\"channelId\":\"UC") {
        let rest = &html[pos + "\"channelId\":\"".len()..];
        if let Some(end) = rest.find('"') {
            let id = &rest[..end];
            if id.len() == 24 && id.starts_with("UC") {
                return Some(id.to_owned());
            }
        }
    }
    if let Some(pos) = html.find("itemprop=\"channelId\" content=\"UC") {
        let rest = &html[pos + "itemprop=\"channelId\" content=\"".len()..];
        if let Some(end) = rest.find('"') {
            let id = &rest[..end];
            if id.len() == 24 && id.starts_with("UC") {
                return Some(id.to_owned());
            }
        }
    }
    if let Some(pos) = html.find("https://www.youtube.com/channel/UC") {
        let rest = &html[pos + "https://www.youtube.com/channel/".len()..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if id.len() == 24 && id.starts_with("UC") {
            return Some(id);
        }
    }
    None
}

async fn discover_feed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<DiscoverFeedInput>,
) -> Result<Json<DiscoverFeedResult>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let _user = require_user(&state, &headers).await?;
    let url = validate_feed_url(&input.url).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "Enter a valid public HTTP or HTTPS URL.",
        )
    })?;
    if let Ok(parsed_url) = Url::parse(&url) {
        let direct_platform = discover_platform_feeds(&parsed_url, None);
        if !direct_platform.is_empty() {
            return Ok(Json(DiscoverFeedResult {
                candidates: direct_platform,
            }));
        }
    }
    let resource = fetch_resource(
        &url,
        "text/html,application/xhtml+xml,application/rss+xml,application/atom+xml,application/feed+json,application/json;q=0.9,*/*;q=0.1",
        MAX_FEED_BYTES,
    )
    .await
    .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "The URL could not be fetched safely."))?;
    let candidates = if matches!(
        resource.content_type.as_str(),
        "text/html" | "application/xhtml+xml"
    ) {
        let mut combined = discover_platform_feeds(&resource.final_url, Some(&resource.bytes));
        let mut seen: std::collections::HashSet<String> =
            combined.iter().map(|c| c.url.clone()).collect();
        for c in discover_alternate_feeds(&resource.bytes, &resource.final_url) {
            if seen.insert(c.url.clone()) {
                combined.push(c);
            }
        }
        combined
    } else {
        let final_url = resource.final_url.to_string();
        parse_feed_with_base_uri(&resource.bytes, None, None, &url, &final_url).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "The URL is neither a supported feed nor a page that links to one.",
            )
        })?;
        vec![FeedCandidate {
            url: resource.final_url.to_string(),
            title: "Feed directo".to_owned(),
            mime_type: resource.content_type,
        }]
    };
    if candidates.is_empty() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "No RSS, Atom or JSON Feed link was found on this page.",
        ));
    }
    Ok(Json(DiscoverFeedResult { candidates }))
}

fn discover_alternate_feeds(html: &[u8], base_url: &Url) -> Vec<FeedCandidate> {
    let document = ScrapedHtml::parse_document(&String::from_utf8_lossy(html));
    let Ok(selector) = Selector::parse("link[rel][href][type]") else {
        return Vec::new();
    };
    let supported_types = [
        "application/rss+xml",
        "application/atom+xml",
        "application/feed+json",
        "application/json",
    ];
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for link in document.select(&selector) {
        let element = link.value();
        let is_alternate = element.attr("rel").is_some_and(|value| {
            value
                .split_ascii_whitespace()
                .any(|rel| rel.eq_ignore_ascii_case("alternate"))
        });
        if !is_alternate {
            continue;
        }
        let Some(mime_type) = element
            .attr("type")
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|value| supported_types.contains(&value.as_str()))
        else {
            continue;
        };
        let Some(href) = element
            .attr("href")
            .map(str::trim)
            .filter(|href| !href.is_empty())
        else {
            continue;
        };
        let Ok(url) = base_url.join(href) else {
            continue;
        };
        let Some(url) = safe_discovered_feed_url(url.as_str()) else {
            continue;
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        let title = element
            .attr("title")
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or("Feed")
            .chars()
            .take(300)
            .collect();
        candidates.push(FeedCandidate {
            url,
            title,
            mime_type,
        });
    }
    candidates
}

fn safe_discovered_feed_url(raw: &str) -> Option<String> {
    let url = validate_feed_url(raw).ok()?;
    let parsed = Url::parse(&url).ok()?;
    match parsed.host()? {
        Host::Ipv4(address) if !is_public_ip(IpAddr::V4(address)) => None,
        Host::Ipv6(address) if !is_public_ip(IpAddr::V6(address)) => None,
        _ => Some(url),
    }
}

async fn add_feed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<AddFeedInput>,
) -> Result<Json<FeedDto>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let url = validate_feed_url(&input.url).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "Enter a valid HTTP or HTTPS feed URL on a public host.",
        )
    })?;
    let fetched = fetch_feed(&state.http, &url, None, None)
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error.message))?;
    let parsed = match fetched {
        FetchBody::Body(bytes, etag, last_modified, final_url) => {
            let final_url = final_url.to_string();
            parse_feed_with_base_uri(&bytes, etag, last_modified, &url, &final_url).map_err(
                |_| {
                    ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "The URL did not return a supported feed.",
                    )
                },
            )?
        }
        FetchBody::NotModified => {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "The feed did not return content.",
            ));
        }
    };
    let folders = normalize_folders(input.folder.as_deref(), input.folders.as_deref());
    let primary_folder = folders[0].clone();
    let poll_minutes = user_poll_minutes(&state.pool, user.id, state.poll_minutes)
        .await
        .unwrap_or(state.poll_minutes);
    let feed_id = upsert_feed(
        &state.pool,
        &url,
        &primary_folder,
        user.id,
        parsed,
        poll_minutes,
    )
    .await
    .map_err(|_| ApiError::internal())?;
    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    set_subscription_folders(&mut tx, user.id, &feed_id, &folders)
        .await
        .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let feed = fetch_user_feeds(&state.pool, user.id, Some(&feed_id))
        .await
        .map_err(|_| ApiError::internal())?
        .into_iter()
        .next()
        .ok_or_else(ApiError::internal)?;
    Ok(Json(feed))
}

async fn refresh_feed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(feed_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let feed = db_fetch_optional!(&state.pool, FeedForPoll, "SELECT f.id, f.url, f.etag, f.last_modified, f.consecutive_failures FROM feeds f \
         JOIN subscriptions s ON s.feed_id = f.id WHERE f.id = $1 AND s.user_id = $2", &feed_id, user.id)
    .map_err(|_| ApiError::internal())?
    .ok_or(ApiError::new(StatusCode::NOT_FOUND, "Feed not found."))?;
    let poll_minutes = effective_feed_poll_minutes(&state.pool, &feed.id, state.poll_minutes)
        .await
        .unwrap_or(state.poll_minutes);
    refresh_feed_content(&state.pool, &state.http, &feed, poll_minutes)
        .await
        .map_err(|message| ApiError::new(StatusCode::BAD_GATEWAY, message))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_feed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(feed_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    let result = db_execute!(&mut tx, "DELETE FROM subscriptions WHERE feed_id = $1 AND user_id = $2", &feed_id, user.id)
        .map_err(|_| ApiError::internal())?;
    if result == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Feed not found."));
    }
    db_execute!(&mut tx, "DELETE FROM subscription_folders WHERE user_id = $1 AND feed_id = $2", user.id, &feed_id)
        .map_err(|_| ApiError::internal())?;
    db_execute!(&mut tx, "DELETE FROM feed_view_preferences WHERE user_id = $1 AND feed_id = $2", user.id, &feed_id)
        .map_err(|_| ApiError::internal())?;
    db_execute!(&mut tx, "DELETE FROM feeds WHERE id = $1 AND NOT EXISTS (SELECT 1 FROM subscriptions WHERE feed_id = $2)", &feed_id, &feed_id)
    .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn bulk_remove_feeds(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<BulkDeleteFeedsInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    if input.feed_ids.is_empty() {
        return Ok(Json(serde_json::json!({ "deleted": 0 })));
    }
    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    let mut deleted = 0_u64;
    for feed_id in input.feed_ids.iter().take(500) {
        let result = db_execute!(&mut tx, "DELETE FROM subscriptions WHERE feed_id = $1 AND user_id = $2", feed_id, user.id)
            .map_err(|_| ApiError::internal())?;
        if result > 0 {
            deleted += result;
            db_execute!(&mut tx, "DELETE FROM subscription_folders WHERE user_id = $1 AND feed_id = $2", user.id, feed_id)
                .map_err(|_| ApiError::internal())?;
            db_execute!(&mut tx, "DELETE FROM feed_view_preferences WHERE user_id = $1 AND feed_id = $2", user.id, feed_id)
                .map_err(|_| ApiError::internal())?;
            db_execute!(&mut tx, "DELETE FROM feeds WHERE id = $1 AND NOT EXISTS (SELECT 1 FROM subscriptions WHERE feed_id = $2)", feed_id, feed_id)
                .map_err(|_| ApiError::internal())?;
        }
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    if deleted > 0 {
        reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
            .await
            .map_err(|_| ApiError::internal())?;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn move_feed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(feed_id): Path<String>,
    Json(input): Json<MoveFeedInput>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let folders = normalize_folders(input.folder.as_deref(), input.folders.as_deref());
    let primary_folder = folders[0].clone();
    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    let moved = if let Some(auto_ft) = input.auto_full_text {
        db_execute!(&mut tx, "UPDATE subscriptions SET folder = $1, auto_full_text = $2 WHERE user_id = $3 AND feed_id = $4", &primary_folder, auto_ft, user.id, &feed_id)
            .map_err(|_| ApiError::internal())?
    } else {
        db_execute!(&mut tx, "UPDATE subscriptions SET folder = $1 WHERE user_id = $2 AND feed_id = $3", &primary_folder, user.id, &feed_id)
            .map_err(|_| ApiError::internal())?
    };
    if moved == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Feed not found."));
    }
    set_subscription_folders(&mut tx, user.id, &feed_id, &folders)
        .await
        .map_err(|_| ApiError::internal())?;
    db_execute!(&mut tx, "UPDATE saved_articles SET folder = $1 WHERE user_id = $2 AND feed_id = $3", &primary_folder, user.id, &feed_id)
        .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rename_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<RenameFolderInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let old_name = clean_folder(&input.from);
    let new_name = clean_folder(&input.to);
    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    let mut changed = 0_u64;
    if old_name != new_name {
        let feed_ids: Vec<String> = db_fetch_all_scalar!(
            &mut tx,
            String,
            "SELECT feed_id FROM subscription_folders WHERE user_id = $1 AND folder = $2",
            user.id,
            &old_name
        )
        .map_err(|_| ApiError::internal())?;
        for fid in &feed_ids {
            db_execute!(
                &mut tx,
                "INSERT INTO subscription_folders (user_id, feed_id, folder, created_at) VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (user_id, feed_id, folder) DO NOTHING",
                user.id,
                fid,
                &new_name,
                now()
            )
            .map_err(|_| ApiError::internal())?;
        }
        changed = db_execute!(
            &mut tx,
            "DELETE FROM subscription_folders WHERE user_id = $1 AND folder = $2",
            user.id,
            &old_name
        )
        .map_err(|_| ApiError::internal())?;
        let primary_changed = db_execute!(
            &mut tx,
            "UPDATE subscriptions SET folder = $1 WHERE user_id = $2 AND folder = $3",
            &new_name,
            user.id,
            &old_name
        )
        .map_err(|_| ApiError::internal())?;
        if changed == 0 && primary_changed == 0 {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "Folder not found."));
        }
        changed = changed.max(primary_changed);
        db_execute!(&mut tx, "UPDATE saved_articles SET folder = $1 WHERE user_id = $2 AND folder = $3", &new_name, user.id, &old_name)
            .map_err(|_| ApiError::internal())?;
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(
        serde_json::json!({"renamed": changed}),
    ))
}

async fn refresh_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<RefreshFolderInput>,
) -> Result<Json<RefreshFolderResult>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let folder = clean_folder(&input.folder);
    let feeds = db_fetch_all!(
        &state.pool,
        FeedForPoll,
        "SELECT f.id, f.url, f.etag, f.last_modified, f.consecutive_failures \
         FROM feeds f \
         JOIN subscriptions s ON s.feed_id = f.id \
         WHERE s.user_id = $1 AND (s.folder = $2 OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = s.user_id AND sf.feed_id = f.id AND sf.folder = $2)) \
         ORDER BY f.title, f.id",
        user.id,
        &folder
    )
    .map_err(|_| ApiError::internal())?;
    if feeds.is_empty() {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Folder not found."));
    }
    let total = feeds.len();
    let mut refreshed = 0_usize;
    let mut skipped = 0_usize;
    let mut failed = 0_usize;
    for batch in feeds.chunks(POLL_CONCURRENCY) {
        let mut workers = tokio::task::JoinSet::new();
        for feed in batch.iter().cloned() {
            let pool = state.pool.clone();
            let http = state.http.clone();
            let default_poll_minutes = state.poll_minutes;
            workers.spawn(async move {
                let poll_minutes =
                    effective_feed_poll_minutes(&pool, &feed.id, default_poll_minutes)
                        .await
                        .unwrap_or(default_poll_minutes);
                refresh_feed_content(&pool, &http, &feed, poll_minutes).await
            });
        }
        while let Some(result) = workers.join_next().await {
            match result {
                Ok(Ok(true)) => refreshed += 1,
                Ok(Ok(false)) => skipped += 1,
                Ok(Err(_)) | Err(_) => failed += 1,
            }
        }
    }
    Ok(Json(RefreshFolderResult {
        folder,
        total,
        refreshed,
        skipped,
        failed,
    }))
}

async fn list_entries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<EntryQuery>,
) -> Result<Json<Vec<EntryDto>>, ApiError> {
    let user = require_user(&state, &headers).await?;
    let EntryQuery {
        feed_id,
        folder,
        state: entry_state,
        q,
        after,
        sort,
        offset,
        limit,
    } = query;
    let state_filter = entry_state.as_deref().unwrap_or("unread");
    let sort_order = sort
        .as_deref()
        .unwrap_or(if state_filter == "recently_read" {
            "recent_read"
        } else {
            "newest"
        });
    let search_q = q
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let after = match after {
        Some(raw) => Some(
            chrono::DateTime::parse_from_rfc3339(&raw)
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid date filter."))?
                .to_rfc3339(),
        ),
        None => None,
    };
    let limit = limit.unwrap_or(51).clamp(1, 101);
    let offset = offset.unwrap_or(0).clamp(0, 1_000_000_000);

    let entries = match &state.pool {
        DbPool::Sqlite(pool) => {
            let mut builder = QueryBuilder::<Sqlite>::new(
                "WITH article_rows AS ( \
                 SELECT e.id, e.feed_id, f.title AS feed_title, s.folder, e.title, e.url, e.author, e.summary, \
                 e.content_html, ax.content_html AS full_text_html, e.media_url, e.media_type, e.published_at, COALESCE(es.is_read, FALSE) AS is_read, \
                 COALESCE(es.is_saved, FALSE) AS is_saved, COALESCE(es.updated_at, 0) AS read_at, s.user_id, e.rowid AS live_rowid, e.created_at AS sort_at \
                 FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id JOIN feeds f ON f.id = e.feed_id \
                 LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                 LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
                 UNION ALL \
                 SELECT sa.entry_id AS id, sa.feed_id, sa.feed_title, sa.folder, sa.title, sa.url, sa.author, sa.summary, \
                 sa.content_html, sa.full_text_html, sa.media_url, sa.media_type, sa.published_at, sa.is_read, TRUE AS is_saved, sa.saved_at AS read_at, sa.user_id, NULL AS live_rowid, sa.saved_at AS sort_at \
                 FROM saved_articles sa WHERE NOT EXISTS (SELECT 1 FROM entries e JOIN feeds f ON f.id = e.feed_id \
                 JOIN subscriptions s ON s.feed_id = f.id AND s.user_id = sa.user_id WHERE f.url = sa.feed_url AND e.guid = sa.guid) \
                 ) SELECT a.id, a.feed_id, a.feed_title, a.title, a.url, a.author, a.summary, a.content_html, a.full_text_html, \
                 a.media_url, a.media_type, a.published_at, a.is_read, a.is_saved FROM article_rows a WHERE a.user_id = ",
            );
            builder.push_bind(user.id);
            if let Some(feed_id) = feed_id {
                builder.push(" AND a.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = folder {
                builder
                    .push(" AND (a.folder = ")
                    .push_bind(folder.clone())
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = a.user_id AND sf.feed_id = a.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            search::append_article_state_filter(&mut builder, state_filter).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "State must be unread, read, saved or all.",
                )
            })?;
            if let Some(q) = search_q {
                let pattern = format!("%{q}%");
                builder
                    .push(" AND (a.feed_title LIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR a.title LIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.author, '') LIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.summary, '') LIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.content_html, '') LIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.full_text_html, '') LIKE ")
                    .push_bind(pattern);
                if let Some(fts_query) = search::build_fts_query(&q) {
                    builder
                        .push(" OR a.live_rowid IN (SELECT rowid FROM entries_fts WHERE entries_fts MATCH ")
                        .push_bind(fts_query.clone())
                        .push(") OR a.id IN (SELECT ax.entry_id FROM article_extractions ax \
                                WHERE ax.rowid IN (SELECT rowid FROM article_extractions_fts WHERE article_extractions_fts MATCH ")
                        .push_bind(fts_query)
                        .push("))");
                }
                builder.push(")");
            }
            if let Some(after) = after {
                builder
                    .push(" AND a.published_at IS NOT NULL AND datetime(a.published_at) >= datetime(")
                    .push_bind(after)
                    .push(")");
            }
            search::append_article_order(&mut builder, sort_order).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "Sort must be newest, oldest or recent_read.",
                )
            })?;
            builder
                .push(" LIMIT ")
                .push_bind(limit)
                .push(" OFFSET ")
                .push_bind(offset);
            builder
                .build_query_as::<EntryDto>()
                .fetch_all(pool)
                .await
                .map_err(|_| ApiError::internal())?
        }
        DbPool::Postgres(pool) => {
            let mut builder = QueryBuilder::<Postgres>::new(
                "WITH article_rows AS ( \
                 SELECT e.id, e.feed_id, f.title AS feed_title, s.folder, e.title, e.url, e.author, e.summary, \
                 e.content_html, ax.content_html AS full_text_html, e.media_url, e.media_type, e.published_at, COALESCE(es.is_read, FALSE) AS is_read, \
                 COALESCE(es.is_saved, FALSE) AS is_saved, COALESCE(es.updated_at, 0) AS read_at, s.user_id, e.created_at AS sort_at \
                 FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id JOIN feeds f ON f.id = e.feed_id \
                 LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                 LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
                 UNION ALL \
                 SELECT sa.entry_id AS id, sa.feed_id, sa.feed_title, sa.folder, sa.title, sa.url, sa.author, sa.summary, \
                 sa.content_html, sa.full_text_html, sa.media_url, sa.media_type, sa.published_at, sa.is_read, TRUE AS is_saved, sa.saved_at AS read_at, sa.user_id, sa.saved_at AS sort_at \
                 FROM saved_articles sa WHERE NOT EXISTS (SELECT 1 FROM entries e JOIN feeds f ON f.id = e.feed_id \
                 JOIN subscriptions s ON s.feed_id = f.id AND s.user_id = sa.user_id WHERE f.url = sa.feed_url AND e.guid = sa.guid) \
                 ) SELECT a.id, a.feed_id, a.feed_title, a.title, a.url, a.author, a.summary, a.content_html, a.full_text_html, \
                 a.media_url, a.media_type, a.published_at, a.is_read, a.is_saved FROM article_rows a WHERE a.user_id = ",
            );
            builder.push_bind(user.id);
            if let Some(feed_id) = feed_id {
                builder.push(" AND a.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = folder {
                builder
                    .push(" AND (a.folder = ")
                    .push_bind(folder.clone())
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = a.user_id AND sf.feed_id = a.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            search::append_pg_article_state_filter(&mut builder, state_filter).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "State must be unread, read, saved or all.",
                )
            })?;
            if let Some(q) = search_q {
                let pattern = format!("%{q}%");
                builder
                    .push(" AND (a.feed_title ILIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR a.title ILIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.author, '') ILIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.summary, '') ILIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.content_html, '') ILIKE ")
                    .push_bind(pattern.clone())
                    .push(" OR COALESCE(a.full_text_html, '') ILIKE ")
                    .push_bind(pattern)
                    .push(" OR to_tsvector('simple', COALESCE(a.title, '') || ' ' || COALESCE(a.author, '') || ' ' || COALESCE(a.summary, '') || ' ' || COALESCE(a.content_html, '')) @@ plainto_tsquery('simple', ")
                    .push_bind(q.clone())
                    .push(") OR to_tsvector('simple', COALESCE(a.full_text_html, '')) @@ plainto_tsquery('simple', ")
                    .push_bind(q)
                    .push("))");
            }
            if let Some(after) = after {
                builder
                    .push(" AND feedloom_parse_timestamptz(a.published_at) >= feedloom_parse_timestamptz(")
                    .push_bind(after)
                    .push(")");
            }
            search::append_pg_article_order(&mut builder, sort_order).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "Sort must be newest, oldest or recent_read.",
                )
            })?;
            builder
                .push(" LIMIT ")
                .push_bind(limit)
                .push(" OFFSET ")
                .push_bind(offset);
            builder
                .build_query_as::<EntryDto>()
                .fetch_all(pool)
                .await
                .map_err(|_| ApiError::internal())?
        }
    };
    let entries: Vec<EntryDto> = entries
        .into_iter()
        .map(|mut entry| {
            entry.summary = entry.summary.map(|summary| clean_feed_summary(&summary));
            entry
        })
        .collect();
    let rules = db_fetch_all!(
        &state.pool,
        FilterRuleDto,
        "SELECT id, scope_type, scope_value, match_field, pattern, action, target_board_id, expires_at, created_at \
         FROM filter_rules WHERE user_id = $1 AND (expires_at IS NULL OR expires_at > $2) ORDER BY created_at DESC",
        user.id,
        now()
    )
    .unwrap_or_default();
    let dedup_enabled: bool = db_fetch_optional_scalar!(
        &state.pool,
        _,
        "SELECT dedup_enabled FROM user_preferences WHERE user_id = $1",
        user.id
    )
    .ok()
    .flatten()
    .unwrap_or(false);
    let apply_mute = !matches!(state_filter, "saved" | "recently_read");
    let entries = apply_rules_and_dedup(entries, &rules, apply_mute, dedup_enabled);
    Ok(Json(entries))
}

async fn set_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entry_id): Path<String>,
    Json(input): Json<ReadInput>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    set_entry_state(&state.pool, user.id, &entry_id, Some(input.read), None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_saved(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entry_id): Path<String>,
    Json(input): Json<SaveInput>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    set_entry_state(&state.pool, user.id, &entry_id, None, Some(input.saved)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn extract_full_text(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entry_id): Path<String>,
) -> Result<Json<ExtractedTextDto>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let cached = db_fetch_optional!(&state.pool, ExtractedTextDto, "SELECT ax.content_html AS full_text_html, ax.fetched_at FROM article_extractions ax \
         JOIN entries e ON e.id = ax.entry_id JOIN subscriptions s ON s.feed_id = e.feed_id \
         WHERE s.user_id = $1 AND e.id = $2", user.id, &entry_id)
    .map_err(|_| ApiError::internal())?;
    if let Some(cached) = cached {
        return Ok(Json(cached));
    }

    let entry_url = db_fetch_optional_scalar!(
        &state.pool,
        Option<String>,
        "SELECT e.url FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
         WHERE s.user_id = $1 AND e.id = $2",
        user.id,
        &entry_id
    )
    .map_err(|_| ApiError::internal())?;
    let Some(Some(entry_url)) = entry_url else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "Article not found or it has no source URL.",
        ));
    };
    let entry_url = validate_feed_url(&entry_url).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "The article URL is not a public HTTP or HTTPS address.",
        )
    })?;
    let (page_html, final_url) = fetch_article_html(&entry_url).await.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "The article page could not be fetched.",
        )
    })?;
    let extraction_url = final_url;
    let extracted =
        tokio::task::spawn_blocking(move || extract_article_content(&page_html, &extraction_url))
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(|_| {
                ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "The page did not contain enough readable article text.",
                )
            })?;
    let fetched_at = now();
    db_execute!(&state.pool, "INSERT INTO article_extractions (entry_id, content_html, fetched_at) VALUES ($1, $2, $3) \
         ON CONFLICT(entry_id) DO UPDATE SET content_html = excluded.content_html, fetched_at = excluded.fetched_at", &entry_id, &extracted, fetched_at)
    .map_err(|_| ApiError::internal())?;
    Ok(Json(ExtractedTextDto {
        full_text_html: extracted,
        fetched_at,
    }))
}

async fn update_entries_bulk(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<BulkEntryInput>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    if input.read.is_none() && input.saved.is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Choose a read or saved state.",
        ));
    }
    let mut ids = input.ids;
    ids.sort();
    ids.dedup();
    if ids.is_empty() || ids.len() > 500 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Select between 1 and 500 articles.",
        ));
    }

    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    for id in &ids {
        let updated = mutate_entry_state(&mut tx, user.id, id, input.read, input.saved)
            .await
            .map_err(|_| ApiError::internal())?;
        if !updated {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "One or more articles were not found.",
            ));
        }
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mark_all_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<ReadAllInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    if input.feed_id.is_some() && input.folder.is_some() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Choose a feed or a folder.",
        ));
    }
    let cutoff = match input.older_than_days {
        Some(days) => {
            if !(1..=3650).contains(&days) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "older_than_days must be between 1 and 3650.",
                ));
            }
            let epoch = now() - days * 86_400;
            let iso = chrono::DateTime::from_timestamp(epoch, 0)
                .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "Invalid older_than_days."))?
                .to_rfc3339();
            Some((epoch, iso))
        }
        None => None,
    };
    let entry_ids: Option<Vec<String>> = match input.entry_ids {
        Some(raw) => {
            let mut ids: Vec<String> = raw
                .into_iter()
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty())
                .collect();
            ids.sort();
            ids.dedup();
            if ids.is_empty() || ids.len() > 500 {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "entry_ids must contain between 1 and 500 IDs.",
                ));
            }
            Some(ids)
        }
        None => None,
    };

    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    let (updated, marked_ids) = match &mut tx {
        DbTx::Sqlite(tx_inner) => {
            let mut ids_query = QueryBuilder::<Sqlite>::new(
                "SELECT e.id FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
                 LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                 WHERE s.user_id = ",
            );
            ids_query.push_bind(user.id);
            if let Some(feed_id) = input.feed_id.as_deref() {
                ids_query.push(" AND s.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = input.folder.as_deref() {
                ids_query
                    .push(" AND (s.folder = ")
                    .push_bind(folder)
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = s.user_id AND sf.feed_id = s.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            if let Some((cutoff_epoch, cutoff_iso)) = cutoff.as_ref() {
                ids_query
                    .push(" AND ((e.published_at IS NOT NULL AND datetime(e.published_at) <= datetime(")
                    .push_bind(cutoff_iso.as_str())
                    .push(")) OR (e.published_at IS NULL AND e.created_at <= ")
                    .push_bind(*cutoff_epoch)
                    .push("))");
            }
            if let Some(ids) = entry_ids.as_ref() {
                ids_query.push(" AND e.id IN (");
                let mut sep = ids_query.separated(", ");
                for id in ids {
                    sep.push_bind(id.as_str());
                }
                sep.push_unseparated(")");
            }
            ids_query.push(" AND COALESCE(es.is_read, FALSE) = FALSE LIMIT 500");
            let marked_ids: Vec<String> = ids_query
                .build_query_scalar()
                .fetch_all(&mut **tx_inner)
                .await
                .map_err(|_| ApiError::internal())?;

            let mut query = QueryBuilder::<Sqlite>::new(
                "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) SELECT ",
            );
            query
                .push_bind(user.id)
                .push(", e.id, TRUE, COALESCE(es.is_saved, FALSE), ")
                .push_bind(now())
                .push(
                    " FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
                        LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                        WHERE s.user_id = ",
                )
                .push_bind(user.id);
            if let Some(feed_id) = input.feed_id.as_deref() {
                query.push(" AND s.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = input.folder.as_deref() {
                query
                    .push(" AND (s.folder = ")
                    .push_bind(folder)
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = s.user_id AND sf.feed_id = s.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            if let Some((cutoff_epoch, cutoff_iso)) = cutoff.as_ref() {
                query
                    .push(" AND ((e.published_at IS NOT NULL AND datetime(e.published_at) <= datetime(")
                    .push_bind(cutoff_iso.as_str())
                    .push(")) OR (e.published_at IS NULL AND e.created_at <= ")
                    .push_bind(*cutoff_epoch)
                    .push("))");
            }
            if let Some(ids) = entry_ids.as_ref() {
                query.push(" AND e.id IN (");
                let mut sep = query.separated(", ");
                for id in ids {
                    sep.push_bind(id.as_str());
                }
                sep.push_unseparated(")");
            }
            query.push(" AND COALESCE(es.is_read, FALSE) = FALSE");
            query.push(" ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = TRUE, updated_at = excluded.updated_at");
            let updated = query
                .build()
                .execute(&mut **tx_inner)
                .await
                .map_err(|_| ApiError::internal())?
                .rows_affected();
            let mut snapshots =
                QueryBuilder::<Sqlite>::new("UPDATE saved_articles SET is_read = TRUE WHERE user_id = ");
            snapshots
                .push_bind(user.id)
                .push(
                    " AND EXISTS (SELECT 1 FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
                       WHERE e.id = saved_articles.entry_id AND s.user_id = ",
                )
                .push_bind(user.id);
            if let Some(feed_id) = input.feed_id.as_deref() {
                snapshots.push(" AND s.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = input.folder.as_deref() {
                snapshots
                    .push(" AND (s.folder = ")
                    .push_bind(folder)
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = s.user_id AND sf.feed_id = s.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            if let Some((cutoff_epoch, cutoff_iso)) = cutoff.as_ref() {
                snapshots
                    .push(" AND ((e.published_at IS NOT NULL AND datetime(e.published_at) <= datetime(")
                    .push_bind(cutoff_iso.as_str())
                    .push(")) OR (e.published_at IS NULL AND e.created_at <= ")
                    .push_bind(*cutoff_epoch)
                    .push("))");
            }
            if let Some(ids) = entry_ids.as_ref() {
                snapshots.push(" AND e.id IN (");
                let mut sep = snapshots.separated(", ");
                for id in ids {
                    sep.push_bind(id.as_str());
                }
                sep.push_unseparated(")");
            }
            snapshots.push(")");
            snapshots
                .build()
                .execute(&mut **tx_inner)
                .await
                .map_err(|_| ApiError::internal())?;
            (updated, marked_ids)
        }
        DbTx::Postgres(tx_inner) => {
            let mut ids_query = QueryBuilder::<Postgres>::new(
                "SELECT e.id FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
                 LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                 WHERE s.user_id = ",
            );
            ids_query.push_bind(user.id);
            if let Some(feed_id) = input.feed_id.as_deref() {
                ids_query.push(" AND s.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = input.folder.as_deref() {
                ids_query
                    .push(" AND (s.folder = ")
                    .push_bind(folder)
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = s.user_id AND sf.feed_id = s.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            if let Some((cutoff_epoch, cutoff_iso)) = cutoff.as_ref() {
                ids_query
                    .push(" AND ((feedloom_parse_timestamptz(e.published_at) IS NOT NULL AND feedloom_parse_timestamptz(e.published_at) <= feedloom_parse_timestamptz(")
                    .push_bind(cutoff_iso.as_str())
                    .push(")) OR (feedloom_parse_timestamptz(e.published_at) IS NULL AND e.created_at <= ")
                    .push_bind(*cutoff_epoch)
                    .push("))");
            }
            if let Some(ids) = entry_ids.as_ref() {
                ids_query.push(" AND e.id IN (");
                let mut sep = ids_query.separated(", ");
                for id in ids {
                    sep.push_bind(id.as_str());
                }
                sep.push_unseparated(")");
            }
            ids_query.push(" AND COALESCE(es.is_read, FALSE) = FALSE LIMIT 500");
            let marked_ids: Vec<String> = ids_query
                .build_query_scalar()
                .fetch_all(&mut **tx_inner)
                .await
                .map_err(|_| ApiError::internal())?;

            let mut query = QueryBuilder::<Postgres>::new(
                "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) SELECT ",
            );
            query
                .push_bind(user.id)
                .push(", e.id, TRUE, COALESCE(es.is_saved, FALSE), ")
                .push_bind(now())
                .push(
                    " FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
                        LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                        WHERE s.user_id = ",
                )
                .push_bind(user.id);
            if let Some(feed_id) = input.feed_id.as_deref() {
                query.push(" AND s.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = input.folder.as_deref() {
                query
                    .push(" AND (s.folder = ")
                    .push_bind(folder)
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = s.user_id AND sf.feed_id = s.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            if let Some((cutoff_epoch, cutoff_iso)) = cutoff.as_ref() {
                query
                    .push(" AND ((feedloom_parse_timestamptz(e.published_at) IS NOT NULL AND feedloom_parse_timestamptz(e.published_at) <= feedloom_parse_timestamptz(")
                    .push_bind(cutoff_iso.as_str())
                    .push(")) OR (feedloom_parse_timestamptz(e.published_at) IS NULL AND e.created_at <= ")
                    .push_bind(*cutoff_epoch)
                    .push("))");
            }
            if let Some(ids) = entry_ids.as_ref() {
                query.push(" AND e.id IN (");
                let mut sep = query.separated(", ");
                for id in ids {
                    sep.push_bind(id.as_str());
                }
                sep.push_unseparated(")");
            }
            query.push(" AND COALESCE(es.is_read, FALSE) = FALSE");
            query.push(" ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = TRUE, updated_at = excluded.updated_at");
            let updated = query
                .build()
                .execute(&mut **tx_inner)
                .await
                .map_err(|_| ApiError::internal())?
                .rows_affected();
            let mut snapshots =
                QueryBuilder::<Postgres>::new("UPDATE saved_articles SET is_read = TRUE WHERE user_id = ");
            snapshots
                .push_bind(user.id)
                .push(
                    " AND EXISTS (SELECT 1 FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
                       WHERE e.id = saved_articles.entry_id AND s.user_id = ",
                )
                .push_bind(user.id);
            if let Some(feed_id) = input.feed_id.as_deref() {
                snapshots.push(" AND s.feed_id = ").push_bind(feed_id);
            }
            if let Some(folder) = input.folder.as_deref() {
                snapshots
                    .push(" AND (s.folder = ")
                    .push_bind(folder)
                    .push(" OR EXISTS (SELECT 1 FROM subscription_folders sf WHERE sf.user_id = s.user_id AND sf.feed_id = s.feed_id AND sf.folder = ")
                    .push_bind(folder)
                    .push("))");
            }
            if let Some((cutoff_epoch, cutoff_iso)) = cutoff.as_ref() {
                snapshots
                    .push(" AND ((feedloom_parse_timestamptz(e.published_at) IS NOT NULL AND feedloom_parse_timestamptz(e.published_at) <= feedloom_parse_timestamptz(")
                    .push_bind(cutoff_iso.as_str())
                    .push(")) OR (feedloom_parse_timestamptz(e.published_at) IS NULL AND e.created_at <= ")
                    .push_bind(*cutoff_epoch)
                    .push("))");
            }
            if let Some(ids) = entry_ids.as_ref() {
                snapshots.push(" AND e.id IN (");
                let mut sep = snapshots.separated(", ");
                for id in ids {
                    sep.push_bind(id.as_str());
                }
                sep.push_unseparated(")");
            }
            snapshots.push(")");
            snapshots
                .build()
                .execute(&mut **tx_inner)
                .await
                .map_err(|_| ApiError::internal())?;
            (updated, marked_ids)
        }
    };
    tx.commit().await.map_err(|_| ApiError::internal())?;
    reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({"updated": updated, "entry_ids": marked_ids})))
}

async fn export_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers).await?;
    let subscriptions = db_fetch_all!(&state.pool, BackupExportSubscription, "SELECT f.url, f.title, f.site_url, s.folder, v.layout_mode, v.layout_density FROM subscriptions s \
         JOIN feeds f ON f.id = s.feed_id \
         LEFT JOIN feed_view_preferences v ON v.feed_id = f.id AND v.user_id = s.user_id \
         WHERE s.user_id = $1 ORDER BY s.folder, f.title", user.id)
    .map_err(|_| ApiError::internal())?;
    let article_states = db_fetch_all!(&state.pool, BackupExportEntryState, "SELECT f.url AS feed_url, e.guid, es.is_read, es.is_saved FROM entry_states es \
         JOIN entries e ON e.id = es.entry_id JOIN feeds f ON f.id = e.feed_id \
         JOIN subscriptions s ON s.feed_id = f.id AND s.user_id = es.user_id \
         WHERE es.user_id = $1 AND (es.is_read = TRUE OR es.is_saved = TRUE) \
         UNION ALL SELECT p.feed_url, p.guid, p.is_read, p.is_saved FROM pending_entry_states p \
         WHERE p.user_id = $2 ORDER BY feed_url, guid", user.id, user.id)
    .map_err(|_| ApiError::internal())?;
    let retention_read_markers: Vec<(String, String)> = db_fetch_all!(&state.pool, _, "SELECT feed_url, guid FROM retention_read_markers WHERE user_id = $1 ORDER BY feed_url, guid", user.id)
    .map_err(|_| ApiError::internal())?;
    let saved_articles = db_fetch_all!(&state.pool, BackupExportSavedArticle, "SELECT feed_url, feed_title, folder, guid, url, title, author, summary, content_html, full_text_html, published_at, is_read \
         FROM saved_articles WHERE user_id = $1 ORDER BY COALESCE(published_at, '') DESC, saved_at DESC", user.id)
    .map_err(|_| ApiError::internal())?;
    let preferences = db_fetch_optional!(&state.pool, PreferencesDto, "SELECT theme, external_images_enabled, article_retention_days, keyboard_shortcuts_enabled, feed_refresh_minutes, mark_read_on_scroll, dedup_enabled FROM user_preferences WHERE user_id = $1", user.id)
    .map_err(|_| ApiError::internal())?
    .unwrap_or(PreferencesDto {
        theme: "light".to_owned(),
        external_images_enabled: true,
        article_retention_days: 0,
        keyboard_shortcuts_enabled: true,
        feed_refresh_minutes: 0,
        mark_read_on_scroll: false,
        dedup_enabled: false,
    });
    let backup = BackupDocument {
        version: 1,
        exported_at: chrono::Utc::now().to_rfc3339(),
        preferences: BackupPreferences {
            theme: preferences.theme,
            external_images_enabled: preferences.external_images_enabled,
            article_retention_days: preferences.article_retention_days,
            keyboard_shortcuts_enabled: preferences.keyboard_shortcuts_enabled,
            feed_refresh_minutes: preferences.feed_refresh_minutes,
        },
        subscriptions: subscriptions
            .into_iter()
            .map(|subscription| BackupSubscription {
                url: subscription.url,
                title: subscription.title,
                site_url: subscription.site_url,
                folder: subscription.folder,
                layout_mode: subscription.layout_mode,
                layout_density: subscription.layout_density,
            })
            .collect(),
        article_states: article_states
            .into_iter()
            .map(|entry| BackupEntryState {
                feed_url: entry.feed_url,
                guid: entry.guid,
                is_read: entry.is_read,
                is_saved: entry.is_saved,
            })
            .collect(),
        retention_read_markers: retention_read_markers
            .into_iter()
            .map(|(feed_url, guid)| BackupRetentionReadMarker { feed_url, guid })
            .collect(),
        saved_articles: saved_articles
            .into_iter()
            .map(|article| BackupSavedArticle {
                feed_url: article.feed_url,
                feed_title: article.feed_title,
                folder: article.folder,
                guid: article.guid,
                url: article.url,
                title: article.title,
                author: article.author,
                summary: article.summary,
                content_html: article.content_html,
                full_text_html: article.full_text_html,
                published_at: article.published_at,
                is_read: article.is_read,
            })
            .collect(),
    };
    let mut response = Json(backup).into_response();
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"feedloom-backup.json\""),
    );
    Ok(response)
}

async fn import_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut backup): Json<BackupDocument>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    if backup.version != 1
        || backup.subscriptions.len() > 500
        || backup.article_states.len() > 50_000
        || backup.retention_read_markers.len() > 50_000
        || backup.saved_articles.len() > 50_000
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Backup version or size is not supported.",
        ));
    }
    if !matches!(backup.preferences.theme.as_str(), "light" | "dark") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Backup theme is invalid.",
        ));
    }
    if !matches!(
        backup.preferences.article_retention_days,
        0 | 90 | 180 | 365
    ) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Backup retention setting is invalid.",
        ));
    }
    if !is_valid_feed_refresh_minutes(backup.preferences.feed_refresh_minutes) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Backup feed refresh interval is invalid.",
        ));
    }

    let mut seen_urls = std::collections::HashSet::new();
    for subscription in &mut backup.subscriptions {
        subscription.url = validate_feed_url(&subscription.url).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid feed URL.",
            )
        })?;
        if subscription.title.trim().is_empty() || subscription.title.len() > 300 {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid feed title.",
            ));
        }
        subscription.title = subscription.title.trim().to_owned();
        subscription.folder = clean_folder(&subscription.folder);
        if subscription.layout_mode.is_some() != subscription.layout_density.is_some()
            || subscription
                .layout_mode
                .as_deref()
                .is_some_and(|mode| !matches!(mode, "compact" | "magazine" | "cards"))
            || subscription
                .layout_density
                .as_deref()
                .is_some_and(|density| !matches!(density, "compact" | "comfortable"))
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains invalid feed view settings.",
            ));
        }
        if let Some(site_url) = subscription.site_url.as_deref() {
            subscription.site_url = safe_http_url(site_url);
        }
        if !seen_urls.insert(subscription.url.clone()) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains duplicate feed URLs.",
            ));
        }
    }

    let feed_urls = backup
        .subscriptions
        .iter()
        .map(|feed| feed.url.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut seen_states = std::collections::HashSet::new();
    for entry in &mut backup.article_states {
        entry.feed_url = validate_feed_url(&entry.feed_url).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid article feed URL.",
            )
        })?;
        if entry.guid.trim().is_empty()
            || entry.guid.len() > 4096
            || !feed_urls.contains(entry.feed_url.as_str())
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid article state.",
            ));
        }
        if !seen_states.insert((entry.feed_url.clone(), entry.guid.clone())) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains duplicate article states.",
            ));
        }
    }

    let mut seen_read_markers = std::collections::HashSet::new();
    for marker in &mut backup.retention_read_markers {
        marker.feed_url = validate_feed_url(&marker.feed_url).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid retention feed URL.",
            )
        })?;
        if marker.guid.trim().is_empty()
            || marker.guid.len() > 4096
            || !seen_read_markers.insert((marker.feed_url.clone(), marker.guid.clone()))
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid or duplicate retention marker.",
            ));
        }
    }

    let mut seen_saved = std::collections::HashSet::new();
    for article in &mut backup.saved_articles {
        article.feed_url = validate_feed_url(&article.feed_url).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid saved article feed URL.",
            )
        })?;
        if article.guid.trim().is_empty()
            || article.guid.len() > 4096
            || article.feed_title.trim().is_empty()
            || article.feed_title.len() > 300
            || article.title.trim().is_empty()
            || article.title.len() > 300
            || !seen_saved.insert((article.feed_url.clone(), article.guid.clone()))
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Backup contains an invalid or duplicate saved article.",
            ));
        }
        article.feed_title = article.feed_title.trim().to_owned();
        article.title = article.title.trim().to_owned();
        article.folder = clean_folder(&article.folder);
        article.url = article.url.as_deref().and_then(safe_http_url);
        article.summary = article
            .summary
            .take()
            .map(|value| clean_feed_summary(&value));
        article.content_html = article
            .content_html
            .take()
            .map(|value| sanitize_feed_html(&value));
        article.full_text_html = article
            .full_text_html
            .take()
            .map(|value| sanitize_feed_html(&value));
    }

    let mut tx = state.pool.begin().await.map_err(|_| ApiError::internal())?;
    let mut subscriptions_added = 0_u64;
    let effective_poll_minutes = if backup.preferences.feed_refresh_minutes >= 5 {
        backup.preferences.feed_refresh_minutes as u64
    } else {
        state.poll_minutes
    };
    let poll_seconds = effective_poll_minutes
        .min((i64::MAX / 60) as u64)
        .saturating_mul(60) as i64;
    for subscription in &backup.subscriptions {
        db_execute!(&mut tx, "INSERT INTO feeds (id, url, title, site_url, next_attempt_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT(url) DO NOTHING", Uuid::new_v4().to_string(), &subscription.url, &subscription.title, &subscription.site_url, now().saturating_add(poll_seconds))
        .map_err(|_| ApiError::internal())?;
        let feed_id: String = db_fetch_scalar!(&mut tx, _, "SELECT id FROM feeds WHERE url = $1", &subscription.url)
            .map_err(|_| ApiError::internal())?;
        let result = db_execute!(&mut tx, "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT(user_id, feed_id) DO NOTHING", Uuid::new_v4().to_string(), user.id, &feed_id, &subscription.folder, now())
        .map_err(|_| ApiError::internal())?;
        subscriptions_added += result;
        if let (Some(layout_mode), Some(layout_density)) =
            (&subscription.layout_mode, &subscription.layout_density)
        {
            db_execute!(&mut tx, "INSERT INTO feed_view_preferences (user_id, feed_id, layout_mode, layout_density, updated_at) VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT(user_id, feed_id) DO UPDATE SET layout_mode = excluded.layout_mode, layout_density = excluded.layout_density, updated_at = excluded.updated_at", user.id, feed_id, layout_mode, layout_density, now())
            .map_err(|_| ApiError::internal())?;
        }
    }

    db_execute!(&mut tx, "INSERT INTO user_preferences (user_id, theme, external_images_enabled, article_retention_days, keyboard_shortcuts_enabled, feed_refresh_minutes, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT(user_id) DO UPDATE SET theme = excluded.theme, external_images_enabled = excluded.external_images_enabled, article_retention_days = excluded.article_retention_days, keyboard_shortcuts_enabled = excluded.keyboard_shortcuts_enabled, feed_refresh_minutes = excluded.feed_refresh_minutes, updated_at = excluded.updated_at", user.id, &backup.preferences.theme, backup.preferences.external_images_enabled, backup.preferences.article_retention_days, backup.preferences.keyboard_shortcuts_enabled, backup.preferences.feed_refresh_minutes, now())
    .map_err(|_| ApiError::internal())?;

    for article in &backup.saved_articles {
        let feed_id: String =
            db_fetch_scalar!(&mut tx, _, "SELECT COALESCE((SELECT id FROM feeds WHERE url = $1), $2)", &article.feed_url, Uuid::new_v4().to_string())
                .map_err(|_| ApiError::internal())?;
        db_execute!(&mut tx, "INSERT INTO saved_articles (user_id, entry_id, feed_id, feed_url, feed_title, folder, guid, url, title, author, summary, content_html, full_text_html, published_at, is_read, saved_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
             ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET feed_id = excluded.feed_id, feed_title = excluded.feed_title, folder = excluded.folder, url = excluded.url, title = excluded.title, author = excluded.author, summary = excluded.summary, content_html = excluded.content_html, full_text_html = excluded.full_text_html, published_at = excluded.published_at, is_read = excluded.is_read, saved_at = excluded.saved_at", user.id, Uuid::new_v4().to_string(), feed_id, &article.feed_url, &article.feed_title, &article.folder, &article.guid, &article.url, &article.title, &article.author, &article.summary, &article.content_html, &article.full_text_html, &article.published_at, article.is_read, now())
        .map_err(|_| ApiError::internal())?;
    }

    for batch in backup.article_states.chunks(200) {
        match &mut tx {
            DbTx::Sqlite(tx_inner) => {
                let mut insert = QueryBuilder::<Sqlite>::new(
                    "INSERT INTO pending_entry_states (user_id, feed_url, guid, is_read, is_saved, updated_at) ",
                );
                insert.push_values(batch, |mut row, entry| {
                    row.push_bind(user.id)
                        .push_bind(&entry.feed_url)
                        .push_bind(&entry.guid)
                        .push_bind(entry.is_read)
                        .push_bind(entry.is_saved)
                        .push_bind(now());
                });
                insert.push(
                    " ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET is_read = excluded.is_read, is_saved = excluded.is_saved, updated_at = excluded.updated_at",
                );
                insert
                    .build()
                    .execute(&mut **tx_inner)
                    .await
                    .map_err(|_| ApiError::internal())?;
            }
            DbTx::Postgres(tx_inner) => {
                let mut insert = QueryBuilder::<sqlx::Postgres>::new(
                    "INSERT INTO pending_entry_states (user_id, feed_url, guid, is_read, is_saved, updated_at) ",
                );
                insert.push_values(batch, |mut row, entry| {
                    row.push_bind(user.id)
                        .push_bind(&entry.feed_url)
                        .push_bind(&entry.guid)
                        .push_bind(entry.is_read)
                        .push_bind(entry.is_saved)
                        .push_bind(now());
                });
                insert.push(
                    " ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET is_read = excluded.is_read, is_saved = excluded.is_saved, updated_at = excluded.updated_at",
                );
                insert
                    .build()
                    .execute(&mut **tx_inner)
                    .await
                    .map_err(|_| ApiError::internal())?;
            }
        }
    }
    for batch in backup.retention_read_markers.chunks(200) {
        match &mut tx {
            DbTx::Sqlite(tx_inner) => {
                let mut insert = QueryBuilder::<Sqlite>::new(
                    "INSERT INTO retention_read_markers (user_id, feed_url, guid, updated_at) ",
                );
                insert.push_values(batch, |mut row, marker| {
                    row.push_bind(user.id)
                        .push_bind(&marker.feed_url)
                        .push_bind(&marker.guid)
                        .push_bind(now());
                });
                insert.push(
                    " ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET updated_at = excluded.updated_at",
                );
                insert
                    .build()
                    .execute(&mut **tx_inner)
                    .await
                    .map_err(|_| ApiError::internal())?;
            }
            DbTx::Postgres(tx_inner) => {
                let mut insert = QueryBuilder::<sqlx::Postgres>::new(
                    "INSERT INTO retention_read_markers (user_id, feed_url, guid, updated_at) ",
                );
                insert.push_values(batch, |mut row, marker| {
                    row.push_bind(user.id)
                        .push_bind(&marker.feed_url)
                        .push_bind(&marker.guid)
                        .push_bind(now());
                });
                insert.push(
                    " ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET updated_at = excluded.updated_at",
                );
                insert
                    .build()
                    .execute(&mut **tx_inner)
                    .await
                    .map_err(|_| ApiError::internal())?;
            }
        }
    }
    db_execute!(&mut tx, "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) \
         SELECT p.user_id, e.id, p.is_read, p.is_saved, p.updated_at FROM pending_entry_states p \
         JOIN feeds f ON f.url = p.feed_url JOIN entries e ON e.feed_id = f.id AND e.guid = p.guid \
         JOIN subscriptions s ON s.user_id = p.user_id AND s.feed_id = f.id WHERE p.user_id = $1 \
         ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = excluded.is_read, is_saved = excluded.is_saved, updated_at = excluded.updated_at", user.id)
    .map_err(|_| ApiError::internal())?;
    db_execute!(&mut tx, "DELETE FROM pending_entry_states WHERE user_id = $1 AND EXISTS ( \
            SELECT 1 FROM feeds f JOIN entries e ON e.feed_id = f.id AND e.guid = pending_entry_states.guid \
            JOIN subscriptions s ON s.user_id = pending_entry_states.user_id AND s.feed_id = f.id \
            WHERE f.url = pending_entry_states.feed_url)", user.id)
    .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    reschedule_user_feeds(&state.pool, user.id, state.poll_minutes)
        .await
        .map_err(|_| ApiError::internal())?;

    Ok(Json(serde_json::json!({
        "subscriptions_added": subscriptions_added,
        "article_states_imported": backup.article_states.len(),
        "retention_read_markers_imported": backup.retention_read_markers.len(),
        "saved_articles_imported": backup.saved_articles.len(),
        "preferences_imported": true
    })))
}

async fn set_entry_state(
    pool: &DbPool,
    user_id: i64,
    entry_id: &str,
    read: Option<bool>,
    saved: Option<bool>,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await.map_err(|_| ApiError::internal())?;
    let updated = mutate_entry_state(&mut tx, user_id, entry_id, read, saved)
        .await
        .map_err(|_| ApiError::internal())?;
    if !updated {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Article not found."));
    }
    tx.commit().await.map_err(|_| ApiError::internal())
}

async fn mutate_entry_state(
    tx: &mut DbTx<'_>,
    user_id: i64,
    entry_id: &str,
    read: Option<bool>,
    saved: Option<bool>,
) -> Result<bool, sqlx::Error> {
    let live_state = db_fetch_optional!(&mut *tx, (bool, bool), "SELECT COALESCE(es.is_read, FALSE), COALESCE(es.is_saved, FALSE) FROM entries e \
         JOIN subscriptions s ON s.feed_id = e.feed_id AND s.user_id = $1 \
         LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id WHERE e.id = $2", user_id, entry_id)?;
    let snapshot_state = if live_state.is_none() {
        db_fetch_optional!(&mut *tx, (bool, bool), "SELECT is_read, TRUE FROM saved_articles WHERE user_id = $1 AND entry_id = $2", user_id, entry_id)?
    } else {
        None
    };
    let is_live = live_state.is_some();
    let Some(current) = live_state.or(snapshot_state) else {
        return Ok(false);
    };
    let next_read = read.unwrap_or(current.0);
    let next_saved = saved.unwrap_or(current.1);

    if is_live {
        db_execute!(&mut *tx, "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = excluded.is_read, is_saved = excluded.is_saved, updated_at = excluded.updated_at", user_id, entry_id, next_read, next_saved, now())?;
        if next_saved {
            upsert_saved_snapshot(tx, user_id, entry_id).await?;
        } else {
            db_execute!(&mut *tx, "DELETE FROM saved_articles WHERE user_id = $1 AND (entry_id = $2 OR (feed_url, guid) = \
                 (SELECT f.url, e.guid FROM entries e JOIN feeds f ON f.id = e.feed_id WHERE e.id = $3))", user_id, entry_id, entry_id)?;
        }
    } else if next_saved {
        db_execute!(&mut *tx, "UPDATE saved_articles SET is_read = $1 WHERE user_id = $2 AND entry_id = $3", next_read, user_id, entry_id)?;
    } else {
        db_execute!(&mut *tx, "DELETE FROM saved_articles WHERE user_id = $1 AND entry_id = $2", user_id, entry_id)?;
    }
    Ok(true)
}

async fn upsert_saved_snapshot(
    tx: &mut DbTx<'_>,
    user_id: i64,
    entry_id: &str,
) -> Result<(), sqlx::Error> {
    db_execute!(&mut *tx, "INSERT INTO saved_articles (user_id, entry_id, feed_id, feed_url, feed_title, folder, guid, url, title, author, summary, content_html, full_text_html, published_at, is_read, saved_at) \
         SELECT s.user_id, e.id, e.feed_id, f.url, f.title, s.folder, e.guid, e.url, e.title, e.author, e.summary, e.content_html, ax.content_html, e.published_at, COALESCE(es.is_read, FALSE), $1 \
         FROM entries e JOIN feeds f ON f.id = e.feed_id JOIN subscriptions s ON s.feed_id = e.feed_id \
         LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
         LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
         WHERE s.user_id = $2 AND e.id = $3 AND COALESCE(es.is_saved, FALSE) = TRUE \
         ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET entry_id = excluded.entry_id, feed_id = excluded.feed_id, feed_title = excluded.feed_title, folder = excluded.folder, url = excluded.url, title = excluded.title, author = excluded.author, summary = excluded.summary, content_html = excluded.content_html, full_text_html = excluded.full_text_html, published_at = excluded.published_at, is_read = excluded.is_read, saved_at = excluded.saved_at", now(), user_id, entry_id)?;
    Ok(())
}

async fn import_opml(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let imports = parse_opml_body(&body)?;
    let existing = db_fetch_all_scalar!(&state.pool, String, "SELECT f.url FROM feeds f JOIN subscriptions s ON s.feed_id = f.id WHERE s.user_id = $1", user.id)
    .map_err(|_| ApiError::internal())?
    .into_iter()
    .collect::<std::collections::HashSet<_>>();
    let mut seen = std::collections::HashSet::new();
    let mut imported = 0_u64;
    let mut skipped = 0_u64;
    let poll_minutes = user_poll_minutes(&state.pool, user.id, state.poll_minutes)
        .await
        .unwrap_or(state.poll_minutes);
    for (url, title, folder) in imports {
        let Ok(url) = validate_feed_url(&url) else {
            skipped += 1;
            continue;
        };
        if !seen.insert(url.clone()) {
            skipped += 1;
            continue;
        }
        if existing.contains(&url) {
            skipped += 1;
            continue;
        }
        match ensure_subscription(
            &state.pool,
            user.id,
            &url,
            &title,
            &folder,
            poll_minutes,
        )
        .await
        {
            Ok(true) => imported += 1,
            Ok(false) => skipped += 1,
            Err(_) => skipped += 1,
        }
    }
    Ok(Json(
        serde_json::json!({"imported": imported, "skipped": skipped}),
    ))
}

async fn preview_opml(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let imports = parse_opml_body(&body)?;
    let existing = db_fetch_all_scalar!(&state.pool, String, "SELECT f.url FROM feeds f JOIN subscriptions s ON s.feed_id = f.id WHERE s.user_id = $1", user.id)
    .map_err(|_| ApiError::internal())?
    .into_iter()
    .collect::<std::collections::HashSet<_>>();
    let existing_folders = db_fetch_all_scalar!(&state.pool, String, "SELECT DISTINCT folder FROM subscriptions WHERE user_id = $1", user.id)
    .map_err(|_| ApiError::internal())?
    .into_iter()
    .collect::<std::collections::HashSet<_>>();
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::with_capacity(imports.len());
    let mut folders_to_create = std::collections::BTreeSet::new();
    let mut new_count = 0_u64;
    let mut duplicate_count = 0_u64;
    let mut invalid_count = 0_u64;
    for (raw_url, title, folder) in imports {
        let folder = clean_folder(&folder);
        let (url, status) = match validate_feed_url(&raw_url) {
            Err(()) => {
                invalid_count += 1;
                (raw_url, "invalid")
            }
            Ok(url) if !seen.insert(url.clone()) || existing.contains(&url) => {
                duplicate_count += 1;
                (url, "duplicate")
            }
            Ok(url) => {
                new_count += 1;
                if !existing_folders.contains(&folder) {
                    folders_to_create.insert(folder.clone());
                }
                (url, "new")
            }
        };
        items.push(OpmlPreviewItem {
            url,
            title,
            folder,
            status: status.to_owned(),
        });
    }
    Ok(Json(serde_json::json!({
        "items": items,
        "summary": {
            "new": new_count,
            "duplicates": duplicate_count,
            "invalid": invalid_count
        },
        "folders_to_create": folders_to_create
    })))
}

fn parse_opml_body(body: &[u8]) -> Result<Vec<(String, String, String)>, ApiError> {
    if body.len() > 2 * 1024 * 1024 {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "OPML file is larger than 2 MB.",
        ));
    }
    let xml = std::str::from_utf8(body)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "OPML must be UTF-8 XML."))?;
    let document = OPML::from_str(xml).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "The OPML document is invalid or unsupported.",
        )
    })?;
    let mut imports = Vec::new();
    collect_opml(&document.body.outlines, "", &mut imports);
    Ok(imports)
}

async fn export_opml(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers).await?;
    let rows = db_fetch_all!(
        &state.pool,
        (String, String, String, Option<String>),
        "SELECT f.url, f.title, s.folder, f.site_url FROM subscriptions s \
         JOIN feeds f ON f.id = s.feed_id WHERE s.user_id = $1 ORDER BY s.folder, f.title",
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    let mut document = OPML::default();
    for (url, title, folder, site_url) in rows {
        let mut outline = Outline::default();
        outline.text = title;
        outline.r#type = Some("rss".to_owned());
        outline.xml_url = Some(url);
        outline.html_url = site_url;
        let folders: Vec<&str> = folder
            .split(" / ")
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        add_opml_entry(&mut document.body.outlines, &folders, outline);
    }
    let xml = document.to_string().map_err(|_| ApiError::internal())?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"subscriptions.opml\"",
            ),
        ],
        xml,
    )
        .into_response())
}

fn add_opml_entry(outlines: &mut Vec<Outline>, folders: &[&str], entry: Outline) {
    let Some((name, remaining)) = folders.split_first() else {
        outlines.push(entry);
        return;
    };
    let index = outlines
        .iter()
        .position(|outline| outline.xml_url.is_none() && outline.text == *name)
        .unwrap_or_else(|| {
            let mut folder = Outline::default();
            folder.text = (*name).to_owned();
            outlines.push(folder);
            outlines.len() - 1
        });
    add_opml_entry(&mut outlines[index].outlines, remaining, entry);
}

fn collect_opml(outlines: &[Outline], folder: &str, output: &mut Vec<(String, String, String)>) {
    for outline in outlines {
        if let Some(url) = outline.xml_url.as_ref() {
            output.push((
                url.clone(),
                outline.text.clone(),
                if folder.is_empty() {
                    "Inbox".to_owned()
                } else {
                    folder.to_owned()
                },
            ));
        } else if !outline.outlines.is_empty() {
            let name = outline.text.trim();
            let child_folder = if name.is_empty() {
                folder.to_owned()
            } else if folder.is_empty() {
                name.to_owned()
            } else {
                format!("{folder} / {name}")
            };
            collect_opml(&outline.outlines, &child_folder, output);
        }
    }
}

async fn ensure_subscription(
    pool: &DbPool,
    user_id: i64,
    url: &str,
    title: &str,
    folder: &str,
    poll_minutes: u64,
) -> Result<bool, sqlx::Error> {
    let poll_seconds = poll_minutes.min((i64::MAX / 60) as u64).saturating_mul(60) as i64;
    db_execute!(pool, "INSERT INTO feeds (id, url, title, next_attempt_at) VALUES ($1, $2, $3, $4) ON CONFLICT(url) DO NOTHING", Uuid::new_v4().to_string(), url, if title.trim().is_empty() {
            "Untitled feed"
        } else {
            title
        }, now().saturating_add(poll_seconds))?;
    let feed_id: String = db_fetch_scalar!(pool, _, "SELECT id FROM feeds WHERE url = $1", url)?;
    let result = db_execute!(pool, "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT(user_id, feed_id) DO NOTHING", Uuid::new_v4().to_string(), user_id, feed_id, clean_folder(folder), now())?;
    Ok(result > 0)
}

async fn current_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<CurrentUser>, ApiError> {
    if let Some(user_id) = state.local_user_id {
        return db_fetch_optional!(&state.pool, CurrentUser, "SELECT id, subject FROM users WHERE id = $1", user_id)
            .map_err(|_| ApiError::internal());
    }
    let Some(token) = cookie_value(headers, SESSION_COOKIE) else {
        return Ok(None);
    };
    db_fetch_optional!(&state.pool, CurrentUser, "SELECT u.id, u.subject FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = $1 AND s.expires_at > $2", session_hash(&token), now())
    .map_err(|_| ApiError::internal())
}

async fn require_user(state: &AppState, headers: &HeaderMap) -> Result<CurrentUser, ApiError> {
    current_user(state, headers)
        .await?
        .ok_or_else(ApiError::unauthorized)
}

fn check_origin(headers: &HeaderMap, expected_origin: &str) -> Result<(), ApiError> {
    let actual = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if actual == Some(expected_origin) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Request origin was not accepted.",
        ))
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then(|| value.to_owned()))
}

fn cookie_header(name: &str, value: &str, max_age: i64, secure: bool) -> String {
    format!(
        "{name}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax{}",
        if secure { "; Secure" } else { "" }
    )
}

fn clear_cookie(name: &str, secure: bool) -> String {
    format!(
        "{name}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax{}",
        if secure { "; Secure" } else { "" }
    )
}

fn clear_oidc_cookie(response: Redirect, secure: bool) -> Response {
    let mut response = response.into_response();
    if let Ok(value) = HeaderValue::from_str(&clear_cookie(OIDC_STATE_COOKIE, secure)) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn session_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn default_true() -> bool {
    true
}

fn is_valid_feed_refresh_minutes(value: i64) -> bool {
    matches!(value, 0 | 5 | 15 | 20 | 30 | 60 | 120 | 360 | 720 | 1440)
}

async fn user_poll_minutes(
    pool: &DbPool,
    user_id: i64,
    default_poll_minutes: u64,
) -> Result<u64, sqlx::Error> {
    let configured = db_fetch_optional_scalar!(
        pool,
        i64,
        "SELECT feed_refresh_minutes FROM user_preferences WHERE user_id = $1",
        user_id
    )?;
    Ok(configured
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value >= 5)
        .unwrap_or(default_poll_minutes))
}

async fn effective_feed_poll_minutes(
    pool: &DbPool,
    feed_id: &str,
    default_poll_minutes: u64,
) -> Result<u64, sqlx::Error> {
    let default_minutes = default_poll_minutes.min(i64::MAX as u64) as i64;
    let effective = db_fetch_scalar!(
        pool,
        i64,
        "SELECT COALESCE(
             MIN(CASE WHEN COALESCE(p.feed_refresh_minutes, 0) > 0 THEN p.feed_refresh_minutes ELSE $2 END),
             $2
         )
         FROM subscriptions s
         LEFT JOIN user_preferences p ON p.user_id = s.user_id
         WHERE s.feed_id = $1",
        feed_id,
        default_minutes
    )?;
    Ok(u64::try_from(effective)
        .ok()
        .filter(|value| *value >= 5)
        .unwrap_or(default_poll_minutes))
}

async fn reschedule_user_feeds(
    pool: &DbPool,
    user_id: i64,
    default_poll_minutes: u64,
) -> Result<(), sqlx::Error> {
    let feeds: Vec<(String, Option<i64>, Option<i64>)> = db_fetch_all!(
        pool,
        _,
        "SELECT f.id, f.last_attempted_at, f.fetched_at \
         FROM feeds f \
         JOIN subscriptions s ON s.feed_id = f.id \
         WHERE s.user_id = $1 AND f.consecutive_failures = 0 AND f.last_error IS NULL",
        user_id
    )?;
    let current = now();
    for (feed_id, last_attempted_at, fetched_at) in feeds {
        let effective_minutes =
            effective_feed_poll_minutes(pool, &feed_id, default_poll_minutes).await?;
        let poll_seconds = effective_minutes
            .min((i64::MAX / 60) as u64)
            .saturating_mul(60) as i64;
        let base_at = last_attempted_at.or(fetched_at).unwrap_or(current);
        let next_attempt_at = base_at.saturating_add(poll_seconds);
        db_execute!(
            pool,
            "UPDATE feeds SET next_attempt_at = $1 \
             WHERE id = $2 AND consecutive_failures = 0 AND last_error IS NULL",
            next_attempt_at,
            &feed_id
        )?;
    }
    Ok(())
}

fn retry_delay_seconds(feed_id: &str, previous_failures: i64, poll_minutes: u64) -> u64 {
    let poll_seconds = poll_minutes.saturating_mul(60).min(i64::MAX as u64);
    let exponent = previous_failures.clamp(0, 30) as u32 + 1;
    let multiplier = 1_u64.checked_shl(exponent).unwrap_or(u64::MAX);
    let base = poll_seconds
        .saturating_mul(multiplier)
        .min(MAX_RETRY_BACKOFF_SECONDS);
    let seed = format!("{feed_id}:{previous_failures}");
    let digest = Sha256::digest(seed.as_bytes());
    let mut first_bytes = [0_u8; 8];
    first_bytes.copy_from_slice(&digest[..8]);
    let jitter_percent = 80 + u64::from_be_bytes(first_bytes) % 41;
    (base.saturating_mul(jitter_percent) / 100).min(MAX_RETRY_BACKOFF_SECONDS)
}

fn parse_retry_after(value: &str, now_at: i64) -> Option<u64> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds);
    }
    let date = httpdate::parse_http_date(value).ok()?;
    let target_at = date
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .min(i64::MAX as u64) as i64;
    Some(target_at.saturating_sub(now_at).max(0) as u64)
}

fn retry_at(attempted_at: i64, local_delay: u64, retry_after_seconds: Option<u64>) -> i64 {
    let representable_delay = i64::MAX.saturating_sub(attempted_at).max(0) as u64;
    let delay = local_delay
        .max(retry_after_seconds.unwrap_or_default())
        .min(representable_delay);
    attempted_at.saturating_add(i64::try_from(delay).unwrap_or(i64::MAX))
}

fn trace_http_request<B>(request: &axum::http::Request<B>) -> tracing::Span {
    tracing::info_span!(
        "http_request",
        method = %request.method(),
        path = %request.uri().path(),
    )
}

fn clean_folder(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        "Inbox".to_owned()
    } else {
        trimmed.chars().take(80).collect()
    }
}

fn validate_feed_url(raw: &str) -> Result<String, ()> {
    let url = Url::parse(raw.trim()).map_err(|_| ())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.port_or_known_default(), Some(80 | 443))
        || url.host().is_none()
    {
        return Err(());
    }
    Ok(url.to_string())
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(address) => {
            let [a, b, c, _] = address.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0)
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(address) => {
            let [first, second, ..] = address.segments();
            (first & 0xe000) == 0x2000
                && !(first == 0x2001
                    && (second <= 0x0002
                        || second == 0x0010
                        || second == 0x0020
                        || second == 0x0db8))
                && first != 0x2002
        }
    }
}

async fn pinned_client(url: &Url) -> Result<reqwest::Client, &'static str> {
    let host = url.host().ok_or("invalid host")?;
    let port = url.port_or_known_default().ok_or("invalid port")?;
    let mut builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .user_agent("Feedloom/0.1");
    match host {
        Host::Domain(domain) => {
            let addresses: Vec<SocketAddr> = lookup_host((domain, port))
                .await
                .map_err(|_| "dns lookup failed")?
                .collect();
            if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
                return Err("non-public destination blocked");
            }
            builder = builder.resolve_to_addrs(&domain, &addresses);
        }
        Host::Ipv4(address) => {
            if !is_public_ip(IpAddr::V4(address)) {
                return Err("non-public destination blocked");
            }
        }
        Host::Ipv6(address) => {
            if !is_public_ip(IpAddr::V6(address)) {
                return Err("non-public destination blocked");
            }
        }
    }
    builder.build().map_err(|_| "http client setup failed")
}

fn describe_http_status(status: StatusCode) -> String {
    let label = match status.canonical_reason() {
        Some(reason) => format!("HTTP {} {}", status.as_u16(), reason),
        None => format!("HTTP {}", status.as_u16()),
    };
    match status.as_u16() {
        401 | 403 => format!("{label} (access denied or blocked by server)."),
        404 | 410 => format!("{label} (feed URL not found)."),
        429 => format!("{label} (rate limited)."),
        500..=599 => format!("{label} (feed server error)."),
        _ => format!("{label}."),
    }
}

fn describe_reqwest_error(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "Request timed out."
    } else if error.is_connect() {
        "Could not connect to the feed server."
    } else if error.is_body() || error.is_decode() {
        "Failed while reading the feed response."
    } else {
        "Feed request failed."
    }
}

fn describe_client_error(reason: &'static str) -> &'static str {
    match reason {
        "dns lookup failed" => "DNS lookup failed (domain could not be resolved).",
        "non-public destination blocked" => "Blocked destination (non-public address).",
        "invalid host" | "invalid port" => "Invalid feed URL.",
        _ => "Could not prepare HTTP request.",
    }
}

async fn fetch_feed(
    _base_client: &reqwest::Client,
    raw_url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<FetchBody, FetchError> {
    let safe_url = validate_feed_url(raw_url).map_err(|_| "Invalid feed URL.")?;
    let mut url = Url::parse(&safe_url).map_err(|_| "Invalid feed URL.")?;
    for hop in 0..=MAX_REDIRECTS {
        let client = pinned_client(&url).await.map_err(describe_client_error)?;
        let mut request = client.get(url.clone());
        if hop == 0 {
            if let Some(value) = etag {
                request = request.header(reqwest::header::IF_NONE_MATCH, value);
            }
            if let Some(value) = last_modified {
                request = request.header(reqwest::header::IF_MODIFIED_SINCE, value);
            }
        }
        let mut response = request
            .send()
            .await
            .map_err(|err| describe_reqwest_error(&err))?;
        if response.status() == StatusCode::NOT_MODIFIED {
            return Ok(FetchBody::NotModified);
        }
        if response.status().is_redirection() {
            if hop == MAX_REDIRECTS {
                return Err("Too many redirects.".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("Redirect response missing Location header.")?;
            url = url.join(location).map_err(|_| "Invalid redirect URL.")?;
            validate_feed_url(url.as_str()).map_err(|_| "Blocked redirect to an unsafe URL.")?;
            continue;
        }
        if !response.status().is_success() {
            let retry_after_seconds = if matches!(
                response.status(),
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
            ) {
                response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| parse_retry_after(value, now()))
            } else {
                None
            };
            return Err(FetchError {
                message: describe_http_status(response.status()),
                retry_after_seconds,
            });
        }
        if response
            .content_length()
            .is_some_and(|length| length as usize > MAX_FEED_BYTES)
        {
            return Err("Feed exceeds the 6 MB size limit.".into());
        }
        let response_etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let response_modified = response
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| describe_reqwest_error(&err))?
        {
            if body.len() + chunk.len() > MAX_FEED_BYTES {
                return Err("Feed exceeds the 6 MB size limit.".into());
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(FetchBody::Body(body, response_etag, response_modified, url));
    }
    Err("Too many redirects.".into())
}

async fn fetch_resource(
    raw_url: &str,
    accept: &str,
    max_bytes: usize,
) -> Result<FetchedResource, &'static str> {
    let mut url = Url::parse(raw_url).map_err(|_| "invalid URL")?;
    validate_feed_url(url.as_str()).map_err(|_| "unsafe URL")?;
    for hop in 0..=MAX_REDIRECTS {
        let client = pinned_client(&url).await?;
        let mut response = client
            .get(url.clone())
            .header(reqwest::header::ACCEPT, accept)
            .send()
            .await
            .map_err(|_| "request failed")?;
        if response.status().is_redirection() {
            if hop == MAX_REDIRECTS {
                return Err("too many redirects");
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("redirect without location")?;
            url = url.join(location).map_err(|_| "invalid redirect URL")?;
            validate_feed_url(url.as_str()).map_err(|_| "unsafe redirect URL")?;
            continue;
        }
        if !response.status().is_success() {
            return Err("unsuccessful status");
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err("resource is too large");
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "body failed")? {
            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                return Err("resource is too large");
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(FetchedResource {
            bytes,
            content_type,
            final_url: url,
        });
    }
    Err("redirect loop")
}

async fn fetch_article_html(raw_url: &str) -> Result<(String, String), &'static str> {
    let mut url = Url::parse(raw_url).map_err(|_| "invalid article URL")?;
    validate_feed_url(url.as_str()).map_err(|_| "unsafe article URL")?;
    for hop in 0..=MAX_REDIRECTS {
        let client = pinned_client(&url).await?;
        let response = client
            .get(url.clone())
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml;q=0.9",
            )
            .send()
            .await
            .map_err(|_| "article request failed")?;
        if response.status().is_redirection() {
            if hop == MAX_REDIRECTS {
                return Err("too many article redirects");
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("article redirect without location")?;
            url = url.join(location).map_err(|_| "invalid article redirect")?;
            validate_feed_url(url.as_str()).map_err(|_| "unsafe article redirect")?;
            continue;
        }
        if !response.status().is_success() {
            return Err("article server returned an unsuccessful status");
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(content_type.as_str(), "text/html" | "application/xhtml+xml") {
            return Err("article URL did not return HTML");
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_ARTICLE_BYTES as u64)
        {
            return Err("article page is too large");
        }
        let mut body = Vec::new();
        let mut response = response;
        while let Some(chunk) = response.chunk().await.map_err(|_| "article body failed")? {
            if body.len() + chunk.len() > MAX_ARTICLE_BYTES {
                return Err("article page is too large");
            }
            body.extend_from_slice(&chunk);
        }
        return Ok((String::from_utf8_lossy(&body).into_owned(), url.to_string()));
    }
    Err("article redirect loop")
}

fn extract_lead_image_url(html: &str, document_url: &str) -> Option<String> {
    let base = Url::parse(document_url).ok()?;
    let document = ScrapedHtml::parse_document(html);
    for selector_text in [
        "meta[property=\"og:image\"]",
        "meta[name=\"twitter:image\"]",
        "meta[property=\"twitter:image\"]",
    ] {
        let Ok(selector) = Selector::parse(selector_text) else {
            continue;
        };
        for element in document.select(&selector) {
            let Some(raw) = element
                .value()
                .attr("content")
                .map(str::trim)
                .filter(|value| !value.is_empty())
            else {
                continue;
            };
            let Ok(resolved) = base.join(raw) else {
                continue;
            };
            let Some(safe) = safe_http_url(resolved.as_str()) else {
                continue;
            };
            if Url::parse(&safe)
                .ok()
                .is_some_and(|url| !is_tracking_image_url(&url))
            {
                return Some(safe);
            }
        }
    }
    None
}

fn prepend_lead_image(html: &str, image_url: &str) -> String {
    let escaped = html_escape::encode_double_quoted_attribute(image_url);
    sanitize_feed_html(&format!("<p><img src=\"{escaped}\" alt=\"\"></p>{html}"))
}

fn extract_article_content(html: &str, document_url: &str) -> Result<String, &'static str> {
    let config = ReadabilityConfig {
        max_elements_to_parse: 25_000,
        strict_visibility: true,
        ..ReadabilityConfig::default()
    };
    let mut readability = Readability::new(html, Some(document_url), Some(config))
        .map_err(|_| "article document is invalid")?;
    let article = readability
        .parse()
        .map_err(|_| "readability extraction failed")?;
    if article.length < 120 {
        return Err("article text is too short");
    }
    let sanitized = sanitize_feed_html(&article.content.to_string());
    if let Some(lead_url) = extract_lead_image_url(html, document_url)
        && !sanitized.contains(&lead_url)
    {
        return Ok(prepend_lead_image(&sanitized, &lead_url));
    }
    Ok(sanitized)
}

fn extract_feed_media_enclosure(
    entry: &feed_rs::model::Entry,
    base_uri: &str,
) -> (Option<String>, Option<String>) {
    let base = Url::parse(base_uri).ok();
    for media in &entry.media {
        for content in &media.content {
            let Some(mime) = content
                .content_type
                .as_ref()
                .map(|m| m.to_string().to_ascii_lowercase())
            else {
                continue;
            };
            if !mime.starts_with("audio/") && !mime.starts_with("video/") {
                continue;
            }
            let Some(url) = content.url.as_ref().map(|u| u.as_str()) else {
                continue;
            };
            let resolved = match &base {
                Some(b) => b.join(url.trim()).ok().map(|u| u.to_string()),
                None => Some(url.trim().to_owned()),
            };
            if let Some(candidate) = resolved
                && let Some(safe) = safe_http_url(&candidate)
            {
                return (Some(safe), Some(mime));
            }
        }
    }
    (None, None)
}

fn extract_feed_media_image(entry: &feed_rs::model::Entry, base_uri: &str) -> Option<String> {
    let base = Url::parse(base_uri).ok()?;
    let validate_candidate = |raw: &str| -> Option<String> {
        let resolved = base.join(raw.trim()).ok()?;
        let safe = safe_http_url(resolved.as_str())?;
        Url::parse(&safe)
            .ok()
            .filter(|url| !is_tracking_image_url(url))
            .map(|_| safe)
    };
    for media in &entry.media {
        for content in &media.content {
            let is_image = content
                .content_type
                .as_ref()
                .is_some_and(|ct| ct.as_str().starts_with("image/"));
            if is_image
                && let Some(url) = content.url.as_ref()
                && let Some(safe) = validate_candidate(url.as_str())
            {
                return Some(safe);
            }
        }
        for thumb in &media.thumbnails {
            if let Some(safe) = validate_candidate(&thumb.image.uri) {
                return Some(safe);
            }
        }
    }
    None
}

fn extract_first_html_image(html: &str, base_uri: &str) -> Option<String> {
    let decoded;
    let fragment_source = if !html.contains('<') && html.contains("&lt;") {
        decoded = html_escape::decode_html_entities(html);
        decoded.as_ref()
    } else {
        html
    };
    let fragment = ScrapedHtml::parse_fragment(fragment_source);
    let selector = Selector::parse("img[src]").ok()?;
    let base = Url::parse(base_uri).ok();
    let is_tiny = |val: Option<&str>| {
        val.map(str::trim)
            .is_some_and(|v| matches!(v, "0" | "1" | "2"))
    };
    for element in fragment.select(&selector) {
        if is_tiny(element.value().attr("width")) || is_tiny(element.value().attr("height")) {
            continue;
        }
        let Some(raw) = element
            .value()
            .attr("src")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let resolved = match base.as_ref() {
            Some(base_url) => base_url.join(raw).ok().map(|u| u.to_string()),
            None => Some(raw.to_owned()),
        };
        let Some(candidate) = resolved else {
            continue;
        };
        let Some(safe) = safe_http_url(&candidate) else {
            continue;
        };
        if Url::parse(&safe)
            .ok()
            .is_some_and(|url| !is_tracking_image_url(&url))
        {
            return Some(safe);
        }
    }
    None
}

fn parse_feed_with_base_uri(
    bytes: &[u8],
    etag: Option<String>,
    last_modified: Option<String>,
    stable_feed_url: &str,
    base_uri: &str,
) -> Result<ParsedFeed, ()> {
    const GENERATED_ID_SENTINEL: &str = "__feedloom_generated_entry_id__";

    let historical_ids: ParsedFeedModel = parser::Builder::new()
        .id_generator(|links, title, _| {
            if links.is_empty() {
                GENERATED_ID_SENTINEL.to_owned()
            } else {
                parser::generate_id(links, title, None)
            }
        })
        .build()
        .parse(bytes)
        .map_err(|_| ())?;
    let feed: ParsedFeedModel = parser::Builder::new()
        .base_uri((!base_uri.is_empty()).then_some(base_uri))
        .id_generator(|_, _, _| GENERATED_ID_SENTINEL.to_owned())
        .build()
        .parse(bytes)
        .map_err(|_| ())?;
    let title = feed
        .title
        .as_ref()
        .map(|value| value.content.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Untitled feed".to_owned());
    let site_url = feed
        .links
        .iter()
        .find(|link| link.rel.as_deref() == Some("alternate"))
        .or_else(|| feed.links.first())
        .and_then(|link| safe_http_url(&link.href));
    let entries = feed
        .entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let historical_guid = historical_ids
                .entries
                .get(index)
                .map(|entry| entry.id.as_str())
                .unwrap_or(GENERATED_ID_SENTINEL);
            let guid = if historical_guid == GENERATED_ID_SENTINEL {
                stable_generated_guid(stable_feed_url, &entry)
            } else {
                historical_guid.to_owned()
            };
            let title = entry
                .title
                .as_ref()
                .map(|value| value.content.trim().to_owned())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "Untitled article".to_owned());
            let url = entry
                .links
                .iter()
                .find(|link| link.rel.as_deref() == Some("alternate"))
                .or_else(|| entry.links.first())
                .and_then(|link| safe_http_url(&link.href));
            let raw_content = entry.content.as_ref().and_then(|content| {
                content
                    .body
                    .clone()
                    .map(|body| (body, content.content_type.as_str() == "text/plain"))
            });
            let raw_content = raw_content.or_else(|| {
                entry.summary.as_ref().map(|summary| {
                    (
                        summary.content.clone(),
                        summary.content_type.as_str() == "text/plain",
                    )
                })
            });
            let mut content_html = raw_content.map(|(body, is_plain)| {
                if is_plain {
                    plain_text_html(&body)
                } else {
                    sanitize_feed_html(&body)
                }
            });
            let lead_image = extract_feed_media_image(&entry, base_uri).or_else(|| {
                entry
                    .summary
                    .as_ref()
                    .and_then(|summary| extract_first_html_image(&summary.content, base_uri))
            });
            if let Some(media_url) = lead_image {
                let encoded_url = html_escape::encode_double_quoted_attribute(&media_url);
                let already_present = content_html.as_deref().is_some_and(|html| {
                    html.contains(&media_url) || html.contains(encoded_url.as_ref())
                });
                if !already_present {
                    content_html = Some(prepend_lead_image(
                        content_html.as_deref().unwrap_or_default(),
                        &media_url,
                    ));
                }
            }
            let (media_url, media_type) = extract_feed_media_enclosure(&entry, base_uri);
            let summary = entry
                .summary
                .map(|summary| clean_feed_summary(&summary.content))
                .filter(|summary| !summary.trim().is_empty());
            let author = entry.authors.first().and_then(|person| person.name.clone());
            let published_at = entry
                .published
                .or(entry.updated)
                .map(|value| value.to_string())
                .map(|text| text.split('[').next().unwrap_or(&text).to_owned());
            ParsedEntry {
                guid,
                url,
                title,
                author,
                summary,
                content_html,
                media_url,
                media_type,
                published_at,
            }
        })
        .collect();
    Ok(ParsedFeed {
        title,
        site_url,
        entries,
        etag,
        last_modified,
    })
}

fn stable_generated_guid(feed_url: &str, entry: &feed_rs::model::Entry) -> String {
    let authors = entry
        .authors
        .iter()
        .filter_map(|person| person.name.as_deref())
        .collect::<Vec<_>>()
        .join("\u{1f}");
    let fields = [
        Some(feed_url.to_owned()),
        entry.title.as_ref().map(|value| value.content.clone()),
        (!authors.is_empty()).then_some(authors),
        entry.summary.as_ref().map(|value| value.content.clone()),
        entry
            .content
            .as_ref()
            .and_then(|content| content.body.clone()),
        entry.published.as_ref().map(ToString::to_string),
        entry.updated.as_ref().map(ToString::to_string),
    ];
    let mut hasher = Sha256::new();
    hasher.update(b"feedloom-generated-entry-v1\0");
    for field in fields {
        let bytes = field.unwrap_or_default().into_bytes();
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    }
    let digest = hasher.finalize();
    let hex = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("auto:{hex}")
}

fn safe_http_url(value: &str) -> Option<String> {
    let safe_url = validate_feed_url(value).ok()?;
    let url = Url::parse(&safe_url).ok()?;
    match url.host()? {
        Host::Ipv4(address) if !is_public_ip(IpAddr::V4(address)) => None,
        Host::Ipv6(address) if !is_public_ip(IpAddr::V6(address)) => None,
        _ => Some(safe_url),
    }
}

fn sanitize_feed_html(html: &str) -> String {
    let mut builder = HtmlBuilder::default();
    builder.rm_tags(
        [
            "picture", "source", "iframe", "video", "audio", "object", "embed", "form", "input",
            "button", "style",
        ]
        .iter(),
    );
    builder.add_tag_attributes("img", ["src", "alt", "title", "width", "height"]);
    builder.clean(html).to_string()
}

fn clean_feed_summary(value: &str) -> String {
    let decoded = html_escape::decode_html_entities(value);
    let stripped = HtmlBuilder::new()
        .tags(std::collections::HashSet::new())
        .clean(decoded.as_ref())
        .to_string();
    let decoded = html_escape::decode_html_entities(&stripped);
    decoded
        .as_ref()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn plain_text_html(text: &str) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    escaped
        .split("\n\n")
        .map(|paragraph| format!("<p>{}</p>", paragraph.replace('\n', "<br>")))
        .collect::<Vec<_>>()
        .join("\n")
}

async fn upsert_feed(
    pool: &DbPool,
    url: &str,
    folder: &str,
    user_id: i64,
    parsed: ParsedFeed,
    poll_minutes: u64,
) -> Result<String, sqlx::Error> {
    let fetched_at = now();
    let poll_seconds = poll_minutes.min((i64::MAX / 60) as u64).saturating_mul(60) as i64;
    let mut tx = pool.begin().await?;
    db_execute!(&mut tx, "INSERT INTO feeds (id, url, title, site_url, etag, last_modified, fetched_at, last_attempted_at, next_attempt_at, last_error) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NULL) \
         ON CONFLICT(url) DO UPDATE SET title = excluded.title, site_url = excluded.site_url, etag = excluded.etag, last_modified = excluded.last_modified, fetched_at = excluded.fetched_at, last_attempted_at = excluded.last_attempted_at, next_attempt_at = excluded.next_attempt_at, last_error = NULL", Uuid::new_v4().to_string(), url, &parsed.title, &parsed.site_url, &parsed.etag, &parsed.last_modified, fetched_at, fetched_at, fetched_at.saturating_add(poll_seconds))?;
    let feed_id: String = db_fetch_scalar!(&mut tx, _, "SELECT id FROM feeds WHERE url = $1", url)?;
    db_execute!(&mut tx, "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT(user_id, feed_id) DO UPDATE SET folder = excluded.folder", Uuid::new_v4().to_string(), user_id, &feed_id, folder, now())?;
    db_execute!(&mut tx, "INSERT INTO subscription_folders (user_id, feed_id, folder, created_at) VALUES ($1, $2, $3, $4) ON CONFLICT (user_id, feed_id, folder) DO NOTHING", user_id, &feed_id, folder, now())?;
    persist_entries_in_connection(&mut tx, &feed_id, parsed.entries).await?;
    tx.commit().await?;
    Ok(feed_id)
}

async fn persist_entries(
    pool: &DbPool,
    feed_id: &str,
    entries: Vec<ParsedEntry>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    persist_entries_in_connection(&mut tx, feed_id, entries).await?;
    tx.commit().await
}

async fn persist_entries_in_connection(
    tx: &mut DbTx<'_>,
    feed_id: &str,
    entries: Vec<ParsedEntry>,
) -> Result<(), sqlx::Error> {
    for entry in entries {
        migrate_legacy_generated_guid(tx, feed_id, &entry).await?;
        db_execute!(&mut *tx, "INSERT INTO entries (id, feed_id, guid, url, title, author, summary, content_html, media_url, media_type, published_at, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             ON CONFLICT(feed_id, guid) DO UPDATE SET url = excluded.url, title = excluded.title, author = excluded.author, summary = excluded.summary, content_html = excluded.content_html, media_url = excluded.media_url, media_type = excluded.media_type, published_at = excluded.published_at", Uuid::new_v4().to_string(), feed_id, entry.guid, entry.url, entry.title, entry.author, entry.summary, entry.content_html, entry.media_url, entry.media_type, entry.published_at, now())?;
    }
    db_execute!(&mut *tx, "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) \
         SELECT p.user_id, e.id, p.is_read, p.is_saved, p.updated_at FROM pending_entry_states p \
         JOIN feeds f ON f.url = p.feed_url JOIN entries e ON e.feed_id = f.id AND e.guid = p.guid \
         JOIN subscriptions s ON s.user_id = p.user_id AND s.feed_id = f.id WHERE f.id = $1 \
         ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = excluded.is_read, is_saved = excluded.is_saved, updated_at = excluded.updated_at", feed_id)?;
    db_execute!(&mut *tx, "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) \
         SELECT sa.user_id, e.id, sa.is_read, TRUE, sa.saved_at FROM saved_articles sa \
         JOIN feeds f ON f.url = sa.feed_url JOIN entries e ON e.feed_id = f.id AND e.guid = sa.guid \
         JOIN subscriptions s ON s.user_id = sa.user_id AND s.feed_id = f.id WHERE f.id = $1 \
         ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = excluded.is_read, is_saved = TRUE, updated_at = excluded.updated_at", feed_id)?;
    db_execute!(&mut *tx, "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) \
         SELECT m.user_id, e.id, TRUE, FALSE, m.updated_at FROM retention_read_markers m \
         JOIN feeds f ON f.url = m.feed_url JOIN entries e ON e.feed_id = f.id AND e.guid = m.guid \
         JOIN subscriptions s ON s.user_id = m.user_id AND s.feed_id = f.id WHERE f.id = $1 \
         ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = TRUE, updated_at = excluded.updated_at \
         WHERE entry_states.updated_at <= excluded.updated_at", feed_id)?;
    db_execute!(&mut *tx, "DELETE FROM pending_entry_states WHERE feed_url = (SELECT url FROM feeds WHERE id = $1) AND EXISTS ( \
            SELECT 1 FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
            WHERE e.feed_id = $2 AND e.guid = pending_entry_states.guid AND s.user_id = pending_entry_states.user_id)", feed_id, feed_id)?;

    db_execute!(&mut *tx, "DELETE FROM retention_read_markers WHERE feed_url = (SELECT url FROM feeds WHERE id = $1) AND EXISTS ( \
            SELECT 1 FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id \
            WHERE e.feed_id = $2 AND e.guid = retention_read_markers.guid AND s.user_id = retention_read_markers.user_id)", feed_id, feed_id)?;

    db_execute!(&mut *tx, "INSERT INTO saved_articles (user_id, entry_id, feed_id, feed_url, feed_title, folder, guid, url, title, author, summary, content_html, full_text_html, published_at, is_read, saved_at) \
         SELECT es.user_id, e.id, e.feed_id, f.url, f.title, s.folder, e.guid, e.url, e.title, e.author, e.summary, e.content_html, ax.content_html, e.published_at, es.is_read, es.updated_at \
         FROM entry_states es JOIN entries e ON e.id = es.entry_id JOIN feeds f ON f.id = e.feed_id \
         JOIN subscriptions s ON s.user_id = es.user_id AND s.feed_id = e.feed_id \
         LEFT JOIN article_extractions ax ON ax.entry_id = e.id WHERE e.feed_id = $1 AND es.is_saved = TRUE \
         ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET entry_id = excluded.entry_id, feed_id = excluded.feed_id, feed_title = excluded.feed_title, folder = excluded.folder, url = excluded.url, title = excluded.title, author = excluded.author, summary = excluded.summary, content_html = excluded.content_html, full_text_html = excluded.full_text_html, published_at = excluded.published_at, is_read = excluded.is_read, saved_at = excluded.saved_at", feed_id)?;

    auto_save_entries_to_boards(tx, feed_id).await?;
    Ok(())
}

#[derive(FromRow)]
struct AutoBoardRuleRow {
    user_id: i64,
    folder: String,
    scope_type: String,
    scope_value: Option<String>,
    match_field: String,
    pattern: String,
    target_board_id: String,
    expires_at: Option<i64>,
}

async fn auto_save_entries_to_boards(
    tx: &mut DbTx<'_>,
    feed_id: &str,
) -> Result<(), sqlx::Error> {
    let ts = now();
    let rules = db_fetch_all!(
        &mut *tx,
        AutoBoardRuleRow,
        "SELECT r.user_id, s.folder, r.scope_type, r.scope_value, r.match_field, r.pattern, r.target_board_id, r.expires_at \
         FROM filter_rules r \
         JOIN subscriptions s ON s.user_id = r.user_id AND s.feed_id = $1 \
         WHERE r.target_board_id IS NOT NULL AND (r.expires_at IS NULL OR r.expires_at > $2)",
        feed_id,
        ts
    )?;
    if rules.is_empty() {
        return Ok(());
    }
    let entries = db_fetch_all!(
        &mut *tx,
        EntryDto,
        "SELECT e.id, e.feed_id, f.title AS feed_title, e.title, e.url, e.author, e.summary, \
         e.content_html, NULL AS full_text_html, e.media_url, e.media_type, e.published_at, \
         FALSE AS is_read, FALSE AS is_saved \
         FROM entries e JOIN feeds f ON f.id = e.feed_id WHERE e.feed_id = $1",
        feed_id
    )?;
    for rule_row in rules {
        if rule_row.scope_type == "feed" && rule_row.scope_value.as_deref() != Some(feed_id) {
            continue;
        }
        if rule_row.scope_type == "folder"
            && rule_row.scope_value.as_deref() != Some(rule_row.folder.as_str())
        {
            continue;
        }
        let rule = FilterRuleDto {
            id: String::new(),
            scope_type: rule_row.scope_type,
            scope_value: rule_row.scope_value,
            match_field: rule_row.match_field,
            pattern: rule_row.pattern,
            action: "priority".to_owned(),
            target_board_id: Some(rule_row.target_board_id.clone()),
            expires_at: rule_row.expires_at,
            created_at: ts,
        };
        for entry in &entries {
            if entry_matches_rule(entry, &rule) {
                db_execute!(
                    &mut *tx,
                    "INSERT INTO board_entries (board_id, user_id, entry_id, note, highlights_json, added_at) \
                     VALUES ($1, $2, $3, NULL, NULL, $4) \
                     ON CONFLICT (board_id, entry_id) DO NOTHING",
                    &rule_row.target_board_id,
                    rule_row.user_id,
                    &entry.id,
                    ts
                )?;
                db_execute!(
                    &mut *tx,
                    "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) \
                     VALUES ($1, $2, FALSE, TRUE, $3) \
                     ON CONFLICT (user_id, entry_id) DO UPDATE SET is_saved = TRUE, updated_at = excluded.updated_at",
                    rule_row.user_id,
                    &entry.id,
                    ts
                )?;
            }
        }
    }
    Ok(())
}

async fn migrate_legacy_generated_guid(
    tx: &mut DbTx<'_>,
    feed_id: &str,
    entry: &ParsedEntry,
) -> Result<(), sqlx::Error> {
    if !entry.guid.starts_with("auto:") || entry.url.is_some() {
        return Ok(());
    }
    let existing_stable: i64 =
        db_fetch_scalar!(&mut *tx, _, "SELECT COUNT(*) FROM entries WHERE feed_id = $1 AND guid = $2", feed_id, &entry.guid)?;
    if existing_stable > 0 {
        return Ok(());
    }
    let candidates: Vec<(String, String)> = db_fetch_all!(&mut *tx, _, "SELECT id, guid FROM entries WHERE feed_id = $1 AND guid != $2 AND url IS NULL \
         AND title = $3 AND author IS $4 AND summary IS $5 AND content_html IS $6 AND published_at IS $7 \
         ORDER BY created_at, id", feed_id, &entry.guid, &entry.title, entry.author.as_deref(), entry.summary.as_deref(), entry.content_html.as_deref(), entry.published_at.as_deref())?;
    let Some((old_entry_id, old_guid)) = candidates.into_iter().find(|(_, guid)| {
        Uuid::parse_str(guid)
            .map(|uuid| uuid.get_version_num() == 4)
            .unwrap_or(false)
    }) else {
        return Ok(());
    };

    let snapshots: Vec<(i64, String, i64, i64)> = db_fetch_all!(&mut *tx, _, "SELECT user_id, feed_url, is_read, saved_at FROM saved_articles WHERE entry_id = $1 AND guid = $2", &old_entry_id, &old_guid)?;
    for (user_id, feed_url, is_read, saved_at) in snapshots {
        let target_exists: i64 = db_fetch_scalar!(&mut *tx, _, "SELECT COUNT(*) FROM saved_articles WHERE user_id = $1 AND feed_url = $2 AND guid = $3", user_id, &feed_url, &entry.guid)?;
        if target_exists > 0 {
            db_execute!(&mut *tx, "UPDATE saved_articles SET is_read = MAX(is_read, $1), saved_at = MIN(saved_at, $2) \
                 WHERE user_id = $3 AND feed_url = $4 AND guid = $5", is_read, saved_at, user_id, &feed_url, &entry.guid)?;
            db_execute!(&mut *tx, "DELETE FROM saved_articles WHERE user_id = $1 AND feed_url = $2 AND guid = $3", user_id, &feed_url, &old_guid)?;
        } else {
            db_execute!(&mut *tx, "UPDATE saved_articles SET guid = $1 WHERE user_id = $2 AND feed_url = $3 AND guid = $4", &entry.guid, user_id, &feed_url, &old_guid)?;
        }
    }
    db_execute!(&mut *tx, "INSERT INTO pending_entry_states (user_id, feed_url, guid, is_read, is_saved, updated_at) \
         SELECT p.user_id, p.feed_url, $1, p.is_read, p.is_saved, p.updated_at \
         FROM pending_entry_states p WHERE p.feed_url = (SELECT url FROM feeds WHERE id = $2) AND p.guid = $3 \
         ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET \
             is_read = CASE WHEN excluded.updated_at >= pending_entry_states.updated_at THEN excluded.is_read ELSE pending_entry_states.is_read END, \
             is_saved = CASE WHEN excluded.updated_at >= pending_entry_states.updated_at THEN excluded.is_saved ELSE pending_entry_states.is_saved END, \
             updated_at = MAX(pending_entry_states.updated_at, excluded.updated_at)", &entry.guid, feed_id, &old_guid)?;
    db_execute!(&mut *tx, "DELETE FROM pending_entry_states WHERE feed_url = (SELECT url FROM feeds WHERE id = $1) AND guid = $2", feed_id, &old_guid)?;
    db_execute!(&mut *tx, "UPDATE entries SET guid = $1 WHERE id = $2 AND guid = $3", &entry.guid, old_entry_id, old_guid)?;
    Ok(())
}

async fn poll_loop(state: AppState) {
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let feeds = db_fetch_all!(&state.pool, FeedForPoll, "SELECT id, url, etag, last_modified, consecutive_failures FROM feeds \
             WHERE next_attempt_at IS NULL OR next_attempt_at <= $1 \
             ORDER BY COALESCE(next_attempt_at, 0), id", now());
        let Ok(feeds) = feeds else {
            tracing::warn!("Could not load feeds for scheduled refresh");
            continue;
        };
        for batch in feeds.chunks(POLL_CONCURRENCY) {
            let mut workers = tokio::task::JoinSet::new();
            for feed in batch.iter().cloned() {
                let pool = state.pool.clone();
                let http = state.http.clone();
                let default_poll_minutes = state.poll_minutes;
                workers.spawn(async move {
                    let poll_minutes =
                        effective_feed_poll_minutes(&pool, &feed.id, default_poll_minutes)
                            .await
                            .unwrap_or(default_poll_minutes);
                    if refresh_feed_content(&pool, &http, &feed, poll_minutes)
                        .await
                        .is_err()
                    {
                        tracing::warn!("A feed refresh failed");
                    }
                });
            }
            while let Some(result) = workers.join_next().await {
                if result.is_err() {
                    tracing::warn!("A feed refresh task failed");
                }
            }
        }
    }
}

async fn retention_loop(pool: DbPool) {
    let mut interval = tokio::time::interval(Duration::from_secs(24 * 60 * 60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match prune_expired_articles(&pool).await {
            Ok(deleted) if deleted > 0 => tracing::info!(deleted, "Expired read articles removed"),
            Ok(_) => {}
            Err(_) => tracing::warn!("Could not apply article retention"),
        }
    }
}

async fn acquire_refresh_lease_at(
    pool: &DbPool,
    feed_id: &str,
    token: &str,
    lease_until: i64,
    at: i64,
) -> Result<bool, sqlx::Error> {
    let result = db_execute!(pool, "UPDATE feeds SET refresh_lease_token = $1, refresh_lease_until = $2 \
         WHERE id = $3 AND (refresh_lease_token IS NULL OR refresh_lease_until IS NULL OR refresh_lease_until <= $4)", token, lease_until, feed_id, at)?;
    Ok(result == 1)
}

async fn release_refresh_lease(
    pool: &DbPool,
    feed_id: &str,
    token: &str,
) -> Result<(), sqlx::Error> {
    db_execute!(pool, "UPDATE feeds SET refresh_lease_token = NULL, refresh_lease_until = NULL \
         WHERE id = $1 AND refresh_lease_token = $2", feed_id, token)?;
    Ok(())
}

async fn prune_expired_articles(pool: &DbPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let deleted = match &mut tx {
        DbTx::Sqlite(tx_inner) => {
            sqlx::query(
                "INSERT INTO retention_read_markers (user_id, feed_url, guid, updated_at) \
                 SELECT es.user_id, f.url, e.guid, es.updated_at FROM entries e \
                 JOIN feeds f ON f.id = e.feed_id JOIN entry_states es ON es.entry_id = e.id \
                 WHERE es.is_read = TRUE AND e.published_at IS NOT NULL AND datetime(e.published_at) IS NOT NULL \
                 AND EXISTS (SELECT 1 FROM subscriptions s WHERE s.feed_id = e.feed_id) \
                 AND NOT EXISTS (SELECT 1 FROM subscriptions s \
                     LEFT JOIN user_preferences p ON p.user_id = s.user_id \
                     LEFT JOIN entry_states state ON state.user_id = s.user_id AND state.entry_id = e.id \
                     WHERE s.feed_id = e.feed_id AND ( \
                         COALESCE(p.article_retention_days, 0) = 0 \
                         OR datetime(e.published_at) >= datetime('now', printf('-%d days', p.article_retention_days)) \
                         OR COALESCE(state.is_read, FALSE) = FALSE \
                         OR COALESCE(state.is_saved, FALSE) = TRUE)) \
                 ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET updated_at = MAX(updated_at, excluded.updated_at)",
            )
            .execute(&mut **tx_inner)
            .await?;
            sqlx::query(
                "DELETE FROM entries WHERE published_at IS NOT NULL AND datetime(published_at) IS NOT NULL \
                 AND EXISTS (SELECT 1 FROM subscriptions s WHERE s.feed_id = entries.feed_id) \
                 AND NOT EXISTS (SELECT 1 FROM subscriptions s \
                     LEFT JOIN user_preferences p ON p.user_id = s.user_id \
                     LEFT JOIN entry_states es ON es.user_id = s.user_id AND es.entry_id = entries.id \
                     WHERE s.feed_id = entries.feed_id AND ( \
                         COALESCE(p.article_retention_days, 0) = 0 \
                         OR datetime(entries.published_at) >= datetime('now', printf('-%d days', p.article_retention_days)) \
                         OR COALESCE(es.is_read, FALSE) = FALSE \
                         OR COALESCE(es.is_saved, FALSE) = TRUE))",
            )
            .execute(&mut **tx_inner)
            .await?
            .rows_affected()
        }
        DbTx::Postgres(tx_inner) => {
            sqlx::query(
                "INSERT INTO retention_read_markers (user_id, feed_url, guid, updated_at) \
                 SELECT es.user_id, f.url, e.guid, es.updated_at FROM entries e \
                 JOIN feeds f ON f.id = e.feed_id JOIN entry_states es ON es.entry_id = e.id \
                 WHERE es.is_read = TRUE AND feedloom_parse_timestamptz(e.published_at) IS NOT NULL \
                 AND EXISTS (SELECT 1 FROM subscriptions s WHERE s.feed_id = e.feed_id) \
                 AND NOT EXISTS (SELECT 1 FROM subscriptions s \
                     LEFT JOIN user_preferences p ON p.user_id = s.user_id \
                     LEFT JOIN entry_states state ON state.user_id = s.user_id AND state.entry_id = e.id \
                     WHERE s.feed_id = e.feed_id AND ( \
                         COALESCE(p.article_retention_days, 0) = 0 \
                         OR feedloom_parse_timestamptz(e.published_at) >= NOW() - make_interval(days => p.article_retention_days::int) \
                         OR COALESCE(state.is_read, FALSE) = FALSE \
                         OR COALESCE(state.is_saved, FALSE) = TRUE)) \
                 ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET updated_at = GREATEST(retention_read_markers.updated_at, excluded.updated_at)",
            )
            .execute(&mut **tx_inner)
            .await?;
            sqlx::query(
                "DELETE FROM entries WHERE feedloom_parse_timestamptz(published_at) IS NOT NULL \
                 AND EXISTS (SELECT 1 FROM subscriptions s WHERE s.feed_id = entries.feed_id) \
                 AND NOT EXISTS (SELECT 1 FROM subscriptions s \
                     LEFT JOIN user_preferences p ON p.user_id = s.user_id \
                     LEFT JOIN entry_states es ON es.user_id = s.user_id AND es.entry_id = entries.id \
                     WHERE s.feed_id = entries.feed_id AND ( \
                         COALESCE(p.article_retention_days, 0) = 0 \
                         OR feedloom_parse_timestamptz(entries.published_at) >= NOW() - make_interval(days => p.article_retention_days::int) \
                         OR COALESCE(es.is_read, FALSE) = FALSE \
                         OR COALESCE(es.is_saved, FALSE) = TRUE))",
            )
            .execute(&mut **tx_inner)
            .await?
            .rows_affected()
        }
    };
    tx.commit().await?;
    Ok(deleted)
}

async fn refresh_feed_content(
    pool: &DbPool,
    http: &reqwest::Client,
    feed: &FeedForPoll,
    poll_minutes: u64,
) -> Result<bool, String> {
    let lease_token = Uuid::new_v4().to_string();
    let attempted_at = now();
    let lease_until = attempted_at.saturating_add(REFRESH_LEASE_SECONDS);
    let acquired =
        acquire_refresh_lease_at(pool, &feed.id, &lease_token, lease_until, attempted_at)
            .await
            .map_err(|_| "The feed refresh lease could not be acquired.".to_owned())?;
    if !acquired {
        return Ok(false);
    }
    let poll_seconds = poll_minutes.min((i64::MAX / 60) as u64).saturating_mul(60) as i64;
    let next_attempt_at = attempted_at.saturating_add(poll_seconds);
    let started = db_execute!(pool, "UPDATE feeds SET last_attempted_at = $1, next_attempt_at = $2 \
         WHERE id = $3 AND refresh_lease_token = $4", attempted_at, next_attempt_at, &feed.id, &lease_token);
    match started {
        Ok(result) if result == 1 => {}
        _ => {
            let _ = release_refresh_lease(pool, &feed.id, &lease_token).await;
            return Err("The feed status could not be saved.".to_owned());
        }
    }

    let result: Result<(), FetchError> = match fetch_feed(
        http,
        &feed.url,
        feed.etag.as_deref(),
        feed.last_modified.as_deref(),
    )
    .await
    {
        Ok(FetchBody::NotModified) => {
            db_execute!(pool, "UPDATE feeds SET fetched_at = $1, last_error = NULL, consecutive_failures = 0, next_attempt_at = $2 WHERE id = $3 AND refresh_lease_token = $4", attempted_at, next_attempt_at, &feed.id, &lease_token)
                .and_then(|result| {
                    if result == 1 {
                        Ok(())
                    } else {
                        Err(sqlx::Error::RowNotFound)
                    }
                })
                .map_err(|_| FetchError::new("The feed could not be updated."))
        }
        Ok(FetchBody::Body(bytes, etag, last_modified, final_url)) => {
            let final_url = final_url.to_string();
            match parse_feed_with_base_uri(&bytes, etag, last_modified, &feed.url, &final_url) {
                Ok(parsed) => {
                    update_feed(
                        pool,
                        &feed.id,
                        &lease_token,
                        parsed,
                        attempted_at,
                        next_attempt_at,
                    )
                    .await
                        .map_err(FetchError::from)
                }
                Err(_) => Err(FetchError::new(
                    "Invalid or unsupported feed format (expected RSS, Atom, or JSON Feed).",
                )),
            }
        }
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        tracing::warn!(feed_id = %feed.id, reason = %error.message, "Feed refresh failed");
        let local_delay = retry_delay_seconds(&feed.id, feed.consecutive_failures, poll_minutes);
        let retry_at = retry_at(attempted_at, local_delay, error.retry_after_seconds);
        let _ = db_execute!(pool, "UPDATE feeds SET last_error = $1, consecutive_failures = consecutive_failures + 1, next_attempt_at = $2 WHERE id = $3 AND refresh_lease_token = $4", &error.message, retry_at, &feed.id, &lease_token);
        let _ = release_refresh_lease(pool, &feed.id, &lease_token).await;
        return Err(error.message);
    }
    release_refresh_lease(pool, &feed.id, &lease_token)
        .await
        .map_err(|_| "The feed refresh lease could not be released.".to_owned())?;
    Ok(true)
}

#[cfg(test)]
mod tests;

async fn update_feed(
    pool: &DbPool,
    feed_id: &str,
    lease_token: &str,
    parsed: ParsedFeed,
    attempted_at: i64,
    next_attempt_at: i64,
) -> Result<(), &'static str> {
    let mut tx = pool.begin().await.map_err(|err| {
        tracing::warn!(feed_id = %feed_id, error = %err, "Failed to update feed in database");
        "The feed could not be updated."
    })?;
    let updated = db_execute!(&mut tx, "UPDATE feeds SET title = $1, site_url = $2, etag = $3, last_modified = $4, fetched_at = $5, last_attempted_at = $6, next_attempt_at = $7, last_error = NULL, consecutive_failures = 0 WHERE id = $8 AND refresh_lease_token = $9", parsed.title, parsed.site_url, parsed.etag, parsed.last_modified, attempted_at, attempted_at, next_attempt_at, feed_id, lease_token)
        .map_err(|err| {
            tracing::warn!(feed_id = %feed_id, error = %err, "Failed to update feed in database");
            "The feed could not be updated."
        })?;
    if updated != 1 {
        return Err("The feed refresh lease expired.");
    }
    persist_entries_in_connection(&mut tx, feed_id, parsed.entries)
        .await
        .map_err(|err| {
            tracing::warn!(feed_id = %feed_id, error = %err, "Failed to update feed in database");
            "The feed could not be updated."
        })?;
    tx.commit().await.map_err(|err| {
        tracing::warn!(feed_id = %feed_id, error = %err, "Failed to update feed in database");
        "The feed could not be updated."
    })
}

async fn list_boards(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<BoardDto>>, ApiError> {
    let user = require_user(&state, &headers).await?;
    let boards = db_fetch_all!(
        &state.pool,
        BoardDto,
        "SELECT b.id, b.name, b.created_at, COUNT(be.entry_id) AS entry_count, b.feed_token \
         FROM boards b LEFT JOIN board_entries be ON be.board_id = b.id AND be.user_id = b.user_id \
         WHERE b.user_id = $1 GROUP BY b.id, b.name, b.created_at, b.feed_token ORDER BY b.name",
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    Ok(Json(boards))
}

async fn create_board(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateBoardInput>,
) -> Result<Json<BoardDto>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let name = input.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Board name must be between 1 and 80 characters.",
        ));
    }
    let id = Uuid::new_v4().to_string();
    let created_at = now();
    db_execute!(
        &state.pool,
        "INSERT INTO boards (id, user_id, name, created_at) VALUES ($1, $2, $3, $4)",
        &id,
        user.id,
        name,
        created_at
    )
    .map_err(|_| ApiError::new(StatusCode::CONFLICT, "A board with that name already exists."))?;
    Ok(Json(BoardDto {
        id,
        name: name.to_owned(),
        created_at,
        entry_count: 0,
        feed_token: None,
    }))
}

async fn create_board_feed_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(board_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let updated = db_execute!(
        &state.pool,
        "UPDATE boards SET feed_token = $1 WHERE id = $2 AND user_id = $3",
        &token,
        &board_id,
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    if updated == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Board not found."));
    }
    let feed_url = format!("{}/api/boards/feed/{token}.xml", state.public_origin);
    Ok(Json(serde_json::json!({
        "feed_token": token,
        "feed_url": feed_url,
    })))
}

async fn revoke_board_feed_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(board_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let updated = db_execute!(
        &state.pool,
        "UPDATE boards SET feed_token = NULL WHERE id = $1 AND user_id = $2",
        &board_id,
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    if updated == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Board not found."));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(FromRow)]
struct BoardFeedMetaRow {
    id: String,
    user_id: i64,
    name: String,
}

#[derive(FromRow)]
struct BoardFeedItemRow {
    entry_id: String,
    title: String,
    feed_title: String,
    url: Option<String>,
    author: Option<String>,
    summary: Option<String>,
    published_at: Option<String>,
    note: Option<String>,
    highlights_json: Option<String>,
    added_at: i64,
}

async fn serve_board_atom_feed(
    State(state): State<AppState>,
    Path(raw_token): Path<String>,
) -> Result<Response, ApiError> {
    let token = raw_token.strip_suffix(".xml").unwrap_or(&raw_token);
    if token.is_empty() || token.len() > 128 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Feed not found."));
    }
    let board = db_fetch_optional!(
        &state.pool,
        BoardFeedMetaRow,
        "SELECT id, user_id, name FROM boards WHERE feed_token = $1",
        token
    )
    .map_err(|_| ApiError::internal())?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Feed not found."))?;
    let items = db_fetch_all!(
        &state.pool,
        BoardFeedItemRow,
        "SELECT be.entry_id, e.title, f.title AS feed_title, e.url, e.author, e.summary, \
         e.published_at, be.note, be.highlights_json, be.added_at \
         FROM board_entries be \
         JOIN entries e ON e.id = be.entry_id \
         JOIN feeds f ON f.id = e.feed_id \
         WHERE be.board_id = $1 AND be.user_id = $2 \
         ORDER BY be.added_at DESC LIMIT 50",
        &board.id,
        board.user_id
    )
    .map_err(|_| ApiError::internal())?;
    let updated_iso = items
        .first()
        .and_then(|item| chrono::DateTime::from_timestamp(item.added_at, 0))
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339();
    let self_url = format!("{}/api/boards/feed/{token}.xml", state.public_origin);
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <feed xmlns=\"http://www.w3.org/2005/Atom\">\n\
           <id>urn:feedloom:board:{}</id>\n\
           <title>{}</title>\n\
           <updated>{}</updated>\n\
           <link rel=\"self\" type=\"application/atom+xml\" href=\"{}\"/>\n",
        html_escape::encode_text(&board.id),
        html_escape::encode_text(&board.name),
        html_escape::encode_text(&updated_iso),
        html_escape::encode_text(&self_url),
    );
    for item in items {
        let item_updated = item
            .published_at
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| chrono::DateTime::from_timestamp(item.added_at, 0).map(|d| d.to_rfc3339()))
            .unwrap_or_else(|| updated_iso.clone());
        let mut summary_parts = Vec::new();
        if let Some(note) = item.note.as_deref().filter(|s| !s.trim().is_empty()) {
            summary_parts.push(format!("Note: {note}"));
        }
        if let Some(highlights) = item
            .highlights_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
            .filter(|h| !h.is_empty())
        {
            summary_parts.push(format!("Highlights:\n{}", highlights.join("\n")));
        }
        if let Some(summary) = item.summary.as_deref().filter(|s| !s.trim().is_empty()) {
            summary_parts.push(summary.to_owned());
        }
        let summary_text = summary_parts.join("\n\n");
        xml.push_str(&format!(
            "  <entry>\n\
                 <id>urn:feedloom:entry:{}</id>\n\
                 <title>{}</title>\n\
                 <updated>{}</updated>\n",
            html_escape::encode_text(&item.entry_id),
            html_escape::encode_text(&item.title),
            html_escape::encode_text(&item_updated),
        ));
        if let Some(url) = item.url.as_deref().filter(|s| !s.is_empty()) {
            xml.push_str(&format!(
                "    <link rel=\"alternate\" href=\"{}\"/>\n",
                html_escape::encode_text(url)
            ));
        }
        let author = item.author.as_deref().unwrap_or(&item.feed_title);
        xml.push_str(&format!(
            "    <author><name>{}</name></author>\n",
            html_escape::encode_text(author)
        ));
        if !summary_text.is_empty() {
            xml.push_str(&format!(
                "    <summary type=\"text\">{}</summary>\n",
                html_escape::encode_text(&summary_text)
            ));
        }
        xml.push_str("  </entry>\n");
    }
    xml.push_str("</feed>\n");
    Ok((
        [(header::CONTENT_TYPE, "application/atom+xml; charset=utf-8")],
        xml,
    )
        .into_response())
}

async fn delete_board(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(board_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let deleted = db_execute!(
        &state.pool,
        "DELETE FROM boards WHERE id = $1 AND user_id = $2",
        &board_id,
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    if deleted == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Board not found."));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(FromRow)]
struct BoardEntryMetaRow {
    entry_id: String,
    note: Option<String>,
    highlights_json: Option<String>,
    added_at: i64,
}

async fn list_board_entries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(board_id): Path<String>,
) -> Result<Json<Vec<BoardEntryDto>>, ApiError> {
    let user = require_user(&state, &headers).await?;
    let exists: bool = db_fetch_scalar!(
        &state.pool,
        _,
        "SELECT EXISTS (SELECT 1 FROM boards WHERE id = $1 AND user_id = $2)",
        &board_id,
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    if !exists {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Board not found."));
    }
    let metas = db_fetch_all!(
        &state.pool,
        BoardEntryMetaRow,
        "SELECT entry_id, note, highlights_json, added_at FROM board_entries WHERE board_id = $1 AND user_id = $2 ORDER BY added_at DESC",
        &board_id,
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    let mut results = Vec::new();
    for meta in metas {
        let entry = db_fetch_optional!(
            &state.pool,
            EntryDto,
            "SELECT e.id, e.feed_id, f.title AS feed_title, e.title, e.url, e.author, e.summary, e.content_html, ax.content_html AS full_text_html, e.media_url, e.media_type, e.published_at, COALESCE(es.is_read, FALSE) AS is_read, COALESCE(es.is_saved, FALSE) AS is_saved \
             FROM entries e JOIN feeds f ON f.id = e.feed_id \
             LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = $1 \
             LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
             WHERE e.id = $2",
            user.id,
            &meta.entry_id
        )
        .map_err(|_| ApiError::internal())?;
        if let Some(entry) = entry {
            let highlights: Vec<String> = meta
                .highlights_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            results.push(BoardEntryDto {
                entry,
                note: meta.note,
                highlights,
                added_at: meta.added_at,
            });
        }
    }
    Ok(Json(results))
}

async fn upsert_board_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((board_id, entry_id)): Path<(String, String)>,
    Json(input): Json<BoardEntryInput>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let exists: bool = db_fetch_scalar!(
        &state.pool,
        _,
        "SELECT EXISTS (SELECT 1 FROM boards WHERE id = $1 AND user_id = $2)",
        &board_id,
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    if !exists {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Board not found."));
    }
    let highlights_json = input
        .highlights
        .as_ref()
        .and_then(|h| serde_json::to_string(h).ok());
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    db_execute!(
        &state.pool,
        "INSERT INTO board_entries (board_id, user_id, entry_id, note, highlights_json, added_at) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (board_id, entry_id) DO UPDATE SET note = excluded.note, highlights_json = excluded.highlights_json, added_at = excluded.added_at",
        &board_id,
        user.id,
        &entry_id,
        note,
        highlights_json,
        now()
    )
    .map_err(|_| ApiError::internal())?;
    db_execute!(
        &state.pool,
        "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) \
         VALUES ($1, $2, FALSE, TRUE, $3) \
         ON CONFLICT (user_id, entry_id) DO UPDATE SET is_saved = TRUE, updated_at = excluded.updated_at",
        user.id,
        &entry_id,
        now()
    )
    .map_err(|_| ApiError::internal())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_board_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((board_id, entry_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    db_execute!(
        &state.pool,
        "DELETE FROM board_entries WHERE board_id = $1 AND user_id = $2 AND entry_id = $3",
        &board_id,
        user.id,
        &entry_id
    )
    .map_err(|_| ApiError::internal())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_filter_rules(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<FilterRuleDto>>, ApiError> {
    let user = require_user(&state, &headers).await?;
    let rules = db_fetch_all!(
        &state.pool,
        FilterRuleDto,
        "SELECT id, scope_type, scope_value, match_field, pattern, action, target_board_id, expires_at, created_at \
         FROM filter_rules WHERE user_id = $1 ORDER BY created_at DESC",
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    Ok(Json(rules))
}

async fn create_filter_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateFilterRuleInput>,
) -> Result<Json<FilterRuleDto>, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let pattern = input.pattern.trim();
    if pattern.is_empty() || pattern.len() > 200 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Rule pattern must be between 1 and 200 characters.",
        ));
    }
    let scope_type = input.scope_type.as_deref().unwrap_or("global");
    if !matches!(scope_type, "global" | "folder" | "feed") {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "Invalid rule scope."));
    }
    let match_field = input.match_field.as_deref().unwrap_or("title");
    if !matches!(match_field, "title" | "author" | "domain" | "any") {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "Invalid match field."));
    }
    let action = input.action.as_deref().unwrap_or("mute");
    if !matches!(action, "mute" | "priority") {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "Invalid rule action."));
    }
    let expires_at = match input.expires_in_days {
        Some(days) => {
            if !(1..=365).contains(&days) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "expires_in_days must be between 1 and 365.",
                ));
            }
            Some(now() + days * 86_400)
        }
        None => None,
    };
    let target_board_id = input
        .target_board_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(board_id) = target_board_id.as_deref() {
        let board_exists: bool = db_fetch_scalar!(
            &state.pool,
            _,
            "SELECT EXISTS (SELECT 1 FROM boards WHERE id = $1 AND user_id = $2)",
            board_id,
            user.id
        )
        .map_err(|_| ApiError::internal())?;
        if !board_exists {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Target board not found.",
            ));
        }
    }
    let id = Uuid::new_v4().to_string();
    let created_at = now();
    let scope_value = input
        .scope_value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    db_execute!(
        &state.pool,
        "INSERT INTO filter_rules (id, user_id, scope_type, scope_value, match_field, pattern, action, target_board_id, expires_at, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        &id,
        user.id,
        scope_type,
        &scope_value,
        match_field,
        pattern,
        action,
        &target_board_id,
        expires_at,
        created_at
    )
    .map_err(|_| ApiError::internal())?;
    Ok(Json(FilterRuleDto {
        id,
        scope_type: scope_type.to_owned(),
        scope_value,
        match_field: match_field.to_owned(),
        pattern: pattern.to_owned(),
        action: action.to_owned(),
        target_board_id,
        expires_at,
        created_at,
    }))
}

async fn delete_filter_rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(rule_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    check_origin(&headers, &state.public_origin)?;
    let user = require_user(&state, &headers).await?;
    let deleted = db_execute!(
        &state.pool,
        "DELETE FROM filter_rules WHERE id = $1 AND user_id = $2",
        &rule_id,
        user.id
    )
    .map_err(|_| ApiError::internal())?;
    if deleted == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Rule not found."));
    }
    Ok(StatusCode::NO_CONTENT)
}

fn pattern_matches(haystack: &str, raw_pattern: &str) -> bool {
    let trimmed = raw_pattern.trim();
    if trimmed.is_empty() {
        return false;
    }
    let hay = haystack.to_ascii_lowercase();
    let has_operators = trimmed.contains(" OR ")
        || trimmed.contains(" or ")
        || trimmed.contains(" AND ")
        || trimmed.contains(" and ")
        || trimmed.split_whitespace().any(|t| t.starts_with('-') && t.len() > 1);
    if !has_operators {
        return hay.contains(&trimmed.to_ascii_lowercase());
    }
    let mut or_clauses = Vec::new();
    let mut rest = trimmed;
    loop {
        let lower_rest = rest.to_ascii_lowercase();
        if let Some(pos) = lower_rest.find(" or ") {
            or_clauses.push(rest[..pos].trim());
            rest = &rest[pos + 4..];
        } else {
            or_clauses.push(rest.trim());
            break;
        }
    }
    or_clauses.into_iter().any(|clause| {
        if clause.is_empty() {
            return false;
        }
        let mut matched_any_positive = false;
        let mut saw_positive = false;
        for token in clause.split_whitespace() {
            if token.eq_ignore_ascii_case("and") {
                continue;
            }
            if let Some(neg) = token.strip_prefix('-').filter(|s| !s.is_empty()) {
                if hay.contains(&neg.to_ascii_lowercase()) {
                    return false;
                }
            } else {
                saw_positive = true;
                if hay.contains(&token.to_ascii_lowercase()) {
                    matched_any_positive = true;
                } else {
                    return false;
                }
            }
        }
        !saw_positive || matched_any_positive
    })
}

fn entry_matches_rule(entry: &EntryDto, rule: &FilterRuleDto) -> bool {
    if rule.expires_at.is_some_and(|exp| exp <= now()) {
        return false;
    }
    if rule.scope_type == "feed"
        && rule.scope_value.as_deref() != Some(entry.feed_id.as_str())
    {
        return false;
    }
    match rule.match_field.as_str() {
        "title" => pattern_matches(&entry.title, &rule.pattern),
        "author" => pattern_matches(entry.author.as_deref().unwrap_or_default(), &rule.pattern),
        "domain" => entry
            .url
            .as_deref()
            .and_then(|u| Url::parse(u).ok())
            .and_then(|u| u.host_str().map(str::to_owned))
            .is_some_and(|h| pattern_matches(&h, &rule.pattern)),
        _ => {
            let combined = format!(
                "{} {} {}",
                entry.title,
                entry.author.as_deref().unwrap_or_default(),
                entry.summary.as_deref().unwrap_or_default()
            );
            pattern_matches(&combined, &rule.pattern)
        }
    }
}

fn apply_rules_and_dedup(
    entries: Vec<EntryDto>,
    rules: &[FilterRuleDto],
    apply_mute: bool,
    dedup_enabled: bool,
) -> Vec<EntryDto> {
    let mut result: Vec<EntryDto> = Vec::new();
    let mut seen_keys: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for mut entry in entries {
        let mut muted = false;
        for rule in rules {
            if entry_matches_rule(&entry, rule) {
                if rule.action == "mute" && apply_mute {
                    muted = true;
                    break;
                } else if rule.action == "priority" {
                    entry.is_priority = true;
                }
            }
        }
        if muted {
            continue;
        }
        if dedup_enabled {
            let key = entry
                .url
                .as_deref()
                .and_then(|u| Url::parse(u).ok())
                .map(|u| {
                    format!(
                        "{}{}",
                        u.origin().ascii_serialization(),
                        u.path().trim_end_matches('/')
                    )
                })
                .unwrap_or_else(|| entry.title.trim().to_ascii_lowercase());
            if let Some(&idx) = seen_keys.get(&key) {
                result[idx].duplicate_count += 1;
                continue;
            }
            seen_keys.insert(key, result.len());
        }
        result.push(entry);
    }
    result
}
