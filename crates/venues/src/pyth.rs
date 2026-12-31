//! Pyth Pro market definitions: what a Pyth Pro price feed is, from Pyth's
//! public feed catalogue, and the instrument ID every installation gives it.
//!
//! Pyth Pro is an aggregated price service, not an exchange: per feed and per
//! channel tick it publishes one quote image (the best bid and best ask across
//! its publishers, and their median price), with no sizes, no depth, and no
//! trades. A host names the feeds it wants by `pyth_lazer_id`, the numeric ID
//! Pyth never reassigns (`346` is `Metal.XAU/USD`). A feed's `symbol` can be
//! corrected later, so it is never what a host lists; it is what the
//! instrument ID is derived from, once, when the definition is resolved.
//!
//! The naming rule: `PYTH.` followed by the Pyth symbol's dot-separated parts,
//! each uppercased and joined by dots, with `/` dropped, `+` spelled `PLUS`,
//! `*` spelled `STAR`, and every other character that is not an ASCII letter
//! or digit dropped. `Metal.XAU/USD` is `PYTH.METAL.XAUUSD`,
//! `Crypto.XAUT/USD` is `PYTH.CRYPTO.XAUTUSD`, `Equity.US.SPY/USD` is
//! `PYTH.EQUITY.US.SPYUSD`, and `Crypto.USD0++/USD` is
//! `PYTH.CRYPTO.USD0PLUSPLUSUSD`, so it never meets `Crypto.USD0/USD`. The
//! rule gave every one of the 4,123 feeds in the catalogue of 9 Dec 2026 its
//! own name; a test pins the awkward ones and an ignored test re-checks the
//! live catalogue. A feed whose name would read as a perpetual
//! (`monte_core::is_perp_symbol`, a symbol ending in `P`, such as
//! `FX.USD/PHP`) is refused rather than misread.
//!
//! The catalogue (`GET /v1/symbols`) needs no key, so the definition is
//! resolved before recording, as Hyperliquid's is. Fetching it is the
//! recorder's (`monte_market_data::pyth`); this module only reads it.
//!
//! Prices are quote currency per unit of the asset, as raw integer mantissas
//! with a per-feed decimal exponent. There are no sizes: replay and the live
//! stream give each side of the book [`NOMINAL_QUANTITY`] base units, so the
//! venue is a base-unit venue that needs no instrument metadata entry.

use serde::{Deserialize, Serialize};

/// The instrument ID prefix.
pub const VENUE: &str = "PYTH";
/// The venue's top-level archive directory under `MARKET_DATA_ROOT`.
pub const ARCHIVE_DIR: &str = "pyth";
/// The one stream a Pyth recorder writes.
pub const EVENTS_STREAM: &str = "events";
/// Bumped when [`MarketDefinition`] changes shape.
pub const DEFINITION_SCHEMA_VERSION: u32 = 1;

/// Nominal quantity placed on each side of a Pyth top-of-book image,
/// which carries no real size. Using `1.0` keeps `Microprice` equal to
/// `Midpoint` without pretending Pyth has infinite liquidity or swamping
/// cross-venue size/notional calculations. Depth, notional, imbalance, and
/// queue signals read nothing real from it.
pub const NOMINAL_QUANTITY: f64 = 1.0;

/// Whether `venue` is the Pyth instrument ID prefix.
pub fn is_venue(venue: &str) -> bool {
    venue == VENUE
}

/// A Pyth Pro delivery channel. Ordered fastest first: a feed supports its
/// `min_channel` and every slower one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Channel {
    /// Every aggregate as it is made, no slower than 50 ms.
    RealTime,
    FixedRate50Ms,
    FixedRate200Ms,
    FixedRate1000Ms,
}

impl Channel {
    /// The channel the recorder subscribes when `PYTH_PRO_CHANNEL` is unset.
    pub const DEFAULT: Self = Self::FixedRate200Ms;

    /// Pyth's name for the channel, in subscriptions and REST paths.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RealTime => "real_time",
            Self::FixedRate50Ms => "fixed_rate@50ms",
            Self::FixedRate200Ms => "fixed_rate@200ms",
            Self::FixedRate1000Ms => "fixed_rate@1000ms",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "real_time" => Some(Self::RealTime),
            "fixed_rate@50ms" => Some(Self::FixedRate50Ms),
            "fixed_rate@200ms" => Some(Self::FixedRate200Ms),
            "fixed_rate@1000ms" => Some(Self::FixedRate1000Ms),
            _ => None,
        }
    }

    /// Whether a feed whose fastest channel is `min_channel` can be read on
    /// this one.
    pub fn is_supported_by(self, min_channel: Self) -> bool {
        self >= min_channel
    }
}

impl std::fmt::Display for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One feed of the catalogue (`GET /v1/symbols`), as far as a definition
/// reads it. The catalogue carries many more fields, which are ignored.
#[derive(Clone, Debug, Deserialize)]
pub struct CatalogueFeed {
    pub pyth_lazer_id: u32,
    pub symbol: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub asset_type: String,
    pub instrument_type: String,
    pub exponent: i32,
    #[serde(default)]
    pub quote_currency: Option<String>,
    pub min_channel: String,
    pub min_publishers: u32,
    pub state: String,
    #[serde(default)]
    pub schedule: Option<String>,
    #[serde(default)]
    pub corporate_actions: Option<serde_json::Value>,
}

/// What reading one Pyth feed's recording needs, as the catalogue described
/// it when the recorder resolved it. Recorders write it into each segment's
/// header.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketDefinition {
    pub schema_version: u32,
    /// `PYTH.<symbol>`, by the naming rule.
    pub instrument: String,
    /// The feed's permanent numeric ID, which the recorder subscribes.
    pub pyth_lazer_id: u32,
    /// Pyth's symbol, `Metal.XAU/USD`, as it was when resolved.
    pub symbol: String,
    /// Pyth's short name, `XAUUSD`; not unique across feeds.
    pub name: String,
    pub description: String,
    /// `crypto`, `fx`, `equity`, `metal`, `commodity`, ...
    pub asset_type: String,
    /// `spot`, `index`, ...
    pub instrument_type: String,
    /// The decimal exponent of every price: value = mantissa x 10^exponent.
    pub exponent: i32,
    /// The currency prices are quoted in, `USD`, where Pyth names one.
    pub quote_currency: Option<String>,
    /// The fastest channel the feed supports.
    pub min_channel: String,
    /// The channel the recording was made on; a market is recorded on one.
    pub channel: String,
    /// Publishers a new aggregate needs; with fewer, the last is carried
    /// forward.
    pub min_publishers: u32,
    /// Pyth's trading schedule string (IANA timezone, weekly hours, dated
    /// exceptions), verbatim.
    pub schedule: Option<String>,
    /// Splits and ticker changes Pyth lists for the feed, verbatim. Archived
    /// prices are as published, not split adjusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corporate_actions: Option<serde_json::Value>,
}

impl MarketDefinition {
    /// The part of the instrument ID after the first dot: `METAL.XAUUSD`.
    pub fn instrument_symbol(&self) -> &str {
        crate::market_rest::instrument_symbol(&self.instrument)
    }

    /// The market's directory name in the archive: the feed's ID, which never
    /// changes, as Lighter's market directories are its market index.
    pub fn market_dir(&self) -> String {
        self.pyth_lazer_id.to_string()
    }

    /// The parsed recording channel.
    pub fn recorded_channel(&self) -> Result<Channel, String> {
        Channel::parse(&self.channel)
            .ok_or_else(|| format!("unknown Pyth Pro channel {:?}", self.channel))
    }
}

/// The instrument ID the naming rule gives Pyth symbol `symbol`.
pub fn instrument_id(symbol: &str) -> Result<String, String> {
    let parts = symbol
        .split('.')
        .map(|part| {
            let mut out = String::new();
            for ch in part.chars() {
                match ch {
                    '+' => out.push_str("PLUS"),
                    '*' => out.push_str("STAR"),
                    ch if ch.is_ascii_alphanumeric() => out.push(ch.to_ascii_uppercase()),
                    _ => {}
                }
            }
            if out.is_empty() {
                Err(format!(
                    "Pyth symbol {symbol:?} has a part with no letters or digits"
                ))
            } else {
                Ok(out)
            }
        })
        .collect::<Result<Vec<_>, String>>()?;
    let rest = parts.join(".");
    if monte_core::is_perp_symbol(&rest) {
        return Err(format!(
            "Pyth symbol {symbol:?} would be named {VENUE}.{rest}, which reads as a \
             perpetual (it ends in P); it cannot be recorded until the naming rule says \
             how to name it"
        ));
    }
    Ok(format!("{VENUE}.{rest}"))
}

/// The definitions of `ids` on `channel`, in order, from the catalogue.
/// Refuses an ID the catalogue does not list or lists twice, a feed that is
/// not `stable`, a funding-rate feed, a feed whose fastest channel is faster
/// than none of `channel` (it cannot be read on it), and two IDs given one
/// name.
pub fn resolve(
    ids: &[u32],
    catalogue: &[CatalogueFeed],
    channel: Channel,
) -> Result<Vec<MarketDefinition>, String> {
    resolve_in_states(ids, catalogue, channel, &["stable"])
}

/// As `resolve`, for reading history: a feed `inactive` today may have been
/// live over the range asked for, so it is accepted too.
pub fn resolve_for_history(
    ids: &[u32],
    catalogue: &[CatalogueFeed],
    channel: Channel,
) -> Result<Vec<MarketDefinition>, String> {
    resolve_in_states(ids, catalogue, channel, &["stable", "inactive"])
}

fn resolve_in_states(
    ids: &[u32],
    catalogue: &[CatalogueFeed],
    channel: Channel,
    states: &[&str],
) -> Result<Vec<MarketDefinition>, String> {
    let mut names = crate::market_rest::DistinctNames::new("Pyth Pro feeds");
    ids.iter()
        .map(|id| {
            let mut found = catalogue.iter().filter(|feed| feed.pyth_lazer_id == *id);
            let feed = found
                .next()
                .ok_or_else(|| format!("Pyth Pro lists no feed {id}"))?;
            if found.next().is_some() {
                return Err(format!("the Pyth Pro catalogue lists feed {id} twice"));
            }
            if !states.contains(&feed.state.as_str()) {
                return Err(format!(
                    "Pyth Pro feed {id} ({}) is {}, not {}",
                    feed.symbol,
                    feed.state,
                    states.join(" or ")
                ));
            }
            if feed.asset_type == "funding-rate" {
                return Err(format!(
                    "Pyth Pro feed {id} ({}) is a funding rate, which the recorder does not record",
                    feed.symbol
                ));
            }
            let min_channel = Channel::parse(&feed.min_channel).ok_or_else(|| {
                format!(
                    "Pyth Pro feed {id} has unknown min_channel {:?}",
                    feed.min_channel
                )
            })?;
            if !channel.is_supported_by(min_channel) {
                return Err(format!(
                    "Pyth Pro feed {id} ({}) is published no faster than {min_channel}, \
                     so it cannot be recorded on {channel}",
                    feed.symbol
                ));
            }
            let instrument = instrument_id(&feed.symbol)?;
            names.insert(&instrument, id)?;
            Ok(MarketDefinition {
                schema_version: DEFINITION_SCHEMA_VERSION,
                instrument,
                pyth_lazer_id: feed.pyth_lazer_id,
                symbol: feed.symbol.clone(),
                name: feed.name.clone(),
                description: feed.description.clone(),
                asset_type: feed.asset_type.clone(),
                instrument_type: feed.instrument_type.clone(),
                exponent: feed.exponent,
                quote_currency: feed.quote_currency.clone(),
                min_channel: feed.min_channel.clone(),
                channel: channel.as_str().to_owned(),
                min_publishers: feed.min_publishers,
                schedule: feed.schedule.clone(),
                corporate_actions: feed.corporate_actions.clone().filter(|actions| {
                    !actions.is_null() && actions.as_array().is_none_or(|a| !a.is_empty())
                }),
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "pyth_tests.rs"]
mod tests;
