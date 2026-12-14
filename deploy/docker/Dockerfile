# syntax=docker/dockerfile:1
#
# Multi-stage image for a Fox service (docs/en/deploy.md). Build from the
# repository root:
#
#   docker build -f deploy/docker/Dockerfile -t fox-app .
#
# The builder uses the toolchain pinned in rust-toolchain.toml; the runtime
# is distroless (glibc, CA certificates, no shell, no package manager) and
# runs as an unprivileged user. TLS uses rustls, so no OpenSSL is needed.
# For your own app, change the -p/--bin arguments (APP_PACKAGE/APP_BIN).

ARG RUST_VERSION=1.100.1

FROM docker.io/library/rust:${RUST_VERSION}-slim-trixie AS build
ARG APP_PACKAGE=fox-deploy-example
ARG APP_BIN=fox-app
WORKDIR /src
COPY . .
# Cache mounts keep the registry and target directory between builds.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p "$APP_PACKAGE" --bin "$APP_BIN" \
    && install -D -m 0755 "target/release/$APP_BIN" /out/app

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/app /usr/local/bin/app
ENV FOX_ADDR=0.0.0.0:8080 \
    RUST_LOG=info
EXPOSE 8080
# 65532 is distroless' "nonroot" user; the filesystem can be read-only.
USER 65532:65532
# The app drains on SIGTERM (fox_framework::shutdown_signal).
STOPSIGNAL SIGTERM
# Docker-format images only; Kubernetes uses the chart's probes instead.
HEALTHCHECK --interval=10s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/app", "probe", "/readyz"]
ENTRYPOINT ["/usr/local/bin/app"]
