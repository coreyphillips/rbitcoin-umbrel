import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseMetrics, snapshot, rate, chainProgress, syncPace, chartPaths, displaySettings } from '../web/html/model.mjs';
import { formatSats, parseAmountToSats, parseBip21, buildBip21, formatBip329Jsonl, parseBip329Input } from '../web/html/wallet.mjs';
import { qrMatrix, qrSvg } from '../web/html/qr.mjs';

test('Prometheus parser handles labels, zero, missing and invalid numbers', () => {
  const get = parseMetrics('# HELP hello\nrbitcoin_blocks 0\nrbitcoin_connections{direction="out"} 16\nrbitcoin_connections{direction="in"} 0\nprocess_resident_memory_bytes 2.5e6\nbad NaN\ninfinite +Inf\n');
  assert.equal(get('rbitcoin_blocks'), 0);
  assert.equal(get('rbitcoin_connections', { direction: 'in' }), 0);
  assert.equal(get('rbitcoin_connections', { direction: 'out' }), 16);
  assert.equal(get('process_resident_memory_bytes'), 2500000);
  assert.equal(get('missing'), null);
  assert.equal(get('bad'), null);
  assert.equal(get('infinite'), null);
});

test('snapshots distinguish absent metrics from an empty mempool or no peers', () => {
  const sample = snapshot('rbitcoin_mempool_transactions 0\nrbitcoin_peers{network="ipv4"} 0');
  assert.equal(sample.transactions, 0);
  assert.equal(sample.networks.ipv4, 0);
  assert.equal(sample.networks.onion, null);
  assert.equal(sample.blocks, null);
});

test('network rate ignores first sample, reset counters, process restarts and missing values', () => {
  const first = { t: 1000, received: 1000, started: 5 };
  const last = { t: 6000, received: 6000, started: 5 };
  assert.equal(rate(last, first, 'received'), 1000);
  assert.equal(rate(last, null, 'received'), null);
  assert.equal(rate({ ...last, started: 6 }, first, 'received'), null);
  assert.equal(rate({ ...last, received: 0 }, first, 'received'), null);
  assert.equal(rate({ ...last, received: null }, first, 'received'), null);
});

test('sync estimates are never readiness and real header targets take precedence', () => {
  const now = 1800000000000;
  assert.equal(chainProgress({ blocks: 0, headers: 0, tipTime: 1231006505 }, false, now), null);
  assert.equal(chainProgress({ blocks: 100, headers: 200 }, false, now).percent, 50);
  const estimated = chainProgress({ blocks: 100, headers: 100, tipTime: now / 1000 - 6000 }, false, now);
  assert.equal(estimated.total, 110);
  assert.equal(estimated.estimated, true);
  assert.equal(chainProgress({ blocks: 100, headers: 100, tipTime: now / 1000 + 10 }, false, now).percent, 99.9);
  assert.equal(chainProgress(null, true).percent, 100);
});

test('pace waits for a minute and resets after gaps, restarts or rollback', () => {
  const history = [{ t: 0, blocks: 100, started: 1 }, { t: 60000, blocks: 160, started: 1 }];
  assert.deepEqual(syncPace(history, 200), { blocksPerSecond: 1, remaining: 40 });
  assert.equal(syncPace(history.slice(0, 1), 200), null);
  for (const change of [{ blocks: null }, { blocks: 90 }, { started: 2 }]) {
    assert.equal(syncPace([...history, { t: 65000, blocks: 165, started: 1, ...change }], 200), null);
  }
});

test('charts use actual elapsed time and break paths across missing observations', () => {
  const result = chartPaths([{ t: 0, value: 1 }, { t: 10, value: 2 }, { t: 50, value: null }, { t: 100, value: 5 }], 'value');
  assert.equal(result.paths.length, 2);
  assert.match(result.paths[0], /L60\.0,/);
  assert.match(result.paths[1], /^M600\.0,/);
  assert.ok(!result.paths.join('').includes('NaN'));
  assert.deepEqual(chartPaths([], 'value').paths, []);
  assert.ok(!chartPaths([{ t: 1, value: 0 }, { t: 2, value: 0 }], 'value').paths[0].includes('NaN'));
});

test('invalid stored preferences fall back to supported defaults', () => {
  assert.deepEqual(displaySettings({ theme: 'unrecognized', interval: 0, window: Infinity }), { theme: 'system', interval: 5, window: 15 });
  assert.deepEqual(displaySettings({ theme: 'dark', interval: 30, window: 60 }), { theme: 'dark', interval: 30, window: 60 });
});

test('wallet amount formatting and BIP21 URI parsing round-trip cleanly', () => {
  assert.equal(formatSats(150000, 'sats'), '150,000 sats');
  assert.equal(formatSats(150000, 'btc'), '0.0015 BTC');
  assert.equal(formatSats(-2500, 'sats', { signed: true }), '−2,500 sats');
  assert.equal(parseAmountToSats('0.0015', 'btc'), 150000);
  assert.equal(parseAmountToSats('42,000', 'sats'), 42000);
  assert.equal(parseAmountToSats('-5', 'sats'), null);

  const uri = buildBip21('bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx', 250000, 'Coffee');
  assert.equal(uri, 'bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx?amount=0.0025&label=Coffee');
  assert.deepEqual(parseBip21(uri), {
    address: 'bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx',
    amountSats: 250000,
    label: 'Coffee',
  });
  assert.equal(parseBip21('bc1qplainaddress'), null);
});

test('QR generator builds valid square matrices and SVG for Bech32 and BIP21 URIs', () => {
  const m = qrMatrix('bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx');
  assert.equal(m.length, m[0].length);
  assert.ok(m.length >= 29);
  // Top-left finder pattern dark border check
  for (let i = 0; i < 7; i++) {
    assert.equal(m[0][i], 1);
    assert.equal(m[6][i], 1);
  }
  const svg = qrSvg('bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx?amount=0.12345678&label=Umbrel+Wallet');
  assert.match(svg, /^<svg[^>]+viewBox="0 0 \d+ \d+"/);
  assert.match(svg, /<path d="M/);

  // Long BIP21 URI (>= version 7, size 45+) must include alignment patterns sitting on timing lines (6, 22) and (22, 6).
  const longUri = 'bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx?amount=0.12345678&label=Long+Hardware+Wallet+Withdrawal+Description+Check';
  const mLong = qrMatrix(longUri);
  assert.ok(mLong.length >= 45, `expected QR v7+ (>=45), got ${mLong.length}`);
  const center = (mLong.length - 17) / 4 === 7 ? 22 : Math.floor((mLong.length - 13) / 2) + 6;
  // Verify the 5x5 alignment pattern centered at (6, center) has dark center and light 3x3 ring.
  assert.equal(mLong[6][center], 1);
  assert.equal(mLong[5][center], 0);
  assert.equal(mLong[7][center], 0);
  assert.equal(mLong[4][center], 1);
  assert.equal(mLong[8][center], 1);
});

test('BIP-329 labels export as JSON Lines and import both JSONL and JSON arrays', () => {
  const records = [
    { type: 'tx', ref: 'a'.repeat(64), label: 'Coffee' },
    { type: 'addr', ref: 'bc1qexample', label: 'Savings' },
  ];
  const jsonl = formatBip329Jsonl(records);
  assert.equal(jsonl.split('\n').length, 2);
  assert.deepEqual(parseBip329Input(jsonl), records);
  assert.deepEqual(parseBip329Input(JSON.stringify(records)), records);
});
