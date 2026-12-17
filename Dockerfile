# 9Router Rust — image produksi.
# Build: docker build -t 9router-rust .
# Run:   docker run -d -p 127.0.0.1:20128:20128 -v "$HOME/.9router:/data" 9router-rust
FROM rust:1-slim AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
COPY crates ./crates
RUN cargo build --release --locked 2>/dev/null || cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/9router-rust /usr/local/bin/9router-rust
VOLUME ["/data"]
EXPOSE 20128
ENTRYPOINT ["9router-rust", "serve", "--host", "0.0.0.0", "--data-dir", "/data"]
