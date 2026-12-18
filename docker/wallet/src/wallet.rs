use crate::crypto::{decrypt_bytes, encrypt_bytes};
use crate::electrum::{
    broadcast_tx, detect_network, estimate_fees, fetch_tx, network_name, parse_network,
    sync_wallet, ElectrumConfig, FeeEstimates,
};
use crate::store::{
    Bip329Record, LabelBook, ScriptType, WalletMetadata, WalletMode, WalletPaths, WalletSecrets,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use bdk_wallet::bitcoin::bip32::Xpriv;
use bdk_wallet::bitcoin::psbt::Psbt;
use bdk_wallet::bitcoin::secp256k1::Secp256k1;
use bdk_wallet::bitcoin::{
    Address, Amount, FeeRate, Network, OutPoint, Script, Sequence, TxIn, Txid, Weight,
};
use bdk_wallet::chain::ChainPosition;
use bdk_wallet::coin_selection::{
    decide_change, BranchAndBoundCoinSelection, CoinSelectionAlgorithm, CoinSelectionResult,
    InsufficientFunds, LargestFirstCoinSelection, OldestFirstCoinSelection, SingleRandomDraw,
};
use bdk_wallet::file_store::Store;
use bdk_wallet::keys::bip39::{Language, Mnemonic};
use bdk_wallet::template::{Bip84, Bip86, DescriptorTemplate};
use bdk_wallet::{
    ChangeSet, KeychainKind, LocalOutput, PersistedWallet, SignOptions, Wallet, WeightedUtxo,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const STORE_MAGIC: &[u8] = b"rbitcoin-wallet-v1";

#[derive(Debug, Default, Clone, Copy)]
pub struct SmallestFirstCoinSelection;

impl CoinSelectionAlgorithm for SmallestFirstCoinSelection {
    fn coin_select<R: bdk_wallet::bitcoin::key::rand::RngCore>(
        &self,
        required_utxos: Vec<WeightedUtxo>,
        mut optional_utxos: Vec<WeightedUtxo>,
        fee_rate: FeeRate,
        target_amount: Amount,
        drain_script: &Script,
        _: &mut R,
    ) -> Result<CoinSelectionResult, InsufficientFunds> {
        optional_utxos.sort_unstable_by_key(|wu| wu.utxo.txout().value);
        let utxos = required_utxos
            .into_iter()
            .map(|u| (true, u))
            .chain(optional_utxos.into_iter().map(|u| (false, u)));

        let mut selected_amount = Amount::ZERO;
        let mut total_weight = Weight::ZERO;
        let mut selected = Vec::new();

        for (must_use, weighted_utxo) in utxos {
            if must_use || selected_amount < target_amount + fee_rate * total_weight {
                total_weight += TxIn::default()
                    .segwit_weight()
                    .checked_add(weighted_utxo.satisfaction_weight)
                    .expect("weight overflow");
                selected_amount += weighted_utxo.utxo.txout().value;
                selected.push(weighted_utxo.utxo);
            }
        }

        let fee_amount = fee_rate * total_weight;
        let needed = target_amount + fee_amount;
        if selected_amount < needed {
            return Err(InsufficientFunds {
                needed,
                available: selected_amount,
            });
        }
        let remaining = selected_amount - needed;
        let excess = decide_change(remaining, fee_rate, drain_script);
        Ok(CoinSelectionResult {
            selected,
            fee_amount,
            excess,
        })
    }
}

pub struct LoadedWallet {
    pub wallet: PersistedWallet<Store<ChangeSet>>,
    pub store: Store<ChangeSet>,
    pub meta: WalletMetadata,
    pub network: Network,
    pub can_sign: bool,
}

pub struct WalletService {
    pub paths: WalletPaths,
    pub electrum: ElectrumConfig,
    pub loaded: Option<LoadedWallet>,
}

#[derive(Debug, Serialize)]
pub struct WalletStatusResponse {
    pub initialized: bool,
    pub unlocked: bool,
    pub mode: Option<WalletMode>,
    pub script_type: Option<ScriptType>,
    pub name: Option<String>,
    pub network: Option<String>,
    pub can_sign: bool,
    pub tip_height: Option<u32>,
    pub last_synced_at: Option<u64>,
    pub balance: Option<BalanceDto>,
    pub utxo_count: usize,
    pub frozen_count: usize,
    pub tx_count: usize,
    pub external_descriptor_public: Option<String>,
    pub internal_descriptor_public: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BalanceDto {
    pub confirmed: u64,
    pub trusted_pending: u64,
    pub untrusted_pending: u64,
    pub immature: u64,
    pub total: u64,
    pub spendable: u64,
    pub frozen: u64,
}

#[derive(Debug, Deserialize)]
pub struct CreateWalletRequest {
    pub name: Option<String>,
    pub word_count: Option<usize>,
    pub script_type: Option<ScriptType>,
    pub bip39_passphrase: Option<String>,
    pub passphrase: String,
    pub network: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RestoreWalletRequest {
    pub name: Option<String>,
    pub mnemonic: String,
    pub script_type: Option<ScriptType>,
    pub bip39_passphrase: Option<String>,
    pub passphrase: String,
    pub network: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ImportWatchOnlyRequest {
    pub name: Option<String>,
    pub external_descriptor: String,
    pub internal_descriptor: Option<String>,
    pub script_type: Option<ScriptType>,
    pub master_fingerprint: Option<String>,
    pub derivation_path: Option<String>,
    pub network: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CreateWalletResponse {
    pub mnemonic: String,
    pub status: WalletStatusResponse,
}

#[derive(Debug, Deserialize)]
pub struct UnlockRequest {
    pub passphrase: String,
}

#[derive(Debug, Deserialize)]
pub struct RevealMnemonicRequest {
    pub passphrase: String,
}

#[derive(Debug, Serialize)]
pub struct RevealMnemonicResponse {
    pub mnemonic: String,
    pub has_bip39_passphrase: bool,
}

#[derive(Debug, Serialize)]
pub struct AddressDto {
    pub address: String,
    pub index: u32,
    pub keychain: String,
    pub used: bool,
    pub label: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UtxoDto {
    pub outpoint: String,
    pub txid: String,
    pub vout: u32,
    pub value: u64,
    pub address: String,
    pub keychain: String,
    pub derivation_index: u32,
    pub confirmed: bool,
    pub confirmations: u32,
    pub block_height: Option<u32>,
    pub frozen: bool,
    pub label: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TxOutputSummary {
    pub address: Option<String>,
    pub value: u64,
    pub is_ours: bool,
    pub is_change: bool,
    pub vout: u32,
}

#[derive(Debug, Serialize)]
pub struct TxInputSummary {
    pub outpoint: String,
    pub value: Option<u64>,
    pub address: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TransactionDto {
    pub txid: String,
    pub direction: String,
    pub net_sats: i64,
    pub sent_sats: u64,
    pub received_sats: u64,
    pub fee_sats: Option<u64>,
    pub vsize: u64,
    pub weight: u64,
    pub fee_rate_sat_vb: Option<f64>,
    pub confirmed: bool,
    pub confirmations: u32,
    pub block_height: Option<u32>,
    pub timestamp: Option<u64>,
    pub signals_rbf: bool,
    pub can_rbf: bool,
    pub can_cpfp: bool,
    pub cpfp_outpoints: Vec<String>,
    pub label: Option<String>,
    pub outputs: Vec<TxOutputSummary>,
}

#[derive(Debug, Deserialize)]
pub struct RecipientInput {
    pub address: String,
    pub amount_sats: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct BuildTxRequest {
    pub recipients: Vec<RecipientInput>,
    pub send_max: Option<bool>,
    pub fee_rate_sat_vb: f64,
    pub strategy: Option<String>,
    pub selected_utxos: Option<Vec<String>>,
    pub enable_rbf: Option<bool>,
    pub confirmed_only: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct TxPreviewResponse {
    pub psbt_base64: String,
    pub txid: String,
    pub vsize: u64,
    pub weight: u64,
    pub fee_sats: u64,
    pub fee_rate_sat_vb: f64,
    pub total_input_sats: u64,
    pub total_output_sats: u64,
    pub change_sats: u64,
    pub has_change: bool,
    pub signals_rbf: bool,
    pub strategy: String,
    pub inputs: Vec<TxInputSummary>,
    pub outputs: Vec<TxOutputSummary>,
    pub warnings: Vec<String>,
    pub can_sign: bool,
}

#[derive(Debug, Deserialize)]
pub struct BuildRbfRequest {
    pub txid: String,
    pub fee_rate_sat_vb: f64,
    pub cancel_to_self: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct RbfPreviewResponse {
    pub original_txid: String,
    pub original_fee_sats: Option<u64>,
    pub original_fee_rate_sat_vb: Option<f64>,
    pub fee_delta_sats: Option<i64>,
    pub cancel_to_self: bool,
    pub preview: TxPreviewResponse,
}

#[derive(Debug, Deserialize)]
pub struct BuildCpfpRequest {
    pub txid: String,
    pub outpoint: Option<String>,
    pub target_package_fee_rate_sat_vb: f64,
    pub parent_fee_sats_override: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct CpfpPreviewResponse {
    pub parent_txid: String,
    pub spent_outpoint: String,
    pub ancestor_tx_count: usize,
    pub ancestor_vsize: u64,
    pub ancestor_fee_sats: u64,
    pub ancestor_fee_rate_sat_vb: f64,
    pub ancestor_fee_known: bool,
    pub child_vsize: u64,
    pub child_fee_sats: u64,
    pub child_fee_rate_sat_vb: f64,
    pub effective_package_fee_rate_sat_vb: f64,
    pub output_sats: u64,
    pub preview: TxPreviewResponse,
}

#[derive(Debug, Deserialize)]
pub struct BuildConsolidateRequest {
    pub selected_utxos: Option<Vec<String>>,
    pub fee_rate_sat_vb: f64,
    pub confirmed_only: Option<bool>,
    pub enable_rbf: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct PsbtActionRequest {
    pub psbt: String,
    pub label: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PsbtInspectResponse {
    pub txid: String,
    pub vsize: u64,
    pub weight: u64,
    pub fee_sats: Option<u64>,
    pub fee_rate_sat_vb: Option<f64>,
    pub total_input_sats: Option<u64>,
    pub total_output_sats: u64,
    pub signals_rbf: bool,
    pub is_finalized: bool,
    pub can_sign: bool,
    pub inputs: Vec<TxInputSummary>,
    pub outputs: Vec<TxOutputSummary>,
}

#[derive(Debug, Serialize)]
pub struct BroadcastResponse {
    pub txid: String,
    pub fee_sats: Option<u64>,
    pub vsize: u64,
}

#[derive(Debug, Deserialize)]
pub struct FreezeRequest {
    pub outpoints: Vec<String>,
    pub frozen: bool,
}

#[derive(Debug, Deserialize)]
pub struct SetLabelRequest {
    pub kind: String,
    pub reference: String,
    pub label: String,
}

#[derive(Debug, Deserialize)]
pub struct ImportLabelsRequest {
    pub records: Vec<Bip329Record>,
}

#[derive(Debug, Deserialize)]
pub struct SyncRequest {
    pub full_scan: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct SyncResponse {
    pub tip_height: u32,
    pub full_scan: bool,
    pub synced_at: u64,
    pub balance: BalanceDto,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn fee_rate_from_sat_vb(sat_vb: f64) -> Result<FeeRate, String> {
    if !sat_vb.is_finite() || sat_vb < 0.1 || sat_vb > 100_000.0 {
        return Err("Fee rate must be between 0.1 and 100,000 sat/vB.".to_string());
    }
    let sat_per_kwu = (sat_vb * 250.0).ceil() as u64;
    Ok(FeeRate::from_sat_per_kwu(sat_per_kwu.max(25)))
}

fn parse_psbt_str(raw: &str) -> Result<Psbt, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Provide a Base64 or Hex PSBT.".to_string());
    }
    if let Ok(psbt) = Psbt::from_str(trimmed) {
        return Ok(psbt);
    }
    if let Ok(bytes) = BASE64.decode(trimmed) {
        if let Ok(psbt) = Psbt::deserialize(&bytes) {
            return Ok(psbt);
        }
    }
    if let Ok(bytes) = hex::decode(trimmed) {
        if let Ok(psbt) = Psbt::deserialize(&bytes) {
            return Ok(psbt);
        }
    }
    Err("Could not parse PSBT (expected valid Base64 or Hex).".to_string())
}

fn format_psbt_base64(psbt: &Psbt) -> String {
    BASE64.encode(psbt.serialize())
}

fn build_descriptors_from_mnemonic(
    mnemonic: &Mnemonic,
    bip39_passphrase: &str,
    script_type: ScriptType,
    network: Network,
) -> Result<(String, String, String, String), String> {
    let seed = mnemonic.to_seed(bip39_passphrase);
    let xprv =
        Xpriv::new_master(network, &seed).map_err(|e| format!("Failed to derive master key: {e}"))?;
    let secp = Secp256k1::new();

    let (ext_priv, ext_pub, int_priv, int_pub) = match script_type {
        ScriptType::Wpkh => {
            let (e_desc, e_keys, _) = Bip84(xprv, KeychainKind::External)
                .build(network.into())
                .map_err(|e| format!("Failed to build BIP84 external descriptor: {e}"))?;
            let (i_desc, i_keys, _) = Bip84(xprv, KeychainKind::Internal)
                .build(network.into())
                .map_err(|e| format!("Failed to build BIP84 internal descriptor: {e}"))?;
            (
                e_desc.to_string_with_secret(&e_keys),
                e_desc.to_string(),
                i_desc.to_string_with_secret(&i_keys),
                i_desc.to_string(),
            )
        }
        ScriptType::Taproot => {
            let (e_desc, e_keys, _) = Bip86(xprv, KeychainKind::External)
                .build(network.into())
                .map_err(|e| format!("Failed to build BIP86 external descriptor: {e}"))?;
            let (i_desc, i_keys, _) = Bip86(xprv, KeychainKind::Internal)
                .build(network.into())
                .map_err(|e| format!("Failed to build BIP86 internal descriptor: {e}"))?;
            (
                e_desc.to_string_with_secret(&e_keys),
                e_desc.to_string(),
                i_desc.to_string_with_secret(&i_keys),
                i_desc.to_string(),
            )
        }
        ScriptType::Custom => {
            return Err("Choose Native SegWit (wpkh) or Taproot for mnemonic wallets.".to_string())
        }
    };
    let _ = secp;
    Ok((ext_priv, ext_pub, int_priv, int_pub))
}

/// Convert SLIP-132 zpub/vpub/ypub/upub to standard xpub/tpub when users paste an extended pubkey.
fn normalize_xpub_version(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.starts_with("xpub") || trimmed.starts_with("tpub") {
        return Ok(trimmed.to_string());
    }
    let target_prefix: Option<[u8; 4]> = if trimmed.starts_with("zpub") || trimmed.starts_with("ypub")
    {
        Some([0x04, 0x88, 0xB2, 0x1E]) // xpub
    } else if trimmed.starts_with("vpub") || trimmed.starts_with("upub") {
        Some([0x04, 0x35, 0x87, 0xCF]) // tpub
    } else {
        None
    };
    let Some(prefix) = target_prefix else {
        return Ok(trimmed.to_string());
    };
    let mut raw = bdk_wallet::bitcoin::base58::decode_check(trimmed)
        .map_err(|e| format!("Invalid extended public key: {e}"))?;
    if raw.len() != 78 {
        return Err("Extended public key must decode to 78 bytes.".to_string());
    }
    raw[0..4].copy_from_slice(&prefix);
    Ok(bdk_wallet::bitcoin::base58::encode_check(&raw))
}

fn format_key_origin(
    master_fingerprint: Option<&str>,
    derivation_path: Option<&str>,
    default_purpose: u32,
    network: Network,
) -> Result<String, String> {
    let Some(fp_raw) = master_fingerprint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(String::new());
    };
    if fp_raw.len() != 8 || !fp_raw.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Master fingerprint must be 8 hexadecimal characters (e.g. 73c5da0a).".to_string());
    }
    let fp = fp_raw.to_lowercase();
    let coin_type = if network == Network::Bitcoin { 0 } else { 1 };
    let raw_path = derivation_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches('m').trim_start_matches('/').replace('\'', "h"))
        .unwrap_or_else(|| format!("{default_purpose}h/{coin_type}h/0h"));
    if raw_path.is_empty()
        || !raw_path
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '/' | 'h' | 'H'))
    {
        return Err("Derivation path must look like 84h/0h/0h or m/84'/0'/0'.".to_string());
    }
    Ok(format!("[{fp}/{}]", raw_path.to_lowercase()))
}

pub fn normalize_watch_only_descriptors(
    external_input: &str,
    internal_input: Option<&str>,
    script_type: ScriptType,
    master_fingerprint: Option<&str>,
    derivation_path: Option<&str>,
    network: Network,
) -> Result<(String, String, ScriptType), String> {
    let ext = external_input.trim();
    if ext.is_empty() {
        return Err("Provide an output descriptor or extended public key.".to_string());
    }
    // Check if it looks like a raw xpub/tpub/zpub/vpub/ypub/upub
    if !ext.contains('(') {
        let is_bip49 = ext.starts_with("ypub") || ext.starts_with("upub");
        let is_bip84 = ext.starts_with("zpub") || ext.starts_with("vpub");
        let (inferred_script, default_purpose) = if is_bip49 {
            (ScriptType::Custom, 49)
        } else if is_bip84 {
            (ScriptType::Wpkh, 84)
        } else if script_type == ScriptType::Taproot {
            (ScriptType::Taproot, 86)
        } else {
            (ScriptType::Wpkh, 84)
        };
        let xpub = normalize_xpub_version(ext)?;
        let origin = format_key_origin(master_fingerprint, derivation_path, default_purpose, network)?;
        let key_expr = format!("{origin}{xpub}");
        let (ext_desc, int_desc) = if is_bip49 {
            (
                format!("sh(wpkh({key_expr}/0/*))"),
                format!("sh(wpkh({key_expr}/1/*))"),
            )
        } else if inferred_script == ScriptType::Taproot {
            (format!("tr({key_expr}/0/*)"), format!("tr({key_expr}/1/*)"))
        } else {
            (format!("wpkh({key_expr}/0/*)"), format!("wpkh({key_expr}/1/*)"))
        };
        return Ok((ext_desc, int_desc, inferred_script));
    }

    // Strip checksum if present before multipath split (BDK re-computes checksum cleanly)
    let strip_checksum = |s: &str| s.split('#').next().unwrap_or(s).trim().to_string();

    if let Some(int) = internal_input.map(str::trim).filter(|s| !s.is_empty()) {
        let detected = if ext.starts_with("tr(") {
            ScriptType::Taproot
        } else if ext.starts_with("wpkh(") {
            ScriptType::Wpkh
        } else {
            ScriptType::Custom
        };
        return Ok((ext.to_string(), int.to_string(), detected));
    }

    // Support BIP-389 multipath `<0;1>` descriptors (replaces all cosigner branches).
    if ext.contains("<0;1>") {
        let base = strip_checksum(ext);
        let e = base.replace("<0;1>", "0");
        let i = base.replace("<0;1>", "1");
        let detected = if e.starts_with("tr(") {
            ScriptType::Taproot
        } else if e.starts_with("wpkh(") {
            ScriptType::Wpkh
        } else {
            ScriptType::Custom
        };
        return Ok((e, i, detected));
    }

    // If user pasted a `/0/*` external descriptor without change descriptor, derive `/1/*`
    // across every cosigner key so multisig descriptors stay on the matching change branch.
    let base = strip_checksum(ext);
    if base.contains("/0/*") {
        let i = base.replace("/0/*", "/1/*");
        let detected = if base.starts_with("tr(") {
            ScriptType::Taproot
        } else if base.starts_with("wpkh(") {
            ScriptType::Wpkh
        } else {
            ScriptType::Custom
        };
        return Ok((base, i, detected));
    }

    Err("Provide both external and internal (change) descriptors, a multipath <0;1> descriptor, or an xpub/zpub/ypub.".to_string())
}

impl WalletService {
    pub fn new(paths: WalletPaths, electrum: ElectrumConfig) -> Self {
        let mut svc = Self {
            paths,
            electrum,
            loaded: None,
        };
        // Auto-open watch-only wallets on startup (no passphrase required).
        let _ = svc.try_autoload_watch_only();
        svc
    }

    fn open_or_rebuild_wallet(
        &self,
        ext_desc: String,
        int_desc: String,
        network: Network,
        extract_keys: bool,
        meta: &mut WalletMetadata,
    ) -> Result<(PersistedWallet<Store<ChangeSet>>, Store<ChangeSet>), String> {
        let store_path = self.paths.bdk_store_path();
        if let Ok((mut store, _)) = Store::<ChangeSet>::load_or_create(STORE_MAGIC, &store_path) {
            let mut params = Wallet::load()
                .descriptor(KeychainKind::External, Some(ext_desc.clone()))
                .descriptor(KeychainKind::Internal, Some(int_desc.clone()))
                .check_network(network);
            if extract_keys {
                #[allow(deprecated)]
                {
                    params = params.extract_keys();
                }
            }
            if let Ok(Some(wallet)) = params.load_wallet(&mut store) {
                return Ok((wallet, store));
            }
        }

        // Recover gracefully if wallet.bdk was truncated/corrupted on an abrupt stop:
        // secrets and descriptors live safely in meta.json/secrets.enc.json, so rebuild
        // the chain cache cleanly and mark a full rescan needed.
        if store_path.exists() {
            let _ = std::fs::remove_file(&store_path);
        }
        let mut store = Store::<ChangeSet>::create(STORE_MAGIC, &store_path)
            .map_err(|e| format!("Failed to recreate wallet cache: {e}"))?;
        let mut wallet = Wallet::create(ext_desc, int_desc)
            .network(network)
            .create_wallet(&mut store)
            .map_err(|e| format!("Failed to rebuild wallet from descriptors: {e}"))?;
        let _ = wallet.reveal_next_address(KeychainKind::External);
        wallet
            .persist(&mut store)
            .map_err(|e| format!("Failed to save rebuilt wallet cache: {e}"))?;
        meta.full_scan_done = false;
        let _ = self.paths.write_meta(meta);
        Ok((wallet, store))
    }

    fn try_autoload_watch_only(&mut self) -> Result<(), String> {
        let Some(mut meta) = self.paths.read_meta()? else {
            return Ok(());
        };
        if meta.mode != WalletMode::WatchOnly {
            return Ok(());
        }
        let network = parse_network(&meta.network)?;
        let (wallet, store) = self.open_or_rebuild_wallet(
            meta.external_descriptor_public.clone(),
            meta.internal_descriptor_public.clone(),
            network,
            false,
            &mut meta,
        )?;
        self.loaded = Some(LoadedWallet {
            wallet,
            store,
            meta,
            network,
            can_sign: false,
        });
        Ok(())
    }

    fn resolve_target_network(&self, requested: Option<&str>) -> Result<Network, String> {
        if let Some(name) = requested.filter(|s| !s.trim().is_empty()) {
            return parse_network(name);
        }
        match detect_network(&self.electrum) {
            Ok(net) => Ok(net),
            Err(_) => {
                if let Ok(env_net) = std::env::var("WALLET_NETWORK") {
                    if !env_net.trim().is_empty() {
                        return parse_network(&env_net);
                    }
                }
                Ok(Network::Bitcoin)
            }
        }
    }

    pub fn status(&self) -> Result<WalletStatusResponse, String> {
        let meta = match &self.loaded {
            Some(l) => Some(l.meta.clone()),
            None => self.paths.read_meta()?,
        };
        let Some(meta) = meta else {
            return Ok(WalletStatusResponse {
                initialized: false,
                unlocked: false,
                mode: None,
                script_type: None,
                name: None,
                network: Some(
                    network_name(self.resolve_target_network(None).unwrap_or(Network::Bitcoin))
                        .to_string(),
                ),
                can_sign: false,
                tip_height: None,
                last_synced_at: None,
                balance: None,
                utxo_count: 0,
                frozen_count: 0,
                tx_count: 0,
                external_descriptor_public: None,
                internal_descriptor_public: None,
            });
        };

        if let Some(loaded) = &self.loaded {
            let balance = self.compute_balance(loaded);
            let utxos: Vec<_> = loaded.wallet.list_unspent().collect();
            let frozen_count = utxos
                .iter()
                .filter(|u| loaded.wallet.is_outpoint_locked(u.outpoint))
                .count();
            let tx_count = loaded.wallet.transactions().count();
            return Ok(WalletStatusResponse {
                initialized: true,
                unlocked: true,
                mode: Some(meta.mode),
                script_type: Some(meta.script_type),
                name: Some(meta.name),
                network: Some(meta.network),
                can_sign: loaded.can_sign,
                tip_height: Some(loaded.wallet.local_chain().tip().height()),
                last_synced_at: meta.last_synced_at,
                balance: Some(balance),
                utxo_count: utxos.len(),
                frozen_count,
                tx_count,
                external_descriptor_public: Some(meta.external_descriptor_public),
                internal_descriptor_public: Some(meta.internal_descriptor_public),
            });
        }

        Ok(WalletStatusResponse {
            initialized: true,
            unlocked: false,
            mode: Some(meta.mode),
            script_type: Some(meta.script_type),
            name: Some(meta.name),
            network: Some(meta.network),
            can_sign: false,
            tip_height: None,
            last_synced_at: meta.last_synced_at,
            balance: None,
            utxo_count: 0,
            frozen_count: 0,
            tx_count: 0,
            external_descriptor_public: Some(meta.external_descriptor_public),
            internal_descriptor_public: Some(meta.internal_descriptor_public),
        })
    }

    pub fn create_wallet(&mut self, req: CreateWalletRequest) -> Result<CreateWalletResponse, String> {
        if self.paths.exists() {
            return Err("A wallet already exists. Delete it first to create a new one.".to_string());
        }
        let word_count = req.word_count.unwrap_or(12);
        let entropy_bytes = match word_count {
            12 => 16,
            24 => 32,
            _ => return Err("Word count must be 12 or 24.".to_string()),
        };
        let mut entropy = vec![0u8; entropy_bytes];
        getrandom::getrandom(&mut entropy).map_err(|e| format!("CSPRNG failed: {e}"))?;
        let mnemonic = Mnemonic::from_entropy_in(Language::English, &entropy)
            .map_err(|e| format!("Failed to generate recovery phrase: {e}"))?;
        let mnemonic_str = mnemonic.to_string();

        let status = self.init_hot_wallet(
            req.name,
            mnemonic,
            req.bip39_passphrase.unwrap_or_default(),
            req.script_type.unwrap_or(ScriptType::Wpkh),
            &req.passphrase,
            req.network.as_deref(),
        )?;

        Ok(CreateWalletResponse {
            mnemonic: mnemonic_str,
            status,
        })
    }

    pub fn restore_wallet(&mut self, req: RestoreWalletRequest) -> Result<WalletStatusResponse, String> {
        if self.paths.exists() {
            return Err("A wallet already exists. Delete it first to restore another.".to_string());
        }
        let cleaned = req
            .mnemonic
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mnemonic = Mnemonic::parse_in_normalized(Language::English, &cleaned)
            .map_err(|e| format!("Invalid BIP39 recovery phrase: {e}"))?;
        self.init_hot_wallet(
            req.name,
            mnemonic,
            req.bip39_passphrase.unwrap_or_default(),
            req.script_type.unwrap_or(ScriptType::Wpkh),
            &req.passphrase,
            req.network.as_deref(),
        )
    }

    fn init_hot_wallet(
        &mut self,
        name: Option<String>,
        mnemonic: Mnemonic,
        bip39_passphrase: String,
        script_type: ScriptType,
        passphrase: &str,
        requested_network: Option<&str>,
    ) -> Result<WalletStatusResponse, String> {
        let network = self.resolve_target_network(requested_network)?;
        let (ext_priv, ext_pub, int_priv, int_pub) =
            build_descriptors_from_mnemonic(&mnemonic, &bip39_passphrase, script_type, network)?;

        let secrets = WalletSecrets {
            mnemonic: mnemonic.to_string(),
            bip39_passphrase,
            external_descriptor_private: ext_priv.clone(),
            internal_descriptor_private: int_priv.clone(),
        };
        let secrets_json = Zeroizing::new(
            serde_json::to_vec(&secrets)
                .map_err(|e| format!("Failed to serialize wallet secrets: {e}"))?,
        );
        let encrypted = encrypt_bytes(passphrase, &secrets_json)?;

        self.paths.ensure_dir()?;
        // Remove any orphan store left by an earlier interrupted setup attempt.
        if self.paths.bdk_store_path().exists() {
            let _ = std::fs::remove_file(self.paths.bdk_store_path());
        }
        let setup_result: Result<(PersistedWallet<Store<ChangeSet>>, Store<ChangeSet>, WalletMetadata), String> = (|| {
            let mut store = Store::<ChangeSet>::create(STORE_MAGIC, self.paths.bdk_store_path())
                .map_err(|e| format!("Failed to initialize wallet store: {e}"))?;
            let mut wallet = Wallet::create(ext_priv, int_priv)
                .network(network)
                .create_wallet(&mut store)
                .map_err(|e| format!("Failed to create BDK wallet: {e}"))?;
            // Reveal initial receive address #0 immediately so Receive works before first sync.
            let _ = wallet.reveal_next_address(KeychainKind::External);
            wallet
                .persist(&mut store)
                .map_err(|e| format!("Failed to save initial wallet state: {e}"))?;

            let meta = WalletMetadata {
                version: 1,
                name: name
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "My Bitcoin Wallet".to_string()),
                mode: WalletMode::Hot,
                script_type,
                network: network_name(network).to_string(),
                external_descriptor_public: ext_pub,
                internal_descriptor_public: int_pub,
                created_at: now_unix(),
                last_synced_at: None,
                full_scan_done: false,
                labels: LabelBook::default(),
            };

            self.paths.write_secrets(&encrypted)?;
            self.paths.write_meta(&meta)?;
            Ok((wallet, store, meta))
        })();

        let (wallet, store, meta) = match setup_result {
            Ok(tuple) => tuple,
            Err(err) => {
                let _ = self.paths.wipe_all();
                return Err(err);
            }
        };

        self.loaded = Some(LoadedWallet {
            wallet,
            store,
            meta,
            network,
            can_sign: true,
        });
        self.status()
    }

    pub fn import_watch_only(
        &mut self,
        req: ImportWatchOnlyRequest,
    ) -> Result<WalletStatusResponse, String> {
        if self.paths.exists() {
            return Err("A wallet already exists. Delete it first to import another.".to_string());
        }
        let network = self.resolve_target_network(req.network.as_deref())?;
        let (ext_desc, int_desc, detected_script) = normalize_watch_only_descriptors(
            &req.external_descriptor,
            req.internal_descriptor.as_deref(),
            req.script_type.unwrap_or(ScriptType::Wpkh),
            req.master_fingerprint.as_deref(),
            req.derivation_path.as_deref(),
            network,
        )?;

        self.paths.ensure_dir()?;
        if self.paths.bdk_store_path().exists() {
            let _ = std::fs::remove_file(self.paths.bdk_store_path());
        }
        let setup_result: Result<(PersistedWallet<Store<ChangeSet>>, Store<ChangeSet>, WalletMetadata), String> = (|| {
            let mut store = Store::<ChangeSet>::create(STORE_MAGIC, self.paths.bdk_store_path())
                .map_err(|e| format!("Failed to create wallet store: {e}"))?;
            let mut wallet = Wallet::create(ext_desc.clone(), int_desc.clone())
                .network(network)
                .create_wallet(&mut store)
                .map_err(|e| format!("Invalid descriptor for {}: {e}", network_name(network)))?;
            let ext_pub = wallet.public_descriptor(KeychainKind::External).to_string();
            let int_pub = wallet.public_descriptor(KeychainKind::Internal).to_string();
            let _ = wallet.reveal_next_address(KeychainKind::External);
            wallet
                .persist(&mut store)
                .map_err(|e| format!("Failed to save wallet store: {e}"))?;

            let meta = WalletMetadata {
                version: 1,
                name: req
                    .name
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Watch-Only Wallet".to_string()),
                mode: WalletMode::WatchOnly,
                script_type: detected_script,
                network: network_name(network).to_string(),
                external_descriptor_public: ext_pub,
                internal_descriptor_public: int_pub,
                created_at: now_unix(),
                last_synced_at: None,
                full_scan_done: false,
                labels: LabelBook::default(),
            };
            self.paths.write_meta(&meta)?;
            Ok((wallet, store, meta))
        })();

        let (wallet, store, meta) = match setup_result {
            Ok(tuple) => tuple,
            Err(err) => {
                let _ = self.paths.wipe_all();
                return Err(err);
            }
        };

        self.loaded = Some(LoadedWallet {
            wallet,
            store,
            meta,
            network,
            can_sign: false,
        });
        self.status()
    }

    pub fn unlock(&mut self, passphrase: &str) -> Result<WalletStatusResponse, String> {
        if self.loaded.is_some() {
            return self.status();
        }
        let mut meta = self
            .paths
            .read_meta()?
            .ok_or_else(|| "No wallet has been set up yet.".to_string())?;
        if meta.mode == WalletMode::WatchOnly {
            self.try_autoload_watch_only()?;
            return self.status();
        }
        let blob = self
            .paths
            .read_secrets()?
            .ok_or_else(|| "Encrypted wallet secrets file is missing.".to_string())?;
        let plaintext = decrypt_bytes(passphrase, &blob)?;
        let secrets: WalletSecrets = serde_json::from_slice(&plaintext)
            .map_err(|_| "Corrupt decrypted wallet payload.".to_string())?;
        let network = parse_network(&meta.network)?;

        let (wallet, store) = self.open_or_rebuild_wallet(
            secrets.external_descriptor_private.clone(),
            secrets.internal_descriptor_private.clone(),
            network,
            true,
            &mut meta,
        )?;

        self.loaded = Some(LoadedWallet {
            wallet,
            store,
            meta,
            network,
            can_sign: true,
        });
        self.status()
    }

    pub fn lock(&mut self) -> Result<WalletStatusResponse, String> {
        if let Some(loaded) = &self.loaded {
            if loaded.meta.mode == WalletMode::WatchOnly {
                return Err("Watch-only wallets have no private keys to lock.".to_string());
            }
        }
        self.loaded = None;
        self.status()
    }

    pub fn reveal_mnemonic(&self, passphrase: &str) -> Result<RevealMnemonicResponse, String> {
        let meta = self
            .paths
            .read_meta()?
            .ok_or_else(|| "No wallet exists.".to_string())?;
        if meta.mode != WalletMode::Hot {
            return Err("Watch-only wallets do not have a recovery phrase.".to_string());
        }
        let blob = self
            .paths
            .read_secrets()?
            .ok_or_else(|| "Encrypted wallet secrets missing.".to_string())?;
        let plaintext = decrypt_bytes(passphrase, &blob)?;
        let secrets: WalletSecrets = serde_json::from_slice(&plaintext)
            .map_err(|_| "Corrupt decrypted wallet payload.".to_string())?;
        Ok(RevealMnemonicResponse {
            mnemonic: secrets.mnemonic.clone(),
            has_bip39_passphrase: !secrets.bip39_passphrase.is_empty(),
        })
    }

    pub fn delete_wallet(&mut self) -> Result<WalletStatusResponse, String> {
        if let Some(meta) = self.paths.read_meta()? {
            if meta.mode == WalletMode::Hot && self.loaded.is_none() {
                return Err("Wallet is locked. Unlock it before deleting.".to_string());
            }
        }
        self.loaded = None;
        self.paths.wipe_all()?;
        self.status()
    }

    fn require_loaded(&self) -> Result<&LoadedWallet, String> {
        self.loaded
            .as_ref()
            .ok_or_else(|| "Wallet is locked or not initialized.".to_string())
    }

    fn require_loaded_mut(&mut self) -> Result<&mut LoadedWallet, String> {
        self.loaded
            .as_mut()
            .ok_or_else(|| "Wallet is locked or not initialized.".to_string())
    }

    fn compute_balance(&self, loaded: &LoadedWallet) -> BalanceDto {
        let b = loaded.wallet.balance();
        let mut frozen = 0u64;
        for utxo in loaded.wallet.list_unspent() {
            if loaded.wallet.is_outpoint_locked(utxo.outpoint) {
                frozen = frozen.saturating_add(utxo.txout.value.to_sat());
            }
        }
        let total = b.total().to_sat();
        let spendable = (b.confirmed.to_sat()
            + b.trusted_pending.to_sat()
            + b.untrusted_pending.to_sat())
        .saturating_sub(frozen);
        BalanceDto {
            confirmed: b.confirmed.to_sat(),
            trusted_pending: b.trusted_pending.to_sat(),
            untrusted_pending: b.untrusted_pending.to_sat(),
            immature: b.immature.to_sat(),
            total,
            spendable,
            frozen,
        }
    }

    pub fn sync(&mut self, full_scan_req: Option<bool>) -> Result<SyncResponse, String> {
        let electrum = self.electrum.clone();
        let paths = self.paths.clone();
        let loaded = self.require_loaded_mut()?;
        let do_full = full_scan_req.unwrap_or(!loaded.meta.full_scan_done);
        let tip_height = sync_wallet(&electrum, &mut loaded.wallet, &mut loaded.store, do_full)?;
        let synced_at = now_unix();
        loaded.meta.last_synced_at = Some(synced_at);
        if do_full {
            loaded.meta.full_scan_done = true;
        }
        paths.write_meta(&loaded.meta)?;
        let loaded_ref = self.require_loaded()?;
        let balance = self.compute_balance(loaded_ref);
        Ok(SyncResponse {
            tip_height,
            full_scan: do_full,
            synced_at,
            balance,
        })
    }

    pub fn fees(&self) -> FeeEstimates {
        estimate_fees(&self.electrum)
    }

    pub fn next_receive_address(&mut self, force_new: bool) -> Result<AddressDto, String> {
        let loaded = self.require_loaded_mut()?;
        let info = if force_new {
            loaded.wallet.reveal_next_address(KeychainKind::External)
        } else {
            loaded.wallet.next_unused_address(KeychainKind::External)
        };
        loaded
            .wallet
            .persist(&mut loaded.store)
            .map_err(|e| format!("Failed to persist revealed address: {e}"))?;
        let addr_str = info.address.to_string();
        let label = loaded.meta.labels.addr.get(&addr_str).cloned();
        Ok(AddressDto {
            address: addr_str,
            index: info.index,
            keychain: "external".to_string(),
            used: false,
            label,
        })
    }

    pub fn list_addresses(&self) -> Result<Vec<AddressDto>, String> {
        let loaded = self.require_loaded()?;
        let mut used_scripts = HashSet::new();
        for tx_node in loaded.wallet.transactions() {
            for output in &tx_node.tx_node.tx.output {
                used_scripts.insert(output.script_pubkey.clone());
            }
        }
        let mut out = Vec::new();
        for (index, script) in loaded
            .wallet
            .spk_index()
            .revealed_keychain_spks(KeychainKind::External)
        {
            if let Ok(addr) = Address::from_script(&script, loaded.network) {
                let addr_str = addr.to_string();
                out.push(AddressDto {
                    label: loaded.meta.labels.addr.get(&addr_str).cloned(),
                    address: addr_str,
                    index,
                    keychain: "external".to_string(),
                    used: used_scripts.contains(script.as_script()),
                });
            }
        }
        out.reverse();
        Ok(out)
    }

    pub fn list_utxos(&self) -> Result<Vec<UtxoDto>, String> {
        let loaded = self.require_loaded()?;
        let tip = loaded.wallet.local_chain().tip().height();
        let mut utxos: Vec<UtxoDto> = loaded
            .wallet
            .list_unspent()
            .map(|u| self.utxo_to_dto(loaded, &u, tip))
            .collect();
        utxos.sort_by(|a, b| b.value.cmp(&a.value));
        Ok(utxos)
    }

    fn utxo_to_dto(&self, loaded: &LoadedWallet, u: &LocalOutput, tip: u32) -> UtxoDto {
        let outpoint_str = u.outpoint.to_string();
        let address = Address::from_script(&u.txout.script_pubkey, loaded.network)
            .map(|a| a.to_string())
            .unwrap_or_else(|_| u.txout.script_pubkey.to_hex_string());
        let (confirmed, block_height, confirmations) = match u.chain_position {
            ChainPosition::Confirmed { anchor, .. } => {
                let h = anchor.block_id.height;
                (true, Some(h), tip.saturating_sub(h).saturating_add(1))
            }
            ChainPosition::Unconfirmed { .. } => (false, None, 0),
        };
        let label = loaded
            .meta
            .labels
            .output
            .get(&outpoint_str)
            .cloned()
            .or_else(|| loaded.meta.labels.addr.get(&address).cloned());
        UtxoDto {
            outpoint: outpoint_str,
            txid: u.outpoint.txid.to_string(),
            vout: u.outpoint.vout,
            value: u.txout.value.to_sat(),
            address,
            keychain: match u.keychain {
                KeychainKind::External => "external".to_string(),
                KeychainKind::Internal => "internal".to_string(),
            },
            derivation_index: u.derivation_index,
            confirmed,
            confirmations,
            block_height,
            frozen: loaded.wallet.is_outpoint_locked(u.outpoint),
            label,
        }
    }

    pub fn set_utxo_freeze(&mut self, req: FreezeRequest) -> Result<Vec<UtxoDto>, String> {
        let loaded = self.require_loaded_mut()?;
        if req.outpoints.is_empty() {
            return Err("Select at least one UTXO.".to_string());
        }
        for op_str in &req.outpoints {
            let op = OutPoint::from_str(op_str.trim())
                .map_err(|_| format!("Invalid outpoint: {op_str}"))?;
            if req.frozen {
                loaded.wallet.lock_outpoint(op);
            } else {
                loaded.wallet.unlock_outpoint(op);
            }
        }
        loaded
            .wallet
            .persist(&mut loaded.store)
            .map_err(|e| format!("Failed to persist UTXO lock state: {e}"))?;
        self.list_utxos()
    }

    pub fn set_label(&mut self, req: SetLabelRequest) -> Result<LabelBook, String> {
        let paths = self.paths.clone();
        let loaded = self.require_loaded_mut()?;
        loaded
            .meta
            .labels
            .set(&req.kind, req.reference.trim().to_string(), req.label)?;
        paths.write_meta(&loaded.meta)?;
        Ok(loaded.meta.labels.clone())
    }

    pub fn export_labels(&self) -> Result<Vec<Bip329Record>, String> {
        let loaded = self.require_loaded()?;
        Ok(loaded.meta.labels.export_bip329())
    }

    pub fn import_labels(&mut self, records: Vec<Bip329Record>) -> Result<usize, String> {
        let paths = self.paths.clone();
        let loaded = self.require_loaded_mut()?;
        let count = loaded.meta.labels.import_bip329(records)?;
        paths.write_meta(&loaded.meta)?;
        Ok(count)
    }

    pub fn list_transactions(&self) -> Result<Vec<TransactionDto>, String> {
        let loaded = self.require_loaded()?;
        let tip = loaded.wallet.local_chain().tip().height();
        let unspent_by_txid: HashMap<Txid, Vec<LocalOutput>> = {
            let mut map: HashMap<Txid, Vec<LocalOutput>> = HashMap::new();
            for u in loaded.wallet.list_unspent() {
                if !loaded.wallet.is_outpoint_locked(u.outpoint) {
                    map.entry(u.outpoint.txid).or_default().push(u);
                }
            }
            map
        };

        let mut list = Vec::new();
        for canon_tx in loaded.wallet.transactions() {
            let tx = &canon_tx.tx_node.tx;
            let txid = canon_tx.tx_node.txid;
            let (sent, received) = loaded.wallet.sent_and_received(tx);
            let fee = loaded.wallet.calculate_fee(tx).ok().map(|a| a.to_sat());
            let vsize = tx.vsize() as u64;
            let weight = tx.weight().to_wu();
            let fee_rate = fee.map(|f| (f as f64 / vsize.max(1) as f64 * 100.0).round() / 100.0);

            let (confirmed, block_height, confirmations, timestamp) = match canon_tx.chain_position {
                ChainPosition::Confirmed { anchor, .. } => {
                    let h = anchor.block_id.height;
                    (
                        true,
                        Some(h),
                        tip.saturating_sub(h).saturating_add(1),
                        Some(anchor.confirmation_time),
                    )
                }
                ChainPosition::Unconfirmed { last_seen, .. } => (false, None, 0, last_seen),
            };

            let signals_rbf = tx.input.iter().any(|i| i.sequence.is_rbf());
            let sent_sats = sent.to_sat();
            let received_sats = received.to_sat();
            let net_sats = received_sats as i64 - sent_sats as i64;

            let mut outputs = Vec::new();
            let mut has_external_output = false;
            for (vout, txout) in tx.output.iter().enumerate() {
                let is_ours = loaded.wallet.is_mine(txout.script_pubkey.clone());
                let is_change = loaded
                    .wallet
                    .spk_index()
                    .index_of_spk(txout.script_pubkey.clone())
                    .map(|(kc, _)| *kc == KeychainKind::Internal)
                    .unwrap_or(false);
                if !is_ours {
                    has_external_output = true;
                }
                outputs.push(TxOutputSummary {
                    address: Address::from_script(&txout.script_pubkey, loaded.network)
                        .ok()
                        .map(|a| a.to_string()),
                    value: txout.value.to_sat(),
                    is_ours,
                    is_change,
                    vout: vout as u32,
                });
            }

            let direction = if sent_sats == 0 {
                "receive"
            } else if !has_external_output {
                "self"
            } else {
                "send"
            };

            // RBF applies to unconfirmed transactions that spend our inputs and signal RBF.
            let can_rbf = !confirmed && sent_sats > 0 && signals_rbf;
            let cpfp_outpoints: Vec<String> = if !confirmed {
                unspent_by_txid
                    .get(&txid)
                    .map(|outs| outs.iter().map(|u| u.outpoint.to_string()).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let can_cpfp = !confirmed && !cpfp_outpoints.is_empty();

            list.push(TransactionDto {
                txid: txid.to_string(),
                direction: direction.to_string(),
                net_sats,
                sent_sats,
                received_sats,
                fee_sats: fee,
                vsize,
                weight,
                fee_rate_sat_vb: fee_rate,
                confirmed,
                confirmations,
                block_height,
                timestamp,
                signals_rbf,
                can_rbf,
                can_cpfp,
                cpfp_outpoints,
                label: loaded.meta.labels.tx.get(&txid.to_string()).cloned(),
                outputs,
            });
        }

        // Unconfirmed first, then highest block height / most recent timestamp.
        list.sort_by(|a, b| {
            a.confirmed
                .cmp(&b.confirmed)
                .then_with(|| b.block_height.cmp(&a.block_height))
                .then_with(|| b.timestamp.cmp(&a.timestamp))
        });

        Ok(list)
    }

    fn locked_outpoints(loaded: &LoadedWallet) -> Vec<OutPoint> {
        loaded.wallet.list_locked_unspent().collect()
    }

    fn summarize_psbt(
        loaded: &LoadedWallet,
        psbt: &Psbt,
        strategy: &str,
    ) -> Result<TxPreviewResponse, String> {
        let tx = &psbt.unsigned_tx;
        let mut utxo_map: HashMap<OutPoint, LocalOutput> = HashMap::new();
        for u in loaded.wallet.list_unspent() {
            utxo_map.insert(u.outpoint, u);
        }

        let mut inputs = Vec::new();
        let mut total_input_sats = 0u64;
        for (idx, txin) in tx.input.iter().enumerate() {
            let op = txin.previous_output;
            let psbt_in = psbt.inputs.get(idx);
            let value = psbt_in
                .and_then(|pi| pi.witness_utxo.as_ref().map(|o| o.value.to_sat()))
                .or_else(|| {
                    psbt_in.and_then(|pi| {
                        pi.non_witness_utxo
                            .as_ref()
                            .and_then(|prev| prev.output.get(op.vout as usize))
                            .map(|o| o.value.to_sat())
                    })
                })
                .or_else(|| utxo_map.get(&op).map(|u| u.txout.value.to_sat()));
            let script = psbt_in
                .and_then(|pi| pi.witness_utxo.as_ref().map(|o| o.script_pubkey.clone()))
                .or_else(|| utxo_map.get(&op).map(|u| u.txout.script_pubkey.clone()));
            let address = script
                .as_ref()
                .and_then(|s| Address::from_script(s, loaded.network).ok())
                .map(|a| a.to_string());
            if let Some(v) = value {
                total_input_sats = total_input_sats.saturating_add(v);
            }
            let op_str = op.to_string();
            let label = loaded
                .meta
                .labels
                .output
                .get(&op_str)
                .cloned()
                .or_else(|| address.as_ref().and_then(|a| loaded.meta.labels.addr.get(a).cloned()));
            inputs.push(TxInputSummary {
                outpoint: op_str,
                value,
                address,
                label,
            });
        }

        let mut outputs = Vec::new();
        let mut total_output_sats = 0u64;
        let mut change_sats = 0u64;
        let mut has_change = false;
        for (vout, txout) in tx.output.iter().enumerate() {
            let val = txout.value.to_sat();
            total_output_sats = total_output_sats.saturating_add(val);
            let is_ours = loaded.wallet.is_mine(txout.script_pubkey.clone());
            let is_change = loaded
                .wallet
                .spk_index()
                .index_of_spk(txout.script_pubkey.clone())
                .map(|(kc, _)| *kc == KeychainKind::Internal)
                .unwrap_or(false);
            if is_change {
                has_change = true;
                change_sats = change_sats.saturating_add(val);
            }
            outputs.push(TxOutputSummary {
                address: Address::from_script(&txout.script_pubkey, loaded.network)
                    .ok()
                    .map(|a| a.to_string()),
                value: val,
                is_ours,
                is_change,
                vout: vout as u32,
            });
        }

        let fee_sats = total_input_sats.saturating_sub(total_output_sats);

        // Estimate signed vsize accurately (witness data isn't present in unsigned PSBT yet).
        // If we can sign a clone in memory, extract the real signed vsize! Otherwise estimate witness.
        let (vsize, weight) = if loaded.can_sign {
            let mut copy = psbt.clone();
            #[allow(deprecated)]
            let signed_ok = loaded
                .wallet
                .sign(&mut copy, SignOptions::default())
                .unwrap_or(false);
            if signed_ok {
                if let Ok(signed) = copy.extract_tx() {
                    (signed.vsize() as u64, signed.weight().to_wu())
                } else {
                    estimate_signed_size(tx, loaded.meta.script_type)
                }
            } else {
                estimate_signed_size(tx, loaded.meta.script_type)
            }
        } else {
            estimate_signed_size(tx, loaded.meta.script_type)
        };

        let fee_rate_sat_vb = (fee_sats as f64 / vsize.max(1) as f64 * 100.0).round() / 100.0;
        let signals_rbf = tx.input.iter().any(|i| i.sequence.is_rbf());

        let mut warnings = Vec::new();
        let non_change_output = total_output_sats.saturating_sub(change_sats);
        if non_change_output > 0 && fee_sats * 10 > non_change_output {
            warnings.push(format!(
                "Miner fee ({fee_sats} sats) is more than 10% of the amount sent."
            ));
        }
        if fee_rate_sat_vb > 200.0 {
            warnings.push(format!(
                "Fee rate ({fee_rate_sat_vb:.1} sat/vB) is unusually high. Double-check before broadcasting."
            ));
        }

        Ok(TxPreviewResponse {
            psbt_base64: format_psbt_base64(psbt),
            txid: tx.compute_txid().to_string(),
            vsize,
            weight,
            fee_sats,
            fee_rate_sat_vb,
            total_input_sats,
            total_output_sats,
            change_sats,
            has_change,
            signals_rbf,
            strategy: strategy.to_string(),
            inputs,
            outputs,
            warnings,
            can_sign: loaded.can_sign,
        })
    }

    fn has_key_origin(loaded: &LoadedWallet) -> bool {
        loaded.meta.external_descriptor_public.contains('[')
            && loaded.meta.internal_descriptor_public.contains('[')
    }

    fn unmark_preview_change(loaded: &mut LoadedWallet, psbt: &Psbt) {
        for txout in &psbt.unsigned_tx.output {
            if let Some(&(KeychainKind::Internal, idx)) = loaded
                .wallet
                .spk_index()
                .index_of_spk(txout.script_pubkey.clone())
            {
                loaded.wallet.unmark_used(KeychainKind::Internal, idx);
            }
        }
    }

    pub fn build_tx(&mut self, req: BuildTxRequest) -> Result<TxPreviewResponse, String> {
        let loaded = self.require_loaded_mut()?;
        if req.recipients.is_empty() {
            return Err("Add at least one recipient address.".to_string());
        }
        let fee_rate = fee_rate_from_sat_vb(req.fee_rate_sat_vb)?;
        let send_max = req.send_max.unwrap_or(false);
        let enable_rbf = req.enable_rbf.unwrap_or(true);
        let confirmed_only = req.confirmed_only.unwrap_or(false);
        let strategy = req
            .strategy
            .as_deref()
            .unwrap_or("bnb")
            .trim()
            .to_lowercase();

        let mut parsed_recipients = Vec::new();
        for (idx, r) in req.recipients.iter().enumerate() {
            let addr = Address::from_str(r.address.trim())
                .map_err(|_| format!("Recipient #{} has an invalid Bitcoin address.", idx + 1))?
                .require_network(loaded.network)
                .map_err(|_| {
                    format!(
                        "Recipient #{} address is not valid for {}.",
                        idx + 1,
                        network_name(loaded.network)
                    )
                })?;
            parsed_recipients.push((addr.script_pubkey(), r.amount_sats));
        }

        if send_max && parsed_recipients.len() != 1 {
            return Err("Send Max requires a single recipient address.".to_string());
        }

        let locked = Self::locked_outpoints(loaded);
        let locked_set: HashSet<OutPoint> = locked.iter().copied().collect();
        let unconfirmed_set: HashSet<OutPoint> = loaded
            .wallet
            .list_unspent()
            .filter(|u| matches!(u.chain_position, ChainPosition::Unconfirmed { .. }))
            .map(|u| u.outpoint)
            .collect();

        let manual_outpoints: Vec<OutPoint> = match &req.selected_utxos {
            Some(list) if !list.is_empty() => {
                let mut ops = Vec::with_capacity(list.len());
                for s in list {
                    let op = OutPoint::from_str(s.trim())
                        .map_err(|_| format!("Invalid selected UTXO: {s}"))?;
                    if locked_set.contains(&op) {
                        return Err(format!(
                            "UTXO {op} is frozen. Unfreeze it in Coins before spending."
                        ));
                    }
                    if confirmed_only && unconfirmed_set.contains(&op) {
                        return Err(format!(
                            "UTXO {op} is unconfirmed. Uncheck 'Spend confirmed coins only' or deselect it."
                        ));
                    }
                    ops.push(op);
                }
                ops
            }
            _ => Vec::new(),
        };

        if strategy == "manual" && manual_outpoints.is_empty() {
            return Err("Select at least one UTXO for manual coin selection.".to_string());
        }

        let include_global_xpubs = Self::has_key_origin(loaded);

        macro_rules! configure_and_finish {
            ($builder:expr) => {{
                let mut b = $builder;
                b.fee_rate(fee_rate);
                if include_global_xpubs {
                    b.add_global_xpubs();
                }
                if !locked.is_empty() {
                    b.unspendable(locked.clone());
                }
                if confirmed_only {
                    b.exclude_unconfirmed();
                }
                if enable_rbf {
                    b.set_exact_sequence(Sequence::ENABLE_RBF_NO_LOCKTIME);
                } else {
                    b.set_exact_sequence(Sequence::ENABLE_LOCKTIME_NO_RBF);
                }
                if !manual_outpoints.is_empty() {
                    b.add_utxos(&manual_outpoints)
                        .map_err(|e| format!("Could not add selected UTXOs: {e}"))?;
                    if strategy == "manual" {
                        b.manually_selected_only();
                    }
                }
                if send_max {
                    if strategy != "manual" {
                        b.drain_wallet();
                    }
                    b.drain_to(parsed_recipients[0].0.clone());
                } else {
                    for (script, amt) in &parsed_recipients {
                        let sats = amt.ok_or_else(|| "Enter an amount for each recipient.".to_string())?;
                        if sats == 0 {
                            return Err("Recipient amount must be greater than zero.".to_string());
                        }
                        b.add_recipient(script.clone(), Amount::from_sat(sats));
                    }
                }
                b.finish()
                    .map_err(|e| format!("Could not build transaction: {e}"))?
            }};
        }

        let psbt = match strategy.as_str() {
            "bnb" | "manual" => configure_and_finish!(
                loaded
                    .wallet
                    .build_tx()
                    .coin_selection(BranchAndBoundCoinSelection::<SingleRandomDraw>::default())
            ),
            "largest_first" => configure_and_finish!(
                loaded
                    .wallet
                    .build_tx()
                    .coin_selection(LargestFirstCoinSelection)
            ),
            "smallest_first" => configure_and_finish!(
                loaded
                    .wallet
                    .build_tx()
                    .coin_selection(SmallestFirstCoinSelection)
            ),
            "oldest_first" => configure_and_finish!(
                loaded
                    .wallet
                    .build_tx()
                    .coin_selection(OldestFirstCoinSelection)
            ),
            other => {
                return Err(format!(
                    "Unsupported coin selection strategy '{other}'. Use bnb, largest_first, smallest_first, oldest_first, or manual."
                ))
            }
        };

        // Release preview-only internal change index reservations so abandoned previews
        // never push real change outputs past the recovery gap limit.
        Self::unmark_preview_change(loaded, &psbt);
        Self::summarize_psbt(loaded, &psbt, &strategy)
    }

    pub fn build_rbf(&mut self, req: BuildRbfRequest) -> Result<RbfPreviewResponse, String> {
        let loaded = self.require_loaded_mut()?;
        let txid = Txid::from_str(req.txid.trim())
            .map_err(|_| "Invalid transaction ID for RBF.".to_string())?;
        let new_fee_rate = fee_rate_from_sat_vb(req.fee_rate_sat_vb)?;
        let cancel_to_self = req.cancel_to_self.unwrap_or(false);

        let orig_tx = loaded
            .wallet
            .tx_graph()
            .get_tx(txid)
            .ok_or_else(|| "Transaction not found in wallet.".to_string())?;
        let orig_fee = loaded.wallet.calculate_fee(&orig_tx).ok().map(|a| a.to_sat());
        let orig_vsize = orig_tx.vsize() as u64;
        let orig_rate = orig_fee
            .map(|f| (f as f64 / orig_vsize.max(1) as f64 * 100.0).round() / 100.0);

        if let Some(old_r) = orig_rate {
            if req.fee_rate_sat_vb <= old_r {
                return Err(format!(
                    "Replacement fee rate ({:.2} sat/vB) must be higher than the original ({:.2} sat/vB).",
                    req.fee_rate_sat_vb, old_r
                ));
            }
        }

        let include_global_xpubs = Self::has_key_origin(loaded);

        let (psbt, preview) = if cancel_to_self {
            // Replace by clearing external recipients and draining the original inputs back to self.
            let dest = loaded.wallet.next_unused_address(KeychainKind::Internal);
            let dest_script = dest.address.script_pubkey();

            let build_cancel = |loaded: &mut LoadedWallet, abs_fee: Option<u64>| -> Result<Psbt, String> {
                let mut b = loaded
                    .wallet
                    .build_fee_bump(txid)
                    .map_err(|e| format!("Cannot cancel transaction: {e}"))?;
                b.set_recipients(vec![])
                    .drain_to(dest_script.clone())
                    .set_exact_sequence(Sequence::ENABLE_RBF_NO_LOCKTIME);
                if let Some(fee) = abs_fee {
                    b.fee_absolute(Amount::from_sat(fee));
                } else {
                    b.fee_rate(new_fee_rate);
                }
                if include_global_xpubs {
                    b.add_global_xpubs();
                }
                b.finish()
                    .map_err(|e| format!("Could not build RBF cancel transaction: {e}"))
            };

            let first_psbt = build_cancel(loaded, None)?;
            let first_preview = Self::summarize_psbt(loaded, &first_psbt, "rbf_cancel")?;
            // Enforce BIP 125 rules 3 & 4: replacement must pay strictly more absolute fee
            // than the original tx plus at least 1 sat/vB for its own size, even when
            // cancelling a large batched payment shrinks vsize dramatically.
            if let Some(old_fee) = orig_fee {
                let min_bip125_fee = old_fee.saturating_add(first_preview.vsize.max(1));
                if first_preview.fee_sats < min_bip125_fee {
                    Self::unmark_preview_change(loaded, &first_psbt);
                    let second_psbt = build_cancel(loaded, Some(min_bip125_fee))?;
                    let second_preview = Self::summarize_psbt(loaded, &second_psbt, "rbf_cancel")?;
                    (second_psbt, second_preview)
                } else {
                    (first_psbt, first_preview)
                }
            } else {
                (first_psbt, first_preview)
            }
        } else {
            let locked = Self::locked_outpoints(loaded);
            let mut b = loaded
                .wallet
                .build_fee_bump(txid)
                .map_err(|e| format!("Cannot bump fee for this transaction: {e}"))?;
            b.fee_rate(new_fee_rate)
                .set_exact_sequence(Sequence::ENABLE_RBF_NO_LOCKTIME);
            if include_global_xpubs {
                b.add_global_xpubs();
            }
            if !locked.is_empty() {
                b.unspendable(locked);
            }
            let p = b
                .finish()
                .map_err(|e| format!("Could not build RBF replacement: {e}"))?;
            let prev = Self::summarize_psbt(loaded, &p, "rbf")?;
            (p, prev)
        };

        Self::unmark_preview_change(loaded, &psbt);
        let fee_delta = orig_fee.map(|old| preview.fee_sats as i64 - old as i64);

        Ok(RbfPreviewResponse {
            original_txid: txid.to_string(),
            original_fee_sats: orig_fee,
            original_fee_rate_sat_vb: orig_rate,
            fee_delta_sats: fee_delta,
            cancel_to_self,
            preview,
        })
    }

    pub fn build_cpfp(&mut self, req: BuildCpfpRequest) -> Result<CpfpPreviewResponse, String> {
        let electrum = self.electrum.clone();
        let loaded = self.require_loaded_mut()?;
        let parent_txid = Txid::from_str(req.txid.trim())
            .map_err(|_| "Invalid parent transaction ID.".to_string())?;
        let target_rate = req.target_package_fee_rate_sat_vb;
        let _ = fee_rate_from_sat_vb(target_rate)?;

        // Pick spendable unconfirmed output belonging to parent_txid.
        let candidates: Vec<LocalOutput> = loaded
            .wallet
            .list_unspent()
            .filter(|u| {
                u.outpoint.txid == parent_txid
                    && matches!(u.chain_position, ChainPosition::Unconfirmed { .. })
                    && !loaded.wallet.is_outpoint_locked(u.outpoint)
            })
            .collect();

        let target_utxo = if let Some(op_str) = &req.outpoint {
            let op = OutPoint::from_str(op_str.trim())
                .map_err(|_| format!("Invalid outpoint: {op_str}"))?;
            candidates
                .into_iter()
                .find(|u| u.outpoint == op)
                .ok_or_else(|| "Selected outpoint is not an unconfirmed spendable output of that transaction.".to_string())?
        } else {
            candidates
                .into_iter()
                .max_by_key(|u| u.txout.value)
                .ok_or_else(|| "No spendable unconfirmed wallet output found on that transaction for CPFP.".to_string())?
        };

        // Walk unconfirmed ancestors in wallet tx graph.
        let (ancestor_tx_count, ancestor_vsize, computed_ancestor_fee, ancestor_fee_known) =
            compute_unconfirmed_ancestors(loaded, parent_txid, &electrum);

        let ancestor_fee_sats = req
            .parent_fee_sats_override
            .unwrap_or(computed_ancestor_fee);
        let ancestor_fee_rate_sat_vb =
            (ancestor_fee_sats as f64 / ancestor_vsize.max(1) as f64 * 100.0).round() / 100.0;

        let dest = loaded.wallet.next_unused_address(KeychainKind::Internal);
        let dest_script = dest.address.script_pubkey();

        // First pass: estimate child vsize with a nominal fee.
        let est_child_vsize = match loaded.meta.script_type {
            ScriptType::Taproot => 111u64,
            _ => 110u64,
        };

        let calc_child_fee = |child_vsize: u64| -> u64 {
            let package_vsize = ancestor_vsize.saturating_add(child_vsize);
            let target_package_fee = (package_vsize as f64 * target_rate).ceil() as u64;
            let needed_for_package = target_package_fee.saturating_sub(ancestor_fee_sats);
            let min_child_fee = (child_vsize as f64 * target_rate).ceil() as u64;
            needed_for_package.max(min_child_fee).max(1)
        };

        let include_global_xpubs = Self::has_key_origin(loaded);
        let mut child_fee = calc_child_fee(est_child_vsize);
        let build_child = |loaded: &mut LoadedWallet, abs_fee: u64| -> Result<Psbt, String> {
            let mut b = loaded.wallet.build_tx();
            b.add_utxo(target_utxo.outpoint)
                .map_err(|e| format!("Cannot spend parent output: {e}"))?
                .manually_selected_only()
                .drain_to(dest_script.clone())
                .fee_absolute(Amount::from_sat(abs_fee))
                .set_exact_sequence(Sequence::ENABLE_RBF_NO_LOCKTIME);
            if include_global_xpubs {
                b.add_global_xpubs();
            }
            b.finish()
                .map_err(|e| format!("Parent output ({} sats) is too small to cover the required CPFP fee ({abs_fee} sats): {e}", target_utxo.txout.value.to_sat()))
        };

        let psbt_first = build_child(loaded, child_fee)?;
        let preview_first = Self::summarize_psbt(loaded, &psbt_first, "cpfp")?;
        let refined_fee = calc_child_fee(preview_first.vsize);
        let (psbt, preview) = if refined_fee != child_fee {
            child_fee = refined_fee;
            let psbt2 = build_child(loaded, child_fee)?;
            let preview2 = Self::summarize_psbt(loaded, &psbt2, "cpfp")?;
            (psbt2, preview2)
        } else {
            (psbt_first, preview_first)
        };

        Self::unmark_preview_change(loaded, &psbt);
        let total_pkg_fee = ancestor_fee_sats.saturating_add(preview.fee_sats);
        let total_pkg_vsize = ancestor_vsize.saturating_add(preview.vsize).max(1);
        let effective_package_fee_rate_sat_vb =
            (total_pkg_fee as f64 / total_pkg_vsize as f64 * 100.0).round() / 100.0;
        let output_sats = preview.total_output_sats;

        Ok(CpfpPreviewResponse {
            parent_txid: parent_txid.to_string(),
            spent_outpoint: target_utxo.outpoint.to_string(),
            ancestor_tx_count,
            ancestor_vsize,
            ancestor_fee_sats,
            ancestor_fee_rate_sat_vb,
            ancestor_fee_known: ancestor_fee_known || req.parent_fee_sats_override.is_some(),
            child_vsize: preview.vsize,
            child_fee_sats: preview.fee_sats,
            child_fee_rate_sat_vb: preview.fee_rate_sat_vb,
            effective_package_fee_rate_sat_vb,
            output_sats,
            preview,
        })
    }

    pub fn build_consolidate(
        &mut self,
        req: BuildConsolidateRequest,
    ) -> Result<TxPreviewResponse, String> {
        let loaded = self.require_loaded_mut()?;
        let dest = loaded.wallet.next_unused_address(KeychainKind::External);
        let dest_addr = dest.address.to_string();

        let strategy = if req.selected_utxos.as_ref().is_some_and(|v| !v.is_empty()) {
            "manual".to_string()
        } else {
            "smallest_first".to_string()
        };

        self.build_tx(BuildTxRequest {
            recipients: vec![RecipientInput {
                address: dest_addr,
                amount_sats: None,
            }],
            send_max: Some(true),
            fee_rate_sat_vb: req.fee_rate_sat_vb,
            strategy: Some(strategy),
            selected_utxos: req.selected_utxos,
            enable_rbf: req.enable_rbf.or(Some(true)),
            confirmed_only: req.confirmed_only.or(Some(true)),
        })
    }

    pub fn inspect_psbt(&self, raw: &str) -> Result<PsbtInspectResponse, String> {
        let loaded = self.require_loaded()?;
        let psbt = parse_psbt_str(raw)?;
        let summary = Self::summarize_psbt(loaded, &psbt, "psbt")?;
        let is_finalized = psbt
            .inputs
            .iter()
            .all(|i| i.final_script_sig.is_some() || i.final_script_witness.is_some());
        let all_inputs_known = summary.inputs.iter().all(|i| i.value.is_some());
        Ok(PsbtInspectResponse {
            txid: summary.txid,
            vsize: summary.vsize,
            weight: summary.weight,
            fee_sats: all_inputs_known.then_some(summary.fee_sats),
            fee_rate_sat_vb: all_inputs_known.then_some(summary.fee_rate_sat_vb),
            total_input_sats: all_inputs_known.then_some(summary.total_input_sats),
            total_output_sats: summary.total_output_sats,
            signals_rbf: summary.signals_rbf,
            is_finalized,
            can_sign: loaded.can_sign,
            inputs: summary.inputs,
            outputs: summary.outputs,
        })
    }

    pub fn sign_psbt(&self, raw: &str) -> Result<(String, bool), String> {
        let loaded = self.require_loaded()?;
        if !loaded.can_sign {
            return Err("This is a watch-only wallet. Sign the PSBT on your hardware wallet or external signer.".to_string());
        }
        let mut psbt = parse_psbt_str(raw)?;
        #[allow(deprecated)]
        let finalized = loaded
            .wallet
            .sign(&mut psbt, SignOptions::default())
            .map_err(|e| format!("Failed to sign PSBT: {e}"))?;
        Ok((format_psbt_base64(&psbt), finalized))
    }

    pub fn sign_and_broadcast(&mut self, req: PsbtActionRequest) -> Result<BroadcastResponse, String> {
        let electrum = self.electrum.clone();
        let paths = self.paths.clone();
        let loaded = self.require_loaded_mut()?;
        let mut psbt = parse_psbt_str(&req.psbt)?;

        let already_final = psbt
            .inputs
            .iter()
            .all(|i| i.final_script_sig.is_some() || i.final_script_witness.is_some());

        if !already_final {
            if loaded.can_sign {
                #[allow(deprecated)]
                let finalized = loaded
                    .wallet
                    .sign(&mut psbt, SignOptions::default())
                    .map_err(|e| format!("Signing failed: {e}"))?;
                if !finalized {
                    return Err("Transaction is only partially signed and cannot be finalized yet.".to_string());
                }
            } else {
                let finalized = loaded
                    .wallet
                    .finalize_psbt(&mut psbt, SignOptions::default())
                    .map_err(|e| format!("PSBT is not fully signed yet: {e}"))?;
                if !finalized {
                    return Err("PSBT is not signed/finalized yet. Sign it on your external device first.".to_string());
                }
            }
        }

        let fee_sats = psbt.fee().ok().map(|f| f.to_sat());
        let tx = psbt
            .extract_tx()
            .map_err(|e| format!("Failed to extract signed transaction: {e}"))?;
        let vsize = tx.vsize() as u64;
        let txid = broadcast_tx(&electrum, &tx)?;

        if let Some(label) = req.label.filter(|l| !l.trim().is_empty()) {
            let _ = loaded.meta.labels.set("tx", txid.to_string(), label);
            let _ = paths.write_meta(&loaded.meta);
        }

        // Record the broadcast transaction locally right away instead of blocking the
        // HTTP response on an Electrum sync (which could time out after broadcast succeeded).
        let mut tx_update = bdk_wallet::chain::TxUpdate::<bdk_wallet::chain::ConfirmationBlockTime>::default();
        tx_update.txs.push(Arc::new(tx));
        tx_update.seen_ats.insert((txid, now_unix()));
        let _ = loaded.wallet.apply_update(bdk_wallet::Update {
            tx_update,
            ..Default::default()
        });
        let _ = loaded.wallet.persist(&mut loaded.store);

        Ok(BroadcastResponse {
            txid: txid.to_string(),
            fee_sats,
            vsize,
        })
    }
}

fn estimate_signed_size(tx: &bdk_wallet::bitcoin::Transaction, script_type: ScriptType) -> (u64, u64) {
    // Base weight (non-witness) + estimated witness weight per input.
    let base_wu = tx.weight().to_wu();
    let has_witness = tx.input.iter().any(|i| !i.witness.is_empty());
    if has_witness {
        return (tx.vsize() as u64, base_wu);
    }
    let witness_per_input: u64 = match script_type {
        ScriptType::Taproot => 66, // 1 stack item (64-byte Schnorr sig + varint)
        _ => 108,                  // 2 stack items (72-byte DER sig + 33-byte pubkey + varints)
    };
    let est_wu = base_wu + 2 + (tx.input.len() as u64) * witness_per_input;
    let est_vsize = (est_wu + 3) / 4;
    (est_vsize, est_wu)
}

fn compute_unconfirmed_ancestors(
    loaded: &LoadedWallet,
    start_txid: Txid,
    electrum: &ElectrumConfig,
) -> (usize, u64, u64, bool) {
    let mut visited = HashSet::new();
    let mut stack = vec![start_txid];
    let mut total_vsize = 0u64;
    let mut total_fee = 0u64;
    let mut all_fees_known = true;

    let confirmed_set: HashSet<Txid> = loaded
        .wallet
        .transactions()
        .filter(|t| matches!(t.chain_position, ChainPosition::Confirmed { .. }))
        .map(|t| t.tx_node.txid)
        .collect();

    while let Some(txid) = stack.pop() {
        if !visited.insert(txid) || confirmed_set.contains(&txid) {
            continue;
        }
        let Some(tx) = loaded.wallet.tx_graph().get_tx(txid) else {
            continue;
        };
        total_vsize = total_vsize.saturating_add(tx.vsize() as u64);

        if let Ok(fee) = loaded.wallet.calculate_fee(&tx) {
            total_fee = total_fee.saturating_add(fee.to_sat());
        } else {
            // For incoming unconfirmed txs whose inputs aren't ours, try fetching prev txs via Electrum.
            let mut input_sum = 0u64;
            let mut resolved_all = true;
            for txin in &tx.input {
                let prev_op = txin.previous_output;
                let prev_val = loaded
                    .wallet
                    .tx_graph()
                    .get_txout(prev_op)
                    .map(|o| o.value.to_sat())
                    .or_else(|| {
                        fetch_tx(electrum, prev_op.txid)
                            .ok()
                            .and_then(|ptx| ptx.output.get(prev_op.vout as usize).map(|o| o.value.to_sat()))
                    });
                if let Some(v) = prev_val {
                    input_sum = input_sum.saturating_add(v);
                } else {
                    resolved_all = false;
                }
            }
            if resolved_all {
                let output_sum: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
                total_fee = total_fee.saturating_add(input_sum.saturating_sub(output_sum));
            } else {
                all_fees_known = false;
            }
        }

        for txin in &tx.input {
            let prev = txin.previous_output.txid;
            if confirmed_set.contains(&prev) {
                continue;
            }
            if loaded.wallet.tx_graph().get_tx(prev).is_some() {
                stack.push(prev);
            } else {
                // External input whose parent tx is outside our wallet graph may itself
                // be unconfirmed; do not overstate full ancestor package completeness.
                all_fees_known = false;
            }
        }
    }

    (visited.len(), total_vsize, total_fee, all_fees_known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdk_wallet::bitcoin::absolute::LockTime;
    use bdk_wallet::bitcoin::blockdata::transaction::Version;
    use bdk_wallet::bitcoin::{Transaction, TxOut};
    use bdk_wallet::chain::{BlockId, ConfirmationBlockTime, TxUpdate};
    use std::sync::Arc;

    fn temp_wallet_dir(label: &str) -> std::path::PathBuf {
        let mut r = [0u8; 8];
        getrandom::getrandom(&mut r).unwrap();
        let dir = std::env::temp_dir().join(format!("rbitcoin-wallet-test-{label}-{}", hex::encode(r)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_service(dir: &std::path::Path) -> WalletService {
        WalletService::new(
            WalletPaths::new(dir),
            ElectrumConfig {
                url: "tcp://127.0.0.1:1".to_string(),
                timeout_secs: 1,
            },
        )
    }

    fn fund_wallet_utxo(
        loaded: &mut LoadedWallet,
        sats: u64,
        confirmed_height: Option<u32>,
        input_seed: u8,
    ) -> OutPoint {
        let addr = loaded.wallet.reveal_next_address(KeychainKind::External).address;
        let funding_tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint {
                    txid: Txid::from_str(&format!(
                        "{:02x}{}",
                        input_seed,
                        "11".repeat(31)
                    ))
                    .unwrap(),
                    vout: 0,
                },
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Amount::from_sat(sats),
                script_pubkey: addr.script_pubkey(),
            }],
        };
        let txid = funding_tx.compute_txid();
        let mut tx_update = TxUpdate::<ConfirmationBlockTime>::default();
        tx_update.txs.push(Arc::new(funding_tx));
        if let Some(h) = confirmed_height {
            let block_id = BlockId {
                height: h,
                hash: bdk_wallet::bitcoin::hashes::Hash::all_zeros(),
            };
            let new_tip = loaded.wallet.local_chain().tip().insert(block_id);
            tx_update.anchors.insert((
                ConfirmationBlockTime {
                    block_id,
                    confirmation_time: 1_700_000_000 + h as u64 * 600,
                },
                txid,
            ));
            loaded
                .wallet
                .apply_update(bdk_wallet::Update {
                    chain: Some(new_tip),
                    tx_update,
                    ..Default::default()
                })
                .unwrap();
        } else {
            tx_update.seen_ats.insert((txid, 1_700_100_000));
            loaded
                .wallet
                .apply_update(bdk_wallet::Update {
                    tx_update,
                    ..Default::default()
                })
                .unwrap();
        }
        OutPoint { txid, vout: 0 }
    }

    #[test]
    fn create_lock_unlock_reveal_and_delete() {
        let dir = temp_wallet_dir("lifecycle");
        let mut svc = make_service(&dir);
        assert!(!svc.status().unwrap().initialized);

        let created = svc
            .create_wallet(CreateWalletRequest {
                name: Some("Savings".to_string()),
                word_count: Some(12),
                script_type: Some(ScriptType::Taproot),
                bip39_passphrase: None,
                passphrase: "super-strong-passphrase".to_string(),
                network: Some("regtest".to_string()),
            })
            .unwrap();
        assert_eq!(created.mnemonic.split_whitespace().count(), 12);
        assert!(created.status.initialized);
        assert!(created.status.unlocked);
        assert!(created.status.can_sign);
        assert_eq!(created.status.script_type, Some(ScriptType::Taproot));

        let addr = svc.next_receive_address(false).unwrap();
        assert!(addr.address.starts_with("bcrt1p"));

        let locked = svc.lock().unwrap();
        assert!(locked.initialized);
        assert!(!locked.unlocked);

        assert!(svc.unlock("wrong-passphrase").is_err());
        let unlocked = svc.unlock("super-strong-passphrase").unwrap();
        assert!(unlocked.unlocked);

        let revealed = svc.reveal_mnemonic("super-strong-passphrase").unwrap();
        assert_eq!(revealed.mnemonic, created.mnemonic);

        let wiped = svc.delete_wallet().unwrap();
        assert!(!wiped.initialized);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_only_multipath_and_zpub_import() {
        let dir = temp_wallet_dir("watch");
        let mut svc = make_service(&dir);

        // Generate a valid xpub from a test mnemonic first
        let mnemonic = Mnemonic::parse_in_normalized(
            Language::English,
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
        let (_, ext_pub, _, int_pub) =
            build_descriptors_from_mnemonic(&mnemonic, "", ScriptType::Wpkh, Network::Regtest)
                .unwrap();
        let multipath = ext_pub.split('#').next().unwrap().replace("/0/*", "/<0;1>/*");

        let status = svc
            .import_watch_only(ImportWatchOnlyRequest {
                name: Some("Coldcard".to_string()),
                external_descriptor: multipath,
                internal_descriptor: None,
                script_type: Some(ScriptType::Wpkh),
                master_fingerprint: None,
                derivation_path: None,
                network: Some("regtest".to_string()),
            })
            .unwrap();
        assert!(status.initialized);
        assert!(status.unlocked);
        assert!(!status.can_sign);
        assert_eq!(status.mode, Some(WalletMode::WatchOnly));
        assert!(status.external_descriptor_public.as_deref().unwrap().contains("wpkh("));
        let _ = int_pub;

        // Watch-only auto-opens on restart without passphrase.
        let svc2 = make_service(&dir);
        assert!(svc2.status().unwrap().unlocked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coin_selection_strategies_and_utxo_freezing() {
        let dir = temp_wallet_dir("coinsel");
        let mut svc = make_service(&dir);
        svc.create_wallet(CreateWalletRequest {
            name: None,
            word_count: Some(12),
            script_type: Some(ScriptType::Wpkh),
            bip39_passphrase: None,
            passphrase: "test-passphrase-123".to_string(),
            network: Some("regtest".to_string()),
        })
        .unwrap();

        let loaded = svc.loaded.as_mut().unwrap();
        let op_small = fund_wallet_utxo(loaded, 20_000, Some(100), 1);
        let op_medium = fund_wallet_utxo(loaded, 50_000, Some(105), 2);
        let op_large = fund_wallet_utxo(loaded, 200_000, Some(110), 3);
        let recipient = loaded.wallet.reveal_next_address(KeychainKind::External).address.to_string();

        // Largest first should pick the 200k UTXO for a 15k spend.
        let largest = svc
            .build_tx(BuildTxRequest {
                recipients: vec![RecipientInput {
                    address: recipient.clone(),
                    amount_sats: Some(15_000),
                }],
                send_max: Some(false),
                fee_rate_sat_vb: 2.0,
                strategy: Some("largest_first".to_string()),
                selected_utxos: None,
                enable_rbf: Some(true),
                confirmed_only: Some(true),
            })
            .unwrap();
        assert_eq!(largest.inputs.len(), 1);
        assert_eq!(largest.inputs[0].outpoint, op_large.to_string());
        assert!(largest.signals_rbf);

        // Smallest first should pick the 20k UTXO for a 15k spend.
        let smallest = svc
            .build_tx(BuildTxRequest {
                recipients: vec![RecipientInput {
                    address: recipient.clone(),
                    amount_sats: Some(15_000),
                }],
                send_max: Some(false),
                fee_rate_sat_vb: 2.0,
                strategy: Some("smallest_first".to_string()),
                selected_utxos: None,
                enable_rbf: Some(true),
                confirmed_only: Some(true),
            })
            .unwrap();
        assert_eq!(smallest.inputs.len(), 1);
        assert_eq!(smallest.inputs[0].outpoint, op_small.to_string());

        // Freeze the 200k UTXO -> largest_first must now pick 50k UTXO, and manual spending 200k fails.
        svc.set_utxo_freeze(FreezeRequest {
            outpoints: vec![op_large.to_string()],
            frozen: true,
        })
        .unwrap();
        let after_freeze = svc
            .build_tx(BuildTxRequest {
                recipients: vec![RecipientInput {
                    address: recipient.clone(),
                    amount_sats: Some(15_000),
                }],
                send_max: Some(false),
                fee_rate_sat_vb: 2.0,
                strategy: Some("largest_first".to_string()),
                selected_utxos: None,
                enable_rbf: Some(true),
                confirmed_only: Some(true),
            })
            .unwrap();
        assert_eq!(after_freeze.inputs[0].outpoint, op_medium.to_string());

        assert!(svc
            .build_tx(BuildTxRequest {
                recipients: vec![RecipientInput {
                    address: recipient,
                    amount_sats: Some(15_000),
                }],
                send_max: Some(false),
                fee_rate_sat_vb: 2.0,
                strategy: Some("manual".to_string()),
                selected_utxos: Some(vec![op_large.to_string()]),
                enable_rbf: Some(true),
                confirmed_only: Some(false),
            })
            .is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rbf_fee_bump_and_cpfp_package_math() {
        let dir = temp_wallet_dir("rbf_cpfp");
        let mut svc = make_service(&dir);
        svc.create_wallet(CreateWalletRequest {
            name: None,
            word_count: Some(12),
            script_type: Some(ScriptType::Wpkh),
            bip39_passphrase: None,
            passphrase: "test-passphrase-123".to_string(),
            network: Some("regtest".to_string()),
        })
        .unwrap();

        let loaded = svc.loaded.as_mut().unwrap();
        let _ = fund_wallet_utxo(loaded, 100_000, Some(100), 9);

        // Build an external destination address (different wallet) so tx is an outgoing spend with change.
        let ext_addr = Address::p2wpkh(
            &bdk_wallet::bitcoin::CompressedPublicKey::from_slice(&[
                0x02, 0x50, 0x86, 0x3a, 0xd6, 0x4a, 0x87, 0xae, 0x8a, 0x2f, 0xe8, 0x3c, 0x1a, 0xf1,
                0xa8, 0x40, 0x3c, 0xb5, 0x3f, 0x53, 0xe4, 0x86, 0xd8, 0x51, 0x1d, 0xad, 0x8a, 0x04,
                0x88, 0x7e, 0x5b, 0x23, 0x52,
            ])
            .unwrap(),
            Network::Regtest,
        );

        let initial = svc
            .build_tx(BuildTxRequest {
                recipients: vec![RecipientInput {
                    address: ext_addr.to_string(),
                    amount_sats: Some(30_000),
                }],
                send_max: Some(false),
                fee_rate_sat_vb: 2.0,
                strategy: Some("bnb".to_string()),
                selected_utxos: None,
                enable_rbf: Some(true),
                confirmed_only: Some(true),
            })
            .unwrap();

        // Sign and insert the unconfirmed tx into the wallet graph (simulating broadcast).
        let (signed_b64, finalized) = svc.sign_psbt(&initial.psbt_base64).unwrap();
        assert!(finalized);
        let signed_tx = parse_psbt_str(&signed_b64).unwrap().extract_tx().unwrap();
        let parent_txid = signed_tx.compute_txid();
        {
            let loaded = svc.loaded.as_mut().unwrap();
            let mut tx_update = TxUpdate::<ConfirmationBlockTime>::default();
            tx_update.txs.push(Arc::new(signed_tx));
            tx_update.seen_ats.insert((parent_txid, 1_700_200_000));
            loaded
                .wallet
                .apply_update(bdk_wallet::Update {
                    tx_update,
                    ..Default::default()
                })
                .unwrap();
        }

        // Verify activity shows both can_rbf and can_cpfp on the unconfirmed spend!
        let txs = svc.list_transactions().unwrap();
        let parent_dto = txs.iter().find(|t| t.txid == parent_txid.to_string()).unwrap();
        assert!(parent_dto.can_rbf);
        assert!(parent_dto.can_cpfp);
        assert!(!parent_dto.cpfp_outpoints.is_empty());

        // 1) Test RBF bump from 2 sat/vB -> 10 sat/vB.
        let rbf = svc
            .build_rbf(BuildRbfRequest {
                txid: parent_txid.to_string(),
                fee_rate_sat_vb: 10.0,
                cancel_to_self: Some(false),
            })
            .unwrap();
        assert!(rbf.preview.fee_sats > initial.fee_sats);
        assert!(rbf.preview.fee_rate_sat_vb >= 9.5);
        assert_ne!(rbf.preview.txid, parent_txid.to_string());

        // 2) Test RBF cancel-to-self.
        let cancel = svc
            .build_rbf(BuildRbfRequest {
                txid: parent_txid.to_string(),
                fee_rate_sat_vb: 12.0,
                cancel_to_self: Some(true),
            })
            .unwrap();
        assert!(cancel.cancel_to_self);
        assert!(cancel.preview.outputs.iter().all(|o| o.is_ours));

        // 3) Test CPFP targeting 15 sat/vB effective package rate!
        let cpfp = svc
            .build_cpfp(BuildCpfpRequest {
                txid: parent_txid.to_string(),
                outpoint: None,
                target_package_fee_rate_sat_vb: 15.0,
                parent_fee_sats_override: None,
            })
            .unwrap();
        assert!(cpfp.ancestor_fee_known);
        assert!(cpfp.effective_package_fee_rate_sat_vb >= 14.9);
        assert!(cpfp.child_fee_rate_sat_vb > 15.0);
        assert!(cpfp.output_sats > 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bip329_labels_roundtrip() {
        let dir = temp_wallet_dir("labels");
        let mut svc = make_service(&dir);
        svc.create_wallet(CreateWalletRequest {
            name: None,
            word_count: Some(12),
            script_type: Some(ScriptType::Wpkh),
            bip39_passphrase: None,
            passphrase: "test-passphrase-123".to_string(),
            network: Some("regtest".to_string()),
        })
        .unwrap();

        svc.set_label(SetLabelRequest {
            kind: "tx".to_string(),
            reference: "a".repeat(64),
            label: "Coffee".to_string(),
        })
        .unwrap();
        let exported = svc.export_labels().unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].label.as_deref(), Some("Coffee"));

        let imported = svc
            .import_labels(vec![Bip329Record {
                kind: "addr".to_string(),
                reference: "bcrt1qtest".to_string(),
                label: "Payroll".to_string().into(),
            }])
            .unwrap();
        assert_eq!(imported, 1);
        assert_eq!(svc.export_labels().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bare_account_xpub_and_ypub_watch_only_build_psbt() {
        let dir = temp_wallet_dir("bare_xpub");
        let mut svc = make_service(&dir);

        let mnemonic = Mnemonic::parse_in_normalized(
            Language::English,
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
        let seed = mnemonic.to_seed("");
        let master = Xpriv::new_master(Network::Bitcoin, &seed).unwrap();
        let secp = Secp256k1::new();
        let path = bdk_wallet::bitcoin::bip32::DerivationPath::from_str("m/84'/0'/0'").unwrap();
        let acct_xpub = bdk_wallet::bitcoin::bip32::Xpub::from_priv(
            &secp,
            &master.derive_priv(&secp, &path).unwrap(),
        )
        .to_string();

        // 1) Bare account xpub without origin must still build a PSBT cleanly.
        svc.import_watch_only(ImportWatchOnlyRequest {
            name: Some("Bare xpub".to_string()),
            external_descriptor: acct_xpub.clone(),
            internal_descriptor: None,
            script_type: Some(ScriptType::Wpkh),
            master_fingerprint: None,
            derivation_path: None,
            network: Some("mainnet".to_string()),
        })
        .unwrap();
        let loaded = svc.loaded.as_mut().unwrap();
        let _ = fund_wallet_utxo(loaded, 100_000, Some(100), 42);
        let dest = loaded
            .wallet
            .reveal_next_address(KeychainKind::External)
            .address
            .to_string();
        let preview = svc
            .build_tx(BuildTxRequest {
                recipients: vec![RecipientInput {
                    address: dest,
                    amount_sats: Some(25_000),
                }],
                send_max: Some(false),
                fee_rate_sat_vb: 3.0,
                strategy: Some("bnb".to_string()),
                selected_utxos: None,
                enable_rbf: Some(true),
                confirmed_only: Some(true),
            })
            .unwrap();
        assert!(!preview.psbt_base64.is_empty());
        assert!(!preview.can_sign);

        // 2) Same xpub with master fingerprint + derivation path attaches origin and global xpubs.
        svc.delete_wallet().unwrap();
        let fp = hex::encode(master.fingerprint(&secp).to_bytes());
        let st = svc
            .import_watch_only(ImportWatchOnlyRequest {
                name: Some("Origin xpub".to_string()),
                external_descriptor: acct_xpub.clone(),
                internal_descriptor: None,
                script_type: Some(ScriptType::Wpkh),
                master_fingerprint: Some(fp.clone()),
                derivation_path: Some("m/84'/0'/0'".to_string()),
                network: Some("mainnet".to_string()),
            })
            .unwrap();
        let ext_str = st.external_descriptor_public.as_deref().unwrap();
        assert!(
            ext_str.contains(&format!("[{fp}/84'/0'/0']"))
                || ext_str.contains(&format!("[{fp}/84h/0h/0h]")),
            "unexpected descriptor: {ext_str}"
        );

        // 3) ypub must map to sh(wpkh(...)) instead of native SegWit wpkh(...).
        let mut raw_xpub = bdk_wallet::bitcoin::base58::decode_check(&acct_xpub).unwrap();
        raw_xpub[0..4].copy_from_slice(&[0x04, 0x9D, 0x7C, 0xB2]); // ypub
        let ypub = bdk_wallet::bitcoin::base58::encode_check(&raw_xpub);
        let (y_ext, y_int, y_script) =
            normalize_watch_only_descriptors(&ypub, None, ScriptType::Wpkh, None, None, Network::Bitcoin)
                .unwrap();
        assert!(y_ext.starts_with("sh(wpkh("));
        assert!(y_int.starts_with("sh(wpkh("));
        assert_eq!(y_script, ScriptType::Custom);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multisig_descriptor_derives_change_for_all_cosigners() {
        let ext = "wsh(sortedmulti(2,[11111111/48h/1h/0h/2h]tpubD6NzVbkrYhZ4XgiXtGrdW5XDAPFCL9h7we1vwNCpn8tGbBcgfVYjXyhWo4E1xkh56hjod1RhGjxbaTLV3X4FyWuejifB9jusQ46QzG87VKp/0/*,[22222222/48h/1h/0h/2h]tpubD6NzVbkrYhZ4XgiXtGrdW5XDAPFCL9h7we1vwNCpn8tGbBcgfVYjXyhWo4E1xkh56hjod1RhGjxbaTLV3X4FyWuejifB9jusQ46QzG87VKp/0/*))";
        let (e, i, _) =
            normalize_watch_only_descriptors(ext, None, ScriptType::Custom, None, None, Network::Regtest)
                .unwrap();
        assert_eq!(e.matches("/0/*").count(), 2);
        assert_eq!(i.matches("/1/*").count(), 2);
        assert_eq!(i.matches("/0/*").count(), 0);
    }

    #[test]
    fn abandoned_previews_do_not_burn_change_indices_and_manual_respects_confirmed_only() {
        let dir = temp_wallet_dir("gap_and_conf");
        let mut svc = make_service(&dir);
        svc.create_wallet(CreateWalletRequest {
            name: None,
            word_count: Some(12),
            script_type: Some(ScriptType::Wpkh),
            bip39_passphrase: None,
            passphrase: "test-passphrase-123".to_string(),
            network: Some("regtest".to_string()),
        })
        .unwrap();

        let loaded = svc.loaded.as_mut().unwrap();
        let _ = fund_wallet_utxo(loaded, 100_000, Some(100), 11);
        let unconf_op = fund_wallet_utxo(loaded, 50_000, None, 12);
        let recipient = loaded
            .wallet
            .reveal_next_address(KeychainKind::External)
            .address
            .to_string();

        // 30 consecutive abandoned previews must all reuse internal index 0.
        let mut change_addrs = HashSet::new();
        for _ in 0..30 {
            let p = svc
                .build_tx(BuildTxRequest {
                    recipients: vec![RecipientInput {
                        address: recipient.clone(),
                        amount_sats: Some(15_000),
                    }],
                    send_max: Some(false),
                    fee_rate_sat_vb: 2.0,
                    strategy: Some("bnb".to_string()),
                    selected_utxos: None,
                    enable_rbf: Some(true),
                    confirmed_only: Some(true),
                })
                .unwrap();
            let ch = p.outputs.iter().find(|o| o.is_change).unwrap();
            change_addrs.insert(ch.address.clone());
        }
        assert_eq!(change_addrs.len(), 1);

        // Manual selection with confirmed_only=true must reject an unconfirmed UTXO.
        let err = svc
            .build_tx(BuildTxRequest {
                recipients: vec![RecipientInput {
                    address: recipient,
                    amount_sats: Some(10_000),
                }],
                send_max: Some(false),
                fee_rate_sat_vb: 2.0,
                strategy: Some("manual".to_string()),
                selected_utxos: Some(vec![unconf_op.to_string()]),
                enable_rbf: Some(true),
                confirmed_only: Some(true),
            })
            .unwrap_err();
        assert!(err.contains("unconfirmed"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_delete_rejected_and_truncated_cache_recovers_on_unlock() {
        let dir = temp_wallet_dir("lock_del_recover");
        let mut svc = make_service(&dir);
        svc.create_wallet(CreateWalletRequest {
            name: None,
            word_count: Some(12),
            script_type: Some(ScriptType::Wpkh),
            bip39_passphrase: None,
            passphrase: "test-passphrase-123".to_string(),
            network: Some("regtest".to_string()),
        })
        .unwrap();

        svc.lock().unwrap();
        // Deleting while locked must fail!
        assert!(svc.delete_wallet().is_err());

        // Truncate wallet.bdk cache to simulate interrupted append during SIGTERM.
        let store_path = svc.paths.bdk_store_path();
        let data = std::fs::read(&store_path).unwrap();
        std::fs::write(&store_path, &data[..data.len().saturating_sub(5)]).unwrap();

        // Unlock must recover gracefully and rebuild wallet.bdk instead of bricking access.
        let unlocked = svc.unlock("test-passphrase-123").unwrap();
        assert!(unlocked.unlocked);
        assert!(unlocked.can_sign);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rbf_cancel_of_batched_tx_enforces_bip125_absolute_fee() {
        let dir = temp_wallet_dir("rbf_bip125");
        let mut svc = make_service(&dir);
        svc.create_wallet(CreateWalletRequest {
            name: None,
            word_count: Some(12),
            script_type: Some(ScriptType::Wpkh),
            bip39_passphrase: None,
            passphrase: "test-passphrase-123".to_string(),
            network: Some("regtest".to_string()),
        })
        .unwrap();

        let loaded = svc.loaded.as_mut().unwrap();
        let _ = fund_wallet_utxo(loaded, 500_000, Some(100), 77);
        let ext_addr = Address::p2wpkh(
            &bdk_wallet::bitcoin::CompressedPublicKey::from_slice(&[
                0x02, 0x50, 0x86, 0x3a, 0xd6, 0x4a, 0x87, 0xae, 0x8a, 0x2f, 0xe8, 0x3c, 0x1a, 0xf1,
                0xa8, 0x40, 0x3c, 0xb5, 0x3f, 0x53, 0xe4, 0x86, 0xd8, 0x51, 0x1d, 0xad, 0x8a, 0x04,
                0x88, 0x7e, 0x5b, 0x23, 0x52,
            ])
            .unwrap(),
            Network::Regtest,
        );

        // Build a 10-recipient batched payment at 2 sat/vB (~800+ sat fee).
        let recipients: Vec<RecipientInput> = (0..10)
            .map(|_| RecipientInput {
                address: ext_addr.to_string(),
                amount_sats: Some(10_000),
            })
            .collect();
        let batched = svc
            .build_tx(BuildTxRequest {
                recipients,
                send_max: Some(false),
                fee_rate_sat_vb: 2.0,
                strategy: Some("bnb".to_string()),
                selected_utxos: None,
                enable_rbf: Some(true),
                confirmed_only: Some(true),
            })
            .unwrap();
        let (signed_b64, _) = svc.sign_psbt(&batched.psbt_base64).unwrap();
        let signed_tx = parse_psbt_str(&signed_b64).unwrap().extract_tx().unwrap();
        let batched_txid = signed_tx.compute_txid();
        {
            let loaded = svc.loaded.as_mut().unwrap();
            let mut tx_update = TxUpdate::<ConfirmationBlockTime>::default();
            tx_update.txs.push(Arc::new(signed_tx));
            tx_update.seen_ats.insert((batched_txid, 1_700_300_000));
            loaded
                .wallet
                .apply_update(bdk_wallet::Update {
                    tx_update,
                    ..Default::default()
                })
                .unwrap();
        }

        // Cancel at 3 sat/vB: even though 1-output cancel is ~110 vB (330 sats at 3 sat/vB),
        // BIP 125 rules 3 & 4 require fee >= orig_fee + replacement_vsize!
        let cancel = svc
            .build_rbf(BuildRbfRequest {
                txid: batched_txid.to_string(),
                fee_rate_sat_vb: 3.0,
                cancel_to_self: Some(true),
            })
            .unwrap();
        assert!(cancel.preview.fee_sats >= batched.fee_sats + cancel.preview.vsize);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
