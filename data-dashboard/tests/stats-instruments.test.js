const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const context = vm.createContext({});
vm.runInContext(fs.readFileSync(require.resolve('../stats-instruments.js'), 'utf8'), context);
const parts = context.statsInstrumentParts;
const options = (items, filters, key) => JSON.parse(JSON.stringify(context.statsInstrumentOptions(items.map(parts), filters, key)));

test('families normalize quote currencies and wrapped assets', () => {
  for (const [instrument, family] of [['KURU1.CBBTCUSDC', 'BTC'], ['KURU1.WETHUSDC', 'ETH'], ['COINBASE.BTC-USD', 'BTC'], ['HYPERLIQUID.ETHUSDCP', 'ETH'], ['KURU1.XAUT0USDC', 'XAUT'], ['KURU1.MONUSDC', 'MON'], ['HYPERLIQUID.XYZ.ANTUSDCP', 'ANT'], ['HYPERLIQUID.XYZ.GOLDUSDCP', 'GOLD']]) {
    assert.equal(parts(instrument).family, family);
    assert.equal(parts(instrument).exchange, instrument.split('.')[0]);
  }
});

test('pool families drop the fee or tick spacing suffix', () => {
  for (const [instrument, family] of [['UNIV4.143.MONUSDC_500', 'MON'], ['UNIV3.143.WETHUSDC_500', 'ETH'], ['SLIPSTREAM.8453.ETHUSDC_100', 'ETH']]) {
    assert.equal(parts(instrument).family, family);
  }
});

test('counts reflect other filters; exchanges sort alphabetically with empty or active filters', () => {
  const items = ['KURU1.CBBTCUSDC', 'KURU1.WETHUSDC', 'COINBASE.BTC-USD'];
  const filters = { exchange: new Set(), family: new Set() };
  assert.deepEqual(options(items, filters, 'exchange'), [['COINBASE', 1], ['KURU1', 2]]);
  filters.family.add('ETH');
  assert.deepEqual(options(items, filters, 'exchange'), [['COINBASE', 0], ['KURU1', 1]]);
  filters.exchange.add('COINBASE');
  assert.deepEqual(options(items, filters, 'family'), [['BTC', 1], ['ETH', 0]]);
});

test('large menus use numeric-aware labels and retain unknown URL selections', () => {
  const items = Array.from({ length: 21 }, (_, i) => `EX.ASSET${20 - i}USD`);
  const filters = { exchange: new Set(), family: new Set(['UNKNOWN']) };
  const result = options(items, filters, 'family');
  assert.deepEqual(result.slice(0, 3).map(([name]) => name), ['ASSET0', 'ASSET1', 'ASSET2']);
  assert.deepEqual(result.at(-1), ['UNKNOWN', 0]);
});
