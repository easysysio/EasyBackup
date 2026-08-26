# Build a statically linked server, then ship it on a minimal base image.
FROM rust:1.95-alpine AS build

RUN apk add --no-cache musl-dev

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# Only the server is needed in the image; the CLI and GUI run on client machines.
RUN cargo build --release --locked -p easybackup-server \
    && strip target/release/easybackup-server

FROM alpine:3.22

RUN apk add --no-cache ca-certificates \
    && adduser -D -H -u 10001 easybackup \
    && mkdir -p /data \
    && chown easybackup /data

COPY --from=build /src/target/release/easybackup-server /usr/local/bin/easybackup-server

USER easybackup
VOLUME ["/data"]
EXPOSE 8787

ENV EASYBACKUP_DATA=/data \
    EASYBACKUP_LISTEN=0.0.0.0:8787

# Pass a token with -e EASYBACKUP_TOKENS=... (generate one with
# `docker run --rm easybackup-server --new-token`).
ENTRYPOINT ["easybackup-server"]
