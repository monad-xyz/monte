use super::*;
use std::collections::BTreeMap;

/// A trimmed copy of `GET /v1/symbols` from 9 Dec 2026: the feeds the docs
/// name, plus the symbols whose spelling is awkward for the naming rule.
fn catalogue() -> Vec<CatalogueFeed> {
    serde_json::from_str(include_str!("testdata/pyth_symbols.json")).unwrap()
}

fn resolve_one(id: u32, channel: Channel) -> Result<MarketDefinition, String> {
    resolve(&[id], &catalogue(), channel).map(|mut definitions| definitions.remove(0))
}

/// Every name the docs and the services config use stays as it is. Add a
/// line for every feed recorded.
#[test]
fn recorded_feeds_keep_their_names() {
    for (id, channel, instrument) in [
        (346, Channel::FixedRate200Ms, "PYTH.METAL.XAUUSD"),
        (172, Channel::FixedRate200Ms, "PYTH.CRYPTO.XAUTUSD"),
        (3153, Channel::FixedRate200Ms, "PYTH.METAL.INDEX.GOLDUSD"),
        (1398, Channel::FixedRate200Ms, "PYTH.EQUITY.US.SPYUSD"),
        (1363, Channel::FixedRate200Ms, "PYTH.EQUITY.US.QQQUSD"),
        (1314, Channel::FixedRate200Ms, "PYTH.EQUITY.US.NVDAUSD"),
        (1435, Channel::FixedRate200Ms, "PYTH.EQUITY.US.TSLAUSD"),
        (327, Channel::FixedRate200Ms, "PYTH.FX.EURUSD"),
        (1, Channel::FixedRate200Ms, "PYTH.CRYPTO.BTCUSD"),
    ] {
        assert_eq!(
            resolve_one(id, channel).unwrap().instrument,
            instrument,
            "{id}"
        );
    }
}

#[test]
fn awkward_symbols_get_names_of_their_own() {
    for (symbol, instrument) in [
        ("Crypto.USD0++/USD", "PYTH.CRYPTO.USD0PLUSPLUSUSD"),
        ("Crypto.USD0/USD", "PYTH.CRYPTO.USD0USD"),
        ("Crypto.USD*/USD", "PYTH.CRYPTO.USDSTARUSD"),
        ("Equity.US.BRK-A/USD", "PYTH.EQUITY.US.BRKAUSD"),
        ("Equity.US.BRK-B/USD", "PYTH.EQUITY.US.BRKBUSD"),
        ("Equity.JP.1321-JP/JPY", "PYTH.EQUITY.JP.1321JPJPY"),
        ("Commodities.RSK6/USc", "PYTH.COMMODITIES.RSK6USC"),
        ("Crypto.FLP-1/USD.RR", "PYTH.CRYPTO.FLP1USD.RR"),
        ("Crypto.Index.SSI", "PYTH.CRYPTO.INDEX.SSI"),
        ("FX.USD/GBP", "PYTH.FX.USDGBP"),
    ] {
        assert_eq!(instrument_id(symbol).unwrap(), instrument, "{symbol}");
    }
}

/// Every name is uppercase letters and digits between dots, as every
/// instrument symbol must be.
#[test]
fn names_use_only_letters_digits_and_dots() {
    for feed in catalogue() {
        let Ok(instrument) = instrument_id(&feed.symbol) else {
            continue;
        };
        let (venue, rest) = instrument.split_once('.').unwrap();
        assert_eq!(venue, VENUE);
        for part in rest.split('.') {
            assert!(
                crate::market_rest::is_symbol(part),
                "{} -> {instrument}",
                feed.symbol
            );
        }
    }
}

#[test]
fn the_rule_is_injective_over_the_sample() {
    assert_injective(&catalogue());
}

fn assert_injective(feeds: &[CatalogueFeed]) {
    let mut names: BTreeMap<String, &str> = BTreeMap::new();
    for feed in feeds {
        if let Ok(instrument) = instrument_id(&feed.symbol)
            && let Some(other) = names.insert(instrument.clone(), &feed.symbol)
        {
            panic!("{other} and {} are both {instrument}", feed.symbol);
        }
    }
}

/// Runs the rule over Pyth's live catalogue (no key needed):
/// `cargo test -p monte-venues pyth -- --ignored`.
#[tokio::test]
#[ignore = "fetches the live Pyth Pro catalogue"]
async fn the_rule_is_injective_over_the_live_catalogue() {
    let feeds: Vec<CatalogueFeed> = crate::market_rest::get_json(
        &reqwest::Client::new(),
        "Pyth Pro",
        "https://pyth.dourolabs.app/v1/symbols",
    )
    .await
    .unwrap();
    assert!(feeds.len() > 1000, "{}", feeds.len());
    assert_injective(&feeds);
}

#[test]
fn a_name_that_reads_as_a_perp_is_refused() {
    let error = resolve_one(1516, Channel::FixedRate200Ms).unwrap_err();
    assert!(error.contains("reads as a perpetual"), "{error}");
}

#[test]
fn a_definition_records_the_feed_and_channel() {
    let definition = resolve_one(346, Channel::FixedRate200Ms).unwrap();
    assert_eq!(definition.schema_version, DEFINITION_SCHEMA_VERSION);
    assert_eq!(definition.pyth_lazer_id, 346);
    assert_eq!(definition.symbol, "Metal.XAU/USD");
    assert_eq!(definition.asset_type, "metal");
    assert_eq!(definition.exponent, -3);
    assert_eq!(definition.quote_currency.as_deref(), Some("USD"));
    assert_eq!(definition.channel, "fixed_rate@200ms");
    assert_eq!(definition.min_channel, "fixed_rate@200ms");
    assert_eq!(definition.instrument_symbol(), "METAL.XAUUSD");
    assert_eq!(definition.market_dir(), "346");
    assert!(
        definition
            .schedule
            .as_deref()
            .unwrap()
            .starts_with("America/New_York;")
    );
    assert_eq!(definition.corporate_actions, None);
    // A definition round-trips, and a reader refuses a field it does not know.
    let json = serde_json::to_value(&definition).unwrap();
    assert!(json.get("corporate_actions").is_none());
    assert_eq!(
        serde_json::from_value::<MarketDefinition>(json.clone()).unwrap(),
        definition
    );
    let mut extra = json;
    extra["unknown"] = serde_json::json!(1);
    assert!(serde_json::from_value::<MarketDefinition>(extra).is_err());
}

#[test]
fn a_definition_keeps_corporate_actions() {
    let definition = resolve_one(961, Channel::FixedRate200Ms).unwrap();
    let actions = definition.corporate_actions.unwrap();
    assert_eq!(actions[0]["event_type"], "SPLIT");
}

#[test]
fn an_unknown_feed_is_refused() {
    let error = resolve_one(99_999_999, Channel::FixedRate200Ms).unwrap_err();
    assert_eq!(error, "Pyth Pro lists no feed 99999999");
}

#[test]
fn a_feed_that_is_not_stable_is_refused() {
    let error = resolve_one(1521, Channel::FixedRate200Ms).unwrap_err();
    assert!(error.contains("is inactive, not stable"), "{error}");
}

/// History is read for the range asked for, when a feed inactive today may
/// have been live; one that is not yet live has none.
#[test]
fn history_may_be_read_for_a_feed_that_is_inactive_today() {
    let catalogue = catalogue();
    let definition = resolve_for_history(&[1521], &catalogue, Channel::FixedRate200Ms)
        .unwrap()
        .remove(0);
    assert_eq!(definition.pyth_lazer_id, 1521);
    let mut coming = catalogue.clone();
    coming
        .iter_mut()
        .find(|feed| feed.pyth_lazer_id == 1521)
        .unwrap()
        .state = "coming_soon".to_owned();
    let error = resolve_for_history(&[1521], &coming, Channel::FixedRate200Ms).unwrap_err();
    assert!(error.contains("not stable or inactive"), "{error}");
}

#[test]
fn a_funding_rate_is_refused() {
    let error = resolve_one(112, Channel::FixedRate200Ms).unwrap_err();
    assert!(error.contains("funding rate"), "{error}");
}

/// SPY is published no slower than 50 ms, so it records on 50 ms and slower,
/// never faster.
#[test]
fn a_channel_faster_than_the_feed_is_refused() {
    for channel in [
        Channel::FixedRate50Ms,
        Channel::FixedRate200Ms,
        Channel::FixedRate1000Ms,
    ] {
        assert!(resolve_one(1398, channel).is_ok(), "{channel}");
    }
    let error = resolve_one(346, Channel::FixedRate50Ms).unwrap_err();
    assert!(
        error.contains(
            "no faster than fixed_rate@200ms, so it cannot be recorded on fixed_rate@50ms"
        ),
        "{error}"
    );
    assert!(resolve_one(346, Channel::RealTime).is_err());
    assert!(resolve_one(1, Channel::RealTime).is_ok());
}

#[test]
fn a_feed_listed_twice_in_the_catalogue_is_refused() {
    let mut feeds = catalogue();
    let copy = feeds
        .iter()
        .find(|f| f.pyth_lazer_id == 346)
        .unwrap()
        .clone();
    feeds.push(copy);
    let error = resolve(&[346], &feeds, Channel::FixedRate200Ms).unwrap_err();
    assert!(error.contains("twice"), "{error}");
}

#[test]
fn one_feed_resolved_twice_is_refused() {
    let error = resolve(&[346, 346], &catalogue(), Channel::FixedRate200Ms).unwrap_err();
    assert!(error.contains("would both be PYTH.METAL.XAUUSD"), "{error}");
}

#[test]
fn channels_parse_and_rank_fastest_first() {
    let all = [
        Channel::RealTime,
        Channel::FixedRate50Ms,
        Channel::FixedRate200Ms,
        Channel::FixedRate1000Ms,
    ];
    for channel in all {
        assert_eq!(Channel::parse(channel.as_str()), Some(channel));
    }
    assert!(all.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(Channel::parse("fixed_rate@100ms"), None);
    assert_eq!(Channel::DEFAULT, Channel::FixedRate200Ms);
}

#[test]
fn the_venue_is_named_and_archived_as_documented() {
    assert!(is_venue("PYTH"));
    assert!(!is_venue("pyth"));
    assert_eq!(ARCHIVE_DIR, "pyth");
    assert_eq!(EVENTS_STREAM, "events");
}
