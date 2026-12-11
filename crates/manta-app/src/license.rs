//! Offline Pro license keys: Ed25519-signed payloads, checked against an embedded public key.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::NaiveDate;
use gpui_kit::{App, Global};
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

/// Date this build was cut; a key covers every release up to its `updates_until`.
pub const RELEASE_DATE: &str = "2026-12-11";
pub const PUBLIC_KEY: Option<[u8; 32]> = Some([0x5c, 0x1b, 0x8f, 0x44, 0x7f, 0x73, 0x14, 0x1c, 0xfc, 0x4b, 0x07, 0x0f, 0x7b, 0x0f, 0x2c, 0xb3, 0x78, 0x87, 0x6c, 0x25, 0x12, 0x9a, 0x71, 0xee, 0x9b, 0xdd, 0x11, 0x58, 0x20, 0x62, 0xac, 0x9c]);
pub const BUY_URL: &str = "https://buy.polar.sh/polar_cl_C3SW4C9S5MJUEGVuCVdsfA6rrZeGHozoz9IPV0luKCv";
pub const RENEW_URL: &str = "https://buy.polar.sh/polar_cl_nJW2XfNb3jKBK0sMnpQaHYjUdI26SLoMF6MKN0ugmKc";

const PREFIX: &str = "MANTA1-";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LicensePayload {
    pub v: u32,
    pub id: String,
    pub email: String,
    pub issued: String,
    pub updates_until: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct License {
    pub id: String,
    pub email: String,
    pub issued: NaiveDate,
    pub updates_until: NaiveDate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LicenseError {
    Format,
    Signature,
    Version,
    NoPublicKey,
}

impl fmt::Display for LicenseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Format => "This is not a Manta license key",
            Self::Signature => "This key's signature does not match",
            Self::Version => "This key needs a newer Manta",
            Self::NoPublicKey => "This build cannot check license keys",
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LicenseStatus {
    Free,
    Pro(License),
    Lapsed(License),
    Invalid(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProFeature {
    CompareSync,
    DataRewind,
    EncryptedExport,
    LinkedFolders,
    QueryInsights,
}

impl ProFeature {
    pub fn title(self) -> &'static str {
        match self {
            Self::CompareSync => "Compare & Sync",
            Self::DataRewind => "Data Rewind",
            Self::EncryptedExport => "Encrypted export",
            Self::LinkedFolders => "Linked Connection Folders",
            Self::QueryInsights => "Query Insights",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Self::CompareSync => {
                "Diff schema and rows between two connections, then sync them in foreign-key order."
            }
            Self::DataRewind => {
                "Restore values your saved grid edits overwrote or deleted, up to 7 days back."
            }
            Self::EncryptedExport => {
                "Export connections with passwords and SSH keys, sealed with AES-256-GCM."
            }
            Self::LinkedFolders => {
                "Keep connections in sync from a shared or Git folder, on every machine."
            }
            Self::QueryInsights => {
                "See your slowest, failing and most frequent queries, grouped from local history."
            }
        }
    }
}

/// Returns (pkcs8 private key, raw public key).
pub fn generate_keypair() -> Result<(Vec<u8>, [u8; 32]), String> {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|e| e.to_string())?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|e| e.to_string())?;
    let public: [u8; 32] = pair
        .public_key()
        .as_ref()
        .try_into()
        .map_err(|_| "unexpected public key length".to_string())?;
    Ok((pkcs8.as_ref().to_vec(), public))
}

pub fn issue(pkcs8: &[u8], payload: &LicensePayload) -> Result<String, String> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let sig = pair.sign(&json);
    Ok(format!(
        "{PREFIX}{}.{}",
        URL_SAFE_NO_PAD.encode(&json),
        URL_SAFE_NO_PAD.encode(sig.as_ref())
    ))
}

pub fn verify_with(public_key: &[u8; 32], key: &str) -> Result<License, LicenseError> {
    let key: String = key.split_whitespace().collect();
    let body = key.strip_prefix(PREFIX).ok_or(LicenseError::Format)?;
    let (payload_b64, sig_b64) = body.split_once('.').ok_or(LicenseError::Format)?;
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| LicenseError::Format)?;
    let sig = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| LicenseError::Format)?;
    // Verify before parsing so untrusted JSON never reaches serde.
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&payload_bytes, &sig)
        .map_err(|_| LicenseError::Signature)?;
    let p: LicensePayload =
        serde_json::from_slice(&payload_bytes).map_err(|_| LicenseError::Format)?;
    if p.v != 1 {
        return Err(LicenseError::Version);
    }
    let date = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| LicenseError::Format);
    Ok(License {
        issued: date(&p.issued)?,
        updates_until: date(&p.updates_until)?,
        id: p.id,
        email: p.email,
    })
}

pub fn status_with(
    public_key: Option<&[u8; 32]>,
    key: Option<&str>,
    release: NaiveDate,
) -> LicenseStatus {
    let Some(key) = key else {
        return LicenseStatus::Free;
    };
    let Some(public_key) = public_key else {
        return LicenseStatus::Invalid(LicenseError::NoPublicKey.to_string());
    };
    match verify_with(public_key, key) {
        Ok(l) if release <= l.updates_until => LicenseStatus::Pro(l),
        Ok(l) => LicenseStatus::Lapsed(l),
        Err(e) => LicenseStatus::Invalid(e.to_string()),
    }
}

pub fn release_date() -> NaiveDate {
    NaiveDate::parse_from_str(RELEASE_DATE, "%Y-%m-%d").expect("RELEASE_DATE is a valid date")
}

pub fn status(key: Option<&str>) -> LicenseStatus {
    status_with(PUBLIC_KEY.as_ref(), key, release_date())
}

pub fn license_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("license.key"))
}

pub fn load_key(path: &Path) -> Option<String> {
    let key = std::fs::read_to_string(path).ok()?;
    let key = key.trim();
    (!key.is_empty()).then(|| key.to_string())
}

pub fn save_key(path: &Path, key: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, key)
}

pub fn remove_key(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub struct LicenseState {
    pub key: Option<String>,
    pub status: LicenseStatus,
}

impl Global for LicenseState {}

pub fn init(cx: &mut App) {
    let key = license_path().and_then(|p| load_key(&p));
    let status = status(key.as_deref());
    cx.set_global(LicenseState { key, status });
}

pub fn is_pro(cx: &App) -> bool {
    cx.try_global::<LicenseState>().is_some_and(|s| matches!(s.status, LicenseStatus::Pro(_)))
}

pub fn current(cx: &App) -> LicenseStatus {
    cx.try_global::<LicenseState>()
        .map(|s| s.status.clone())
        .unwrap_or(LicenseStatus::Free)
}

pub fn activate(key: &str, cx: &mut App) -> Result<LicenseStatus, String> {
    let key = key.split_whitespace().collect::<String>();
    let status = status(Some(&key));
    if let LicenseStatus::Invalid(msg) = status {
        return Err(msg);
    }
    let path = license_path().ok_or("No config folder to save the key in")?;
    save_key(&path, &key).map_err(|e| e.to_string())?;
    cx.set_global(LicenseState {
        key: Some(key),
        status: status.clone(),
    });
    cx.refresh_windows();
    Ok(status)
}

pub fn deactivate(cx: &mut App) -> Result<(), String> {
    if let Some(path) = license_path() {
        remove_key(&path).map_err(|e| format!("Could not remove the license key file: {e}"))?;
    }
    cx.set_global(LicenseState {
        key: None,
        status: LicenseStatus::Free,
    });
    cx.refresh_windows();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn payload() -> LicensePayload {
        LicensePayload {
            v: 1,
            id: "ord_1".into(),
            email: "a@b.c".into(),
            issued: "2026-12-11".into(),
            updates_until: "2027-12-11".into(),
        }
    }

    fn lic() -> License {
        License {
            id: "ord_1".into(),
            email: "a@b.c".into(),
            issued: d("2026-12-11"),
            updates_until: d("2027-12-11"),
        }
    }

    fn pair() -> (Vec<u8>, [u8; 32]) {
        generate_keypair().unwrap()
    }

    /// Signs arbitrary JSON the way `issue` does, bypassing payload validation.
    fn raw_key(pkcs8: &[u8], json: &str) -> String {
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8).unwrap();
        let sig = kp.sign(json.as_bytes());
        format!(
            "MANTA1-{}.{}",
            URL_SAFE_NO_PAD.encode(json),
            URL_SAFE_NO_PAD.encode(sig.as_ref())
        )
    }

    #[test]
    fn issued_key_verifies_and_is_pro() {
        let (sk, pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        assert!(key.starts_with("MANTA1-"));
        assert_eq!(
            status_with(Some(&pk), Some(&key), d("2027-12-11")),
            LicenseStatus::Pro(lic())
        );
    }

    #[test]
    fn release_after_updates_until_is_lapsed() {
        let (sk, pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        assert_eq!(
            status_with(Some(&pk), Some(&key), d("2027-12-12")),
            LicenseStatus::Lapsed(lic())
        );
    }

    #[test]
    fn tampered_payload_is_signature_error() {
        let (sk, pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        let mut other = payload();
        other.email = "x@y.z".into();
        let other_key = issue(&sk, &other).unwrap();
        let sig = key.split('.').nth(1).unwrap();
        let payload_part = other_key.split('.').next().unwrap();
        let forged = format!("{payload_part}.{sig}");
        assert_eq!(verify_with(&pk, &forged), Err(LicenseError::Signature));
    }

    #[test]
    fn other_keypair_is_signature_error() {
        let (sk, _) = pair();
        let (_, other_pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        assert_eq!(verify_with(&other_pk, &key), Err(LicenseError::Signature));
    }

    #[test]
    fn bad_prefix_or_base64_is_format_error() {
        let (sk, pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        let v2 = key.replacen("MANTA1-", "MANTA2-", 1);
        assert_eq!(verify_with(&pk, &v2), Err(LicenseError::Format));
        assert_eq!(verify_with(&pk, "MANTA1-!!!.???"), Err(LicenseError::Format));
    }

    #[test]
    fn no_key_is_free() {
        let (_, pk) = pair();
        assert_eq!(
            status_with(Some(&pk), None, d("2026-12-11")),
            LicenseStatus::Free
        );
        assert_eq!(status_with(None, None, d("2026-12-11")), LicenseStatus::Free);
    }

    #[test]
    fn no_public_key_is_invalid() {
        let (sk, _) = pair();
        let key = issue(&sk, &payload()).unwrap();
        assert_eq!(
            status_with(None, Some(&key), d("2026-12-11")),
            LicenseStatus::Invalid(LicenseError::NoPublicKey.to_string())
        );
    }

    #[test]
    fn verify_accepts_wrapped_key() {
        let (sk, pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        let mut wrapped = String::from("  \n");
        for chunk in key.as_bytes().chunks(40) {
            wrapped.push_str(std::str::from_utf8(chunk).unwrap());
            wrapped.push('\n');
        }
        wrapped.push_str("  ");
        assert_eq!(verify_with(&pk, &wrapped), Ok(lic()));
    }

    #[test]
    fn status_on_garbage_is_invalid() {
        let (_, pk) = pair();
        assert!(matches!(
            status_with(Some(&pk), Some("hello"), d("2026-12-11")),
            LicenseStatus::Invalid(_)
        ));
    }

    #[test]
    fn rejects_unknown_version_and_missing_field() {
        let (sk, pk) = pair();
        let mut p = payload();
        p.v = 2;
        let key = issue(&sk, &p).unwrap();
        assert_eq!(verify_with(&pk, &key), Err(LicenseError::Version));

        let json = r#"{"v":1,"id":"ord_1","issued":"2026-12-11","updates_until":"2027-12-11"}"#;
        let key = raw_key(&sk, json);
        assert_eq!(verify_with(&pk, &key), Err(LicenseError::Format));
    }

    #[test]
    fn key_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("license.key");
        save_key(&path, "MANTA1-abc.def").unwrap();
        assert_eq!(load_key(&path), Some("MANTA1-abc.def".to_string()));
        remove_key(&path).unwrap();
        assert_eq!(load_key(&path), None);
        remove_key(&path).unwrap(); // already gone is fine
    }

    #[test]
    fn remove_key_reports_real_failures() {
        let dir = tempfile::tempdir().unwrap();
        assert!(remove_key(dir.path()).is_err()); // a directory is not a removable key file
    }

    #[test]
    fn embedded_release_date_parses() {
        let _ = release_date();
    }
}
