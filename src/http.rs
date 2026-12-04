use std::{collections::BTreeMap, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tower_http::{limit::RequestBodyLimitLayer, timeout::TimeoutLayer, trace::TraceLayer};
use uuid::Uuid;

use crate::{
    auth::{self, ApiKeys, ClientId},
    error::ApiError,
    pricing::Pricer,
    quote::{LockedQuote, QuoteStore},
};

const MAX_BODY_BYTES: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_ID_LEN: usize = 64;

#[derive(Clone)]
pub struct AppState {
    pub pricer: Arc<Pricer>,
    pub store: QuoteStore,
}

pub fn router(state: AppState, keys: Arc<ApiKeys>) -> Router {
    let api = Router::new()
        .route("/v1/quotes", post(create_quote))
        .route("/v1/quotes/{quote_id}/redeem", post(redeem_quote))
        .route("/v1/rates", get(list_rates))
        .route_layer(middleware::from_fn_with_state(keys, auth::require_api_key));

    Router::new()
        .merge(api)
        .route("/health", get(health))
        .with_state(state)
        .layer(RequestBodyLimitLayer::new(MAX_BODY_BYTES))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::SERVICE_UNAVAILABLE,
            REQUEST_TIMEOUT,
        ))
        .layer(TraceLayer::new_for_http())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateQuoteRequest {
    sell_currency: String,
    buy_currency: String,
    sell_amount_minor: i64,
    request_id: Option<String>,
}

async fn create_quote(
    State(state): State<AppState>,
    Extension(ClientId(client)): Extension<ClientId>,
    body: Result<Json<CreateQuoteRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<LockedQuote>), ApiError> {
    let Json(req) = body.map_err(ApiError::from)?;
    if let Some(id) = &req.request_id
        && !is_valid_request_id(id)
    {
        return Err(ApiError::InvalidArgument(format!(
            "request_id must be 1-{MAX_REQUEST_ID_LEN} chars of A-Z, a-z, 0-9, '-', '_', '.' or ':'"
        )));
    }

    let price = state
        .pricer
        .price(&req.sell_currency, &req.buy_currency, req.sell_amount_minor)?;
    let candidate = LockedQuote {
        quote_id: Uuid::new_v4(),
        price,
        expires_at: OffsetDateTime::now_utc() + state.store.ttl(),
    };
    let stored = state
        .store
        .lock(&client, &candidate, req.request_id.as_deref())
        .await?;

    let p = &stored.price;
    if p.sell_currency != req.sell_currency
        || p.buy_currency != req.buy_currency
        || p.sell_amount_minor != req.sell_amount_minor
    {
        return Err(ApiError::InvalidArgument(
            "request_id was already used with different parameters".into(),
        ));
    }
    let status = if stored.quote_id == candidate.quote_id {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(stored)))
}

async fn redeem_quote(
    State(state): State<AppState>,
    Extension(ClientId(client)): Extension<ClientId>,
    Path(quote_id): Path<String>,
) -> Result<Json<LockedQuote>, ApiError> {
    let quote_id = Uuid::parse_str(&quote_id)
        .map_err(|_| ApiError::InvalidArgument("quote_id must be a UUID".into()))?;
    state
        .store
        .redeem(&client, quote_id)
        .await?
        .map(Json)
        .ok_or(ApiError::QuoteNotFound)
}

#[derive(Debug, Deserialize)]
struct RatesQuery {
    base: Option<String>,
}

#[derive(Debug, Serialize)]
struct RatesResponse {
    base: String,
    indicative: bool,
    mid_rates: BTreeMap<String, Decimal>,
}

async fn list_rates(
    State(state): State<AppState>,
    Query(query): Query<RatesQuery>,
) -> Result<Json<RatesResponse>, ApiError> {
    let base = query.base.unwrap_or_else(|| "USD".into());
    let mid_rates = state.pricer.mid_rates(&base)?;
    Ok(Json(RatesResponse {
        base,
        indicative: true,
        mid_rates,
    }))
}

async fn health(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    state.store.ping().await?;
    Ok(Json(serde_json::json!({ "status": "ok" })))
}

fn is_valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_REQUEST_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_id_must_be_short_and_key_safe() {
        assert!(is_valid_request_id("checkout-42"));
        assert!(is_valid_request_id("order:2026.12_05"));
        assert!(!is_valid_request_id(""));
        assert!(!is_valid_request_id("has space"));
        assert!(!is_valid_request_id("brace}{"));
        assert!(!is_valid_request_id(&"x".repeat(65)));
    }
}
