<div align="center">

# Feedloom

**A self-hosted, privacy-first Feedly clone for RSS, Atom, and JSON Feeds — built with Rust, Axum, React, SQLite/PostgreSQL, OIDC, and local/remote MCP support.**

<p>
  <img alt="Rust 2024" src="https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white" />
  <img alt="Axum 0.8" src="https://img.shields.io/badge/Axum-0.8-2bb24c" />
  <img alt="React 19" src="https://img.shields.io/badge/React-19-149eca?logo=react&logoColor=white" />
  <img alt="TypeScript" src="https://img.shields.io/badge/TypeScript-7-3178c6?logo=typescript&logoColor=white" />
  <img alt="SQLite + PostgreSQL" src="https://img.shields.io/badge/Database-SQLite%20%2B%20PostgreSQL-336791?logo=postgresql&logoColor=white" />
  <img alt="Languages 25" src="https://img.shields.io/badge/Languages-25-2bb24c" />
</p>

<p>
  <a href="#features">Features</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#docker--kubernetes">Docker &amp; Kubernetes</a> ·
  <a href="#configuration">Configuration</a> ·
  <a href="#mcp-server">MCP Server</a> ·
  <a href="#privacy--security">Privacy &amp; Security</a>
</p>

<br />

<table>
  <tr>
    <td align="center"><strong>Dark Mode</strong></td>
    <td align="center"><strong>Light Mode</strong></td>
  </tr>
  <tr>
    <td><img src=".github/assets/preview-dark.png" alt="Feedloom Dark Mode" /></td>
    <td><img src=".github/assets/preview-light.png" alt="Feedloom Light Mode" /></td>
  </tr>
</table>

</div>

---

## Features

- **Feedly-inspired Light & Dark UI** — Compact single-line *Title-Only* view with inline accordion reader, Magazine view, Cards view with thumbnails, and Comfortable/Compact density persisted per account and per feed.
- **25 Built-in Languages** — Automatic browser locale detection with instant switching in Settings (including RTL support for Arabic): English, Español, Français, Deutsch, Italiano, Português, Nederlands, Català, Svenska, Dansk, Norsk bokmål, Suomi, Polski, Čeština, Română, Magyar, Ελληνικά, Türkçe, Русский, Українська, العربية, 中文, 日本語, 한국어, and हिन्दी.
- **RSS, Atom & JSON Feed Autodiscovery** — Subscribe by feed URL or website homepage; relative links are resolved safely and multiple feed candidates can be chosen interactively.
- **On-demand Full-Text Extraction** — Clean article extraction powered by `dom_smoothie` (Readability) with lead/hero image (`og:image` / `twitter:image`) and feed media (`media:content`, `enclosure`, `media:thumbnail`) preservation, plus an instant **Source / Full text** toggle.
- **Full-Text Search & Filtering** — SQLite FTS5 or PostgreSQL GIN full-text search across titles, authors, summaries, and extracted content, paired with read/unread/saved filters, date ranges, source filters, and newest/oldest sorting.
- **Keyboard-First Navigation** — `J`/`K` to move between articles, `/` to focus search, `S` to save, `M` to toggle read/unread, `?` for shortcuts help, and `Esc` to close dialogs or the reader.
- **Resilient Background Poller** — Conditional `ETag` / `Last-Modified` requests, `Retry-After` handling on `429`/`503`, jittered exponential backoff (up to 6 hours), and transactional SQLite updates.
- **OPML & Account Backups** — OPML preview (new, duplicate, invalid URLs, and folders to create) + folder-preserving export, per-account JSON export/import in **Settings**, and `feedloom-db` for full SQLite `VACUUM INTO` snapshots.
- **Saved Snapshots** — Bookmarked articles keep a full reading copy per account even after unsubscribing, and merge cleanly if you resubscribe later.
- **Local & OIDC Authentication** — Instant single-account local mode by default, or optional Pocket ID OIDC via Authorization Code + PKCE.
- **Local (`stdio`) & Remote (`Streamable HTTP`) MCP Server** — Query feeds, search full text, read articles, and toggle read/saved states directly from local or remote MCP-compatible AI clients with per-account Bearer tokens.

---

## Architecture

| Component | Stack | Role |
| :--- | :--- | :--- |
| `backend/src/main.rs` | Rust, Axum, SQLx (SQLite + PostgreSQL) | HTTP API, `/mcp` Streamable HTTP endpoint, OIDC/local auth, SSRF-safe fetcher, image proxy, background poller & retention |
| `backend/src/bin/feedloom-mcp.rs` | `rmcp` (`stdio`) | Local MCP server sharing the SQLite or PostgreSQL database |
| `backend/src/bin/feedloom-db.rs` | SQLite `VACUUM INTO` | Offline-safe database backup, integrity check, and restore CLI |
| `frontend/` | React 19, TypeScript, Vite | SPA served from `frontend/dist` (proxied in dev mode) |

---

## Quick Start

### Prerequisites

- **Rust** toolchain (`cargo`)
- **Node.js** & `npm`

### Development

1. Start the frontend dev server:

   ```sh
   cd frontend
   npm install
   npm run dev
   ```

2. In a second terminal from the repository root, start the backend:

   ```sh
   cargo run -p feedloom
   ```

   Vite serves the UI at `http://localhost:5173` and proxies `/api` and `/auth` to the Rust backend.

### Production Build

```sh
cd frontend && npm run build
cargo run --release -p feedloom
```

The backend serves the compiled static assets from `frontend/dist`.

---

## Docker & Kubernetes

Feedloom ships with a 3-stage `Dockerfile` (Node frontend build → Rust release binary → non-root `debian:bookworm-slim` runtime on port `8080`), a `compose.yaml` stack with PostgreSQL 17, and an agnostic Helm chart under [`charts/feedloom`](charts/feedloom).

### Docker / Apple Container

```sh
# Pull from GHCR or build locally
docker build -t feedloom:latest .

# Run standalone with persistent SQLite storage
docker run -d --name feedloom \
  -p 8080:8080 \
  -v feedloom_data:/data \
  -e APP_PUBLIC_URL=http://localhost:8080 \
  -e SESSION_COOKIE_SECURE=false \
  feedloom:latest
```

### Docker Compose (PostgreSQL)

```sh
docker compose up --build -d
```

This starts PostgreSQL 17 and Feedloom wired with `DATABASE_URL=postgres://feedloom:feedloom@postgres:5432/feedloom`, applying `backend/migrations_postgres` automatically on startup.

### Helm Chart (Kubernetes)

Install from the OCI registry or a local checkout (`charts/feedloom`). It works with SQLite (PVC) out of the box, or with any external/managed PostgreSQL (such as CloudNativePG, Zalando Postgres Operator, RDS, or Neon) by referencing a standard Kubernetes `Secret`:

```sh
# Default (SQLite + 1Gi PVC)
helm install feedloom oci://ghcr.io/nidr0x/charts/feedloom \
  --set app.publicUrl=https://feeds.example.com \
  --set app.sessionCookieSecure=true

# With any external PostgreSQL Secret
helm install feedloom oci://ghcr.io/nidr0x/charts/feedloom \
  --set database.mode=postgres \
  --set database.postgres.existingSecret=feedloom-db \
  --set database.postgres.secretKey=DATABASE_URL \
  --set app.publicUrl=https://feeds.example.com \
  --set app.sessionCookieSecure=true
```

### Generic Kubernetes Manifest

If you prefer plain manifests over Helm, mount `DATABASE_URL` from any standard `Secret`:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: feedloom
spec:
  replicas: 1
  template:
    spec:
      containers:
        - name: feedloom
          image: ghcr.io/nidr0x/feedloom:main
          ports:
            - containerPort: 8080
          env:
            - name: DATABASE_URL
              valueFrom:
                secretKeyRef:
                  name: feedloom-db
                  key: DATABASE_URL
            - name: APP_PUBLIC_URL
              value: https://feeds.example.com
          readinessProbe:
            httpGet:
              path: /healthz
              port: 8080
```

---

## Configuration

Copy `.env.example` to `.env` (or pass environment variables directly):

| Variable | Default | Description |
| :--- | :--- | :--- |
| `DATABASE_URL` | `sqlite://reader.db?mode=rwc` | `sqlite://...` (WAL + `foreign_keys=ON`) or `postgres://...` / `postgresql://...` connection string |
| `APP_PUBLIC_URL` | `http://localhost:5173` | Public origin used for CSRF/origin checks and OIDC callbacks |
| `LISTEN_ADDR` | `127.0.0.1` (`0.0.0.0` with OIDC) | Bind IP address |
| `PORT` | `8080` | HTTP listen port |
| `SESSION_COOKIE_SECURE` | `true` | Set `false` only for local plain-HTTP development |
| `LOCAL_AUTH_ALLOW_REMOTE` | `false` | Allow local passwordless mode beyond loopback (trusted network/proxy only) |
| `OIDC_ENABLED` | `false` | Enable Pocket ID OIDC login (requires all `OIDC_*` variables below) |
| `OIDC_ISSUER_URL` | — | OIDC issuer URL |
| `OIDC_CLIENT_ID` | — | OIDC client ID |
| `OIDC_CLIENT_SECRET` | — | OIDC client secret |
| `OIDC_REDIRECT_URI` | — | Exact OIDC callback URL (e.g. `https://feeds.example.com/auth/callback`) |
| `FEED_POLL_MINUTES` | `20` | Minimum background poll interval in minutes (minimum `5`) |
| `MCP_REMOTE_ENABLED` | `true` | Enable the authenticated Streamable HTTP `/mcp` endpoint |
| `MCP_ALLOWED_HOSTS` | — | Optional comma-separated extra `Host` headers allowed on `/mcp` |

---

## MCP Server

Feedloom supports both **Remote MCP (Streamable HTTP)** on `/mcp` and **Local MCP (`stdio`)** via `feedloom-mcp`.

### Remote MCP (Streamable HTTP)

Create a personal Bearer token in **Settings → MCP integration**, then point any Streamable HTTP MCP client at `https://your-feedloom-host/mcp`:

```json
{
  "mcpServers": {
    "feedloom": {
      "url": "https://feeds.example.com/mcp",
      "headers": {
        "Authorization": "Bearer flm_your_token_here"
      }
    }
  }
}
```

Tokens are hashed with SHA-256 at rest, scoped to the account that created them, and can be revoked at any time from **Settings**.

### Local MCP (`stdio`)

`feedloom-mcp` exposes your feeds and articles over `stdio` without opening any network port. If the database has a single account, it is selected automatically; for multi-user setups, set `FEEDLOOM_MCP_USER_ID` (shown in **Settings**).

```json
{
  "mcpServers": {
    "feedloom": {
      "command": "cargo",
      "args": ["run", "--quiet", "-p", "feedloom", "--bin", "feedloom-mcp"],
      "cwd": "/absolute/path/to/feedloom",
      "env": {
        "FEEDLOOM_MCP_USER_ID": "1"
      }
    }
  }
}
```

Available tools: `list_feeds`, `list_articles` (`state`: `unread` | `read` | `saved` | `all`, `sort`: `newest` | `oldest`), `get_article`, `set_article_read`, and `set_article_saved`.

---

## Privacy & Security

- **SSRF Protection** — Blocks private, loopback, and non-global IPs for feed fetching, autodiscovery, full-text extraction, and image proxying, re-validating and pinning DNS across redirects.
- **Image Proxy & Tracker Filtering** — Proxies article images and favicons over `/api/image` (max 8 MB, no cookies or `Referer` forwarded) and strips known tracking URLs and tiny (`<= 2px`) images.
- **HTML Sanitization** — Feed and extracted HTML is sanitized server-side with `ammonia` and client-side with `DOMPurify`.
- **Session Hardening** — `HttpOnly`, `SameSite=Lax`, `Secure` (by default) session cookies, plus origin checks on all mutating endpoints.

---

## Testing

```sh
# Backend & MCP test suite (in-memory SQLite)
cargo test -p feedloom

# Frontend type-check & production bundle
cd frontend && npm run build
```
