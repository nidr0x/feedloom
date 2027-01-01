use sqlx::{Postgres, QueryBuilder, Sqlite};

pub(crate) fn build_fts_query(value: &str) -> Option<String> {
    let terms = value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{term}\"*"))
        .collect::<Vec<_>>();
    (!terms.is_empty()).then(|| terms.join(" AND "))
}

pub(crate) fn append_article_state_filter(
    query: &mut QueryBuilder<'_, Sqlite>,
    state: &str,
) -> Result<(), ()> {
    match state {
        "all" => {}
        "saved" => {
            query.push(" AND a.is_saved = TRUE");
        }
        "read" | "recently_read" => {
            query.push(" AND a.is_read = TRUE");
        }
        "unread" => {
            query.push(" AND a.is_read = FALSE");
        }
        _ => return Err(()),
    }
    Ok(())
}

pub(crate) fn append_article_order(
    query: &mut QueryBuilder<'_, Sqlite>,
    order: &str,
) -> Result<(), ()> {
    match order {
        "newest" => query.push(
            " ORDER BY CASE WHEN julianday(a.published_at) IS NULL THEN 1 ELSE 0 END, \
             julianday(a.published_at) DESC, a.sort_at DESC, a.id ASC",
        ),
        "oldest" => query.push(
            " ORDER BY CASE WHEN julianday(a.published_at) IS NULL THEN 1 ELSE 0 END, \
             julianday(a.published_at) ASC, a.sort_at ASC, a.id ASC",
        ),
        "recent_read" => query.push(" ORDER BY a.read_at DESC, a.sort_at DESC, a.id ASC"),
        _ => return Err(()),
    };
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn append_pg_article_state_filter(
    query: &mut QueryBuilder<'_, Postgres>,
    state: &str,
) -> Result<(), ()> {
    match state {
        "all" => {}
        "saved" => {
            query.push(" AND a.is_saved = TRUE");
        }
        "read" | "recently_read" => {
            query.push(" AND a.is_read = TRUE");
        }
        "unread" => {
            query.push(" AND a.is_read = FALSE");
        }
        _ => return Err(()),
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn append_pg_article_order(
    query: &mut QueryBuilder<'_, Postgres>,
    order: &str,
) -> Result<(), ()> {
    match order {
        "newest" => query.push(
            " ORDER BY CASE WHEN feedloom_parse_timestamptz(a.published_at) IS NULL THEN 1 ELSE 0 END, \
             feedloom_parse_timestamptz(a.published_at) DESC, a.sort_at DESC, a.id ASC",
        ),
        "oldest" => query.push(
            " ORDER BY CASE WHEN feedloom_parse_timestamptz(a.published_at) IS NULL THEN 1 ELSE 0 END, \
             feedloom_parse_timestamptz(a.published_at) ASC, a.sort_at ASC, a.id ASC",
        ),
        "recent_read" => query.push(" ORDER BY a.read_at DESC, a.sort_at DESC, a.id ASC"),
        _ => return Err(()),
    };
    Ok(())
}
