//! The one account and market the worker trades, over HTTP: the orders it
//! rests, and canceling them all.

use super::Limits;
use crate::gum::VENUE;
use crate::gum::rest::{self, Rest};
use crate::gum::wire::Sender;
use crate::resting_at_startup::{RestingAtStartup, RestingOrders};
use monte_execution::ExecutionError;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::time::{Instant, sleep, sleep_until};

/// The one account and market this worker trades, over HTTP.
pub(super) struct AccountRest {
    pub(super) rest: Rest,
    pub(super) sender: Sender,
    pub(super) cooldown: Duration,
    /// Gum's rate limit refused a request, over HTTP or the socket. They share
    /// one quota, so neither sends another before then.
    pub(super) held_until: Mutex<Option<Instant>>,
}

impl AccountRest {
    pub(super) async fn open_orders(&self) -> Result<Vec<rest::OpenOrder>, String> {
        self.rest.open_orders(&self.sender.account).await
    }

    pub(super) fn hold(&self) {
        *self.held_until.lock().expect("lock") = Some(Instant::now() + self.cooldown);
    }

    pub(super) fn held_until(&self) -> Option<Instant> {
        let until = *self.held_until.lock().expect("lock");
        until.filter(|until| Instant::now() < *until)
    }

    pub(super) async fn cancel_all(&self) -> Result<(), String> {
        while let Some(until) = self.held_until() {
            sleep_until(until).await;
        }
        let sender = &self.sender;
        let result = self
            .rest
            .cancel_all(
                &sender.signer,
                &sender.account,
                sender.subaccount_id,
                &sender.symbol,
            )
            .await;
        if let Err(error) = &result
            && error.contains("HTTP 429")
        {
            self.hold();
        }
        result
    }

    /// Cancel everything each `period`, for as long as this runs.
    pub(super) async fn keep_canceling(&self, period: Duration) -> Infallible {
        loop {
            sleep(period).await;
            eprintln!("{VENUE}: recovery is taking long; canceling every resting order");
            if let Err(error) = self.cancel_all().await {
                eprintln!("{VENUE}: cannot cancel during recovery: {error}");
            }
        }
    }
}

pub(super) struct StartupResting<'a> {
    pub(super) runtime: &'a Runtime,
    pub(super) account: &'a AccountRest,
}

impl RestingAtStartup for StartupResting<'_> {
    type Order = String;

    fn resting_orders(&mut self) -> Result<RestingOrders<String>, ExecutionError> {
        let rows = self
            .runtime
            .block_on(self.account.open_orders())
            .map_err(ExecutionError::new)?;
        // A cancel-all of the cross account leaves an isolated order resting.
        let (own, other): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|row| row.symbol == self.account.sender.symbol && !row.isolated);
        let other: Vec<String> = other
            .iter()
            .map(|row| {
                let margin = if row.isolated { " (isolated)" } else { "" };
                format!("{} order {}{margin}", row.symbol, row.order_id)
            })
            .collect();
        let refusal = (!other.is_empty()).then(|| {
            ExecutionError::new(format!(
                "the Gum account rests orders this strategy does not manage: {}",
                other.join(", ")
            ))
        });
        let own = own.into_iter().map(|row| row.order_id).collect();
        Ok(RestingOrders::with_other_market(own, refusal))
    }

    fn cancel(&mut self, _orders: &[String]) -> Result<(), ExecutionError> {
        let canceled = self.runtime.block_on(async {
            match self.account.cancel_all().await {
                // An earlier run can have used up the wallet's quota. The
                // second attempt waits until Gum takes requests again.
                Err(_) if self.account.held_until().is_some() => self.account.cancel_all().await,
                canceled => canceled,
            }
        });
        canceled.map_err(ExecutionError::new)
    }
}

/// Cancel every order in the market until none rests, and none that was sent
/// can still land, which is so from `landed` on.
pub(super) async fn sweep(
    account: Arc<AccountRest>,
    landed: Option<Instant>,
    limits: Limits,
) -> Result<(), String> {
    let poll = limits.recovery.poll;
    let begun = Instant::now();
    let deadline = landed.map_or(begun, |landed| landed.max(begun)) + limits.sweep;
    loop {
        let swept = async {
            account.cancel_all().await?;
            sleep(poll).await;
            let rows = account.open_orders().await?;
            let symbol = &account.sender.symbol;
            match rows.iter().filter(|row| row.symbol == *symbol).count() {
                0 => Ok(()),
                count => Err(format!("{count} orders still rest")),
            }
        }
        .await;
        let now = Instant::now();
        match swept {
            Ok(()) if landed.is_none_or(|landed| now >= landed) => return Ok(()),
            Err(error) if now >= deadline => return Err(error),
            Err(error) => eprintln!("{VENUE}: closing sweep: {error}"),
            Ok(()) => {}
        }
        sleep(poll).await;
    }
}
