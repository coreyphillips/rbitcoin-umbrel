# rbitcoin dashboard and saved defaults

The rbitcoin app includes a responsive dashboard with three default views and an optional fourth view:

- **Overview:** sync or indexing progress, block height history, measured download traffic, peer transports, mempool capacity, minimum fee rate, uptime, and process memory.
- **Wallet (opt-in):** built-in BDK on-chain Bitcoin wallet connected directly to your node's Electrum server, with coin selection strategies, UTXO freezing, RBF fee bumping/cancellation, CPFP acceleration, BIP-329 labels, and watch-only PSBT support.
- **Connect a wallet:** separate home-network and internal addresses, copy controls, connection readiness, and setup instructions.
- **Settings:** persistent node defaults, the values used at the last node launch, pending restart status, the built-in wallet toggle, and browser display preferences.

The dashboard and settings service ship in app version 0.8.99-2. Both app services use the same published image digest; the upstream node binary is unchanged from 0.8.99-1.

## What is measured

The page polls `/readyz`, `/progress`, and `/metrics` through nginx. Only a successful readiness response marks the node ready. An index stage's percentage is labeled as stage progress. During catch-up, a header height ahead of the block height supplies the target; otherwise the target is estimated from the tip block time and the ten-minute target interval. An estimated percentage cannot mark the node ready.

Charts collect samples in the current tab, retain up to one hour, and reset on reload. The chart window can be five minutes, fifteen minutes, or one hour. Rates use counter deltas and actual elapsed time. Missing metrics produce gaps, and counter resets or node restarts do not produce negative rates. Pace estimates require at least one minute of observed forward progress and reset on a gap, restart, or rollback. An unavailable metric is never displayed as zero.

Mempool capacity is measured in transaction weight units. Upstream's `--mempool-size-mb` flag is misleadingly named: a value of 300 means 300 million weight units, corresponding to a capacity of 75 million virtual bytes. It is not a 300 MB process-memory limit. The capacity chart uses the node's live reported cap, so a saved but unapplied setting does not change its denominator.

## Saved node settings

| Setting | Default | Accepted values | Node flag |
| --- | --- | --- | --- |
| Outbound peer limit | 16 | 1 to 128 | `--max-outbound` |
| Inbound peer limit | 200 | 0 to 1000 | `--max-inbound` |
| Mempool capacity | 300 million WU | 1 to 16384 million WU | `--mempool-size-mb` |
| Log detail | info | error, warn, info, debug, trace, off | `--log-level` |
| Built-in on-chain wallet | off (`false`) | `true`, `false` | Runs `rbitcoin-wallet` (no node restart required) |

These are deliberate dashboard bounds, not a claim that all values are suitable for every machine. Defaults match the pinned upstream node. Network, data paths, listeners, validation policy, and indexing flags remain operator-managed in compose.

### Built-in on-chain wallet (BDK)

When **Enable built-in on-chain wallet** is turned on in Settings, the settings service starts the localhost-only `rbitcoin-wallet` binary (`127.0.0.1:9334`) powered by `bdk_wallet` and `bdk_electrum` talking directly to `rbitcoin-node` over Electrum. Toggling the wallet takes effect immediately without restarting the node. When disabled, the wallet process is stopped, memory is cleared, and `/api/wallet/*` returns HTTP 403.

- **Security:** Every `/api/wallet/*` request passes through the same `SourceGuard` and same-origin/CSRF checks as `/api/settings`. Hot wallet seeds and private descriptors are encrypted at rest in `${APP_DATA_DIR}/settings/wallet/secrets.enc.json` using Argon2id + ChaCha20-Poly1305 (`0600` permissions). Locking unloads the active wallet session and requires your passphrase before signing or deleting the wallet; disabling the wallet stops the `rbitcoin-wallet` process. Watch-only mode imports public descriptors or `xpub`/`zpub`/`ypub` keys (with optional master fingerprint and derivation path) so private keys never touch the Umbrel.
- **Coin control & fee management:** Supports Native SegWit (BIP84) and Taproot (BIP86), Branch & Bound / Largest First / Smallest First / Oldest First / Manual coin selection, UTXO freezing (BDK locked outpoints), multi-recipient batching, UTXO consolidation, BIP 125 RBF fee bumping and cancel-to-self, CPFP package fee calculation, BIP-329 JSON Lines label export/import, and PSBT inspection, signing, and broadcasting.

`settings.json` and `launched.json` live in `${APP_DATA_DIR}/settings`, outside the chain data and the replaceable web assets. The settings service runs as uid 1000 and atomically saves validated JSON with a revision check. Conflicting edits from another browser return HTTP 409. Restoring defaults fills a draft for review; the user still chooses Save changes.

The node launcher reads the saved defaults, prepends their CLI arguments, records those values plus any explicit compose overrides in `launched.json`, and execs the node. Docker's stop signal still reaches the node directly. There is no Docker socket or restart endpoint. To apply a saved change, restart the app in Umbrel and allow the store to flush normally. Last-launched values describe the launch attempt, not a guarantee that the node is healthy; Overview reports live readiness.

The settings service has no published host port. It accepts requests only from the web container, with nginx's overwritten client address identifying either this app's legacy proxy container or the Docker bridge host used by Umbrel 2's native app gateway. Container addresses come from Docker DNS; the host address comes from the container's default route. Both are refreshed every five seconds. Unresolved or unknown sources are denied. Browser writes additionally require a same-origin `Origin`, JSON, and a custom header, with no CORS support. The web container preserves the browser Host header. `WEB_HOST` and `APP_PROXY_HOSTS` are operator-only environment overrides for deployments with different container names. An unrelated app cannot bypass Umbrel authentication by calling the API or nginx directly.

Appearance (device, light, or dark), refresh frequency (5, 10, or 30 seconds), and chart window are stored in browser local storage. If storage is unavailable, preferences work for the current visit and the page says they were not persisted.

## Verification

From the repository root:

```sh
python3 -m unittest discover -s docker/tests -p 'test_*.py'
node --test docker/tests/model.test.mjs
```

The browser test uses Playwright installed outside the repository:

```sh
npm install --prefix /tmp/rbitcoin-browser playwright@1.62.1
/tmp/rbitcoin-browser/node_modules/.bin/playwright install chromium
PLAYWRIGHT_MODULE=/tmp/rbitcoin-browser/node_modules/playwright \
  node docker/tests/browser.test.mjs
```

Set `SCREENSHOT_DIR` to an existing directory to capture desktop, mobile, and dark-mode screenshots. The README and app store images come from `scripts/screenshots.mjs` instead, which takes the same `PLAYWRIGHT_MODULE` and `CHROMIUM_PATH` and replays 15 minutes of sample metrics so the charts fill. Browser fixtures are test-only and are never shipped with the dashboard. The test covers ready, syncing, indexing, offline, and missing-metric states; saving and restoring settings; a conflicting save; persisted display choices; copying addresses; and overflow checks from 320 to 1440 pixels.

For the actual image and backend:

```sh
docker buildx build --load --platform linux/amd64 \
  -f docker/Dockerfile -t rbitcoin:dashboard .
sh docker/tests/smoke.sh
```

The runtime smoke uses unique temporary containers, private volumes, an isolated regtest node, and a localhost-only web port. It checks the actual nginx module MIME type, legacy proxy chain, and native host gateway path, rejects cross-origin and direct-app writes, saves settings, checks a clean stop, restarts the node, and verifies that the reported mempool cap changed. It cleans up its containers, network, and volumes. It never mounts an installed app or mainnet data. The existing Electrum and node lifecycle smoke remains in CI alongside these checks.

## Development and release

`docker/compose.dashboard.yml` selects the local `rbitcoin:dashboard` image for both app services. Combine it with the base app compose file in an Umbrel development environment, where Umbrel supplies its authenticated gateway and shared app network. For isolated local verification, use the regtest smoke above instead of starting mainnet.

Release the image before updating the app store configuration. After publishing a new app tag, pin both `node` and `settings` to its verified digest and update the app manifest version and release notes together. Keep the settings volume on both services, the `WEB_HOST` and `APP_PROXY_HOSTS` environment on `settings` (the names its write guard admits, which follow the app id), and the `SETTINGS_HOST` environment and nginx substitution filter on `web` in place. Explicit node command flags override saved settings, so the normal release command leaves the editable settings out.

Run the release checks and the runtime smoke against the published image before merging the release configuration. No chain-data migration or fresh sync is needed for the 0.8.99-2 dashboard update.
