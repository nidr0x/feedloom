use std::{
    env,
    error::Error,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::db::{
    self, DbPool, db_execute, db_fetch_all, db_fetch_all_scalar, db_fetch_optional,
    db_fetch_optional_scalar, db_fetch_scalar,
};
use crate::search::build_fts_query;
use ammonia::clean;
use rmcp::{
    ErrorData as McpError, RoleServer, ServiceExt,
    handler::server::wrapper::Parameters,
    schemars,
    schemars::JsonSchema,
    service::RequestContext,
    tool, tool_router,
    transport::{
        stdio,
        streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService,
            session::never::NeverSessionManager,
        },
    },
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Postgres, QueryBuilder, Sqlite};

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct McpUserId(pub i64);

#[derive(Clone)]
pub struct FeedloomMcp {
    pool: DbPool,
    fixed_user_id: Option<i64>,
}

impl FeedloomMcp {
    #[allow(dead_code)]
    pub fn new_stdio(pool: DbPool, user_id: i64) -> Self {
        Self {
            pool,
            fixed_user_id: Some(user_id),
        }
    }

    #[allow(dead_code)]
    pub fn new_http(pool: DbPool) -> Self {
        Self {
            pool,
            fixed_user_id: None,
        }
    }

    fn resolve_request_user_id(&self, ctx: &RequestContext<RoleServer>) -> Result<i64, McpError> {
        if let Some(user_id) = self.fixed_user_id {
            return Ok(user_id);
        }
        ctx.extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<McpUserId>())
            .map(|auth| auth.0)
            .ok_or_else(|| {
                McpError::internal_error("Missing authenticated MCP account context.", None)
            })
    }
}

#[derive(Serialize, FromRow)]
struct FeedSummary {
    id: String,
    title: String,
    url: String,
    folder: String,
    unread_count: i64,
}

#[derive(Serialize, FromRow)]
struct ArticleSummary {
    id: String,
    feed_id: String,
    feed_title: String,
    title: String,
    url: Option<String>,
    author: Option<String>,
    summary: Option<String>,
    published_at: Option<String>,
    is_read: bool,
    is_saved: bool,
}

#[derive(FromRow)]
struct StoredArticle {
    id: String,
    feed_title: String,
    title: String,
    url: Option<String>,
    author: Option<String>,
    summary: Option<String>,
    content_html: Option<String>,
    published_at: Option<String>,
    is_read: bool,
    is_saved: bool,
}

#[derive(Serialize)]
struct ArticleDetail {
    id: String,
    feed_title: String,
    title: String,
    url: Option<String>,
    author: Option<String>,
    summary: Option<String>,
    content_text: Option<String>,
    published_at: Option<String>,
    is_read: bool,
    is_saved: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct DeleteFeedInput {
    #[schemars(description = "Feed ID returned by list_feeds.")]
    feed_id: String,
}

#[derive(Debug, Serialize, FromRow)]
struct BoardSummary {
    id: String,
    name: String,
    created_at: i64,
    entry_count: i64,
}

#[derive(Debug, Serialize, FromRow)]
struct BoardEntryMeta {
    entry_id: String,
    title: String,
    feed_title: String,
    url: Option<String>,
    note: Option<String>,
    highlights_json: Option<String>,
    added_at: i64,
}

#[derive(Debug, Serialize, FromRow)]
struct FilterRuleSummary {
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

#[derive(Debug, Deserialize, JsonSchema)]
struct ListBoardEntriesInput {
    #[schemars(description = "Board ID returned by list_boards.")]
    board_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SaveToBoardInput {
    #[schemars(description = "Board ID returned by list_boards.")]
    board_id: String,
    #[schemars(description = "Article entry ID returned by list_articles.")]
    entry_id: String,
    #[schemars(description = "Optional note for this board entry.")]
    note: Option<String>,
    #[schemars(description = "Optional list of highlighted text snippets.")]
    highlights: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CreateFilterRuleInput {
    #[schemars(description = "Scope: global, folder, or feed. Defaults to global.")]
    scope_type: Option<String>,
    #[schemars(description = "Folder name or feed ID when scope_type is folder or feed.")]
    scope_value: Option<String>,
    #[schemars(description = "Field to match: title, author, domain, or any. Defaults to title.")]
    match_field: Option<String>,
    #[schemars(description = "Text pattern to match (supports AND, OR, and -exclude).")]
    pattern: String,
    #[schemars(description = "Action: mute or priority. Defaults to mute.")]
    action: Option<String>,
    #[schemars(description = "Optional board ID to auto-save matching entries on ingestion.")]
    target_board_id: Option<String>,
    #[schemars(description = "Optional expiration in days (1 to 365).")]
    expires_in_days: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct DeleteFilterRuleInput {
    #[schemars(description = "Filter rule ID returned by list_filter_rules.")]
    rule_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListArticlesInput {
    #[schemars(
        description = "Optional full-text search across titles, authors, summaries and article text."
    )]
    query: Option<String>,
    #[schemars(description = "Optional feed ID to restrict the result.")]
    feed_id: Option<String>,
    #[schemars(
        description = "Optional folder name to aggregate articles across its subscribed feeds."
    )]
    folder: Option<String>,
    #[schemars(description = "unread, read, saved or all. Defaults to unread.")]
    state: Option<String>,
    #[schemars(description = "newest or oldest by publication time. Defaults to newest.")]
    sort: Option<String>,
    #[schemars(description = "Only include articles published after this RFC 3339 timestamp.")]
    after: Option<String>,
    #[schemars(description = "Maximum number of results from 1 to 100. Defaults to 20.")]
    limit: Option<i64>,
    #[schemars(description = "Number of matching articles to skip for pagination. Defaults to 0.")]
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GetArticleInput {
    #[schemars(description = "ID returned by list_articles.")]
    entry_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SetReadInput {
    entry_id: String,
    is_read: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SetSavedInput {
    entry_id: String,
    is_saved: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UpdateFeedInput {
    #[schemars(description = "Feed ID returned by list_feeds.")]
    feed_id: String,
    #[schemars(description = "New feed URL (must start with http:// or https://).")]
    url: Option<String>,
    #[schemars(description = "Optional new feed title.")]
    title: Option<String>,
    #[schemars(description = "Optional new folder name for this subscription.")]
    folder: Option<String>,
}

#[tool_router(server_handler)]
impl FeedloomMcp {
    #[tool(description = "List the RSS feeds subscribed by this account and their unread counts.")]
    async fn list_feeds(&self, ctx: RequestContext<RoleServer>) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.list_feeds_for_user(user_id).await
    }

    #[tool(
        description = "List this account's articles with state (unread, read, saved or all), publication sort (newest or oldest), date and pagination filters; search titles, summaries and article bodies, including saved snapshots."
    )]
    async fn list_articles(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<ListArticlesInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.list_articles_for_user(user_id, input).await
    }

    #[tool(
        description = "Get an article's text and reading state by its ID. HTML is converted to text; external image URLs are not returned."
    )]
    async fn get_article(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<GetArticleInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.get_article_for_user(user_id, input).await
    }

    #[tool(description = "Mark one of this account's subscribed articles as read or unread.")]
    async fn set_article_read(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<SetReadInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.set_article_read_for_user(user_id, input).await
    }

    #[tool(description = "Save or unsave one of this account's subscribed articles.")]
    async fn set_article_saved(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<SetSavedInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.set_article_saved_for_user(user_id, input).await
    }

    #[tool(
        description = "Update a subscribed feed's URL, title, or folder for this account."
    )]
    async fn update_feed(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<UpdateFeedInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.update_feed_for_user(user_id, input).await
    }

    #[tool(description = "Unsubscribe from and delete a subscribed feed for this account.")]
    async fn delete_feed(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<DeleteFeedInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.delete_feed_for_user(user_id, input).await
    }

    #[tool(description = "List this account's curated boards and their article counts.")]
    async fn list_boards(&self, ctx: RequestContext<RoleServer>) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.list_boards_for_user(user_id).await
    }

    #[tool(description = "List articles saved to one of this account's boards, including notes and highlights.")]
    async fn list_board_entries(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<ListBoardEntriesInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.list_board_entries_for_user(user_id, input).await
    }

    #[tool(description = "Save an article to one of this account's boards with optional note and highlights.")]
    async fn save_to_board(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<SaveToBoardInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.save_to_board_for_user(user_id, input).await
    }

    #[tool(description = "List this account's mute and priority filter rules.")]
    async fn list_filter_rules(&self, ctx: RequestContext<RoleServer>) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.list_filter_rules_for_user(user_id).await
    }

    #[tool(description = "Create a mute or priority filter rule for this account.")]
    async fn create_filter_rule(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<CreateFilterRuleInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.create_filter_rule_for_user(user_id, input).await
    }

    #[tool(description = "Delete one of this account's filter rules by ID.")]
    async fn delete_filter_rule(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(input): Parameters<DeleteFilterRuleInput>,
    ) -> Result<String, McpError> {
        let user_id = self.resolve_request_user_id(&ctx)?;
        self.delete_filter_rule_for_user(user_id, input).await
    }
}

impl FeedloomMcp {
    async fn list_feeds_for_user(&self, user_id: i64) -> Result<String, McpError> {
        let feeds = db_fetch_all!(
            &self.pool,
            FeedSummary,
            "SELECT f.id, f.title, f.url, s.folder, \
             COUNT(CASE WHEN COALESCE(es.is_read, FALSE) = FALSE THEN 1 END) AS unread_count \
             FROM subscriptions s JOIN feeds f ON f.id = s.feed_id \
             LEFT JOIN entries e ON e.feed_id = f.id \
             LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
             WHERE s.user_id = $1 GROUP BY s.id, f.id, f.title, f.url, s.folder ORDER BY s.folder, f.title",
            user_id,
        )
        .map_err(|_| database_error())?;
        to_json(&feeds)
    }

    async fn list_articles_for_user(
        &self,
        user_id: i64,
        input: ListArticlesInput,
    ) -> Result<String, McpError> {
        let limit = input.limit.unwrap_or(20).clamp(1, 100);
        let offset = input.offset.unwrap_or(0).clamp(0, 1_000_000_000);
        let after = match input.after {
            Some(ref raw) => {
                let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(raw) else {
                    return Err(McpError::invalid_params(
                        "after must be an RFC 3339 timestamp",
                        None,
                    ));
                };
                Some(parsed.to_rfc3339())
            }
            None => None,
        };
        let state = input.state.as_deref().unwrap_or("unread");
        let sort = input.sort.as_deref().unwrap_or("newest");
        let search = input
            .query
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        let entries = match &self.pool {
            DbPool::Sqlite(pool) => {
                let mut query = QueryBuilder::<Sqlite>::new(
                    "WITH article_rows AS ( \
                     SELECT e.id, e.feed_id, f.title AS feed_title, s.folder, e.title, e.url, e.author, e.summary, \
                     e.content_html, ax.content_html AS full_text_html, e.published_at, COALESCE(es.is_read, FALSE) AS is_read, COALESCE(es.is_saved, FALSE) AS is_saved, \
                     s.user_id, e.rowid AS live_rowid, e.created_at AS sort_at \
                     FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id JOIN feeds f ON f.id = e.feed_id \
                     LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                     LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
                     UNION ALL \
                     SELECT sa.entry_id AS id, sa.feed_id, sa.feed_title, sa.folder, sa.title, sa.url, sa.author, sa.summary, \
                     sa.content_html, sa.full_text_html, sa.published_at, sa.is_read, TRUE AS is_saved, sa.user_id, NULL AS live_rowid, sa.saved_at AS sort_at \
                     FROM saved_articles sa WHERE NOT EXISTS (SELECT 1 FROM entries e JOIN feeds f ON f.id = e.feed_id \
                     JOIN subscriptions s ON s.feed_id = f.id AND s.user_id = sa.user_id WHERE f.url = sa.feed_url AND e.guid = sa.guid) \
                     ) SELECT a.id, a.feed_id, a.feed_title, a.title, a.url, a.author, a.summary, a.published_at, a.is_read, a.is_saved \
                     FROM article_rows a WHERE a.user_id = ",
                );
                query.push_bind(user_id);
                if let Some(feed_id) = input.feed_id {
                    query.push(" AND a.feed_id = ").push_bind(feed_id);
                }
                if let Some(folder) = input.folder {
                    query.push(" AND a.folder = ").push_bind(folder);
                }
                if let Some(search) = search {
                    let pattern = format!("%{search}%");
                    query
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
                    if let Some(fts_query) = build_fts_query(&search) {
                        query
                            .push(" OR a.live_rowid IN (SELECT rowid FROM entries_fts WHERE entries_fts MATCH ")
                            .push_bind(fts_query.clone())
                            .push(") OR a.id IN (SELECT entry_id FROM article_extractions WHERE rowid IN (SELECT rowid FROM article_extractions_fts WHERE article_extractions_fts MATCH ")
                            .push_bind(fts_query)
                            .push("))");
                    }
                    query.push(")");
                }
                if let Some(after) = after {
                    query
                        .push(" AND a.published_at IS NOT NULL AND datetime(a.published_at) >= datetime(")
                        .push_bind(after)
                        .push(")");
                }
                crate::search::append_article_state_filter(&mut query, state)
                    .map_err(|_| McpError::invalid_params("state must be unread, read, saved or all", None))?;
                crate::search::append_article_order(&mut query, sort)
                    .map_err(|_| McpError::invalid_params("sort must be newest or oldest", None))?;
                query
                    .push(" LIMIT ")
                    .push_bind(limit)
                    .push(" OFFSET ")
                    .push_bind(offset);
                query
                    .build_query_as::<ArticleSummary>()
                    .fetch_all(pool)
                    .await
                    .map_err(|_| database_error())?
            }
            DbPool::Postgres(pool) => {
                let mut query = QueryBuilder::<Postgres>::new(
                    "WITH article_rows AS ( \
                     SELECT e.id, e.feed_id, f.title AS feed_title, s.folder, e.title, e.url, e.author, e.summary, \
                     e.content_html, ax.content_html AS full_text_html, e.published_at, COALESCE(es.is_read, FALSE) AS is_read, COALESCE(es.is_saved, FALSE) AS is_saved, \
                     s.user_id, e.created_at AS sort_at \
                     FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id JOIN feeds f ON f.id = e.feed_id \
                     LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                     LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
                     UNION ALL \
                     SELECT sa.entry_id AS id, sa.feed_id, sa.feed_title, sa.folder, sa.title, sa.url, sa.author, sa.summary, \
                     sa.content_html, sa.full_text_html, sa.published_at, sa.is_read, TRUE AS is_saved, sa.user_id, sa.saved_at AS sort_at \
                     FROM saved_articles sa WHERE NOT EXISTS (SELECT 1 FROM entries e JOIN feeds f ON f.id = e.feed_id \
                     JOIN subscriptions s ON s.feed_id = f.id AND s.user_id = sa.user_id WHERE f.url = sa.feed_url AND e.guid = sa.guid) \
                     ) SELECT a.id, a.feed_id, a.feed_title, a.title, a.url, a.author, a.summary, a.published_at, a.is_read, a.is_saved \
                     FROM article_rows a WHERE a.user_id = ",
                );
                query.push_bind(user_id);
                if let Some(feed_id) = input.feed_id {
                    query.push(" AND a.feed_id = ").push_bind(feed_id);
                }
                if let Some(folder) = input.folder {
                    query.push(" AND a.folder = ").push_bind(folder);
                }
                if let Some(search) = search {
                    let pattern = format!("%{search}%");
                    query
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
                        .push_bind(search.clone())
                        .push(") OR to_tsvector('simple', COALESCE(a.full_text_html, '')) @@ plainto_tsquery('simple', ")
                        .push_bind(search)
                        .push("))");
                }
                if let Some(after) = after {
                    query
                        .push(" AND feedloom_parse_timestamptz(a.published_at) >= feedloom_parse_timestamptz(")
                        .push_bind(after)
                        .push(")");
                }
                crate::search::append_pg_article_state_filter(&mut query, state)
                    .map_err(|_| McpError::invalid_params("state must be unread, read, saved or all", None))?;
                crate::search::append_pg_article_order(&mut query, sort)
                    .map_err(|_| McpError::invalid_params("sort must be newest or oldest", None))?;
                query
                    .push(" LIMIT ")
                    .push_bind(limit)
                    .push(" OFFSET ")
                    .push_bind(offset);
                query
                    .build_query_as::<ArticleSummary>()
                    .fetch_all(pool)
                    .await
                    .map_err(|_| database_error())?
            }
        }
        .into_iter()
        .map(|mut entry| {
            entry.summary = entry.summary.map(|summary| html_to_text(&summary));
            entry
        })
        .collect::<Vec<_>>();
        to_json(&entries)
    }

    async fn get_article_for_user(
        &self,
        user_id: i64,
        input: GetArticleInput,
    ) -> Result<String, McpError> {
        let article = db_fetch_optional!(
            &self.pool,
            StoredArticle,
            "SELECT e.id, f.title AS feed_title, e.title, e.url, e.author, e.summary, COALESCE(ax.content_html, e.content_html) AS content_html, \
             e.published_at, COALESCE(es.is_read, FALSE) AS is_read, COALESCE(es.is_saved, FALSE) AS is_saved \
             FROM entries e JOIN subscriptions s ON s.feed_id = e.feed_id AND s.user_id = $1 \
             JOIN feeds f ON f.id = e.feed_id LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
             LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id WHERE e.id = $2 \
             UNION ALL \
             SELECT sa.entry_id, sa.feed_title, sa.title, sa.url, sa.author, sa.summary, COALESCE(sa.full_text_html, sa.content_html), \
             sa.published_at, sa.is_read, TRUE FROM saved_articles sa WHERE sa.user_id = $3 AND sa.entry_id = $4 \
             AND NOT EXISTS (SELECT 1 FROM entries e JOIN feeds f ON f.id = e.feed_id JOIN subscriptions s ON s.feed_id = f.id \
             AND s.user_id = sa.user_id WHERE f.url = sa.feed_url AND e.guid = sa.guid) LIMIT 1",
            user_id,
            &input.entry_id,
            user_id,
            &input.entry_id,
        )
        .map_err(|_| database_error())?
        .ok_or_else(|| McpError::invalid_params("Article not found in this account.", None))?;

        let detail = ArticleDetail {
            id: article.id,
            feed_title: article.feed_title,
            title: article.title,
            url: article.url,
            author: article.author,
            summary: article.summary.map(|value| html_to_text(&value)),
            content_text: article.content_html.map(|value| html_to_text(&value)),
            published_at: article.published_at,
            is_read: article.is_read,
            is_saved: article.is_saved,
        };
        to_json(&detail)
    }

    async fn set_article_read_for_user(
        &self,
        user_id: i64,
        input: SetReadInput,
    ) -> Result<String, McpError> {
        set_article_state(
            &self.pool,
            user_id,
            &input.entry_id,
            Some(input.is_read),
            None,
        )
        .await
    }

    async fn set_article_saved_for_user(
        &self,
        user_id: i64,
        input: SetSavedInput,
    ) -> Result<String, McpError> {
        set_article_state(
            &self.pool,
            user_id,
            &input.entry_id,
            None,
            Some(input.is_saved),
        )
        .await
    }

    async fn update_feed_for_user(
        &self,
        user_id: i64,
        input: UpdateFeedInput,
    ) -> Result<String, McpError> {
        if input.url.is_none() && input.title.is_none() && input.folder.is_none() {
            return Err(McpError::invalid_params(
                "At least one of url, title, or folder must be provided.",
                None,
            ));
        }

        let subscribed = db_fetch_optional!(
            &self.pool,
            (i32,),
            "SELECT 1 FROM subscriptions WHERE user_id = $1 AND feed_id = $2",
            user_id,
            &input.feed_id,
        )
        .map_err(|_| database_error())?;

        if subscribed.is_none() {
            return Err(McpError::invalid_params(
                "Feed not found for this account.",
                None,
            ));
        }

        if let Some(ref raw_url) = input.url {
            let trimmed = raw_url.trim();
            if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
                return Err(McpError::invalid_params(
                    "Feed URL must start with http:// or https://.",
                    None,
                ));
            }
            db_execute!(
                &self.pool,
                "UPDATE feeds SET url = $1, etag = NULL, last_modified = NULL, last_error = NULL, consecutive_failures = 0, next_attempt_at = 0 WHERE id = $2",
                trimmed,
                &input.feed_id,
            )
            .map_err(|_| database_error())?;
        }

        if let Some(ref raw_title) = input.title {
            let trimmed = raw_title.trim();
            if trimmed.is_empty() {
                return Err(McpError::invalid_params(
                    "Feed title cannot be empty.",
                    None,
                ));
            }
            db_execute!(
                &self.pool,
                "UPDATE feeds SET title = $1 WHERE id = $2",
                trimmed,
                &input.feed_id,
            )
            .map_err(|_| database_error())?;
        }

        if let Some(ref raw_folder) = input.folder {
            let trimmed = raw_folder.trim();
            db_execute!(
                &self.pool,
                "UPDATE subscriptions SET folder = $1 WHERE user_id = $2 AND feed_id = $3",
                trimmed,
                user_id,
                &input.feed_id,
            )
            .map_err(|_| database_error())?;
        }

        let updated = db_fetch_optional!(
            &self.pool,
            FeedSummary,
            "SELECT f.id, f.title, f.url, s.folder, \
             COUNT(CASE WHEN COALESCE(es.is_read, FALSE) = FALSE THEN 1 END) AS unread_count \
             FROM subscriptions s JOIN feeds f ON f.id = s.feed_id \
             LEFT JOIN entries e ON e.feed_id = f.id \
             LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
             WHERE s.user_id = $1 AND f.id = $2 GROUP BY s.id, f.id, f.title, f.url, s.folder",
            user_id,
            &input.feed_id,
        )
        .map_err(|_| database_error())?
        .ok_or_else(database_error)?;

        to_json(&updated)
    }

    async fn delete_feed_for_user(
        &self,
        user_id: i64,
        input: DeleteFeedInput,
    ) -> Result<String, McpError> {
        let deleted = db_execute!(
            &self.pool,
            "DELETE FROM subscriptions WHERE user_id = $1 AND feed_id = $2",
            user_id,
            &input.feed_id,
        )
        .map_err(|_| database_error())?;

        if deleted == 0 {
            return Err(McpError::invalid_params(
                "Feed not found for this account.",
                None,
            ));
        }

        db_execute!(
            &self.pool,
            "DELETE FROM feeds WHERE id = $1 AND NOT EXISTS (SELECT 1 FROM subscriptions WHERE feed_id = $1)",
            &input.feed_id,
        )
        .map_err(|_| database_error())?;

        to_json(&serde_json::json!({
            "deleted": true,
            "feed_id": input.feed_id,
        }))
    }

    async fn list_boards_for_user(&self, user_id: i64) -> Result<String, McpError> {
        let boards = db_fetch_all!(
            &self.pool,
            BoardSummary,
            "SELECT b.id, b.name, b.created_at, COUNT(be.entry_id) AS entry_count \
             FROM boards b LEFT JOIN board_entries be ON be.board_id = b.id AND be.user_id = b.user_id \
             WHERE b.user_id = $1 GROUP BY b.id, b.name, b.created_at ORDER BY b.created_at DESC",
            user_id,
        )
        .map_err(|_| database_error())?;
        to_json(&boards)
    }

    async fn list_board_entries_for_user(
        &self,
        user_id: i64,
        input: ListBoardEntriesInput,
    ) -> Result<String, McpError> {
        let exists: bool = db_fetch_scalar!(
            &self.pool,
            _,
            "SELECT EXISTS (SELECT 1 FROM boards WHERE id = $1 AND user_id = $2)",
            &input.board_id,
            user_id,
        )
        .map_err(|_| database_error())?;
        if !exists {
            return Err(McpError::invalid_params("Board not found.", None));
        }
        let rows = db_fetch_all!(
            &self.pool,
            BoardEntryMeta,
            "SELECT be.entry_id, e.title, f.title AS feed_title, e.url, be.note, be.highlights_json, be.added_at \
             FROM board_entries be \
             JOIN entries e ON e.id = be.entry_id \
             JOIN feeds f ON f.id = e.feed_id \
             WHERE be.board_id = $1 AND be.user_id = $2 \
             ORDER BY be.added_at DESC",
            &input.board_id,
            user_id,
        )
        .map_err(|_| database_error())?;
        let items: Vec<serde_json::Value> = rows
            .into_iter()
            .map(|row| {
                let highlights: Vec<String> = row
                    .highlights_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                serde_json::json!({
                    "entry_id": row.entry_id,
                    "title": row.title,
                    "feed_title": row.feed_title,
                    "url": row.url,
                    "note": row.note,
                    "highlights": highlights,
                    "added_at": row.added_at,
                })
            })
            .collect();
        to_json(&items)
    }

    async fn save_to_board_for_user(
        &self,
        user_id: i64,
        input: SaveToBoardInput,
    ) -> Result<String, McpError> {
        let exists: bool = db_fetch_scalar!(
            &self.pool,
            _,
            "SELECT EXISTS (SELECT 1 FROM boards WHERE id = $1 AND user_id = $2)",
            &input.board_id,
            user_id,
        )
        .map_err(|_| database_error())?;
        if !exists {
            return Err(McpError::invalid_params("Board not found.", None));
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
        let ts = now();
        db_execute!(
            &self.pool,
            "INSERT INTO board_entries (board_id, user_id, entry_id, note, highlights_json, added_at) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (board_id, entry_id) DO UPDATE SET note = excluded.note, highlights_json = excluded.highlights_json, added_at = excluded.added_at",
            &input.board_id,
            user_id,
            &input.entry_id,
            note,
            highlights_json,
            ts,
        )
        .map_err(|_| database_error())?;
        db_execute!(
            &self.pool,
            "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) \
             VALUES ($1, $2, FALSE, TRUE, $3) \
             ON CONFLICT (user_id, entry_id) DO UPDATE SET is_saved = TRUE, updated_at = excluded.updated_at",
            user_id,
            &input.entry_id,
            ts,
        )
        .map_err(|_| database_error())?;
        to_json(&serde_json::json!({
            "saved": true,
            "board_id": input.board_id,
            "entry_id": input.entry_id,
        }))
    }

    async fn list_filter_rules_for_user(&self, user_id: i64) -> Result<String, McpError> {
        let rules = db_fetch_all!(
            &self.pool,
            FilterRuleSummary,
            "SELECT id, scope_type, scope_value, match_field, pattern, action, target_board_id, expires_at, created_at \
             FROM filter_rules WHERE user_id = $1 ORDER BY created_at DESC",
            user_id,
        )
        .map_err(|_| database_error())?;
        to_json(&rules)
    }

    async fn create_filter_rule_for_user(
        &self,
        user_id: i64,
        input: CreateFilterRuleInput,
    ) -> Result<String, McpError> {
        let scope_type = input.scope_type.as_deref().unwrap_or("global");
        if !matches!(scope_type, "global" | "folder" | "feed") {
            return Err(McpError::invalid_params(
                "scope_type must be global, folder, or feed.",
                None,
            ));
        }
        let match_field = input.match_field.as_deref().unwrap_or("title");
        if !matches!(match_field, "title" | "author" | "domain" | "any") {
            return Err(McpError::invalid_params(
                "match_field must be title, author, domain, or any.",
                None,
            ));
        }
        let action = input.action.as_deref().unwrap_or("mute");
        if !matches!(action, "mute" | "priority") {
            return Err(McpError::invalid_params(
                "action must be mute or priority.",
                None,
            ));
        }
        let pattern = input.pattern.trim();
        if pattern.is_empty() || pattern.len() > 200 {
            return Err(McpError::invalid_params(
                "pattern must be between 1 and 200 characters.",
                None,
            ));
        }
        let expires_at = match input.expires_in_days {
            Some(days) => {
                if !(1..=365).contains(&days) {
                    return Err(McpError::invalid_params(
                        "expires_in_days must be between 1 and 365.",
                        None,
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
            let exists: bool = db_fetch_scalar!(
                &self.pool,
                _,
                "SELECT EXISTS (SELECT 1 FROM boards WHERE id = $1 AND user_id = $2)",
                board_id,
                user_id,
            )
            .map_err(|_| database_error())?;
            if !exists {
                return Err(McpError::invalid_params("Target board not found.", None));
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = now();
        let scope_value = input
            .scope_value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        db_execute!(
            &self.pool,
            "INSERT INTO filter_rules (id, user_id, scope_type, scope_value, match_field, pattern, action, target_board_id, expires_at, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            &id,
            user_id,
            scope_type,
            &scope_value,
            match_field,
            pattern,
            action,
            &target_board_id,
            expires_at,
            created_at,
        )
        .map_err(|_| database_error())?;
        to_json(&FilterRuleSummary {
            id,
            scope_type: scope_type.to_owned(),
            scope_value,
            match_field: match_field.to_owned(),
            pattern: pattern.to_owned(),
            action: action.to_owned(),
            target_board_id,
            expires_at,
            created_at,
        })
    }

    async fn delete_filter_rule_for_user(
        &self,
        user_id: i64,
        input: DeleteFilterRuleInput,
    ) -> Result<String, McpError> {
        let deleted = db_execute!(
            &self.pool,
            "DELETE FROM filter_rules WHERE id = $1 AND user_id = $2",
            &input.rule_id,
            user_id,
        )
        .map_err(|_| database_error())?;
        if deleted == 0 {
            return Err(McpError::invalid_params("Filter rule not found.", None));
        }
        to_json(&serde_json::json!({
            "deleted": true,
            "rule_id": input.rule_id,
        }))
    }
}

#[allow(dead_code)]
pub fn streamable_http_service(
    pool: DbPool,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
) -> StreamableHttpService<FeedloomMcp, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts(allowed_hosts)
        .with_allowed_origins(allowed_origins)
        .enforce_origin_validation();
    StreamableHttpService::new(
        move || Ok(FeedloomMcp::new_http(pool.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

#[allow(dead_code)]
pub async fn run() -> Result<(), Box<dyn Error>> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let database_url =
        env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite://reader.db?mode=rwc".to_owned());
    let pool = db::connect(&database_url, 2).await?;
    let user_id = resolve_user_id(&pool).await?;

    let server = FeedloomMcp::new_stdio(pool, user_id).serve(stdio()).await?;
    server.waiting().await?;
    Ok(())
}

#[allow(dead_code)]
async fn resolve_user_id(pool: &DbPool) -> Result<i64, Box<dyn Error>> {
    if let Ok(value) = env::var("FEEDLOOM_MCP_USER_ID") {
        let user_id: i64 = value.parse()?;
        let exists = db_fetch_optional_scalar!(
            pool,
            i64,
            "SELECT id FROM users WHERE id = $1",
            user_id,
        )?;
        return exists.ok_or_else(|| "FEEDLOOM_MCP_USER_ID does not match an account".into());
    }

    let users = db_fetch_all_scalar!(pool, i64, "SELECT id FROM users ORDER BY id LIMIT 2")?;
    match users.as_slice() {
        [user_id] => Ok(*user_id),
        [] => Err("Sign in to the web app once before starting its MCP server".into()),
        _ => Err("Set FEEDLOOM_MCP_USER_ID when the database has multiple accounts".into()),
    }
}

async fn set_article_state(
    pool: &DbPool,
    user_id: i64,
    entry_id: &str,
    read: Option<bool>,
    saved: Option<bool>,
) -> Result<String, McpError> {
    let mut tx = pool.begin().await.map_err(|_| database_error())?;
    let live_state = db_fetch_optional!(
        &mut tx,
        (bool, bool),
        "SELECT COALESCE(es.is_read, FALSE), COALESCE(es.is_saved, FALSE) FROM entries e \
         JOIN subscriptions s ON s.feed_id = e.feed_id AND s.user_id = $1 \
         LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id WHERE e.id = $2",
        user_id,
        entry_id,
    )
    .map_err(|_| database_error())?;
    let snapshot_state = if live_state.is_none() {
        db_fetch_optional!(
            &mut tx,
            (bool, bool),
            "SELECT is_read, TRUE FROM saved_articles WHERE user_id = $1 AND entry_id = $2",
            user_id,
            entry_id,
        )
        .map_err(|_| database_error())?
    } else {
        None
    };
    let is_live = live_state.is_some();
    let Some(current) = live_state.or(snapshot_state) else {
        return Err(McpError::invalid_params(
            "Article not found in this account.",
            None,
        ));
    };
    let next_read = read.unwrap_or(current.0);
    let next_saved = saved.unwrap_or(current.1);
    if is_live {
        db_execute!(
            &mut tx,
            "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT(user_id, entry_id) DO UPDATE SET is_read = excluded.is_read, is_saved = excluded.is_saved, updated_at = excluded.updated_at",
            user_id,
            entry_id,
            next_read,
            next_saved,
            now(),
        )
        .map_err(|_| database_error())?;
        if next_saved {
            db_execute!(
                &mut tx,
                "INSERT INTO saved_articles (user_id, entry_id, feed_id, feed_url, feed_title, folder, guid, url, title, author, summary, content_html, full_text_html, published_at, is_read, saved_at) \
                 SELECT s.user_id, e.id, e.feed_id, f.url, f.title, s.folder, e.guid, e.url, e.title, e.author, e.summary, e.content_html, ax.content_html, e.published_at, COALESCE(es.is_read, FALSE), $1 \
                 FROM entries e JOIN feeds f ON f.id = e.feed_id JOIN subscriptions s ON s.feed_id = e.feed_id \
                 LEFT JOIN entry_states es ON es.entry_id = e.id AND es.user_id = s.user_id \
                 LEFT JOIN article_extractions ax ON ax.entry_id = e.id \
                 WHERE s.user_id = $2 AND e.id = $3 AND COALESCE(es.is_saved, FALSE) = TRUE \
                 ON CONFLICT(user_id, feed_url, guid) DO UPDATE SET entry_id = excluded.entry_id, feed_id = excluded.feed_id, feed_title = excluded.feed_title, folder = excluded.folder, url = excluded.url, title = excluded.title, author = excluded.author, summary = excluded.summary, content_html = excluded.content_html, full_text_html = excluded.full_text_html, published_at = excluded.published_at, is_read = excluded.is_read, saved_at = excluded.saved_at",
                now(),
                user_id,
                entry_id,
            )
            .map_err(|_| database_error())?;
        } else {
            db_execute!(
                &mut tx,
                "DELETE FROM saved_articles WHERE user_id = $1 AND entry_id = $2",
                user_id,
                entry_id,
            )
            .map_err(|_| database_error())?;
        }
    } else if next_saved {
        db_execute!(
            &mut tx,
            "UPDATE saved_articles SET is_read = $1 WHERE user_id = $2 AND entry_id = $3",
            next_read,
            user_id,
            entry_id,
        )
        .map_err(|_| database_error())?;
    } else {
        db_execute!(
            &mut tx,
            "DELETE FROM saved_articles WHERE user_id = $1 AND entry_id = $2",
            user_id,
            entry_id,
        )
        .map_err(|_| database_error())?;
    }

    tx.commit().await.map_err(|_| database_error())?;
    to_json(&serde_json::json!({
        "entry_id": entry_id,
        "is_read": next_read,
        "is_saved": next_saved
    }))
}

fn html_to_text(html: &str) -> String {
    let safe_html = clean(html);
    let mut text = String::with_capacity(safe_html.len());
    let mut inside_tag = false;
    for character in safe_html.chars() {
        match character {
            '<' => {
                inside_tag = true;
                text.push(' ');
            }
            '>' => {
                inside_tag = false;
                text.push(' ');
            }
            _ if !inside_tag => text.push(character),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn to_json<T: Serialize>(value: &T) -> Result<String, McpError> {
    serde_json::to_string_pretty(value)
        .map_err(|_| McpError::internal_error("Could not encode the tool result.", None))
}

fn database_error() -> McpError {
    McpError::internal_error("The RSS database query failed.", None)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn article_search_date_pagination_and_detail_include_extracted_text() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("open in-memory SQLite");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("apply migrations");
        let db_pool = DbPool::Sqlite(pool);
        let pool = db_pool.as_sqlite();
        let user_id = sqlx::query(
            "INSERT INTO users (issuer, subject, created_at) VALUES ('https://issuer.test', 'mcp-user', 1)",
        )
        .execute(pool)
        .await
        .expect("insert MCP test user")
        .last_insert_rowid();
        let feed_id = "mcp-feed";
        sqlx::query("INSERT INTO feeds (id, url, title) VALUES (?, 'https://example.com/mcp.xml', 'MCP feed')")
            .bind(feed_id)
            .execute(pool)
            .await
            .expect("insert MCP test feed");
        sqlx::query(
            "INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES ('mcp-subscription', ?, ?, 'Inbox', 1)",
        )
        .bind(user_id)
        .bind(feed_id)
        .execute(pool)
        .await
        .expect("insert MCP test subscription");
        let older_date = (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc3339();
        let newer_date = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
        for (id, guid, title, published_at) in [
            ("mcp-old", "old-guid", "Older article", older_date),
            ("mcp-new", "new-guid", "Newer article", newer_date),
        ] {
            sqlx::query(
                "INSERT INTO entries (id, feed_id, guid, title, published_at, created_at) VALUES (?, ?, ?, ?, ?, 1)",
            )
            .bind(id)
            .bind(feed_id)
            .bind(guid)
            .bind(title)
            .bind(published_at)
            .execute(pool)
            .await
            .expect("insert MCP test article");
        }
        sqlx::query(
            "INSERT INTO article_extractions (entry_id, content_html, fetched_at) VALUES ('mcp-old', '<p>mcpzebra extracted full story</p>', 1)",
        )
        .execute(pool)
        .await
        .expect("insert MCP extracted text");
        sqlx::query(
            "INSERT INTO entry_states (user_id, entry_id, is_read, is_saved, updated_at) VALUES (?, 'mcp-old', 1, 0, 1)",
        )
        .bind(user_id)
        .execute(pool)
        .await
        .expect("mark one MCP article read");
        let server = FeedloomMcp::new_stdio(db_pool.clone(), user_id);

        let searched = server
            .list_articles_for_user(
                user_id,
                ListArticlesInput {
                    query: Some("mcpzebra".to_owned()),
                    feed_id: None,
                    folder: None,
                    state: Some("all".to_owned()),
                    sort: None,
                    after: None,
                    limit: Some(10),
                    offset: Some(0),
                },
            )
            .await
            .expect("search MCP article text");
        let searched: serde_json::Value =
            serde_json::from_str(&searched).expect("decode MCP results");
        assert_eq!(searched.as_array().unwrap().len(), 1);
        assert_eq!(searched[0]["id"], "mcp-old");

        let after = (chrono::Utc::now() - chrono::Duration::hours(36)).to_rfc3339();
        let dated = server
            .list_articles_for_user(
                user_id,
                ListArticlesInput {
                    query: None,
                    feed_id: None,
                    folder: None,
                    state: Some("all".to_owned()),
                    sort: None,
                    after: Some(after),
                    limit: Some(10),
                    offset: Some(0),
                },
            )
            .await
            .expect("filter MCP articles by date");
        let dated: serde_json::Value = serde_json::from_str(&dated).expect("decode date results");
        assert_eq!(dated.as_array().unwrap().len(), 1);
        assert_eq!(dated[0]["id"], "mcp-new");

        let paged = server
            .list_articles_for_user(
                user_id,
                ListArticlesInput {
                    query: None,
                    feed_id: None,
                    folder: None,
                    state: Some("all".to_owned()),
                    sort: None,
                    after: None,
                    limit: Some(1),
                    offset: Some(1),
                },
            )
            .await
            .expect("paginate MCP articles");
        let paged: serde_json::Value = serde_json::from_str(&paged).expect("decode page");
        assert_eq!(paged.as_array().unwrap().len(), 1);
        assert_eq!(paged[0]["id"], "mcp-old");

        let oldest_read = server
            .list_articles_for_user(
                user_id,
                ListArticlesInput {
                    query: None,
                    feed_id: None,
                    folder: None,
                    state: Some("read".to_owned()),
                    sort: Some("oldest".to_owned()),
                    after: None,
                    limit: Some(10),
                    offset: Some(0),
                },
            )
            .await
            .expect("filter and sort MCP read articles");
        let oldest_read: serde_json::Value =
            serde_json::from_str(&oldest_read).expect("decode read filter");
        assert_eq!(oldest_read.as_array().unwrap().len(), 1);
        assert_eq!(oldest_read[0]["id"], "mcp-old");

        let detail = server
            .get_article_for_user(
                user_id,
                GetArticleInput {
                    entry_id: "mcp-old".to_owned(),
                },
            )
            .await
            .expect("get MCP article detail");
        let detail: serde_json::Value = serde_json::from_str(&detail).expect("decode MCP detail");
        assert!(
            detail["content_text"]
                .as_str()
                .unwrap()
                .contains("mcpzebra")
        );

        let saved = server
            .set_article_saved_for_user(
                user_id,
                SetSavedInput {
                    entry_id: "mcp-old".to_owned(),
                    is_saved: true,
                },
            )
            .await
            .expect("save article through MCP");
        assert!(serde_json::from_str::<serde_json::Value>(&saved).unwrap()["is_saved"] == true);
        db_execute!(
            &server.pool,
            "DELETE FROM subscriptions WHERE user_id = $1 AND feed_id = $2",
            user_id,
            feed_id
        )
        .expect("unfollow MCP test feed");
        db_execute!(&server.pool, "DELETE FROM feeds WHERE id = $1", feed_id)
            .expect("remove unshared MCP test feed");

        let detached = server
            .list_articles_for_user(
                user_id,
                ListArticlesInput {
                    query: None,
                    feed_id: None,
                    folder: None,
                    state: Some("saved".to_owned()),
                    sort: None,
                    after: None,
                    limit: Some(10),
                    offset: Some(0),
                },
            )
            .await
            .expect("list saved detached MCP article");
        let detached: serde_json::Value = serde_json::from_str(&detached).unwrap();
        assert_eq!(detached.as_array().unwrap().len(), 1);
        assert_eq!(detached[0]["id"], "mcp-old");
        let detached_search = server
            .list_articles_for_user(
                user_id,
                ListArticlesInput {
                    query: Some("mcpzebra".to_owned()),
                    feed_id: None,
                    folder: None,
                    state: Some("saved".to_owned()),
                    sort: None,
                    after: None,
                    limit: Some(10),
                    offset: Some(0),
                },
            )
            .await
            .expect("search detached saved article body");
        let detached_search: serde_json::Value = serde_json::from_str(&detached_search).unwrap();
        assert_eq!(detached_search.as_array().unwrap().len(), 1);
        assert_eq!(detached_search[0]["id"], "mcp-old");
        let detached_detail = server
            .get_article_for_user(
                user_id,
                GetArticleInput {
                    entry_id: "mcp-old".to_owned(),
                },
            )
            .await
            .expect("read detached MCP article");
        let detached_detail: serde_json::Value = serde_json::from_str(&detached_detail).unwrap();
        assert!(
            detached_detail["content_text"]
                .as_str()
                .unwrap()
                .contains("mcpzebra")
        );
        server
            .set_article_read_for_user(
                user_id,
                SetReadInput {
                    entry_id: "mcp-old".to_owned(),
                    is_read: true,
                },
            )
            .await
            .expect("change detached MCP article read state");

        let other_user_id = sqlx::query(
            "INSERT INTO users (issuer, subject, created_at) VALUES ('https://issuer.test', 'mcp-other', 1)",
        )
        .execute(server.pool.as_sqlite())
        .await
        .expect("insert other MCP account")
        .last_insert_rowid();
        let other_server = FeedloomMcp::new_stdio(server.pool.clone(), other_user_id);
        let other_saved = other_server
            .list_articles_for_user(
                other_user_id,
                ListArticlesInput {
                    query: None,
                    feed_id: None,
                    folder: None,
                    state: Some("saved".to_owned()),
                    sort: None,
                    after: None,
                    limit: Some(10),
                    offset: Some(0),
                },
            )
            .await
            .expect("list another account saved articles");
        let other_saved: serde_json::Value = serde_json::from_str(&other_saved).unwrap();
        assert!(other_saved.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn boards_and_filter_rules_mcp_tools_crud() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("create sqlite memory pool");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("run migrations");
        let user_id = sqlx::query(
            "INSERT INTO users (issuer, subject, created_at) VALUES ('https://issuer.test', 'mcp-boards', 1)",
        )
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
        sqlx::query("INSERT INTO feeds (id, url, title) VALUES ('f-b', 'https://b.test/rss', 'Board Feed')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO subscriptions (id, user_id, feed_id, folder, created_at) VALUES ('s-b', ?, 'f-b', 'Tech', 1)")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO entries (id, feed_id, guid, url, title, created_at) VALUES ('e-b', 'f-b', 'g-b', 'https://b.test/1', 'Board Article', 1)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO boards (id, user_id, name, created_at) VALUES ('board-1', ?, 'Research', 1)")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();

        let server = FeedloomMcp::new_stdio(DbPool::Sqlite(pool), user_id);

        let save_res = server
            .save_to_board_for_user(
                user_id,
                SaveToBoardInput {
                    board_id: "board-1".to_owned(),
                    entry_id: "e-b".to_owned(),
                    note: Some("Key insight".to_owned()),
                    highlights: Some(vec!["highlighted passage".to_owned()]),
                },
            )
            .await
            .expect("save to board");
        let save_json: serde_json::Value = serde_json::from_str(&save_res).unwrap();
        assert_eq!(save_json["saved"], true);

        let boards_json: serde_json::Value =
            serde_json::from_str(&server.list_boards_for_user(user_id).await.unwrap()).unwrap();
        assert_eq!(boards_json.as_array().unwrap().len(), 1);
        assert_eq!(boards_json[0]["entry_count"], 1);

        let entries_json: serde_json::Value = serde_json::from_str(
            &server
                .list_board_entries_for_user(
                    user_id,
                    ListBoardEntriesInput {
                        board_id: "board-1".to_owned(),
                    },
                )
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(entries_json.as_array().unwrap().len(), 1);
        assert_eq!(entries_json[0]["note"], "Key insight");
        assert_eq!(entries_json[0]["highlights"], serde_json::json!(["highlighted passage"]));

        let created_rule: serde_json::Value = serde_json::from_str(
            &server
                .create_filter_rule_for_user(
                    user_id,
                    CreateFilterRuleInput {
                        scope_type: Some("global".to_owned()),
                        scope_value: None,
                        match_field: Some("title".to_owned()),
                        pattern: "sponsored".to_owned(),
                        action: Some("mute".to_owned()),
                        target_board_id: None,
                        expires_in_days: Some(7),
                    },
                )
                .await
                .unwrap(),
        )
        .unwrap();
        let rule_id = created_rule["id"].as_str().unwrap().to_owned();

        let rules_json: serde_json::Value =
            serde_json::from_str(&server.list_filter_rules_for_user(user_id).await.unwrap())
                .unwrap();
        assert_eq!(rules_json.as_array().unwrap().len(), 1);

        let del_json: serde_json::Value = serde_json::from_str(
            &server
                .delete_filter_rule_for_user(user_id, DeleteFilterRuleInput { rule_id })
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(del_json["deleted"], true);
    }
}
