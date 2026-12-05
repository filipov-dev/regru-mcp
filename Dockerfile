# regru-mcp in HTTP mode (`serve --http-config`).
#
#   docker build -t regru-mcp .
#   docker run --rm -p 127.0.0.1:8769:8769 \
#     -v "$PWD/http.toml:/etc/regru-mcp/http.toml:ro" \
#     -v "$PWD/credentials.toml:/run/secrets/regru-credentials:ro" \
#     regru-mcp
#
# HTTP settings live in http.toml (copy http.example.toml); it must be readable
# by container uid 10001. Only SHA-256 hashes of client MCP tokens are stored
# in http.toml; clients send tokens via `Authorization: Bearer <token>`.
#
# Container credentials are mounted as a secret (/run/secrets/regru-credentials)
# with mode 0600 or 0400 owned by uid 10001. REG.API v2 write/destructive calls
# stay fail-closed blocked in HTTP mode (CloudVPS and REG.API v2 read work).

ARG RUST_VERSION=1.99.1
ARG ALPINE_VERSION=3.22

FROM docker.io/library/rust:${RUST_VERSION}-alpine${ALPINE_VERSION} AS build

RUN apk add --no-cache musl-dev perl make cmake

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

ENV CARGO_PROFILE_RELEASE_STRIP=symbols \
    CARGO_TERM_COLOR=never
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p regru-mcp \
    && cp target/release/regru-mcp /usr/local/bin/regru-mcp
RUN if ldd /usr/local/bin/regru-mcp >/dev/null 2>&1; then \
        echo "regru-mcp is dynamically linked" >&2; exit 1; \
    fi

FROM docker.io/library/alpine:${ALPINE_VERSION}

RUN apk add --no-cache ca-certificates \
    && adduser -D -H -u 10001 -s /sbin/nologin regru \
    && mkdir -p /etc/regru-mcp

COPY --from=build /usr/local/bin/regru-mcp /usr/local/bin/regru-mcp
RUN /usr/local/bin/regru-mcp --version

USER 10001:10001
EXPOSE 8769

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1:8769/health || exit 1

ENTRYPOINT ["/usr/local/bin/regru-mcp"]
CMD ["serve", "--http-config", "/etc/regru-mcp/http.toml"]
