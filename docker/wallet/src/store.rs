use crate::crypto::{atomic_write_private, EncryptedBlob};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use zeroize::Zeroize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalletMode {
    Hot,
    WatchOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptType {
    Wpkh,
    Taproot,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletMetadata {
    pub version: u8,
    pub name: String,
    pub mode: WalletMode,
    pub script_type: ScriptType,
    pub network: String,
    pub external_descriptor_public: String,
    pub internal_descriptor_public: String,
    pub created_at: u64,
    pub last_synced_at: Option<u64>,
    pub full_scan_done: bool,
    #[serde(default)]
    pub labels: LabelBook,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LabelBook {
    #[serde(default)]
    pub tx: BTreeMap<String, String>,
    #[serde(default)]
    pub output: BTreeMap<String, String>,
    #[serde(default)]
    pub addr: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bip329Record {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl LabelBook {
    pub fn set(&mut self, kind: &str, reference: String, label: String) -> Result<(), String> {
        let trimmed = label.trim().to_string();
        if trimmed.len() > 256 {
            return Err("Label must be 256 characters or fewer.".to_string());
        }
        let target = match kind {
            "tx" => &mut self.tx,
            "output" => &mut self.output,
            "addr" => &mut self.addr,
            _ => return Err("Label type must be tx, output, or addr.".to_string()),
        };
        if trimmed.is_empty() {
            target.remove(&reference);
        } else {
            target.insert(reference, trimmed);
        }
        Ok(())
    }

    pub fn export_bip329(&self) -> Vec<Bip329Record> {
        let mut out = Vec::new();
        for (k, v) in &self.tx {
            out.push(Bip329Record {
                kind: "tx".to_string(),
                reference: k.clone(),
                label: Some(v.clone()),
            });
        }
        for (k, v) in &self.output {
            out.push(Bip329Record {
                kind: "output".to_string(),
                reference: k.clone(),
                label: Some(v.clone()),
            });
        }
        for (k, v) in &self.addr {
            out.push(Bip329Record {
                kind: "addr".to_string(),
                reference: k.clone(),
                label: Some(v.clone()),
            });
        }
        out
    }

    pub fn import_bip329(&mut self, records: Vec<Bip329Record>) -> Result<usize, String> {
        let mut imported = 0usize;
        for rec in records {
            if matches!(rec.kind.as_str(), "tx" | "output" | "addr") {
                if let Some(label) = rec.label {
                    self.set(&rec.kind, rec.reference, label)?;
                    imported += 1;
                }
            }
        }
        Ok(imported)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Zeroize)]
#[zeroize(drop)]
pub struct WalletSecrets {
    pub mnemonic: String,
    pub bip39_passphrase: String,
    pub external_descriptor_private: String,
    pub internal_descriptor_private: String,
}

#[derive(Debug, Clone)]
pub struct WalletPaths {
    pub dir: PathBuf,
}

impl WalletPaths {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn meta_path(&self) -> PathBuf {
        self.dir.join("meta.json")
    }

    pub fn secrets_path(&self) -> PathBuf {
        self.dir.join("secrets.enc.json")
    }

    pub fn bdk_store_path(&self) -> PathBuf {
        self.dir.join("wallet.bdk")
    }

    pub fn exists(&self) -> bool {
        self.meta_path().exists()
    }

    pub fn read_meta(&self) -> Result<Option<WalletMetadata>, String> {
        let path = self.meta_path();
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read wallet metadata: {e}"))?;
        let meta = serde_json::from_str(&raw)
            .map_err(|e| format!("Wallet metadata is corrupt: {e}"))?;
        Ok(Some(meta))
    }

    pub fn write_meta(&self, meta: &WalletMetadata) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(meta)
            .map_err(|e| format!("Failed to encode wallet metadata: {e}"))?;
        atomic_write_private(&self.meta_path(), &bytes)
    }

    pub fn read_secrets(&self) -> Result<Option<EncryptedBlob>, String> {
        let path = self.secrets_path();
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read encrypted wallet secrets: {e}"))?;
        let blob = serde_json::from_str(&raw)
            .map_err(|e| format!("Encrypted wallet file is corrupt: {e}"))?;
        Ok(Some(blob))
    }

    pub fn write_secrets(&self, blob: &EncryptedBlob) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(blob)
            .map_err(|e| format!("Failed to encode encrypted secrets: {e}"))?;
        atomic_write_private(&self.secrets_path(), &bytes)
    }

    pub fn wipe_all(&self) -> Result<(), String> {
        for path in [self.meta_path(), self.secrets_path(), self.bdk_store_path()] {
            if path.exists() {
                fs::remove_file(&path)
                    .map_err(|e| format!("Failed to delete {}: {e}", path.display()))?;
            }
        }
        Ok(())
    }

    pub fn ensure_dir(&self) -> Result<(), String> {
        ensure_private_dir(&self.dir)
    }
}

pub fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("Failed to create wallet directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}
