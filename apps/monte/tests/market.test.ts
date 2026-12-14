import test from "node:test";
import assert from "node:assert/strict";
import { parseMarket, quoteOf, sumByCurrency, venueName } from "../src/lib/market.ts";
import { money } from "../src/lib/format.ts";

test("spot and perpetual instruments split into venue, base and quote", () => {
  assert.deepEqual(
    { ...parseMarket("KURU2.MONUSDC") },
    { instrument: "KURU2.MONUSDC", venue: "KURU2", symbol: "MONUSDC", base: "MON", quote: "USDC", perp: false, pair: "MON/USDC" },
  );
  const perp = parseMarket("OKX.BTCUSDTP");
  assert.equal(perp.pair, "BTC/USDT");
  assert.equal(perp.perp, true);
  assert.equal(parseMarket("COINBASE.BTCUSD").quote, "USD");
  assert.equal(parseMarket("HYPERLIQUID.MONUSDCP").base, "MON");
});

test("unknown symbols are kept whole", () => {
  const market = parseMarket("FOO");
  assert.equal(market.venue, "");
  assert.equal(market.pair, "FOO");
  assert.equal(market.perp, false);
});

test("venue names read well", () => {
  assert.equal(venueName("KURU2"), "Kuru");
  assert.equal(venueName("HYPERLIQUID"), "Hyperliquid");
  assert.equal(venueName("NEWVENUE3"), "Newvenue");
});

test("a strategy's currency is the quote of the first market that names one", () => {
  assert.equal(quoteOf(["HYPERLIQUID.BTCUSDCP", "COINBASE.BTCUSD"]), "USDC");
  assert.equal(quoteOf(["WEIRD", "COINBASE.BTCUSD"]), "USD");
  assert.equal(quoteOf([]), "");
});

test("totals are kept apart per currency", () => {
  const totals = sumByCurrency([
    { currency: "USDC", amount: 10 }, { currency: "USD", amount: 5 }, { currency: "USDC", amount: -3 }, { currency: "USD", amount: null },
  ]);
  assert.deepEqual(Array.from(totals), [["USDC", 7], ["USD", 5]]);
  assert.equal(money(1_250_000, "USDC"), "1.3M USDC");
  assert.equal(money(812, ""), "812");
  assert.equal(money(null, "USDC"), "—");
});
