# Paper Trade on Your Laptop

`monte paper` runs a strategy on live prices with simulated orders, called
**paper trading**. You can watch it quote, change it, and see what happens,
without a server, API keys, or money.

```sh
./monte paper
```

This opens `http://127.0.0.1:8788`. Press **Start**, and a starter strategy
begins quoting MON, Monad's token, against live Hyperliquid prices. Press Ctrl-C
in the terminal to stop everything.

It needs Python 3.10 or newer. The first run downloads monte's
[release binaries](../quickstart.md#release-binaries-or-your-own-build) (about
90 MB) and a [NATS](../operations/nats-server.md) server, which passes prices
between the local processes. If no release suits your machine, it compiles them
with Rust instead. `--build` always compiles.

## Read the page

- **Left:** [LiveViewer](live-viewer/README.md) shows each market's recent prices
  and its order book: the prices at which others offer to buy (blue) and sell
  (red). Your simulated orders appear in the **Orders** column.
- **Below it:** what happened to your orders, newest first. **Updates** lists every
  order placed, canceled, rejected or filled, with the reason for a rejection.
  **Fills** lists only the trades, with each one's fee and the position it left.
  Each keeps the latest 500, across restarts, until you reset.
  `post only would cross resting liquidity` is a normal rejection: the starter only
  places orders that wait in the book, and the price moved so that this one would
  have traded at once.
- **Top:** the strategy's **PnL** (profit and loss), its **position** (MON held,
  negative when short), its number of **fills** (simulated trades), and its
  **fair value**, the price it thinks MON is worth.
- **Right:** the strategy itself, as weights and as JSON.

## Change the strategy

The starter offers to buy a little below its fair value and to sell a little
above it. Its fair value is a weighted sum of three Signals:

| Signal | Weight | Meaning |
| --- | --- | --- |
| `hyperliquid_price` | 1 | Hyperliquid's price, leaning toward the side with less on offer |
| `coinbase_move` | 0.5 | Coinbase's price minus its recent average |
| `depth_lean` | 0.2 | How far the price for 100,000 MON is from `hyperliquid_price` |

For example, if Coinbase rises $0.00002 above its recent average, a weight of 0.5
raises the fair value by $0.00001. The strategy then bids higher, expecting
Hyperliquid to follow. Try 0, then 1, and compare.

`coinbase_move` uses the change in Coinbase's price, not the price itself. The two
venues' prices differ by a small lasting gap, and a strategy that averaged them
would keep trading one way because of it.

Edit a weight or the JSON, then press **Apply**. The strategy restarts and keeps
its position, but its averages start again. `quantity`, `baseline_edge_bps` and
the other settings are described under [Actors](../concepts/actors/README.md).

- **Stop** cancels the simulated orders and keeps the position for the next start.
  PnL does not count price changes while the strategy is stopped.
- **Reset PnL and position** starts over from zero and clears the order list.
- **Restore starter** brings back the starter's JSON.

## What the results mean

A few minutes of profit says little: it is often the price moving in favor of
whatever the strategy happened to hold. Compare strategies over days, using
[markouts](post-trade-analysis.md#fill-edge-vs-markouts), which measure the price
move after each fill.

Simulated fills are estimates:

- Your orders do not affect other traders, as real ones would.
- Orders and cancels take 400 ms. Your real delay may differ.
- Fees are the venue's lowest-volume tier. Funding payments, which holders of a
  perpetual future pay each other, are not included.
- A laptop that sleeps or loses its connection stops getting prices.

`monte paper` cannot place real orders. To trade live, see
[Running Live Strategies](../operations/live-strategies.md).

## Limits and files

It trades only `HYPERLIQUID.MONUSDCP`, and Signals can also read
`COINBASE.MONUSD`. Everything it writes is in `~/monte-paper`, or the directory
passed as `--data-dir`:

| Path | Contents |
| --- | --- |
| `strategy.json` | The strategy you last started |
| `market_data/` | Recorded prices, which you can [replay](build-a-strategy.md) |
| `runs/` | Each run's config, orders, and fills |
| `logs/` | Output of the background processes |

Recordings grow for as long as it runs. Delete old ones when you no longer need
them.
