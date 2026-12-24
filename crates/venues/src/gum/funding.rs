//! Funding settled on our position: each payment counts once, whether the
//! socket reported it or it settled while the worker was disconnected.

use super::VENUE;
use super::rest::Rest;
use super::wire::Funding;
use crate::solana::Pubkey;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use monte_core::InstrumentId;
use monte_execution::FundingPayment;
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::{sleep, timeout};

/// How far a machine's clock may be off the chain's.
const CLOCK_MARGIN_SECS: u64 = 10;

pub(super) struct FundingLog {
    instrument: InstrumentId,
    rest: Rest,
    account: Pubkey,
    /// The chain second this session began. Earlier payments are not ours.
    started: u64,
    /// How long after a payment to look for it over HTTP.
    lag: Duration,
    /// The transactions of the payments already reported.
    seen: HashSet<String>,
    missed: Option<Missed>,
}

/// A search for what a lost connection did not report.
struct Missed {
    since: u64,
    read: BoxFuture<'static, Vec<Funding>>,
}

impl FundingLog {
    pub(super) fn new(
        instrument: InstrumentId,
        rest: Rest,
        account: Pubkey,
        started: u64,
        lag: Duration,
    ) -> Self {
        Self {
            instrument,
            rest,
            account,
            started,
            lag,
            seen: HashSet::new(),
            missed: None,
        }
    }

    /// The payment to report for `row`, unless it was reported before.
    pub(super) fn settle(&mut self, row: Funding) -> Option<FundingPayment> {
        let payment = FundingPayment {
            instrument: self.instrument.clone(),
            quote: row.quote,
            timestamp: row.timestamp * 1_000_000_000,
        };
        self.seen.insert(row.signature).then_some(payment)
    }

    /// The connection was last known to work at the second `heard`: look up
    /// what has settled since then. [`Self::missed`] does the reading.
    pub(super) fn disconnected(&mut self, heard: u64) {
        let since = heard.saturating_sub(CLOCK_MARGIN_SECS).max(self.started);
        let since = self
            .missed
            .as_ref()
            .map_or(since, |missed| missed.since.min(since));
        let (rest, account, lag) = (self.rest.clone(), self.account, self.lag);
        let read = async move {
            loop {
                sleep(lag).await;
                match rest.funding(&account, since).await {
                    Ok(rows) => return rows,
                    Err(error) => eprintln!("{VENUE}: cannot read missed funding: {error}"),
                }
            }
        };
        self.missed = Some(Missed {
            since,
            read: read.boxed(),
        });
    }

    /// Wait for what the last disconnect missed, for as long as it takes. Never
    /// returns when nothing is missing.
    pub(super) async fn missed(&mut self) -> Vec<Funding> {
        let Some(missed) = &mut self.missed else {
            return std::future::pending().await;
        };
        let rows = missed.read.as_mut().await;
        self.missed = None;
        rows
    }

    /// The same when stopping, but only up to `limit`.
    pub(super) async fn last(&mut self, limit: Duration) -> Vec<Funding> {
        if self.missed.is_none() {
            return Vec::new();
        }
        timeout(limit, self.missed()).await.unwrap_or_else(|_| {
            eprintln!("{VENUE}: the results may lack funding settled while disconnected");
            Vec::new()
        })
    }
}
