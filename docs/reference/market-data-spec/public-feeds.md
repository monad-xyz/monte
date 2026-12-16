# Public Websocket Feeds

How the CDC, Hyperliquid, Coinbase, Kraken, Polymarket, and Upbit recorders lay
out their segments. Read the [spec overview](README.md) first for the replay
contract and clocks. How replay normalizes each venue's rows is on its page:
[CDC](../../venues/market-data/cdc.md),
[Hyperliquid](../../venues/market-data/hyperliquid.md),
[Coinbase](../../venues/market-data/coinbase.md),
[Kraken](../../venues/market-data/kraken.md),
[Polymarket](../../venues/market-data/polymarket.md), and
[Upbit](../../venues/market-data/upbit.md).

## Shared Layout

All six write one event stream as Avro OCF files:

```text
data/
  <venue>/
    events/
      <market>/            cdc: <instrument_name>, e.g. BTC_USD or BTCUSD-PERP;
        YYYY/                hyperliquid: <coin>; coinbase: <product_id>;
          MM/                kraken: <pair with - for />, e.g. USDC-USD;
            DD/              polymarket: <token_id>; upbit: <market>, e.g. KRW-BTC
              <segment_start_ns>.avro
              <segment_start_ns>_<segment_end_ns>.avro
```

- **The first segment** of a run starts at the recording start.
- **Later segments** cut over at even `SEGMENT_SECONDS` boundaries (default
  900) from the Unix epoch, such as `:00`, `:15`, `:30`, without closing the
  websocket. So the first file after a start can be shorter than the interval.
- **Naming:** a file is created as `<segment_start_ns>.avro` and renamed to
  `<segment_start_ns>_<segment_end_ns>.avro` when closed, ending at the window
  boundary or, for a run's last file, at the recorder's stop. See
  [File names and discovery](README.md#file-names-and-discovery).

| Venue | Schema |
| --- | --- |
| Coinbase | [coinbase_market_event.avsc](../../../crates/market_data/schemas/coinbase_market_event.avsc) |
| CDC | [cdc_market_event.avsc](../../../crates/market_data/schemas/cdc_market_event.avsc) |
| Hyperliquid | [hyperliquid_market_event.avsc](../../../crates/market_data/schemas/hyperliquid_market_event.avsc) |
| Kraken | [kraken_market_event.avsc](../../../crates/market_data/schemas/kraken_market_event.avsc) |
| Polymarket | [polymarket_market_event.avsc](../../../crates/market_data/schemas/polymarket_market_event.avsc) |
| Upbit | [upbit_market_event.avsc](../../../crates/market_data/schemas/upbit_market_event.avsc) |
