# syntax=docker/dockerfile:1
FROM rust:1.97-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY rust/Cargo.toml rust/Cargo.toml
COPY rust/src rust/src
COPY rust/migrations rust/migrations
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -j 2 && install target/release/board-server /usr/local/bin/board-server

FROM debian:bookworm-slim AS settings
ARG ENV_FILE=.production.env
RUN --mount=type=bind,source=env,target=/settings,readonly \
    case "$ENV_FILE" in ""|*/*|.|..) exit 1;; esac && \
    if [ -f "/settings/$ENV_FILE" ]; then cp "/settings/$ENV_FILE" /board.env; \
    elif [ "$ENV_FILE" = .production.env ]; then touch /board.env; else exit 1; fi

FROM debian:bookworm-slim
ARG ERP_GIT_REVISION
LABEL org.opencontainers.image.source="https://github.com/pksep/board_server" org.opencontainers.image.revision="$ERP_GIT_REVISION"
WORKDIR /app/board_server
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /usr/local/bin/board-server /usr/local/bin/board-server
COPY --from=settings --chown=65532:65532 --chmod=0400 /board.env env/.production.env
USER 65532:65532
EXPOSE 5000
ENTRYPOINT ["/usr/local/bin/board-server"]
