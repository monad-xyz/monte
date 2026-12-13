use super::*;

fn level(price: f64, size: f64) -> Level {
    Level { price, size }
}

fn updates(kind: LevelEventKind) -> Vec<MarketDataUpdate> {
    LevelEvent {
        timestamp_ns: 1,
        venue_timestamp_ns: None,
        kind,
    }
    .into_updates(InstrumentId::from("TEST.MONUSD"))
    .unwrap()
}

#[test]
fn snapshot_replays_as_the_venue_sent_it() {
    let updates = updates(LevelEventKind::Snapshot {
        bids: vec![level(99.0, 2.0), level(100.0, 1.0)],
        asks: vec![level(102.0, 4.0), level(101.0, 3.0)],
    });
    let snapshot = updates[0]
        .as_book_snapshot()
        .unwrap_or_else(|| panic!("expected snapshot, got {:?}", updates[0]));
    // As live: aggregate levels in the venue's order, which the feed sorts.
    assert_eq!(
        snapshot.bids,
        vec![
            FeedBookLevel::aggregate(99.0, 2.0),
            FeedBookLevel::aggregate(100.0, 1.0)
        ]
    );
    assert_eq!(
        snapshot.asks,
        vec![
            FeedBookLevel::aggregate(102.0, 4.0),
            FeedBookLevel::aggregate(101.0, 3.0)
        ]
    );
}

#[test]
fn l2_update_replays_the_quantity_after_and_nothing_else() {
    let updates = updates(LevelEventKind::L2Update {
        changes: vec![
            LevelChange {
                side: Side::Buy,
                price: 99.0,
                size: 5.0,
            },
            LevelChange {
                side: Side::Sell,
                price: 102.0,
                size: 0.0,
            },
        ],
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(
        updates[0].as_multi_level_book_update().unwrap().updates,
        vec![
            BookUpdate::new(1, Side::Buy, 99.0, 0.0, 5.0),
            BookUpdate::new(1, Side::Sell, 102.0, 0.0, 0.0),
        ]
    );
}

#[test]
fn l2_update_with_no_changes_emits_no_updates() {
    assert!(
        updates(LevelEventKind::L2Update {
            changes: Vec::new(),
        })
        .is_empty()
    );
}

#[test]
fn trade_with_no_price_or_size_emits_no_updates() {
    assert!(
        updates(LevelEventKind::Trade {
            side: Side::Buy,
            price: 0.0,
            size: 0.0,
            book_trade: true,
            extra: Default::default(),
        })
        .is_empty()
    );
}

#[test]
fn trade_that_did_not_print_on_the_book_emits_no_updates() {
    assert!(
        updates(LevelEventKind::Trade {
            side: Side::Buy,
            price: 101.0,
            size: 3.0,
            book_trade: false,
            extra: Default::default(),
        })
        .is_empty()
    );
}

fn empty_archived_trade(side: ArchivedSide, trade_type: Option<ArchivedTradeType>) -> ArchivedPayload {
    ArchivedPayload::Trade {
        side,
        price: 101.0,
        size: 3.0,
        trade_type,
        taker_order_id: None,
        maker_order_id: None,
        block_trade: None,
        rpi: None,
        count: None,
        tx_hash: None,
        is_maker_ask: None,
        ask_account_id: None,
        bid_account_id: None,
        ask_order_id: None,
        bid_order_id: None,
    }
}

#[test]
fn an_archived_trade_type_decides_whether_a_trade_printed() {
    let book_trade = |kind: Option<&str>| {
        let payload = empty_archived_trade(ArchivedSide::Buy, kind.map(archived_trade_type));
        match event_kind(&archive(ArchivedTradeSide::Aggressor), &payload) {
            LevelEventKind::Trade { book_trade, .. } => book_trade,
            _ => panic!("expected a trade"),
        }
    };
    // An archive from before the recorder wrote a trade type.
    assert!(book_trade(None));
    assert!(book_trade(Some("MARKET")));
    assert!(!book_trade(Some("NA")));
    assert!(!book_trade(Some("INSURANCE_FUND")));
    assert!(!book_trade(Some("ADL")));
}

#[test]
fn a_venue_with_no_book_trade_type_keeps_every_trade() {
    // Lighter archives `tradeType` values such as `liquidation`; reading one
    // as Binance's would drop the trade.
    let payload = empty_archived_trade(
        ArchivedSide::Buy,
        Some(archived_trade_type("liquidation")),
    );
    match event_kind(&archive_without_a_book_trade_type(), &payload) {
        LevelEventKind::Trade { book_trade, .. } => assert!(book_trade),
        other => panic!("expected a trade, got {other:?}"),
    }
}

#[test]
fn a_trade_type_too_long_to_hold_inline_matches_nothing() {
    assert!(!archived_trade_type(&"M".repeat(64)).matches("MARKET"));
    assert!(!archived_trade_type(&"MARKET".repeat(8)).matches("MARKET"));
}

/// An archived trade type as the Avro decoder hands it over: an Avro string.
fn archived_trade_type(kind: &str) -> ArchivedTradeType {
    let value: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
        serde::de::IntoDeserializer::into_deserializer(kind);
    ArchivedTradeType::deserialize(value).unwrap()
}

fn trade(side: ArchivedSide) -> ArchivedPayload {
    empty_archived_trade(side, None)
}

fn archive(trade_side: ArchivedTradeSide) -> LevelArchive {
    LevelArchive {
        trade_side,
        book_trade_type: Some("MARKET"),
        seeds_from_snapshot: false,
    }
}

/// A venue whose archived `tradeType` says nothing about whether the trade
/// printed on the book, as Lighter's does not.
fn archive_without_a_book_trade_type() -> LevelArchive {
    LevelArchive {
        trade_side: ArchivedTradeSide::Aggressor,
        book_trade_type: None,
        seeds_from_snapshot: false,
    }
}

#[test]
fn trade_keeps_an_archived_aggressor_side() {
    let kind = event_kind(
        &archive(ArchivedTradeSide::Aggressor),
        &trade(ArchivedSide::Sell),
    );
    assert!(matches!(
        kind,
        LevelEventKind::Trade {
            side: Side::Sell,
            price: 101.0,
            size: 3.0,
            book_trade: true,
            ..
        }
    ));
}

#[test]
fn trade_inverts_an_archived_maker_side() {
    // A resting sell was lifted: the aggressor bought.
    let kind = event_kind(
        &archive(ArchivedTradeSide::Maker),
        &trade(ArchivedSide::Sell),
    );
    assert!(matches!(
        kind,
        LevelEventKind::Trade {
            side: Side::Buy,
            ..
        }
    ));
    let kind = event_kind(
        &archive(ArchivedTradeSide::Maker),
        &trade(ArchivedSide::Buy),
    );
    assert!(matches!(
        kind,
        LevelEventKind::Trade {
            side: Side::Sell,
            ..
        }
    ));
}

#[test]
fn updates_carry_the_venue_time_of_their_row() {
    let updates = LevelEvent {
        timestamp_ns: 10,
        venue_timestamp_ns: Some(7),
        kind: LevelEventKind::L2Update {
            changes: vec![LevelChange {
                side: Side::Buy,
                price: 100.0,
                size: 1.0,
            }],
        },
    }
    .into_updates(InstrumentId::from("TEST.MONUSD"))
    .unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].timestamp(), 10);
    assert_eq!(updates[0].header.venue_timestamp_ns, Some(7));
}

/// A recorder writes its receive time as the venue time when the venue sent
/// none, as on its own minute images.
#[test]
fn a_venue_time_equal_to_the_receive_time_is_no_venue_time() {
    assert_eq!(super::super::venue_time(5, 5), None);
    assert_eq!(super::super::venue_time(4, 5), Some(4));
    assert_eq!(super::super::venue_time(6, 5), Some(6));
}

#[test]
fn archived_coinbase_and_lighter_trade_metadata_decode_into_venue_variants() {
    let cb_payload = ArchivedPayload::Trade {
        side: ArchivedSide::Buy,
        price: 0.04,
        size: 100.0,
        trade_type: None,
        taker_order_id: Some(ArchivedUuidU128::from_str_inline(
            "550e8400-e29b-41d4-a716-446655440000",
        )),
        maker_order_id: Some(ArchivedUuidU128::from_str_inline(
            "11111111-2222-3333-4444-555555555555",
        )),
        block_trade: None,
        rpi: None,
        count: None,
        tx_hash: None,
        is_maker_ask: None,
        ask_account_id: None,
        bid_account_id: None,
        ask_order_id: None,
        bid_order_id: None,
    };
    let cb_kind = event_kind(&archive_without_a_book_trade_type(), &cb_payload);
    let cb_updates = LevelEvent {
        timestamp_ns: 10,
        venue_timestamp_ns: None,
        kind: cb_kind,
    }
    .into_updates(InstrumentId::from("COINBASE.MONUSD"))
    .unwrap();
    assert_eq!(cb_updates.len(), 1);
    match &cb_updates[0].payload {
        monte_feed::MarketDataUpdatePayload::PublicTrade(monte_feed::PublicTradeUpdate::Coinbase(
            cb,
        )) => {
            assert_eq!(
                cb.taker_order_id,
                Some(0x550e_8400_e29b_41d4_a716_4466_5544_0000)
            );
            assert_eq!(
                cb.maker_order_id,
                Some(0x1111_1111_2222_3333_4444_5555_5555_5555)
            );
        }
        other => panic!("expected Coinbase public trade, got {other:?}"),
    }

    let lighter_hex = format!("de{}ad", "00".repeat(38));
    let lt_payload = ArchivedPayload::Trade {
        side: ArchivedSide::Sell,
        price: 0.04,
        size: 50.0,
        trade_type: None,
        taker_order_id: None,
        maker_order_id: None,
        block_trade: None,
        rpi: None,
        count: None,
        tx_hash: Some(ArchivedHex40::from_str_inline(&lighter_hex)),
        is_maker_ask: Some(false),
        ask_account_id: Some(11),
        bid_account_id: Some(22),
        ask_order_id: Some(101),
        bid_order_id: Some(202),
    };
    let lt_kind = event_kind(&archive_without_a_book_trade_type(), &lt_payload);
    let lt_updates = LevelEvent {
        timestamp_ns: 20,
        venue_timestamp_ns: None,
        kind: lt_kind,
    }
    .into_updates(InstrumentId::from("LIGHTER.MONUSDCP"))
    .unwrap();
    assert_eq!(lt_updates.len(), 1);
    match &lt_updates[0].payload {
        monte_feed::MarketDataUpdatePayload::PublicTrade(monte_feed::PublicTradeUpdate::Lighter(
            lt,
        )) => {
            let mut expected = [0u8; 40];
            expected[0] = 0xde;
            expected[39] = 0xad;
            assert_eq!(lt.tx_hash, Some(expected));
            assert_eq!(lt.is_maker_ask, Some(false));
            assert_eq!(lt.ask_account_id, Some(11));
            assert_eq!(lt.bid_account_id, Some(22));
            assert_eq!(lt.ask_order_id, Some(101));
            assert_eq!(lt.bid_order_id, Some(202));
        }
        other => panic!("expected Lighter public trade, got {other:?}"),
    }
}

#[test]
fn archived_bybit_and_okx_trade_metadata_decode_into_venue_variants() {
    let bybit_payload = ArchivedPayload::Trade {
        side: ArchivedSide::Buy,
        price: 0.04,
        size: 120.0,
        trade_type: None,
        taker_order_id: None,
        maker_order_id: None,
        block_trade: Some(true),
        rpi: Some(false),
        count: None,
        tx_hash: None,
        is_maker_ask: None,
        ask_account_id: None,
        bid_account_id: None,
        ask_order_id: None,
        bid_order_id: None,
    };
    let bybit_kind = event_kind(&archive_without_a_book_trade_type(), &bybit_payload);
    let bybit_updates = LevelEvent {
        timestamp_ns: 30,
        venue_timestamp_ns: None,
        kind: bybit_kind,
    }
    .into_updates(InstrumentId::from("BYBIT.MONUSDTP"))
    .unwrap();
    assert_eq!(bybit_updates.len(), 1);
    match &bybit_updates[0].payload {
        monte_feed::MarketDataUpdatePayload::PublicTrade(monte_feed::PublicTradeUpdate::Bybit(
            b,
        )) => {
            assert_eq!(b.block_trade, Some(true));
            assert_eq!(b.rpi, Some(false));
        }
        other => panic!("expected Bybit public trade, got {other:?}"),
    }

    let okx_payload = ArchivedPayload::Trade {
        side: ArchivedSide::Sell,
        price: 0.04,
        size: 80.0,
        trade_type: None,
        taker_order_id: None,
        maker_order_id: None,
        block_trade: None,
        rpi: None,
        count: Some(5),
        tx_hash: None,
        is_maker_ask: None,
        ask_account_id: None,
        bid_account_id: None,
        ask_order_id: None,
        bid_order_id: None,
    };
    let okx_kind = event_kind(&archive_without_a_book_trade_type(), &okx_payload);
    let okx_updates = LevelEvent {
        timestamp_ns: 40,
        venue_timestamp_ns: None,
        kind: okx_kind,
    }
    .into_updates(InstrumentId::from("OKX.MONUSDTP"))
    .unwrap();
    assert_eq!(okx_updates.len(), 1);
    match &okx_updates[0].payload {
        monte_feed::MarketDataUpdatePayload::PublicTrade(monte_feed::PublicTradeUpdate::Okx(o)) => {
            assert_eq!(o.count, Some(5));
        }
        other => panic!("expected OKX public trade, got {other:?}"),
    }
}
