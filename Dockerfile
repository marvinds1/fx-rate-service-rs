FROM rust:1.100-slim-trixie AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked && rm -rf src
COPY src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM debian:trixie-slim
RUN useradd --system --uid 10001 app
COPY --from=build /app/target/release/fx-rate-service-rs /usr/local/bin/fx-rate-service-rs
USER app
EXPOSE 8080
ENTRYPOINT ["fx-rate-service-rs"]
