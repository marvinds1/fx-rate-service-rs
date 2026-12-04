use std::collections::BTreeMap;

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

const RATE_SIGNIFICANT_DIGITS: u32 = 16;
const BPS_PER_UNIT: u32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Currency {
    pub per_usd: Decimal,
    pub minor_digits: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PricingError {
    #[error("unsupported currency: {0}")]
    UnsupportedCurrency(String),
    #[error("sell and buy currency must differ")]
    SameCurrency,
    #[error("sell_amount_minor must be positive")]
    NonPositiveAmount,
    #[error("amount exceeds the per-quote limit of {0} USD equivalent")]
    OverLimit(Decimal),
    #[error("amount is too small to buy one minor unit of {0}")]
    TooSmall(String),
    #[error("amount is too large to price")]
    Overflow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Price {
    pub sell_currency: String,
    pub buy_currency: String,
    pub sell_amount_minor: i64,
    pub buy_amount_minor: i64,
    pub mid_rate: Decimal,
    pub customer_rate: Decimal,
    pub spread_bps: u32,
}

#[derive(Debug, Clone)]
pub struct Pricer {
    currencies: BTreeMap<String, Currency>,
    spread_bps: u32,
    max_quote_usd: Decimal,
}

impl Pricer {
    pub fn new(
        currencies: BTreeMap<String, Currency>,
        spread_bps: u32,
        max_quote_usd: Decimal,
    ) -> Self {
        assert!(spread_bps < BPS_PER_UNIT, "spread must be below 100%");
        assert!(
            currencies.values().all(|c| c.per_usd > Decimal::ZERO),
            "rates must be positive"
        );
        Self {
            currencies,
            spread_bps,
            max_quote_usd,
        }
    }

    pub fn spread_bps(&self) -> u32 {
        self.spread_bps
    }

    pub fn price(
        &self,
        sell: &str,
        buy: &str,
        sell_amount_minor: i64,
    ) -> Result<Price, PricingError> {
        let sell_ccy = self.currency(sell)?;
        let buy_ccy = self.currency(buy)?;
        if sell == buy {
            return Err(PricingError::SameCurrency);
        }
        if sell_amount_minor <= 0 {
            return Err(PricingError::NonPositiveAmount);
        }

        let sell_major = Decimal::new(sell_amount_minor, sell_ccy.minor_digits);
        let usd_equivalent = sell_major / sell_ccy.per_usd;
        if usd_equivalent > self.max_quote_usd {
            return Err(PricingError::OverLimit(self.max_quote_usd));
        }

        let mid_rate = (buy_ccy.per_usd / sell_ccy.per_usd).round_sf(RATE_SIGNIFICANT_DIGITS);
        let mid_rate = mid_rate.ok_or(PricingError::Overflow)?.normalize();
        let keep = Decimal::ONE - Decimal::new(i64::from(self.spread_bps), 4);
        let customer_rate = (mid_rate * keep)
            .round_sf(RATE_SIGNIFICANT_DIGITS)
            .ok_or(PricingError::Overflow)?
            .normalize();

        let buy_major = sell_major
            .checked_mul(customer_rate)
            .ok_or(PricingError::Overflow)?;
        let buy_minor = buy_major
            .round_dp_with_strategy(buy_ccy.minor_digits, RoundingStrategy::ToZero)
            .checked_mul(Decimal::from(10_i64.pow(buy_ccy.minor_digits)))
            .ok_or(PricingError::Overflow)?;
        let buy_amount_minor = i64::try_from(buy_minor).map_err(|_| PricingError::Overflow)?;
        if buy_amount_minor == 0 {
            return Err(PricingError::TooSmall(buy.to_owned()));
        }

        Ok(Price {
            sell_currency: sell.to_owned(),
            buy_currency: buy.to_owned(),
            sell_amount_minor,
            buy_amount_minor,
            mid_rate,
            customer_rate,
            spread_bps: self.spread_bps,
        })
    }

    pub fn mid_rates(&self, base: &str) -> Result<BTreeMap<String, Decimal>, PricingError> {
        let base_ccy = self.currency(base)?;
        Ok(self
            .currencies
            .iter()
            .filter(|(code, _)| code.as_str() != base)
            .filter_map(|(code, c)| {
                (c.per_usd / base_ccy.per_usd)
                    .round_sf(RATE_SIGNIFICANT_DIGITS)
                    .map(|r| (code.clone(), r.normalize()))
            })
            .collect())
    }

    fn currency(&self, code: &str) -> Result<Currency, PricingError> {
        self.currencies
            .get(code)
            .copied()
            .ok_or_else(|| PricingError::UnsupportedCurrency(code.to_owned()))
    }
}

pub fn demo_currencies() -> BTreeMap<String, Currency> {
    [
        ("USD", Decimal::ONE, 2),
        ("IDR", Decimal::new(16250, 0), 2),
        ("SGD", Decimal::new(13420, 4), 2),
        ("JPY", Decimal::new(15180, 2), 0),
        ("EUR", Decimal::new(9250, 4), 2),
    ]
    .into_iter()
    .map(|(code, per_usd, minor_digits)| {
        (
            code.to_owned(),
            Currency {
                per_usd,
                minor_digits,
            },
        )
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn pricer() -> Pricer {
        Pricer::new(demo_currencies(), 50, Decimal::new(1_000_000, 0))
    }

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn idr_to_usd_applies_spread_and_rounds_down() {
        let p = pricer().price("IDR", "USD", 100_000_000).unwrap();
        assert_eq!(p.mid_rate, dec("0.00006153846153846154"));
        assert_eq!(p.customer_rate, dec("0.00006123076923076923"));
        assert_eq!(p.buy_amount_minor, 6123);
        assert_eq!(p.spread_bps, 50);
    }

    #[test]
    fn cross_rate_goes_through_usd() {
        let p = pricer().price("IDR", "SGD", 100_000_000).unwrap();
        assert_eq!(p.mid_rate, dec("0.00008258461538461538"));
        assert_eq!(p.buy_amount_minor, 8217);
    }

    #[test]
    fn zero_decimal_currency_uses_whole_units() {
        let p = pricer().price("USD", "JPY", 10_000).unwrap();
        assert_eq!(p.buy_amount_minor, 15104);
    }

    #[test]
    fn never_rounds_up() {
        let p = pricer().price("USD", "IDR", 1).unwrap();
        assert_eq!(p.buy_amount_minor, 16168);
    }

    #[test]
    fn rejects_invalid_requests() {
        let pricer = pricer();
        assert_eq!(
            pricer.price("IDR", "IDR", 1),
            Err(PricingError::SameCurrency)
        );
        assert_eq!(
            pricer.price("XXX", "USD", 1),
            Err(PricingError::UnsupportedCurrency("XXX".into()))
        );
        assert_eq!(
            pricer.price("USD", "IDR", 0),
            Err(PricingError::NonPositiveAmount)
        );
        assert_eq!(
            pricer.price("IDR", "USD", 1),
            Err(PricingError::TooSmall("USD".into()))
        );
    }

    #[test]
    fn enforces_usd_equivalent_limit() {
        let pricer = pricer();
        assert!(pricer.price("USD", "IDR", 100_000_000).is_ok());
        assert!(matches!(
            pricer.price("USD", "IDR", 100_000_001),
            Err(PricingError::OverLimit(_))
        ));
        assert!(matches!(
            pricer.price("JPY", "USD", i64::MAX),
            Err(PricingError::OverLimit(_))
        ));
    }

    #[test]
    fn lists_mid_rates_against_base() {
        let rates = pricer().mid_rates("USD").unwrap();
        assert_eq!(rates["IDR"], dec("16250"));
        assert!(!rates.contains_key("USD"));
    }
}
