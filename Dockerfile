# AI Cinema Server (v1.0.0) — 极轻无头 NAS / 局域网串流服务
FROM rust:1.85-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --bin cinema-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/cinema-server /usr/local/bin/cinema-server
ENV CINEMA_DATA_DIR=/data \
    CINEMA_BIND=0.0.0.0 \
    CINEMA_PORT=8765
EXPOSE 8765
VOLUME ["/data", "/media"]
ENTRYPOINT ["/usr/local/bin/cinema-server"]
