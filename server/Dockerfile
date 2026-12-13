# syntax=docker/dockerfile:1.7

# Speech models: their own stage and layer, so code changes don't re-download ~1 GB. The
# files already in ./models (the `model-files` context in compose.yaml) are used as they are;
# only missing ones are downloaded, and everything is checked against scripts/models.sha256.
# Upstream release archives can be replaced (sherpa-onnx's parakeet archive was, on
# 2026-11-07), so a kept ./models keeps the build from depending on them.
FROM debian:bookworm-slim AS models
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl bzip2 \
 && rm -rf /var/lib/apt/lists/*
COPY scripts/fetch-models.sh scripts/models.sha256 /opt/fetch/
COPY --from=model-files . /models
RUN /opt/fetch/fetch-models.sh /models

FROM rust:1.97.1-bookworm AS builder
RUN apt-get update \
 && apt-get install -y --no-install-recommends cmake python3-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock config.default.toml ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --features python \
 && cp target/release/tincan /usr/local/bin/tincan

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl python3 libpython3.11 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --create-home --uid 10001 tincan
COPY --from=models /models /models
COPY --from=builder /usr/local/bin/tincan /usr/local/bin/tincan
COPY python /app/python
USER tincan
ENV RUST_LOG=info
EXPOSE 8090
# Assumes the default bind port; adjust if you change TINCAN_SERVER__BIND.
HEALTHCHECK --interval=30s --timeout=3s --start-period=30s \
    CMD curl -fsS http://127.0.0.1:8090/healthz || exit 1
ENTRYPOINT ["tincan"]
CMD ["serve"]
