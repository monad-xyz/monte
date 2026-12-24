//! Compact final evidence retained under the adapter's existing ID retention
//! policy. Only exchange timestamps can establish ordering across connections.
use super::LiveOrder;
use crate::worker::Stamp;
use monte_execution::ExecutionError;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ClosedOrder {
    total: u64,
    at: Option<Stamp>,
    rejected: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Late {
    Duplicate,
    Stale,
    Verify,
}

impl LiveOrder {
    pub(crate) fn closure(&self) -> ClosedOrder {
        debug_assert!(self.complete() || self.ending() || self.queued());
        ClosedOrder {
            total: self.order.fills.total().unwrap_or(0),
            at: self.ending,
            rejected: self.rejected() || self.queued(),
        }
    }
}

impl ClosedOrder {
    pub(crate) fn classify(
        &self,
        active: bool,
        cumulative: u64,
        at: Stamp,
    ) -> Result<Late, ExecutionError> {
        if self.rejected && (active || cumulative > 0) {
            return Err(ExecutionError::new(
                "live or filled report for locally rejected order",
            ));
        }
        if cumulative > self.total || (!active && cumulative != self.total) {
            return Err(ExecutionError::new("inconsistent terminal quantity"));
        }
        if !active {
            return Ok(Late::Duplicate);
        }
        if let (Stamp::Venue(update), Some(Stamp::Venue(end))) = (at, self.at)
            && update < end
        {
            return Ok(Late::Stale);
        }
        Ok(Late::Verify)
    }

    /// A worker without a targeted read for closed orders must stop if it
    /// cannot establish that an active update predates closure.
    pub(crate) fn check(
        &self,
        active: bool,
        cumulative: u64,
        at: Stamp,
    ) -> Result<(), ExecutionError> {
        match self.classify(active, cumulative, at)? {
            Late::Duplicate | Late::Stale => Ok(()),
            Late::Verify => Err(ExecutionError::new(
                "active report for already-closed order",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_older_exchange_time_can_discharge_a_late_active_report() {
        let closed = ClosedOrder {
            total: 2,
            at: Some(Stamp::Venue(20)),
            rejected: false,
        };
        assert_eq!(
            closed.classify(true, 1, Stamp::Venue(10)).unwrap(),
            Late::Stale
        );
        for at in [Stamp::Local(1), Stamp::Venue(20), Stamp::Venue(21)] {
            assert_eq!(closed.classify(true, 1, at).unwrap(), Late::Verify);
            assert_eq!(closed.classify(false, 2, at).unwrap(), Late::Duplicate);
        }
        assert!(closed.classify(true, 3, Stamp::Venue(1)).is_err());
        assert!(closed.classify(false, 1, Stamp::Venue(1)).is_err());
    }
}
