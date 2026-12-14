# Market Data Venues

Each page covers one venue's public market data: what we record, how its
instrument IDs work, how its book and trades behave, and how to run its
recorder.

- How recorders are configured and run on a host:
  [Live Recording Setup](../../operations/recorder-setup/README.md).
- How segments are stored and replayed:
  [Market Data Storage and Replay Specification](../../reference/market-data-spec/README.md).

| Venue | Chain | Matching engine | Book granularity | Trades vs. book | Backfill | Simulatable | Order entry |
| --- | --- | --- | --- | --- | --- | --- | --- |
| [Kuru (KURU2)](kuru2.md) | Monad | N/A | Order by order | Atomic | Yes (RPC / ClickHouse) | Yes (OrderByOrder) | [Yes](../order-entry/kuru2.md) |
| [Perpl](perpl.md) | Monad | N/A | Order by order | Atomic | Yes (RPC) | Yes (OrderByOrder) | [Yes](../order-entry/perpl.md) |
| [Crystal](crystal.md) | Monad | N/A | Order by order | Atomic | Yes (RPC) | Yes (OrderByOrder) | [Yes](../order-entry/crystal.md) |
| [HelloTrade](hellotrade.md) | Monad | Tokyo | Levels (images) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/hellotrade.md) |
| [QFEX](qfex.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (500 ms snapshots) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/qfex.md) |
| [Travix](travix.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | No local cleaning | Live-only | Signals only | [Yes](../order-entry/travix.md) |
| [Uniswap v3 (UNIV3)](univ3.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | N/A | Levels (AMM curve) | Atomic | Yes (RPC) | Yes (CLMM) | [Yes](../order-entry/univ3.md) |
| [Uniswap v4 (UNIV4)](univ4.md) | Ethereum, Monad, HyperEVM, Base, Arbitrum One, Elysium | N/A | Levels (AMM curve) | Atomic | Yes (RPC) | Yes (CLMM) | [Yes](../order-entry/univ4.md) |
| [Aftermath Perps (AFPERPS)](aftermath-perps.md) | Sui | N/A | Order by order | Atomic | Yes (gRPC / GraphQL) | Yes (OrderByOrder) | [Yes](../order-entry/aftermath-perps.md) |
| [Extended](extended.md) | Starknet | Tokyo (AWS `ap-northeast-1`) | Levels (diffs + BBO) | No local cleaning | Live-only | Yes (Levels) | [Yes](../order-entry/extended.md) |
| [Hyperliquid](hyperliquid.md) | Hyperliquid | Tokyo (AWS `ap-northeast-1`, validators) | Levels (`l2` + `bbo`) | Book leads | Live-only | Yes (Levels) | [Yes](../order-entry/hyperliquid.md) |
| [Lighter](lighter.md) | Lighter | Tokyo | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/lighter.md) |
| [ATLAS](atlas.md) | Off-chain | Tokyo | Levels (diffs) | Not measured | Live-only | Signals only | [Yes](../order-entry/atlas.md) |
| [Based (Atlas)](based.md) | Zero | Tokyo | Levels (diffs) | Not measured | Live-only | Signals only | [Yes](../order-entry/based.md) |
| [Binance](binance.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/binance.md) |
| [Bitget](bitget.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | No |
| [Bybit](bybit.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/bybit.md) |
| [Crypto.com (CDC)](cdc.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | Trades lead | Live-only | Signals only | No |
| [Coinbase](coinbase.md) | Off-chain | N. Virginia (AWS `us-east-1`) | Levels (diffs) | No local cleaning | Live-only | Yes (Levels) | [Yes](../order-entry/coinbase.md) |
| [Gate](gate.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | Book leads | Live-only | Yes (Levels) | No |
| [Kraken](kraken.md) | Off-chain | London (Equinix) | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/kraken.md) |
| [KuCoin](kucoin.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | No local cleaning | Live-only | Signals only | No |
| [OKX](okx.md) | Off-chain | Tokyo (AWS `ap-northeast-1`) | Levels (diffs) | Trades lead | Live-only | Yes (Levels) | [Yes](../order-entry/okx.md) |
| [Polymarket](polymarket.md) | Polygon | London (AWS `eu-west-2`) | Levels (diffs) | Book leads | Live-only | Yes (Levels) | [Yes](../order-entry/polymarket.md) |
| [Upbit](upbit.md) | Off-chain | Seoul (AWS `ap-northeast-2`) | Levels (images) | No local cleaning | Live-only | Signals only | No |
| [NASDAQ](nasdaq.md) (via Databento) | Off-chain | Carteret, NJ (Equinix NY11) | Top of book, levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [NYSE](nyse.md) (via Databento) | Off-chain | Mahwah, NJ | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [NYSE Arca](arca.md) (via Databento) | Off-chain | Mahwah, NJ | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [Cboe BZX (BATS)](bats.md) (via Databento) | Off-chain | Secaucus, NJ (Equinix NY5) | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [Cboe EDGX](edgx.md) (via Databento) | Off-chain | Secaucus, NJ (Equinix NY5) | Levels, order by order | No local cleaning | Yes (Databento) | Signals only | No |
| [IEX](iex.md) (via Databento) | Off-chain | Weehawken, NJ (NJ2) | Top of book | No local cleaning | Yes (Databento) | Signals only | No |
| [Databento blended markets](databento.md) (`EQUS.MINI`) | Off-chain | N/A (blended) | Top of book | No local cleaning | Yes (Databento) | Signals only | No |
| [Pyth Pro](pyth.md) *(price feed)* | Off-chain | N/A | Top of book (aggregate, no sizes) | No trades | Yes (Pyth Pro) | Signals only | No |
| [Kuru](kuru.md) *(retired; archived data only)* | Monad | N/A | Order by order | Atomic | Archived only | Yes (OrderByOrder) | No |

*Matching engine locations reflect public venue documentation, AWS IP ranges, or latency probes and can change when exchanges migrate infrastructure. `N/A` marks on-chain venues, multi-venue composites, and price-feed aggregators.*
