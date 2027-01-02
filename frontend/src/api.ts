export type Session = {
  authenticated: boolean;
  oidc_configured?: boolean;
  remote_mcp_enabled?: boolean;
  remote_mcp_url?: string;
  user?: {
    id?: number;
    subject?: string;
    name?: string;
    email?: string;
  };
};

export type McpToken = {
  id: string;
  name: string;
  token_prefix: string;
  created_at: number;
  last_used_at?: number | null;
};

export type CreatedMcpToken = {
  id: string;
  name: string;
  token_prefix: string;
  token: string;
  created_at: number;
};

export type Feed = {
  id: string;
  title: string;
  url: string;
  site_url?: string | null;
  folder: string;
  folders: string[];
  unread_count: number;
  last_updated_at?: number | null;
  last_attempted_at?: number | null;
  next_attempt_at?: number | null;
  last_error?: string | null;
  consecutive_failures?: number;
  articles_per_week: number;
  latest_entry_at?: string | null;
  auto_full_text?: boolean;
  layout_mode?: "compact" | "magazine" | "cards" | null;
  layout_density?: "compact" | "comfortable" | null;
};

export type FeedViewPreference = {
  layout_mode: "compact" | "magazine" | "cards";
  layout_density: "compact" | "comfortable";
};

export type FeedRefreshMinutes = 0 | 5 | 15 | 20 | 30 | 60 | 120 | 360 | 720 | 1440;

export type Preferences = {
  theme: "light" | "dark";
  external_images_enabled: boolean;
  article_retention_days: 0 | 90 | 180 | 365;
  keyboard_shortcuts_enabled: boolean;
  feed_refresh_minutes: FeedRefreshMinutes;
  mark_read_on_scroll?: boolean;
  dedup_enabled?: boolean;
};

export type Board = {
  id: string;
  name: string;
  created_at: number;
  entry_count: number;
  feed_token?: string | null;
};

export type BoardEntry = {
  entry: Entry;
  note?: string | null;
  highlights: string[];
  added_at: number;
};

export type FilterRule = {
  id: string;
  scope_type: "global" | "folder" | "feed";
  scope_value?: string | null;
  match_field: "title" | "author" | "domain" | "any";
  pattern: string;
  action: "mute" | "priority";
  target_board_id?: string | null;
  expires_at?: number | null;
  created_at: number;
};

export type RefreshFolderResult = {
  folder: string;
  total: number;
  refreshed: number;
  skipped: number;
  failed: number;
};

export type Entry = {
  id: string;
  feed_id: string;
  feed_title?: string;
  title: string;
  url?: string | null;
  author?: string | null;
  summary?: string | null;
  content_html?: string | null;
  full_text_html?: string | null;
  media_url?: string | null;
  media_type?: string | null;
  published_at?: string | null;
  is_read: boolean;
  is_saved: boolean;
  is_priority?: boolean;
  duplicate_count?: number;
  note?: string | null;
  highlights?: string[];
};

export type AccountBackup = {
  version: 1;
  exported_at: string;
  preferences: Preferences;
  subscriptions: Array<{
    url: string;
    title: string;
    site_url?: string | null;
    folder: string;
    layout_mode?: FeedViewPreference["layout_mode"];
    layout_density?: FeedViewPreference["layout_density"];
  }>;
  article_states: Array<{
    feed_url: string;
    guid: string;
    is_read: boolean;
    is_saved: boolean;
  }>;
  saved_articles?: Array<{
    feed_url: string;
    feed_title: string;
    folder: string;
    guid: string;
    url?: string | null;
    title: string;
    author?: string | null;
    summary?: string | null;
    content_html?: string | null;
    full_text_html?: string | null;
    published_at?: string | null;
    is_read: boolean;
  }>;
};

export type BackupImportResult = {
  subscriptions_added: number;
  article_states_imported: number;
  saved_articles_imported: number;
  preferences_imported: boolean;
};

export type FeedCandidate = {
  url: string;
  title: string;
  mime_type: string;
};

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

export async function api<T>(
  path: string,
  init: RequestInit = {},
): Promise<T> {
  const headers = new Headers(init.headers);
  if (init.body && !(init.body instanceof FormData) && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  const response = await fetch(path, {
    ...init,
    headers,
    credentials: "same-origin",
  });

  if (!response.ok) {
    let message = response.statusText;
    try {
      const body = (await response.json()) as { error?: string; message?: string };
      message = body.error || body.message || message;
    } catch {
      // Some authentication and proxy errors are returned as plain text.
    }
    throw new ApiError(message || "The request could not be completed.", response.status);
  }

  if (response.status === 204) {
    return undefined as T;
  }
  return (await response.json()) as T;
}

export function safeHttpUrl(value?: string | null): string | undefined {
  if (!value) return undefined;
  try {
    const url = new URL(value);
    return url.protocol === "https:" || url.protocol === "http:"
      ? url.toString()
      : undefined;
  } catch {
    return undefined;
  }
}
