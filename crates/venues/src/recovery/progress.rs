//! Per-order fill facts in integer size steps. The live tracker retains them
//! between episodes, and the ledger stages a copy before publishing a batch.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FillProgress {
    executed: u64,
    reported: u64,
    total: Option<u64>,
}

impl FillProgress {
    /// Native trackers already deduplicate executions. Import their running
    /// total and apply the same terminal constraints as individual orders.
    pub(crate) fn outstanding(
        quantity: u64,
        executed: u64,
        terminal: u64,
    ) -> Result<u64, &'static str> {
        let mut progress = Self::default();
        if executed != 0 {
            progress.execute(quantity, executed)?;
        }
        progress.observe(quantity, terminal, true)?;
        Ok(terminal - executed)
    }

    pub(crate) fn executed(self) -> u64 {
        self.executed
    }

    pub(crate) fn reported(self) -> u64 {
        self.reported
    }

    pub(crate) fn total(self) -> Option<u64> {
        self.total
    }

    pub(crate) fn missing(self) -> bool {
        self.executed < self.reported
    }

    // A stale cumulative report can fall below a newer observation. A final
    // total is exact and must agree with all observations in either order.
    pub(crate) fn observe(
        &mut self,
        quantity: u64,
        cumulative: u64,
        terminal: bool,
    ) -> Result<(), &'static str> {
        let reported = self.reported.max(cumulative);
        let total = if terminal {
            Some(cumulative)
        } else {
            self.total
        };
        let limit = total.unwrap_or(quantity);
        if limit > quantity
            || reported > limit
            || self.executed > limit
            || self.total.is_some_and(|previous| previous != limit)
        {
            return Err("inconsistent terminal quantity");
        }
        self.reported = reported;
        self.total = total;
        Ok(())
    }

    // Definitive non-placement is a final total of zero. Apply the same
    // constraint whether the fill evidence arrives before or after rejection.
    pub(crate) fn reject(&mut self) -> Result<(), &'static str> {
        self.observe(0, 0, true)
    }

    pub(crate) fn execute(&mut self, quantity: u64, fill: u64) -> Result<(), &'static str> {
        if fill == 0 || fill > self.total.unwrap_or(quantity).saturating_sub(self.executed) {
            return Err("invalid fill quantity");
        }
        self.executed += fill;
        if self.executed == quantity {
            self.total = Some(quantity);
        }
        Ok(())
    }
}
