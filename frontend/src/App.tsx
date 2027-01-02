import { useCallback, useEffect, useMemo, useRef, useState, type ChangeEvent, type FormEvent, type ReactNode } from "react";
import DOMPurify from "dompurify";
import {
  AlertTriangle,
  Archive, ArrowDown, ArrowLeft, Bookmark, BookOpen, Check, ChevronDown, ChevronLeft, ChevronRight,
  CircleHelp, Clock, Copy, ExternalLink, FileUp, Filter, Folder, Highlighter, Image as ImageIcon, ImageOff, Inbox, Layers, Pencil,
  LayoutGrid, List, LoaderCircle, LogOut, Menu, Moon, Newspaper, Plus, RefreshCw, Rows3,
  Rss, Search, Settings, ShieldCheck, Star, Sun, Trash2, Type, X,
} from "lucide-react";
import { api, safeHttpUrl, type AccountBackup, type BackupImportResult, type Board, type BoardEntry, type CreatedMcpToken, type Entry, type Feed, type FeedCandidate, type FeedRefreshMinutes, type FeedViewPreference, type FilterRule, type McpToken, type Preferences, type RefreshFolderResult, type Session } from "./api";
import { AddSubscriptionDialog } from "./components/AddSubscriptionDialog";
import { createTranslator, getInitialLocale, getLocaleMeta, LANGUAGES, saveLocale, type LocaleCode, type Translator } from "./i18n";

type ViewKey = string;
type EntryFilter = "all" | "unread" | "read" | "recently_read" | "saved";
type ReaderFont = "sans" | "serif" | "mono";
type ReaderSize = "sm" | "md" | "lg";
type ReaderWidth = "narrow" | "normal" | "wide";

const TYPOGRAPHY_STORAGE_KEY = "feedloom:reader-typography";

function loadReaderTypography(): { font: ReaderFont; size: ReaderSize; width: ReaderWidth } {
  try {
    const raw = localStorage.getItem(TYPOGRAPHY_STORAGE_KEY);
    if (!raw) return { font: "sans", size: "md", width: "normal" };
    const parsed = JSON.parse(raw) as Partial<{ font: ReaderFont; size: ReaderSize; width: ReaderWidth }>;
    return {
      font: parsed.font === "serif" || parsed.font === "mono" ? parsed.font : "sans",
      size: parsed.size === "sm" || parsed.size === "lg" ? parsed.size : "md",
      width: parsed.width === "narrow" || parsed.width === "wide" ? parsed.width : "normal",
    };
  } catch {
    return { font: "sans", size: "md", width: "normal" };
  }
}

function applyHighlightsToHtml(html: string, highlights?: string[]): string {
  if (!html || !highlights || highlights.length === 0 || typeof DOMParser === "undefined") return html;
  try {
    const doc = new DOMParser().parseFromString(html, "text/html");
    const needles = highlights.map((h) => h.trim()).filter((h) => h.length >= 2);
    if (needles.length === 0) return html;
    const walker = doc.createTreeWalker(doc.body, NodeFilter.SHOW_TEXT);
    const textNodes: Text[] = [];
    let current = walker.nextNode();
    while (current) {
      if (current.nodeType === Node.TEXT_NODE && current.parentElement?.tagName !== "MARK") {
        textNodes.push(current as Text);
      }
      current = walker.nextNode();
    }
    for (const node of textNodes) {
      const text = node.nodeValue || "";
      const lower = text.toLowerCase();
      for (const needle of needles) {
        const idx = lower.indexOf(needle.toLowerCase());
        if (idx === -1) continue;
        const before = text.slice(0, idx);
        const match = text.slice(idx, idx + needle.length);
        const after = text.slice(idx + needle.length);
        const frag = doc.createDocumentFragment();
        if (before) frag.appendChild(doc.createTextNode(before));
        const mark = doc.createElement("mark");
        mark.className = "reader-highlight";
        mark.textContent = match;
        frag.appendChild(mark);
        if (after) frag.appendChild(doc.createTextNode(after));
        node.parentNode?.replaceChild(frag, node);
        break;
      }
    }
    return doc.body.innerHTML;
  } catch {
    return html;
  }
}
type LayoutMode = "compact" | "magazine" | "cards";
type LayoutDensity = "compact" | "comfortable";
type ThemeMode = "light" | "dark";
type DateFilter = "all" | "day" | "week" | "month";
type EntrySort = "newest" | "oldest";
type OpmlPreview = {
  items: Array<{ url: string; title: string; folder: string; status: "new" | "duplicate" | "invalid" }>;
  summary: { new: number; duplicates: number; invalid: number };
  folders_to_create: string[];
};

const MCP_SERVER_COMMAND = "cargo run --quiet -p feedloom --bin feedloom-mcp";
const PAGE_SIZE = 40;
const MAX_BACKUP_FILE_BYTES = 15_000_000;

function useDialogFocus(open: boolean, onEscape: () => void) {
  const dialogRef = useRef<HTMLElement>(null);
  const onEscapeRef = useRef(onEscape);
  onEscapeRef.current = onEscape;

  useEffect(() => {
    if (!open) return;
    const dialog = dialogRef.current;
    if (!dialog) return;
    const previousFocus = document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;
    const focusable = () => Array.from(dialog.querySelectorAll<HTMLElement>(
      "a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex='-1'])",
    ));
    (dialog.querySelector<HTMLElement>("[data-dialog-initial]") || focusable()[0] || dialog).focus();

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onEscapeRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const items = focusable();
      if (!items.length) {
        event.preventDefault();
        dialog.focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      if (event.shiftKey && (document.activeElement === first || !dialog.contains(document.activeElement))) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && (document.activeElement === last || !dialog.contains(document.activeElement))) {
        event.preventDefault();
        first.focus();
      }
    };
    dialog.addEventListener("keydown", onKeyDown);
    return () => {
      dialog.removeEventListener("keydown", onKeyDown);
      previousFocus?.focus();
    };
  }, [open]);
  return dialogRef;
}

function getSavedFolderOpen(): Record<string, boolean> {
  try {
    const value = window.localStorage.getItem("reader-folder-open");
    const parsed: unknown = value ? JSON.parse(value) : {};
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? parsed as Record<string, boolean>
      : {};
  } catch {
    return {};
  }
}

function getSavedTheme(): ThemeMode {
  try {
    return window.localStorage.getItem("reader-theme") === "dark" ? "dark" : "light";
  } catch {
    return "light";
  }
}

function getSavedLayout(): LayoutMode {
  try {
    const saved = window.localStorage.getItem("reader-layout");
    if (saved === "compact" || saved === "text") return "compact";
    if (saved === "cards") return "cards";
    return "magazine";
  } catch {
    return "magazine";
  }
}

function getSavedDensity(): LayoutDensity {
  try {
    return window.localStorage.getItem("reader-layout-density") === "compact" ? "compact" : "comfortable";
  } catch {
    return "comfortable";
  }
}

function isTrackingImage(element: HTMLImageElement, url: URL) {
  const trackerNames = new Set(["pixel", "track", "tracking", "beacon", "open", "impression", "collect"]);
  const hostMarker = url.hostname.split(".").some((part) => trackerNames.has(part.toLowerCase()));
  const pathMarker = url.pathname.split("/").some((part) =>
    trackerNames.has((part.split(".")[0] || "").toLowerCase()),
  );
  const queryMarker = Array.from(url.searchParams.keys()).some((key) =>
    trackerNames.has(key.toLowerCase()),
  );
  const isTiny = (value: string | null) => value !== null && /^\s*[0-2](?:\.0+)?\s*$/.test(value);
  const style = element.getAttribute("style") || "";
  const tinyStyle = /(?:width|height)\s*:\s*[0-2](?:\.0+)?\s*px\b/i.test(style);
  const hiddenStyle = /(?:display\s*:\s*none|visibility\s*:\s*hidden|opacity\s*:\s*0(?:\.0+)?\s*(?:;|$)|clip(?:-path)?\s*:\s*(?:rect\(\s*0|inset\(\s*50%))/i.test(style);
  return hostMarker || pathMarker || queryMarker ||
    isTiny(element.getAttribute("width")) || isTiny(element.getAttribute("height")) ||
    tinyStyle || hiddenStyle || element.hasAttribute("hidden");
}

function safeReaderHtml(
  html?: string | null,
  baseUrl?: string | null,
  externalImagesEnabled = true,
) {
  const parsed = new DOMParser().parseFromString(html || "", "text/html");
  const base = safeHttpUrl(baseUrl) || window.location.href;
  for (const image of Array.from(parsed.body.querySelectorAll("img"))) {
    const source = image.getAttribute("src");
    if (!source || !externalImagesEnabled) {
      image.remove();
      continue;
    }
    let remoteUrl: URL;
    try {
      remoteUrl = new URL(source, base);
    } catch {
      image.remove();
      continue;
    }
    if (!/^https?:$/.test(remoteUrl.protocol) || remoteUrl.username || remoteUrl.password || isTrackingImage(image, remoteUrl)) {
      image.remove();
      continue;
    }
    const proxyUrl = new URL("/api/image", window.location.origin);
    proxyUrl.searchParams.set("url", remoteUrl.toString());
    image.setAttribute("src", proxyUrl.toString());
    image.setAttribute("referrerpolicy", "no-referrer");
    image.setAttribute("loading", "lazy");
    image.setAttribute("decoding", "async");
    image.removeAttribute("style");
    image.removeAttribute("srcset");
  }

  return DOMPurify.sanitize(parsed.body.innerHTML, {
    ALLOWED_TAGS: [
      "a", "p", "br", "strong", "b", "em", "i", "u", "s", "blockquote",
      "ul", "ol", "li", "h2", "h3", "h4", "pre", "code", "hr", "table",
      "thead", "tbody", "tr", "th", "td", "img",
    ],
    ALLOWED_ATTR: ["href", "title", "src", "alt", "width", "height", "referrerpolicy", "loading", "decoding"],
    ALLOW_DATA_ATTR: false,
    ALLOWED_URI_REGEXP: /^https?:\/\//i,
  });
}

function ThemeToggle({ theme, onToggle, className, t }: {
  theme: ThemeMode;
  onToggle: () => void;
  className: string;
  t: Translator;
}) {
  const isDark = theme === "dark";
  const label = isDark ? t("theme.toLight") : t("theme.toDark");
  return (
    <button
      className={className}
      type="button"
      aria-label={label}
      title={label}
      aria-pressed={isDark}
      onClick={onToggle}
    >
      {isDark ? <Sun size={18} /> : <Moon size={18} />}
    </button>
  );
}

function faviconProxyUrl(feed?: Feed) {
  const websiteUrl = safeHttpUrl(feed?.site_url) || safeHttpUrl(feed?.url);
  if (!websiteUrl) return undefined;
  try {
    const website = new URL(websiteUrl);
    const iconUrl = new URL("/favicon.ico", website.origin);
    const proxyUrl = new URL("/api/favicon", window.location.origin);
    proxyUrl.searchParams.set("url", iconUrl.toString());
    return proxyUrl.toString();
  } catch {
    return undefined;
  }
}

function FeedFavicon({ feed, size = 15, enabled = true }: {
  feed?: Feed;
  size?: number;
  enabled?: boolean;
}) {
  const source = enabled ? faviconProxyUrl(feed) : undefined;
  const [failedSource, setFailedSource] = useState<string | null>(null);
  const [loadedSource, setLoadedSource] = useState<string | null>(null);
  useEffect(() => {
    setFailedSource(null);
    setLoadedSource(null);
  }, [source]);

  return (
    <span className={"feed-favicon" + (loadedSource === source ? " has-image" : "")} style={{ width: size, height: size }} aria-hidden="true">
      <Rss className="feed-favicon-fallback" size={size} />
      {source && failedSource !== source && (
        <img
          src={source}
          alt=""
          loading="lazy"
          decoding="async"
          referrerPolicy="no-referrer"
          onLoad={() => setLoadedSource(source)}
          onError={() => setFailedSource(source)}
        />
      )}
    </span>
  );
}

function entryThumbnailProxyUrl(entry: Entry, feed?: Feed): string | undefined {
  const baseUrl = safeHttpUrl(entry.url) || safeHttpUrl(feed?.site_url) || safeHttpUrl(feed?.url);
  if (!baseUrl || !entry.content_html) return undefined;
  const parsed = new DOMParser().parseFromString(entry.content_html, "text/html");
  const image = parsed.querySelector<HTMLImageElement>("img[src]");
  const source = image?.getAttribute("src");
  if (!image || !source) return undefined;
  try {
    const remoteUrl = new URL(source, baseUrl);
    if (!/^https?:$/.test(remoteUrl.protocol) || remoteUrl.username || remoteUrl.password || isTrackingImage(image, remoteUrl)) {
      return undefined;
    }
    const proxyUrl = new URL("/api/image", window.location.origin);
    proxyUrl.searchParams.set("url", remoteUrl.toString());
    return proxyUrl.toString();
  } catch {
    return undefined;
  }
}

function parseEntryDate(value?: string | null): Date | null {
  if (!value) return null;
  const normalized = value.trim().replace(/\[[^\]]+\]$/, "");
  const date = new Date(normalized);
  return Number.isNaN(date.getTime()) ? null : date;
}

function formatDate(value?: string | null, bcp47 = "en-US") {
  const date = parseEntryDate(value);
  if (!date) return "";
  return new Intl.DateTimeFormat(bcp47, {
    day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit",
  }).format(date);
}

function formatRelativeTime(value?: string | null, bcp47 = "en-US", t?: Translator) {
  const date = parseEntryDate(value);
  if (!date) return "";
  const diffSeconds = Math.floor((Date.now() - date.getTime()) / 1000);
  if (diffSeconds < 60) return t ? t("time.now") : "now";
  const diffMinutes = Math.floor(diffSeconds / 60);
  if (diffMinutes < 60) return t ? t("time.minutes", { count: diffMinutes }) : `${diffMinutes}m`;
  const diffHours = Math.floor(diffMinutes / 60);
  if (diffHours < 24) return t ? t("time.hours", { count: diffHours }) : `${diffHours}h`;
  const diffDays = Math.floor(diffHours / 24);
  if (diffDays <= 14) return t ? t("time.days", { count: diffDays }) : `${diffDays}d`;
  return new Intl.DateTimeFormat(bcp47, {
    day: "numeric",
    month: "short",
  }).format(date);
}

function formatEpoch(value?: number | null, bcp47 = "en-US") {
  return value ? formatDate(new Date(value * 1000).toISOString(), bcp47) : "";
}

type DateGroupKey = "today" | "yesterday" | "earlier";

function getDateGroupKey(value?: string | null): DateGroupKey {
  const date = parseEntryDate(value);
  if (!date) return "earlier";
  const now = new Date();
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const startOfEntry = new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
  const dayDiff = Math.round((startOfToday - startOfEntry) / 86_400_000);
  if (dayDiff <= 0) return "today";
  if (dayDiff === 1) return "yesterday";
  return "earlier";
}

function formatDateGroupLabel(group: DateGroupKey, bcp47 = "en-US"): string {
  if (group === "earlier") {
    return bcp47.startsWith("es") ? "Anteriores" : "Earlier";
  }
  const rtf = new Intl.RelativeTimeFormat(bcp47, { numeric: "auto" });
  const raw = rtf.format(group === "today" ? 0 : -1, "day");
  return raw.charAt(0).toUpperCase() + raw.slice(1);
}

function App() {
  const [locale, setLocale] = useState<LocaleCode>(getInitialLocale);
  const t = useMemo(() => createTranslator(locale), [locale]);
  const localeMeta = useMemo(() => getLocaleMeta(locale), [locale]);
  const [session, setSession] = useState<Session | null>(null);
  const [sessionError, setSessionError] = useState("");
  const [feeds, setFeeds] = useState<Feed[]>([]);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [activeView, setActiveView] = useState<ViewKey>("unread");
  const [feedFilter, setFeedFilter] = useState<EntryFilter>("unread");
  const [selectedEntry, setSelectedEntry] = useState<Entry | null>(null);
  const [search, setSearch] = useState("");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [page, setPage] = useState(0);
  const [dateFilter, setDateFilter] = useState<DateFilter>("all");
  const [sortOrder, setSortOrder] = useState<EntrySort>("newest");
  const [hasNextPage, setHasNextPage] = useState(false);
  const [busy, setBusy] = useState(false);
  const [pageNotice, setPageNotice] = useState("");
  const [addOpen, setAddOpen] = useState(false);
  const [mobileNavOpen, setMobileNavOpen] = useState(false);
  const [folderOpen, setFolderOpen] = useState<Record<string, boolean>>(getSavedFolderOpen);
  const [renamingFolder, setRenamingFolder] = useState<string | null>(null);
  const [folderNameDraft, setFolderNameDraft] = useState("");
  const [helpOpen, setHelpOpen] = useState(false);
  const [healthOpen, setHealthOpen] = useState(false);
  const [healthFilter, setHealthFilter] = useState<"all" | "failing" | "inactive">("failing");
  const [healthSelectedIds, setHealthSelectedIds] = useState<string[]>([]);
  const [healthBusy, setHealthBusy] = useState(false);
  const [boards, setBoards] = useState<Board[]>([]);
  const [newBoardName, setNewBoardName] = useState("");
  const [boardNoteDraft, setBoardNoteDraft] = useState("");
  const [boardPickerId, setBoardPickerId] = useState("");
  const [undoReadIds, setUndoReadIds] = useState<string[]>([]);
  const [highlightDraft, setHighlightDraft] = useState("");
  const [typographyOpen, setTypographyOpen] = useState(false);
  const [readerFont, setReaderFont] = useState<ReaderFont>(() => loadReaderTypography().font);
  const [readerSize, setReaderSize] = useState<ReaderSize>(() => loadReaderTypography().size);
  const [readerWidth, setReaderWidth] = useState<ReaderWidth>(() => loadReaderTypography().width);
  const [rulesOpen, setRulesOpen] = useState(false);
  const [rules, setRules] = useState<FilterRule[]>([]);
  const [rulePattern, setRulePattern] = useState("");
  const [ruleField, setRuleField] = useState<FilterRule["match_field"]>("title");
  const [ruleAction, setRuleAction] = useState<FilterRule["action"]>("mute");
  const [ruleExpiresDays, setRuleExpiresDays] = useState<"" | "1" | "7" | "30">("");
  const [ruleTargetBoardId, setRuleTargetBoardId] = useState("");
  const [rulesBusy, setRulesBusy] = useState(false);
  const [markReadOnScroll, setMarkReadOnScroll] = useState(false);
  const [dedupEnabled, setDedupEnabled] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [preferencesLoaded, setPreferencesLoaded] = useState(false);
  const [preferencesError, setPreferencesError] = useState("");
  const [refreshingFeed, setRefreshingFeed] = useState<string | null>(null);
  const [refreshingFolder, setRefreshingFolder] = useState<string | null>(null);
  const [opmlPreview, setOpmlPreview] = useState<OpmlPreview | null>(null);
  const [opmlPreviewXml, setOpmlPreviewXml] = useState("");
  const [opmlFileName, setOpmlFileName] = useState("");
  const [opmlBusy, setOpmlBusy] = useState(false);
  const entryRequestRef = useRef(0);
  const [entriesQueryKey, setEntriesQueryKey] = useState("");
  const [selectionQueryKey, setSelectionQueryKey] = useState("");
  const queryKeyRef = useRef("");
  const loadEntriesRef = useRef<() => Promise<void>>(async () => undefined);
  const readerNeighborsRef = useRef<{ entryId: string; previousId?: string; nextId?: string } | null>(null);
  const articleScrollRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const [mcpCopied, setMcpCopied] = useState(false);
  const [mcpUrlCopied, setMcpUrlCopied] = useState(false);
  const [mcpTokenCopied, setMcpTokenCopied] = useState(false);
  const [mcpConfigCopied, setMcpConfigCopied] = useState(false);
  const [mcpCopyError, setMcpCopyError] = useState("");
  const [mcpTokens, setMcpTokens] = useState<McpToken[]>([]);
  const [mcpTokensLoaded, setMcpTokensLoaded] = useState(false);
  const [mcpTokensError, setMcpTokensError] = useState("");
  const [mcpTokenName, setMcpTokenName] = useState("");
  const [mcpTokenBusy, setMcpTokenBusy] = useState(false);
  const [mcpTokenFormError, setMcpTokenFormError] = useState("");
  const [createdMcpToken, setCreatedMcpToken] = useState<CreatedMcpToken | null>(null);
  const [layoutMode, setLayoutMode] = useState<LayoutMode>(getSavedLayout);
  const [layoutDensity, setLayoutDensity] = useState<LayoutDensity>(getSavedDensity);
  const [theme, setTheme] = useState<ThemeMode>(getSavedTheme);
  const [externalImagesEnabled, setExternalImagesEnabled] = useState(false);
  const [articleRetentionDays, setArticleRetentionDays] = useState<0 | 90 | 180 | 365>(0);
  const [feedRefreshMinutes, setFeedRefreshMinutes] = useState<FeedRefreshMinutes>(0);
  const [keyboardShortcutsEnabled, setKeyboardShortcutsEnabled] = useState(true);
  const [fullTextBusyEntryId, setFullTextBusyEntryId] = useState<string | null>(null);
  const [fullTextError, setFullTextError] = useState<{ entryId: string; message: string } | null>(null);
  const [unsubscribingFeed, setUnsubscribingFeed] = useState<Feed | null>(null);
  const [unsubscribeBusy, setUnsubscribeBusy] = useState(false);
  const [newFolderFeed, setNewFolderFeed] = useState<Feed | null>(null);
  const [newFolderDraft, setNewFolderDraft] = useState("");
  const [newFolderBusy, setNewFolderBusy] = useState(false);
  const autoFullTextAttemptsRef = useRef(new Set<string>());
  const [fullTextViewById, setFullTextViewById] = useState<Record<string, "source" | "full">>({});
  const [selectedEntryIds, setSelectedEntryIds] = useState<string[]>([]);
  const [bulkBusy, setBulkBusy] = useState(false);
  const [backupFile, setBackupFile] = useState<File | null>(null);
  const [backupPreview, setBackupPreview] = useState<{ subscriptions: number; articleStates: number; savedArticles: number } | null>(null);
  const [backupBusy, setBackupBusy] = useState(false);
  const [backupError, setBackupError] = useState("");
  const [backupNotice, setBackupNotice] = useState("");
  const preferenceDraftRef = useRef<Preferences | null>(null);
  const confirmedPreferencesRef = useRef<Preferences | null>(null);
  const preferenceWriteChainRef = useRef<Promise<void>>(Promise.resolve());
  const preferenceTimerRef = useRef<number | null>(null);
  const preferenceLoadRequestRef = useRef(0);
  const preferencesWritesPausedRef = useRef(false);
  const feedViewWriteChainsRef = useRef(new Map<string, Promise<void>>());
  const feedViewWriteRevisionsRef = useRef(new Map<string, number>());

  const addDialogRef = useDialogFocus(addOpen, () => setAddOpen(false));
  const settingsDialogRef = useDialogFocus(settingsOpen, () => setSettingsOpen(false));
  const helpDialogRef = useDialogFocus(helpOpen, () => setHelpOpen(false));
  const opmlDialogRef = useDialogFocus(Boolean(opmlPreview), () => {
    if (!opmlBusy) setOpmlPreview(null);
  });
  const unsubscribeDialogRef = useDialogFocus(Boolean(unsubscribingFeed), () => {
    if (!unsubscribeBusy) setUnsubscribingFeed(null);
  });
  const newFolderDialogRef = useDialogFocus(Boolean(newFolderFeed), () => {
    if (!newFolderBusy) setNewFolderFeed(null);
  });

  const feedsById = useMemo(() => new Map(feeds.map((feed) => [feed.id, feed])), [feeds]);
  const selectedFeedId = typeof activeView === "string" && activeView.startsWith("feed:")
    ? activeView.slice(5)
    : undefined;
  const activeFolderName = activeView.startsWith("folder:")
    ? activeView.slice("folder:".length)
    : undefined;
  const activeBoardId = activeView.startsWith("board:")
    ? activeView.slice("board:".length)
    : undefined;
  const activeBoard = activeBoardId
    ? boards.find((board) => board.id === activeBoardId)
    : undefined;
  const activeFeed = selectedFeedId ? feedsById.get(selectedFeedId) : undefined;
  const activeFolderFeeds = activeFolderName
    ? feeds.filter((feed) => feed.folder === activeFolderName)
    : [];
  const activeFolderErrorCount = activeFolderFeeds.filter((feed) => Boolean(feed.last_error)).length;
  const activeLayoutMode = activeFeed?.layout_mode || layoutMode;
  const activeLayoutDensity = activeFeed?.layout_density || layoutDensity;
  const filter: EntryFilter = activeFeed
    ? feedFilter
    : activeFolderName ? feedFilter
    : activeView === "saved" ? "saved"
    : activeView === "all" ? "all"
    : activeView === "read" ? "read"
    : activeView === "recently_read" ? "recently_read"
    : "unread";
  const queryKey = JSON.stringify({
    view: activeView,
    feed: selectedFeedId || null,
    folder: activeFolderName || null,
    board: activeBoardId || null,
    state: filter,
    search: debouncedSearch,
    date: dateFilter,
    sort: sortOrder,
    page,
  });
  queryKeyRef.current = queryKey;
  const visibleEntries = entriesQueryKey === queryKey ? entries : [];
  const visibleSelectedEntryIds = selectionQueryKey === queryKey ? selectedEntryIds : [];
  const externalImagesAllowed = preferencesLoaded && externalImagesEnabled;
  const unreadTotal = feeds.reduce((sum, feed) => sum + feed.unread_count, 0);

  const loadSession = useCallback(async () => {
    setSessionError("");
    try {
      setSession(await api<Session>("/api/session"));
    } catch (error) {
      setSession({ authenticated: false });
      setSessionError(error instanceof Error ? error.message : t("signin.unreachable"));
    }
  }, [t]);

  const loadFeeds = useCallback(async () => {
    try {
      setFeeds(await api<Feed[]>("/api/feeds"));
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : t("error.loadFeeds"));
    }
  }, [t]);

  const saveFeedViewPreference = useCallback((feedId: string, preference: FeedViewPreference) => {
    setPageNotice("");
    setFeeds((current) => current.map((feed) => feed.id === feedId
      ? { ...feed, layout_mode: preference.layout_mode, layout_density: preference.layout_density }
      : feed));

    const revision = (feedViewWriteRevisionsRef.current.get(feedId) || 0) + 1;
    feedViewWriteRevisionsRef.current.set(feedId, revision);
    const previous = feedViewWriteChainsRef.current.get(feedId) || Promise.resolve();
    const write = previous
      .catch(() => undefined)
      .then(async () => {
        await api<FeedViewPreference>(`/api/feeds/${encodeURIComponent(feedId)}/view`, {
          method: "PUT",
          body: JSON.stringify(preference),
        });
      });
    const settled = write.catch((error: unknown) => {
      if (feedViewWriteRevisionsRef.current.get(feedId) !== revision) return;
      setPageNotice(error instanceof Error ? t("error.saveFeedView", { message: error.message }) : t("error.saveFeedViewGeneric"));
      void loadFeeds();
    });
    feedViewWriteChainsRef.current.set(feedId, settled);
  }, [loadFeeds, t]);

  const loadBoards = useCallback(async () => {
    try {
      setBoards(await api<Board[]>("/api/boards"));
    } catch {
      // Non-blocking: boards can be loaded later.
    }
  }, []);

  const loadPreferences = useCallback(async () => {
    setPreferencesError("");
    const requestId = ++preferenceLoadRequestRef.current;
    try {
      const saved = await api<Preferences>("/api/preferences");
      if (requestId !== preferenceLoadRequestRef.current) return;
      preferenceDraftRef.current = saved;
      confirmedPreferencesRef.current = saved;
      setTheme(saved.theme);
      setExternalImagesEnabled(saved.external_images_enabled);
      setArticleRetentionDays(saved.article_retention_days);
      setFeedRefreshMinutes(saved.feed_refresh_minutes);
      setKeyboardShortcutsEnabled(saved.keyboard_shortcuts_enabled);
      setDedupEnabled(Boolean(saved.dedup_enabled));
      setMarkReadOnScroll(Boolean(saved.mark_read_on_scroll));
      setPreferencesLoaded(true);
    } catch (error) {
      if (requestId !== preferenceLoadRequestRef.current) return;
      setPreferencesLoaded(false);
      setPreferencesError(error instanceof Error ? error.message : t("error.loadPreferences"));
    }
  }, [t]);

  const enqueuePreferenceSave = useCallback(() => {
    if (preferencesWritesPausedRef.current || !preferenceDraftRef.current || !preferencesLoaded) return;
    if (preferenceTimerRef.current !== null) window.clearTimeout(preferenceTimerRef.current);
    preferenceTimerRef.current = window.setTimeout(() => {
      preferenceTimerRef.current = null;
      const persistLatest = async () => {
        if (preferencesWritesPausedRef.current) return;
        const draft = preferenceDraftRef.current;
        const confirmed = confirmedPreferencesRef.current;
        if (!draft || JSON.stringify(draft) === JSON.stringify(confirmed)) return;
        try {
          const saved = await api<Preferences>("/api/preferences", {
            method: "PUT",
            body: JSON.stringify(draft),
          });
          const refreshIntervalChanged = confirmed?.feed_refresh_minutes !== saved.feed_refresh_minutes;
          confirmedPreferencesRef.current = saved;
          setPreferencesError("");
          if (refreshIntervalChanged) {
            void loadFeeds();
          }
          if (preferenceDraftRef.current && JSON.stringify(preferenceDraftRef.current) !== JSON.stringify(saved)) {
            enqueuePreferenceSave();
          }
        } catch (error) {
          setPreferencesError(error instanceof Error ? error.message : t("error.savePreferences"));
        }
      };
      preferenceWriteChainRef.current = preferenceWriteChainRef.current.then(persistLatest, persistLatest);
    }, 250);
  }, [preferencesLoaded, t]);

  const updatePreference = useCallback((patch: Partial<Preferences>) => {
    const current = preferenceDraftRef.current;
    if (!preferencesLoaded || !current || preferencesWritesPausedRef.current) return;
    const next = { ...current, ...patch };
    preferenceDraftRef.current = next;
    setTheme(next.theme);
    setExternalImagesEnabled(next.external_images_enabled);
    setArticleRetentionDays(next.article_retention_days);
    setFeedRefreshMinutes(next.feed_refresh_minutes);
    setKeyboardShortcutsEnabled(next.keyboard_shortcuts_enabled);
    setDedupEnabled(Boolean(next.dedup_enabled));
    setMarkReadOnScroll(Boolean(next.mark_read_on_scroll));
    enqueuePreferenceSave();
  }, [enqueuePreferenceSave, preferencesLoaded]);

  const loadEntries = useCallback(async (signal?: AbortSignal) => {
    const requestId = ++entryRequestRef.current;
    setBusy(true);
    setPageNotice("");
    setUndoReadIds([]);
    if (activeBoardId) {
      try {
        const boardEntries = await api<BoardEntry[]>(
          `/api/boards/${encodeURIComponent(activeBoardId)}/entries`,
          { signal },
        );
        if (requestId !== entryRequestRef.current) return;
        const mapped: Entry[] = boardEntries.map((item) => ({
          ...item.entry,
          note: item.note ?? null,
          highlights: item.highlights ?? [],
        }));
        setEntries(mapped);
        setEntriesQueryKey(queryKey);
        setHasNextPage(false);
        setSelectedEntry((current) =>
          current ? mapped.find((entry) => entry.id === current.id) || current : null,
        );
      } catch (error) {
        if (requestId !== entryRequestRef.current || (error instanceof Error && error.name === "AbortError")) return;
        setEntries([]);
        setEntriesQueryKey(queryKey);
        setHasNextPage(false);
        setPageNotice(error instanceof Error ? error.message : t("error.loadEntries"));
      } finally {
        if (requestId === entryRequestRef.current) setBusy(false);
      }
      return;
    }
    const params = new URLSearchParams({
      state: filter,
      sort: filter === "recently_read" ? "recent_read" : sortOrder,
      limit: String(PAGE_SIZE + 1),
      offset: String(page * PAGE_SIZE),
    });
    if (selectedFeedId) params.set("feed_id", selectedFeedId);
    if (activeFolderName) params.set("folder", activeFolderName);
    if (debouncedSearch) params.set("q", debouncedSearch);
    const dateWindowDays: Record<Exclude<DateFilter, "all">, number> = { day: 1, week: 7, month: 30 };
    if (dateFilter !== "all") {
      params.set("after", new Date(Date.now() - dateWindowDays[dateFilter] * 24 * 60 * 60 * 1000).toISOString());
    }
    try {
      const value = await api<Entry[]>("/api/entries?" + params.toString(), { signal });
      if (requestId !== entryRequestRef.current) return;
      const pageEntries = value.slice(0, PAGE_SIZE);
      if (page > 0 && pageEntries.length === 0) {
        setPage((current) => Math.max(0, current - 1));
        return;
      }
      setEntries(pageEntries);
      setEntriesQueryKey(queryKey);
      setHasNextPage(value.length > PAGE_SIZE);
      setSelectedEntry((current) =>
        current ? pageEntries.find((entry) => entry.id === current.id) || current : null,
      );
    } catch (error) {
      if (requestId !== entryRequestRef.current || (error instanceof Error && error.name === "AbortError")) return;
      setEntries([]);
      setEntriesQueryKey(queryKey);
      setHasNextPage(false);
      setPageNotice(error instanceof Error ? error.message : t("error.loadEntries"));
    } finally {
      if (requestId === entryRequestRef.current) setBusy(false);
    }
  }, [activeBoardId, activeFolderName, dateFilter, debouncedSearch, filter, page, queryKey, selectedFeedId, sortOrder, t]);

  loadEntriesRef.current = loadEntries;

  async function toggleEntry(entry: Entry, kind: "read" | "save") {
    const requestQueryKey = queryKeyRef.current;
    const field = kind === "read" ? "is_read" : "is_saved";
    const value = !entry[field];
    try {
      await api("/api/entries/" + encodeURIComponent(entry.id) + "/" + kind, {
        method: "POST",
        body: JSON.stringify({ [kind === "read" ? "read" : "saved"]: value }),
      });
      const update = (item: Entry) => item.id === entry.id ? { ...item, [field]: value } : item;
      setEntries((current) => current.map(update));
      setSelectedEntry((current) => current ? update(current) : null);
      if (kind === "save" && !value && !feeds.some((feed) => feed.id === entry.feed_id) && selectedEntry?.id === entry.id) {
        setSelectedEntry(null);
      }
      if (queryKeyRef.current === requestQueryKey) await loadEntriesRef.current();
      await loadFeeds();
    } catch (error) {
      if (queryKeyRef.current === requestQueryKey) {
        setPageNotice(error instanceof Error ? error.message : t("error.updateEntry"));
      }
    }
  }

  async function extractFullText(entry: Entry) {
    if (fullTextBusyEntryId === entry.id || !safeHttpUrl(entry.url)) return;
    setFullTextBusyEntryId(entry.id);
    setFullTextError(null);
    try {
      const result = await api<{ full_text_html: string; fetched_at: number }>(
        `/api/entries/${encodeURIComponent(entry.id)}/extract`,
        { method: "POST" },
      );
      const update = (item: Entry) => item.id === entry.id
        ? { ...item, full_text_html: result.full_text_html }
        : item;
      setEntries((current) => current.map(update));
      setSelectedEntry((current) => current ? update(current) : null);
      setFullTextViewById((current) => ({ ...current, [entry.id]: "full" }));
    } catch (error) {
      setFullTextError({
        entryId: entry.id,
        message: error instanceof Error ? error.message : t("error.extractText"),
      });
    } finally {
      setFullTextBusyEntryId((current) => (current === entry.id ? null : current));
    }
  }

  useEffect(() => {
    if (
      !externalImagesEnabled ||
      !selectedEntry ||
      selectedEntry.full_text_html ||
      fullTextBusyEntryId === selectedEntry.id ||
      fullTextError?.entryId === selectedEntry.id ||
      autoFullTextAttemptsRef.current.has(selectedEntry.id)
    ) return;

    const sourceHtml = selectedEntry.content_html || selectedEntry.summary;
    if (safeReaderHtml(sourceHtml, selectedEntry.url, true).includes("<img")) return;

    autoFullTextAttemptsRef.current.add(selectedEntry.id);
    void extractFullText(selectedEntry);
  }, [externalImagesEnabled, fullTextBusyEntryId, fullTextError, selectedEntry]);

  async function updateSelectedEntries(change: { read?: boolean; saved?: boolean }) {
    const ids = selectionQueryKey === queryKey ? selectedEntryIds.filter((id) => visibleEntries.some((entry) => entry.id === id)) : [];
    const requestQueryKey = queryKey;
    if (!ids.length || bulkBusy || entriesQueryKey !== queryKey) return;
    setBulkBusy(true);
    setPageNotice("");
    try {
      await api("/api/entries/bulk", {
        method: "POST",
        body: JSON.stringify({ ids, ...change }),
      });
      const updatedCount = ids.length;
      if (queryKeyRef.current === requestQueryKey) {
        setSelectedEntryIds([]);
        setSelectionQueryKey("");
        await loadEntriesRef.current();
      }
      await loadFeeds();
      if (queryKeyRef.current === requestQueryKey) {
        setPageNotice(t("notice.bulkUpdated", { count: updatedCount }));
        if (change.read === true) setUndoReadIds(ids);
        else setUndoReadIds([]);
      }
    } catch (error) {
      if (queryKeyRef.current === requestQueryKey) {
        setPageNotice(error instanceof Error ? error.message : t("error.bulkUpdate"));
      }
    } finally {
      setBulkBusy(false);
    }
  }

  async function markAllRead(
    scope: { feed_id?: string; folder?: string; older_than_days?: number; entry_ids?: string[] },
    label: string,
  ) {
    const requestQueryKey = queryKey;
    if (bulkBusy) return;
    setBulkBusy(true);
    setPageNotice("");
    setUndoReadIds([]);
    try {
      const result = await api<{ updated: number; entry_ids?: string[] }>("/api/entries/read-all", {
        method: "POST",
        body: JSON.stringify(scope),
      });
      if (queryKeyRef.current === requestQueryKey) {
        setSelectedEntryIds([]);
        setSelectionQueryKey("");
        await loadEntriesRef.current();
        setSelectedEntry((current) => {
          if (!current || result.updated === 0) return current;
          if (result.entry_ids && !result.entry_ids.includes(current.id)) return current;
          const currentFeed = feedsById.get(current.feed_id);
          const inScope = scope.feed_id
            ? current.feed_id === scope.feed_id
            : scope.folder ? currentFeed?.folder === scope.folder : true;
          return inScope ? { ...current, is_read: true } : current;
        });
      }
      await loadFeeds();
      if (queryKeyRef.current === requestQueryKey) {
        setPageNotice(t("notice.readAllDone", { count: result.updated, label }));
        if (result.entry_ids && result.entry_ids.length > 0) setUndoReadIds(result.entry_ids);
      }
    } catch (error) {
      if (queryKeyRef.current === requestQueryKey) {
        setPageNotice(error instanceof Error ? error.message : t("error.markAllRead"));
      }
    } finally {
      setBulkBusy(false);
    }
  }

  async function undoLastMarkRead() {
    if (undoReadIds.length === 0 || bulkBusy) return;
    const ids = undoReadIds;
    setBulkBusy(true);
    setUndoReadIds([]);
    try {
      await api("/api/entries/bulk", {
        method: "POST",
        body: JSON.stringify({ ids, read: false }),
      });
      await loadEntriesRef.current();
      await loadFeeds();
      setPageNotice(`Restored ${ids.length} article${ids.length === 1 ? "" : "s"} to unread.`);
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : t("error.bulkUpdate"));
    } finally {
      setBulkBusy(false);
    }
  }

  async function markRelativeRead(entry: Entry, direction: "above" | "below") {
    const idx = visibleEntries.findIndex((item) => item.id === entry.id);
    if (idx === -1) return;
    const slice = direction === "above" ? visibleEntries.slice(0, idx) : visibleEntries.slice(idx + 1);
    const ids = slice.filter((item) => !item.is_read).map((item) => item.id);
    if (ids.length === 0) return;
    await markAllRead({ entry_ids: ids }, direction === "above" ? "above" : "below");
  }

  useEffect(() => {
    try {
      localStorage.setItem(
        TYPOGRAPHY_STORAGE_KEY,
        JSON.stringify({ font: readerFont, size: readerSize, width: readerWidth }),
      );
    } catch {
      // Ignore storage quota errors.
    }
  }, [readerFont, readerSize, readerWidth]);

  async function ensureHighlightBoardId(): Promise<string> {
    if (activeBoardId) return activeBoardId;
    if (boards.length > 0) return boardPickerId || boards[0].id;
    const created = await api<Board>("/api/boards", {
      method: "POST",
      body: JSON.stringify({ name: "Highlights" }),
    });
    setBoards((prev) => [...prev, created]);
    return created.id;
  }

  async function saveEntryHighlights(entry: Entry, nextHighlights: string[]) {
    try {
      const targetBoardId = await ensureHighlightBoardId();
      await api(`/api/boards/${encodeURIComponent(targetBoardId)}/entries/${encodeURIComponent(entry.id)}`, {
        method: "POST",
        body: JSON.stringify({ note: entry.note ?? null, highlights: nextHighlights }),
      });
      const update = (item: Entry) => item.id === entry.id ? { ...item, highlights: nextHighlights } : item;
      setEntries((prev) => prev.map(update));
      setSelectedEntry((prev) => prev ? update(prev) : null);
      setHighlightDraft("");
      void loadBoards();
      setPageNotice("Highlight saved.");
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : "Could not save highlight.");
    }
  }

  function handleReaderMouseUp() {
    if (!selectedEntry) return;
    const selection = window.getSelection()?.toString().trim() || "";
    if (selection.length >= 3 && selection.length <= 500) {
      setHighlightDraft(selection);
    } else if (highlightDraft) {
      setHighlightDraft("");
    }
  }

  async function copyEntryMarkdown(entry: Entry) {
    const lines = [`# ${entry.title}`];
    if (entry.author) lines.push(`Author: ${entry.author}`);
    if (entry.url) lines.push(`Source: ${entry.url}`);
    if (entry.note) lines.push("", "## Notes", entry.note);
    if (entry.highlights && entry.highlights.length > 0) {
      lines.push("", "## Highlights");
      for (const h of entry.highlights) lines.push(`> ${h}`);
    }
    try {
      await navigator.clipboard.writeText(lines.join("\n"));
      setPageNotice("Copied Markdown to clipboard.");
    } catch {
      setPageNotice("Could not copy Markdown.");
    }
  }

  async function chooseBackupFile(event: ChangeEvent<HTMLInputElement>) {
    const file = event.currentTarget.files?.[0];
    setBackupFile(null);
    setBackupPreview(null);
    setBackupError("");
    setBackupNotice("");
    if (!file) return;
    if (file.size > MAX_BACKUP_FILE_BYTES) {
      setBackupError(t("error.backupTooLarge"));
      event.currentTarget.value = "";
      return;
    }
    try {
      const parsed = JSON.parse(await file.text()) as Partial<AccountBackup>;
      if (
        parsed.version !== 1 ||
        !parsed.preferences ||
        !Array.isArray(parsed.subscriptions) ||
        !Array.isArray(parsed.article_states) ||
        (parsed.saved_articles !== undefined && !Array.isArray(parsed.saved_articles)) ||
        parsed.subscriptions.length > 500 ||
        parsed.article_states.length > 50_000 ||
        (parsed.saved_articles?.length || 0) > 50_000
      ) {
        throw new Error(t("error.backupInvalid"));
      }
      setBackupFile(file);
      setBackupPreview({
        subscriptions: parsed.subscriptions.length,
        articleStates: parsed.article_states.length,
        savedArticles: parsed.saved_articles?.length || 0,
      });
    } catch (error) {
      setBackupError(error instanceof Error ? error.message : t("error.backupRead"));
      event.currentTarget.value = "";
    }
  }

  async function importAccountBackup() {
    if (!backupFile || !backupPreview || backupBusy) return;
    setBackupBusy(true);
    setBackupError("");
    setBackupNotice("");
    try {
      if (preferenceTimerRef.current !== null) {
        window.clearTimeout(preferenceTimerRef.current);
        preferenceTimerRef.current = null;
      }
      const pendingPreferences = preferenceDraftRef.current;
      if (pendingPreferences && JSON.stringify(pendingPreferences) !== JSON.stringify(confirmedPreferencesRef.current)) {
        const persistPending = async () => {
          const saved = await api<Preferences>("/api/preferences", {
            method: "PUT",
            body: JSON.stringify(pendingPreferences),
          });
          confirmedPreferencesRef.current = saved;
        };
        preferenceWriteChainRef.current = preferenceWriteChainRef.current.then(persistPending, persistPending);
      }
      await preferenceWriteChainRef.current;
      preferencesWritesPausedRef.current = true;
      setPreferencesLoaded(false);
      const document = JSON.parse(await backupFile.text()) as AccountBackup;
      const result = await api<BackupImportResult>("/api/backup/import", {
        method: "POST",
        body: JSON.stringify(document),
      });
      setBackupFile(null);
      setBackupPreview(null);
      setBackupNotice(t("notice.backupImported", {
        feeds: result.subscriptions_added,
        states: result.article_states_imported,
        saved: result.saved_articles_imported,
      }));
      await Promise.all([loadFeeds(), loadEntriesRef.current(), loadPreferences()]);
    } catch (error) {
      setBackupError(error instanceof Error ? error.message : t("error.backupImport"));
      if (!preferencesLoaded) await loadPreferences();
    } finally {
      preferencesWritesPausedRef.current = false;
      setBackupBusy(false);
    }
  }

  async function copyMcpValue(value: string, setCopied: (next: boolean) => void) {
    try {
      await navigator.clipboard.writeText(value);
      setMcpCopyError("");
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      setMcpCopyError(t("settings.mcpCopyError"));
    }
  }

  const loadMcpTokens = useCallback(async () => {
    setMcpTokensError("");
    try {
      const tokens = await api<McpToken[]>("/api/mcp/tokens");
      setMcpTokens(tokens);
      setMcpTokensLoaded(true);
    } catch (error) {
      setMcpTokensError(error instanceof Error ? error.message : t("settings.mcpTokenLoadError"));
    }
  }, [t]);

  async function createMcpToken(event: FormEvent) {
    event.preventDefault();
    const trimmed = mcpTokenName.trim();
    if (!trimmed) return;
    setMcpTokenBusy(true);
    setMcpTokenFormError("");
    try {
      const created = await api<CreatedMcpToken>("/api/mcp/tokens", {
        method: "POST",
        body: JSON.stringify({ name: trimmed }),
      });
      setCreatedMcpToken(created);
      setMcpTokenName("");
      setMcpTokens((current) => [
        {
          id: created.id,
          name: created.name,
          token_prefix: created.token_prefix,
          created_at: created.created_at,
          last_used_at: null,
        },
        ...current,
      ]);
      setMcpTokensLoaded(true);
    } catch (error) {
      setMcpTokenFormError(error instanceof Error ? error.message : t("settings.mcpTokenCreateError"));
    } finally {
      setMcpTokenBusy(false);
    }
  }

  async function revokeMcpToken(tokenId: string) {
    setMcpTokensError("");
    try {
      await api<void>(`/api/mcp/tokens/${encodeURIComponent(tokenId)}`, { method: "DELETE" });
      setMcpTokens((current) => current.filter((item) => item.id !== tokenId));
      setCreatedMcpToken((current) => (current?.id === tokenId ? null : current));
    } catch (error) {
      setMcpTokensError(error instanceof Error ? error.message : t("settings.mcpTokenRevokeError"));
    }
  }

  useEffect(() => {
    if (settingsOpen && session?.authenticated && session.remote_mcp_enabled !== false) {
      void loadMcpTokens();
    }
  }, [loadMcpTokens, session?.authenticated, session?.remote_mcp_enabled, settingsOpen]);

  useEffect(() => {
    document.documentElement.lang = localeMeta.bcp47;
    document.documentElement.dir = localeMeta.dir;
    saveLocale(locale);
  }, [locale, localeMeta.bcp47, localeMeta.dir]);

  useEffect(() => { void loadSession(); }, [loadSession]);
  useEffect(() => {
    const timer = window.setTimeout(() => setDebouncedSearch(search.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [search]);
  useEffect(() => { setPage(0); }, [dateFilter, debouncedSearch]);
  useEffect(() => { setSelectedEntry(null); }, [debouncedSearch]);
  useEffect(() => {
    setSelectedEntryIds([]);
    setSelectionQueryKey("");
  }, [queryKey]);
  useEffect(() => {
    try {
      window.localStorage.setItem("reader-layout", layoutMode);
    } catch {
      // The selected view still works when browser storage is unavailable.
    }
  }, [layoutMode]);
  useEffect(() => {
    try {
      window.localStorage.setItem("reader-layout-density", layoutDensity);
    } catch {
      // The selected density still works when browser storage is unavailable.
    }
  }, [layoutDensity]);
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    document.querySelector('meta[name="theme-color"]')?.setAttribute(
      "content",
      theme === "dark" ? "#111111" : "#ffffff",
    );
    try {
      window.localStorage.setItem("reader-theme", theme);
    } catch {
      // The selected theme still works for the current page.
    }
  }, [theme]);
  useEffect(() => {
    if (session?.authenticated) {
      setPreferencesLoaded(false);
      void loadPreferences();
    } else {
      preferenceLoadRequestRef.current += 1;
      setPreferencesLoaded(false);
      preferenceDraftRef.current = null;
      confirmedPreferencesRef.current = null;
      setSelectedEntry(null);
    }
  }, [session, loadPreferences]);
  useEffect(() => {
    if (session?.authenticated) {
      void loadFeeds();
      void loadBoards();
    }
  }, [session, loadFeeds]);
  useEffect(() => {
    if (!session?.authenticated) return;
    const controller = new AbortController();
    void loadEntries(controller.signal);
    return () => controller.abort();
  }, [session, loadEntries]);
  useEffect(() => {
    try {
      window.localStorage.setItem("reader-folder-open", JSON.stringify(folderOpen));
    } catch {
      // The folders remain usable for the current page if storage is unavailable.
    }
  }, [folderOpen]);

  const markEntryRead = useCallback(async (entry: Entry) => {
    if (entry.is_read) return;
    const requestQueryKey = queryKeyRef.current;
    const setReadState = (read: boolean) => {
      const update = (item: Entry) => item.id === entry.id ? { ...item, is_read: read } : item;
      setEntries((current) => current.map(update));
      setSelectedEntry((current) => current ? update(current) : null);
    };
    setReadState(true);
    try {
      await api("/api/entries/" + encodeURIComponent(entry.id) + "/read", {
        method: "POST",
        body: JSON.stringify({ read: true }),
      });
      await loadFeeds();
    } catch (error) {
      setReadState(false);
      if (queryKeyRef.current === requestQueryKey) {
        setPageNotice(error instanceof Error ? error.message : t("error.updateEntry"));
      }
    }
  }, [loadFeeds, t]);

  const selectEntry = useCallback((entry: Entry) => {
    const index = visibleEntries.findIndex((item) => item.id === entry.id);
    readerNeighborsRef.current = {
      entryId: entry.id,
      previousId: index > 0 ? visibleEntries[index - 1]?.id : undefined,
      nextId: index >= 0 ? visibleEntries[index + 1]?.id : undefined,
    };
    setSelectedEntry(entry.is_read ? entry : { ...entry, is_read: true });
    if (!entry.is_read) {
      void markEntryRead(entry);
    }
  }, [markEntryRead, visibleEntries]);

  const moveReader = useCallback((direction: "next" | "previous") => {
    if (!visibleEntries.length) return;
    const index = selectedEntry ? visibleEntries.findIndex((entry) => entry.id === selectedEntry.id) : -1;
    let target: Entry | undefined;
    if (index >= 0) {
      target = visibleEntries[direction === "next"
        ? Math.min(visibleEntries.length - 1, index + 1)
        : Math.max(0, index - 1)];
    } else {
      const neighbors = readerNeighborsRef.current;
      const neighborId = neighbors && neighbors.entryId === selectedEntry?.id
        ? direction === "next" ? neighbors.nextId : neighbors.previousId
        : undefined;
      target = visibleEntries.find((entry) => entry.id === neighborId);
      if (!target) target = visibleEntries[direction === "next" ? 0 : visibleEntries.length - 1];
    }
    if (target) selectEntry(target);
  }, [selectEntry, selectedEntry, visibleEntries]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        if (helpOpen) setHelpOpen(false);
        else if (unsubscribingFeed) {
          if (!unsubscribeBusy) setUnsubscribingFeed(null);
        } else if (newFolderFeed) {
          if (!newFolderBusy) setNewFolderFeed(null);
        } else if (opmlPreview) {
          if (!opmlBusy) setOpmlPreview(null);
        } else if (settingsOpen) setSettingsOpen(false);
        else if (addOpen) setAddOpen(false);
        else if (mobileNavOpen) setMobileNavOpen(false);
        else if (selectedEntry) setSelectedEntry(null);
        return;
      }
      if (!keyboardShortcutsEnabled) return;
      if (event.isComposing || event.keyCode === 229 || event.metaKey || event.ctrlKey || event.altKey) return;
      const target = event.target instanceof HTMLElement ? event.target : null;
      if (target?.closest("input, textarea, select, [contenteditable='true']")) return;
      if (addOpen || helpOpen || settingsOpen || opmlPreview || mobileNavOpen || unsubscribingFeed || newFolderFeed) return;
      if (event.key === "/") {
        event.preventDefault();
        searchInputRef.current?.focus();
        return;
      }
      if (event.key === "?") {
        setHelpOpen(true);
        return;
      }
      if ((event.key === "j" || event.key === "k") && visibleEntries.length) {
        event.preventDefault();
        moveReader(event.key === "j" ? "next" : "previous");
      }
      if (event.key === "s" && selectedEntry) {
        event.preventDefault();
        void toggleEntry(selectedEntry, "save");
      }
      if (event.key === "m" && selectedEntry) {
        event.preventDefault();
        void toggleEntry(selectedEntry, "read");
      }
      if (event.key === "v" && selectedEntry) {
        const url = safeHttpUrl(selectedEntry.url);
        if (url) {
          event.preventDefault();
          window.open(url, "_blank", "noopener,noreferrer");
        }
      }
      if (event.key === "o" || (event.key === "Enter" && selectedEntry && !target?.closest("button, a"))) {
        if (selectedEntry) {
          event.preventDefault();
          setSelectedEntry(null);
        } else if (event.key === "o" && visibleEntries.length) {
          event.preventDefault();
          selectEntry(visibleEntries[0]);
        }
      }
      if (event.key === "A" && event.shiftKey && !bulkBusy) {
        event.preventDefault();
        if (activeFeed) {
          void markAllRead({ feed_id: activeFeed.id }, `“${activeFeed.title}”`);
        } else if (activeFolderName) {
          void markAllRead({ folder: activeFolderName }, `“${activeFolderName}”`);
        } else {
          void markAllRead({}, t("nav.all"));
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activeFeed, activeFolderName, addOpen, bulkBusy, helpOpen, keyboardShortcutsEnabled, mobileNavOpen, moveReader, newFolderBusy, newFolderFeed, opmlBusy, opmlPreview, selectEntry, selectedEntry, settingsOpen, t, unsubscribeBusy, unsubscribingFeed, visibleEntries]);

  const filteredEntries = visibleEntries;

  const entryThumbnails = useMemo(() => {
    const thumbnails = new Map<string, string>();
    if (activeLayoutMode !== "cards" || !externalImagesAllowed) return thumbnails;
    for (const entry of filteredEntries) {
      const thumbnail = entryThumbnailProxyUrl(entry, feedsById.get(entry.feed_id));
      if (thumbnail) thumbnails.set(entry.id, thumbnail);
    }
    return thumbnails;
  }, [activeLayoutMode, externalImagesAllowed, feedsById, filteredEntries]);

function extractYouTubeVideoId(rawUrl?: string | null): string | null {
  if (!rawUrl) return null;
  try {
    const parsed = new URL(rawUrl);
    const host = parsed.hostname.toLowerCase();
    if (host === "youtu.be") {
      const id = parsed.pathname.split("/").filter(Boolean)[0];
      return id && /^[A-Za-z0-9_-]{11}$/.test(id) ? id : null;
    }
    if (host === "youtube.com" || host === "www.youtube.com" || host === "m.youtube.com") {
      const v = parsed.searchParams.get("v");
      if (v && /^[A-Za-z0-9_-]{11}$/.test(v)) return v;
      const segments = parsed.pathname.split("/").filter(Boolean);
      if ((segments[0] === "shorts" || segments[0] === "embed") && segments[1] && /^[A-Za-z0-9_-]{11}$/.test(segments[1])) {
        return segments[1];
      }
    }
  } catch {
    return null;
  }
  return null;
}

function EntryMediaPlayer({ entry }: { entry: Entry }) {
  const mediaUrl = safeHttpUrl(entry.media_url);
  const mediaType = (entry.media_type || "").toLowerCase();
  const youtubeId = extractYouTubeVideoId(entry.url);

  if (mediaUrl && mediaType.startsWith("audio/")) {
    return (
      <div className="reader-media reader-media-audio">
        <audio controls preload="none" src={mediaUrl}>
          <a href={mediaUrl} target="_blank" rel="noopener noreferrer">{mediaUrl}</a>
        </audio>
      </div>
    );
  }
  if (mediaUrl && mediaType.startsWith("video/")) {
    return (
      <div className="reader-media reader-media-video">
        <video controls preload="metadata" src={mediaUrl} />
      </div>
    );
  }
  if (youtubeId) {
    return (
      <div className="reader-media reader-media-embed">
        <iframe
          src={`https://www.youtube-nocookie.com/embed/${youtubeId}`}
          title={entry.title}
          loading="lazy"
          allow="accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture"
          allowFullScreen
        />
      </div>
    );
  }
  return null;
}

  const isFeedFailing = (feed: Feed) =>
    (feed.consecutive_failures ?? 0) > 0 || Boolean(feed.last_error);

  const isFeedInactive = (feed: Feed) => {
    const cutoff = Date.now() - 180 * 24 * 60 * 60 * 1000;
    const latest = feed.latest_entry_at ? Date.parse(feed.latest_entry_at) : NaN;
    if (!Number.isNaN(latest)) return latest < cutoff;
    if (feed.last_updated_at) return feed.last_updated_at * 1000 < cutoff;
    return false;
  };

  const failingFeedsCount = useMemo(
    () => feeds.filter((feed) => (feed.consecutive_failures ?? 0) > 0 || Boolean(feed.last_error)).length,
    [feeds],
  );

  const healthFilteredFeeds = useMemo(() => {
    if (healthFilter === "failing") return feeds.filter(isFeedFailing);
    if (healthFilter === "inactive") return feeds.filter(isFeedInactive);
    return feeds;
  }, [feeds, healthFilter]);

  const handleHealthRetrySelected = async () => {
    if (healthSelectedIds.length === 0) return;
    setHealthBusy(true);
    try {
      await Promise.allSettled(
        healthSelectedIds.map((id) => api(`/api/feeds/${encodeURIComponent(id)}/refresh`, { method: "POST" })),
      );
      await loadFeeds();
    } finally {
      setHealthBusy(false);
    }
  };

  const handleHealthDeleteSelected = async () => {
    if (healthSelectedIds.length === 0) return;
    setHealthBusy(true);
    try {
      await api("/api/feeds/bulk-delete", {
        method: "POST",
        body: JSON.stringify({ feed_ids: healthSelectedIds }),
      });
      setHealthSelectedIds([]);
      await loadFeeds();
      await loadEntries();
    } finally {
      setHealthBusy(false);
    }
  };

  const groupedFeeds = useMemo(() => {
    const result = new Map<string, Feed[]>();
    for (const feed of feeds) {
      const folderList = feed.folders && feed.folders.length > 0 ? feed.folders : [feed.folder || "Inbox"];
      for (const rawFolder of folderList) {
        const folder = rawFolder || "Inbox";
        const existing = result.get(folder) || [];
        if (!existing.some((item) => item.id === feed.id)) {
          result.set(folder, [...existing, feed]);
        }
      }
    }
    return Array.from(result.entries());
  }, [feeds]);

  useEffect(() => {
    if (articleScrollRef.current) articleScrollRef.current.scrollTop = 0;
    if (!selectedEntry) return;
    const escapedId = typeof CSS !== "undefined" && typeof CSS.escape === "function"
      ? CSS.escape(selectedEntry.id)
      : selectedEntry.id.replace(/["\\]/g, "\\$&");
    if (activeLayoutMode === "compact") {
      document.querySelector<HTMLElement>(`.inline-article-card[data-entry-id="${escapedId}"]`)
        ?.scrollIntoView({ block: "nearest", behavior: "smooth" });
    } else {
      document.querySelector<HTMLElement>(`.entry-card[data-entry-id="${escapedId}"]`)
        ?.scrollIntoView({ block: "nearest" });
    }
  }, [activeLayoutMode, selectedEntry?.id]);

  const chooseView = (view: ViewKey) => {
    setActiveView(view);
    setPage(0);
    if (view.startsWith("feed:") || view.startsWith("folder:")) setFeedFilter("unread");
    setSelectedEntry(null);
    setMobileNavOpen(false);
  };

  const setFilter = (next: EntryFilter) => {
    if (activeFeed || activeFolderName) {
      setFeedFilter(next);
      setPage(0);
      setSelectedEntry(null);
    } else {
      chooseView(next);
    }
  };

  const updateLayoutMode = (next: LayoutMode) => {
    if (activeFeed) {
      saveFeedViewPreference(activeFeed.id, {
        layout_mode: next,
        layout_density: activeLayoutDensity,
      });
    } else {
      setLayoutMode(next);
    }
  };

  const updateLayoutDensity = (next: LayoutDensity) => {
    if (activeFeed) {
      saveFeedViewPreference(activeFeed.id, {
        layout_mode: activeLayoutMode,
        layout_density: next,
      });
    } else {
      setLayoutDensity(next);
    }
  };

  const isFolderOpen = (folder: string) => folderOpen[folder] ?? true;
  const toggleFolderOpen = (folder: string) => {
    setFolderOpen((current) => ({ ...current, [folder]: !(current[folder] ?? true) }));
  };

  const setSourceFilter = (feedId: string) => {
    if (feedId) {
      setFeedFilter(filter);
      setActiveView("feed:" + feedId);
    } else if (activeFeed) {
      setActiveView(filter);
    }
    setPage(0);
    setSelectedEntry(null);
  };

  const discoverFeeds = async (url: string) => {
    const discovered = await api<{ candidates: FeedCandidate[] }>("/api/feeds/discover", {
      method: "POST",
      body: JSON.stringify({ url }),
    });
    return discovered.candidates;
  };

  const subscribeToFeed = async (url: string, folder: string) => {
    await api<Feed>("/api/feeds", {
      method: "POST",
      body: JSON.stringify({ url, folder }),
    });
    setAddOpen(false);
    await loadFeeds();
    chooseView("unread");
    setPageNotice(t("notice.feedAdded"));
  };

  const moveFeedToFolder = async (feed: Feed, folder: string) => {
    try {
      await api("/api/feeds/" + encodeURIComponent(feed.id), {
        method: "PATCH",
        body: JSON.stringify({ folder }),
      });
      await loadFeeds();
      setPageNotice(t("notice.feedMoved", { title: feed.title, folder }));
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : t("error.moveFeed"));
    }
  };

  const submitFolderRename = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!renamingFolder) return;
    const newName = folderNameDraft.trim();
    if (!newName) return;
    try {
      await api("/api/folders", {
        method: "PATCH",
        body: JSON.stringify({ from: renamingFolder, to: newName }),
      });
      if (renamingFolder !== newName) {
        setFolderOpen((current) => {
          const next = { ...current, [newName]: current[renamingFolder] ?? true };
          delete next[renamingFolder];
          return next;
        });
      }
      if (activeFolderName === renamingFolder) chooseView("folder:" + newName);
      setRenamingFolder(null);
      setFolderNameDraft("");
      await loadFeeds();
      setPageNotice(t("notice.folderRenamed", { folder: renamingFolder }));
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : t("error.renameFolder"));
    }
  };

  const importOpml = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    setPageNotice("");
    try {
      const xml = await file.text();
      const preview = await api<OpmlPreview>("/api/opml/preview", {
        method: "POST",
        headers: { "Content-Type": "application/xml" },
        body: xml,
      });
      setOpmlFileName(file.name);
      setOpmlPreviewXml(xml);
      setOpmlPreview(preview);
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : t("error.opmlImport"));
    }
  };

  const confirmOpmlImport = async () => {
    if (!opmlPreview || !opmlPreviewXml || opmlPreview.summary.new === 0) return;
    setOpmlBusy(true);
    try {
      const result = await api<{ imported: number; skipped: number }>("/api/opml/import", {
        method: "POST",
        headers: { "Content-Type": "application/xml" },
        body: opmlPreviewXml,
      });
      await loadFeeds();
      setOpmlPreview(null);
      setOpmlPreviewXml("");
      setPageNotice(t("notice.opmlImported", { imported: result.imported, skipped: result.skipped }));
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : t("error.opmlImport"));
    } finally {
      setOpmlBusy(false);
    }
  };

  const refreshFeed = async (feed: Feed) => {
    const requestQueryKey = queryKey;
    setRefreshingFeed(feed.id);
    setPageNotice("");
    try {
      await api(`/api/feeds/${encodeURIComponent(feed.id)}/refresh`, { method: "POST" });
      await loadFeeds();
      if (queryKeyRef.current === requestQueryKey) {
        await loadEntriesRef.current();
        setPageNotice(t("notice.feedRefreshed"));
      }
    } catch (error) {
      await loadFeeds();
      if (queryKeyRef.current === requestQueryKey) {
        await loadEntriesRef.current();
        setPageNotice(error instanceof Error ? error.message : t("error.refreshFeed"));
      }
    } finally {
      setRefreshingFeed(null);
    }
  };

  const refreshFolder = async (folder: string) => {
    if (refreshingFolder === folder) return;
    const requestQueryKey = queryKey;
    setRefreshingFolder(folder);
    setPageNotice("");
    try {
      const result = await api<RefreshFolderResult>("/api/folders/refresh", {
        method: "POST",
        body: JSON.stringify({ folder }),
      });
      await loadFeeds();
      if (queryKeyRef.current === requestQueryKey) {
        await loadEntriesRef.current();
      }
      setPageNotice(
        result.failed > 0
          ? t("notice.folderRefreshedPartial", {
              folder: result.folder,
              refreshed: result.refreshed,
              failed: result.failed,
            })
          : t("notice.folderRefreshed", {
              folder: result.folder,
              count: result.total,
            }),
      );
    } catch (error) {
      await loadFeeds();
      if (queryKeyRef.current === requestQueryKey) {
        await loadEntriesRef.current();
      }
      setPageNotice(error instanceof Error ? error.message : t("error.refreshFolder"));
    } finally {
      setRefreshingFolder(null);
    }
  };

  const confirmUnsubscribeFeed = async () => {
    if (!unsubscribingFeed || unsubscribeBusy) return;
    const targetFeed = unsubscribingFeed;
    setUnsubscribeBusy(true);
    setPageNotice("");
    try {
      await api(`/api/feeds/${encodeURIComponent(targetFeed.id)}`, { method: "DELETE" });
      setUnsubscribingFeed(null);
      if (selectedEntry?.feed_id === targetFeed.id && !selectedEntry.is_saved) {
        setSelectedEntry(null);
      }
      if (selectedFeedId === targetFeed.id) {
        setActiveView("unread");
        setPage(0);
      }
      await loadFeeds();
      await loadEntriesRef.current();
      setPageNotice(t("notice.unsubscribed", { title: targetFeed.title }));
    } catch (error) {
      setPageNotice(error instanceof Error ? error.message : t("error.unsubscribe"));
    } finally {
      setUnsubscribeBusy(false);
    }
  };

  const submitNewFolder = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!newFolderFeed || newFolderBusy) return;
    const destination = newFolderDraft.trim();
    if (!destination) return;
    setNewFolderBusy(true);
    try {
      await moveFeedToFolder(newFolderFeed, destination);
      setNewFolderFeed(null);
      setNewFolderDraft("");
    } finally {
      setNewFolderBusy(false);
    }
  };

  const entryTitle = activeFeed?.title || activeFolderName || activeBoard?.name ||
    (activeView === "saved" ? t("nav.saved")
      : activeView === "all" ? t("nav.all")
      : activeView === "read" ? t("nav.read")
      : activeView === "recently_read" ? "Recently Read"
      : t("nav.unread"));
  const selectedTextMode = selectedEntry?.full_text_html
    ? fullTextViewById[selectedEntry.id] || "full"
    : "source";
  const sourceHtml = selectedEntry?.content_html || selectedEntry?.summary;
  const fullTextHtml = selectedEntry?.full_text_html;
  const readerHtml = useMemo(
    () => applyHighlightsToHtml(
      safeReaderHtml(
        selectedEntry
          ? selectedTextMode === "full" ? fullTextHtml || sourceHtml : sourceHtml
          : undefined,
        selectedEntry?.url,
        externalImagesAllowed,
      ),
      selectedEntry?.highlights,
    ),
    [externalImagesAllowed, fullTextHtml, selectedEntry, selectedTextMode, sourceHtml],
  );
  const typographyClass = `font-${readerFont} size-${readerSize} width-${readerWidth}`;
  const selectedEntryFeed = selectedEntry
    ? feedsById.get(selectedEntry.feed_id)
    : undefined;
  const selectedEntryIndex = selectedEntry
    ? visibleEntries.findIndex((entry) => entry.id === selectedEntry.id)
    : -1;
  const canGoPrevious = visibleEntries.length > 0 && (selectedEntryIndex === -1 || selectedEntryIndex > 0);
  const canGoNext = visibleEntries.length > 0 && (selectedEntryIndex === -1 || selectedEntryIndex < visibleEntries.length - 1);
  const isExtractingSelected = Boolean(selectedEntry && fullTextBusyEntryId === selectedEntry.id);

  const handleInlineArticleClick = (event: React.MouseEvent<HTMLElement>) => {
    if (window.getSelection()?.toString()) return;
    const target = event.target as HTMLElement | null;
    if (!target) return;
    if (target.closest("a, button, input, select, textarea")) return;
    if (event.target === event.currentTarget || target.closest(".inline-article-header")) {
      setSelectedEntry(null);
    }
  };

  const renderInlineArticle = (entry: Entry) => (
    <article
      className="inline-article-card"
      data-entry-id={entry.id}
      aria-label={t("reader.inlineAria")}
      onClick={handleInlineArticleClick}
    >
      <button
        className="icon-button inline-article-close"
        type="button"
        aria-label={t("reader.close")}
        title={t("reader.closeTitle")}
        onClick={() => setSelectedEntry(null)}
      >
        <X size={18} />
      </button>
      <div className="inline-article-body">
        <div className="inline-article-header">
          <h1 className="article-title">{entry.title}</h1>
          <div className="inline-article-meta">
            <FeedFavicon feed={selectedEntryFeed} size={14} enabled={externalImagesAllowed} />
            <span>{entry.feed_title || selectedEntryFeed?.title || t("feed.defaultSource")}</span>
            {entry.author && (
              <>
                <span className="kicker-separator">/</span>
                <span>{t("reader.byAuthor", { author: entry.author })}</span>
              </>
            )}
            {formatDate(entry.published_at, localeMeta.bcp47) && (
              <>
                <span className="kicker-separator">/</span>
                <time title={entry.published_at || undefined}>{formatDate(entry.published_at, localeMeta.bcp47)}</time>
              </>
            )}
          </div>
        </div>
        <div className="inline-article-actions">
          <div className="reader-nav-group" role="group" aria-label={t("reader.navAria")}>
            <button
              className="icon-button reader-nav-button"
              type="button"
              aria-label={t("reader.prevAria")}
              title={t("reader.prevTitle")}
              disabled={!canGoPrevious}
              onClick={() => moveReader("previous")}
            >
              <ChevronLeft size={16} />
            </button>
            <button
              className="icon-button reader-nav-button"
              type="button"
              aria-label={t("reader.nextAria")}
              title={t("reader.nextTitle")}
              disabled={!canGoNext}
              onClick={() => moveReader("next")}
            >
              <ChevronRight size={16} />
            </button>
          </div>
          <div className="inline-article-actions-right">
            <button className={"reader-action" + (entry.is_saved ? " active" : "")} type="button" aria-label={entry.is_saved ? t("reader.unsave") : t("reader.save")} title={entry.is_saved ? t("reader.unsave") : t("reader.save")} onClick={() => void toggleEntry(entry, "save")}>
              {entry.is_saved ? <Star size={16} fill="currentColor" /> : <Bookmark size={16} />}
              <span>{entry.is_saved ? t("reader.saved") : t("reader.save")}</span>
            </button>
            <button className="reader-action" type="button" aria-label={entry.is_read ? t("reader.markUnread") : t("reader.markRead")} title={entry.is_read ? t("reader.markUnread") : t("reader.markRead")} onClick={() => void toggleEntry(entry, "read")}>
              <Check size={16} />
              <span>{entry.is_read ? t("reader.shortUnread") : t("reader.shortRead")}</span>
            </button>
            {safeHttpUrl(entry.url) && !entry.full_text_html && (
              <button
                className="reader-action"
                type="button"
                aria-label={isExtractingSelected ? t("reader.extractingAria") : t("reader.extractAria")}
                title={isExtractingSelected ? t("reader.extractingAria") : t("reader.extractAria")}
                disabled={isExtractingSelected}
                onClick={() => void extractFullText(entry)}
              >
                {isExtractingSelected ? <LoaderCircle className="spin" size={16} /> : <BookOpen size={16} />}
                <span>{isExtractingSelected ? t("reader.extracting") : t("reader.extract")}</span>
              </button>
            )}
            {entry.full_text_html && sourceHtml && (
              <div className="reader-version-toggle" role="group" aria-label={t("reader.versionAria")}>
                <button type="button" className={selectedTextMode === "source" ? "is-active" : ""} aria-pressed={selectedTextMode === "source"} onClick={() => setFullTextViewById((current) => ({ ...current, [entry.id]: "source" }))}>{t("reader.versionSource")}</button>
                <button type="button" className={selectedTextMode === "full" ? "is-active" : ""} aria-pressed={selectedTextMode === "full"} onClick={() => setFullTextViewById((current) => ({ ...current, [entry.id]: "full" }))}>{t("reader.versionFull")}</button>
              </div>
            )}
            {safeHttpUrl(entry.url) && (
              <a className="reader-action" href={safeHttpUrl(entry.url)} target="_blank" rel="noopener noreferrer">
                <ExternalLink size={15} />
                <span>{t("reader.openSource")}</span>
              </a>
            )}
          </div>
        </div>
        <div className="privacy-note"><ShieldCheck size={15} /><span>{!preferencesLoaded ? t("reader.privacyLoading") : externalImagesEnabled ? t("reader.privacyProxied") : t("reader.privacyDisabled")}</span></div>
        {fullTextError?.entryId === entry.id && <p className="field-error reader-error" role="alert">{fullTextError.message}</p>}
        <EntryMediaPlayer entry={entry} />
        {readerHtml ? (
          <div className="reader-content" dangerouslySetInnerHTML={{ __html: readerHtml }} />
        ) : (
          <div className="content-unavailable">
            <BookOpen size={19} /><p>{t("reader.noBody")}</p>
            {safeHttpUrl(entry.url) && <a href={safeHttpUrl(entry.url)} target="_blank" rel="noopener noreferrer">{t("reader.continueOriginal")}</a>}
          </div>
        )}
        {safeHttpUrl(entry.url) && (
          <div className="inline-article-footer">
            <a className="inline-visit-website" href={safeHttpUrl(entry.url)} target="_blank" rel="noopener noreferrer">
              <span>{t("reader.continueOriginal")}</span>
              <ExternalLink size={15} />
            </a>
          </div>
        )}
      </div>
    </article>
  );

  if (session === null) {
    return <main className="loading-screen" aria-live="polite"><LoaderCircle className="spin" size={22} /><span>{t("app.connecting")}</span></main>;
  }

  if (!session.authenticated) {
    return (
      <main className="signin-screen">
        <div className="signin-card">
          <div className="brand-mark brand-mark-large"><Rss size={24} /></div>
          <ThemeToggle theme={theme} onToggle={() => setTheme((value) => value === "dark" ? "light" : "dark")} className="icon-button signin-theme-toggle" t={t} />
          <p className="eyebrow">{t("signin.eyebrow")}</p>
          <h1>{t("signin.title")}</h1>
          <p className="signin-copy">{t("signin.copy")}</p>
          {session.oidc_configured === false ? (
            <div className="notice notice-error" role="status">
              {t("signin.localError")}
            </div>
          ) : (
            <a className="button button-primary signin-button" href="/auth/login">{t("signin.oidcButton")} <ChevronRight size={17} /></a>
          )}
          <div className="signin-detail"><ShieldCheck size={17} /><span>{t("signin.detail")}</span></div>
          {sessionError && (
            <div className="notice notice-error" role="alert">
              <span>{sessionError}</span>
              <button className="text-button" onClick={() => void loadSession()}>{t("signin.retry")}</button>
            </div>
          )}
        </div>
        <span className="signin-foot">{t("signin.footer")}</span>
      </main>
    );
  }

  return (
    <div className={"app-shell" + (selectedEntry ? " reader-is-open" : "") + (activeLayoutMode === "compact" ? " inline-reader-mode" : "")}>
      <aside className={"sidebar" + (mobileNavOpen ? " sidebar-open" : "")}>
        <div className="sidebar-brand">
          <div className="brand-mark"><Rss size={20} /></div>
          <span>{t("app.name")}</span>
          <button className="icon-button mobile-nav-close" aria-label={t("nav.closeNav")} onClick={() => setMobileNavOpen(false)}><X size={18} /></button>
        </div>
        <div className="sidebar-scroll">
          <div className="nav-section">
            <p className="nav-label">{t("nav.reading")}</p>
            <NavButton icon={<Inbox size={17} />} label={t("nav.unread")} count={unreadTotal} active={activeView === "unread"} onClick={() => chooseView("unread")} />
            <NavButton icon={<Clock size={17} />} label="Recently Read" active={activeView === "recently_read"} onClick={() => chooseView("recently_read")} />
            <NavButton icon={<Check size={17} />} label={t("nav.read")} active={activeView === "read"} onClick={() => chooseView("read")} />
            <NavButton icon={<Newspaper size={17} />} label={t("nav.all")} active={activeView === "all"} onClick={() => chooseView("all")} />
            <NavButton icon={<Bookmark size={17} />} label={t("nav.saved")} active={activeView === "saved"} onClick={() => chooseView("saved")} />
          </div>
          <div className="nav-section">
            <div className="nav-section-heading">
              <p className="nav-label">Boards</p>
              <button
                className="icon-button small-icon"
                aria-label="Manage boards and rules"
                onClick={() => {
                  setRulesOpen(true);
                  void loadBoards();
                }}
              >
                <Plus size={16} />
              </button>
            </div>
            {boards.length === 0 ? (
              <p className="sidebar-empty">No boards yet.</p>
            ) : boards.map((board) => (
              <NavButton
                key={board.id}
                icon={<Layers size={16} />}
                label={board.name}
                count={board.entry_count}
                active={activeView === "board:" + board.id}
                onClick={() => chooseView("board:" + board.id)}
              />
            ))}
          </div>
          <div className="nav-section source-section">
            <div className="nav-section-heading">
              <p className="nav-label">{t("nav.sources")}</p>
              <button className="icon-button small-icon" aria-label={t("nav.addSource")} onClick={() => setAddOpen(true)}><Plus size={16} /></button>
            </div>
            {groupedFeeds.length === 0 ? (
              <p className="sidebar-empty">{t("nav.emptySources")}</p>
            ) : groupedFeeds.map(([folder, items]) => {
              const folderUnread = items.reduce((sum, feed) => sum + feed.unread_count, 0);
              return (
              <div className="folder-group" key={folder}>
                <div className="folder-heading-row">
                  <button
                    className="folder-collapse"
                    type="button"
                    aria-label={isFolderOpen(folder) ? t("folder.collapse", { folder }) : t("folder.expand", { folder })}
                    aria-expanded={isFolderOpen(folder)}
                    onClick={() => toggleFolderOpen(folder)}
                  >
                    {isFolderOpen(folder) ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                  </button>
                  <button
                    className={"folder-heading" + (activeFolderName === folder ? " is-active" : "")}
                    type="button"
                    onClick={() => chooseView("folder:" + folder)}
                    title={t("folder.viewArticles", { folder })}
                  >
                    <Folder size={15} /><span className="folder-title">{folder}</span>
                    {folderUnread > 0 && <span className="feed-count folder-count">{folderUnread}</span>}
                  </button>
                  <div className="folder-actions">
                    <button
                      className="folder-read-all"
                      type="button"
                      aria-label={t("folder.markAllReadAria", { folder })}
                      title={t("folder.markAllReadTitle", { folder })}
                      disabled={bulkBusy}
                      onClick={() => void markAllRead({ folder }, `“${folder}”`)}
                    >
                      <Check size={14} />
                    </button>
                    <button
                      className="folder-rename"
                      type="button"
                      aria-label={t("folder.renameAria", { folder })}
                      title={t("folder.renameTitle", { folder })}
                      onClick={() => {
                        setRenamingFolder(folder);
                        setFolderNameDraft(folder);
                      }}
                    >
                      <Pencil size={13} />
                    </button>
                  </div>
                </div>
                {renamingFolder === folder && (
                  <form className="folder-rename-form" onSubmit={(event) => void submitFolderRename(event)}>
                    <input
                      aria-label={t("folder.newNameAria", { folder })}
                      value={folderNameDraft}
                      maxLength={80}
                      autoFocus
                      onChange={(event) => setFolderNameDraft(event.target.value)}
                    />
                    <button className="icon-button small-icon" type="submit" aria-label={t("folder.saveName")}><Check size={14} /></button>
                    <button className="icon-button small-icon" type="button" aria-label={t("folder.cancel")} onClick={() => setRenamingFolder(null)}><X size={14} /></button>
                  </form>
                )}
                {isFolderOpen(folder) && items.map((feed) => (
                  <div className="feed-nav-row" key={feed.id}>
                    <button
                      className={"feed-nav" + (activeView === "feed:" + feed.id ? " is-active" : "")}
                      onClick={() => chooseView("feed:" + feed.id)}
                      title={feed.title}
                    >
                      <FeedFavicon feed={feed} size={15} enabled={externalImagesAllowed} /><span className="feed-title">{feed.title}</span>
                      {feed.last_error && (
                        <span className="feed-error-dot" title={feed.last_error} aria-label={t("feed.errorAria")} />
                      )}
                      {feed.unread_count > 0 && <span className="feed-count">{feed.unread_count}</span>}
                    </button>
                    <select
                      className="feed-move-select"
                      aria-label={t("feed.moveAria", { title: feed.title })}
                      value=""
                      onChange={(event) => {
                        const destination = event.currentTarget.value;
                        if (destination === "__new__") {
                          setNewFolderFeed(feed);
                          setNewFolderDraft("");
                        } else if (destination) {
                          void moveFeedToFolder(feed, destination);
                        }
                      }}
                    >
                      <option value="" disabled>{t("feed.movePlaceholder")}</option>
                      {groupedFeeds.map(([destination]) => (
                        <option value={destination} key={destination} disabled={destination === folder}>{destination}</option>
                      ))}
                      <option value="__new__">{t("feed.newFolderOption")}</option>
                    </select>
                  </div>
                ))}
              </div>
              );
            })}
          </div>
          <div className="nav-section import-section">
            <p className="nav-label">{t("nav.moveSources")}</p>
            <label className="nav-action">
              <FileUp size={16} /><span>{t("nav.importOpml")}</span>
              <input type="file" accept=".opml,.xml,application/xml,text/xml" onChange={importOpml} />
            </label>
            <a className="nav-action" href="/api/opml/export"><ArrowDown size={16} /><span>{t("nav.exportOpml")}</span></a>
          </div>
        </div>
        <div className="sidebar-footer">
          <div className="privacy-chip" title={t("app.privacyChipTitle")}><ShieldCheck size={15} /><span>{t("app.privacyChip")}</span></div>
          {session.oidc_configured ? (
            <form method="post" action="/auth/logout" className="logout-form">
              <button className="user-row" type="submit">
                <span className="user-avatar">{session.user?.name?.slice(0, 1) || session.user?.email?.slice(0, 1) || "F"}</span>
                <span className="user-label">{session.user?.name || session.user?.email || t("app.privateSession")}</span>
                <LogOut size={15} />
              </button>
            </form>
          ) : (
            <div className="user-row local-user" title={t("app.localTooltip")}>
              <span className="user-avatar">L</span>
              <span className="user-label">{t("app.localAccount")}</span>
              <span className="local-mode-label">{t("app.localBadge")}</span>
            </div>
          )}
        </div>
      </aside>
      {mobileNavOpen && <button className="scrim nav-scrim" aria-label={t("nav.closeNav")} onClick={() => setMobileNavOpen(false)} />}

      <main className="main-column">
        <header className="topbar">
          <button className="icon-button mobile-menu" aria-label={t("nav.openNav")} onClick={() => setMobileNavOpen(true)}><Menu size={19} /></button>
          <div className="crumb"><span>{t("app.library")}</span><ChevronRight size={14} /><strong>{entryTitle}</strong></div>
          <div className="topbar-actions">
            <label className="search-box">
              <Search size={16} />
              <input
                ref={searchInputRef}
                aria-label={activeFeed
                  ? t("topbar.searchFeedAria", { title: activeFeed.title })
                  : activeFolderName
                    ? t("topbar.searchFolderAria", { folder: activeFolderName })
                    : t("topbar.searchAllAria")}
                placeholder={t("topbar.searchPlaceholder")}
                value={search}
                onChange={(event) => setSearch(event.target.value)}
              />
              {keyboardShortcutsEnabled && <kbd>/</kbd>}
            </label>
            <button className="icon-button settings-button" aria-label={t("topbar.openSettings")} title={t("topbar.settings")} onClick={() => setSettingsOpen(true)}><Settings size={18} /></button>
            <button
              className="icon-button"
              aria-label="Filter rules"
              title="Filter rules"
              onClick={() => {
                setRulesOpen(true);
                void api<FilterRule[]>("/api/rules").then(setRules).catch(() => {});
                void api<Board[]>("/api/boards").then(setBoards).catch(() => {});
              }}
            >
              <Filter size={18} />
            </button>
            <button
              className="icon-button"
              aria-label="Feed health and cleanup"
              title="Feed health and cleanup"
              onClick={() => {
                setHealthSelectedIds([]);
                setHealthOpen(true);
              }}
            >
              <AlertTriangle size={18} />
              {failingFeedsCount > 0 && <span className="health-badge">{failingFeedsCount}</span>}
            </button>
            <button className="icon-button help-button" aria-label={t("topbar.help")} title={t("topbar.help")} onClick={() => setHelpOpen(true)}><CircleHelp size={18} /></button>
          </div>
        </header>

        <section className="reading-grid">
          <div className="list-panel">
            <div className="list-heading">
              <div><p className="eyebrow">{filter === "saved" ? t("list.eyebrowSaved") : activeFeed ? t("list.eyebrowFeed") : activeFolderName ? t("folder.eyebrow") : t("list.eyebrowReading")}</p><h1>{entryTitle}</h1></div>
              <div className="list-heading-actions">
                <div className="view-switcher" role="group" aria-label={t("list.viewAria")}>
                  <button type="button" className={activeLayoutMode === "compact" ? "selected" : ""} aria-label={t("list.viewCompact")} title={t("list.viewCompact")} aria-pressed={activeLayoutMode === "compact"} onClick={() => updateLayoutMode("compact")}><List size={16} /></button>
                  <button type="button" className={activeLayoutMode === "magazine" ? "selected" : ""} aria-label={t("list.viewMagazine")} title={t("list.viewMagazine")} aria-pressed={activeLayoutMode === "magazine"} onClick={() => updateLayoutMode("magazine")}><Newspaper size={16} /></button>
                  <button type="button" className={activeLayoutMode === "cards" ? "selected" : ""} aria-label={t("list.viewCards")} title={t("list.viewCards")} aria-pressed={activeLayoutMode === "cards"} onClick={() => updateLayoutMode("cards")}><LayoutGrid size={16} /></button>
                </div>
                <button
                  type="button"
                  className="density-toggle"
                  aria-label={t("list.densityToggleAria", { density: activeLayoutDensity === "compact" ? t("list.densityComfortable") : t("list.densityCompact") })}
                  title={t("list.densityToggleTitle", { density: activeLayoutDensity === "compact" ? t("list.densityCompact") : t("list.densityComfortable") })}
                  aria-pressed={activeLayoutDensity === "compact"}
                  onClick={() => updateLayoutDensity(activeLayoutDensity === "compact" ? "comfortable" : "compact")}
                >
                  <Rows3 size={15} />
                  <span>{activeLayoutDensity === "compact" ? t("list.densityCompact") : t("list.densityComfortable")}</span>
                </button>
                <button className="button button-soft add-source" onClick={() => setAddOpen(true)}><Plus size={16} /> {t("list.followSources")}</button>
              </div>
            </div>
            {activeFeed && (
              <div className={"feed-health" + (activeFeed.last_error ? " has-error" : "")}>
                <div className="feed-health-copy">
                  <span>{activeFeed.last_error ? t("feed.healthError") : activeFeed.last_updated_at ? t("feed.healthUpdated", { time: formatEpoch(activeFeed.last_updated_at, localeMeta.bcp47) }) : t("feed.healthPending")}</span>
                  <span>{t("feed.articlesPerWeek", { count: activeFeed.articles_per_week })}</span>
                  {(activeFeed.consecutive_failures ?? 0) > 1 && (
                    <span>{t("feed.consecutiveFailures", { count: activeFeed.consecutive_failures ?? 0 })}</span>
                  )}
                  {activeFeed.next_attempt_at && <span>{t("feed.nextAttempt", { time: formatEpoch(activeFeed.next_attempt_at, localeMeta.bcp47) })}</span>}
                  {activeFeed.last_error && <span className="feed-health-error">{activeFeed.last_error}</span>}
                </div>
                <div className="feed-health-actions">
                  <button className="button button-quiet feed-refresh" type="button" disabled={bulkBusy} onClick={() => void markAllRead({ feed_id: activeFeed.id }, `“${activeFeed.title}”`)}>
                    <Check size={14} /> {t("feed.markRead")}
                  </button>
                  <button className="button button-quiet feed-refresh" type="button" disabled={bulkBusy} title="Mark articles older than 1 day as read" onClick={() => void markAllRead({ feed_id: activeFeed.id, older_than_days: 1 }, `“${activeFeed.title}” (>1d)`)}>
                    &gt; 1d
                  </button>
                  <button className="button button-quiet feed-refresh" type="button" disabled={bulkBusy} title="Mark articles older than 7 days as read" onClick={() => void markAllRead({ feed_id: activeFeed.id, older_than_days: 7 }, `“${activeFeed.title}” (>7d)`)}>
                    &gt; 7d
                  </button>
                  <button className="button button-quiet feed-refresh" type="button" disabled={refreshingFeed === activeFeed.id} onClick={() => void refreshFeed(activeFeed)}>
                    <RefreshCw className={refreshingFeed === activeFeed.id ? "spin" : ""} size={14} />
                    {refreshingFeed === activeFeed.id ? t("feed.refreshing") : t("feed.refresh")}
                  </button>
                  <button className="button button-quiet feed-unsubscribe" type="button" disabled={unsubscribeBusy} onClick={() => setUnsubscribingFeed(activeFeed)}>
                    <Trash2 size={14} /> {t("feed.unsubscribe")}
                  </button>
                </div>
              </div>
            )}
            {activeFolderName && !activeFeed && (
              <div className={"feed-health" + (activeFolderErrorCount > 0 ? " has-error" : "")}>
                <div className="feed-health-copy">
                  <span>{t("folder.feedCount", { count: activeFolderFeeds.length })}</span>
                  {activeFolderErrorCount > 0 && (
                    <span className="feed-health-error">{t("folder.errorCount", { count: activeFolderErrorCount })}</span>
                  )}
                </div>
                <div className="feed-health-actions">
                  <button className="button button-quiet feed-refresh" type="button" disabled={bulkBusy} onClick={() => void markAllRead({ folder: activeFolderName }, `“${activeFolderName}”`)}>
                    <Check size={14} /> {t("feed.markRead")}
                  </button>
                  <button className="button button-quiet feed-refresh" type="button" disabled={bulkBusy} title="Mark articles older than 1 day as read" onClick={() => void markAllRead({ folder: activeFolderName, older_than_days: 1 }, `“${activeFolderName}” (>1d)`)}>
                    &gt; 1d
                  </button>
                  <button className="button button-quiet feed-refresh" type="button" disabled={bulkBusy} title="Mark articles older than 7 days as read" onClick={() => void markAllRead({ folder: activeFolderName, older_than_days: 7 }, `“${activeFolderName}” (>7d)`)}>
                    &gt; 7d
                  </button>
                  <button className="button button-quiet feed-refresh" type="button" disabled={refreshingFolder === activeFolderName || activeFolderFeeds.length === 0} onClick={() => void refreshFolder(activeFolderName)}>
                    <RefreshCw className={refreshingFolder === activeFolderName ? "spin" : ""} size={14} />
                    {refreshingFolder === activeFolderName ? t("folder.refreshing") : t("folder.refresh")}
                  </button>
                </div>
              </div>
            )}
            <div className="list-toolbar">
              <div className="filter-tabs" role="tablist" aria-label={t("list.filterAria")}>
                <FilterButton label={t("list.tabUnread")} selected={filter === "unread"} onClick={() => setFilter("unread")} />
                <FilterButton label={t("list.tabRead")} selected={filter === "read"} onClick={() => setFilter("read")} />
                <FilterButton label={t("list.tabAll")} selected={filter === "all"} onClick={() => setFilter("all")} />
                <FilterButton label={t("list.tabSaved")} selected={filter === "saved"} onClick={() => setFilter("saved")} />
              </div>
              <div className="toolbar-end">
                <button
                  className="bulk-select-toggle"
                  type="button"
                  disabled={!visibleEntries.length || busy || bulkBusy || entriesQueryKey !== queryKey}
                  onClick={() => {
                    const allSelected = visibleEntries.length > 0 && visibleEntries.every((entry) => visibleSelectedEntryIds.includes(entry.id));
                    const next = allSelected
                      ? visibleSelectedEntryIds.filter((id) => !visibleEntries.some((entry) => entry.id === id))
                      : Array.from(new Set([...visibleSelectedEntryIds, ...visibleEntries.map((entry) => entry.id)]));
                    setSelectionQueryKey(queryKey);
                    setSelectedEntryIds(next);
                  }}
                >
                  {visibleEntries.length > 0 && visibleEntries.every((entry) => visibleSelectedEntryIds.includes(entry.id)) ? t("list.clearSelection") : t("list.selectPage")}
                </button>
                <select className="toolbar-select" aria-label={t("list.filterSourceAria")} value={selectedFeedId || ""} onChange={(event) => setSourceFilter(event.target.value)}>
                  <option value="">{t("list.allSources")}</option>
                  {feeds.map((feed) => <option key={feed.id} value={feed.id}>{feed.title}</option>)}
                </select>
                <select className="toolbar-select date-select" aria-label={t("list.filterDateAria")} value={dateFilter} onChange={(event) => { setSelectedEntry(null); setPage(0); setDateFilter(event.target.value as DateFilter); }}>
                  <option value="all">{t("list.dateAll")}</option>
                  <option value="day">{t("list.dateDay")}</option>
                  <option value="week">{t("list.dateWeek")}</option>
                  <option value="month">{t("list.dateMonth")}</option>
                </select>
                <select className="toolbar-select sort-select" aria-label={t("list.sortAria")} value={sortOrder} onChange={(event) => { setSelectedEntry(null); setPage(0); setSortOrder(event.target.value as EntrySort); }}>
                  <option value="newest">{t("list.sortNewest")}</option>
                  <option value="oldest">{t("list.sortOldest")}</option>
                </select>
                <span className="list-total">{t("list.pageSummary", { page: page + 1, count: filteredEntries.length })}</span>
              </div>
            </div>
            {visibleSelectedEntryIds.length > 0 && entriesQueryKey === queryKey && (
              <div className="bulk-action-bar" role="group" aria-label={t("list.bulkAria")}>
                <span>{t("list.selectedCount", { count: visibleSelectedEntryIds.length })}</span>
                <button className="button button-quiet" type="button" disabled={bulkBusy} onClick={() => void updateSelectedEntries({ read: true })}>
                  <Check size={14} /> {t("list.bulkMarkRead")}
                </button>
                {filter === "saved" ? (
                  <button className="button button-quiet" type="button" disabled={bulkBusy} onClick={() => void updateSelectedEntries({ saved: false })}>
                    <Bookmark size={14} /> {t("list.bulkUnsave")}
                  </button>
                ) : (
                  <button className="button button-quiet" type="button" disabled={bulkBusy} onClick={() => void updateSelectedEntries({ saved: true })}>
                    <Bookmark size={14} /> {t("list.bulkSave")}
                  </button>
                )}
                {bulkBusy && <LoaderCircle className="spin" size={15} aria-label={t("list.bulkUpdating")} />}
              </div>
            )}
            {activeBoard && (
              <div className="feed-health">
                <div className="feed-health-copy">
                  <span>{activeBoard.entry_count} saved {activeBoard.entry_count === 1 ? "article" : "articles"} in board</span>
                </div>
                <div className="feed-health-actions">
                  {activeBoard.feed_token ? (
                    <>
                      <button
                        className="button button-quiet feed-refresh"
                        type="button"
                        onClick={async () => {
                          const url = `${window.location.origin}/api/boards/feed/${activeBoard.feed_token}.xml`;
                          try {
                            await navigator.clipboard.writeText(url);
                            setPageNotice("Copied board RSS URL.");
                          } catch {
                            setPageNotice(url);
                          }
                        }}
                      >
                        <Copy size={14} /> Copy RSS URL
                      </button>
                      <button
                        className="button button-quiet feed-refresh"
                        type="button"
                        onClick={async () => {
                          await api(`/api/boards/${encodeURIComponent(activeBoard.id)}/feed-token`, { method: "DELETE" });
                          setBoards((prev) => prev.map((b) => b.id === activeBoard.id ? { ...b, feed_token: null } : b));
                          setPageNotice(`Revoked RSS feed for “${activeBoard.name}”.`);
                        }}
                      >
                        <X size={14} /> Revoke RSS
                      </button>
                    </>
                  ) : (
                    <button
                      className="button button-quiet feed-refresh"
                      type="button"
                      onClick={async () => {
                        const result = await api<{ feed_token: string; feed_url: string }>(
                          `/api/boards/${encodeURIComponent(activeBoard.id)}/feed-token`,
                          { method: "POST" },
                        );
                        setBoards((prev) => prev.map((b) => b.id === activeBoard.id ? { ...b, feed_token: result.feed_token } : b));
                        const url = `${window.location.origin}/api/boards/feed/${result.feed_token}.xml`;
                        try {
                          await navigator.clipboard.writeText(url);
                          setPageNotice("Board RSS enabled and URL copied.");
                        } catch {
                          setPageNotice(`Board RSS enabled: ${url}`);
                        }
                      }}
                    >
                      <Rss size={14} /> Enable RSS
                    </button>
                  )}
                  <button
                    className="button button-quiet feed-unsubscribe"
                    type="button"
                    onClick={async () => {
                      await api(`/api/boards/${encodeURIComponent(activeBoard.id)}`, { method: "DELETE" });
                      setBoards((prev) => prev.filter((b) => b.id !== activeBoard.id));
                      chooseView("unread");
                      setPageNotice(`Deleted board “${activeBoard.name}”.`);
                    }}
                  >
                    <Trash2 size={14} /> Delete board
                  </button>
                </div>
              </div>
            )}
            {pageNotice && (
              <div className="inline-notice" role="status">
                <span>{pageNotice}</span>
                {undoReadIds.length > 0 && (
                  <button className="text-button" type="button" disabled={bulkBusy} onClick={() => void undoLastMarkRead()}>
                    Undo
                  </button>
                )}
              </div>
            )}
            <div className={`entry-list layout-${activeLayoutMode} density-${activeLayoutDensity}`} aria-busy={busy}>
              {activeLayoutMode === "compact" && selectedEntry && !filteredEntries.some((item) => item.id === selectedEntry.id) && (
                renderInlineArticle(selectedEntry)
              )}
              {busy ? (
                <div className="list-loading"><LoaderCircle className="spin" size={20} /> {t("list.loading")}</div>
              ) : filteredEntries.length === 0 ? (
                <div className="empty-list">
                  <div className="empty-icon"><Archive size={20} /></div>
                  <h2>{feeds.length === 0 ? t("list.emptyNoFeedsTitle") : t("list.emptyNoEntriesTitle")}</h2>
                  <p>{feeds.length === 0 ? t("list.emptyNoFeedsBody") : t("list.emptyNoEntriesBody")}</p>
                  {feeds.length === 0 && <button className="button button-primary" onClick={() => setAddOpen(true)}><Plus size={16} /> {t("list.emptyNoFeedsAction")}</button>}
                </div>
              ) : filteredEntries.map((entry, index) => {
                const entryFeed = feedsById.get(entry.feed_id);
                const thumbnail = entryThumbnails.get(entry.id);
                const isInlineExpanded = activeLayoutMode === "compact" && selectedEntry?.id === entry.id;
                const entryUrl = safeHttpUrl(entry.url);
                const dateGroup = activeLayoutMode !== "cards" ? getDateGroupKey(entry.published_at) : null;
                const prevDateGroup = activeLayoutMode !== "cards" && index > 0
                  ? getDateGroupKey(filteredEntries[index - 1].published_at)
                  : null;
                return (
                <div className="entry-item" key={entry.id}>
                  {dateGroup && dateGroup !== prevDateGroup && (
                    <div className="entry-date-group">{formatDateGroupLabel(dateGroup, localeMeta.bcp47)}</div>
                  )}
                  <div className={"entry-row" + (isInlineExpanded ? " is-inline-expanded" : "")}>
                    <input
                      className="entry-select"
                      type="checkbox"
                      aria-label={t("list.selectEntryAria", { title: entry.title })}
                      checked={visibleSelectedEntryIds.includes(entry.id)}
                      onChange={(event) => {
                        const current = selectionQueryKey === queryKey ? selectedEntryIds : [];
                        setSelectionQueryKey(queryKey);
                        setSelectedEntryIds(event.target.checked
                          ? [...current, entry.id]
                          : current.filter((id) => id !== entry.id));
                      }}
                    />
                    <div
                      className={"entry-card" + (selectedEntry?.id === entry.id ? " selected" : "") + (entry.is_read ? " read" : "")}
                      data-entry-id={entry.id}
                      role="button"
                      tabIndex={0}
                      onClick={() => selectEntry(entry)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter" || event.key === " ") {
                          event.preventDefault();
                          selectEntry(entry);
                        }
                      }}
                    >
                      <button
                        type="button"
                        className={"entry-bookmark-btn" + (entry.is_saved ? " is-saved" : "")}
                        aria-label={entry.is_saved ? t("reader.unsave") : t("reader.save")}
                        title={entry.is_saved ? t("reader.unsave") : t("reader.save")}
                        onClick={(event) => {
                          event.stopPropagation();
                          void toggleEntry(entry, "save");
                        }}
                      >
                        <Bookmark size={14} fill={entry.is_saved ? "currentColor" : "none"} />
                      </button>
                      <span className={"unread-dot" + (entry.is_read ? " dot-hidden" : "")} />
                      {thumbnail && <img className="entry-thumbnail" src={thumbnail} alt="" loading="lazy" decoding="async" referrerPolicy="no-referrer" />}
                      <span className="entry-card-content">
                        <span className="entry-meta">
                          <span className="entry-source">
                            <FeedFavicon feed={entryFeed} size={13} enabled={externalImagesAllowed} />
                            <span className="entry-source-label">{entry.feed_title || entryFeed?.title || t("feed.defaultSource")}</span>
                          </span>
                          <span className="entry-time" title={formatDate(entry.published_at, localeMeta.bcp47)}>{formatRelativeTime(entry.published_at, localeMeta.bcp47, t)}</span>
                          <span className="entry-hover-actions" onClick={(event) => event.stopPropagation()}>
                            <button
                              type="button"
                              className={"entry-hover-btn" + (entry.is_saved ? " is-active" : "")}
                              aria-label={entry.is_saved ? t("reader.unsave") : t("reader.save")}
                              title={entry.is_saved ? t("reader.unsave") : t("reader.save")}
                              onClick={() => void toggleEntry(entry, "save")}
                            >
                              {entry.is_saved ? <Star size={14} fill="currentColor" /> : <Bookmark size={14} />}
                            </button>
                            <button
                              type="button"
                              className="entry-hover-btn"
                              aria-label={entry.is_read ? t("reader.markUnread") : t("reader.markRead")}
                              title={entry.is_read ? t("reader.markUnread") : t("reader.markRead")}
                              onClick={() => void toggleEntry(entry, "read")}
                            >
                              <Check size={14} />
                            </button>
                            {entryUrl && (
                              <a
                                className="entry-hover-btn"
                                href={entryUrl}
                                target="_blank"
                                rel="noopener noreferrer"
                                aria-label={t("reader.openSource")}
                                title={t("reader.openSource")}
                              >
                                <ExternalLink size={14} />
                              </a>
                            )}
                          </span>
                        </span>
                        <span className="entry-headline-row">
                          <span className="entry-title">{entry.title}</span>
                          <span className="entry-summary">{entry.summary || t("list.fallbackSummary")}</span>
                        </span>
                      </span>
                      {entry.is_saved && <Bookmark className="saved-mark" size={16} fill="currentColor" />}
                    </div>
                  </div>
                  {isInlineExpanded && selectedEntry && renderInlineArticle(selectedEntry)}
                </div>
                );
              })}
            </div>
            <div className="pagination-bar">
              <span>{filteredEntries.length ? t("list.pageNumber", { page: page + 1 }) : t("list.noResults")}</span>
              <div>
                <button className="button button-quiet" type="button" disabled={page === 0 || busy} onClick={() => { setSelectedEntry(null); setPage((value) => Math.max(0, value - 1)); }}>
                  <ChevronRight className="pagination-previous" size={14} /> {t("list.previous")}
                </button>
                <button className="button button-quiet" type="button" disabled={!hasNextPage || busy} onClick={() => { setSelectedEntry(null); setPage((value) => value + 1); }}>
                  {t("list.next")} <ChevronRight size={14} />
                </button>
              </div>
            </div>
          </div>

          <section className="article-panel" aria-label={t("reader.sectionAria")}>
            {selectedEntry ? (
              <article className={`article-reader ${typographyClass}`}>
                <div className="reader-toolbar">
                  <button className="icon-button reader-back" aria-label={t("reader.back")} onClick={() => setSelectedEntry(null)}><ArrowLeft size={18} /></button>
                  <div className="reader-actions">
                    <div className="reader-nav-group" role="group" aria-label={t("reader.navAria")}>
                      <button
                        className="icon-button reader-nav-button"
                        type="button"
                        aria-label={t("reader.prevAria")}
                        title={t("reader.prevTitle")}
                        disabled={!canGoPrevious}
                        onClick={() => moveReader("previous")}
                      >
                        <ChevronLeft size={16} />
                      </button>
                      <button
                        className="icon-button reader-nav-button"
                        type="button"
                        aria-label={t("reader.nextAria")}
                        title={t("reader.nextTitle")}
                        disabled={!canGoNext}
                        onClick={() => moveReader("next")}
                      >
                        <ChevronRight size={16} />
                      </button>
                    </div>
                    <button className={"reader-action" + (selectedEntry.is_saved ? " active" : "")} aria-label={selectedEntry.is_saved ? t("reader.unsave") : t("reader.save")} title={selectedEntry.is_saved ? t("reader.unsave") : t("reader.save")} onClick={() => void toggleEntry(selectedEntry, "save")}>
                      {selectedEntry.is_saved ? <Star size={16} fill="currentColor" /> : <Bookmark size={16} />}
                      <span>{selectedEntry.is_saved ? t("reader.saved") : t("reader.save")}</span>
                    </button>
                    <button className="reader-action" aria-label={selectedEntry.is_read ? t("reader.markUnread") : t("reader.markRead")} title={selectedEntry.is_read ? t("reader.markUnread") : t("reader.markRead")} onClick={() => void toggleEntry(selectedEntry, "read")}><Check size={16} /><span>{selectedEntry.is_read ? t("reader.markUnread") : t("reader.markRead")}</span></button>
                    <button className="reader-action" type="button" title="Mark articles above as read" disabled={bulkBusy} onClick={() => void markRelativeRead(selectedEntry, "above")}>
                      <span>Above</span>
                    </button>
                    <button className="reader-action" type="button" title="Mark articles below as read" disabled={bulkBusy} onClick={() => void markRelativeRead(selectedEntry, "below")}>
                      <span>Below</span>
                    </button>
                    <button className="reader-action" type="button" title="Copy Markdown" onClick={() => void copyEntryMarkdown(selectedEntry)}>
                      <Copy size={15} /><span>MD</span>
                    </button>
                    <button className={"reader-action" + (typographyOpen ? " active" : "")} type="button" title="Reader typography" aria-pressed={typographyOpen} onClick={() => setTypographyOpen((open) => !open)}>
                      <Type size={15} /><span>Aa</span>
                    </button>
                    {activeBoardId && (
                      <button
                        className="reader-action"
                        type="button"
                        title="Remove from board"
                        onClick={async () => {
                          await api(`/api/boards/${encodeURIComponent(activeBoardId)}/entries/${encodeURIComponent(selectedEntry.id)}`, { method: "DELETE" });
                          setSelectedEntry(null);
                          await loadEntriesRef.current();
                          void loadBoards();
                        }}
                      >
                        <Trash2 size={15} /><span>Remove</span>
                      </button>
                    )}
                    {safeHttpUrl(selectedEntry.url) && !selectedEntry.full_text_html && (
                      <button
                        className="reader-action"
                        type="button"
                        aria-label={isExtractingSelected ? t("reader.extractingAria") : t("reader.extractAria")}
                        title={isExtractingSelected ? t("reader.extractingAria") : t("reader.extractAria")}
                        disabled={isExtractingSelected}
                        onClick={() => void extractFullText(selectedEntry)}
                      >
                        {isExtractingSelected ? <LoaderCircle className="spin" size={16} /> : <BookOpen size={16} />}
                        <span>{isExtractingSelected ? t("reader.extracting") : t("reader.extract")}</span>
                      </button>
                    )}
                    {selectedEntry.full_text_html && sourceHtml && (
                      <div className="reader-version-toggle" role="group" aria-label={t("reader.versionAria")}>
                        <button type="button" className={selectedTextMode === "source" ? "is-active" : ""} aria-pressed={selectedTextMode === "source"} onClick={() => setFullTextViewById((current) => ({ ...current, [selectedEntry.id]: "source" }))}>{t("reader.versionSource")}</button>
                        <button type="button" className={selectedTextMode === "full" ? "is-active" : ""} aria-pressed={selectedTextMode === "full"} onClick={() => setFullTextViewById((current) => ({ ...current, [selectedEntry.id]: "full" }))}>{t("reader.versionFull")}</button>
                      </div>
                    )}
                  </div>
                </div>
                <div className="article-scroll" ref={articleScrollRef}>
                  <div className="article-kicker">
                  <FeedFavicon feed={selectedEntryFeed} size={16} enabled={externalImagesAllowed} />
                    <span>{selectedEntry.feed_title || selectedEntryFeed?.title || t("feed.defaultSource")}</span>
                    <span className="kicker-separator">·</span><time>{formatDate(selectedEntry.published_at, localeMeta.bcp47)}</time>
                  </div>
                  <h1 className="article-title">{selectedEntry.title}</h1>
                  <div className="article-byline">
                    {selectedEntry.author && <span>{selectedEntry.author}</span>}
                    {safeHttpUrl(selectedEntry.url) && <a href={safeHttpUrl(selectedEntry.url)} target="_blank" rel="noopener noreferrer">{t("reader.openSource")} <ExternalLink size={14} /></a>}
                  </div>
                  <div className="privacy-note"><ShieldCheck size={15} /><span>{!preferencesLoaded ? t("reader.privacyLoading") : externalImagesEnabled ? t("reader.privacyProxied") : t("reader.privacyDisabled")}</span></div>
                  {fullTextError?.entryId === selectedEntry.id && <p className="field-error reader-error" role="alert">{fullTextError.message}</p>}
                  {typographyOpen && (
                    <div className="typography-popover" role="group" aria-label="Reader typography">
                      <div className="typography-row">
                        <span>Font</span>
                        {(["sans", "serif", "mono"] as ReaderFont[]).map((font) => (
                          <button key={font} type="button" className={readerFont === font ? "is-active" : ""} onClick={() => setReaderFont(font)}>
                            {font}
                          </button>
                        ))}
                      </div>
                      <div className="typography-row">
                        <span>Size</span>
                        {(["sm", "md", "lg"] as ReaderSize[]).map((size) => (
                          <button key={size} type="button" className={readerSize === size ? "is-active" : ""} onClick={() => setReaderSize(size)}>
                            {size}
                          </button>
                        ))}
                      </div>
                      <div className="typography-row">
                        <span>Width</span>
                        {(["narrow", "normal", "wide"] as ReaderWidth[]).map((width) => (
                          <button key={width} type="button" className={readerWidth === width ? "is-active" : ""} onClick={() => setReaderWidth(width)}>
                            {width}
                          </button>
                        ))}
                      </div>
                    </div>
                  )}
                  {highlightDraft && (
                    <div className="highlight-bar">
                      <span>“{highlightDraft.slice(0, 80)}{highlightDraft.length > 80 ? "…" : ""}”</span>
                      <button
                        className="button button-primary"
                        type="button"
                        onClick={() => {
                          const existing = selectedEntry.highlights ?? [];
                          if (!existing.includes(highlightDraft)) {
                            void saveEntryHighlights(selectedEntry, [...existing, highlightDraft]);
                          } else {
                            setHighlightDraft("");
                          }
                        }}
                      >
                        <Highlighter size={14} /> Highlight
                      </button>
                    </div>
                  )}
                  {(selectedEntry.note || (selectedEntry.highlights && selectedEntry.highlights.length > 0)) && (
                    <div className="reader-annotations">
                      {selectedEntry.note && <p className="reader-note"><strong>Note:</strong> {selectedEntry.note}</p>}
                      {selectedEntry.highlights?.map((item, idx) => (
                        <div key={idx} className="reader-highlight-chip">
                          <mark>{item}</mark>
                          <button
                            type="button"
                            className="icon-button small-icon"
                            aria-label="Remove highlight"
                            onClick={() => {
                              const next = (selectedEntry.highlights ?? []).filter((_, i) => i !== idx);
                              void saveEntryHighlights(selectedEntry, next);
                            }}
                          >
                            <X size={13} />
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                  <EntryMediaPlayer entry={selectedEntry} />
                  {readerHtml ? (
                    <div className="reader-content" onMouseUp={handleReaderMouseUp} dangerouslySetInnerHTML={{ __html: readerHtml }} />
                  ) : (
                    <div className="content-unavailable">
                      <BookOpen size={19} /><p>{t("reader.noBody")}</p>
                      {safeHttpUrl(selectedEntry.url) && <a href={safeHttpUrl(selectedEntry.url)} target="_blank" rel="noopener noreferrer">{t("reader.continueOriginal")}</a>}
                    </div>
                  )}
                  <div className="reader-end"><span /><span className="reader-end-dot" /><span /></div>
                </div>
              </article>
            ) : (
              <div className="reader-empty">
                <div className="reader-empty-mark"><BookOpen size={23} /></div>
                <p className="eyebrow">{t("reader.emptyEyebrow")}</p>
                <h2>{t("reader.emptyTitle")}</h2>
                <p>{t("reader.emptyBody")}</p>
                {keyboardShortcutsEnabled && <div className="shortcut-hint"><kbd>J</kbd><kbd>K</kbd><span>{t("reader.emptyShortcut")}</span></div>}
              </div>
            )}
          </section>
        </section>
      </main>

      <AddSubscriptionDialog
        open={addOpen}
        dialogRef={addDialogRef}
        folders={groupedFeeds.map(([folder]) => folder)}
        t={t}
        onClose={() => setAddOpen(false)}
        onDiscover={discoverFeeds}
        onSubscribe={subscribeToFeed}
      />
      {settingsOpen && (
        <div className="modal-backdrop" onMouseDown={(event) => {
          if (event.target === event.currentTarget) setSettingsOpen(false);
        }}>
          <section ref={settingsDialogRef} tabIndex={-1} className="add-dialog settings-panel" role="dialog" aria-modal="true" aria-labelledby="settings-title">
            <div className="dialog-heading settings-heading">
              <div><p className="eyebrow">{t("settings.eyebrow")}</p><h2 id="settings-title">{t("settings.title")}</h2></div>
              <button className="icon-button" aria-label={t("settings.close")} onClick={() => setSettingsOpen(false)}><X size={18} /></button>
            </div>

            <section className="settings-section" aria-labelledby="appearance-title">
              <h3 id="appearance-title">{t("settings.appearance")}</h3>
              <div className="settings-choice-row" role="group" aria-label={t("settings.themeAria")}>
                <button className={"settings-choice" + (theme === "light" ? " is-active" : "")} aria-pressed={theme === "light"} disabled={!preferencesLoaded || backupBusy} onClick={() => updatePreference({ theme: "light" })}>
                  <Sun size={17} /><span>{t("settings.themeLight")}</span>
                </button>
                <button className={"settings-choice" + (theme === "dark" ? " is-active" : "")} aria-pressed={theme === "dark"} disabled={!preferencesLoaded || backupBusy} onClick={() => updatePreference({ theme: "dark" })}>
                  <Moon size={17} /><span>{t("settings.themeDark")}</span>
                </button>
              </div>
              <div className="settings-control settings-retention-control">
                <div><strong>{t("settings.languageLabel")}</strong></div>
                <select
                  className="settings-select"
                  aria-label={t("settings.languageLabel")}
                  value={locale}
                  onChange={(event) => setLocale(event.target.value as LocaleCode)}
                >
                  {LANGUAGES.map((lang) => (
                    <option key={lang.code} value={lang.code}>{lang.nativeName}</option>
                  ))}
                </select>
              </div>
            </section>

            <section className="settings-section" aria-labelledby="reading-settings-title">
              <h3 id="reading-settings-title">{t("settings.readingPrivacy")}</h3>
              <div className="settings-control">
                <div><strong>{t("settings.externalImages")}</strong><span>{t("settings.externalImagesSub")}</span></div>
                <button
                  className={"settings-toggle" + (externalImagesEnabled ? " is-on" : "")}
                  type="button"
                  disabled={!preferencesLoaded || backupBusy}
                  aria-label={externalImagesEnabled ? t("settings.disableImagesAria") : t("settings.enableImagesAria")}
                  aria-pressed={externalImagesEnabled}
                  onClick={() => updatePreference({ external_images_enabled: !(preferenceDraftRef.current?.external_images_enabled ?? externalImagesEnabled) })}
                >
                  {externalImagesEnabled ? <ImageIcon size={17} /> : <ImageOff size={17} />}
                  <span>{externalImagesEnabled ? t("settings.enabled") : t("settings.disabled")}</span>
                </button>
              </div>
              <p className="settings-copy">{t("settings.imagesNote")}</p>
              <div className="settings-control settings-retention-control">
                <div><strong>{t("settings.retentionTitle")}</strong><span>{t("settings.retentionSub")}</span></div>
                <select
                  className="settings-select"
                  aria-label={t("settings.retentionAria")}
                  disabled={!preferencesLoaded || backupBusy}
                  value={articleRetentionDays}
                  onChange={(event) => updatePreference({ article_retention_days: Number(event.target.value) as 0 | 90 | 180 | 365 })}
                >
                  <option value={0}>{t("settings.retentionUnlimited")}</option>
                  <option value={90}>{t("settings.retentionDays", { days: 90 })}</option>
                  <option value={180}>{t("settings.retentionDays", { days: 180 })}</option>
                  <option value={365}>{t("settings.retentionDays", { days: 365 })}</option>
                </select>
              </div>
              <p className="settings-copy">{t("settings.retentionNote")}</p>
              <div className="settings-control">
                <div><strong>Deduplicate articles</strong><span>Hide repeated URLs or titles and show a similar count.</span></div>
                <button
                  className={"settings-toggle" + (dedupEnabled ? " is-on" : "")}
                  type="button"
                  disabled={!preferencesLoaded || backupBusy}
                  aria-pressed={dedupEnabled}
                  onClick={() => {
                    const next = !(preferenceDraftRef.current?.dedup_enabled ?? dedupEnabled);
                    setDedupEnabled(next);
                    updatePreference({ dedup_enabled: next });
                  }}
                >
                  <Layers size={17} />
                  <span>{dedupEnabled ? t("settings.enabled") : t("settings.disabled")}</span>
                </button>
              </div>
              <div className="settings-control">
                <div><strong>Mark as read on scroll</strong><span>Automatically mark items read while scrolling past them.</span></div>
                <button
                  className={"settings-toggle" + (markReadOnScroll ? " is-on" : "")}
                  type="button"
                  disabled={!preferencesLoaded || backupBusy}
                  aria-pressed={markReadOnScroll}
                  onClick={() => {
                    const next = !(preferenceDraftRef.current?.mark_read_on_scroll ?? markReadOnScroll);
                    setMarkReadOnScroll(next);
                    updatePreference({ mark_read_on_scroll: next });
                  }}
                >
                  <Check size={17} />
                  <span>{markReadOnScroll ? t("settings.enabled") : t("settings.disabled")}</span>
                </button>
              </div>
              <div className="settings-control settings-retention-control">
                <div><strong>{t("settings.refreshTitle")}</strong><span>{t("settings.refreshSub")}</span></div>
                <select
                  className="settings-select"
                  aria-label={t("settings.refreshAria")}
                  disabled={!preferencesLoaded || backupBusy}
                  value={feedRefreshMinutes}
                  onChange={(event) => updatePreference({ feed_refresh_minutes: Number(event.target.value) as FeedRefreshMinutes })}
                >
                  <option value={0}>{t("settings.refreshDefault")}</option>
                  <option value={5}>{t("settings.refreshMinutes", { minutes: 5 })}</option>
                  <option value={15}>{t("settings.refreshMinutes", { minutes: 15 })}</option>
                  <option value={20}>{t("settings.refreshMinutes", { minutes: 20 })}</option>
                  <option value={30}>{t("settings.refreshMinutes", { minutes: 30 })}</option>
                  <option value={60}>{t("settings.refreshHours", { hours: 1 })}</option>
                  <option value={120}>{t("settings.refreshHours", { hours: 2 })}</option>
                  <option value={360}>{t("settings.refreshHours", { hours: 6 })}</option>
                  <option value={720}>{t("settings.refreshHours", { hours: 12 })}</option>
                  <option value={1440}>{t("settings.refreshHours", { hours: 24 })}</option>
                </select>
              </div>
              <p className="settings-copy">{t("settings.refreshNote")}</p>
              <div className="settings-control">
                <div><strong>{t("settings.shortcutsTitle")}</strong><span>{t("settings.shortcutsSub")}</span></div>
                <button
                  className={"settings-toggle" + (keyboardShortcutsEnabled ? " is-on" : "")}
                  type="button"
                  disabled={!preferencesLoaded || backupBusy}
                  aria-label={keyboardShortcutsEnabled ? t("settings.disableShortcutsAria") : t("settings.enableShortcutsAria")}
                  aria-pressed={keyboardShortcutsEnabled}
                  onClick={() => updatePreference({ keyboard_shortcuts_enabled: !(preferenceDraftRef.current?.keyboard_shortcuts_enabled ?? keyboardShortcutsEnabled) })}
                >
                  <BookOpen size={17} />
                  <span>{keyboardShortcutsEnabled ? t("settings.enabled") : t("settings.disabled")}</span>
                </button>
              </div>
              {!preferencesLoaded && (
                <div className="notice notice-error" role="status">
                  <span>{preferencesError || t("settings.prefsLoading")}</span>
                  {preferencesError && <button className="text-button" type="button" onClick={() => void loadPreferences()}>{t("signin.retry")}</button>}
                </div>
              )}
              {preferencesLoaded && preferencesError && <p className="field-error" role="status">{preferencesError}</p>}
            </section>

            <section className="settings-section" aria-labelledby="mcp-settings-title">
              <h3 id="mcp-settings-title">{t("settings.mcpTitle")}</h3>

              <h4 className="mcp-block-title">{t("settings.mcpRemoteTitle")}</h4>
              {session.remote_mcp_enabled === false ? (
                <p className="settings-copy">{t("settings.mcpRemoteDisabled")}</p>
              ) : (
                <>
                  <p className="settings-copy">{t("settings.mcpRemoteCopy")}</p>
                  {(() => {
                    const remoteMcpUrl = session.remote_mcp_url || `${window.location.origin}/mcp`;
                    const configSnippet = createdMcpToken
                      ? JSON.stringify(
                          {
                            mcpServers: {
                              feedloom: {
                                url: remoteMcpUrl,
                                headers: {
                                  Authorization: `Bearer ${createdMcpToken.token}`,
                                },
                              },
                            },
                          },
                          null,
                          2,
                        )
                      : "";
                    return (
                      <>
                        <div className="mcp-command-row"><code>{remoteMcpUrl}</code></div>
                        <div className="mcp-actions">
                          <button className="button button-soft" type="button" onClick={() => void copyMcpValue(remoteMcpUrl, setMcpUrlCopied)}>
                            {mcpUrlCopied ? <Check size={15} /> : <Copy size={15} />}
                            {mcpUrlCopied ? t("settings.copied") : t("settings.mcpCopyUrl")}
                          </button>
                        </div>

                        <form className="mcp-token-form" onSubmit={(event) => void createMcpToken(event)}>
                          <input
                            type="text"
                            maxLength={64}
                            placeholder={t("settings.mcpTokenLabelPlaceholder")}
                            aria-label={t("settings.mcpTokenLabelPlaceholder")}
                            value={mcpTokenName}
                            onChange={(event) => setMcpTokenName(event.target.value)}
                            disabled={mcpTokenBusy}
                          />
                          <button className="button button-primary" type="submit" disabled={mcpTokenBusy || !mcpTokenName.trim()}>
                            {mcpTokenBusy ? t("settings.mcpCreatingToken") : t("settings.mcpCreateToken")}
                          </button>
                        </form>
                        {mcpTokenFormError && <p className="field-error" role="alert">{mcpTokenFormError}</p>}

                        {createdMcpToken && (
                          <div className="mcp-token-created" role="status">
                            <div className="mcp-token-created-head">
                              <strong>{t("settings.mcpTokenCreatedTitle")}</strong>
                              <button className="text-button" type="button" onClick={() => setCreatedMcpToken(null)}>{t("settings.mcpDismiss")}</button>
                            </div>
                            <div className="mcp-command-row"><code>{createdMcpToken.token}</code></div>
                            <div className="mcp-actions">
                              <button className="button button-soft" type="button" onClick={() => void copyMcpValue(createdMcpToken.token, setMcpTokenCopied)}>
                                {mcpTokenCopied ? <Check size={15} /> : <Copy size={15} />}
                                {mcpTokenCopied ? t("settings.copied") : t("settings.mcpCopyToken")}
                              </button>
                              <button className="button button-soft" type="button" onClick={() => void copyMcpValue(configSnippet, setMcpConfigCopied)}>
                                {mcpConfigCopied ? <Check size={15} /> : <Copy size={15} />}
                                {mcpConfigCopied ? t("settings.copied") : t("settings.mcpCopyConfig")}
                              </button>
                            </div>
                          </div>
                        )}

                        {mcpTokensError && <p className="field-error" role="status">{mcpTokensError}</p>}
                        {mcpTokensLoaded && mcpTokens.length === 0 && (
                          <p className="settings-note">{t("settings.mcpNoTokens")}</p>
                        )}
                        {mcpTokens.length > 0 && (
                          <ul className="mcp-token-list">
                            {mcpTokens.map((token) => (
                              <li key={token.id} className="mcp-token-item">
                                <div className="mcp-token-meta">
                                  <strong>{token.name}</strong>
                                  <span>
                                    <code>{token.token_prefix}…</code> ·{" "}
                                    {token.last_used_at
                                      ? t("settings.mcpTokenLastUsed", { date: new Date(token.last_used_at * 1000).toLocaleDateString(localeMeta.bcp47) })
                                      : t("settings.mcpTokenNeverUsed")}
                                  </span>
                                </div>
                                <button className="button button-soft" type="button" onClick={() => void revokeMcpToken(token.id)}>
                                  {t("settings.mcpRevoke")}
                                </button>
                              </li>
                            ))}
                          </ul>
                        )}
                      </>
                    );
                  })()}
                </>
              )}

              <h4 className="mcp-block-title">{t("settings.mcpLocalTitle")}</h4>
              <p className="settings-copy">{t("settings.mcpCopy")}</p>
              <div className="mcp-command-row"><code>{MCP_SERVER_COMMAND}</code></div>
              <div className="mcp-actions">
                <button className="button button-soft" type="button" onClick={() => void copyMcpValue(MCP_SERVER_COMMAND, setMcpCopied)}>
                  {mcpCopied ? <Check size={15} /> : <Copy size={15} />}
                  {mcpCopied ? t("settings.copied") : t("settings.copyCommand")}
                </button>
                {session.user?.id !== undefined && <span className="mcp-account-id">{t("settings.accountId", { id: session.user.id })}</span>}
              </div>
              <p className="settings-note">{t("settings.mcpNote")}</p>
              {mcpCopyError && <p className="field-error" role="status">{mcpCopyError}</p>}
            </section>

            <section className="settings-section" aria-labelledby="backup-settings-title">
              <h3 id="backup-settings-title">{t("settings.backupTitle")}</h3>
              <p className="settings-copy">{t("settings.backupCopy")}</p>
              <div className="backup-actions">
                <a className="settings-link" href="/api/backup/export"><ArrowDown size={15} /> {t("settings.backupExport")}</a>
                <label className="settings-link backup-import-link">
                  <FileUp size={15} /> {t("settings.backupChoose")}
                  <input key={backupFile?.name ?? "backup-file-input"} type="file" accept=".json,application/json" onChange={(event) => void chooseBackupFile(event)} />
                </label>
              </div>
              {backupPreview && backupFile && (
                <div className="backup-preview">
                  <div><strong>{backupFile.name}</strong><span>{t("settings.backupPreview", { feeds: backupPreview.subscriptions, states: backupPreview.articleStates, saved: backupPreview.savedArticles })}</span></div>
                  <button className="button button-primary" type="button" disabled={backupBusy} onClick={() => void importAccountBackup()}>
                    {backupBusy ? <LoaderCircle className="spin" size={14} /> : <FileUp size={14} />}
                    {backupBusy ? t("settings.backupImporting") : t("settings.backupImport")}
                  </button>
                </div>
              )}
              {backupError && <p className="field-error" role="alert">{backupError}</p>}
              {backupNotice && <p className="settings-success" role="status">{backupNotice}</p>}
            </section>

            <section className="settings-section settings-section-last" aria-labelledby="data-settings-title">
              <h3 id="data-settings-title">{t("settings.subscriptionsTitle")}</h3>
              <p className="settings-copy">{t("settings.subscriptionsCopy")}</p>
              <a className="settings-link" href="/api/opml/export"><ArrowDown size={15} /> {t("nav.exportOpml")}</a>
            </section>
          </section>
        </div>
      )}
      {opmlPreview && (
        <div className="modal-backdrop" onMouseDown={(event) => {
          if (event.target === event.currentTarget && !opmlBusy) setOpmlPreview(null);
        }}>
          <section ref={opmlDialogRef} tabIndex={-1} className="add-dialog opml-preview-dialog" role="dialog" aria-modal="true" aria-labelledby="opml-preview-title">
            <div className="dialog-heading">
              <div><p className="eyebrow">{t("opml.eyebrow")}</p><h2 id="opml-preview-title">{t("opml.title")}</h2></div>
              <button className="icon-button" aria-label={t("opml.close")} disabled={opmlBusy} onClick={() => setOpmlPreview(null)}><X size={18} /></button>
            </div>
            <p className="dialog-copy">{t("opml.summaryLine", { file: opmlFileName, count: opmlPreview.items.length })}</p>
            <div className="opml-summary" aria-label={t("opml.summaryAria")}>
              <span><strong>{opmlPreview.summary.new}</strong> {t("opml.newCount")}</span>
              <span><strong>{opmlPreview.summary.duplicates}</strong> {t("opml.duplicateCount")}</span>
              <span><strong>{opmlPreview.summary.invalid}</strong> {t("opml.invalidCount")}</span>
            </div>
            <div className="opml-folder-plan">
              <strong>{t("opml.foldersTitle")}</strong>
              <span>{opmlPreview.folders_to_create.length ? opmlPreview.folders_to_create.join(" · ") : t("opml.noNewFolders")}</span>
            </div>
            <div className="opml-preview-list">
              {opmlPreview.items.slice(0, 200).map((item, index) => (
                <div className="opml-preview-item" key={`${item.url}-${index}`}>
                  <div><strong>{item.title || item.url}</strong><span>{item.folder} · {item.url}</span></div>
                  <span className={`opml-status is-${item.status}`}>
                    {item.status === "new" ? t("opml.statusNew") : item.status === "duplicate" ? t("opml.statusDuplicate") : t("opml.statusInvalid")}
                  </span>
                </div>
              ))}
              {opmlPreview.items.length > 200 && <p className="opml-list-note">{t("opml.truncated")}</p>}
            </div>
            <div className="dialog-actions">
              <button type="button" className="button button-quiet" disabled={opmlBusy} onClick={() => setOpmlPreview(null)}>{t("add.cancel")}</button>
              <button type="button" className="button button-primary" disabled={opmlBusy || opmlPreview.summary.new === 0} onClick={() => void confirmOpmlImport()}>
                {opmlBusy ? <LoaderCircle className="spin" size={15} /> : <FileUp size={15} />}
                {t("opml.confirm", { count: opmlPreview.summary.new })}
              </button>
            </div>
          </section>
        </div>
      )}
      {unsubscribingFeed && (
        <div className="modal-backdrop" onMouseDown={(event) => {
          if (event.target === event.currentTarget && !unsubscribeBusy) setUnsubscribingFeed(null);
        }}>
          <section ref={unsubscribeDialogRef} tabIndex={-1} className="add-dialog" role="dialog" aria-modal="true" aria-labelledby="unsubscribe-title">
            <div className="dialog-heading">
              <div className="dialog-icon"><Trash2 size={18} /></div>
              <button className="icon-button" aria-label={t("help.close")} disabled={unsubscribeBusy} onClick={() => setUnsubscribingFeed(null)}><X size={18} /></button>
            </div>
            <p className="eyebrow">{t("unsub.eyebrow")}</p>
            <h2 id="unsubscribe-title">{t("unsub.title", { title: unsubscribingFeed.title })}</h2>
            <p className="dialog-copy">{t("unsub.copy")}</p>
            <div className="dialog-actions">
              <button type="button" className="button button-quiet" disabled={unsubscribeBusy} onClick={() => setUnsubscribingFeed(null)}>{t("add.cancel")}</button>
              <button type="button" className="button button-danger" data-dialog-initial disabled={unsubscribeBusy} onClick={() => void confirmUnsubscribeFeed()}>
                {unsubscribeBusy ? <LoaderCircle className="spin" size={15} /> : <Trash2 size={15} />}
                {unsubscribeBusy ? t("unsub.busy") : t("unsub.confirm")}
              </button>
            </div>
          </section>
        </div>
      )}
      {newFolderFeed && (
        <div className="modal-backdrop" onMouseDown={(event) => {
          if (event.target === event.currentTarget && !newFolderBusy) setNewFolderFeed(null);
        }}>
          <section ref={newFolderDialogRef} tabIndex={-1} className="add-dialog" role="dialog" aria-modal="true" aria-labelledby="new-folder-title">
            <div className="dialog-heading">
              <div className="dialog-icon"><Folder size={18} /></div>
              <button className="icon-button" aria-label={t("help.close")} disabled={newFolderBusy} onClick={() => setNewFolderFeed(null)}><X size={18} /></button>
            </div>
            <p className="eyebrow">{t("newFolder.eyebrow")}</p>
            <h2 id="new-folder-title">{t("newFolder.title")}</h2>
            <p className="dialog-copy">{t("newFolder.copy", { title: newFolderFeed.title })}</p>
            <form onSubmit={(event) => void submitNewFolder(event)}>
              <label className="field-label" htmlFor="new-folder-name">{t("newFolder.label")}</label>
              <input
                className="text-input"
                id="new-folder-name"
                type="text"
                data-dialog-initial
                maxLength={80}
                value={newFolderDraft}
                onChange={(event) => setNewFolderDraft(event.target.value)}
                required
              />
              <div className="dialog-actions">
                <button type="button" className="button button-quiet" disabled={newFolderBusy} onClick={() => setNewFolderFeed(null)}>{t("add.cancel")}</button>
                <button type="submit" className="button button-primary" disabled={newFolderBusy || !newFolderDraft.trim()}>
                  {newFolderBusy ? <LoaderCircle className="spin" size={15} /> : <Check size={15} />}
                  {t("newFolder.submit")}
                </button>
              </div>
            </form>
          </section>
        </div>
      )}
      {helpOpen && (
        <div className="modal-backdrop" onMouseDown={(event) => {
          if (event.target === event.currentTarget) setHelpOpen(false);
        }}>
          <section ref={helpDialogRef} tabIndex={-1} className="add-dialog help-dialog" role="dialog" aria-modal="true" aria-labelledby="help-title">
            <div className="dialog-heading">
              <div className="dialog-icon"><CircleHelp size={18} /></div>
              <button className="icon-button" aria-label={t("help.close")} onClick={() => setHelpOpen(false)}><X size={18} /></button>
            </div>
            <p className="eyebrow">{t("help.eyebrow")}</p>
            <h2 id="help-title">{t("help.title")}</h2>
            <div className="shortcut-list">
              <div><span>{t("help.move")}</span><span><kbd>J</kbd> <kbd>K</kbd></span></div>
              <div><span>{t("help.search")}</span><kbd>/</kbd></div>
              <div><span>{t("help.save")}</span><kbd>S</kbd></div>
              <div><span>{t("help.read")}</span><kbd>M</kbd></div>
              <div><span>{t("reader.openSource")}</span><kbd>V</kbd></div>
              <div><span>{t("help.escape")}</span><span><kbd>O</kbd> <kbd>Enter</kbd> <kbd>Esc</kbd></span></div>
              <div><span>{t("feed.markRead")}</span><span><kbd>Shift</kbd> <kbd>A</kbd></span></div>
            </div>
            {!keyboardShortcutsEnabled && <p className="settings-copy">{t("help.disabledNote")}</p>}
          </section>
        </div>
      )}
      {healthOpen && (
        <div className="modal-backdrop" onMouseDown={(event) => {
          if (event.target === event.currentTarget && !healthBusy) setHealthOpen(false);
        }}>
          <section className="add-dialog" role="dialog" aria-modal="true" aria-labelledby="health-title">
            <div className="dialog-heading">
              <div className="dialog-icon"><AlertTriangle size={18} /></div>
              <button className="icon-button" aria-label="Close" onClick={() => setHealthOpen(false)} disabled={healthBusy}><X size={18} /></button>
            </div>
            <p className="eyebrow">Maintenance</p>
            <h2 id="health-title">Feed health &amp; cleanup</h2>
            <div className="health-tabs" role="tablist">
              <FilterButton label={`Failing (${feeds.filter(isFeedFailing).length})`} selected={healthFilter === "failing"} onClick={() => { setHealthFilter("failing"); setHealthSelectedIds([]); }} />
              <FilterButton label={`Inactive >6m (${feeds.filter(isFeedInactive).length})`} selected={healthFilter === "inactive"} onClick={() => { setHealthFilter("inactive"); setHealthSelectedIds([]); }} />
              <FilterButton label={`All (${feeds.length})`} selected={healthFilter === "all"} onClick={() => { setHealthFilter("all"); setHealthSelectedIds([]); }} />
            </div>
            {healthFilteredFeeds.length === 0 ? (
              <p className="settings-copy">No feeds match this filter.</p>
            ) : (
              <>
                <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
                  <input
                    type="checkbox"
                    checked={healthSelectedIds.length > 0 && healthSelectedIds.length === healthFilteredFeeds.length}
                    onChange={(event) => {
                      setHealthSelectedIds(
                        event.target.checked ? healthFilteredFeeds.map((f) => f.id) : [],
                      );
                    }}
                  />
                  Select all ({healthFilteredFeeds.length})
                </label>
                <div className="health-list">
                  {healthFilteredFeeds.map((feed) => {
                    const checked = healthSelectedIds.includes(feed.id);
                    return (
                      <label key={feed.id} className="health-item">
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={(event) => {
                            setHealthSelectedIds((prev) =>
                              event.target.checked
                                ? [...prev, feed.id]
                                : prev.filter((id) => id !== feed.id),
                            );
                          }}
                        />
                        <div style={{ minWidth: 0, flex: 1 }}>
                          <div style={{ fontWeight: 600, fontSize: 14 }}>{feed.title}</div>
                          <div className="health-item-meta">
                            {(feed.folders?.length ? feed.folders : [feed.folder]).join(", ")} · {feed.url}
                          </div>
                          {feed.last_error && (
                            <div className="health-item-error">
                              {feed.consecutive_failures ?? 0} failures: {feed.last_error}
                            </div>
                          )}
                        </div>
                      </label>
                    );
                  })}
                </div>
              </>
            )}
            <div className="dialog-actions">
              <button type="button" className="button" disabled={healthBusy || healthSelectedIds.length === 0} onClick={() => void handleHealthRetrySelected()}>
                Retry selected ({healthSelectedIds.length})
              </button>
              <button type="button" className="button button-primary" disabled={healthBusy || healthSelectedIds.length === 0} onClick={() => void handleHealthDeleteSelected()}>
                Unsubscribe selected ({healthSelectedIds.length})
              </button>
            </div>
          </section>
        </div>
      )}
      {rulesOpen && (
        <div className="modal-backdrop" onMouseDown={(event) => {
          if (event.target === event.currentTarget && !rulesBusy) setRulesOpen(false);
        }}>
          <section className="add-dialog" role="dialog" aria-modal="true" aria-labelledby="rules-title">
            <div className="dialog-heading">
              <div className="dialog-icon"><Filter size={18} /></div>
              <button className="icon-button" aria-label="Close" onClick={() => setRulesOpen(false)} disabled={rulesBusy}><X size={18} /></button>
            </div>
            <p className="eyebrow">Automation</p>
            <h2 id="rules-title">Mute &amp; priority rules</h2>
            <form
              className="rules-form"
              onSubmit={async (event) => {
                event.preventDefault();
                if (!rulePattern.trim()) return;
                setRulesBusy(true);
                try {
                  const created = await api<FilterRule>("/api/rules", {
                    method: "POST",
                    body: JSON.stringify({
                      scope_type: "global",
                      match_field: ruleField,
                      pattern: rulePattern.trim(),
                      action: ruleAction,
                      expires_in_days: ruleExpiresDays ? Number(ruleExpiresDays) : null,
                      target_board_id: ruleAction === "priority" && ruleTargetBoardId ? ruleTargetBoardId : null,
                    }),
                  });
                  setRules((prev) => [created, ...prev]);
                  setRulePattern("");
                  setRuleExpiresDays("");
                  setRuleTargetBoardId("");
                  await loadEntries();
                } finally {
                  setRulesBusy(false);
                }
              }}
            >
              <select value={ruleAction} onChange={(e) => setRuleAction(e.target.value as FilterRule["action"])} aria-label="Rule action">
                <option value="mute">Mute</option>
                <option value="priority">Priority</option>
              </select>
              <select value={ruleField} onChange={(e) => setRuleField(e.target.value as FilterRule["match_field"])} aria-label="Match field">
                <option value="title">Title</option>
                <option value="author">Author</option>
                <option value="domain">Domain</option>
                <option value="any">Any</option>
              </select>
              <select value={ruleExpiresDays} onChange={(e) => setRuleExpiresDays(e.target.value as "" | "1" | "7" | "30")} aria-label="Expiration">
                <option value="">Permanent</option>
                <option value="1">1 day</option>
                <option value="7">7 days</option>
                <option value="30">30 days</option>
              </select>
              {ruleAction === "priority" && boards.length > 0 && (
                <select value={ruleTargetBoardId} onChange={(e) => setRuleTargetBoardId(e.target.value)} aria-label="Auto-save to board">
                  <option value="">No board</option>
                  {boards.map((board) => (
                    <option key={board.id} value={board.id}>→ {board.name}</option>
                  ))}
                </select>
              )}
              <input
                type="text"
                placeholder="Keyword (supports AND, OR, -exclude)…"
                value={rulePattern}
                onChange={(e) => setRulePattern(e.target.value)}
              />
              <button type="submit" className="button button-primary" disabled={rulesBusy || !rulePattern.trim()}>Add rule</button>
            </form>
            {rules.length === 0 ? (
              <p className="settings-copy">No filter rules yet.</p>
            ) : (
              <div className="rules-list">
                {rules.map((rule) => {
                  const targetBoard = rule.target_board_id ? boards.find((b) => b.id === rule.target_board_id) : undefined;
                  const isExpired = Boolean(rule.expires_at && rule.expires_at * 1000 <= Date.now());
                  return (
                  <div key={rule.id} className="rules-item">
                    <div>
                      <strong>{rule.action === "mute" ? "Mute" : "Priority"}</strong> · {rule.match_field} matches “{rule.pattern}”
                      {targetBoard && <span> · → {targetBoard.name}</span>}
                      {rule.expires_at && (
                        <span> · {isExpired ? "Expired" : `Expires ${formatEpoch(rule.expires_at, localeMeta.bcp47)}`}</span>
                      )}
                    </div>
                    <button
                      type="button"
                      className="icon-button"
                      aria-label="Delete rule"
                      disabled={rulesBusy}
                      onClick={async () => {
                        setRulesBusy(true);
                        try {
                          await api(`/api/rules/${encodeURIComponent(rule.id)}`, { method: "DELETE" });
                          setRules((prev) => prev.filter((item) => item.id !== rule.id));
                          await loadEntries();
                        } finally {
                          setRulesBusy(false);
                        }
                      }}
                    >
                      <Trash2 size={15} />
                    </button>
                  </div>
                  );
                })}
              </div>
            )}
            <div className="board-bar" style={{ marginTop: 16 }}>
              <strong>Boards ({boards.length})</strong>
              <input
                type="text"
                placeholder="New board name…"
                value={newBoardName}
                onChange={(e) => setNewBoardName(e.target.value)}
              />
              <button
                type="button"
                className="button"
                disabled={rulesBusy || !newBoardName.trim()}
                onClick={async () => {
                  setRulesBusy(true);
                  try {
                    const created = await api<Board>("/api/boards", {
                      method: "POST",
                      body: JSON.stringify({ name: newBoardName.trim() }),
                    });
                    setBoards((prev) => [...prev, created]);
                    setNewBoardName("");
                  } finally {
                    setRulesBusy(false);
                  }
                }}
              >
                Create board
              </button>
            </div>
            {boards.length > 0 && selectedEntry && (
              <div className="board-bar">
                <select value={boardPickerId || boards[0].id} onChange={(e) => setBoardPickerId(e.target.value)} aria-label="Board">
                  {boards.map((board) => (
                    <option key={board.id} value={board.id}>{board.name} ({board.entry_count})</option>
                  ))}
                </select>
                <input
                  type="text"
                  placeholder="Optional note for current article…"
                  value={boardNoteDraft}
                  onChange={(e) => setBoardNoteDraft(e.target.value)}
                />
                <button
                  type="button"
                  className="button button-primary"
                  disabled={rulesBusy}
                  onClick={async () => {
                    const targetId = boardPickerId || boards[0].id;
                    setRulesBusy(true);
                    try {
                      await api(`/api/boards/${encodeURIComponent(targetId)}/entries/${encodeURIComponent(selectedEntry.id)}`, {
                        method: "POST",
                        body: JSON.stringify({ note: boardNoteDraft.trim() || null }),
                      });
                      setBoardNoteDraft("");
                      const refreshed = await api<Board[]>("/api/boards");
                      setBoards(refreshed);
                    } finally {
                      setRulesBusy(false);
                    }
                  }}
                >
                  Save to board
                </button>
              </div>
            )}
          </section>
        </div>
      )}
    </div>
  );
}

function NavButton({
  icon, label, count, active, onClick,
}: {
  icon: ReactNode;
  label: string;
  count?: number;
  active: boolean;
  onClick: () => void;
}) {
  return <button className={"nav-button" + (active ? " is-active" : "")} onClick={onClick}>
    {icon}<span>{label}</span>{count !== undefined && count > 0 && <span className="nav-count">{count}</span>}
  </button>;
}

function FilterButton({
  label, selected, onClick,
}: {
  label: string;
  selected: boolean;
  onClick: () => void;
}) {
  return <button className={"filter-tab" + (selected ? " selected" : "")} role="tab" aria-selected={selected} onClick={onClick}>{label}</button>;
}

export default App;
