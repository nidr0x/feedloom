# Stage 1: Build the React + Vite frontend
FROM node:22-slim AS frontend-builder
WORKDIR /src/frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

# Stage 2: Build the Rust backend (SQLite + PostgreSQL support)
FROM rust:1-slim-bookworm AS backend-builder
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY backend/ ./backend/
RUN cargo build --release --package feedloom

# Stage 3: Minimal non-root runtime image
FROM debian:bookworm-slim AS runtime
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 feedloom \
    && useradd --system --uid 10001 --gid feedloom --home-dir /app --shell /usr/sbin/nologin feedloom \
    && mkdir -p /data \
    && chown -R feedloom:feedloom /app /data

COPY --from=backend-builder /src/target/release/feedloom /app/feedloom
COPY --from=frontend-builder /src/frontend/dist /app/frontend/dist

ENV HOST=0.0.0.0 \
    PORT=8080 \
    STATIC_DIR=/app/frontend/dist \
    DATABASE_URL=sqlite:///data/feedloom.db?mode=rwc

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

USER feedloom
ENTRYPOINT ["/app/feedloom"]
