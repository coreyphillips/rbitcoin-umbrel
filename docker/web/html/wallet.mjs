import { qrSvg } from './qr.mjs';

const UNIT_KEY = 'rbitcoin.wallet.unit';

export function formatSats(sats, unit = 'sats', { signed = false } = {}) {
  if (!Number.isFinite(sats)) return 'n/a';
  const sign = signed ? (sats > 0 ? '+' : sats < 0 ? '−' : '') : (sats < 0 ? '−' : '');
  const abs = Math.abs(Math.round(sats));
  if (unit === 'btc') {
    const btc = (abs / 1e8).toFixed(8).replace(/(\.\d{2,}?)0+$/, '$1');
    return `${sign}${btc} BTC`;
  }
  return `${sign}${abs.toLocaleString()} sats`;
}

export function parseAmountToSats(raw, unit = 'sats') {
  const cleaned = String(raw ?? '').trim().replace(/,/g, '');
  if (!cleaned) return null;
  const num = Number(cleaned);
  if (!Number.isFinite(num) || num <= 0) return null;
  if (unit === 'btc') return Math.round(num * 1e8);
  return Math.round(num);
}

export function parseBip21(input) {
  const trimmed = String(input ?? '').trim();
  if (!/^bitcoin:/i.test(trimmed)) return null;
  const withoutScheme = trimmed.slice('bitcoin:'.length);
  const [addressPart, queryPart = ''] = withoutScheme.split('?');
  const address = addressPart.trim();
  if (!address) return null;
  const params = new URLSearchParams(queryPart);
  const amountBtc = params.get('amount');
  const amountSats = amountBtc && Number.isFinite(Number(amountBtc)) && Number(amountBtc) > 0
    ? Math.round(Number(amountBtc) * 1e8)
    : null;
  const label = params.get('label') || params.get('message') || '';
  return { address, amountSats, label };
}

export function buildBip21(address, amountSats, label) {
  if (!address) return '';
  const params = new URLSearchParams();
  if (Number.isFinite(amountSats) && amountSats > 0) {
    params.set('amount', (amountSats / 1e8).toFixed(8).replace(/\.?0+$/, ''));
  }
  if (label && label.trim()) params.set('label', label.trim());
  const qs = params.toString();
  return qs ? `bitcoin:${address}?${qs}` : `bitcoin:${address}`;
}

export function formatBip329Jsonl(records) {
  return (records || []).map(rec => JSON.stringify(rec)).join('\n');
}

export function parseBip329Input(text) {
  const trimmed = String(text ?? '').trim();
  if (!trimmed) throw new Error('Paste BIP-329 JSON Lines (one JSON object per line) or a JSON array.');
  if (trimmed.startsWith('[')) {
    const parsed = JSON.parse(trimmed);
    if (!Array.isArray(parsed)) throw new Error('Expected a JSON array or JSON Lines.');
    return parsed;
  }
  const records = [];
  for (const rawLine of trimmed.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    const obj = JSON.parse(line);
    if (!obj || typeof obj !== 'object' || Array.isArray(obj)) {
      throw new Error('Each BIP-329 line must be a JSON object.');
    }
    records.push(obj);
  }
  return records;
}

function shortHex(str, head = 10, tail = 8) {
  if (!str || str.length <= head + tail + 3) return str || '';
  return `${str.slice(0, head)}…${str.slice(-tail)}`;
}

function formatDateTime(ts) {
  if (!ts) return 'Pending';
  return new Date(ts * 1000).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === 'class') node.className = v;
    else if (k === 'dataset') Object.assign(node.dataset, v);
    else if (k.startsWith('on') && typeof v === 'function') node.addEventListener(k.slice(2).toLowerCase(), v);
    else if (k === 'checked' || k === 'disabled' || k === 'selected' || k === 'hidden' || k === 'readOnly' || k === 'required') node[k] = Boolean(v);
    else if (k === 'value') node.value = v;
    else node.setAttribute(k, String(v));
  }
  for (const child of children.flat()) {
    if (child === null || child === undefined || child === false) continue;
    node.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return node;
}

export function createWalletController({ container, request, toast, copyText }) {
  let enabled = false;
  let status = null;
  let fees = { priority_sat_vb: 5, normal_sat_vb: 2, economy_sat_vb: 1, minimum_sat_vb: 1, source: 'fallback' };
  let utxos = [];
  let transactions = [];
  let addresses = [];
  let currentReceive = null;
  let unit = 'sats';
  try {
    const savedUnit = localStorage.getItem(UNIT_KEY);
    if (savedUnit === 'btc' || savedUnit === 'sats') unit = savedUnit;
  } catch {}

  let activeSubtab = 'activity';
  let setupTab = 'create';
  let backupMnemonic = null;
  let loading = false;
  let syncing = false;
  let errorBanner = '';
  let walletIdentity = null;
  let sendBuildSeq = 0;

  // Activity state
  let expandedTxid = null;
  let rbfModal = null; // { tx, feeRate, cancelToSelf, preview, error, busy }
  let cpfpModal = null; // { tx, targetRate, outpoint, preview, error, busy }

  // Send state
  let sendState = {
    recipients: [{ address: '', amount: '' }],
    sendMax: false,
    feePreset: 'normal',
    customFeeRate: '2',
    strategy: 'bnb',
    selectedUtxos: [],
    enableRbf: true,
    confirmedOnly: false,
    label: '',
    preview: null,
    error: '',
    busy: false,
  };

  // Receive state
  let receiveAmount = '';
  let receiveLabel = '';
  let showAddressList = false;

  // Coins state
  let coinFilter = 'all';
  let coinSearch = '';
  let checkedCoins = new Set();
  let consolidatePreview = null;

  // PSBT & Backup state
  let psbtInput = '';
  let psbtInspect = null;
  let psbtInspectedText = '';
  let psbtSignedResult = '';
  let psbtError = '';
  let revealedMnemonic = null;
  let labelsExportJson = '';
  let labelsImportJson = '';

  async function api(method, path, body = null) {
    const options = { method, headers: {}, timeoutMs: 65000 };
    if (method !== 'GET') {
      options.headers['X-Requested-With'] = 'rbitcoin-dashboard';
      if (body !== null) {
        options.headers['Content-Type'] = 'application/json';
        options.body = JSON.stringify(body);
      }
    }
    const resp = await request(`/api/wallet${path}`, options);
    let data = null;
    try { data = JSON.parse(resp.text); } catch {}
    if (!resp.ok) {
      throw new Error(data?.error || `Wallet request failed (HTTP ${resp.status}).`);
    }
    return data;
  }

  function formatEditableAmount(sats, targetUnit) {
    if (!Number.isFinite(sats) || sats <= 0) return '';
    if (targetUnit === 'btc') return (sats / 1e8).toFixed(8).replace(/\.?0+$/, '');
    return String(Math.round(sats));
  }

  function invalidateSendPreview() {
    sendBuildSeq++;
    sendState.preview = null;
  }

  function setUnit(next) {
    const target = next === 'btc' ? 'btc' : 'sats';
    if (target === unit) return;
    for (const rec of sendState.recipients) {
      const sats = parseAmountToSats(rec.amount, unit);
      if (sats !== null) rec.amount = formatEditableAmount(sats, target);
    }
    const recvSats = parseAmountToSats(receiveAmount, unit);
    if (recvSats !== null) receiveAmount = formatEditableAmount(recvSats, target);
    invalidateSendPreview();
    unit = target;
    try { localStorage.setItem(UNIT_KEY, unit); } catch {}
    render();
  }

  function currentFeeRate() {
    if (sendState.feePreset === 'priority') return fees.priority_sat_vb;
    if (sendState.feePreset === 'normal') return fees.normal_sat_vb;
    if (sendState.feePreset === 'economy') return fees.economy_sat_vb;
    return Number(sendState.customFeeRate);
  }

  async function refreshAll({ syncFirst = false, fullScan = false } = {}) {
    if (!enabled) return;
    loading = true;
    errorBanner = '';
    render();
    try {
      status = await api('GET', '/status');
      const nextIdentity = status.initialized ? status.external_descriptor_public || null : null;
      if (nextIdentity !== walletIdentity) {
        walletIdentity = nextIdentity;
        utxos = [];
        transactions = [];
        addresses = [];
        currentReceive = null;
        checkedCoins.clear();
        sendState.selectedUtxos = [];
        invalidateSendPreview();
        rbfModal = null;
        cpfpModal = null;
        consolidatePreview = null;
      }
      if (status.initialized && status.unlocked) {
        if (syncFirst) {
          syncing = true;
          render();
          try {
            await api('POST', '/sync', { full_scan: fullScan });
          } finally {
            syncing = false;
          }
          status = await api('GET', '/status');
        }
        const [fRes, uRes, tRes, aRes, rRes] = await Promise.allSettled([
          api('GET', '/fees'),
          api('GET', '/utxos'),
          api('GET', '/transactions'),
          api('GET', '/addresses'),
          api('POST', '/addresses/new', {}),
        ]);
        if (fRes.status === 'fulfilled') fees = fRes.value;
        if (uRes.status === 'fulfilled') utxos = uRes.value;
        if (tRes.status === 'fulfilled') transactions = tRes.value;
        if (aRes.status === 'fulfilled') addresses = aRes.value;
        if (rRes.status === 'fulfilled') currentReceive = rRes.value;
        else currentReceive = null;
        // Prune checked coins that were spent
        const liveOps = new Set(utxos.map(u => u.outpoint));
        checkedCoins = new Set([...checkedCoins].filter(op => liveOps.has(op)));
        sendState.selectedUtxos = sendState.selectedUtxos.filter(op => liveOps.has(op));
      }
    } catch (err) {
      errorBanner = err.message;
    } finally {
      loading = false;
      render();
    }
  }

  async function doSync(fullScan = false) {
    if (syncing) return;
    syncing = true;
    errorBanner = '';
    render();
    try {
      const res = await api('POST', '/sync', { full_scan: fullScan });
      toast(fullScan ? `Full rescan complete at block ${res.tip_height.toLocaleString()}` : `Wallet synced at block ${res.tip_height.toLocaleString()}`);
      await refreshAll();
    } catch (err) {
      errorBanner = err.message;
      toast(err.message);
    } finally {
      syncing = false;
      render();
    }
  }

  function renderDisabled() {
    return el('div', { class: 'card wallet-empty' },
      el('p', { class: 'eyebrow' }, 'BUILT-IN WALLET'),
      el('h2', {}, 'On-chain wallet is turned off'),
      el('p', { class: 'muted' }, 'Enable the built-in BDK wallet in Settings to create or import a Bitcoin wallet backed directly by your rbitcoin node.'),
      el('div', { class: 'wallet-actions' },
        el('a', { class: 'button-link primary', href: '#settings' }, 'Open Settings')
      )
    );
  }

  function renderBackupPrompt() {
    const words = backupMnemonic.split(/\s+/);
    let confirmed = false;
    const enterBtn = el('button', {
      type: 'button',
      class: 'primary',
      disabled: true,
      onClick: () => { backupMnemonic = null; refreshAll({ syncFirst: false }); },
    }, 'Continue to wallet');
    return el('div', { class: 'card wallet-setup-card' },
      el('p', { class: 'eyebrow' }, 'RECOVERY PHRASE BACKUP'),
      el('h2', {}, 'Write down your recovery phrase'),
      el('p', { class: 'muted' }, 'These words are the only way to recover your bitcoin if this Umbrel fails. Store them offline on paper or metal, and never share them.'),
      el('div', { class: 'notice warning' }, 'This phrase is shown once after creation. You can reveal it later from PSBT & Backup with your encryption passphrase.'),
      el('ol', { class: 'seed-grid' },
        ...words.map((w, i) => el('li', { class: 'seed-word' },
          el('span', { class: 'seed-idx' }, `${i + 1}.`),
          el('strong', {}, w)
        ))
      ),
      el('div', { class: 'wallet-actions' },
        el('button', { type: 'button', onClick: () => copyText(backupMnemonic, 'Recovery phrase copied') }, 'Copy words'),
        el('label', { class: 'checkbox-row' },
          el('input', {
            type: 'checkbox',
            onChange: e => { confirmed = e.target.checked; enterBtn.disabled = !confirmed; },
          }),
          el('span', {}, 'I have safely backed up these words')
        ),
        enterBtn
      )
    );
  }

  function httpNotice() {
    if (typeof location !== 'undefined' && location.protocol === 'http:') {
      return el('div', { class: 'notice warning small' }, 'You are connected over HTTP on your local network. For encrypted browser transport of passphrases and seed words, open Umbrel over HTTPS.');
    }
    return null;
  }

  function renderSetup() {
    const netLabel = status?.network || 'mainnet';
    const tabs = el('div', { class: 'wallet-subnav', role: 'tablist', 'aria-label': 'Wallet setup options' },
      ...[['create', 'Create new wallet'], ['restore', 'Restore phrase'], ['watch', 'Watch-only (Hardware / xpub)']].map(([id, label]) =>
        el('button', {
          type: 'button',
          role: 'tab',
          'aria-selected': setupTab === id ? 'true' : 'false',
          class: setupTab === id ? 'subtab active' : 'subtab',
          onClick: () => { setupTab = id; errorBanner = ''; render(); },
        }, label)
      )
    );

    let form;
    if (setupTab === 'create') {
      form = el('form', {
        class: 'wallet-form',
        onSubmit: async e => {
          e.preventDefault();
          const fd = new FormData(e.target);
          const passphrase = String(fd.get('passphrase') || '');
          const confirm = String(fd.get('confirm') || '');
          if (passphrase.length < 8) { errorBanner = 'Encryption passphrase must be at least 8 characters.'; render(); return; }
          if (passphrase !== confirm) { errorBanner = 'Encryption passphrases do not match.'; render(); return; }
          errorBanner = '';
          const btn = e.target.querySelector('button[type="submit"]');
          btn.disabled = true; btn.textContent = 'Creating wallet…';
          try {
            const res = await api('POST', '/create', {
              name: String(fd.get('name') || ''),
              script_type: String(fd.get('scriptType') || 'wpkh'),
              word_count: Number(fd.get('wordCount') || 12),
              bip39_passphrase: String(fd.get('bip39Passphrase') || ''),
              passphrase,
            });
            status = res.status;
            backupMnemonic = res.mnemonic;
            toast('Wallet created and encrypted at rest');
            render();
          } catch (err) {
            errorBanner = err.message;
            btn.disabled = false; btn.textContent = 'Create encrypted wallet';
            render();
          }
        },
      },
      httpNotice(),
      el('div', { class: 'form-grid' },
        el('div', { class: 'field' },
          el('label', { for: 'w-create-name' }, 'Wallet name'),
          el('input', { id: 'w-create-name', name: 'name', value: 'My Bitcoin Wallet', maxlength: '64' }),
          el('p', {}, `Connected to your rbitcoin node (${netLabel}).`)
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-create-script' }, 'Address format'),
          el('select', { id: 'w-create-script', name: 'scriptType' },
            el('option', { value: 'wpkh', selected: true }, 'Native SegWit · BIP84 (bc1q…)'),
            el('option', { value: 'taproot' }, 'Taproot · BIP86 (bc1p…)')
          ),
          el('p', {}, 'Native SegWit has the widest compatibility; Taproot offers lower multisig/keypath fees.')
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-create-words' }, 'Recovery phrase length'),
          el('select', { id: 'w-create-words', name: 'wordCount' },
            el('option', { value: '12', selected: true }, '12 words (128-bit entropy)'),
            el('option', { value: '24' }, '24 words (256-bit entropy)')
          )
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-create-bip39' }, 'Optional BIP39 passphrase'),
          el('input', { id: 'w-create-bip39', name: 'bip39Passphrase', type: 'password', autocomplete: 'off', placeholder: 'Leave blank unless needed' }),
          el('p', {}, 'Extra 13th/25th word mixed into seed derivation. Not recoverable if forgotten.')
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-create-pass' }, 'Wallet encryption passphrase'),
          el('input', { id: 'w-create-pass', name: 'passphrase', type: 'password', minlength: '8', required: true, autocomplete: 'new-password', placeholder: 'At least 8 characters' }),
          el('p', {}, 'Encrypts your seed on disk with Argon2id + ChaCha20-Poly1305.')
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-create-confirm' }, 'Confirm encryption passphrase'),
          el('input', { id: 'w-create-confirm', name: 'confirm', type: 'password', minlength: '8', required: true, autocomplete: 'new-password' })
        )
      ),
      el('div', { class: 'form-actions' },
        el('span', { class: 'small muted' }, 'Keys stay encrypted on this Umbrel. You can lock the wallet anytime.'),
        el('button', { type: 'submit', class: 'primary' }, 'Create encrypted wallet')
      ));
    } else if (setupTab === 'restore') {
      form = el('form', {
        class: 'wallet-form',
        onSubmit: async e => {
          e.preventDefault();
          const fd = new FormData(e.target);
          const passphrase = String(fd.get('passphrase') || '');
          const confirm = String(fd.get('confirm') || '');
          if (passphrase.length < 8) { errorBanner = 'Encryption passphrase must be at least 8 characters.'; render(); return; }
          if (passphrase !== confirm) { errorBanner = 'Encryption passphrases do not match.'; render(); return; }
          errorBanner = '';
          const btn = e.target.querySelector('button[type="submit"]');
          btn.disabled = true; btn.textContent = 'Restoring…';
          try {
            status = await api('POST', '/restore', {
              name: String(fd.get('name') || ''),
              mnemonic: String(fd.get('mnemonic') || ''),
              script_type: String(fd.get('scriptType') || 'wpkh'),
              bip39_passphrase: String(fd.get('bip39Passphrase') || ''),
              passphrase,
            });
            toast('Wallet restored. Scanning chain history…');
            await refreshAll({ syncFirst: true, fullScan: true });
          } catch (err) {
            errorBanner = err.message;
            btn.disabled = false; btn.textContent = 'Restore & scan wallet';
            render();
          }
        },
      },
      httpNotice(),
      el('div', { class: 'field' },
        el('label', { for: 'w-restore-mnemonic' }, '12 or 24-word BIP39 recovery phrase'),
        el('textarea', { id: 'w-restore-mnemonic', name: 'mnemonic', rows: '3', required: true, spellcheck: 'false', placeholder: 'word1 word2 word3 …' })
      ),
      el('div', { class: 'form-grid' },
        el('div', { class: 'field' },
          el('label', { for: 'w-restore-name' }, 'Wallet name'),
          el('input', { id: 'w-restore-name', name: 'name', value: 'Restored Wallet', maxlength: '64' })
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-restore-script' }, 'Address format'),
          el('select', { id: 'w-restore-script', name: 'scriptType' },
            el('option', { value: 'wpkh', selected: true }, 'Native SegWit · BIP84 (bc1q…)'),
            el('option', { value: 'taproot' }, 'Taproot · BIP86 (bc1p…)')
          )
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-restore-bip39' }, 'Optional BIP39 passphrase'),
          el('input', { id: 'w-restore-bip39', name: 'bip39Passphrase', type: 'password', autocomplete: 'off' })
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-restore-pass' }, 'Local encryption passphrase'),
          el('input', { id: 'w-restore-pass', name: 'passphrase', type: 'password', minlength: '8', required: true, autocomplete: 'new-password' })
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-restore-confirm' }, 'Confirm encryption passphrase'),
          el('input', { id: 'w-restore-confirm', name: 'confirm', type: 'password', minlength: '8', required: true, autocomplete: 'new-password' })
        )
      ),
      el('div', { class: 'form-actions' },
        el('span', { class: 'small muted' }, 'Runs a full Electrum scan against your own rbitcoin node.'),
        el('button', { type: 'submit', class: 'primary' }, 'Restore & scan wallet')
      ));
    } else {
      form = el('form', {
        class: 'wallet-form',
        onSubmit: async e => {
          e.preventDefault();
          const fd = new FormData(e.target);
          errorBanner = '';
          const btn = e.target.querySelector('button[type="submit"]');
          btn.disabled = true; btn.textContent = 'Importing…';
          try {
            status = await api('POST', '/import-watch-only', {
              name: String(fd.get('name') || ''),
              external_descriptor: String(fd.get('externalDescriptor') || ''),
              internal_descriptor: String(fd.get('internalDescriptor') || '') || null,
              script_type: String(fd.get('scriptType') || 'wpkh'),
              master_fingerprint: String(fd.get('masterFingerprint') || '') || null,
              derivation_path: String(fd.get('derivationPath') || '') || null,
            });
            toast('Watch-only wallet imported. Scanning…');
            await refreshAll({ syncFirst: true, fullScan: true });
          } catch (err) {
            errorBanner = err.message;
            btn.disabled = false; btn.textContent = 'Import watch-only wallet';
            render();
          }
        },
      },
      el('div', { class: 'notice small' }, 'No private keys touch this Umbrel. Monitor balances, manage UTXOs, craft RBF/CPFP PSBTs, and broadcast signed transactions from Coldcard, Jade, Passport, or Sparrow.'),
      el('div', { class: 'form-grid' },
        el('div', { class: 'field' },
          el('label', { for: 'w-watch-name' }, 'Wallet name'),
          el('input', { id: 'w-watch-name', name: 'name', value: 'Hardware Vault', maxlength: '64' })
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-watch-script' }, 'Format (when pasting raw xpub)'),
          el('select', { id: 'w-watch-script', name: 'scriptType' },
            el('option', { value: 'wpkh', selected: true }, 'Native SegWit · BIP84 (wpkh)'),
            el('option', { value: 'taproot' }, 'Taproot · BIP86 (tr)')
          )
        )
      ),
      el('div', { class: 'field' },
        el('label', { for: 'w-watch-ext' }, 'Output descriptor, multipath <0;1> descriptor, or xpub / zpub / ypub'),
        el('textarea', { id: 'w-watch-ext', name: 'externalDescriptor', rows: '3', required: true, spellcheck: 'false', placeholder: 'wpkh([fingerprint/84h/0h/0h]xpub…/<0;1>/*) or zpub…' })
      ),
      el('div', { class: 'form-grid' },
        el('div', { class: 'field' },
          el('label', { for: 'w-watch-fp' }, 'Optional master fingerprint (for raw xpub/zpub)'),
          el('input', { id: 'w-watch-fp', name: 'masterFingerprint', spellcheck: 'false', maxlength: '8', placeholder: '8 hex chars, e.g. 73c5da0a' }),
          el('p', {}, 'Required by hardware signers (Coldcard, Jade, Passport) to match PSBTs when importing a bare xpub/zpub.')
        ),
        el('div', { class: 'field' },
          el('label', { for: 'w-watch-path' }, 'Optional derivation path (for raw xpub/zpub)'),
          el('input', { id: 'w-watch-path', name: 'derivationPath', spellcheck: 'false', placeholder: "m/84'/0'/0' (defaults by key type)" })
        )
      ),
      el('div', { class: 'field' },
        el('label', { for: 'w-watch-int' }, 'Optional change (internal) descriptor'),
        el('input', { id: 'w-watch-int', name: 'internalDescriptor', spellcheck: 'false', placeholder: 'Auto-derived when using <0;1>, /0/*, or xpub/zpub/ypub' })
      ),
      el('div', { class: 'form-actions' },
        el('span', { class: 'small muted' }, 'Sign transactions externally via PSBT.'),
        el('button', { type: 'submit', class: 'primary' }, 'Import watch-only wallet')
      ));
    }

    return el('div', { class: 'card wallet-setup-card' },
      el('div', { class: 'wallet-setup-head' },
        el('div', {},
          el('p', { class: 'eyebrow' }, 'POWERED BY BDK + YOUR RBITCOIN NODE'),
          el('h2', {}, 'Set up your on-chain wallet'),
          el('p', { class: 'muted' }, 'Full coin control, RBF fee bumping, CPFP acceleration, and PSBT hardware wallet support, talking privately to your own node.')
        ),
        el('span', { class: 'pill' }, netLabel)
      ),
      tabs,
      form
    );
  }

  function renderLocked() {
    const passInput = el('input', {
      id: 'w-unlock-pass',
      name: 'passphrase',
      type: 'password',
      required: true,
      autocomplete: 'current-password',
      placeholder: 'Enter your wallet passphrase',
    });
    return el('div', { class: 'card wallet-lock-card' },
      el('p', { class: 'eyebrow' }, 'WALLET LOCKED'),
      el('h2', {}, status.name || 'My Bitcoin Wallet'),
      el('p', { class: 'muted' }, 'Keys are encrypted at rest and unloaded from the active session. Enter your passphrase to unlock and manage funds.'),
      el('form', {
        class: 'wallet-lock-form',
        onSubmit: async e => {
          e.preventDefault();
          const btn = e.target.querySelector('button[type="submit"]');
          btn.disabled = true; btn.textContent = 'Unlocking…';
          errorBanner = '';
          try {
            status = await api('POST', '/unlock', { passphrase: passInput.value });
            toast('Wallet unlocked');
            await refreshAll();
          } catch (err) {
            errorBanner = err.message;
            btn.disabled = false; btn.textContent = 'Unlock wallet';
            render();
          }
        },
      },
      el('div', { class: 'field' },
        el('label', { for: 'w-unlock-pass' }, 'Wallet passphrase'),
        passInput
      ),
      el('div', { class: 'wallet-actions' },
        el('button', { type: 'submit', class: 'primary' }, 'Unlock wallet')
      ))
    );
  }

  function renderHero() {
    const bal = status.balance || { confirmed: 0, trusted_pending: 0, untrusted_pending: 0, total: 0, spendable: 0, frozen: 0 };
    const pending = bal.trusted_pending + bal.untrusted_pending;
    const scriptBadge = status.script_type === 'taproot' ? 'Taproot · BIP86' : status.script_type === 'wpkh' ? 'Native SegWit · BIP84' : 'Custom Descriptor';
    const modeBadge = status.mode === 'watch_only' ? 'Watch-Only' : 'Hot Wallet';

    return el('section', { class: 'card wallet-hero' },
      el('div', { class: 'wallet-hero-top' },
        el('div', {},
          el('p', { class: 'eyebrow' }, `${(status.name || 'ON-CHAIN WALLET').toUpperCase()} · ${scriptBadge.toUpperCase()}`),
          el('div', { class: 'wallet-balance-row' },
            el('strong', { class: 'wallet-balance-main', id: 'wallet-total-balance' }, formatSats(bal.total, unit)),
            el('div', { class: 'unit-toggle', role: 'group', 'aria-label': 'Display unit' },
              el('button', { type: 'button', class: unit === 'sats' ? 'active' : '', onClick: () => setUnit('sats') }, 'sats'),
              el('button', { type: 'button', class: unit === 'btc' ? 'active' : '', onClick: () => setUnit('btc') }, 'BTC')
            )
          ),
          el('div', { class: 'wallet-balance-meta' },
            el('span', {}, `Spendable: `, el('strong', {}, formatSats(bal.spendable, unit))),
            pending > 0 ? el('span', { class: 'tone-warn' }, `Pending: ${formatSats(pending, unit)}`) : null,
            bal.frozen > 0 ? el('span', { class: 'tone-muted' }, `Frozen: ${formatSats(bal.frozen, unit)}`) : null
          )
        ),
        el('div', { class: 'wallet-hero-controls' },
          el('div', { class: 'wallet-badges' },
            el('span', { class: 'pill' }, modeBadge),
            el('span', { class: 'pill' }, status.network || 'mainnet')
          ),
          el('div', { class: 'wallet-actions' },
            el('button', { type: 'button', disabled: syncing, onClick: () => doSync(false) }, syncing ? 'Syncing…' : 'Sync'),
            el('button', { type: 'button', disabled: syncing, onClick: () => doSync(true), title: 'Re-scan full address gap against rbitcoin Electrum' }, 'Rescan'),
            status.mode === 'hot' ? el('button', {
              type: 'button',
              onClick: async () => {
                try {
                  status = await api('POST', '/lock', {});
                  revealedMnemonic = null;
                  toast('Wallet locked');
                  render();
                } catch (err) { toast(err.message); }
              },
            }, 'Lock') : null
          )
        )
      ),
      el('div', { class: 'wallet-hero-foot' },
        el('span', { class: 'small muted' },
          status.last_synced_at
            ? `Synced ${formatDateTime(status.last_synced_at)} · Chain height ${status.tip_height?.toLocaleString() ?? '0'}`
            : 'Not synced yet. Click Sync once your node is ready.'
        ),
        el('span', { class: 'small muted' },
          `${status.utxo_count} UTXO${status.utxo_count === 1 ? '' : 's'}${status.frozen_count ? ` (${status.frozen_count} frozen)` : ''} · ${status.tx_count} tx${status.tx_count === 1 ? '' : 's'}`
        )
      )
    );
  }

  function renderTxPreviewCard(preview, { title, broadcastLabel, onBroadcast, onClose, extraSummary = null }) {
    return el('div', { class: 'card preview-card' },
      el('div', { class: 'chart-heading' },
        el('div', {},
          el('p', { class: 'eyebrow' }, 'TRANSACTION PREVIEW'),
          el('h3', {}, title || 'Review before broadcasting')
        ),
        onClose ? el('button', { type: 'button', class: 'small-btn', onClick: onClose }, 'Close') : null
      ),
      ...(preview.warnings || []).map(w => el('div', { class: 'notice warning small' }, w)),
      extraSummary,
      el('div', { class: 'tx-flow-grid' },
        el('div', { class: 'tx-flow-col' },
          el('h4', {}, `Inputs (${preview.inputs.length}) · ${formatSats(preview.total_input_sats, unit)}`),
          el('ul', { class: 'io-list' },
            ...preview.inputs.map(inp => el('li', {},
              el('div', { class: 'io-main' },
                el('code', {}, shortHex(inp.outpoint, 12, 8)),
                inp.label ? el('span', { class: 'tag' }, inp.label) : null
              ),
              el('strong', {}, inp.value != null ? formatSats(inp.value, unit) : 'Unknown')
            ))
          )
        ),
        el('div', { class: 'tx-flow-col' },
          el('h4', {}, `Outputs (${preview.outputs.length}) · ${formatSats(preview.total_output_sats, unit)}`),
          el('ul', { class: 'io-list' },
            ...preview.outputs.map(out => el('li', {},
              el('div', { class: 'io-main' },
                el('code', {}, shortHex(out.address || 'OP_RETURN', 14, 10)),
                out.is_change ? el('span', { class: 'tag accent' }, 'Change') : out.is_ours ? el('span', { class: 'tag good' }, 'Your wallet') : el('span', { class: 'tag' }, 'Recipient')
              ),
              el('strong', {}, formatSats(out.value, unit))
            ))
          ),
          !preview.has_change ? el('p', { class: 'small tone-good' }, 'Exact match: no change output created.') : null
        )
      ),
      el('dl', { class: 'preview-metrics' },
        el('div', {}, el('dt', {}, 'Miner fee'), el('dd', {}, `${formatSats(preview.fee_sats, unit)} (${preview.fee_rate_sat_vb.toFixed(2)} sat/vB)`)),
        el('div', {}, el('dt', {}, 'Virtual size'), el('dd', {}, `${preview.vsize} vB (${preview.weight} WU)`)),
        el('div', {}, el('dt', {}, 'RBF (BIP 125)'), el('dd', {}, preview.signals_rbf ? 'Enabled' : 'Disabled')),
        el('div', {}, el('dt', {}, 'Coin selection'), el('dd', {}, preview.strategy.replace(/_/g, ' ')))
      ),
      el('div', { class: 'form-actions' },
        el('button', { type: 'button', onClick: () => copyText(preview.psbt_base64, 'Unsigned PSBT copied (Base64)') }, 'Copy PSBT (Base64)'),
        preview.can_sign
          ? el('button', { type: 'button', class: 'primary', onClick: onBroadcast }, broadcastLabel || 'Sign & broadcast')
          : el('span', { class: 'small muted' }, 'Watch-only: copy PSBT, sign on your hardware wallet, then broadcast in PSBT & Backup.')
      )
    );
  }

  function renderRbfPanel() {
    if (!rbfModal) return null;
    const { tx } = rbfModal;
    const minNext = Math.max(1, Math.ceil((tx.fee_rate_sat_vb || 1) + 1));

    const buildRbf = async () => {
      rbfModal.busy = true; rbfModal.error = ''; render();
      try {
        rbfModal.preview = await api('POST', '/tx/rbf', {
          txid: tx.txid,
          fee_rate_sat_vb: Number(rbfModal.feeRate),
          cancel_to_self: Boolean(rbfModal.cancelToSelf),
        });
      } catch (err) {
        rbfModal.error = err.message;
        rbfModal.preview = null;
      } finally {
        rbfModal.busy = false; render();
      }
    };

    return el('div', { class: 'card action-drawer' },
      el('div', { class: 'chart-heading' },
        el('div', {},
          el('p', { class: 'eyebrow' }, 'REPLACE-BY-FEE (BIP 125)'),
          el('h3', {}, `Bump or cancel ${shortHex(tx.txid)}`)
        ),
        el('button', { type: 'button', class: 'small-btn', onClick: () => { rbfModal = null; render(); } }, 'Close')
      ),
      el('p', { class: 'small muted' },
        `Original fee: ${tx.fee_sats != null ? formatSats(tx.fee_sats, unit) : 'n/a'} (${tx.fee_rate_sat_vb != null ? `${tx.fee_rate_sat_vb} sat/vB` : 'unknown rate'}). Replacement must pay a higher fee rate.`
      ),
      rbfModal.error ? el('div', { class: 'notice error small' }, rbfModal.error) : null,
      el('div', { class: 'form-grid' },
        el('div', { class: 'field' },
          el('label', { for: 'rbf-rate' }, 'New fee rate (sat/vB)'),
          el('input', {
            id: 'rbf-rate',
            type: 'number',
            min: String(minNext),
            step: '0.1',
            value: String(rbfModal.feeRate),
            onInput: e => { rbfModal.feeRate = e.target.value; },
          }),
          el('div', { class: 'preset-chips' },
            ...[minNext, minNext + 3, Math.max(minNext + 5, Math.ceil(fees.priority_sat_vb))].map(v =>
              el('button', {
                type: 'button',
                class: 'chip-btn',
                onClick: () => { rbfModal.feeRate = String(v); render(); },
              }, `${v} sat/vB`)
            )
          )
        ),
        el('div', { class: 'field' },
          el('label', {}, 'Replacement mode'),
          el('label', { class: 'checkbox-row' },
            el('input', {
              type: 'checkbox',
              checked: rbfModal.cancelToSelf,
              onChange: e => { rbfModal.cancelToSelf = e.target.checked; rbfModal.preview = null; render(); },
            }),
            el('span', {}, 'Cancel transaction (redirect full inputs back to my wallet)')
          ),
          el('p', {}, 'Unchecked keeps the original recipient and increases only the miner fee.')
        )
      ),
      el('div', { class: 'wallet-actions' },
        el('button', { type: 'button', class: 'primary', disabled: rbfModal.busy, onClick: buildRbf }, rbfModal.busy ? 'Calculating…' : 'Preview replacement')
      ),
      rbfModal.preview ? renderTxPreviewCard(rbfModal.preview.preview, {
        title: rbfModal.preview.cancel_to_self ? 'RBF Cancellation Preview' : 'RBF Fee Bump Preview',
        broadcastLabel: rbfModal.preview.cancel_to_self ? 'Sign & cancel transaction' : 'Sign & broadcast fee bump',
        extraSummary: el('div', { class: 'notice small' },
          `Additional fee: ${rbfModal.preview.fee_delta_sats != null ? formatSats(rbfModal.preview.fee_delta_sats, unit, { signed: true }) : 'n/a'} · New TXID: ${shortHex(rbfModal.preview.preview.txid)}`
        ),
        onBroadcast: async () => {
          try {
            const res = await api('POST', '/tx/broadcast', {
              psbt: rbfModal.preview.preview.psbt_base64,
              label: tx.label || (rbfModal.preview.cancel_to_self ? 'Cancelled via RBF' : 'Fee-bumped via RBF'),
            });
            toast(`Replacement broadcast: ${shortHex(res.txid)}`);
            rbfModal = null;
            await refreshAll();
          } catch (err) {
            rbfModal.error = err.message; render();
          }
        },
      }) : null
    );
  }

  function renderCpfpPanel() {
    if (!cpfpModal) return null;
    const { tx } = cpfpModal;

    const buildCpfp = async () => {
      cpfpModal.busy = true; cpfpModal.error = ''; render();
      try {
        cpfpModal.preview = await api('POST', '/tx/cpfp', {
          txid: tx.txid,
          outpoint: cpfpModal.outpoint || null,
          target_package_fee_rate_sat_vb: Number(cpfpModal.targetRate),
        });
      } catch (err) {
        cpfpModal.error = err.message;
        cpfpModal.preview = null;
      } finally {
        cpfpModal.busy = false; render();
      }
    };

    return el('div', { class: 'card action-drawer' },
      el('div', { class: 'chart-heading' },
        el('div', {},
          el('p', { class: 'eyebrow' }, 'CHILD-PAYS-FOR-PARENT (CPFP)'),
          el('h3', {}, `Accelerate ${shortHex(tx.txid)}`)
        ),
        el('button', { type: 'button', class: 'small-btn', onClick: () => { cpfpModal = null; render(); } }, 'Close')
      ),
      el('p', { class: 'small muted' }, 'Spends your unconfirmed output from this transaction back to yourself with a higher child fee so miners prioritize both transactions together.'),
      cpfpModal.error ? el('div', { class: 'notice error small' }, cpfpModal.error) : null,
      el('div', { class: 'form-grid' },
        el('div', { class: 'field' },
          el('label', { for: 'cpfp-rate' }, 'Target combined package fee rate (sat/vB)'),
          el('input', {
            id: 'cpfp-rate',
            type: 'number',
            min: '1',
            step: '0.5',
            value: String(cpfpModal.targetRate),
            onInput: e => { cpfpModal.targetRate = e.target.value; },
          }),
          el('div', { class: 'preset-chips' },
            ...[fees.normal_sat_vb, fees.priority_sat_vb, Math.ceil(fees.priority_sat_vb * 1.5)].map(v =>
              el('button', { type: 'button', class: 'chip-btn', onClick: () => { cpfpModal.targetRate = String(v); render(); } }, `${v} sat/vB`)
            )
          )
        ),
        tx.cpfp_outpoints.length > 1 ? el('div', { class: 'field' },
          el('label', { for: 'cpfp-outpoint' }, 'Unconfirmed output to spend'),
          el('select', {
            id: 'cpfp-outpoint',
            onChange: e => { cpfpModal.outpoint = e.target.value; },
          }, ...tx.cpfp_outpoints.map(op => el('option', { value: op, selected: cpfpModal.outpoint === op }, shortHex(op, 14, 10))))
        ) : null
      ),
      el('div', { class: 'wallet-actions' },
        el('button', { type: 'button', class: 'primary', disabled: cpfpModal.busy, onClick: buildCpfp }, cpfpModal.busy ? 'Calculating package…' : 'Calculate CPFP')
      ),
      cpfpModal.preview ? renderTxPreviewCard(cpfpModal.preview.preview, {
        title: 'CPFP Package Preview',
        broadcastLabel: 'Sign & broadcast CPFP child',
        extraSummary: el('div', {},
          !cpfpModal.preview.ancestor_fee_known ? el('div', { class: 'notice warning small' }, 'Some parent inputs originate outside this wallet and may have unconfirmed ancestors. Verify the effective fee rate or increase the target if needed.') : null,
          el('div', { class: 'cpfp-summary' },
            el('div', {}, el('span', { class: 'small muted' }, `Parent (${cpfpModal.preview.ancestor_tx_count} tx)`), el('strong', {}, `${formatSats(cpfpModal.preview.ancestor_fee_sats, unit)} · ${cpfpModal.preview.ancestor_vsize} vB (${cpfpModal.preview.ancestor_fee_rate_sat_vb} sat/vB)`)),
            el('div', {}, el('span', { class: 'small muted' }, 'Child tx'), el('strong', {}, `${formatSats(cpfpModal.preview.child_fee_sats, unit)} · ${cpfpModal.preview.child_vsize} vB (${cpfpModal.preview.child_fee_rate_sat_vb} sat/vB)`)),
            el('div', { class: 'cpfp-effective' }, el('span', { class: 'small muted' }, 'Effective package rate'), el('strong', {}, `${cpfpModal.preview.effective_package_fee_rate_sat_vb} sat/vB`))
          )
        ),
        onBroadcast: async () => {
          try {
            const res = await api('POST', '/tx/broadcast', {
              psbt: cpfpModal.preview.preview.psbt_base64,
              label: `CPFP for ${shortHex(tx.txid, 8, 6)}`,
            });
            toast(`CPFP child broadcast: ${shortHex(res.txid)}`);
            cpfpModal = null;
            await refreshAll();
          } catch (err) {
            cpfpModal.error = err.message; render();
          }
        },
      }) : null
    );
  }

  function renderActivity() {
    const items = [];
    if (rbfModal) items.push(renderRbfPanel());
    if (cpfpModal) items.push(renderCpfpPanel());

    if (!transactions.length) {
      if (loading) {
        items.push(el('div', { class: 'card wallet-empty' }, el('p', { class: 'muted' }, 'Loading transactions…')));
        return el('div', { class: 'wallet-stack' }, ...items);
      }
      items.push(el('div', { class: 'card wallet-empty' },
        el('h3', {}, 'No transactions yet'),
        el('p', { class: 'muted' }, 'Receive bitcoin to your wallet or run a full rescan if this wallet has prior history.'),
        el('div', { class: 'wallet-actions' },
          el('button', { type: 'button', class: 'primary', onClick: () => { activeSubtab = 'receive'; render(); } }, 'Receive bitcoin'),
          el('button', { type: 'button', onClick: () => doSync(true) }, 'Full rescan')
        )
      ));
      return el('div', { class: 'wallet-stack' }, ...items);
    }

    const list = el('div', { class: 'card tx-list-card' },
      ...transactions.map(tx => {
        const expanded = expandedTxid === tx.txid;
        const icon = tx.direction === 'receive' ? '↓' : tx.direction === 'self' ? '↻' : '↑';
        const title = tx.label || (tx.direction === 'receive' ? 'Received' : tx.direction === 'self' ? 'Self-transfer' : 'Sent');
        const amountClass = tx.net_sats > 0 ? 'tx-amount tone-good' : 'tx-amount';
        const row = el('div', { class: `tx-item${expanded ? ' expanded' : ''}` },
          el('div', { class: 'tx-row' },
            el('button', {
              type: 'button',
              class: 'tx-toggle',
              'aria-expanded': expanded ? 'true' : 'false',
              onClick: () => { expandedTxid = expanded ? null : tx.txid; render(); },
            },
              el('span', { class: `tx-icon ${tx.direction}`, 'aria-hidden': 'true' }, icon),
              el('div', { class: 'tx-main' },
                el('div', { class: 'tx-title-line' },
                  el('strong', {}, title),
                  tx.confirmed
                    ? el('span', { class: 'tag good' }, `${tx.confirmations} conf`)
                    : el('span', { class: 'tag warn' }, 'Unconfirmed'),
                  !tx.confirmed && tx.signals_rbf ? el('span', { class: 'tag' }, 'RBF') : null
                ),
                el('div', { class: 'small muted tx-meta-line' },
                  el('span', {}, formatDateTime(tx.timestamp)),
                  tx.fee_rate_sat_vb != null ? el('span', {}, `${tx.fee_rate_sat_vb} sat/vB`) : null,
                  el('code', {}, shortHex(tx.txid, 8, 6))
                )
              ),
              el('div', { class: 'tx-right' },
                el('strong', { class: amountClass }, formatSats(tx.net_sats, unit, { signed: true })),
                tx.fee_sats != null ? el('span', { class: 'small muted' }, `Fee ${formatSats(tx.fee_sats, unit)}`) : null
              )
            ),
            (!tx.confirmed && (tx.can_rbf || tx.can_cpfp)) ? el('div', { class: 'tx-quick-actions' },
              tx.can_rbf ? el('button', {
                type: 'button',
                class: 'small-btn accent-btn',
                onClick: () => {
                  cpfpModal = null;
                  const suggested = Math.max(Math.ceil((tx.fee_rate_sat_vb || 1) + 2), Math.ceil(fees.priority_sat_vb));
                  rbfModal = { tx, feeRate: String(suggested), cancelToSelf: false, preview: null, error: '', busy: false };
                  render();
                },
              }, 'Bump Fee (RBF)') : null,
              tx.can_cpfp ? el('button', {
                type: 'button',
                class: 'small-btn',
                onClick: () => {
                  rbfModal = null;
                  const suggested = Math.max(Math.ceil(fees.priority_sat_vb), 5);
                  cpfpModal = { tx, targetRate: String(suggested), outpoint: tx.cpfp_outpoints[0] || '', preview: null, error: '', busy: false };
                  render();
                },
              }, 'Accelerate (CPFP)') : null
            ) : null
          ),
          expanded ? renderTxDetails(tx) : null
        );
        return row;
      })
    );
    items.push(list);
    return el('div', { class: 'wallet-stack' }, ...items);
  }

  function renderTxDetails(tx) {
    let labelDraft = tx.label || '';
    return el('div', { class: 'tx-details' },
      el('div', { class: 'tx-detail-row' },
        el('span', { class: 'small muted' }, 'TXID'),
        el('div', { class: 'copy-inline' },
          el('code', { class: 'mono-wrap' }, tx.txid),
          el('button', { type: 'button', class: 'small-btn', onClick: () => copyText(tx.txid, 'TXID copied') }, 'Copy')
        )
      ),
      el('div', { class: 'tx-detail-grid' },
        el('div', {}, el('span', { class: 'small muted' }, 'Size'), el('strong', {}, `${tx.vsize} vB (${tx.weight} WU)`)),
        el('div', {}, el('span', { class: 'small muted' }, 'Block height'), el('strong', {}, tx.block_height ? tx.block_height.toLocaleString() : 'Mempool')),
        el('div', {}, el('span', { class: 'small muted' }, 'RBF signaling'), el('strong', {}, tx.signals_rbf ? 'Yes (BIP 125)' : 'No'))
      ),
      el('div', { class: 'tx-label-edit' },
        el('input', {
          type: 'text',
          value: labelDraft,
          placeholder: 'Add a note or label for this transaction…',
          maxlength: '256',
          onInput: e => { labelDraft = e.target.value; },
        }),
        el('button', {
          type: 'button',
          class: 'small-btn',
          onClick: async () => {
            try {
              await api('POST', '/labels', { kind: 'tx', reference: tx.txid, label: labelDraft });
              toast('Transaction label saved');
              await refreshAll();
            } catch (err) { toast(err.message); }
          },
        }, 'Save label')
      ),
      el('div', { class: 'tx-detail-outputs' },
        el('p', { class: 'small muted' }, `Outputs (${tx.outputs.length})`),
        el('ul', { class: 'io-list' },
          ...tx.outputs.map(o => el('li', {},
            el('div', { class: 'io-main' },
              el('code', {}, shortHex(o.address || 'Script', 14, 10)),
              o.is_change ? el('span', { class: 'tag accent' }, 'Change') : o.is_ours ? el('span', { class: 'tag good' }, 'Received') : el('span', { class: 'tag' }, 'External')
            ),
            el('strong', {}, formatSats(o.value, unit))
          ))
        )
      )
    );
  }

  function renderSend() {
    const frozenCount = utxos.filter(u => u.frozen).length;
    const selectedMap = new Map(utxos.map(u => [u.outpoint, u]));
    const selectedTotal = sendState.selectedUtxos.reduce((s, op) => s + (selectedMap.get(op)?.value || 0), 0);

    const buildTx = async e => {
      if (e) e.preventDefault();
      sendState.error = '';
      invalidateSendPreview();
      const rateVal = currentFeeRate();
      if (!Number.isFinite(rateVal) || rateVal < 0.1) {
        sendState.error = 'Enter a valid fee rate (at least 0.1 sat/vB).'; render(); return;
      }
      const recipients = sendState.recipients.map(r => ({
        address: r.address.trim(),
        amount_sats: sendState.sendMax ? null : parseAmountToSats(r.amount, unit),
      }));
      if (recipients.some(r => !r.address)) {
        sendState.error = 'Enter a Bitcoin address for each recipient.'; render(); return;
      }
      if (!sendState.sendMax && recipients.some(r => !r.amount_sats)) {
        sendState.error = `Enter a valid amount in ${unit} for each recipient.`; render(); return;
      }
      const mySeq = ++sendBuildSeq;
      sendState.busy = true; render();
      try {
        const preview = await api('POST', '/tx/build', {
          recipients,
          send_max: sendState.sendMax,
          fee_rate_sat_vb: rateVal,
          strategy: sendState.strategy,
          selected_utxos: sendState.selectedUtxos.length ? sendState.selectedUtxos : null,
          enable_rbf: sendState.enableRbf,
          confirmed_only: sendState.confirmedOnly,
        });
        if (mySeq !== sendBuildSeq) return;
        sendState.preview = preview;
      } catch (err) {
        if (mySeq !== sendBuildSeq) return;
        sendState.error = err.message;
      } finally {
        if (mySeq === sendBuildSeq) {
          sendState.busy = false; render();
        }
      }
    };

    const formCard = el('form', { class: 'card wallet-form', onSubmit: buildTx },
      el('div', { class: 'chart-heading' },
        el('div', {},
          el('p', { class: 'eyebrow' }, 'SEND BITCOIN'),
          el('h3', {}, 'Craft a transaction')
        ),
        el('button', {
          type: 'button',
          class: 'small-btn',
          onClick: () => {
            sendState.sendMax = false;
            sendState.recipients.push({ address: '', amount: '' });
            invalidateSendPreview();
            render();
          },
        }, '+ Add recipient')
      ),
      sendState.error ? el('div', { class: 'notice error small' }, sendState.error) : null,
      el('div', { class: 'recipients-list' },
        ...sendState.recipients.map((rec, idx) => el('div', { class: 'recipient-row' },
          el('div', { class: 'field' },
            el('label', { for: `send-addr-${idx}` }, sendState.recipients.length > 1 ? `Recipient #${idx + 1} address` : 'Recipient address (or bitcoin: URI)'),
            el('input', {
              id: `send-addr-${idx}`,
              value: rec.address,
              spellcheck: 'false',
              placeholder: 'bc1q… or bc1p…',
              onInput: e => {
                const parsed = parseBip21(e.target.value);
                if (parsed) {
                  rec.address = parsed.address;
                  if (parsed.amountSats) {
                    sendState.sendMax = false;
                    rec.amount = formatEditableAmount(parsed.amountSats, unit);
                  }
                  if (parsed.label && !sendState.label) sendState.label = parsed.label;
                  invalidateSendPreview();
                  toast('Parsed BIP21 payment URI');
                  render();
                } else {
                  rec.address = e.target.value;
                  invalidateSendPreview();
                }
              },
            })
          ),
          el('div', { class: 'field' },
            el('label', { for: `send-amt-${idx}` }, `Amount (${unit})`),
            el('input', {
              id: `send-amt-${idx}`,
              type: 'text',
              inputmode: 'decimal',
              disabled: sendState.sendMax,
              value: sendState.sendMax ? 'Max spendable' : rec.amount,
              placeholder: unit === 'btc' ? '0.00100000' : '100000',
              onInput: e => { rec.amount = e.target.value; invalidateSendPreview(); },
            })
          ),
          sendState.recipients.length > 1 ? el('button', {
            type: 'button',
            class: 'small-btn remove-recipient',
            'aria-label': `Remove recipient ${idx + 1}`,
            onClick: () => { sendState.recipients.splice(idx, 1); invalidateSendPreview(); render(); },
          }, '×') : null
        ))
      ),
      sendState.recipients.length === 1 ? el('label', { class: 'checkbox-row' },
        el('input', {
          type: 'checkbox',
          checked: sendState.sendMax,
          onChange: e => { sendState.sendMax = e.target.checked; invalidateSendPreview(); render(); },
        }),
        el('span', {}, sendState.strategy === 'manual' && sendState.selectedUtxos.length ? 'Sweep all selected coins (Send Max)' : 'Sweep all spendable unfrozen coins (Send Max)')
      ) : null,

      el('div', { class: 'fee-section' },
        el('div', { class: 'fee-section-head' },
          el('label', {}, 'Fee rate'),
          el('span', { class: 'small muted' }, fees.source === 'rbitcoin' ? 'Estimated from your rbitcoin node' : `Node min relay: ${fees.minimum_sat_vb} sat/vB`)
        ),
        el('div', { class: 'fee-presets' },
          ...[
            ['economy', 'Economy', `${fees.economy_sat_vb} sat/vB`, '~6+ blocks'],
            ['normal', 'Normal', `${fees.normal_sat_vb} sat/vB`, '~3 blocks'],
            ['priority', 'Priority', `${fees.priority_sat_vb} sat/vB`, 'Next block'],
            ['custom', 'Custom', `${sendState.customFeeRate || '?'} sat/vB`, 'Exact rate'],
          ].map(([id, name, rateText, hint]) => el('button', {
            type: 'button',
            class: `fee-card${sendState.feePreset === id ? ' active' : ''}`,
            onClick: () => {
              sendState.feePreset = id;
              if (id === 'custom' && !sendState.customFeeRate) sendState.customFeeRate = String(fees.normal_sat_vb);
              invalidateSendPreview();
              render();
            },
          },
            el('strong', {}, name),
            el('span', { class: 'fee-val' }, rateText),
            el('small', { class: 'muted' }, hint)
          ))
        ),
        sendState.feePreset === 'custom' ? el('div', { class: 'field custom-fee-field' },
          el('label', { for: 'send-custom-fee' }, 'Custom fee rate (sat/vB)'),
          el('input', {
            id: 'send-custom-fee',
            type: 'number',
            min: '0.1',
            step: '0.1',
            value: sendState.customFeeRate,
            onInput: e => { sendState.customFeeRate = e.target.value; invalidateSendPreview(); },
          })
        ) : null
      ),

      el('div', { class: 'coin-selection-box' },
        el('div', { class: 'form-grid' },
          el('div', { class: 'field' },
            el('label', { for: 'send-strategy' }, 'Coin selection strategy'),
            el('select', {
              id: 'send-strategy',
              onChange: e => { sendState.strategy = e.target.value; invalidateSendPreview(); render(); },
            },
              el('option', { value: 'bnb', selected: sendState.strategy === 'bnb' }, 'Branch & Bound (Recommended, avoids change)'),
              el('option', { value: 'largest_first', selected: sendState.strategy === 'largest_first' }, 'Largest First (Fewest inputs & lowest fee)'),
              el('option', { value: 'smallest_first', selected: sendState.strategy === 'smallest_first' }, 'Smallest First (Consolidates small UTXOs)'),
              el('option', { value: 'oldest_first', selected: sendState.strategy === 'oldest_first' }, 'Oldest First (FIFO)'),
              el('option', { value: 'manual', selected: sendState.strategy === 'manual' }, 'Manual Selection (Exact UTXOs)')
            )
          ),
          el('div', { class: 'field' },
            el('label', { for: 'send-label' }, 'Optional transaction label'),
            el('input', {
              id: 'send-label',
              value: sendState.label,
              placeholder: 'e.g. Cold storage transfer',
              maxlength: '256',
              onInput: e => { sendState.label = e.target.value; },
            })
          )
        ),
        (sendState.strategy === 'manual' || sendState.selectedUtxos.length > 0) ? el('div', { class: 'selected-coins-bar' },
          el('div', {},
            el('strong', {}, `${sendState.selectedUtxos.length} coin${sendState.selectedUtxos.length === 1 ? '' : 's'} selected`),
            sendState.selectedUtxos.length ? el('span', { class: 'small muted' }, ` · ${formatSats(selectedTotal, unit)}`) : el('span', { class: 'small muted' }, ' (pick coins in the Coins tab)')
          ),
          el('div', { class: 'wallet-actions' },
            el('button', { type: 'button', class: 'small-btn', onClick: () => { activeSubtab = 'coins'; render(); } }, 'Pick in Coins tab'),
            sendState.selectedUtxos.length ? el('button', {
              type: 'button',
              class: 'small-btn',
              onClick: () => { sendState.selectedUtxos = []; invalidateSendPreview(); render(); },
            }, 'Clear') : null
          )
        ) : null,
        el('div', { class: 'wallet-checks' },
          el('label', { class: 'checkbox-row' },
            el('input', {
              type: 'checkbox',
              checked: sendState.enableRbf,
              onChange: e => { sendState.enableRbf = e.target.checked; invalidateSendPreview(); },
            }),
            el('span', {}, 'Enable RBF (BIP 125): allows bumping fee or cancelling if stuck')
          ),
          el('label', { class: 'checkbox-row' },
            el('input', {
              type: 'checkbox',
              checked: sendState.confirmedOnly,
              onChange: e => { sendState.confirmedOnly = e.target.checked; invalidateSendPreview(); },
            }),
            el('span', {}, 'Spend confirmed coins only')
          )
        ),
        frozenCount > 0 ? el('p', { class: 'small muted' }, `${frozenCount} frozen UTXO${frozenCount === 1 ? '' : 's'} will automatically be excluded.`) : null
      ),

      el('div', { class: 'form-actions' },
        el('span', { class: 'small muted' }, 'Review builds the exact PSBT locally without broadcasting.'),
        el('button', { type: 'submit', class: 'primary', disabled: sendState.busy }, sendState.busy ? 'Building…' : 'Review transaction')
      )
    );

    const previewEl = sendState.preview ? renderTxPreviewCard(sendState.preview, {
      title: 'Review transaction',
      broadcastLabel: 'Sign & broadcast',
      onClose: () => { sendState.preview = null; render(); },
      onBroadcast: async () => {
        try {
          const res = await api('POST', '/tx/broadcast', {
            psbt: sendState.preview.psbt_base64,
            label: sendState.label.trim() || null,
          });
          toast(`Transaction broadcast: ${shortHex(res.txid)}`);
          sendState.recipients = [{ address: '', amount: '' }];
          sendState.sendMax = false;
          sendState.selectedUtxos = [];
          sendState.label = '';
          sendState.preview = null;
          activeSubtab = 'activity';
          await refreshAll();
        } catch (err) {
          sendState.error = err.message; render();
        }
      },
    }) : null;

    return el('div', { class: 'wallet-stack' }, formCard, previewEl);
  }

  function renderReceive() {
    const addr = currentReceive?.address || '';
    const sats = parseAmountToSats(receiveAmount, unit);
    const uri = addr ? buildBip21(addr, sats, receiveLabel) : '';
    const qrBox = el('div', { class: 'qr-frame' });
    if (uri) {
      try {
        const doc = new DOMParser().parseFromString(qrSvg(uri), 'image/svg+xml');
        qrBox.append(doc.documentElement);
      } catch {
        qrBox.textContent = 'QR unavailable';
      }
    }

    const mainCard = el('div', { class: 'card receive-grid' },
      el('div', { class: 'receive-qr-col' },
        qrBox,
        el('span', { class: 'small muted' }, currentReceive ? `Derivation index #${currentReceive.index}` : '')
      ),
      el('div', { class: 'receive-info-col' },
        el('p', { class: 'eyebrow' }, 'RECEIVE BITCOIN'),
        el('h3', {}, 'Fresh receive address'),
        el('div', { class: 'copy-field' },
          el('input', { id: 'wallet-receive-addr', value: addr || 'Loading…', readOnly: true, spellcheck: 'false' }),
          el('button', { type: 'button', class: 'primary', disabled: !addr, onClick: () => copyText(addr, 'Bitcoin address copied') }, 'Copy')
        ),
        el('div', { class: 'form-grid' },
          el('div', { class: 'field' },
            el('label', { for: 'recv-amt' }, `Optional amount (${unit})`),
            el('input', {
              id: 'recv-amt',
              type: 'text',
              inputmode: 'decimal',
              value: receiveAmount,
              placeholder: unit === 'btc' ? '0.005' : '500000',
              onInput: e => { receiveAmount = e.target.value; render(); },
            })
          ),
          el('div', { class: 'field' },
            el('label', { for: 'recv-label' }, 'Optional address label'),
            el('input', {
              id: 'recv-label',
              value: receiveLabel,
              placeholder: 'e.g. Hardware withdrawal',
              maxlength: '256',
              onInput: e => { receiveLabel = e.target.value; render(); },
            })
          )
        ),
        el('div', { class: 'wallet-actions' },
          uri !== `bitcoin:${addr}` && uri ? el('button', { type: 'button', onClick: () => copyText(uri, 'Payment URI copied') }, 'Copy payment URI') : null,
          receiveLabel.trim() && addr ? el('button', {
            type: 'button',
            onClick: async () => {
              try {
                await api('POST', '/labels', { kind: 'addr', reference: addr, label: receiveLabel });
                toast('Address label saved');
                await refreshAll();
              } catch (err) { toast(err.message); }
            },
          }, 'Save label') : null,
          el('button', {
            type: 'button',
            onClick: async () => {
              try {
                currentReceive = await api('POST', '/addresses/new?force=1', {});
                receiveAmount = '';
                receiveLabel = currentReceive.label || '';
                addresses = await api('GET', '/addresses');
                toast(`Generated address #${currentReceive.index}`);
                render();
              } catch (err) { toast(err.message); }
            },
          }, 'Generate new address')
        )
      )
    );

    const historyCard = el('details', { class: 'card about', open: showAddressList },
      el('summary', { onClick: () => { showAddressList = !showAddressList; } }, `Revealed receive addresses (${addresses.length})`),
      el('div', { class: 'addr-list' },
        ...addresses.map(a => el('div', { class: 'addr-row' },
          el('span', { class: 'small muted' }, `#${a.index}`),
          el('code', { class: 'mono-wrap' }, a.address),
          a.label ? el('span', { class: 'tag' }, a.label) : null,
          el('span', { class: a.used ? 'tag good' : 'tag' }, a.used ? 'Used' : 'Unused'),
          el('button', { type: 'button', class: 'small-btn', onClick: () => copyText(a.address, 'Address copied') }, 'Copy')
        ))
      )
    );

    return el('div', { class: 'wallet-stack' }, mainCard, historyCard);
  }

  function renderCoins() {
    const query = coinSearch.trim().toLowerCase();
    const filtered = utxos.filter(u => {
      if (coinFilter === 'confirmed' && !u.confirmed) return false;
      if (coinFilter === 'unconfirmed' && u.confirmed) return false;
      if (coinFilter === 'frozen' && !u.frozen) return false;
      if (query) {
        const hay = `${u.outpoint} ${u.address} ${u.label || ''}`.toLowerCase();
        if (!hay.includes(query)) return false;
      }
      return true;
    });

    const checkedList = [...checkedCoins];
    const checkedValue = utxos.filter(u => checkedCoins.has(u.outpoint)).reduce((s, u) => s + u.value, 0);

    const toolbar = el('div', { class: 'card coins-toolbar' },
      el('div', { class: 'coins-filters' },
        ...[['all', `All (${utxos.length})`], ['confirmed', 'Confirmed'], ['unconfirmed', 'Unconfirmed'], ['frozen', `Frozen (${utxos.filter(u => u.frozen).length})`]].map(([id, text]) =>
          el('button', {
            type: 'button',
            class: coinFilter === id ? 'chip-btn active' : 'chip-btn',
            onClick: () => { coinFilter = id; render(); },
          }, text)
        )
      ),
      el('div', { class: 'coins-search-row' },
        el('input', {
          type: 'search',
          value: coinSearch,
          placeholder: 'Filter by label, address, or outpoint…',
          onInput: e => { coinSearch = e.target.value; render(); },
        }),
        el('button', {
          type: 'button',
          class: 'small-btn',
          disabled: utxos.filter(u => u.confirmed && !u.frozen).length < 2,
          onClick: async () => {
            try {
              consolidatePreview = await api('POST', '/tx/consolidate', {
                selected_utxos: checkedList.length ? checkedList : null,
                fee_rate_sat_vb: fees.economy_sat_vb,
                confirmed_only: checkedList.length === 0,
                enable_rbf: true,
              });
              render();
            } catch (err) { toast(err.message); }
          },
        }, checkedList.length ? `Consolidate selected (${fees.economy_sat_vb} sat/vB)` : `Consolidate all (${fees.economy_sat_vb} sat/vB)`)
      )
    );

    const batchBar = checkedList.length ? el('div', { class: 'card batch-bar' },
      el('strong', {}, `${checkedList.length} coin${checkedList.length === 1 ? '' : 's'} selected · ${formatSats(checkedValue, unit)}`),
      el('div', { class: 'wallet-actions' },
        el('button', {
          type: 'button',
          class: 'primary',
          onClick: () => {
            sendState.strategy = 'manual';
            sendState.selectedUtxos = [...checkedList];
            sendState.preview = null;
            activeSubtab = 'send';
            toast(`${checkedList.length} coin${checkedList.length === 1 ? '' : 's'} loaded into Manual Selection`);
            render();
          },
        }, 'Spend selected →'),
        el('button', {
          type: 'button',
          onClick: async () => {
            try {
              utxos = await api('POST', '/utxos/freeze', { outpoints: checkedList, frozen: true });
              status = await api('GET', '/status');
              toast('Selected coins frozen');
              render();
            } catch (err) { toast(err.message); }
          },
        }, 'Freeze'),
        el('button', {
          type: 'button',
          onClick: async () => {
            try {
              utxos = await api('POST', '/utxos/freeze', { outpoints: checkedList, frozen: false });
              status = await api('GET', '/status');
              toast('Selected coins unfrozen');
              render();
            } catch (err) { toast(err.message); }
          },
        }, 'Unfreeze'),
        el('button', { type: 'button', class: 'small-btn', onClick: () => { checkedCoins.clear(); render(); } }, 'Clear')
      )
    ) : null;

    const consolidateCard = consolidatePreview ? renderTxPreviewCard(consolidatePreview, {
      title: 'UTXO Consolidation Preview',
      broadcastLabel: 'Sign & consolidate coins',
      onClose: () => { consolidatePreview = null; render(); },
      onBroadcast: async () => {
        try {
          const res = await api('POST', '/tx/broadcast', {
            psbt: consolidatePreview.psbt_base64,
            label: 'UTXO consolidation',
          });
          toast(`Consolidation broadcast: ${shortHex(res.txid)}`);
          consolidatePreview = null;
          checkedCoins.clear();
          activeSubtab = 'activity';
          await refreshAll();
        } catch (err) { toast(err.message); }
      },
    }) : null;

    const listCard = !filtered.length
      ? el('div', { class: 'card wallet-empty' },
          el('h3', {}, utxos.length ? 'No coins match this filter' : 'No UTXOs yet'),
          el('p', { class: 'muted' }, utxos.length ? 'Try clearing your filter or search query.' : 'Once you receive bitcoin, every spendable coin appears here for fine-grained coin control.')
        )
      : el('div', { class: 'card utxo-list' },
          ...filtered.map(u => {
            let labelDraft = u.label || '';
            const isChecked = checkedCoins.has(u.outpoint);
            return el('div', { class: `utxo-row${u.frozen ? ' frozen' : ''}` },
              el('input', {
                type: 'checkbox',
                checked: isChecked,
                'aria-label': `Select UTXO ${u.outpoint}`,
                onChange: e => {
                  if (e.target.checked) checkedCoins.add(u.outpoint);
                  else checkedCoins.delete(u.outpoint);
                  render();
                },
              }),
              el('div', { class: 'utxo-info' },
                el('div', { class: 'utxo-head' },
                  el('strong', { class: 'utxo-val' }, formatSats(u.value, unit)),
                  u.confirmed ? el('span', { class: 'tag good' }, `${u.confirmations} conf`) : el('span', { class: 'tag warn' }, 'Unconfirmed'),
                  el('span', { class: 'tag' }, `${u.keychain === 'internal' ? 'Change' : 'Receive'} #${u.derivation_index}`),
                  u.frozen ? el('span', { class: 'tag accent' }, 'Frozen') : null
                ),
                el('div', { class: 'small muted utxo-meta' },
                  el('code', {}, shortHex(u.outpoint, 12, 8)),
                  el('span', {}, shortHex(u.address, 14, 10))
                ),
                el('div', { class: 'utxo-label-row' },
                  el('input', {
                    type: 'text',
                    value: labelDraft,
                    placeholder: 'Coin label (BIP-329)…',
                    maxlength: '256',
                    onInput: e => { labelDraft = e.target.value; },
                  }),
                  el('button', {
                    type: 'button',
                    class: 'small-btn',
                    onClick: async () => {
                      try {
                        await api('POST', '/labels', { kind: 'output', reference: u.outpoint, label: labelDraft });
                        toast('Coin label saved');
                        await refreshAll();
                      } catch (err) { toast(err.message); }
                    },
                  }, 'Save')
                )
              ),
              el('div', { class: 'utxo-actions' },
                el('button', {
                  type: 'button',
                  class: 'small-btn',
                  onClick: async () => {
                    try {
                      utxos = await api('POST', '/utxos/freeze', { outpoints: [u.outpoint], frozen: !u.frozen });
                      status = await api('GET', '/status');
                      toast(u.frozen ? 'Coin unfrozen' : 'Coin frozen and excluded from spending');
                      render();
                    } catch (err) { toast(err.message); }
                  },
                }, u.frozen ? 'Unfreeze' : 'Freeze'),
                el('button', { type: 'button', class: 'small-btn', onClick: () => copyText(u.outpoint, 'Outpoint copied') }, 'Copy')
              )
            );
          })
        );

    return el('div', { class: 'wallet-stack' }, toolbar, batchBar, consolidateCard, listCard);
  }

  function renderPsbtAndBackup() {
    let revealPass = '';
    let deleteConfirm = '';
    const inspectedCurrent = Boolean(psbtInspect && psbtInput.trim() && psbtInspectedText === psbtInput.trim());

    const psbtCard = el('div', { class: 'card wallet-form' },
      el('p', { class: 'eyebrow' }, 'PSBT WORKFLOW'),
      el('h3', {}, 'Inspect, sign, or broadcast a PSBT'),
      el('p', { class: 'small muted' }, 'Paste a Base64 or Hex PSBT from a hardware wallet or Sparrow. Inspect it first to verify every destination address, output amount, and fee before signing or broadcasting.'),
      psbtError ? el('div', { class: 'notice error small' }, psbtError) : null,
      el('div', { class: 'field' },
        el('label', { for: 'psbt-raw' }, 'PSBT (Base64 or Hex)'),
        el('textarea', {
          id: 'psbt-raw',
          rows: '3',
          spellcheck: 'false',
          value: psbtInput,
          placeholder: 'cHNidP8BA…',
          onInput: e => {
            psbtInput = e.target.value;
            if (psbtInspectedText !== psbtInput.trim()) {
              psbtInspect = null;
              psbtInspectedText = '';
              psbtSignedResult = '';
            }
          },
        })
      ),
      el('div', { class: 'wallet-actions' },
        el('button', {
          type: 'button',
          class: inspectedCurrent ? '' : 'primary',
          onClick: async () => {
            psbtError = ''; psbtSignedResult = '';
            const trimmed = psbtInput.trim();
            try {
              psbtInspect = await api('POST', '/psbt/inspect', { psbt: trimmed });
              psbtInspectedText = trimmed;
              render();
            } catch (err) { psbtError = err.message; psbtInspect = null; psbtInspectedText = ''; render(); }
          },
        }, 'Inspect PSBT'),
        status.can_sign ? el('button', {
          type: 'button',
          disabled: !inspectedCurrent,
          title: inspectedCurrent ? 'Sign this inspected PSBT' : 'Inspect the PSBT to verify recipients before signing',
          onClick: async () => {
            psbtError = '';
            try {
              const res = await api('POST', '/psbt/sign', { psbt: psbtInspectedText });
              psbtSignedResult = res.psbt_base64;
              toast(res.finalized ? 'PSBT signed and finalized' : 'PSBT partially signed');
              render();
            } catch (err) { psbtError = err.message; render(); }
          },
        }, 'Sign PSBT') : null,
        el('button', {
          type: 'button',
          class: inspectedCurrent ? 'primary' : '',
          disabled: !inspectedCurrent,
          title: inspectedCurrent ? 'Broadcast this inspected PSBT' : 'Inspect the PSBT to verify recipients before broadcasting',
          onClick: async () => {
            psbtError = '';
            try {
              const res = await api('POST', '/tx/broadcast', { psbt: psbtInspectedText });
              toast(`Broadcast complete: ${shortHex(res.txid)}`);
              psbtInput = ''; psbtInspect = null; psbtInspectedText = ''; psbtSignedResult = '';
              activeSubtab = 'activity';
              await refreshAll();
            } catch (err) { psbtError = err.message; render(); }
          },
        }, status.can_sign ? 'Sign & broadcast' : 'Finalize & broadcast')
      ),
      psbtInspect ? el('div', { class: 'psbt-summary' },
        el('div', { class: 'tx-flow-grid' },
          el('div', { class: 'tx-flow-col' },
            el('h4', {}, `Inputs (${psbtInspect.inputs.length})${psbtInspect.total_input_sats != null ? ` · ${formatSats(psbtInspect.total_input_sats, unit)}` : ''}`),
            el('ul', { class: 'io-list' },
              ...psbtInspect.inputs.map(inp => el('li', {},
                el('div', { class: 'io-main' },
                  el('code', {}, shortHex(inp.outpoint, 12, 8)),
                  inp.label ? el('span', { class: 'tag' }, inp.label) : null
                ),
                el('strong', {}, inp.value != null ? formatSats(inp.value, unit) : 'Unknown')
              ))
            )
          ),
          el('div', { class: 'tx-flow-col' },
            el('h4', {}, `Outputs (${psbtInspect.outputs.length}) · ${formatSats(psbtInspect.total_output_sats, unit)}`),
            el('ul', { class: 'io-list' },
              ...psbtInspect.outputs.map(out => el('li', {},
                el('div', { class: 'io-main' },
                  el('code', { class: 'mono-wrap' }, out.address || 'OP_RETURN'),
                  out.is_change ? el('span', { class: 'tag accent' }, 'Change') : out.is_ours ? el('span', { class: 'tag good' }, 'Your wallet') : el('span', { class: 'tag warn' }, 'External recipient')
                ),
                el('strong', {}, formatSats(out.value, unit))
              ))
            )
          )
        ),
        el('dl', { class: 'preview-metrics' },
          el('div', {}, el('dt', {}, 'TXID'), el('dd', {}, shortHex(psbtInspect.txid))),
          el('div', {}, el('dt', {}, 'Status'), el('dd', {}, psbtInspect.is_finalized ? 'Finalized (ready to broadcast)' : 'Unsigned / partial')),
          el('div', {}, el('dt', {}, 'Fee'), el('dd', {}, psbtInspect.fee_sats != null ? `${formatSats(psbtInspect.fee_sats, unit)} (${psbtInspect.fee_rate_sat_vb} sat/vB)` : 'Unknown')),
          el('div', {}, el('dt', {}, 'RBF'), el('dd', {}, psbtInspect.signals_rbf ? 'Enabled' : 'Disabled'))
        )
      ) : null,
      psbtSignedResult ? el('div', { class: 'field' },
        el('label', {}, 'Signed PSBT (Base64)'),
        el('div', { class: 'copy-field' },
          el('input', { value: psbtSignedResult, readOnly: true, spellcheck: 'false' }),
          el('button', { type: 'button', onClick: () => copyText(psbtSignedResult, 'Signed PSBT copied') }, 'Copy')
        )
      ) : null
    );

    const descriptorsCard = el('div', { class: 'card wallet-form' },
      el('p', { class: 'eyebrow' }, 'OUTPUT DESCRIPTORS & LABELS'),
      el('h3', {}, 'Watch-only export & BIP-329 labels'),
      el('div', { class: 'field' },
        el('label', { for: 'desc-ext' }, 'External (receive) descriptor'),
        el('div', { class: 'copy-field' },
          el('input', { id: 'desc-ext', value: status.external_descriptor_public || '', readOnly: true, spellcheck: 'false' }),
          el('button', { type: 'button', onClick: () => copyText(status.external_descriptor_public || '', 'External descriptor copied') }, 'Copy')
        )
      ),
      el('div', { class: 'field' },
        el('label', { for: 'desc-int' }, 'Internal (change) descriptor'),
        el('div', { class: 'copy-field' },
          el('input', { id: 'desc-int', value: status.internal_descriptor_public || '', readOnly: true, spellcheck: 'false' }),
          el('button', { type: 'button', onClick: () => copyText(status.internal_descriptor_public || '', 'Internal descriptor copied') }, 'Copy')
        )
      ),
      el('div', { class: 'wallet-actions' },
        el('button', {
          type: 'button',
          onClick: async () => {
            try {
              const records = await api('GET', '/labels');
              labelsExportJson = formatBip329Jsonl(records);
              copyText(labelsExportJson, `Exported ${records.length} BIP-329 label(s) as JSONL`);
              render();
            } catch (err) { toast(err.message); }
          },
        }, 'Export BIP-329 labels (.jsonl)')
      ),
      labelsExportJson ? el('textarea', { rows: '4', readOnly: true, spellcheck: 'false', value: labelsExportJson }) : null,
      el('div', { class: 'field' },
        el('label', { for: 'labels-import' }, 'Import BIP-329 labels (JSON Lines or JSON array)'),
        el('textarea', {
          id: 'labels-import',
          rows: '3',
          spellcheck: 'false',
          value: labelsImportJson,
          placeholder: '{"type":"tx","ref":"...","label":"Savings"}\n{"type":"addr","ref":"...","label":"Deposit"}',
          onInput: e => { labelsImportJson = e.target.value; },
        })
      ),
      el('div', { class: 'wallet-actions' },
        el('button', {
          type: 'button',
          onClick: async () => {
            try {
              const records = parseBip329Input(labelsImportJson);
              const res = await api('POST', '/labels/import', { records });
              labelsImportJson = '';
              toast(`Imported ${res.imported} label(s)`);
              await refreshAll();
            } catch (err) { toast(err.message); }
          },
        }, 'Import labels')
      )
    );

    const revealCard = status.mode === 'hot' ? el('div', { class: 'card wallet-form' },
      el('p', { class: 'eyebrow' }, 'SEED BACKUP'),
      el('h3', {}, 'Reveal recovery phrase'),
      httpNotice(),
      revealedMnemonic
        ? el('div', {},
            el('ol', { class: 'seed-grid' },
              ...revealedMnemonic.mnemonic.split(/\s+/).map((w, i) => el('li', { class: 'seed-word' },
                el('span', { class: 'seed-idx' }, `${i + 1}.`),
                el('strong', {}, w)
              ))
            ),
            revealedMnemonic.has_bip39_passphrase ? el('p', { class: 'small muted' }, 'Note: this wallet also uses a BIP39 passphrase.') : null,
            el('div', { class: 'wallet-actions' },
              el('button', { type: 'button', onClick: () => copyText(revealedMnemonic.mnemonic, 'Recovery phrase copied') }, 'Copy phrase'),
              el('button', { type: 'button', onClick: () => { revealedMnemonic = null; render(); } }, 'Hide phrase')
            )
          )
        : el('div', { class: 'copy-field' },
            el('input', {
              type: 'password',
              placeholder: 'Enter wallet passphrase to reveal seed…',
              onInput: e => { revealPass = e.target.value; },
            }),
            el('button', {
              type: 'button',
              onClick: async () => {
                try {
                  revealedMnemonic = await api('POST', '/reveal-mnemonic', { passphrase: revealPass });
                  render();
                } catch (err) { toast(err.message); }
              },
            }, 'Reveal')
          )
    ) : null;

    const deleteBtn = el('button', {
      type: 'button',
      class: 'danger-btn',
      disabled: true,
      onClick: async () => {
        try {
          status = await api('DELETE', '/wallet', {});
          utxos = []; transactions = []; addresses = []; currentReceive = null;
          revealedMnemonic = null;
          toast('Wallet removed from this Umbrel');
          render();
        } catch (err) { toast(err.message); }
      },
    }, 'Delete wallet');

    const dangerCard = el('div', { class: 'card danger-card' },
      el('p', { class: 'eyebrow' }, 'DANGER ZONE'),
      el('h3', {}, 'Remove wallet from this Umbrel'),
      el('p', { class: 'small muted' }, 'Deletes the local wallet database, labels, and encrypted seed file. Make sure you have your recovery phrase backed up first.'),
      el('div', { class: 'copy-field' },
        el('input', {
          type: 'text',
          placeholder: 'Type DELETE to confirm',
          onInput: e => { deleteConfirm = e.target.value; deleteBtn.disabled = deleteConfirm.trim() !== 'DELETE'; },
        }),
        deleteBtn
      )
    );

    return el('div', { class: 'wallet-stack' }, psbtCard, descriptorsCard, revealCard, dangerCard);
  }

  function renderActiveWallet() {
    const unconfCount = transactions.filter(t => !t.confirmed).length;
    const subnav = el('div', { class: 'wallet-subnav', role: 'tablist', 'aria-label': 'Wallet views' },
      ...[
        ['activity', 'Activity', unconfCount > 0 ? String(unconfCount) : ''],
        ['send', 'Send', sendState.selectedUtxos.length ? String(sendState.selectedUtxos.length) : ''],
        ['receive', 'Receive', ''],
        ['coins', 'Coins', utxos.length ? String(utxos.length) : ''],
        ['psbt', 'PSBT & Backup', ''],
      ].map(([id, label, badge]) => el('button', {
        type: 'button',
        role: 'tab',
        'aria-selected': activeSubtab === id ? 'true' : 'false',
        class: activeSubtab === id ? 'subtab active' : 'subtab',
        onClick: () => { activeSubtab = id; render(); },
      }, label, badge ? el('span', { class: 'subtab-badge' }, badge) : null))
    );

    let panel;
    if (activeSubtab === 'activity') panel = renderActivity();
    else if (activeSubtab === 'send') panel = renderSend();
    else if (activeSubtab === 'receive') panel = renderReceive();
    else if (activeSubtab === 'coins') panel = renderCoins();
    else panel = renderPsbtAndBackup();

    return el('div', { class: 'wallet-workspace' }, renderHero(), subnav, panel);
  }

  function render() {
    if (!container) return;
    const nodes = [];
    if (errorBanner) {
      nodes.push(el('div', { class: 'notice error', role: 'alert' }, errorBanner));
    }
    if (!enabled) {
      nodes.push(renderDisabled());
    } else if (backupMnemonic) {
      nodes.push(renderBackupPrompt());
    } else if (loading && !status) {
      nodes.push(el('div', { class: 'card wallet-empty' }, el('p', { class: 'muted' }, 'Connecting to your BDK wallet…')));
    } else if (!status || !status.initialized) {
      nodes.push(renderSetup());
    } else if (!status.unlocked) {
      nodes.push(renderLocked());
    } else {
      nodes.push(renderActiveWallet());
    }
    container.replaceChildren(...nodes);
  }

  return {
    setEnabled(next) {
      const changed = enabled !== Boolean(next);
      enabled = Boolean(next);
      if (!enabled) {
        status = null;
        backupMnemonic = null;
        revealedMnemonic = null;
        errorBanner = '';
      } else if (changed && location.hash === '#wallet') {
        refreshAll();
      }
      render();
    },
    onEnter() {
      if (enabled) refreshAll();
      else render();
    },
    isEnabled() {
      return enabled;
    },
  };
}
