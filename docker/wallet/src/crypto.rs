use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedBlob {
    pub version: u8,
    pub kdf: String,
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

const DEFAULT_M_COST_KIB: u32 = 19 * 1024; // 19 MiB (OWASP Argon2id minimum)
const DEFAULT_T_COST: u32 = 2;
const DEFAULT_P_COST: u32 = 1;

fn derive_key(
    passphrase: &str,
    salt: &[u8],
    m_cost_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let params = Params::new(m_cost_kib, t_cost, p_cost, Some(32))
        .map_err(|e| format!("invalid KDF parameters: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
        .map_err(|e| format!("key derivation failed: {e}"))?;
    Ok(key)
}

pub fn encrypt_bytes(passphrase: &str, plaintext: &[u8]) -> Result<EncryptedBlob, String> {
    encrypt_bytes_with_params(
        passphrase,
        plaintext,
        DEFAULT_M_COST_KIB,
        DEFAULT_T_COST,
        DEFAULT_P_COST,
    )
}

pub fn encrypt_bytes_with_params(
    passphrase: &str,
    plaintext: &[u8],
    m_cost_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<EncryptedBlob, String> {
    if passphrase.len() < 8 {
        return Err("Wallet passphrase must be at least 8 characters.".to_string());
    }
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut salt).map_err(|e| format!("RNG error: {e}"))?;
    getrandom::getrandom(&mut nonce_bytes).map_err(|e| format!("RNG error: {e}"))?;

    let key = derive_key(passphrase, &salt, m_cost_kib, t_cost, p_cost)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&*key)
        .map_err(|e| format!("cipher init failed: {e}"))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
        .map_err(|_| "encryption failed".to_string())?;

    Ok(EncryptedBlob {
        version: 1,
        kdf: "argon2id".to_string(),
        m_cost_kib,
        t_cost,
        p_cost,
        salt_b64: BASE64.encode(salt),
        nonce_b64: BASE64.encode(nonce_bytes),
        ciphertext_b64: BASE64.encode(ciphertext),
    })
}

pub fn decrypt_bytes(passphrase: &str, blob: &EncryptedBlob) -> Result<Zeroizing<Vec<u8>>, String> {
    if blob.version != 1 || blob.kdf != "argon2id" {
        return Err("Unsupported encrypted wallet format.".to_string());
    }
    let salt = BASE64
        .decode(&blob.salt_b64)
        .map_err(|_| "Corrupt wallet salt.".to_string())?;
    let nonce_bytes = BASE64
        .decode(&blob.nonce_b64)
        .map_err(|_| "Corrupt wallet nonce.".to_string())?;
    if nonce_bytes.len() != 12 {
        return Err("Corrupt wallet nonce length.".to_string());
    }
    let ciphertext = BASE64
        .decode(&blob.ciphertext_b64)
        .map_err(|_| "Corrupt wallet ciphertext.".to_string())?;

    let key = derive_key(
        passphrase,
        &salt,
        blob.m_cost_kib,
        blob.t_cost,
        blob.p_cost,
    )?;
    let cipher = ChaCha20Poly1305::new_from_slice(&*key)
        .map_err(|e| format!("cipher init failed: {e}"))?;
    let mut plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_ref())
        .map_err(|_| "Incorrect wallet passphrase.".to_string())?;
    let wrapped = Zeroizing::new(plaintext.clone());
    plaintext.zeroize();
    Ok(wrapped)
}

pub fn atomic_write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create directory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut rand_suffix = [0u8; 8];
    getrandom::getrandom(&mut rand_suffix).map_err(|e| format!("RNG error: {e}"))?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("wallet"),
        hex::encode(rand_suffix)
    );
    let tmp_path = path.with_file_name(tmp_name);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| format!("failed to open temp file: {e}"))?;
    if let Err(e) = file.write_all(data).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write temp file: {e}"));
    }
    drop(file);

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to replace file: {e}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_wrong_passphrase() {
        let secret = b"abandon abandon abandon about";
        let blob = encrypt_bytes_with_params("correct horse battery staple", secret, 4096, 1, 1)
            .expect("encrypt");
        let decrypted = decrypt_bytes("correct horse battery staple", &blob).expect("decrypt");
        assert_eq!(&*decrypted, secret);
        let err = decrypt_bytes("wrong passphrase", &blob).unwrap_err();
        assert!(err.contains("Incorrect"));
    }

    #[test]
    fn rejects_short_passphrase() {
        let err = encrypt_bytes("short", b"secret").unwrap_err();
        assert!(err.contains("at least 8"));
    }
}
