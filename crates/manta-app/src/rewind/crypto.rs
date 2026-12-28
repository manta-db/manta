//! AES-256-GCM encryption and local key management for Data Rewind snapshots.
//!
//! Uses `ring::aead::AES_256_GCM` with a random 96-bit nonce per snapshot. The 256-bit
//! master key lives in the OS keyring (`manta` / `data_rewind_key`), falling back to a
//! `0600` local keyfile under Manta's data directory when the keyring is unavailable.

use crate::i18n::tr;
use crate::trf;
use std::path::Path;

use manta_drivers::store::SecretStore;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};

const KEYRING_KEY_NAME: &str = "data_rewind_key";
const KEY_FILE_NAME: &str = "rewind.key";
const FORMAT_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// 256-bit symmetric key protecting local Data Rewind payloads.
/// Deliberately does not implement `Debug` with raw bytes.
#[derive(Clone)]
pub struct RewindKey([u8; 32]);

impl std::fmt::Debug for RewindKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RewindKey(<redacted>)")
    }
}

impl RewindKey {
    /// Creates a key from raw bytes (used by tests).
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Generates a fresh random 256-bit key.
    pub fn generate() -> Result<Self, String> {
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| "cannot generate random key bytes".to_string())?;
        Ok(Self(bytes))
    }

    /// Loads or initializes the master key from `secret_store`, falling back to
    /// `<data_dir>/rewind.key` (owner-only permissions on Unix) if the keyring fails.
    pub fn load_or_create(
        data_dir: &Path,
        secret_store: Option<&dyn SecretStore>,
    ) -> Result<Self, String> {
        if let Some(store) = secret_store {
            match store.get(KEYRING_KEY_NAME) {
                Ok(Some(hex)) => {
                    if let Some(bytes) = decode_hex_32(hex.trim()) {
                        return Ok(Self(bytes));
                    }
                }
                Ok(None) => {
                    let key = Self::generate()?;
                    if store.set(KEYRING_KEY_NAME, &encode_hex(&key.0)).is_ok() {
                        return Ok(key);
                    }
                }
                Err(_) => {}
            }
        }

        let key_path = data_dir.join(KEY_FILE_NAME);
        if let Ok(raw) = std::fs::read_to_string(&key_path)
            && let Some(bytes) = decode_hex_32(raw.trim())
        {
            return Ok(Self(bytes));
        }

        let key = Self::generate()?;
        if let Some(parent) = key_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create key dir: {e}"))?;
        }
        write_private_file(&key_path, encode_hex(&key.0).as_bytes())
            .map_err(|e| format!("write rewind key file: {e}"))?;
        Ok(key)
    }

    /// Encrypts `plaintext` with AES-256-GCM and a fresh random nonce.
    /// Format: `[version: 1][nonce: 12][ciphertext + 16-byte tag]`.
    pub fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let unbound = UnboundKey::new(&AES_256_GCM, &self.0)
            .map_err(|_| "invalid AES-256-GCM key".to_string())?;
        let key = LessSafeKey::new(unbound);
        let mut nonce_bytes = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| "cannot generate AES-GCM nonce".to_string())?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        let mut in_out = plaintext.to_vec();
        key.seal_in_place_append_tag(nonce, Aad::empty(), &mut in_out)
            .map_err(|_| "AES-256-GCM seal failed".to_string())?;

        let mut out = Vec::with_capacity(1 + NONCE_LEN + in_out.len());
        out.push(FORMAT_VERSION);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&in_out);
        Ok(out)
    }

    /// Verifies and decrypts a blob produced by [`Self::seal`].
    pub fn open(&self, blob: &[u8]) -> Result<Vec<u8>, String> {
        if blob.len() < 1 + NONCE_LEN + TAG_LEN {
            return Err(tr("rewind snapshot payload is truncated").into());
        }
        if blob[0] != FORMAT_VERSION {
            return Err(trf!("unsupported rewind payload version {version}", version = blob[0]));
        }
        let nonce_bytes: [u8; NONCE_LEN] = blob[1..1 + NONCE_LEN]
            .try_into()
            .map_err(|_| "invalid nonce length".to_string())?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        let unbound = UnboundKey::new(&AES_256_GCM, &self.0)
            .map_err(|_| "invalid AES-256-GCM key".to_string())?;
        let key = LessSafeKey::new(unbound);

        let mut buf = blob[1 + NONCE_LEN..].to_vec();
        let plain = key
            .open_in_place(nonce, Aad::empty(), &mut buf)
            .map_err(|_| tr("rewind snapshot decryption failed (key mismatch or tampered)").to_string())?;
        Ok(plain.to_vec())
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_drivers::store::InMemorySecretStore;

    #[test]
    fn seal_open_roundtrip_and_tamper_rejection() {
        let key = RewindKey::from_bytes([0x42; 32]);
        let msg = b"sensitive row snapshot";
        let blob = key.seal(msg).unwrap();
        assert_ne!(&blob, msg);
        assert_eq!(key.open(&blob).unwrap(), msg);

        // Flipping any ciphertext bit fails authentication.
        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(key.open(&tampered).is_err());

        // Wrong key fails authentication.
        let other = RewindKey::from_bytes([0x99; 32]);
        assert!(other.open(&blob).is_err());
    }

    #[test]
    fn load_or_create_persists_in_keyring_and_falls_back_to_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = InMemorySecretStore::default();
        let k1 = RewindKey::load_or_create(dir.path(), Some(&store)).unwrap();
        let k2 = RewindKey::load_or_create(dir.path(), Some(&store)).unwrap();
        let blob = k1.seal(b"hello").unwrap();
        assert_eq!(k2.open(&blob).unwrap(), b"hello");

        let dir2 = tempfile::tempdir().unwrap();
        let f1 = RewindKey::load_or_create(dir2.path(), None).unwrap();
        let f2 = RewindKey::load_or_create(dir2.path(), None).unwrap();
        let blob2 = f1.seal(b"fallback").unwrap();
        assert_eq!(f2.open(&blob2).unwrap(), b"fallback");
        assert!(dir2.path().join(KEY_FILE_NAME).exists());
    }
}
