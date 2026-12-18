use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::{StatusCode, header::HeaderMap};
use time::{OffsetDateTime, format_description::well_known::Rfc2822};
use tokio::time::Instant;

use super::{DiscoveryError, RATE_LIMIT};

const DAILY_CREDITS: u32 = 1_000;
const DAILY_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
const QUOTA_PAUSE: Duration = Duration::from_secs(60);
pub(super) const FILTER_COST: u32 = 1;
pub(super) const SEARCH_COST: u32 = 10;

#[derive(Clone, Copy, Debug)]
pub struct OpenAlexQuota {
    pub remaining: u32,
    pub limit: u32,
    pub estimated: bool,
    /// Last charge reported by the provider, when available.
    pub cost: Option<u32>,
    pub reset_in: Duration,
    pub retry_in: Option<Duration>,
}

#[derive(Clone, Default)]
pub(super) struct Quota(Arc<Mutex<Budget>>);

struct Budget {
    remaining: u32,
    limit: u32,
    estimated: bool,
    cost: Option<u32>,
    reset: Instant,
    retry: Option<Instant>,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            remaining: DAILY_CREDITS,
            limit: DAILY_CREDITS,
            estimated: true,
            cost: None,
            reset: Instant::now() + DAILY_WINDOW,
            retry: None,
        }
    }
}

impl Budget {
    fn refresh(&mut self, now: Instant) {
        if now >= self.reset {
            self.remaining = self.limit;
            self.estimated = true;
            self.cost = None;
            self.reset = now + DAILY_WINDOW;
        }

        self.retry = self.retry.filter(|deadline| *deadline > now);
    }
}

impl Quota {
    pub(super) fn snapshot(&self) -> OpenAlexQuota {
        let mut budget = self.0.lock().unwrap();
        let now = Instant::now();
        budget.refresh(now);

        let mut retry = budget.retry;
        if budget.remaining == 0 {
            retry = retry.max(Some(budget.reset));
        }

        OpenAlexQuota {
            remaining: budget.remaining,
            limit: budget.limit,
            estimated: budget.estimated,
            cost: budget.cost,
            reset_in: budget.reset - now,
            retry_in: retry.map(|deadline| deadline - now),
        }
    }

    // Reserve before sending. A cancelled request may already have been charged.
    pub(super) fn reserve(&self, cost: u32) -> Result<(), DiscoveryError> {
        let mut budget = self.0.lock().unwrap();
        budget.refresh(Instant::now());
        if budget.retry.is_some() || budget.remaining < cost {
            return Err(RATE_LIMIT.into());
        }

        budget.remaining -= cost;
        budget.cost = None;
        budget.estimated = true;
        Ok(())
    }

    pub(super) fn observe(&self, status: StatusCode, headers: &HeaderMap, reserved: u32) {
        let number = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u32>().ok();
        let now = Instant::now();
        let mut budget = self.0.lock().unwrap();

        if let Some(limit) = number("x-ratelimit-limit") {
            budget.limit = limit;
        }

        let cost = number("x-ratelimit-credits-used").or_else(|| number("x-ratelimit-cost"));
        if let Some(remaining) = number("x-ratelimit-remaining") {
            budget.remaining = remaining;
            budget.estimated = false;
        } else if let Some(actual) = cost {
            budget.remaining = budget
                .remaining
                .saturating_add(reserved)
                .saturating_sub(actual);
        }

        budget.cost = cost;

        if let Some(seconds) = number("x-ratelimit-reset") {
            budget.reset = now + Duration::from_secs(seconds.into());
        }

        if status == StatusCode::TOO_MANY_REQUESTS
            || !status.is_success() && headers.contains_key("retry-after")
        {
            let delay = retry_after(headers).unwrap_or(QUOTA_PAUSE);
            budget.retry = now.checked_add(delay).or(Some(now + QUOTA_PAUSE));
        }
    }
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?;
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }

    let date = OffsetDateTime::parse(value, &Rfc2822).ok()?;
    (date - OffsetDateTime::now_utc()).try_into().ok()
}

impl Default for OpenAlexQuota {
    fn default() -> Self {
        Quota::default().snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_reconcile_with_the_network_balance_and_actual_cost() {
        let quota = Quota::default();
        let browse = quota.clone();
        browse.reserve(SEARCH_COST).unwrap();
        let pending = quota.snapshot();
        assert!(pending.estimated);
        assert_eq!(pending.remaining, DAILY_CREDITS - SEARCH_COST);

        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-limit", "1000".parse().unwrap());
        headers.insert("x-ratelimit-remaining", "6".parse().unwrap());
        headers.insert("x-ratelimit-credits-used", "9".parse().unwrap());
        headers.insert("x-ratelimit-reset", "160".parse().unwrap());
        browse.observe(StatusCode::OK, &headers, SEARCH_COST);

        let actual = quota.snapshot();
        assert!(!actual.estimated);
        assert_eq!(actual.remaining, 6);
        assert_eq!(actual.cost, Some(9));
        assert!(actual.reset_in <= Duration::from_secs(160));
        assert!(browse.reserve(SEARCH_COST).is_err());

        quota.reserve(FILTER_COST).unwrap();
        let mut partial = HeaderMap::new();
        partial.insert("x-ratelimit-credits-used", "2".parse().unwrap());
        quota.observe(StatusCode::OK, &partial, FILTER_COST);
        assert!(browse.snapshot().estimated);
        assert_eq!(browse.snapshot().remaining, 4);
    }

    #[test]
    fn a_daily_reset_does_not_discard_an_independent_retry_deadline() {
        let quota = Quota::default();
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "90".parse().unwrap());
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        headers.insert("x-ratelimit-reset", "300".parse().unwrap());
        quota.observe(StatusCode::TOO_MANY_REQUESTS, &headers, FILTER_COST);
        assert!(quota.snapshot().retry_in.unwrap() > Duration::from_secs(90));
        assert!(quota.reserve(FILTER_COST).is_err());

        quota.0.lock().unwrap().reset = Instant::now();
        let reset = quota.snapshot();
        assert_eq!(reset.remaining, DAILY_CREDITS);
        assert!(reset.estimated);
        assert!(reset.retry_in.unwrap() <= Duration::from_secs(90));
        assert!(quota.reserve(FILTER_COST).is_err());

        quota.0.lock().unwrap().retry = Some(Instant::now());
        quota.reserve(SEARCH_COST).unwrap();
    }

    #[test]
    fn retry_after_supports_http_dates_and_short_delays() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "retry-after",
            "Wed, 21 Oct 2099 07:28:00 GMT".parse().unwrap(),
        );
        assert!(retry_after(&headers).unwrap() > DAILY_WINDOW);

        headers.insert("retry-after", "2".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(2)));
    }
}
