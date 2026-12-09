# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder
# reqwest 默认走 native-tls，Linux 上需要 OpenSSL 开发包。
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release -p vsm-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/vsm-server /usr/local/bin/vsm-server
ENV VSM_BIND=0.0.0.0:8080
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["vsm-server"]
