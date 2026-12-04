use std::{net::SocketAddr, sync::Arc, time::Duration};

use fx_rate_service_rs::{
    config::Config,
    http::{AppState, router},
    pricing::{Pricer, demo_currencies},
    quote::QuoteStore,
};
use redis::aio::ConnectionManagerConfig;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,tower_http=debug")),
        )
        .json()
        .init();

    let config = Config::from_env()?;
    if !config.api_keys.is_enabled() {
        tracing::warn!("FX_API_KEYS is empty: authentication is disabled (local development only)");
    }

    let redis_config = ConnectionManagerConfig::new()
        .set_connection_timeout(Some(Duration::from_secs(1)))
        .set_response_timeout(Some(Duration::from_millis(500)));
    let conn = redis::Client::open(config.redis_url.as_str())?
        .get_connection_manager_with_config(redis_config)
        .await?;

    let state = AppState {
        pricer: Arc::new(Pricer::new(
            demo_currencies(),
            config.spread_bps,
            config.max_quote_usd,
        )),
        store: QuoteStore::new(conn, config.quote_ttl),
    };
    let app = router(state, Arc::new(config.api_keys));

    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "fx-rate-service-rs listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}
