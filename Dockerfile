# The engine's server, `commerce-db`, as an image. Build context: the
# repository's root.
#
#   docker compose up -d        (compose.yaml, beside this file)

FROM public.ecr.aws/docker/library/rust:1.99.1-slim-trixie@sha256:f6c4a35d21dbb3c89d7a8d056c193e94fc09037f2b58dd858b09c39a47dd02d7 AS build
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential perl python3 zlib1g-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p server && cp target/release/commerce-db /usr/local/bin/commerce-db

FROM public.ecr.aws/docker/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
COPY --from=build /usr/local/bin/commerce-db /usr/local/bin/commerce-db
VOLUME /data
EXPOSE 50051
ENTRYPOINT ["commerce-db", "--dir", "/data", "--listen", "0.0.0.0:50051", "--allow-plaintext"]
