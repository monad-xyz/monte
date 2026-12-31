# Paper Trade on Your Laptop

`monte paper` runs a strategy on live prices with simulated orders, called
**paper trading**. You can watch it quote, change it, and see what happens,
without a server, API keys, or money.

```sh
./monte paper
```

This opens `http://127.0.0.1:8788`. On your first visit, **Watch** shows live
markets. To try simulated orders, select **Strategies** and press **Start**.
A starter strategy begins quoting MON, Monad's token, against live Lighter
prices. Press Ctrl-C in the terminal to stop everything.

It needs Python 3.10 or newer. The first run downloads monte's
[release binaries](../quickstart.md#release-binaries-or-your-own-build) (about
90 MB) and a [NATS](../operations/nats-server.md) server, which passes prices
between the local processes. If no release suits your machine, it compiles them
with Rust instead. `--build` always compiles.

## Watch live prices

You can watch prices without starting a strategy. For example, to compare
the price of Bitcoin in US dollars on two venues, follow these steps.

1. Select **Watch**, then **+ New list**. Enter `BTC` and press **Create**.
2. Select **+ Add market** or press **⌘K** on macOS or **Ctrl K** elsewhere.
   Search for `KRAKEN.BTCUSD` and select it. Repeat for `COINBASE.BTCUSD`.
3. Select **Charts** to see the best bid (blue) and best ask (red). Each
   line stays flat until the next sample shows a different price. Move the
   pointer over the chart to read both prices. The number above the chart
   is their midpoint. The spread is the difference between the ask and bid,
   in basis points (one basis point is 0.01% of the midpoint).
4. Select **Compare** to plot percentage changes from the first shared
   sample in the selected time window. To inspect quantities at individual
   prices, select **Books**.

Drag a card header to move the market, or focus the header and press
**Alt** and an arrow key. Select **×** to remove a market. The strategy
keeps its own feeds when you change the watchlist. The active watchlist
can also keep a recorder running after you stop a strategy.

Paper saves the lists, market order, layout and time window on this computer.
Tabs connected to the same Paper server share the active list. The browser
remembers the last workspace. Each tab collects up to 30 minutes of chart
samples for the active list and keeps them on reload if browser storage
permits. Gaps indicate periods without samples.

## Read the Strategies page

- **Live markets:** [LiveViewer](live-viewer/README.md) shows each market's recent prices
  and its order book: the prices at which others offer to buy (blue) and sell
  (red). Your simulated orders appear in the **Orders** column.
- **Strategy log:** LiveViewer opens the log beside the order books. **Updates**
  shows all events. Select **Fills** for individual trades or **Problems** for
  warnings and errors.
- **Order history** below the viewer shows the last 500 updates and fills across runs until you reset. Select **Fills** to see fees and positions.
- **Top:** the strategy's **PnL** (profit and loss), its **position** (quantity held,
  negative when short), its number of **fills** (simulated trades), and its
  **fair value**, the estimated price of the traded instrument.
- **Paper strategies:** select a row and press **Edit** to open the
  **Strategy editor** over the page.

## Watch live Signal values

Open **Strategies**, select **MON · Simple Microprice**, and press **Start**.
Press **Edit** while it runs. Follow the Quoter's valuation arrow to the
Microprice block. It estimates a price from the best bid and ask and the
quantity on each side. A smaller quantity on the ask side moves the estimate
closer to the ask. See [Microprice](../signals/microprice.md) for the formula.

Paper checks the running engine once per second. Point to a reading for
more detail. Short events such as clock ticks can occur between updates.

| Label | Meaning |
| --- | --- |
| Live | The latest valid value from the running strategy. Zero is a valid reading. |
| Invalid | Check the indicated feed or input. If the engine gives no specific cause, Paper suggests a check. |
| Draft | The block or an input differs from the running strategy. Undo the change or close the editor and select **Apply**. |
| Waiting for status | Paper has no recent update from the bot. It hides values after five seconds. |
| Values unavailable | The running binaries did not report Signal values. Restart with `./monte paper --build` to build this checkout. |

## Compare the MON examples

Both saved examples quote `LIGHTER.MONUSDCP` with the same Quoter settings.
Paper adds them once. You can edit, clone or rename either example.
The **Starter** strategy remains available through **Restore starter**.

**MON · Fitted fair value** estimates the Lighter Microprice one second
ahead. It starts at the Lighter midpoint, halfway between the best bid and
ask, then adds three weighted price differences.

| Input | Calculation | Weight |
| --- | --- | ---: |
| `book_lean` | Lighter Microprice minus Lighter midpoint | 0.88724922 |
| `depth_lean` | Mean buy and sell price for 100,000 MON minus Lighter midpoint | 0.07829275 |
| `relative_move` | Coinbase midpoint minus Lighter midpoint, less the exponential moving average of that gap | 0.07044366 |

The depth calculation uses orders within 200 basis points (2%) of each
side's best price. The average updates every half second with a length of
60 ticks. A persistent price gap between the venues then has less influence
than a recent change in the gap.

### How the weights were fitted

Monte v0.16.0 replayed recorded Lighter and Coinbase prices at 100 ms
sample intervals. The target was the next second's Lighter Microprice
minus the current Lighter midpoint. All three inputs and the target were
divided by that midpoint and multiplied by 10,000 to express them in basis
points. Ordinary least squares fitted the three weights without an intercept.
Only the valuation weights were fitted.

The fit used 112,369 valid samples on December 30, 2026 UTC, with 11,238
non-overlapping one-second windows. The test used 65,535 valid samples on
December 31 with 6,556 non-overlapping windows. Each replay started with
55 seconds of warmup. More than a minute separated training and test samples.

The training replays ran from 20:11–20:49, 20:51–21:25, 21:26–22:03,
22:34–23:40 and 23:42–23:59 UTC. The test replays ran from 00:00–01:02,
01:04–01:15, 01:17–01:21 and 01:23–01:59 UTC. These times include warmup.
The recordings are local and are not distributed with Monte.

| Held-out result | Simple Microprice | Fitted fair value |
| --- | ---: | ---: |
| Forward R² relative to predicting the current midpoint | 0.5534 | 0.5656 |
| Simulated fills | 91 | 88 |
| Simulated profit after fees (USDC) | 4.59 | 2.24 |
| Net one-second markout (basis points) | −3.48 | −3.64 |

The fitted price had 2.7% less mean squared prediction error. The simple
strategy earned more in this short simulation. Each of four test intervals
started flat. Both used 400 ms delays, Lighter Premium fees and the Lighter
Microprice excluding own orders for profit and [markouts](post-trade-analysis.md#fill-edge-vs-markouts).
One fill per strategy lacked a one-second mark. Most fills came from the
book crossing a simulated order. The results depend on the fill model and
cover less than two hours of test data. Use the examples to study how
forecasts and execution interact.

## Quote another instrument

To try Bitcoin perpetual futures on Extended, open **Strategies** and select
**New strategy**. Search for `EXTENDED.BTCUSDCP`. Enter a name and an order
quantity, for example `0.001` BTC. Select **Create** to inspect the strategy
before you run it.

The Quoter uses one Signal, the Microprice of the selected order book.
The Microprice estimates the price from the best bid and ask and their quantities.
Close the editor and press **Start** or **Apply**. The bot needs a full order
book before it can quote. On Extended this can take a minute.

The **New strategy** list includes markets with simulation settings from
public listings. Paper uses the venue's price increment and quantity step.
Check the minimum order value when you choose a quantity. Multiply the
quantity by the current price to estimate the order value.
For Hyperliquid perpetuals, Paper fixes the price increment at the value
calculated when it loads the market list.

All Actors in a strategy must trade the same instrument. You can change
an Actor's instrument in the editor. This adds the feed and preserves the
other settings. Check the order quantity, price Signals and any explicit
profit and loss mark before you apply the change.

## Save and switch strategies

Select a row in **Paper strategies**. You can keep the current strategy running
while you prepare another one.

- **Edit** opens the selected strategy in the editor. **Close** hides the editor.
  The browser tab keeps unsaved changes for each row until you leave the page.
- **Clone** saves a copy of the selected row, including its unsaved edits.
  Monte selects the new row and opens it in the editor. For example, cloning
  **Starter** twice creates **Starter copy** and **Starter copy 2**.
- **Import JSON** opens a Monte strategy file from your computer. Give it a
  unique name and press **Create**. Monte checks the strategy before saving it.
- **Save** updates a named copy. **Save as** gives the session settings a name.

Press **Start** or **Apply** to run the selected row. Only one strategy runs at
a time. Paper keeps the position, profit and loss, and fill count for each
instrument during the session. Returning to an instrument restores its totals.
**Reset PnL and position** clears the totals for the current instrument.

## Follow the blocks

Press **Edit** and start with the **Strategy** block. Each Actor inside it
decides which orders to place. A Signal calculates a value the Actor or
another Signal can use. An arrow points from an input to the Signal that
supplies its value. Several arrows can point to the same Signal.
Select the box with an outward arrow in a block header or beside a Constant
to open its documentation in a new tab.

In **Starter**, follow the green dot next to the Quoter's `valuation` to
`fair_value`. Each row of this **LinearCombination** pairs a weight with
a Signal. Change the weight beside `coinbase_move` from 0.5 to 0 to remove
its effect. **Last change** shows the old and new values (0.5 → 0).
Use **Undo** and **Redo** to move backward and forward through changes in
either view. The counter shows your position in the history. A new edit
after **Undo** clears the later changes. Closing the editor clears the
history. To remove a row, use the minus button.

Select **Add Feed** and search for a market in the **Strategy** block.
You can also select an instrument directly in a Signal. For example, select
`KRAKEN.BTCUSD` in a **Midpoint** to follow the Bitcoin price in US dollars.
Paper adds the feed if it is missing.
**Undo** reverses both changes together. Paper also adds missing feeds
when you leave the JSON field or import a strategy. Existing feeds keep
their settings. Use **−** to remove a feed that no Actor or Signal uses.

To try a new input, press **Add Signal**, search for **Midpoint**, give it a
name, and press **Add Signal** again. Check the instrument in the new block.
The **Unused** label means that no other block reads its value. In
`fair_value`, press **Add input**, search for the new name, and select it.
The weight starts at zero. A zero weight still requires a valid input.

For a fixed input, select **Constant** in any Signal input menu and enter
a number. For example, change the `length` of `coinbase_average` from 60 to
30. The editor shows the number beside the menu. JSON stores one Constant
Signal for each distinct value. Changing one input leaves other inputs that
used the same number unchanged.

In a Signal menu, point to a choice to highlight its block. Use the arrow keys
and Enter to select a choice with the keyboard. Point to the circled question
mark beside a parameter to read its description and source.

Drag the background to move around. Use **Fit** to see the full graph or
**Find block** to zoom to one Actor or Signal. Switch to **JSON** to add a
new Actor or set a parameter that is absent from the block. Both views
edit the same draft. A circular dependency must be corrected in JSON.

## Change the strategy

The starter offers to buy a little below its fair value and to sell a little
above it. Its fair value is a weighted sum of three Signals:

| Signal | Weight | Meaning |
| --- | --- | --- |
| `lighter_price` | 1 | Lighter's price, leaning toward the side with less on offer |
| `coinbase_move` | 0.5 | Coinbase's price minus its recent average |
| `depth_lean` | 0.2 | How far the price for 100,000 MON is from `lighter_price` |

For example, if Coinbase rises $0.00002 above its recent average, a weight of 0.5
raises the fair value by $0.00001. The strategy then bids higher, expecting
Lighter to follow. Try 0, then 1, and compare.

`coinbase_move` uses the change in Coinbase's price, not the price itself. The two
venues' prices differ by a small lasting gap, and a strategy that averaged them
would keep trading one way because of it.

Edit a weight or the JSON, close the editor, then press **Apply**. The strategy restarts and keeps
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
- The simulator uses the default fees for each venue, including
  [Lighter Premium fees](../venues/order-entry/lighter.md#fills-and-fees).
  Funding payments, which holders of a perpetual future pay each other, are not included.
- A laptop that sleeps or loses its connection stops getting prices.

`monte paper` cannot place real orders. To trade live, see
[Running Live Strategies](../operations/live-strategies.md).

## Limits and files

The starter trades only `LIGHTER.MONUSDCP` and reads `COINBASE.MONUSD`.
Monte also requests Binance perpetual (`BINANCE.MONUSDTP`) and spot
(`BINANCE.MONUSDT`) prices for recording and LiveViewer. The starter can
quote without Binance if the venue blocks market data in your location.

### Find a price feed

Use **+ Add market** in Watch or **Add Feed** in the strategy editor.
Both search the same directory. For example, search for `EXTENDED.BTCUSDCP`
to watch Extended's Bitcoin perpetual contract. Its native name on Extended
is `BTC-USD`. You can use more markets as Signal inputs than you can trade.
A cached market can supply prices while Paper waits for its trading rules.

Use **Refresh market listings** to update the directory. If a request fails,
Paper keeps the last local list for that venue. **On demand** means that
Paper knows the market but has no subscription yet.

| Source | Markets in the directory |
| --- | --- |
| Public market lists | Arcus, Aster, Atlas, Based, Binance, Bitget, Bulk, Bullet, Bybit, Coinbase, Crypto.com (CDC), EdgeX, Extended, Gate, Gum, Hyperliquid, Kraken spot and futures, KuCoin, Lighter, OKX, Ondo, Phoenix, QFEX, Travix and Upbit |
| Prediction markets | Up to 100 Polymarket markets by 24-hour volume and the first 1,000 open Kalshi event markets. Paper also requests up to 200 Kalshi margin markets. |
| Pendle | Principal token and yield token prices from the automated market maker on Monad and the limit order book on supported chains |
| Other public lists | Pyth Pro feeds that support the configured update interval. Aftermath perpetuals (`AFPERPS`) appear only when you set `SUI_GRPC_URL` before starting Paper. |
| Preset markets | Selected markets on Crystal, Databento, HelloTrade, KURU2, Slipstream and Uniswap v3 and v4. Refresh does not change these presets. |

For a missing market, select **Other venues** if the recorder supports
manual registration. Enter the Monte instrument name and the venue's
identifier. Paper saves the mapping on this computer.

### Connect a data source

Paper hides Kalshi, Pyth Pro and Databento markets until you configure and
enable the source. To watch one of these markets, follow these steps.

1. Select the gear in the upper right corner of **Watch** or **Strategies**.
2. Under **Data sources**, select a provider. Enter your API key for
   [Pyth Pro](../venues/market-data/pyth.md) or
   [Databento](../venues/market-data/databento.md). For
   [Kalshi](../venues/market-data/kalshi.md), enter your API key ID and select
   your private key file in PEM format.
3. Select **Test connection**. Paper opens a production market data connection
   without subscribing or saving your entries. A successful connection does
   not confirm access to every market. For Kalshi, this test uses the event
   gateway.
4. Select **Save & enable**. Then select **+ Add market** in Watch or
   **Add Feed** in the strategy editor.

By default, keys that you enter in Paper last until the Paper process stops.
**Remember on this computer** saves the keys, including the contents of a
Kalshi key file, **without encryption** in an owner-only file. Keep this
file private. Paper does not send stored keys back to the browser.

Paper also detects credentials in the environment or a local `.env` file at
startup. These appear as **Environment**. Leave the key fields blank to test
the current credentials. **Disable** hides the markets and stops the source
without changing saved watchlists. **Forget** also removes credentials you
entered in Paper. It leaves external credentials and the original PEM file
unchanged. If a running strategy uses the source, stop it before changing
the settings.

### Check the feed requirements

[Aftermath](../venues/market-data/aftermath-perps.md) requires a Sui node
(`SUI_GRPC_URL`). [KURU2](../venues/market-data/kuru2.md) needs an archived
order book snapshot to start with a complete book. Public blockchain nodes
can limit requests. A listed market can also have no current bids or asks.

Some recorders read the market list only at startup. When you add a second
market on one of these venues, Paper restarts that recorder. If a running
strategy uses the recorder, stop the strategy before adding the market.

**Start** and **Apply** request the additional prices. Paper checks for
a valid order book with a bid and an ask and an update in the last 30 seconds.
If a feed is blocked or the check times out after 25 seconds, the previous
strategy continues. Feeds without an order book cannot pass this check.
LiveViewer can check up to 256 instruments together. When you switch
strategies, Paper stops recorders for venues it no longer needs. On a
shared recorder, a removed market can continue recording until **Stop**.

Everything it writes is in `~/monte-paper`, or the directory
passed as `--data-dir`:

| Path | Contents |
| --- | --- |
| `*_markets.json` | Cached market lists and the native IDs saved in `additional_markets.json` |
| `data-sources.json` | Disabled sources and credentials you chose to remember |
| `watchlists.json` | Named watchlists, active list and chart settings |
| `strategies.json` | Named strategies saved in the editor |
| `last-strategy.json` | The last strategy you started |
| `market_data/` | Recorded prices, which you can [replay](build-a-strategy.md) |
| `runs/` | Each run's config, orders, and fills |
| `logs/` | Output of the background processes |

Earlier versions saved the Hyperliquid strategy in `strategy.json`. Monte leaves that file unchanged.

Recordings grow for as long as it runs. Delete old ones when you no longer need
them.
