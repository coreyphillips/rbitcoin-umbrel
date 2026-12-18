// Install Playwright outside the repository and set PLAYWRIGHT_MODULE if needed.
import { createRequire } from 'node:module';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const root = fileURLToPath(new URL('../web/html/', import.meta.url));
const server = createServer(async (request, response) => {
  const path = request.url === '/' ? '/index.html' : request.url;
  if (!/^\/[a-z.-]+$/.test(path)) { response.writeHead(404).end(); return; }
  try {
    const contents = await readFile(root + path);
    response.setHeader('Content-Type', path.endsWith('.mjs') ? 'application/javascript' : path.endsWith('.css') ? 'text/css' : 'text/html');
    response.end(contents);
  } catch { response.writeHead(404).end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ headless: true, ...(process.env.CHROMIUM_PATH ? { executablePath: process.env.CHROMIUM_PATH } : {}) });
try {
  const context = await browser.newContext({ viewport: { width: 1440, height: 1100 }, colorScheme: 'light' });
  const page = await context.newPage(), errors = [];
  page.on('pageerror', error => errors.push(error.message));
  let mode = 'sync', blocks = 850420, reads = 0, failSave = false, revision = 'initial';
  const started = Math.floor(Date.now() / 1000) - 184200;
  const defaults = { maxOutbound: 16, maxInbound: 200, mempoolSize: 300, logLevel: 'info', walletEnabled: false };
  const nodeKeys = ['maxOutbound', 'maxInbound', 'mempoolSize', 'logLevel'];
  let saved = { ...defaults };
  let walletInitialized = false, walletUnlocked = false, frozenSet = new Set();
  const mockAddr = 'bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx';
  const mockTxid = 'a'.repeat(64);
  const mockOutpoint = `${'b'.repeat(64)}:0`;
  const mockUtxos = () => [
    { outpoint: mockOutpoint, txid: 'b'.repeat(64), vout: 0, value: 150000, address: mockAddr, keychain: 'external', derivation_index: 0, confirmed: true, confirmations: 12, block_height: 850408, frozen: frozenSet.has(mockOutpoint), label: 'Savings' },
    { outpoint: `${mockTxid}:1`, txid: mockTxid, vout: 1, value: 40000, address: mockAddr, keychain: 'internal', derivation_index: 0, confirmed: false, confirmations: 0, block_height: null, frozen: frozenSet.has(`${mockTxid}:1`), label: null },
  ];
  const mockStatus = () => {
    const list = mockUtxos();
    const frozenVal = list.filter(u => u.frozen).reduce((s, u) => s + u.value, 0);
    return {
      initialized: walletInitialized,
      unlocked: walletUnlocked,
      mode: walletInitialized ? 'hot' : null,
      script_type: walletInitialized ? 'wpkh' : null,
      name: walletInitialized ? 'My Bitcoin Wallet' : null,
      network: 'mainnet',
      can_sign: walletInitialized && walletUnlocked,
      tip_height: walletInitialized ? 850420 : null,
      last_synced_at: walletInitialized ? Math.floor(Date.now() / 1000) : null,
      balance: walletInitialized && walletUnlocked ? { confirmed: 150000, trusted_pending: 40000, untrusted_pending: 0, immature: 0, total: 190000, spendable: 190000 - frozenVal, frozen: frozenVal } : null,
      utxo_count: walletInitialized && walletUnlocked ? list.length : 0,
      frozen_count: walletInitialized && walletUnlocked ? frozenSet.size : 0,
      tx_count: walletInitialized && walletUnlocked ? 1 : 0,
      external_descriptor_public: walletInitialized ? 'wpkh([deadbeef/84h/0h/0h]xpub.../0/*)' : null,
      internal_descriptor_public: walletInitialized ? 'wpkh([deadbeef/84h/0h/0h]xpub.../1/*)' : null,
    };
  };
  const json = value => ({ contentType: 'application/json', body: JSON.stringify(value) });
  await page.route('**/config.json', route => route.fulfill(json({ lan: 'umbrel.local:50011', internal: 'rbitcoin-node_node_1:50001', appVersion: 'preview' })));
  await page.route('**/api/settings', async route => {
    if (route.request().method() === 'PUT') {
      if (failSave) return route.fulfill({ status: 409, ...json({ error: 'Settings changed in another window. Reload settings before saving.' }) });
      const payload = route.request().postDataJSON();
      assert.equal(payload.revision, revision);
      saved = payload.settings; revision = `rev-${Date.now()}-${Math.random()}`;
    }
    const restartRequired = nodeKeys.some(k => saved[k] !== defaults[k]);
    await route.fulfill(json({ saved, defaults, revision, lastLaunched: Object.fromEntries(nodeKeys.map(k => [k, defaults[k]])), restartRequired }));
  });
  await page.route('**/api/wallet/**', async route => {
    if (!saved.walletEnabled) return route.fulfill({ status: 403, ...json({ error: 'Built-in on-chain wallet is disabled.' }) });
    const url = new URL(route.request().url());
    const p = url.pathname.replace(/^\/api\/wallet/, '');
    if (p === '/status') return route.fulfill(json(mockStatus()));
    if (p === '/fees') return route.fulfill(json({ priority_sat_vb: 8, normal_sat_vb: 4, economy_sat_vb: 2, minimum_sat_vb: 1, source: 'rbitcoin' }));
    if (p === '/create') {
      walletInitialized = true; walletUnlocked = true;
      return route.fulfill(json({ mnemonic: 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about', status: mockStatus() }));
    }
    if (p === '/lock') { walletUnlocked = false; return route.fulfill(json(mockStatus())); }
    if (p === '/unlock') { walletUnlocked = true; return route.fulfill(json(mockStatus())); }
    if (p === '/addresses/new') return route.fulfill(json({ address: mockAddr, index: 0, keychain: 'external', used: false, label: null }));
    if (p === '/addresses') return route.fulfill(json([{ address: mockAddr, index: 0, keychain: 'external', used: false, label: null }]));
    if (p === '/utxos') return route.fulfill(json(mockUtxos()));
    if (p === '/utxos/freeze') {
      const body = route.request().postDataJSON();
      for (const op of body.outpoints) { if (body.frozen) frozenSet.add(op); else frozenSet.delete(op); }
      return route.fulfill(json(mockUtxos()));
    }
    if (p === '/transactions') return route.fulfill(json([
      { txid: mockTxid, direction: 'send', net_sats: -25400, sent_sats: 65400, received_sats: 40000, fee_sats: 400, vsize: 141, weight: 564, fee_rate_sat_vb: 2.84, confirmed: false, confirmations: 0, block_height: null, timestamp: Math.floor(Date.now() / 1000) - 120, signals_rbf: true, can_rbf: true, can_cpfp: true, cpfp_outpoints: [`${mockTxid}:1`], label: 'Test send', outputs: [{ address: mockAddr, value: 40000, is_ours: true, is_change: true, vout: 1 }] },
    ]));
    if (p === '/tx/build') {
      const body = route.request().postDataJSON();
      return route.fulfill(json({ psbt_base64: 'cHNidP8BAQ==', txid: 'c'.repeat(64), vsize: 141, weight: 564, fee_sats: 564, fee_rate_sat_vb: body.fee_rate_sat_vb, total_input_sats: 150000, total_output_sats: 149436, change_sats: 99436, has_change: true, signals_rbf: body.enable_rbf, strategy: body.strategy, inputs: [{ outpoint: mockOutpoint, value: 150000, address: mockAddr, label: 'Savings' }], outputs: [{ address: body.recipients[0].address, value: 50000, is_ours: false, is_change: false, vout: 0 }, { address: mockAddr, value: 99436, is_ours: true, is_change: true, vout: 1 }], warnings: [], can_sign: true }));
    }
    if (p === '/tx/rbf') {
      const body = route.request().postDataJSON();
      return route.fulfill(json({ original_txid: mockTxid, original_fee_sats: 400, original_fee_rate_sat_vb: 2.84, fee_delta_sats: 1010, cancel_to_self: Boolean(body.cancel_to_self), preview: { psbt_base64: 'cHNidP8BAg==', txid: 'd'.repeat(64), vsize: 141, weight: 564, fee_sats: 1410, fee_rate_sat_vb: body.fee_rate_sat_vb, total_input_sats: 65400, total_output_sats: 63990, change_sats: 38990, has_change: true, signals_rbf: true, strategy: 'rbf', inputs: [{ outpoint: mockOutpoint, value: 65400, address: mockAddr, label: null }], outputs: [{ address: mockAddr, value: 38990, is_ours: true, is_change: true, vout: 0 }], warnings: [], can_sign: true } }));
    }
    if (p === '/tx/cpfp') {
      const body = route.request().postDataJSON();
      return route.fulfill(json({ parent_txid: mockTxid, spent_outpoint: `${mockTxid}:1`, ancestor_tx_count: 1, ancestor_vsize: 141, ancestor_fee_sats: 400, ancestor_fee_rate_sat_vb: 2.84, ancestor_fee_known: true, child_vsize: 110, child_fee_sats: 2110, child_fee_rate_sat_vb: 19.18, effective_package_fee_rate_sat_vb: body.target_package_fee_rate_sat_vb, output_sats: 37890, preview: { psbt_base64: 'cHNidP8BAw==', txid: 'e'.repeat(64), vsize: 110, weight: 440, fee_sats: 2110, fee_rate_sat_vb: 19.18, total_input_sats: 40000, total_output_sats: 37890, change_sats: 37890, has_change: true, signals_rbf: true, strategy: 'cpfp', inputs: [{ outpoint: `${mockTxid}:1`, value: 40000, address: mockAddr, label: null }], outputs: [{ address: mockAddr, value: 37890, is_ours: true, is_change: true, vout: 0 }], warnings: [], can_sign: true } }));
    }
    if (p === '/psbt/inspect') {
      return route.fulfill(json({ txid: 'f'.repeat(64), vsize: 141, weight: 564, fee_sats: 423, fee_rate_sat_vb: 3.0, total_input_sats: 150000, total_output_sats: 149577, signals_rbf: true, is_finalized: false, can_sign: true, inputs: [{ outpoint: mockOutpoint, value: 150000, address: mockAddr, label: 'Savings' }], outputs: [{ address: 'bc1qrecipient000000000000000000000000000000', value: 50000, is_ours: false, is_change: false, vout: 0 }, { address: mockAddr, value: 99577, is_ours: true, is_change: true, vout: 1 }] }));
    }
    return route.fulfill({ status: 404, ...json({ error: 'Not found' }) });
  });
  await page.route('**/node/readyz', route => route.fulfill({ status: mode === 'offline' ? 502 : mode === 'sync' || mode === 'index' ? 503 : 200, body: 'status' }));
  await page.route('**/node/progress', route => route.fulfill(json(mode === 'index' ? { phase: 'sh-index', stage: 'merge', percent: 42, eta_secs: 180 } : { phase: mode === 'sync' ? 'catch-up' : 'ready' })));
  await page.route('**/node/metrics', route => {
    if (mode === 'missing') return route.fulfill({ status: 404, body: '' });
    reads++; blocks += 62;
    return route.fulfill({ contentType: 'text/plain', body: `rbitcoin_blocks ${blocks}\nrbitcoin_headers ${blocks}\nrbitcoin_tip_time_seconds 1723200000\nprocess_start_time_seconds ${started}\nprocess_resident_memory_bytes 1623456789\nrbitcoin_connections{direction="in"} 8\nrbitcoin_connections{direction="out"} 16\nrbitcoin_peers{network="ipv4"} 18\nrbitcoin_peers{network="ipv6"} 5\nrbitcoin_peers{network="onion"} 1\nrbitcoin_peers{network="i2p"} 0\nrbitcoin_peers{network="cjdns"} 0\nrbitcoin_network_receive_bytes_total ${9000000000 + reads * 700000}\nrbitcoin_network_transmit_bytes_total ${10000000 + reads * 8000}\nrbitcoin_mempool_transactions 1284\nrbitcoin_mempool_bytes 18000000\nrbitcoin_mempool_max_weight 300000000\nrbitcoin_mempool_min_fee_sat_per_vb 1.2\n` });
  });
  await page.goto(origin);
  await page.getByText('Sync in progress', { exact: true }).waitFor();
  assert.equal(await page.locator('#peer-count').textContent(), '24');
  assert.equal(await page.locator('#mempool-percent').textContent(), '24.0% used');
  for (let i = 0; i < 6; i++) { await page.locator('#refresh').click(); await page.waitForTimeout(80); }
  assert.ok(await page.locator('#height-chart svg').count());
  assert.ok(await page.locator('#traffic-chart svg').count());
  assert.match(await page.locator('#sync-label').textContent(), /estimated/);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  if (process.env.SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.SCREENSHOT_DIR}/overview-desktop.png`, fullPage: true, animations: 'disabled' });

  await page.getByRole('link', { name: /Settings/ }).click();
  await page.locator('#max-outbound').fill('8');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await page.getByText('Restart needed', { exact: true }).waitFor();
  assert.equal(saved.maxOutbound, 8);
  assert.match(await page.locator('#active-maxOutbound').textContent(), /16/);
  await page.getByRole('button', { name: 'Restore defaults', exact: true }).click();
  assert.equal(await page.locator('#max-outbound').inputValue(), '16');
  assert.equal(saved.maxOutbound, 8, 'restore does not save before review');
  failSave = true;
  await page.getByRole('button', { name: 'Save changes' }).click();
  await page.getByText('Settings changed in another window. Reload settings before saving.').waitFor();
  assert.equal(await page.locator('#max-outbound').inputValue(), '16', 'conflict preserves the draft');
  failSave = false;
  await page.getByRole('button', { name: 'Save changes' }).click();
  await page.getByText('No unsaved changes', { exact: true }).waitFor();
  await page.locator('#theme').selectOption('dark');
  await page.locator('#refresh-interval').selectOption('30');
  await page.locator('#settings-window').selectOption('60');
  await page.reload();
  await page.locator('#node-fields:not([disabled])').waitFor();
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  assert.equal(await page.locator('#refresh-interval').inputValue(), '30');
  assert.equal(await page.locator('#settings-window').inputValue(), '60');
  if (process.env.SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.SCREENSHOT_DIR}/settings-dark.png`, fullPage: true, animations: 'disabled' });
  await page.getByRole('button', { name: 'Reset display preferences' }).click();
  assert.equal(await page.locator('#theme').inputValue(), 'system');

  // Built-in on-chain wallet is hidden by default until enabled in Settings.
  // Toggling wallet on must preserve unsaved node settings edits.
  assert.equal(await page.locator('#nav-wallet').isHidden(), true);
  await page.locator('#max-outbound').fill('12');
  await page.locator('label[for="wallet-enabled"]').click();
  await page.locator('#nav-wallet:not([hidden])').waitFor();
  assert.equal(saved.walletEnabled, true);
  assert.equal(await page.locator('#max-outbound').inputValue(), '12', 'wallet toggle preserves unsaved node draft');
  await page.locator('#max-outbound').fill('16');
  await page.locator('#nav-wallet').click();
  await page.getByText('Set up your on-chain wallet').waitFor();
  await page.locator('#w-create-pass').fill('super-secret-passphrase');
  await page.locator('#w-create-confirm').fill('super-secret-passphrase');
  await page.getByRole('button', { name: 'Create encrypted wallet' }).click();
  await page.getByText('Write down your recovery phrase').waitFor();
  await page.getByLabel('I have safely backed up these words').check();
  await page.getByRole('button', { name: 'Continue to wallet' }).click();
  await page.locator('#wallet-total-balance').waitFor();
  assert.equal(await page.locator('#wallet-total-balance').textContent(), '190,000 sats');
  if (process.env.SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.SCREENSHOT_DIR}/wallet-activity.png`, fullPage: true, animations: 'disabled' });

  // Test RBF and CPFP drawers on the unconfirmed tx
  await page.getByRole('button', { name: 'Bump Fee (RBF)' }).click();
  await page.getByRole('button', { name: 'Preview replacement' }).click();
  await page.getByText('RBF Fee Bump Preview').waitFor();
  await page.getByRole('button', { name: 'Accelerate (CPFP)' }).click();
  await page.getByRole('button', { name: 'Calculate CPFP' }).click();
  await page.getByText('CPFP Package Preview').waitFor();

  // Test Coins (UTXO Control) -> Manual selection into Send + unit conversion preserves draft amount
  await page.getByRole('tab', { name: /Coins/ }).click();
  await page.getByText('150,000 sats').first().waitFor();
  await page.getByLabel(`Select UTXO ${mockOutpoint}`).check();
  await page.getByRole('button', { name: 'Spend selected →' }).click();
  await page.locator('#send-addr-0').fill(mockAddr);
  await page.locator('#send-amt-0').fill('50000');
  await page.locator('.unit-toggle button', { hasText: 'BTC' }).click();
  assert.equal(await page.locator('#send-amt-0').inputValue(), '0.0005');
  await page.locator('.unit-toggle button', { hasText: 'sats' }).click();
  assert.equal(await page.locator('#send-amt-0').inputValue(), '50000');
  await page.getByRole('button', { name: 'Review transaction' }).click();
  await page.getByText('Sign & broadcast').waitFor();

  // Test Receive QR code
  await page.getByRole('tab', { name: /Receive/ }).click();
  assert.ok(await page.locator('.qr-frame svg').count());

  // Test PSBT tab requires inspection showing recipients before Sign/Broadcast is enabled
  await page.getByRole('tab', { name: /PSBT/ }).click();
  await page.locator('#psbt-raw').fill('cHNidP8BAQ==');
  assert.equal(await page.getByRole('button', { name: 'Sign & broadcast' }).isDisabled(), true);
  await page.getByRole('button', { name: 'Inspect PSBT' }).click();
  await page.getByText('bc1qrecipient000000000000000000000000000000').waitFor();
  assert.equal(await page.getByRole('button', { name: 'Sign & broadcast' }).isDisabled(), false);

  await page.getByRole('link', { name: 'Connect a wallet', exact: true }).first().click();
  assert.equal(await page.locator('#lan').inputValue(), 'umbrel.local:50011');
  await page.locator('[data-copy="lan"]').click();
  await page.locator('#toast').filter({ hasText: /copied|selected/ }).waitFor();
  assert.match(await page.locator('#toast').textContent(), /copied|selected/);
  await page.locator('#toast').waitFor({ state: 'hidden' });
  await page.setViewportSize({ width: 390, height: 844 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  if (process.env.SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.SCREENSHOT_DIR}/connections-mobile.png`, fullPage: true, animations: 'disabled' });
  await page.getByRole('link', { name: 'Overview', exact: true }).click();
  mode = 'ready'; await page.locator('#refresh').click();
  await page.getByText('Node is ready', { exact: true }).waitFor();
  assert.equal(await page.locator('#sync-percent').textContent(), '100.0%');
  if (process.env.SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.SCREENSHOT_DIR}/overview-mobile.png`, fullPage: true, animations: 'disabled' });
  mode = 'offline'; await page.locator('#refresh').click();
  await page.getByText('Not answering', { exact: true }).waitFor();
  assert.equal(await page.locator('#block-height').textContent(), 'Unavailable');
  assert.equal(await page.locator('#sync-percent').textContent(), 'n/a');
  assert.match(await page.locator('#connection-alert').textContent(), /Historical charts/);
  mode = 'index'; await page.locator('#refresh').click();
  await page.getByText('42.0%', { exact: true }).waitFor();
  assert.equal(await page.locator('#sync-label').textContent(), 'current stage');
  mode = 'missing'; await page.locator('#refresh').click();
  await page.getByText('Node is ready', { exact: true }).waitFor();
  assert.equal(await page.locator('#mempool-count').textContent(), 'Unavailable');
  assert.equal(await page.locator('#connection-alert').isVisible(), true);
  for (const width of [320, 768, 1024, 1440]) {
    await page.setViewportSize({ width, height: 1000 });
    for (const view of ['overview', 'wallet', 'connections', 'settings']) {
      await page.evaluate(view => { location.hash = view; }, view);
      await page.waitForTimeout(50);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, `overflow at ${width} on ${view}`);
    }
  }
  assert.deepEqual(errors, []);
  console.log('Browser checks passed: live states, charts, settings saves/conflicts, preferences, copy, and responsive layouts.');
} finally {
  await browser.close(); await new Promise(resolve => server.close(resolve));
}
