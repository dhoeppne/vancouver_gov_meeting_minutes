# The Rust scraper, as a small runtime image.
#
# Build from the repository root (the image embeds scripts/data/):
#   docker build -f rust/Dockerfile -t vancouver-scrape:local .
# rust/build.sh does this and tags the image with the git commit.

# Builder: Rust 1.99.1 on Debian trixie. btls-sys compiles BoringSSL,
# which needs cmake, a C++ compiler and libclang for bindgen.
FROM rust:1.99.1-slim-trixie@sha256:f6c4a35d21dbb3c89d7a8d056c193e94fc09037f2b58dd858b09c39a47dd02d7 AS build
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake clang libclang-dev g++ make perl pkg-config git \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY scripts/data/ scripts/data/
COPY rust/ rust/
WORKDIR /src/rust
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/rust/target \
    cargo build --release --locked --bin vancouver-scrape \
    && cp target/release/vancouver-scrape /vancouver-scrape

# Parity tools (rust/parity/run.sh): the standalone PDF text extractor.
# Built only with --target tools; the runtime image below does not carry it.
FROM build AS tools
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/rust/target \
    cargo build --release --locked --bin pdftext \
    && cp target/release/pdftext /usr/local/bin/pdftext

# Runtime: glibc, libstdc++ and nothing else. No shell, no bash, so the
# legacy ~/vancouver_scraper/.env loader is a no-op; compose sets the env.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2
COPY --from=build /vancouver-scrape /usr/local/bin/vancouver-scrape
# Run as uid/gid 1000 (david on Hyperion) so archive files keep their owner.
USER 1000:1000
ENTRYPOINT ["/usr/local/bin/vancouver-scrape"]
CMD ["--schedule"]
HEALTHCHECK --interval=5m --timeout=10s --start-period=1m \
    CMD ["/usr/local/bin/vancouver-scrape", "--healthcheck"]
