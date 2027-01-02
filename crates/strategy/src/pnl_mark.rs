//! The mark a strategy's positions and markouts are valued at when its config
//! sets no `pnl_mark_signal`: each traded instrument's microprice without
//! this strategy's own resting orders.
//!
//! Not a midpoint, which a one-sided book drags toward the thin side, so a
//! fill on the thin side looks like a loss before the market moves. And with
//! our orders left in, the mark would lean toward whichever side we were just
//! filled on, scoring our own quotes rather than the market's move.
//!
//! A configured `Microprice` on the instrument with `exclude_own_orders` is
//! that mark; without one, `Microprice:pnl_mark_<instrument>` (`.` as `_`) is
//! added. So a strategy that already prices with it does not compute it twice.
//!
//! A `PENDLELOB` `PT` or `YT` has no book of its own. Its mark is a
//! `PriceFromApy` over that microprice of its market's book, which is a yield.

use monte_config::{PnlMarkSignalConfig, SignalConfig, StrategyConfig};
use monte_core::{InstrumentId, SignalId, YieldToken, execution_book};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
};

const SIGNAL_TYPE: &str = "Microprice";
const YIELD_SIGNAL_TYPE: &str = "PriceFromApy";

/// The config already uses the id of the mark to add for `instrument`, for a
/// signal that is not that mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkSignalIdTaken {
    pub id: SignalId,
    pub instrument: InstrumentId,
    /// What the signal must be to keep its id.
    expected: String,
}

impl fmt::Display for MarkSignalIdTaken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            id,
            instrument,
            expected,
        } = self;
        write!(
            f,
            "{id} is the default PnL mark the strategy process adds for {instrument}; \
             configure it as {expected}, or rename it"
        )
    }
}

impl Error for MarkSignalIdTaken {}

/// Why a strategy without a `pnl_mark_signal` cannot take the default one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefaultPnlMarkError {
    SignalIdTaken(MarkSignalIdTaken),
    /// The default reads the book the instrument trades on. The strategy has no feed
    /// for it, or says it may be empty (`requires_book: false`), and an
    /// invalid mark would pause it.
    NeedsBook(InstrumentId),
}

impl fmt::Display for DefaultPnlMarkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SignalIdTaken(error) => error.fmt(f),
            Self::NeedsBook(instrument) => {
                let book = execution_book(instrument);
                let whose = if &book == instrument {
                    "its own"
                } else {
                    book.as_str()
                };
                write!(
                    f,
                    "without pnl_mark_signal, {instrument} is marked to {whose} Microprice, \
                     but its book is not in feeds or has requires_book false: \
                     set pnl_mark_signal, or require the book"
                )
            }
        }
    }
}

impl Error for DefaultPnlMarkError {}

impl From<MarkSignalIdTaken> for DefaultPnlMarkError {
    fn from(error: MarkSignalIdTaken) -> Self {
        Self::SignalIdTaken(error)
    }
}

/// `strategy` with its PnL marks spelled out. One that sets `pnl_mark_signal`
/// is unchanged. Otherwise each instrument its Actors trade, and each of
/// `starting_positions`, is marked to its own microprice, added if the
/// config has none. Not to an Actor's valuation: a position marked to the
/// model that opened it hides that model's losses.
pub fn with_default_pnl_mark_signals<'a>(
    strategy: &'a StrategyConfig,
    starting_positions: impl IntoIterator<Item = &'a InstrumentId>,
) -> Result<StrategyConfig, DefaultPnlMarkError> {
    let mut with_marks = strategy.clone();
    if strategy.pnl_mark_signal.is_some() {
        return Ok(with_marks);
    }
    let instruments = actor_instruments(strategy).chain(starting_positions);
    let marks = resolve(strategy, instruments)?;
    if let Some(instrument) = marks
        .keys()
        .find(|&instrument| !has_required_book(strategy, &execution_book(instrument)))
    {
        return Err(DefaultPnlMarkError::NeedsBook(instrument.clone()));
    }
    with_marks.pnl_mark_signal = Some(PnlMarkSignalConfig::ByInstrument(
        marks
            .iter()
            .map(|(instrument, mark)| (instrument.clone(), mark.id().clone()))
            .collect(),
    ));
    add_missing(&mut with_marks, marks);
    Ok(with_marks)
}

fn actor_instruments(strategy: &StrategyConfig) -> impl Iterator<Item = &InstrumentId> {
    strategy.actors.iter().map(|actor| actor.instrument())
}

fn has_required_book(strategy: &StrategyConfig, instrument: &InstrumentId) -> bool {
    strategy.feed_requires_book(instrument)
        && (strategy.feeds.iter()).any(|feed| names_instrument(&feed.params, instrument))
}

/// Whether `params` name `instrument`, by its current venue name or an old one.
fn names_instrument(params: &Map<String, Value>, instrument: &InstrumentId) -> bool {
    params
        .get("instrument")
        .and_then(Value::as_str)
        .is_some_and(|configured| &InstrumentId::from(configured) == instrument)
}

fn add_missing(strategy: &mut StrategyConfig, marks: BTreeMap<InstrumentId, Mark>) {
    for signal in marks.into_values().flat_map(|mark| mark.added) {
        // The `PT` and `YT` of a market price the same yield.
        if !strategy.signals.contains(&signal) {
            strategy.signals.push(signal);
        }
    }
}

struct Mark {
    id: SignalId,
    /// The signals to add for it, inputs first.
    added: Vec<SignalConfig>,
}

impl Mark {
    fn id(&self) -> &SignalId {
        &self.id
    }
}

fn resolve<'a>(
    strategy: &StrategyConfig,
    instruments: impl Iterator<Item = &'a InstrumentId>,
) -> Result<BTreeMap<InstrumentId, Mark>, MarkSignalIdTaken> {
    let instruments: BTreeSet<&InstrumentId> = instruments.collect();
    instruments
        .into_iter()
        .map(|instrument| {
            let book = execution_book(instrument);
            let microprice = find_or_add(
                strategy,
                instrument,
                SIGNAL_TYPE,
                &book,
                Map::from_iter([
                    ("instrument".to_owned(), Value::from(book.as_str())),
                    ("exclude_own_orders".to_owned(), Value::Bool(true)),
                ]),
                |params| {
                    names_instrument(params, &book)
                        && params.get("exclude_own_orders") == Some(&Value::Bool(true))
                },
                &format!("a Microprice on {book} with exclude_own_orders true"),
            )?;
            let mark = match YieldToken::of(instrument) {
                Some(token) => price_of_yield(strategy, instrument, token, microprice)?,
                None => microprice,
            };
            Ok((instrument.clone(), mark))
        })
        .collect()
}

/// What `instrument` costs at the yield `mark` gives.
fn price_of_yield(
    strategy: &StrategyConfig,
    instrument: &InstrumentId,
    token: YieldToken,
    mut mark: Mark,
) -> Result<Mark, MarkSignalIdTaken> {
    let mut params = Map::from_iter([
        ("input".to_owned(), Value::from(mark.id.as_str())),
        ("expiry_s".to_owned(), Value::from(token.expiry_s)),
    ]);
    if token.is_yt {
        params.insert("is_yt_price".to_owned(), Value::Bool(true));
    }
    let price = find_or_add(
        strategy,
        instrument,
        YIELD_SIGNAL_TYPE,
        instrument,
        params.clone(),
        |configured| {
            let is_yt = |params: &Map<String, Value>| {
                params.get("is_yt_price").and_then(Value::as_bool) == Some(true)
            };
            ["input", "expiry_s"]
                .iter()
                .all(|key| configured.get(*key) == params.get(*key))
                && is_yt(configured) == token.is_yt
        },
        &format!("its PriceFromApy over {}", mark.id),
    )?;
    mark.added.extend(price.added);
    mark.id = price.id;
    Ok(mark)
}

/// The configured signal of `signal_type` that `matches`, or one to add with
/// `params`, named for `of`.
fn find_or_add(
    strategy: &StrategyConfig,
    instrument: &InstrumentId,
    signal_type: &str,
    of: &InstrumentId,
    params: Map<String, Value>,
    matches: impl Fn(&Map<String, Value>) -> bool,
    expected: &str,
) -> Result<Mark, MarkSignalIdTaken> {
    let configured = strategy.signals.iter().find_map(|signal| {
        (signal.signal_type.as_deref() == Some(signal_type) && matches(&signal.params))
            .then(|| signal.id.clone())
            .flatten()
    });
    if let Some(id) = configured {
        return Ok(Mark {
            id,
            added: Vec::new(),
        });
    }
    let id = added_signal_id(signal_type, of);
    if (strategy.signals.iter()).any(|signal| signal.id.as_ref() == Some(&id)) {
        return Err(MarkSignalIdTaken {
            id,
            instrument: instrument.clone(),
            expected: expected.to_owned(),
        });
    }
    Ok(Mark {
        id: id.clone(),
        added: vec![SignalConfig {
            id: Some(id),
            signal_type: Some(signal_type.to_owned()),
            params,
        }],
    })
}

/// `<signal_type>:pnl_mark_<instrument>`, with each character a signal id
/// cannot hold, such as the instrument's `.`, as `_`.
fn added_signal_id(signal_type: &str, instrument: &InstrumentId) -> SignalId {
    let identifier: String = instrument
        .as_str()
        .chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => character,
            _ => '_',
        })
        .collect();
    SignalId::from(format!("{signal_type}:pnl_mark_{identifier}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_config::RuntimeConfig;

    /// A Quoter on KURU2.XAUT0USDC, with `signals` beside the `Midpoint:fair`
    /// it values with.
    fn strategy(signals: &str) -> StrategyConfig {
        let json = format!(
            r#"{{
              "strategy_id": "Strategy:test",
              "venue": {{
                "type": "Kuru2",
                "instrument": "KURU2.XAUT0USDC",
                "tick_size": 0.000001,
                "market_address": "0xmarket",
                "order_entry": "direct"
              }},
              "strategy": {{
                "actors": [{{
                  "id": "Quoter:q",
                  "type": "Quoter",
                  "valuation": "Midpoint:fair",
                  "instrument": "KURU2.XAUT0USDC",
                  "quantity": 0.05,
                  "iterations_widen": 4,
                  "iterations_max": 8,
                  "baseline_edge_bps": 2,
                  "prop_skew_entry": 0.3,
                  "prop_skew_exit": 0.15,
                  "prop_maintain": 0.1
                }}],
                "signals": [
                  {{"id": "Midpoint:fair", "type": "Midpoint", "instrument": "KURU2.XAUT0USDC"}}
                  {signals}
                ],
                "feeds": [{{"instrument": "KURU2.XAUT0USDC"}}],
                "pnl_mark_signal": "Midpoint:fair",
                "pnl_monitor_params": {{"drawdown_reduce": 500, "drawdown_shutdown": 1000}}
              }}
            }}"#
        );
        RuntimeConfig::from_json(&json).unwrap().strategy
    }

    /// [`strategy`] without its `pnl_mark_signal`.
    fn unmarked(signals: &str) -> StrategyConfig {
        let mut strategy = strategy(signals);
        strategy.pnl_mark_signal = None;
        strategy
    }

    fn ids(signals: &[SignalConfig]) -> Vec<&str> {
        signals
            .iter()
            .map(|signal| signal.id.as_ref().unwrap().as_str())
            .collect()
    }

    /// A configured microprice without our orders is the mark, under its own
    /// id, and nothing is added to compute it a second time.
    #[test]
    fn a_configured_one_is_used_rather_than_duplicated() {
        let strategy = unmarked(
            r#", {"id": "Microprice:fair", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC", "exclude_own_orders": true}"#,
        );
        let with = with_default_pnl_mark_signals(&strategy, []).unwrap();
        assert_eq!(ids(&with.signals), ["Midpoint:fair", "Microprice:fair"]);
        assert_eq!(
            with.pnl_mark_signal,
            Some(PnlMarkSignalConfig::ByInstrument(BTreeMap::from([(
                InstrumentId::from("KURU2.XAUT0USDC"),
                SignalId::from("Microprice:fair"),
            )])))
        );
    }

    /// A microprice with our orders in, or on another instrument, is not the
    /// mark, so one is still added.
    #[test]
    fn a_microprice_that_is_not_the_mark_does_not_stand_in_for_it() {
        for other in [
            r#", {"id": "Microprice:fair", "type": "Microprice", "instrument": "KURU2.XAUT0USDC"}"#,
            r#", {"id": "Microprice:fair", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC", "exclude_own_orders": false}"#,
            r#", {"id": "Microprice:fair", "type": "Microprice",
                  "instrument": "OKX.XAUUSDTP", "exclude_own_orders": true}"#,
        ] {
            let with = with_default_pnl_mark_signals(&unmarked(other), []).unwrap();
            assert_eq!(
                ids(&with.signals),
                [
                    "Midpoint:fair",
                    "Microprice:fair",
                    "Microprice:pnl_mark_KURU2_XAUT0USDC"
                ],
                "{other}"
            );
        }
    }

    /// The added id configured as the mark is just a configured mark; as
    /// anything else it would clash, so startup refuses it by name.
    #[test]
    fn the_added_id_configured_as_something_else_is_refused() {
        let as_the_mark = unmarked(
            r#", {"id": "Microprice:pnl_mark_KURU2_XAUT0USDC", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC", "exclude_own_orders": true}"#,
        );
        assert_eq!(
            ids(&with_default_pnl_mark_signals(&as_the_mark, [])
                .unwrap()
                .signals),
            ["Midpoint:fair", "Microprice:pnl_mark_KURU2_XAUT0USDC"]
        );

        let as_something_else = unmarked(
            r#", {"id": "Microprice:pnl_mark_KURU2_XAUT0USDC", "type": "Microprice",
                  "instrument": "KURU2.XAUT0USDC"}"#,
        );
        let error = with_default_pnl_mark_signals(&as_something_else, [])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("Microprice:pnl_mark_KURU2_XAUT0USDC is the default PnL mark"),
            "{error}"
        );
    }

    /// Without a `pnl_mark_signal`, the mark is the traded instrument's own
    /// microprice and never the Actor's valuation.
    #[test]
    fn an_unset_pnl_mark_is_each_instruments_own_microprice() {
        let mut strategy = strategy("");
        assert_eq!(
            with_default_pnl_mark_signals(&strategy, []).unwrap(),
            strategy,
            "a configured PnL mark is left alone"
        );

        strategy.pnl_mark_signal = None;
        let held = InstrumentId::from("OKX.XAUUSDTP");
        assert_eq!(
            with_default_pnl_mark_signals(&strategy, [&held]),
            Err(DefaultPnlMarkError::NeedsBook(held)),
            "a held instrument needs a book too"
        );
        let held = InstrumentId::from("OKX.XAUUSDTP");
        let mut feed = strategy.feeds[0].clone();
        feed.params
            .insert("instrument".to_owned(), Value::from(held.as_str()));
        strategy.feeds.push(feed);
        let with = with_default_pnl_mark_signals(&strategy, [&held]).unwrap();
        let kuru = SignalId::from("Microprice:pnl_mark_KURU2_XAUT0USDC");
        let okx = SignalId::from("Microprice:pnl_mark_OKX_XAUUSDTP");
        assert_eq!(
            with.pnl_mark_signal,
            Some(PnlMarkSignalConfig::ByInstrument(BTreeMap::from([
                (InstrumentId::from("KURU2.XAUT0USDC"), kuru.clone()),
                (held, okx.clone()),
            ])))
        );
        assert_eq!(
            ids(&with.signals),
            ["Midpoint:fair", kuru.as_str(), okx.as_str()]
        );
        // The simulator resolves the marks before the engine does it again.
        assert_eq!(with_default_pnl_mark_signals(&with, []).unwrap(), with);
    }

    /// A `PENDLELOB` market's book is in yield, so each of its tokens is marked to
    /// what it costs at the yield of one shared microprice.
    #[test]
    fn the_tokens_of_a_yield_book_are_marked_to_their_price_at_its_yield() {
        const PT: &str = "PENDLELOB.143.PT_SUSDE_28JAN2027_9BF15C";
        const YT: &str = "PENDLELOB.143.YT_SUSDE_28JAN2027_9BF15C";
        const BOOK: &str = "PENDLELOB.143.SUSDE_28JAN2027_9BF15C";
        let held = [PT, YT].map(InstrumentId::from);
        let mut strategy = unmarked("");
        let error = with_default_pnl_mark_signals(&strategy, &held).unwrap_err();
        assert_eq!(error, DefaultPnlMarkError::NeedsBook(held[0].clone()));
        assert!(
            error
                .to_string()
                .contains(&format!("marked to {BOOK} Microprice"))
        );

        let mut feed = strategy.feeds[0].clone();
        feed.params.insert("instrument".to_owned(), BOOK.into());
        strategy.feeds.push(feed);
        let with = with_default_pnl_mark_signals(&strategy, &held).unwrap();
        let yield_mark = "Microprice:pnl_mark_PENDLELOB_143_SUSDE_28JAN2027_9BF15C";
        let pt_mark = "PriceFromApy:pnl_mark_PENDLELOB_143_PT_SUSDE_28JAN2027_9BF15C";
        let yt_mark = "PriceFromApy:pnl_mark_PENDLELOB_143_YT_SUSDE_28JAN2027_9BF15C";
        assert_eq!(ids(&with.signals)[2..], [yield_mark, pt_mark, yt_mark]);
        assert_eq!(
            Value::Object(with.signals[4].params.clone()),
            serde_json::json!({
                "input": yield_mark,
                "expiry_s": 1_801_094_400,
                "is_yt_price": true,
            })
        );
        let Some(PnlMarkSignalConfig::ByInstrument(marks)) = &with.pnl_mark_signal else {
            panic!("{:?}", with.pnl_mark_signal)
        };
        assert_eq!(marks[&held[0]], pt_mark.into());
        assert_eq!(marks[&held[1]], yt_mark.into());

        // Configured ones are used, and an id taken by something else is refused.
        let mut configured = with.clone();
        configured.pnl_mark_signal = None;
        for signal in &mut configured.signals[2..] {
            let id = signal
                .id
                .as_ref()
                .unwrap()
                .as_str()
                .replace("pnl_mark", "mine");
            signal.id = Some(id.into());
        }
        let input = configured.signals[2].id.clone().unwrap();
        for signal in &mut configured.signals[3..] {
            signal
                .params
                .insert("input".to_owned(), input.as_str().into());
        }
        let used = with_default_pnl_mark_signals(&configured, &held).unwrap();
        assert_eq!(used.signals, configured.signals);

        let mut taken = with;
        taken.pnl_mark_signal = None;
        taken.signals[3]
            .params
            .insert("expiry_s".to_owned(), 5.into());
        let error = with_default_pnl_mark_signals(&taken, &held).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("configure it as its PriceFromApy over Microprice:pnl_mark"),
            "{error}"
        );
    }
}
