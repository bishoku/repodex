# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder

WORKDIR /build

# Cache dependencies first
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo "fn main() {}" > src/main.rs && echo "" > src/lib.rs
RUN cargo build --release --locked && rm -rf src

# Build the actual binary
COPY src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends git ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

RUN useradd --uid 10001 --create-home --shell /usr/sbin/nologin repodex \
    && mkdir -p /data/repos \
    && chown -R repodex:0 /data \
    && chmod -R g=u /data

COPY --from=builder /build/target/release/repodex /usr/local/bin/repodex

ENV HOME=/tmp/repodex-home \
    REPODEX_HOST=0.0.0.0 \
    REPODEX_PORT=8080 \
    DATA_DIR=/data/repos \
    LOG_FORMAT=json

USER repodex
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/repodex"]
