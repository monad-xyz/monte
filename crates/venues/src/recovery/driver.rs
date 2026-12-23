//! Synchronous request driver for live recovery episodes.
//! The worker owns I/O, a hard deadline for hung requests, and fatal cleanup.
use super::*;
use monte_execution::ExecutionError;
use tokio::time::Instant;

pub(crate) struct RecoveryDriver {
    pub(crate) manager: RecoveryManager,
    venue: &'static str,
    start: Instant,
    token: u64,
    pub(crate) step: Option<Step>,
}

pub(crate) fn units(value: f64, step: f64) -> Result<i128, ExecutionError> {
    let scaled = value / step;
    if !scaled.is_finite()
        || scaled.abs() >= (1_u64 << 53) as f64
        || (scaled - scaled.round()).abs() > 1e-5
    {
        return Err(ExecutionError::new(format!(
            "off-grid recovery size {value}"
        )));
    }
    Ok(scaled.round() as i128)
}

pub(crate) fn size(value: f64, step: f64) -> Result<u64, ExecutionError> {
    units(value, step)?
        .try_into()
        .map_err(|_| ExecutionError::new("negative recovery size"))
}

impl RecoveryDriver {
    pub(crate) fn keep(
        venue: &'static str,
        position: i128,
        orders: Vec<Order>,
        deadline: Instant,
        rearm: bool,
    ) -> Result<Self, ExecutionError> {
        let start = Instant::now();
        let limit = deadline.saturating_duration_since(start).as_nanos() as u64;
        let config = Config {
            policy: Policy::Keep,
            rearm,
            reconnect_ns: limit,
            settle_ns: limit,
        };
        Self::individual(venue, config, position, orders, start)
    }

    pub(crate) fn individual(
        venue: &'static str,
        config: Config,
        position: i128,
        orders: Vec<Order>,
        start: Instant,
    ) -> Result<Self, ExecutionError> {
        // Prior IDs stay in the session tracker, including startup history.
        let (manager, actions) = RecoveryManager::start(config, 0, position, orders, Vec::new());
        Self::start(venue, start, manager, actions)
    }

    pub(crate) fn grouped(
        venue: &'static str,
        limits: crate::live_session::RecoveryLimits,
        rearm: bool,
    ) -> Result<Self, ExecutionError> {
        let (manager, actions) = RecoveryManager::grouped(
            limits.reconnect.as_nanos() as u64,
            limits.settle.as_nanos() as u64,
            rearm,
        );
        Self::start(venue, Instant::now(), manager, actions)
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.start + std::time::Duration::from_nanos(self.manager.deadline())
    }

    fn start(
        venue: &'static str,
        start: Instant,
        manager: RecoveryManager,
        actions: Vec<Action>,
    ) -> Result<Self, ExecutionError> {
        let mut recovery = Self {
            manager,
            venue,
            start,
            token: 0,
            step: None,
        };
        recovery.control(actions)?;
        Ok(recovery)
    }

    // The worker sweeps on the fatal path, including timeouts.
    fn control(&mut self, mut actions: Vec<Action>) -> Result<Vec<Action>, ExecutionError> {
        match actions.pop() {
            Some(Action::Request(token, step)) => {
                self.token = token;
                self.step = Some(step);
            }
            Some(Action::Resume) => self.step = None,
            Some(Action::Stop(reason)) => {
                return Err(ExecutionError::new(format!(
                    "{} recovery: {reason}",
                    self.venue
                )));
            }
            other => {
                return Err(ExecutionError::new(format!(
                    "unexpected {} recovery action: {other:?}",
                    self.venue
                )));
            }
        }
        Ok(actions)
    }

    fn apply(&mut self, input: Input) -> Result<Vec<Action>, ExecutionError> {
        let actions = self
            .manager
            .apply(self.start.elapsed().as_nanos() as u64, input);
        self.control(actions)
    }

    pub(crate) fn lost(&mut self) -> Result<(), ExecutionError> {
        self.apply(Input::Lost)?;
        Ok(())
    }

    pub(crate) fn invalidate(&mut self) -> Result<(), ExecutionError> {
        self.apply(Input::AccountChanged)?;
        Ok(())
    }

    pub(crate) fn reply(&mut self, reply: Reply) -> Result<Vec<Action>, ExecutionError> {
        self.apply(Input::Reply(self.token, reply))
    }
}
