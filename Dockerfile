FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release --bin lynx-server

FROM debian:stable-slim
COPY --from=build /src/target/release/lynx-server /usr/local/bin/
EXPOSE 443/tcp 443/udp
ENTRYPOINT ["lynx-server", "--port", "443"]
