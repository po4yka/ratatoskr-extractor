# Browser worker image: Debian + Chromium + the compiled worker binary.
# Built from the workspace root: docker build -f deploy/browser-worker/Dockerfile .
# The builder is Debian 12, as the runtime stage is: `rust:1.100-slim` is Debian 13, and a binary
# linked against its newer glibc does not start on glibc 2.36.
FROM rust:1.100.1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS build
WORKDIR /build
RUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY services services
RUN cargo build --release --locked --bin ratatoskr-browser-worker

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update \
    && apt-get install -y --no-install-recommends chromium ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /build/target/release/ratatoskr-browser-worker /usr/local/bin/
ENV BROWSER_CHROME_BIN=/usr/bin/chromium
ENTRYPOINT ["ratatoskr-browser-worker"]
