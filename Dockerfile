FROM rust:1-slim AS build
WORKDIR /src
# Only what the relay is built from: editing anything else leaves the image unchanged.
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY static static
# Cached between builds, so dependencies are compiled only once.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --bin lynx-server && cp target/release/lynx-server /lynx-server

FROM debian:stable-slim
COPY --from=build /lynx-server /usr/local/bin/
EXPOSE 443/tcp 443/udp
ENTRYPOINT ["lynx-server", "--port", "443"]
