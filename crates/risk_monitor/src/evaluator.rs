//! The risk monitor's own drawdown accounting for one strategy, kept apart
//! from the strategy's: a high-water mark over the strategy's cumulative PnL
//! across sessions, and a latch set once the drawdown from it reaches the
//! strategy's `drawdown_shutdown`. Pure: no I/O and no clock.

use monte_core::strategy_telemetry::StrategyStatusMessage;

/// One strategy's ledger. A strategy process reports PnL from `0` each
/// session, so a session's last PnL is carried into the next and the
/// high-water mark and drawdown are over the sum.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ledger {
    pub session_id: Option<String>,
    /// The sum of finished sessions' last PnL.
    pub carried_pnl: f64,
    /// The highest cumulative PnL seen; starts at `0`.
    pub high_water_mark: f64,
    /// The current session's last valid PnL.
    pub last_pnl: Option<f64>,
    pub last_sequence: Option<u64>,
    pub latched: bool,
    pub latch_reason: Option<String>,
    pub tripped_at_ns: Option<u64>,
    pub mode: Option<String>,
    pub control_subject: Option<String>,
    /// The last status had no valid PnL; reported once per episode.
    pnl_invalid: bool,
    /// Observe-only: the drawdown is at or above the threshold; reported once
    /// per breach.
    above_threshold: bool,
    /// A regressed sequence was reported; once per episode.
    sequence_regressed: bool,
    /// Restored from the state file: the first status of the same session
    /// may be far ahead of the saved sequence, which is no gap.
    resumed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EvaluatorEvent {
    SessionChanged {
        from: String,
        to: String,
        carried_pnl: f64,
    },
    StatusSequenceRegressed {
        last: u64,
        received: u64,
    },
    StatusSequenceGap {
        dropped: u64,
    },
    PnlMarkInvalid,
    LatchSet {
        drawdown: f64,
        threshold: f64,
        reason: String,
    },
    /// Observe-only: the drawdown reached the threshold, so an enforcing
    /// monitor would have set the latch.
    WouldStop {
        drawdown: f64,
        threshold: f64,
    },
}

impl EvaluatorEvent {
    /// The event's name in the audit log.
    pub fn name(&self) -> &'static str {
        match self {
            Self::SessionChanged { .. } => "session_changed",
            Self::StatusSequenceRegressed { .. } => "status_sequence_regressed",
            Self::StatusSequenceGap { .. } => "status_sequence_gap",
            Self::PnlMarkInvalid => "pnl_mark_invalid",
            Self::LatchSet { .. } => "latch_set",
            Self::WouldStop { .. } => "observe_only_would_stop",
        }
    }
}

/// What one status did to the ledger.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Evaluation {
    pub events: Vec<EvaluatorEvent>,
    /// False for a duplicate or regressed sequence, which changes nothing.
    pub accepted: bool,
    /// Carried plus session PnL, when the status had a valid PnL.
    pub cum_pnl: Option<f64>,
    pub drawdown: Option<f64>,
    /// The high-water mark rose.
    pub high_water_mark_raised: bool,
}

impl Ledger {
    /// A ledger restored from the state file.
    pub fn restored(
        session_id: Option<String>,
        carried_pnl: f64,
        high_water_mark: f64,
        last_pnl: Option<f64>,
        last_sequence: Option<u64>,
        latched: bool,
        latch_reason: Option<String>,
        tripped_at_ns: Option<u64>,
    ) -> Self {
        Self {
            session_id,
            carried_pnl,
            high_water_mark,
            last_pnl,
            last_sequence,
            latched,
            latch_reason,
            tripped_at_ns,
            resumed: true,
            ..Self::default()
        }
    }

    /// Carried plus the session's last valid PnL.
    pub fn cum_pnl(&self) -> Option<f64> {
        self.last_pnl.map(|pnl| self.carried_pnl + pnl)
    }

    pub fn on_status(
        &mut self,
        msg: &StrategyStatusMessage,
        threshold: f64,
        now_ns: u64,
        observe_only: bool,
    ) -> Evaluation {
        let mut evaluation = Evaluation::default();
        let events = &mut evaluation.events;
        match &self.session_id {
            None => self.session_id = Some(msg.session_id.clone()),
            Some(session) if *session != msg.session_id => {
                if let Some(pnl) = self.last_pnl.take() {
                    self.carried_pnl += pnl;
                }
                events.push(EvaluatorEvent::SessionChanged {
                    from: session.clone(),
                    to: msg.session_id.clone(),
                    carried_pnl: self.carried_pnl,
                });
                self.session_id = Some(msg.session_id.clone());
                self.last_sequence = None;
                self.pnl_invalid = false;
                self.above_threshold = false;
                self.sequence_regressed = false;
                self.resumed = false;
            }
            Some(_) => {}
        }

        if let Some(last) = self.last_sequence {
            if msg.sequence == last {
                return evaluation;
            }
            if msg.sequence < last {
                if !self.sequence_regressed {
                    self.sequence_regressed = true;
                    events.push(EvaluatorEvent::StatusSequenceRegressed {
                        last,
                        received: msg.sequence,
                    });
                }
                return evaluation;
            }
            if msg.sequence > last + 1 && !self.resumed {
                events.push(EvaluatorEvent::StatusSequenceGap {
                    dropped: msg.sequence - last - 1,
                });
            }
        }
        evaluation.accepted = true;
        self.resumed = false;
        self.sequence_regressed = false;
        self.last_sequence = Some(msg.sequence);
        self.mode = Some(msg.mode.clone());
        if let Some(subject) = &msg.control_subject {
            self.control_subject = Some(subject.clone());
        }

        let pnl = msg.pnl.filter(|pnl| msg.pnl_mark_valid && pnl.is_finite());
        let Some(pnl) = pnl else {
            if !self.pnl_invalid {
                self.pnl_invalid = true;
                events.push(EvaluatorEvent::PnlMarkInvalid);
            }
            return evaluation;
        };
        self.pnl_invalid = false;
        self.last_pnl = Some(pnl);
        let cum_pnl = self.carried_pnl + pnl;
        if cum_pnl > self.high_water_mark {
            self.high_water_mark = cum_pnl;
            evaluation.high_water_mark_raised = true;
        }
        let drawdown = self.high_water_mark - cum_pnl;
        evaluation.cum_pnl = Some(cum_pnl);
        evaluation.drawdown = Some(drawdown);

        if observe_only {
            if drawdown >= threshold {
                if !self.above_threshold {
                    self.above_threshold = true;
                    events.push(EvaluatorEvent::WouldStop {
                        drawdown,
                        threshold,
                    });
                }
            } else {
                self.above_threshold = false;
            }
        } else if !self.latched && drawdown >= threshold {
            let reason = format!("drawdown {drawdown:.4} reached drawdown_shutdown {threshold}");
            self.latched = true;
            self.latch_reason = Some(reason.clone());
            self.tripped_at_ns = Some(now_ns);
            events.push(EvaluatorEvent::LatchSet {
                drawdown,
                threshold,
                reason,
            });
        }
        evaluation
    }

    /// Clear the latch and restart the high-water mark from the current
    /// cumulative PnL, so a drawdown still past the threshold does not set
    /// the latch again at once.
    pub fn clear_latch(&mut self) {
        self.latched = false;
        self.latch_reason = None;
        self.tripped_at_ns = None;
        if let Some(cum_pnl) = self.cum_pnl() {
            self.high_water_mark = cum_pnl;
        }
        self.above_threshold = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(session: &str, sequence: u64, pnl: Option<f64>) -> StrategyStatusMessage {
        StrategyStatusMessage {
            strategy_id: "Strategy:test".to_owned(),
            session_id: session.to_owned(),
            control_subject: Some("strategy.test.control".to_owned()),
            timestamp_ns: sequence,
            sequence,
            mode: "Normal".to_owned(),
            pnl,
            pnl_mark_valid: pnl.is_some(),
            high_water_mark: 0.0,
            drawdown: None,
            active_orders: Vec::new(),
        }
    }

    fn feed(ledger: &mut Ledger, msg: &StrategyStatusMessage, threshold: f64) -> Evaluation {
        ledger.on_status(msg, threshold, 42, false)
    }

    #[test]
    fn first_status_adopts_its_session_and_starts_from_zero() {
        let mut ledger = Ledger::default();
        let evaluation = feed(&mut ledger, &status("s1", 5, Some(-10.0)), 100.0);
        assert!(evaluation.accepted);
        assert!(evaluation.events.is_empty());
        assert_eq!(ledger.session_id.as_deref(), Some("s1"));
        assert_eq!(ledger.high_water_mark, 0.0);
        assert_eq!(evaluation.drawdown, Some(10.0));
        assert_eq!(ledger.mode.as_deref(), Some("Normal"));
        assert_eq!(
            ledger.control_subject.as_deref(),
            Some("strategy.test.control")
        );
    }

    #[test]
    fn a_drawdown_equal_to_the_threshold_sets_the_latch() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(100.0)), 50.0);
        let evaluation = feed(&mut ledger, &status("s1", 2, Some(50.0)), 50.0);
        assert!(ledger.latched);
        assert_eq!(ledger.tripped_at_ns, Some(42));
        assert_eq!(
            evaluation.events,
            vec![EvaluatorEvent::LatchSet {
                drawdown: 50.0,
                threshold: 50.0,
                reason: "drawdown 50.0000 reached drawdown_shutdown 50".to_owned(),
            }]
        );
    }

    #[test]
    fn a_drawdown_below_the_threshold_does_not() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(100.0)), 50.0);
        let evaluation = feed(&mut ledger, &status("s1", 2, Some(50.01)), 50.0);
        assert!(!ledger.latched);
        assert!(evaluation.events.is_empty());
    }

    #[test]
    fn the_high_water_mark_only_rises() {
        let mut ledger = Ledger::default();
        let raised = feed(&mut ledger, &status("s1", 1, Some(30.0)), 1000.0);
        assert!(raised.high_water_mark_raised);
        let lower = feed(&mut ledger, &status("s1", 2, Some(10.0)), 1000.0);
        assert!(!lower.high_water_mark_raised);
        assert_eq!(ledger.high_water_mark, 30.0);
        assert_eq!(lower.drawdown, Some(20.0));
        feed(&mut ledger, &status("s1", 3, Some(40.0)), 1000.0);
        assert_eq!(ledger.high_water_mark, 40.0);
    }

    #[test]
    fn an_invalid_pnl_keeps_the_high_water_mark_and_is_reported_once() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(30.0)), 10.0);
        let mut invalid = status("s1", 2, Some(-500.0));
        invalid.pnl_mark_valid = false;
        let first = feed(&mut ledger, &invalid, 10.0);
        assert_eq!(first.events, vec![EvaluatorEvent::PnlMarkInvalid]);
        assert_eq!(first.drawdown, None);
        let second = feed(&mut ledger, &status("s1", 3, None), 10.0);
        assert!(second.events.is_empty());
        let nan = feed(&mut ledger, &status("s1", 4, Some(f64::NAN)), 10.0);
        assert!(nan.events.is_empty());
        assert!(!ledger.latched);
        assert_eq!(ledger.high_water_mark, 30.0);
        assert_eq!(ledger.last_pnl, Some(30.0));

        // A valid PnL ends the episode; the next invalid one is reported.
        feed(&mut ledger, &status("s1", 5, Some(29.0)), 10.0);
        let again = feed(&mut ledger, &status("s1", 6, None), 10.0);
        assert_eq!(again.events, vec![EvaluatorEvent::PnlMarkInvalid]);
    }

    #[test]
    fn a_duplicate_sequence_is_ignored() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(10.0)), 5.0);
        let duplicate = feed(&mut ledger, &status("s1", 1, Some(-100.0)), 5.0);
        assert!(!duplicate.accepted);
        assert!(duplicate.events.is_empty());
        assert!(!ledger.latched);
        assert_eq!(ledger.last_pnl, Some(10.0));
    }

    #[test]
    fn a_skipped_sequence_reports_the_dropped_count() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(0.0)), 5.0);
        let evaluation = feed(&mut ledger, &status("s1", 5, Some(0.0)), 5.0);
        assert!(evaluation.accepted);
        assert_eq!(
            evaluation.events,
            vec![EvaluatorEvent::StatusSequenceGap { dropped: 3 }]
        );
        assert_eq!(ledger.last_sequence, Some(5));
    }

    #[test]
    fn a_regressed_sequence_is_reported_once_and_ignored() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 10, Some(50.0)), 20.0);
        let first = feed(&mut ledger, &status("s1", 8, Some(0.0)), 20.0);
        assert!(!first.accepted);
        assert_eq!(
            first.events,
            vec![EvaluatorEvent::StatusSequenceRegressed {
                last: 10,
                received: 8
            }]
        );
        let second = feed(&mut ledger, &status("s1", 9, Some(0.0)), 20.0);
        assert!(second.events.is_empty());
        assert!(!ledger.latched);
        assert_eq!(ledger.high_water_mark, 50.0);
        assert_eq!(ledger.last_sequence, Some(10));
        assert_eq!(ledger.last_pnl, Some(50.0));
    }

    #[test]
    fn a_new_session_carries_the_last_sessions_pnl() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(100.0)), 5000.0);
        feed(&mut ledger, &status("s1", 2, Some(-600.0)), 5000.0);
        let evaluation = feed(&mut ledger, &status("s2", 1, Some(0.0)), 650.0);
        assert_eq!(ledger.carried_pnl, -600.0);
        assert_eq!(ledger.high_water_mark, 100.0);
        assert_eq!(evaluation.cum_pnl, Some(-600.0));
        assert_eq!(evaluation.drawdown, Some(700.0));
        assert_eq!(
            evaluation.events[0],
            EvaluatorEvent::SessionChanged {
                from: "s1".to_owned(),
                to: "s2".to_owned(),
                carried_pnl: -600.0,
            }
        );
        assert!(matches!(
            evaluation.events[1],
            EvaluatorEvent::LatchSet { drawdown, .. } if drawdown == 700.0
        ));
        assert!(ledger.latched);
    }

    #[test]
    fn a_new_session_resets_the_sequence() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 900, Some(1.0)), 5.0);
        let evaluation = feed(&mut ledger, &status("s2", 1, Some(1.0)), 5.0);
        assert_eq!(evaluation.events.len(), 1);
        assert_eq!(ledger.last_sequence, Some(1));
    }

    #[test]
    fn a_session_without_a_valid_pnl_carries_nothing() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, None), 5.0);
        feed(&mut ledger, &status("s2", 1, None), 5.0);
        assert_eq!(ledger.carried_pnl, 0.0);
    }

    #[test]
    fn the_latch_stays_set_when_pnl_recovers() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(-60.0)), 50.0);
        assert!(ledger.latched);
        let recovered = feed(&mut ledger, &status("s1", 2, Some(500.0)), 50.0);
        assert!(ledger.latched);
        assert!(recovered.events.is_empty());
        let deeper = feed(&mut ledger, &status("s1", 3, Some(-500.0)), 50.0);
        assert!(deeper.events.is_empty(), "the latch is set once");
        let next_session = feed(&mut ledger, &status("s2", 1, Some(0.0)), 50.0);
        assert!(ledger.latched);
        assert_eq!(next_session.events.len(), 1, "{:?}", next_session.events);
    }

    #[test]
    fn observe_only_reports_each_breach_once_and_never_latches() {
        let mut ledger = Ledger::default();
        let mut feed =
            |sequence, pnl| ledger.on_status(&status("s1", sequence, Some(pnl)), 50.0, 1, true);
        assert!(feed(1, 100.0).events.is_empty());
        assert_eq!(
            feed(2, 40.0).events,
            vec![EvaluatorEvent::WouldStop {
                drawdown: 60.0,
                threshold: 50.0
            }]
        );
        assert!(feed(3, 30.0).events.is_empty());
        assert!(feed(4, 90.0).events.is_empty());
        assert_eq!(feed(5, 0.0).events.len(), 1, "a second breach");
        assert!(!ledger.latched);
        assert_eq!(ledger.latch_reason, None);
    }

    #[test]
    fn clearing_the_latch_restarts_the_high_water_mark_at_the_current_pnl() {
        let mut ledger = Ledger::default();
        feed(&mut ledger, &status("s1", 1, Some(100.0)), 50.0);
        feed(&mut ledger, &status("s1", 2, Some(0.0)), 50.0);
        assert!(ledger.latched);
        ledger.clear_latch();
        assert!(!ledger.latched);
        assert_eq!(ledger.latch_reason, None);
        assert_eq!(ledger.tripped_at_ns, None);
        assert_eq!(ledger.high_water_mark, 0.0);
        let evaluation = feed(&mut ledger, &status("s1", 3, Some(-10.0)), 50.0);
        assert!(!ledger.latched);
        assert_eq!(evaluation.drawdown, Some(10.0));
    }

    #[test]
    fn a_restored_ledger_takes_up_its_session_without_a_gap() {
        let mut ledger = Ledger::restored(
            Some("s1".to_owned()),
            -20.0,
            50.0,
            Some(10.0),
            Some(100),
            true,
            Some("drawdown".to_owned()),
            Some(7),
        );
        let evaluation = feed(&mut ledger, &status("s1", 500, Some(5.0)), 1000.0);
        assert!(evaluation.events.is_empty(), "{:?}", evaluation.events);
        assert_eq!(evaluation.cum_pnl, Some(-15.0));
        assert!(ledger.latched);
        let gap = feed(&mut ledger, &status("s1", 502, Some(5.0)), 1000.0);
        assert_eq!(
            gap.events,
            vec![EvaluatorEvent::StatusSequenceGap { dropped: 1 }]
        );
    }
}
