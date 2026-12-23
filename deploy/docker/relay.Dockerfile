# syntax=docker/dockerfile:1
# Relay image for the Remote Desktop MVP (relay + PWA static hosting).
#
# Build from the repository root:
#   docker build -f deploy/docker/relay.Dockerfile -t rd-relay:local .
# Run (publish on host loopback only; put Cloudflare Tunnel / Caddy / Nginx in front):
#   docker run --rm -p 127.0.0.1:27183:27183 \
#     -e RELAY_PUBLIC_URL=https://relay.example.com -e RELAY_TRUST_PROXY=1 \
#     -v rd-relay-data:/data rd-relay:local
# Or use docker-compose.yml at the repository root.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY crates/rd-protocol crates/rd-protocol
COPY relay relay
RUN cargo build --release --locked --manifest-path relay/Cargo.toml

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /app --shell /usr/sbin/nologin relay \
 && mkdir -p /app /data \
 && chown -R relay:relay /app /data

WORKDIR /app
COPY --from=build /src/relay/target/release/relay /usr/local/bin/relay
COPY clients/web /app/web

# Inside the container the relay must listen on all interfaces; the published
# host port is what stays on 127.0.0.1 (see docker-compose.yml).
ENV RELAY_BIND=0.0.0.0 \
    RELAY_PORT=27183 \
    RELAY_DB_PATH=/data/relay.db \
    RELAY_STATIC_DIR=/app/web \
    RELAY_PUBLIC_URL=http://localhost:27183 \
    RELAY_LOG_LEVEL=info

EXPOSE 27183
VOLUME ["/data"]
USER relay

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD curl -fsS "http://127.0.0.1:${RELAY_PORT}/healthz" >/dev/null || exit 1

ENTRYPOINT ["/usr/local/bin/relay"]
