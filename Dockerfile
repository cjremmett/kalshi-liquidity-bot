FROM rust:1.97-slim-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/build/target cargo build --locked --release && cp target/release/kalshi-liquidity-bot /bot
FROM debian:bookworm-slim
COPY --from=build /bot /usr/local/bin/bot
USER 65532:65532
WORKDIR /app
ENTRYPOINT ["bot"]
CMD ["run"]
