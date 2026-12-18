use bdk_electrum::electrum_client::{Client, ConfigBuilder, ElectrumApi};
use bdk_electrum::BdkElectrumClient;
use bdk_wallet::bitcoin::{Network, Transaction, Txid};
use bdk_wallet::PersistedWallet;
use serde::Serialize;

const STOP_GAP: usize = 25;
const BATCH_SIZE: usize = 10;

#[derive(Debug, Clone)]
pub struct ElectrumConfig {
    pub url: String,
    pub timeout_secs: u8,
}

impl ElectrumConfig {
    pub fn from_env() -> Self {
        let url = if let Ok(explicit) = std::env::var("ELECTRUM_URL") {
            explicit
        } else {
            let host =
                std::env::var("NODE_HOST").unwrap_or_else(|_| "rbitcoin-node_node_1".to_string());
            let port = std::env::var("ELECTRUM_PORT").unwrap_or_else(|_| "50001".to_string());
            format!("tcp://{host}:{port}")
        };
        let timeout_secs = std::env::var("ELECTRUM_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(15);
        Self { url, timeout_secs }
    }

    pub fn connect(&self) -> Result<Client, String> {
        let cfg = ConfigBuilder::new()
            .timeout(Some(std::time::Duration::from_secs(self.timeout_secs as u64)))
            .retry(1)
            .build();
        Client::from_config(&self.url, cfg).map_err(|e| {
            format!(
                "Cannot reach your rbitcoin node's Electrum server ({}): {e}",
                self.url
            )
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FeeEstimates {
    pub priority_sat_vb: f64,
    pub normal_sat_vb: f64,
    pub economy_sat_vb: f64,
    pub minimum_sat_vb: f64,
    pub source: String,
}

pub fn network_from_genesis_hash(genesis_hex: &str) -> Option<Network> {
    // Electrum server.features returns the genesis block hash in display (big-endian) hex.
    match genesis_hex.to_lowercase().as_str() {
        "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f" => {
            Some(Network::Bitcoin)
        }
        "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206" => {
            Some(Network::Regtest)
        }
        "00000008819873e925422c1ff0f99f7cc9bbb232af63a077a480a3633bee1ef6" => Some(Network::Signet),
        "000000000933ea01ad0ee984209779baaec3ced90fa3f408719526f8d77f4943" => {
            Some(Network::Testnet)
        }
        "00000000da84f2bafbbc53dee25a72ae507ff4914b867c565be350b0da8bf043" => {
            Some(Network::Testnet4)
        }
        _ => None,
    }
}

pub fn network_name(network: Network) -> &'static str {
    match network {
        Network::Bitcoin => "mainnet",
        Network::Testnet => "testnet",
        Network::Testnet4 => "testnet4",
        Network::Signet => "signet",
        Network::Regtest => "regtest",
    }
}

pub fn parse_network(name: &str) -> Result<Network, String> {
    match name.trim().to_lowercase().as_str() {
        "mainnet" | "bitcoin" | "main" => Ok(Network::Bitcoin),
        "regtest" => Ok(Network::Regtest),
        "signet" => Ok(Network::Signet),
        "testnet" | "testnet3" => Ok(Network::Testnet),
        "testnet4" => Ok(Network::Testnet4),
        other => Err(format!("Unsupported Bitcoin network: {other}")),
    }
}

pub fn detect_network(cfg: &ElectrumConfig) -> Result<Network, String> {
    if let Ok(override_net) = std::env::var("WALLET_NETWORK") {
        if !override_net.trim().is_empty() {
            return parse_network(&override_net);
        }
    }
    let client = cfg.connect()?;
    let features = client
        .server_features()
        .map_err(|e| format!("Electrum server.features failed: {e}"))?;
    let mut genesis_bytes = features.genesis_hash;
    genesis_bytes.reverse();
    let display_hex = hex::encode(genesis_bytes);
    if let Some(net) = network_from_genesis_hash(&display_hex) {
        return Ok(net);
    }
    // Also check unreversed in case a server returns little-endian bytes.
    let raw_hex = hex::encode(features.genesis_hash);
    network_from_genesis_hash(&raw_hex)
        .ok_or_else(|| format!("Unrecognized chain genesis hash from Electrum: {display_hex}"))
}

pub fn sync_wallet<P: bdk_wallet::WalletPersister>(
    cfg: &ElectrumConfig,
    wallet: &mut PersistedWallet<P>,
    persister: &mut P,
    full_scan: bool,
) -> Result<u32, String>
where
    P::Error: std::fmt::Display,
{
    let raw_client = cfg.connect()?;
    let client = BdkElectrumClient::new(raw_client);

    // Populate tx cache so already-known transactions are not re-fetched.
    client.populate_tx_cache(wallet.tx_graph().full_txs().map(|tx_node| tx_node.tx));

    if full_scan {
        let request = wallet.start_full_scan();
        let update = client
            .full_scan(request, STOP_GAP, BATCH_SIZE, true)
            .map_err(|e| format!("Electrum full scan failed: {e}"))?;
        wallet
            .apply_update(update)
            .map_err(|e| format!("Failed to apply full scan update: {e}"))?;
    } else {
        let request = wallet.start_sync_with_revealed_spks();
        let update = client
            .sync(request, BATCH_SIZE, true)
            .map_err(|e| format!("Electrum sync failed: {e}"))?;
        wallet
            .apply_update(update)
            .map_err(|e| format!("Failed to apply sync update: {e}"))?;
    }

    wallet
        .persist(persister)
        .map_err(|e| format!("Failed to persist wallet state: {e}"))?;

    Ok(wallet.local_chain().tip().height())
}

pub fn broadcast_tx(cfg: &ElectrumConfig, tx: &Transaction) -> Result<Txid, String> {
    let raw_client = cfg.connect()?;
    let client = BdkElectrumClient::new(raw_client);
    client
        .transaction_broadcast(tx)
        .map_err(|e| format!("Broadcast rejected by node: {e}"))
}

pub fn fetch_tx(cfg: &ElectrumConfig, txid: Txid) -> Result<Transaction, String> {
    let raw_client = cfg.connect()?;
    raw_client
        .transaction_get(&txid)
        .map_err(|e| format!("Could not fetch transaction {txid} from node: {e}"))
}

pub fn estimate_fees(cfg: &ElectrumConfig) -> FeeEstimates {
    let Ok(client) = cfg.connect() else {
        return FeeEstimates {
            priority_sat_vb: 5.0,
            normal_sat_vb: 2.0,
            economy_sat_vb: 1.0,
            minimum_sat_vb: 1.0,
            source: "fallback".to_string(),
        };
    };

    // Electrum returns BTC/kB -> sat/vB = btc_per_kb * 100_000.0 (100_000_000 / 1000).
    let relay = client
        .relay_fee()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|btc_per_kb| (btc_per_kb * 100_000.0).max(0.1))
        .unwrap_or(1.0);

    let est = |blocks: usize| -> Option<f64> {
        client
            .estimate_fee(blocks, None)
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|btc_per_kb| (btc_per_kb * 100_000.0).max(relay))
    };

    let p = est(1);
    let n = est(3);
    let e = est(6);

    let has_node_est = p.is_some() || n.is_some() || e.is_some();
    let min_fee = round_fee(relay.max(1.0));
    let economy = round_fee(e.unwrap_or(min_fee).max(min_fee));
    let normal = round_fee(n.unwrap_or((economy * 1.5).max(min_fee + 1.0)).max(economy));
    let priority = round_fee(p.unwrap_or((normal * 1.5).max(normal + 1.0)).max(normal));

    FeeEstimates {
        priority_sat_vb: priority,
        normal_sat_vb: normal,
        economy_sat_vb: economy,
        minimum_sat_vb: round_fee(relay),
        source: if has_node_est {
            "rbitcoin".to_string()
        } else {
            "relay_fallback".to_string()
        },
    }
}

fn round_fee(v: f64) -> f64 {
    (v * 10.0).ceil() / 10.0
}
