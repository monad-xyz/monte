import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

test('market filters classify namespaced instruments by their final symbol', () => {
  const window = {};
  vm.runInNewContext(readFileSync(new URL('../market-filters.js', import.meta.url), 'utf8'), {window});
  const filters = window.MarketFilters.prototype;
  const gold = filters.classify('HYPERLIQUID.XYZ.GOLDUSDCP');
  assert.equal(gold.exchange, 'HYPERLIQUID');
  assert.equal(gold.family, 'GOLD');
  assert.equal(filters.classify('HYPERLIQUID.ETHUSDCP').family, 'ETH');
  assert.equal(filters.classify('HYPERLIQUID.XYZ.ANTUSDCP').family, 'Other');
});

test('market families match the whole base asset, not a prefix of it', () => {
  const window = {};
  vm.runInNewContext(readFileSync(new URL('../market-filters.js', import.meta.url), 'utf8'), {window});
  const family = id => window.MarketFilters.prototype.classify(id).family;
  for (const id of ['OKX.ETHFIUSDTP', 'OKX.ETHWUSDTP', 'GATE.HYPERUSDTP', 'KUCOIN.SOLVUSDTP', 'GATE.MONTAGEUSDTP']) {
    assert.equal(family(id), 'Other', id);
  }
  for (const [id, expected] of [['OKX.ETHUSDTP', 'ETH'], ['KURU1.WETHUSDC', 'ETH'], ['KURU1.CBBTCUSDC', 'BTC'], ['COINBASE.BTC-USD', 'BTC'],
    ['HYPERLIQUID.HYPEUSDCP', 'HYPE'], ['KURU1.XAUT0USDC', 'GOLD'], ['GATE.XAUTUSDTP', 'GOLD'], ['UNIV4.143.MONUSDC_500', 'MON']]) {
    assert.equal(family(id), expected, id);
  }
});
