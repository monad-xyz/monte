//! Retrying a request a full node throttled.
//!
//! A public full node answers HTTP 429 once a client has too many requests in
//! flight, and the same request succeeds moments later. Only such transient
//! failures ([`FeedError::is_transient`]) are retried: any other error is
//! returned at once, since asking again would fail the same way.
use crate::sui::chain::FeedError;
use std::time::Duration;

/// Exponential backoff: wait `initial`, then twice as long each time up to
/// `max`, for at most `attempts` tries of the request in all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub initial: Duration,
    pub max: Duration,
    pub attempts: u32,
}

impl Default for Backoff {
    /// 250 ms doubling to 8 s over eight attempts: just under 24 s of
    /// waiting before the error is returned.
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(250),
            max: Duration::from_secs(8),
            attempts: 8,
        }
    }
}

impl Backoff {
    /// The wait after each failed attempt but the last, in order.
    pub fn delays(&self) -> impl Iterator<Item = Duration> + use<> {
        let (initial, max) = (self.initial, self.max);
        (0..self.attempts.saturating_sub(1))
            .map(move |failed| initial.saturating_mul(1 << failed.min(30)).min(max))
    }
}

/// Run `request`, again after each of `backoff`'s delays while `is_transient`
/// returns `true` for the error. `on_retry` hears of every failure that is
/// retried, with the wait before the next attempt.
pub async fn retry_with<T, E, F, Fut>(
    backoff: Backoff,
    mut request: F,
    mut is_transient: impl FnMut(&E) -> bool,
    mut on_retry: impl FnMut(&E, Duration),
) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    for delay in backoff.delays() {
        match request().await {
            Err(error) if is_transient(&error) => {
                on_retry(&error, delay);
                tokio::time::sleep(delay).await;
            }
            result => return result,
        }
    }
    request().await
}

/// Run `request`, again after each of `backoff`'s delays while it fails with
/// a transient error. `on_retry` hears of every failure that is retried, with
/// the wait before the next attempt.
pub async fn retry<T, F, Fut>(
    backoff: Backoff,
    request: F,
    on_retry: impl FnMut(&FeedError, Duration),
) -> Result<T, FeedError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, FeedError>>,
{
    retry_with(backoff, request, FeedError::is_transient, on_retry).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tonic::Status;

    fn quick(attempts: u32) -> Backoff {
        Backoff {
            initial: Duration::from_millis(1),
            max: Duration::from_millis(4),
            attempts,
        }
    }

    #[test]
    fn delays_double_up_to_the_cap() {
        let delays: Vec<_> = Backoff::default().delays().collect();
        let expected: Vec<_> = [250, 500, 1_000, 2_000, 4_000, 8_000, 8_000]
            .map(Duration::from_millis)
            .to_vec();
        assert_eq!(delays, expected);
        assert_eq!(quick(1).delays().count(), 0, "one attempt never waits");
        assert_eq!(quick(0).delays().count(), 0);
    }

    #[test]
    fn only_throttling_and_unreachable_nodes_are_transient() {
        for status in [
            Status::unavailable("HTTP 429"),
            Status::resource_exhausted("slow down"),
        ] {
            assert!(FeedError::Rpc(status).is_transient());
        }
        for error in [
            FeedError::Rpc(Status::not_found("pruned")),
            FeedError::Rpc(Status::invalid_argument("bad mask")),
            FeedError::NotYetAvailable,
            FeedError::Missing("digest"),
        ] {
            assert!(!error.is_transient(), "{error}");
        }
    }

    #[tokio::test]
    async fn a_throttled_request_is_retried_until_it_succeeds() {
        let calls = Cell::new(0);
        let waits = Cell::new(Duration::ZERO);
        let answer = retry(
            quick(5),
            || {
                calls.set(calls.get() + 1);
                let throttled = calls.get() <= 2;
                async move {
                    match throttled {
                        true => Err(FeedError::Rpc(Status::unavailable("HTTP 429"))),
                        false => Ok(7),
                    }
                }
            },
            |_, delay| waits.set(waits.get() + delay),
        )
        .await;
        assert_eq!(answer.unwrap(), 7);
        assert_eq!(calls.get(), 3);
        assert_eq!(waits.get(), Duration::from_millis(1 + 2));
    }

    #[tokio::test]
    async fn retries_stop_after_the_last_attempt() {
        let calls = Cell::new(0);
        let answer: Result<(), _> = retry(
            quick(3),
            || {
                calls.set(calls.get() + 1);
                async { Err(FeedError::Rpc(Status::resource_exhausted("slow down"))) }
            },
            |_, _| {},
        )
        .await;
        assert!(answer.unwrap_err().is_transient());
        assert_eq!(calls.get(), 3);
    }

    #[tokio::test]
    async fn an_error_that_would_repeat_is_returned_at_once() {
        let calls = Cell::new(0);
        let answer: Result<(), _> = retry(
            quick(5),
            || {
                calls.set(calls.get() + 1);
                async { Err(FeedError::Rpc(Status::not_found("pruned"))) }
            },
            |_, _| panic!("a permanent error is not retried"),
        )
        .await;
        assert!(
            matches!(answer, Err(FeedError::Rpc(status)) if status.code() == tonic::Code::NotFound)
        );
        assert_eq!(calls.get(), 1);
    }
}
