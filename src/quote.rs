use std::time::Duration;

use redis::{AsyncCommands, Script, aio::ConnectionManager};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::pricing::Price;

const CREATE_IDEMPOTENT: &str = r"
local existing = redis.call('GET', KEYS[1])
if existing then
  return existing
end
redis.call('SET', KEYS[2], ARGV[1], 'EX', ARGV[2])
redis.call('SET', KEYS[1], ARGV[1], 'EX', ARGV[2])
return ARGV[1]
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedQuote {
    pub quote_id: Uuid,
    #[serde(flatten)]
    pub price: Price,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("quote store unavailable: {0}")]
    Unavailable(#[from] redis::RedisError),
    #[error("corrupt quote payload: {0}")]
    Corrupt(#[from] serde_json::Error),
}

#[derive(Clone)]
pub struct QuoteStore {
    conn: ConnectionManager,
    ttl: Duration,
    create_script: Script,
}

impl QuoteStore {
    pub fn new(conn: ConnectionManager, ttl: Duration) -> Self {
        Self {
            conn,
            ttl,
            create_script: Script::new(CREATE_IDEMPOTENT),
        }
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    pub async fn lock(
        &self,
        client: &str,
        quote: &LockedQuote,
        request_id: Option<&str>,
    ) -> Result<LockedQuote, StoreError> {
        let payload = serde_json::to_string(quote)?;
        let quote_key = quote_key(client, quote.quote_id);
        let ttl_secs = self.ttl.as_secs().max(1);
        let mut conn = self.conn.clone();

        let Some(request_id) = request_id else {
            let () = conn.set_ex(quote_key, payload, ttl_secs).await?;
            return Ok(quote.clone());
        };

        let stored: String = self
            .create_script
            .key(request_key(client, request_id))
            .key(quote_key)
            .arg(payload)
            .arg(ttl_secs)
            .invoke_async(&mut conn)
            .await?;
        Ok(serde_json::from_str(&stored)?)
    }

    pub async fn redeem(
        &self,
        client: &str,
        quote_id: Uuid,
    ) -> Result<Option<LockedQuote>, StoreError> {
        let mut conn = self.conn.clone();
        let stored: Option<String> = conn.get_del(quote_key(client, quote_id)).await?;
        Ok(stored.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    pub async fn ping(&self) -> Result<(), StoreError> {
        let mut conn = self.conn.clone();
        let _: String = redis::cmd("PING").query_async(&mut conn).await?;
        Ok(())
    }
}

fn quote_key(client: &str, quote_id: Uuid) -> String {
    format!("fx:{{{client}}}:quote:{quote_id}")
}

fn request_key(client: &str, request_id: &str) -> String {
    format!("fx:{{{client}}}:req:{request_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_share_the_client_hash_slot() {
        let id = Uuid::nil();
        assert_eq!(
            quote_key("mobile", id),
            "fx:{mobile}:quote:00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(request_key("mobile", "r-1"), "fx:{mobile}:req:r-1");
    }
}
