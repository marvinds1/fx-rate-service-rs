# fx-rate-service-rs

An HTTP service that prices currency conversions and **locks the quoted rate** for a short time,
written in Rust with axum, tokio and Redis. A client asks for a quote, shows it to the customer,
and redeems it when the customer confirms — at exactly the quoted amount, once.

![CI](https://github.com/marvinds1/fx-rate-service-rs/actions/workflows/ci.yml/badge.svg)

It is a Rust port of [fx-rate-service](https://github.com/marvinds1/fx-rate-service)
(Java 17 + Spring Boot + gRPC) with the same domain rules, exposed as a small JSON API instead of
gRPC. Both are the multi-currency building block for
[payment-ledger-service](https://github.com/marvinds1/payment-ledger-service): before booking a
cross-currency transfer, the ledger redeems a quote and books both legs at the locked rate.

## Highlights

| Concern | How it is handled |
|---|---|
| Rate lock | A quote is stored in Redis with a TTL (default 30s). The customer gets the price they saw, not the price at execution time. |
| Exactly-once redemption | Redeeming uses Redis `GETDEL`, which is atomic: of many concurrent redeems for one quote, exactly one succeeds (tested with 8 parallel calls). Expired or used quotes return `404`. |
| Money math | [`rust_decimal`](https://docs.rs/rust_decimal) (96-bit, no floating point) with 16 significant digits for rates; amounts are integer minor units. Only the final amount is rounded, always **down** to the target currency's minor unit (respects 0-decimal currencies like JPY). |
| Cross rates | All rates are kept against USD; `IDR→SGD` is derived as `SGD/USD ÷ IDR/USD`, so N currencies need N rates, not N². |
| Spread | Configurable margin in basis points, returned on the quote alongside the mid and customer rate for transparency. |
| Errors | One JSON shape for every failure: `{"error": "<code>", "message": "..."}` with `400 / 401 / 404 / 413 / 503`. Domain errors are typed enums (`thiserror`), mapped to HTTP in one place. |
| Operability | `/health` pings Redis, structured JSON logs with one span per request (`tower-http` trace), graceful shutdown on `SIGTERM` / Ctrl-C. |

## Security, performance and concurrency

| Risk | Guard |
|---|---|
| Unauthenticated access | `x-api-key` header checked by an axum middleware when `FX_API_KEYS` is set (`client-id:secret` pairs, ≥16-char secrets, several per client for rotation), compared in constant time (`subtle`). `/health` is open. |
| Quote theft / quote burning | Quotes are stored per client (`fx:{client}:quote:{id}`). Another client's redeem looks up a different key, so it can neither use nor consume someone else's quote. Quote ids must be UUIDs. |
| Double redemption | `GETDEL` is atomic: of 8 concurrent redeems exactly one succeeds (tested). |
| Retried create | Optional `request_id`: a Lua script stores the request id and the quote in one atomic step, so concurrent retries all get the same quote (tested with 8 in parallel; the first gets `201`, replays `200`). Reusing an id with different parameters → `400`. A replay returns the *same* quote, so if it was already redeemed it stays redeemed — retries can never yield a second conversion. |
| Abuse / oversized calls | 16 KB body limit (`413`), 5 s request timeout, `deny_unknown_fields` on input, per-quote limit of 1,000,000 USD equivalent, checked decimal arithmetic (no silent overflow). |
| Slow or down Redis | 500 ms response timeout, 1 s connect timeout on a reconnecting `ConnectionManager`; failures map to `503` (retryable) instead of `500`. |
| Redis Cluster | Keys use a `{client}` hash tag so the Lua script's keys always live in one slot. |
| Container | Multi-stage build, release binary with thin LTO on `debian:trixie-slim`, runs as a non-root user. |

## Flow

```mermaid
sequenceDiagram
    participant App as Mobile app / Transfer service
    participant FX as fx-rate-service-rs
    participant R as Redis

    App->>FX: POST /v1/quotes (IDR → USD, 1,000,000.00)
    FX->>FX: mid = USD/IDR, customer = mid × (1 − spread)
    FX->>R: SET fx:{client}:quote:{id} … EX 30
    FX-->>App: 201 Quote{id, 61.23 USD, rates, expires_at}
    Note over App: customer confirms within 30s
    App->>FX: POST /v1/quotes/{id}/redeem
    FX->>R: GETDEL fx:{client}:quote:{id}
    R-->>FX: quote (or nil if expired / already used)
    FX-->>App: 200 Quote  |  404
```

## API

| Endpoint | Description |
|---|---|
| `POST /v1/quotes` `{sell_currency, buy_currency, sell_amount_minor, request_id?}` | Price and lock a conversion; idempotent with `request_id` |
| `POST /v1/quotes/{quote_id}/redeem` | Consume a quote exactly once (only by the client that created it) |
| `GET /v1/rates?base=USD` | Indicative mid rates against a base (not lockable) |
| `GET /health` | Health (pings Redis) |

```bash
curl -s -H "x-api-key: $FX_API_KEY" -H 'content-type: application/json' \
  -d '{"sell_currency":"IDR","buy_currency":"USD","sell_amount_minor":100000000,"request_id":"checkout-42"}' \
  localhost:8080/v1/quotes
```

```json
{
  "quote_id": "6ca3f952-…",
  "sell_currency": "IDR",
  "buy_currency": "USD",
  "sell_amount_minor": 100000000,
  "buy_amount_minor": 6123,
  "mid_rate": "0.00006153846153846154",
  "customer_rate": "0.00006123076923076923",
  "spread_bps": 50,
  "expires_at": "2026-12-04T17:33:06.72865994Z"
}
```

```bash
curl -s -X POST -H "x-api-key: $FX_API_KEY" localhost:8080/v1/quotes/6ca3f952-…/redeem
```

Rates are serialized as strings so no JSON client turns them into lossy floats.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `PORT` | `8080` | HTTP port |
| `REDIS_URL` | `redis://127.0.0.1:6379` | Redis connection |
| `FX_API_KEYS` | *(empty)* | `mobile:<secret>,ledger:<secret>`; empty disables auth with a startup warning — local development only |
| `FX_SPREAD_BPS` | `50` | Spread in basis points (0.50%) |
| `FX_QUOTE_TTL_SECS` | `30` | Rate lock duration |
| `FX_MAX_QUOTE_USD` | `1000000` | Per-quote limit, USD equivalent of the sell side |
| `RUST_LOG` | `info,tower_http=debug` | Log filter |

Demo mid-market rates per USD (in [`src/pricing.rs`](src/pricing.rs)): USD 1, IDR 16250,
SGD 1.3420, JPY 151.80, EUR 0.9250.

## Running locally

Requirements: Rust 1.88+ (edition 2024, via [rustup](https://rustup.rs)), Docker.

```bash
docker compose up --build                        # Redis + the service on :8080
HTTP_HOST_PORT=18080 docker compose up --build   # if 8080 is taken
cargo test                                       # unit tests + HTTP integration tests (Testcontainers Redis)
cargo clippy --all-targets -- -D warnings
```

## Project layout

```
src/
  main.rs      Startup: config, tracing, Redis ConnectionManager, graceful shutdown
  lib.rs       Module tree (the binary and the integration tests share it)
  config.rs    Environment variables → typed Config
  pricing.rs   Pricer: rate math, rounding, limits (pure, unit tested)
  quote.rs     QuoteStore: per-client keys, SET EX, GETDEL, Lua for idempotency
  auth.rs      API key parsing + axum middleware (constant-time compare)
  http.rs      Router, handlers, body limit / timeout / trace layers
  error.rs     ApiError → status code + JSON body
tests/api.rs   End-to-end HTTP tests against a real Redis container
```

## Notes for Java / Spring developers

| Spring / Java | Here |
|---|---|
| `@RestController` + `@PostMapping` | `Router::new().route("/v1/quotes", post(create_quote))` |
| `@ControllerAdvice` | `impl IntoResponse for ApiError` + `From<…>` conversions so `?` maps errors |
| `OncePerRequestFilter` | `middleware::from_fn_with_state(keys, require_api_key)` |
| `BigDecimal` | `rust_decimal::Decimal` (`round_sf`, `RoundingStrategy::ToZero`) |
| Checked exceptions | `Result<T, E>` with typed `enum` errors |
| Spring bean injection | `AppState` (cheap to clone) passed via `State<AppState>` |
| Testcontainers (JUnit) | `testcontainers-modules` + `tower::ServiceExt::oneshot` (no port binding needed) |

## Roadmap

- Pull rates from a market data feed and refresh them on a schedule, with a staleness guard that refuses to quote on old rates.
- Expose the same contract over gRPC with `tonic`, sharing the `pricing` and `quote` modules.
- Per-customer-segment spreads and amount tiers.
- Prometheus metrics for quote/redeem rate and expiry ratio.

## License

MIT
