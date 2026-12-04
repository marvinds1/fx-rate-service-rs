use std::{env, str::FromStr, time::Duration};

use rust_decimal::Decimal;

use crate::auth::{ApiKeys, ApiKeysError};

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub redis_url: String,
    pub spread_bps: u32,
    pub quote_ttl: Duration,
    pub max_quote_usd: Decimal,
    pub api_keys: ApiKeys,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{name} has an invalid value '{value}'")]
    Invalid { name: &'static str, value: String },
    #[error("FX_API_KEYS: {0}")]
    ApiKeys(#[from] ApiKeysError),
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Ok(Self {
            port: var_or("PORT", 8080)?,
            redis_url: env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into()),
            spread_bps: var_or("FX_SPREAD_BPS", 50)?,
            quote_ttl: Duration::from_secs(var_or("FX_QUOTE_TTL_SECS", 30)?),
            max_quote_usd: var_or("FX_MAX_QUOTE_USD", Decimal::new(1_000_000, 0))?,
            api_keys: ApiKeys::parse(&env::var("FX_API_KEYS").unwrap_or_default())?,
        })
    }
}

fn var_or<T: FromStr>(name: &'static str, default: T) -> Result<T, ConfigError> {
    match env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|_| ConfigError::Invalid { name, value }),
        Err(_) => Ok(default),
    }
}
