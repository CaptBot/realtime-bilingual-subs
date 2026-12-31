# syntax=docker/dockerfile:1
# Realtime bilingual subtitles — single-container image.
# subs-server + llama-server (Hy-MT refinement) run in one container,
# supervised by docker-entrypoint.sh.

FROM rust:1-bookworm AS build
WORKDIR /build
COPY server/Cargo.toml ./
COPY server/src ./src
COPY server/static ./static
RUN cargo build --release && cp target/release/subs-server /subs-server

# Runtime base is the official llama.cpp server image itself, so
# llama-server and its shared libs always match the system libraries.
FROM ghcr.io/ggml-org/llama.cpp:server
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl openssl \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /subs-server /usr/local/bin/subs-server
COPY docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
RUN chmod +x /usr/local/bin/docker-entrypoint.sh

# Models + Bergamot cache + generated key live in the /data volume.
ENV SUBS_ROOT=/data \
    SUBS_MODELS=/data/models \
    XDG_CACHE_HOME=/data/cache \
    SUBS_PORT=8090 \
    HYMT_URL=http://127.0.0.1:8082
VOLUME ["/data"]
EXPOSE 8090
HEALTHCHECK --interval=30s --timeout=5s --start-period=180s \
  CMD curl -sf http://127.0.0.1:${SUBS_PORT}/health || exit 1
ENTRYPOINT ["docker-entrypoint.sh"]
CMD []
