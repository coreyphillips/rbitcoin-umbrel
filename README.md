# rbitcoin for Umbrel

Connect your Electrum wallets to a Bitcoin full node running on your own Umbrel. rbitcoin downloads the blockchain, validates blocks, and indexes wallet history in a single Rust process. [Upstream rbitcoin project](https://github.com/rbitcoin-org/rbitcoin)

<p align="center">
  <img src="docs/images/dashboard-ready.png" alt="Dashboard of a synced node showing block height, peers, and wallet readiness" width="49%">
  <img src="docs/images/dashboard-sync.png" alt="Dashboard during the first sync showing download progress and network traffic" width="49%">
</p>
<p align="center"><sub>A synced node and a node catching up, shown with sample data.</sub></p>

## Install

1. Open **App Store** on your Umbrel and select **Community App Stores**.
2. Add this store using `https://github.com/coreyphillips/rbitcoin-umbrel`.
3. Install **rbitcoin** and open it from the Umbrel home screen. The dashboard tracks the first sync and tells you when wallets can connect.

## Connect a wallet

Once the dashboard says **Ready for wallets**, open **Connect a wallet** to copy the address for your device. In Beignet, select the **Umbrel rbitcoin** preset.

| Where your wallet runs | Electrum server |
| --- | --- |
| Another app on the same Umbrel | `rbitcoin-node_node_1:50001` |
| A phone or computer on your home network | `umbrel.local:50011` or your Umbrel's LAN IP on port `50011` |

Select plain TCP (SSL/TLS off) in the wallet's server settings. Keep this port on your home network.

## Hardware and first sync

- **Hardware.** The app supports x86_64 and arm64 machines, including Umbrel Home and Raspberry Pi. Use an SSD. A 16 GiB machine can follow the chain tip, and a first sync with less memory spends more time reading from disk. [Memory guide](https://github.com/rbitcoin-org/rbitcoin/blob/f7229486b1446215d4feb11b57c82ddb4bf663f4/docs/ibd-memory.md#hard-ram-page-cache-working-set)
- **Storage.** Plan for a 1 TB drive. The full mainnet store measured 762 GiB in November 2026 and grows as new blocks arrive. [Storage measurements](https://github.com/rbitcoin-org/rbitcoin/blob/f7229486b1446215d4feb11b57c82ddb4bf663f4/docs/operator/mainnet.md#what-you-are-running)
- **Time.** Upstream measured just over eight hours for the first sync and wallet indexing on a laptop with 32 GiB of RAM and an NVMe SSD. A smaller machine or slower drive can take a day or more. [First sync measurements](https://github.com/rbitcoin-org/rbitcoin/blob/f7229486b1446215d4feb11b57c82ddb4bf663f4/docs/operator/mainnet.md#catch-up)

By default, rbitcoin skips historical script and signature checks through mainnet block 966143 on the chain anchored by that block. It still checks headers, transaction structure, spends, maturity, and fees, and fully validates later blocks. For full script checks from genesis, set `--milestone 0` in the node's Compose command before the first sync. [Validation policy](https://github.com/rbitcoin-org/rbitcoin/blob/f7229486b1446215d4feb11b57c82ddb4bf663f4/docs/operator/mainnet.md#what-you-are-running)

## Settings and updates

Use **Settings** in the dashboard to adjust peer limits, mempool capacity, or logging. Save your changes and restart the app from Umbrel to apply them. Saved settings carry over across updates.

You can also enable the optional built-in BDK on-chain wallet from **Settings** (disabled by default). Toggling it takes effect immediately without restarting the node, and supports encrypted hot wallets as well as watch-only PSBT workflows with coin selection, UTXO freezing, RBF, and CPFP. [Dashboard guide](docs/dashboard.md)

When updating from app 0.9.99-2, rbitcoin 0.10.99 converts your chain data in place on first start. To keep the option to roll back, stop the app and copy `~/umbrel/app-data/rbitcoin-node/data` before updating. The old version needs that copy, and Umbrel backups exclude this directory. [Storage upgrade guide](https://github.com/rbitcoin-org/rbitcoin/blob/f7229486b1446215d4feb11b57c82ddb4bf663f4/docs/operator/storage.md#schema-upgrade)

<details>
<summary>Releasing an app update</summary>

Umbrel installs directly from this repository's `main` branch. Publish the new image before changing the version shown in the store.

1. Pin an upstream `master` commit, its Cargo workspace version, and its Rust toolchain image in `docker/Dockerfile`. Build the `build` stage on `linux/amd64` and `linux/arm64`, record the two reported node SHA-256 checksums, then rebuild to verify them. Merge the build changes after both regtest smoke jobs pass.
2. Push a signed, annotated tag named `v<upstream version>-<app patch>` on the merge commit. Start the app patch at 1 for a new workspace version, and increment it for subsequent builds. The `build-image` workflow publishes the multi-platform image to `ghcr.io/coreyphillips/rbitcoin-umbrel`.
3. Inspect the published tag with `docker buildx imagetools inspect` and verify that the image is publicly readable. In one release PR, update the version and release notes in `rbitcoin-node/umbrel-app.yml` and pin both the `node` and `settings` services in `rbitcoin-node/docker-compose.yml` to that tag and index digest.

See the [dashboard and runtime test instructions](docs/dashboard.md#verification).

</details>

## License

The Umbrel packaging is [MIT licensed](LICENSE). rbitcoin is available under MIT or Apache-2.0.
