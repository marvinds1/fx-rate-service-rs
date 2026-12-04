use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use subtle::ConstantTimeEq;

use crate::error::ApiError;

pub const API_KEY_HEADER: &str = "x-api-key";
pub const ANONYMOUS_CLIENT: &str = "anonymous";
const MIN_SECRET_LEN: usize = 16;
const MAX_CLIENT_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientId(pub String);

#[derive(Debug, Clone, Default)]
pub struct ApiKeys {
    entries: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApiKeysError {
    #[error("FX_API_KEYS entry must look like client-id:secret")]
    Malformed,
    #[error("client id must be 1-{MAX_CLIENT_LEN} chars of a-z, 0-9 or '-'")]
    InvalidClient,
    #[error("secret for client '{0}' must be at least {MIN_SECRET_LEN} characters")]
    ShortSecret(String),
}

impl ApiKeys {
    pub fn parse(spec: &str) -> Result<Self, ApiKeysError> {
        let mut entries = Vec::new();
        for pair in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (client, secret) = pair.split_once(':').ok_or(ApiKeysError::Malformed)?;
            if !is_valid_client(client) {
                return Err(ApiKeysError::InvalidClient);
            }
            if secret.len() < MIN_SECRET_LEN {
                return Err(ApiKeysError::ShortSecret(client.to_owned()));
            }
            entries.push((client.to_owned(), secret.as_bytes().to_vec()));
        }
        Ok(Self { entries })
    }

    pub fn is_enabled(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn client_for(&self, presented: &[u8]) -> Option<&str> {
        let mut found = None;
        for (client, secret) in &self.entries {
            if bool::from(secret.as_slice().ct_eq(presented)) {
                found = Some(client.as_str());
            }
        }
        found
    }
}

fn is_valid_client(client: &str) -> bool {
    !client.is_empty()
        && client.len() <= MAX_CLIENT_LEN
        && client
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub async fn require_api_key(
    State(keys): State<std::sync::Arc<ApiKeys>>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let client = if keys.is_enabled() {
        let presented = request
            .headers()
            .get(API_KEY_HEADER)
            .map(|v| v.as_bytes())
            .unwrap_or_default();
        keys.client_for(presented)
            .ok_or(ApiError::Unauthenticated)?
            .to_owned()
    } else {
        ANONYMOUS_CLIENT.to_owned()
    };
    request.extensions_mut().insert(ClientId(client));
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_keys_per_client_for_rotation() {
        let keys = ApiKeys::parse(
            "mobile:aaaaaaaaaaaaaaaa, mobile:bbbbbbbbbbbbbbbb,ledger:cccccccccccccccc",
        )
        .unwrap();
        assert_eq!(keys.client_for(b"aaaaaaaaaaaaaaaa"), Some("mobile"));
        assert_eq!(keys.client_for(b"bbbbbbbbbbbbbbbb"), Some("mobile"));
        assert_eq!(keys.client_for(b"cccccccccccccccc"), Some("ledger"));
        assert_eq!(keys.client_for(b"wrong"), None);
        assert_eq!(keys.client_for(b""), None);
    }

    #[test]
    fn empty_spec_disables_auth() {
        assert!(!ApiKeys::parse("").unwrap().is_enabled());
    }

    #[test]
    fn rejects_weak_or_malformed_entries() {
        assert_eq!(
            ApiKeys::parse("mobile:short").unwrap_err(),
            ApiKeysError::ShortSecret("mobile".into())
        );
        assert_eq!(
            ApiKeys::parse("no-separator").unwrap_err(),
            ApiKeysError::Malformed
        );
        assert_eq!(
            ApiKeys::parse("Mobile{x}:aaaaaaaaaaaaaaaa").unwrap_err(),
            ApiKeysError::InvalidClient
        );
    }
}
