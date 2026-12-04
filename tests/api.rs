use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use futures::future::join_all;
use fx_rate_service_rs::{
    auth::ApiKeys,
    http::{AppState, router},
    pricing::{Pricer, demo_currencies},
    quote::QuoteStore,
};
use http_body_util::BodyExt;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use testcontainers_modules::{
    redis::Redis,
    testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner},
};
use tower::ServiceExt;

const MOBILE: &str = "mobile-secret-0001";
const LEDGER: &str = "ledger-secret-0001";

struct TestApp {
    app: Router,
    _redis: ContainerAsync<Redis>,
}

async fn spawn(ttl: Duration) -> TestApp {
    let redis = Redis::default()
        .with_tag("7.4-alpine")
        .start()
        .await
        .expect("start redis");
    let port = redis.get_host_port_ipv4(6379).await.unwrap();
    let host = redis.get_host().await.unwrap();
    let conn = redis::Client::open(format!("redis://{host}:{port}"))
        .unwrap()
        .get_connection_manager()
        .await
        .unwrap();
    let state = AppState {
        pricer: Arc::new(Pricer::new(
            demo_currencies(),
            50,
            Decimal::new(1_000_000, 0),
        )),
        store: QuoteStore::new(conn, ttl),
    };
    let keys = ApiKeys::parse(&format!("mobile:{MOBILE},ledger:{LEDGER}")).unwrap();
    TestApp {
        app: router(state, Arc::new(keys)),
        _redis: redis,
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    key: Option<&str>,
    body: Option<String>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(key) = key {
        req = req.header("x-api-key", key);
    }
    let req = match body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(b)),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn create(app: &Router, key: &str, body: Value) -> (StatusCode, Value) {
    call(app, "POST", "/v1/quotes", Some(key), Some(body.to_string())).await
}

async fn redeem(app: &Router, key: &str, quote_id: &str) -> (StatusCode, Value) {
    let uri = format!("/v1/quotes/{quote_id}/redeem");
    call(app, "POST", &uri, Some(key), None).await
}

fn idr_to_usd() -> Value {
    json!({"sell_currency": "IDR", "buy_currency": "USD", "sell_amount_minor": 100_000_000})
}

#[tokio::test]
async fn quote_is_redeemed_exactly_once_at_the_locked_amount() {
    let t = spawn(Duration::from_secs(30)).await;

    let (status, quote) = create(&t.app, MOBILE, idr_to_usd()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(quote["buy_amount_minor"], 6123);
    assert_eq!(quote["customer_rate"], "0.00006123076923076923");
    let id = quote["quote_id"].as_str().unwrap();

    let (status, redeemed) = redeem(&t.app, MOBILE, id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(redeemed, quote);

    let (status, err) = redeem(&t.app, MOBILE, id).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err["error"], "not_found");
}

#[tokio::test]
async fn concurrent_redeems_have_exactly_one_winner() {
    let t = spawn(Duration::from_secs(30)).await;
    let (_, quote) = create(&t.app, MOBILE, idr_to_usd()).await;
    let id = quote["quote_id"].as_str().unwrap();

    let results = join_all((0..8).map(|_| redeem(&t.app, MOBILE, id))).await;
    let winners = results.iter().filter(|(s, _)| *s == StatusCode::OK).count();
    let losers = results
        .iter()
        .filter(|(s, _)| *s == StatusCode::NOT_FOUND)
        .count();
    assert_eq!((winners, losers), (1, 7));
}

#[tokio::test]
async fn retried_create_with_request_id_returns_the_same_quote() {
    let t = spawn(Duration::from_secs(30)).await;
    let mut body = idr_to_usd();
    body["request_id"] = json!("checkout-42");

    let results = join_all((0..8).map(|_| create(&t.app, MOBILE, body.clone()))).await;
    let ids: std::collections::HashSet<_> = results
        .iter()
        .map(|(_, q)| q["quote_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 1);
    let created = results
        .iter()
        .filter(|(s, _)| *s == StatusCode::CREATED)
        .count();
    assert_eq!(created, 1);

    let id = ids.into_iter().next().unwrap();
    assert_eq!(redeem(&t.app, MOBILE, &id).await.0, StatusCode::OK);
    let (status, replay) = create(&t.app, MOBILE, body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["quote_id"], id.as_str());
    assert_eq!(redeem(&t.app, MOBILE, &id).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reusing_request_id_with_other_parameters_is_rejected() {
    let t = spawn(Duration::from_secs(30)).await;
    let mut body = idr_to_usd();
    body["request_id"] = json!("checkout-43");
    assert_eq!(
        create(&t.app, MOBILE, body.clone()).await.0,
        StatusCode::CREATED
    );

    body["sell_amount_minor"] = json!(200_000_000);
    let (status, err) = create(&t.app, MOBILE, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], "invalid_argument");
}

#[tokio::test]
async fn another_client_can_neither_use_nor_burn_a_quote() {
    let t = spawn(Duration::from_secs(30)).await;
    let (_, quote) = create(&t.app, MOBILE, idr_to_usd()).await;
    let id = quote["quote_id"].as_str().unwrap();

    assert_eq!(redeem(&t.app, LEDGER, id).await.0, StatusCode::NOT_FOUND);
    assert_eq!(redeem(&t.app, MOBILE, id).await.0, StatusCode::OK);
}

#[tokio::test]
async fn expired_quote_cannot_be_redeemed() {
    let t = spawn(Duration::from_secs(1)).await;
    let (_, quote) = create(&t.app, MOBILE, idr_to_usd()).await;
    let id = quote["quote_id"].as_str().unwrap();

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(redeem(&t.app, MOBILE, id).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejects_unauthenticated_and_malformed_requests() {
    let t = spawn(Duration::from_secs(30)).await;

    let (status, _) = call(
        &t.app,
        "POST",
        "/v1/quotes",
        None,
        Some(idr_to_usd().to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = create(&t.app, "wrong-key-000000000", idr_to_usd()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, err) = call(
        &t.app,
        "POST",
        "/v1/quotes",
        Some(MOBILE),
        Some("{not json".into()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], "invalid_argument");

    let (status, _) = create(
        &t.app,
        MOBILE,
        json!({"sell_currency": "IDR", "buy_currency": "XXX", "sell_amount_minor": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = redeem(&t.app, MOBILE, "not-a-uuid").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let huge = format!(r#"{{"sell_currency":"{}"}}"#, "A".repeat(20_000));
    let (status, _) = call(&t.app, "POST", "/v1/quotes", Some(MOBILE), Some(huge)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn health_and_rates() {
    let t = spawn(Duration::from_secs(30)).await;

    let (status, body) = call(&t.app, "GET", "/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");

    let (status, body) = call(&t.app, "GET", "/v1/rates?base=IDR", Some(MOBILE), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mid_rates"]["USD"], "0.00006153846153846154");
    assert_eq!(body["indicative"], true);
}
