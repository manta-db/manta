//! Ed25519-signed update manifest: verify, then parse.

use std::collections::BTreeMap;

use ring::{digest, signature};
use serde::Deserialize;

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Manifest {
    pub version: String,
    pub prerelease: bool,
    pub released: String,
    pub key: String,
    pub assets: BTreeMap<String, Asset>,
}

/// Public keys the manifest may be signed with. `k1` is in use, `k2` is an
/// offline spare.
pub const UPDATE_KEYS: [(&str, [u8; 32]); 2] = [
    ("k1", [0; 32]), // UPDATE_KEY_PLACEHOLDER
    ("k2", [0; 32]), // UPDATE_KEY_PLACEHOLDER
];

/// Check `signature` (raw Ed25519) over the exact `manifest_bytes`, then parse.
pub fn verify(
    manifest_bytes: &[u8],
    signature: &[u8],
    keys: &[(&str, [u8; 32])],
) -> Result<Manifest, String> {
    #[derive(Deserialize)]
    struct KeyOnly {
        key: String,
    }
    let KeyOnly { key } =
        serde_json::from_slice(manifest_bytes).map_err(|e| format!("bad manifest: {e}"))?;
    let (_, public) = keys
        .iter()
        .find(|(id, _)| *id == key)
        .ok_or_else(|| "unknown signing key".to_string())?;
    signature::UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(manifest_bytes, signature)
        .map_err(|_| "bad signature".to_string())?;
    serde_json::from_slice(manifest_bytes).map_err(|e| format!("bad manifest: {e}"))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    digest::digest(&digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &[u8] = include_bytes!("../../tests/fixtures/update/manifest.json");
    const SIG: &[u8] = include_bytes!("../../tests/fixtures/update/manifest.json.sig");
    // Public half of a throwaway test key; the private key is not kept.
    const TEST_KEY: [u8; 32] = [
        0xb3, 0xb5, 0x40, 0x8e, 0x7d, 0x87, 0x78, 0x38, 0x40, 0x61, 0x01, 0x20, 0xae, 0x38, 0x6b,
        0xcb, 0x18, 0x28, 0x23, 0x67, 0xb7, 0xdd, 0x6f, 0x29, 0x84, 0xdf, 0xd7, 0xde, 0xd9, 0xb1,
        0xdb, 0xd9,
    ];

    #[test]
    fn good_signature_parses() {
        let m = verify(MANIFEST, SIG, &[("k1", TEST_KEY)]).unwrap();
        assert_eq!(m.key, "k1");
        assert_eq!(m.assets.len(), 2);
    }
    #[test]
    fn tampered_manifest_is_rejected() {
        let mut b = MANIFEST.to_vec();
        let i = b.len() - 3;
        b[i] ^= 1;
        assert_eq!(
            verify(&b, SIG, &[("k1", TEST_KEY)]).unwrap_err(),
            "bad signature"
        );
    }
    #[test]
    fn wrong_key_is_rejected() {
        assert_eq!(
            verify(MANIFEST, SIG, &[("k1", [7; 32])]).unwrap_err(),
            "bad signature"
        );
    }
    #[test]
    fn unknown_key_id_is_rejected() {
        assert_eq!(
            verify(MANIFEST, SIG, &[("k2", TEST_KEY)]).unwrap_err(),
            "unknown signing key"
        );
    }
    #[test]
    fn sha256_of_abc() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
