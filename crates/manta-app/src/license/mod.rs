//! Pro license keys, signed device activation leases, and local state persistence.

pub mod device;
pub mod http;

use crate::i18n::{mark, tr};
use crate::trf;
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
pub const RELEASE_DATE: &str = "2026-12-29";
pub const PUBLIC_KEY: Option<[u8; 32]> = Some([0x5c, 0x1b, 0x8f, 0x44, 0x7f, 0x73, 0x14, 0x1c, 0xfc, 0x4b, 0x07, 0x0f, 0x7b, 0x0f, 0x2c, 0xb3, 0x78, 0x87, 0x6c, 0x25, 0x12, 0x9a, 0x71, 0xee, 0x9b, 0xdd, 0x11, 0x58, 0x20, 0x62, 0xac, 0x9c]);
pub const BUY_URL: &str = "https://buy.polar.sh/polar_cl_C3SW4C9S5MJUEGVuCVdsfA6rrZeGHozoz9IPV0luKCv";
pub const RENEW_URL: &str = "https://buy.polar.sh/polar_cl_nJW2XfNb3jKBK0sMnpQaHYjUdI26SLoMF6MKN0ugmKc";
pub const MANAGE_URL: &str = "https://billing.mantadb.dev/manage";

const PREFIX: &str = "MANTA1-";
const LEASE_PREFIX: &str = "MANTAA1-";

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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ActivationLeasePayload {
    pub v: u32,
    pub activation_id: String,
    pub email: String,
    pub device_id: String,
    pub updates_until: String,
    pub max_devices: u32,
    pub active_devices: u32,
    pub checked_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveLicense {
    pub activation_id: String,
    pub email: String,
    pub device_id: String,
    pub updates_until: NaiveDate,
    pub max_devices: u32,
    pub active_devices: u32,
    pub checked_at: i64,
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
            Self::Format => tr("This is not a Manta license key"),
            Self::Signature => tr("This key's signature does not match"),
            Self::Version => tr("This key needs a newer Manta"),
            Self::NoPublicKey => tr("This build cannot check license keys"),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LicenseStatus {
    Free,
    Pro(ActiveLicense),
    Lapsed(ActiveLicense),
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
    /// English: show it with `tr`. The names of the products stay English.
    pub fn title(self) -> &'static str {
        match self {
            Self::CompareSync => "Compare & Sync",
            Self::DataRewind => "Data Rewind",
            Self::EncryptedExport => mark("Encrypted export"),
            Self::LinkedFolders => mark("Linked Connection Folders"),
            Self::QueryInsights => "Query Insights",
        }
    }

    /// English: show it with `tr`.
    pub fn blurb(self) -> &'static str {
        match self {
            Self::CompareSync => {
                mark("Diff schema and rows between two connections, then sync them in foreign-key order.")
            }
            Self::DataRewind => {
                mark("Restore values your saved grid edits overwrote or deleted, up to 7 days back.")
            }
            Self::EncryptedExport => {
                mark("Export connections with passwords and SSH keys, sealed with AES-256-GCM.")
            }
            Self::LinkedFolders => {
                mark("Keep connections in sync from a shared or Git folder, on every machine.")
            }
            Self::QueryInsights => {
                mark("See your slowest, failing and most frequent queries, grouped from local history.")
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

fn sign_token<T: Serialize>(prefix: &str, pkcs8: &[u8], payload: &T) -> Result<String, String> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let sig = pair.sign(&json);
    Ok(format!(
        "{prefix}{}.{}",
        URL_SAFE_NO_PAD.encode(&json),
        URL_SAFE_NO_PAD.encode(sig.as_ref())
    ))
}

fn decode_and_verify<T: for<'de> Deserialize<'de>>(
    prefix: &str,
    public_key: &[u8; 32],
    token: &str,
) -> Result<T, LicenseError> {
    let compact: String = token.split_whitespace().collect();
    let body = compact.strip_prefix(prefix).ok_or(LicenseError::Format)?;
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
    serde_json::from_slice(&payload_bytes).map_err(|_| LicenseError::Format)
}

fn parse_date(s: &str) -> Result<NaiveDate, LicenseError> {
    if s.len() != 10 || !s.is_ascii() {
        return Err(LicenseError::Format);
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| LicenseError::Format)
}

pub fn issue(pkcs8: &[u8], payload: &LicensePayload) -> Result<String, String> {
    sign_token(PREFIX, pkcs8, payload)
}

pub fn verify_with(public_key: &[u8; 32], key: &str) -> Result<License, LicenseError> {
    let p: LicensePayload = decode_and_verify(PREFIX, public_key, key)?;
    if p.v != 1 {
        return Err(LicenseError::Version);
    }
    Ok(License {
        issued: parse_date(&p.issued)?,
        updates_until: parse_date(&p.updates_until)?,
        id: p.id,
        email: p.email,
    })
}

pub fn sign_lease(pkcs8: &[u8], payload: &ActivationLeasePayload) -> Result<String, String> {
    sign_token(LEASE_PREFIX, pkcs8, payload)
}

pub fn verify_lease_with(public_key: &[u8; 32], token: &str) -> Result<ActiveLicense, LicenseError> {
    let p: ActivationLeasePayload = decode_and_verify(LEASE_PREFIX, public_key, token)?;
    if p.v != 1 {
        return Err(LicenseError::Version);
    }
    if p.activation_id.trim().is_empty()
        || p.email.trim().is_empty()
        || p.device_id.trim().is_empty()
        || p.max_devices < 1
    {
        return Err(LicenseError::Format);
    }
    Ok(ActiveLicense {
        activation_id: p.activation_id,
        email: p.email,
        device_id: p.device_id,
        updates_until: parse_date(&p.updates_until)?,
        max_devices: p.max_devices,
        active_devices: p.active_devices,
        checked_at: p.checked_at,
    })
}

fn lease_status(lease: ActiveLicense, release: NaiveDate) -> LicenseStatus {
    if release <= lease.updates_until {
        LicenseStatus::Pro(lease)
    } else {
        LicenseStatus::Lapsed(lease)
    }
}

pub(crate) const DEVICE_REMOVED: &str = mark("This device was removed from your license.");
pub(crate) const KEY_REVOKED: &str = mark("This license key has been revoked.");

/// A saved notice in the language of the app. The file keeps the English text, and other words of
/// the server stay as they are.
fn notice_text(notice: &str) -> String {
    [DEVICE_REMOVED, KEY_REVOKED]
        .into_iter()
        .find(|text| *text == notice)
        .map_or_else(|| notice.to_string(), |text| tr(text).to_string())
}

pub fn status_from_local(
    public_key: Option<&[u8; 32]>,
    key: Option<&str>,
    lease: Option<&str>,
    notice: Option<&str>,
    current_device_id: &str,
    release: NaiveDate,
) -> LicenseStatus {
    let Some(lease_token) = lease else {
        return match (key, notice) {
            (Some(_), _) => LicenseStatus::Invalid(
                tr("Please re-activate your license key on this device.").to_string(),
            ),
            (None, Some(msg)) => LicenseStatus::Invalid(notice_text(msg)),
            (None, None) => LicenseStatus::Free,
        };
    };
    let Some(public_key) = public_key else {
        return LicenseStatus::Invalid(LicenseError::NoPublicKey.to_string());
    };
    match verify_lease_with(public_key, lease_token) {
        Ok(lease) if lease.device_id != current_device_id => LicenseStatus::Invalid(
            tr("This license file belongs to another device. Please activate this device.")
                .to_string(),
        ),
        Ok(lease) => lease_status(lease, release),
        Err(e) => LicenseStatus::Invalid(e.to_string()),
    }
}

pub fn release_date() -> NaiveDate {
    NaiveDate::parse_from_str(RELEASE_DATE, "%Y-%m-%d").expect("RELEASE_DATE is a valid date")
}

fn config_file(name: &str) -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join(name))
}

pub fn license_path() -> Option<PathBuf> {
    config_file("license.key")
}

pub fn activation_path() -> Option<PathBuf> {
    config_file("activation.token")
}

pub fn notice_path() -> Option<PathBuf> {
    config_file("license.notice")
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

pub fn load_notice(path: &Path) -> Option<String> {
    load_key(path)
}

pub fn save_notice(path: &Path, msg: &str) -> io::Result<()> {
    save_key(path, msg)
}

pub fn remove_notice(path: &Path) -> io::Result<()> {
    remove_key(path)
}

pub struct LicenseState {
    pub key: Option<String>,
    pub lease_token: Option<String>,
    pub status: LicenseStatus,
}

impl Global for LicenseState {}

pub fn init(cx: &mut App) {
    let key = license_path().and_then(|p| load_key(&p));
    let lease_token = activation_path().and_then(|p| load_key(&p));
    let notice = notice_path().and_then(|p| load_notice(&p));
    let current_device_id = if lease_token.is_some() && PUBLIC_KEY.is_some() {
        device::device_id()
    } else {
        ""
    };
    let status = status_from_local(
        PUBLIC_KEY.as_ref(),
        key.as_deref(),
        lease_token.as_deref(),
        notice.as_deref(),
        current_device_id,
        release_date(),
    );
    cx.set_global(LicenseState {
        key,
        lease_token,
        status,
    });
}

pub fn is_pro(cx: &App) -> bool {
    cx.try_global::<LicenseState>()
        .is_some_and(|s| matches!(s.status, LicenseStatus::Pro(_)))
}

pub fn current(cx: &App) -> LicenseStatus {
    cx.try_global::<LicenseState>()
        .map(|s| s.status.clone())
        .unwrap_or(LicenseStatus::Free)
}

pub fn current_key(cx: &App) -> Option<String> {
    cx.try_global::<LicenseState>()
        .and_then(|s| s.key.clone())
}

const REVALIDATE_INTERVAL_SECS: i64 = 86_400;

pub fn should_revalidate(status: &LicenseStatus, now_unix_sec: i64) -> bool {
    match status {
        LicenseStatus::Lapsed(_) => true,
        LicenseStatus::Pro(l) => {
            now_unix_sec.saturating_sub(l.checked_at) >= REVALIDATE_INTERVAL_SECS
        }
        LicenseStatus::Free | LicenseStatus::Invalid(_) => false,
    }
}

pub fn manage_url_with_email(base: &str, email: &str) -> String {
    let base = base.trim();
    let base = if base.is_empty() { MANAGE_URL } else { base };
    let email = email.trim();
    if email.is_empty() {
        return base.to_string();
    }
    if base.split_once('?').is_some_and(|(_, q)| {
        q.split('&')
            .any(|param| param == "email" || param.starts_with("email="))
    }) {
        return base.to_string();
    }
    let encoded = percent_encoding::utf8_percent_encode(email, percent_encoding::NON_ALPHANUMERIC);
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}email={encoded}")
}

pub fn manage_url_for(email: Option<&str>) -> String {
    manage_url_with_email(MANAGE_URL, email.unwrap_or(""))
}

pub fn apply_activated(
    key: &str,
    lease_token: &str,
    lease: ActiveLicense,
    cx: &mut App,
) -> Result<LicenseStatus, String> {
    if lease.device_id != device::device_id() {
        return Err(
            tr("This license file belongs to another device. Please activate this device.").to_string(),
        );
    }
    let key_path = license_path().ok_or(tr("No config folder to save the key in"))?;
    let act_path = activation_path().ok_or(tr("No config folder to save the activation in"))?;
    save_key(&key_path, key).map_err(|e| e.to_string())?;
    if let Err(e) = save_key(&act_path, lease_token) {
        let _ = remove_key(&key_path);
        return Err(e.to_string());
    }
    if let Some(path) = notice_path()
        && let Err(e) = remove_notice(&path)
    {
        log::warn!("could not remove stale license notice {}: {e}", path.display());
    }
    let status = lease_status(lease, release_date());
    cx.set_global(LicenseState {
        key: Some(key.to_string()),
        lease_token: Some(lease_token.to_string()),
        status: status.clone(),
    });
    cx.refresh_windows();
    Ok(status)
}

pub fn apply_deactivated(cx: &mut App) -> Result<(), String> {
    if let Some(path) = activation_path() {
        remove_key(&path)
            .map_err(|e| trf!("Could not remove the activation token file: {err}", err = e))?;
    }
    if let Some(path) = license_path() {
        remove_key(&path).map_err(|e| trf!("Could not remove the license key file: {err}", err = e))?;
    }
    if let Some(path) = notice_path() {
        remove_notice(&path)
            .map_err(|e| trf!("Could not remove the license notice file: {err}", err = e))?;
    }
    cx.set_global(LicenseState {
        key: None,
        lease_token: None,
        status: LicenseStatus::Free,
    });
    cx.refresh_windows();
    Ok(())
}

pub fn apply_revoked(reason: &str, cx: &mut App) {
    if let Some(path) = activation_path() {
        let _ = remove_key(&path);
    }
    if let Some(path) = license_path() {
        let _ = remove_key(&path);
    }
    if let Some(path) = notice_path() {
        let _ = save_notice(&path, reason);
    }
    cx.set_global(LicenseState {
        key: None,
        lease_token: None,
        status: LicenseStatus::Invalid(notice_text(reason)),
    });
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    const VECTOR_PRIVATE_B64: &str = "MFECAQEwBQYDK2VwBCIEIPMJ0UVFX2CwpPqfBuTk0J4bQwDvpxi+1wbEPeBQGoF3gSEAwrnYrq0Q1n1axDHBpaIMuwUIrAL9uFyiDMe/bjj7p5I=";
    const VECTOR_PUBLIC_HEX: &str = "c2b9d8aead10d67d5ac431c1a5a20cbb0508ac02fdb85ca20cc7bf6e38fba792";
    const VECTOR_KEY: &str = "MANTA1-eyJ2IjoxLCJpZCI6Im9yZF8xIiwiZW1haWwiOiJhQGIuYyIsImlzc3VlZCI6IjIwMjYtMTItMTEiLCJ1cGRhdGVzX3VudGlsIjoiMjAyNy0xMi0xMSJ9.TkGbDMnZONRQ2gVm6kxQ1ilMPyw2lejunYuu4eYSvauSOolgAm5Cim8oXlHdyodiGhIGpMvVIkrytT_OSgCcBA";
    const VECTOR_LEASE: &str = "MANTAA1-eyJ2IjoxLCJhY3RpdmF0aW9uX2lkIjoiYWN0XzEiLCJlbWFpbCI6ImFAYi5jIiwiZGV2aWNlX2lkIjoiZGV2XzEiLCJ1cGRhdGVzX3VudGlsIjoiMjAyNy0xMi0xMSIsIm1heF9kZXZpY2VzIjozLCJhY3RpdmVfZGV2aWNlcyI6MSwiY2hlY2tlZF9hdCI6MTcwMDAwMDAwMH0.LkEvtOOAZbOu1q3o-MSCGj1Ev8ITejHPKqqgV0Gbf0Q1vXMlKp0ekSyF9kTQxMkaf6r_xU9_TKLGq6SjRYnQDQ";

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

    fn lease_payload() -> ActivationLeasePayload {
        ActivationLeasePayload {
            v: 1,
            activation_id: "act_1".into(),
            email: "a@b.c".into(),
            device_id: "dev_1".into(),
            updates_until: "2027-12-11".into(),
            max_devices: 3,
            active_devices: 1,
            checked_at: 1_700_000_000,
        }
    }

    fn active_lic() -> ActiveLicense {
        ActiveLicense {
            activation_id: "act_1".into(),
            email: "a@b.c".into(),
            device_id: "dev_1".into(),
            updates_until: d("2027-12-11"),
            max_devices: 3,
            active_devices: 1,
            checked_at: 1_700_000_000,
        }
    }

    fn pair() -> (Vec<u8>, [u8; 32]) {
        generate_keypair().unwrap()
    }

    fn hex_to_32(hex: &str) -> [u8; 32] {
        assert_eq!(hex.len(), 64);
        let mut out = [0u8; 32];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        out
    }

    /// Signs arbitrary JSON with the requested token prefix, bypassing payload validation.
    fn raw_token(prefix: &str, pkcs8: &[u8], json: &str) -> String {
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8).unwrap();
        let sig = kp.sign(json.as_bytes());
        format!(
            "{prefix}{}.{}",
            URL_SAFE_NO_PAD.encode(json),
            URL_SAFE_NO_PAD.encode(sig.as_ref())
        )
    }

    #[test]
    fn issued_key_verifies() {
        let (sk, pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        assert!(key.starts_with("MANTA1-"));
        assert_eq!(verify_with(&pk, &key), Ok(lic()));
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
    fn rejects_unknown_version_and_missing_field() {
        let (sk, pk) = pair();
        let mut p = payload();
        p.v = 2;
        let key = issue(&sk, &p).unwrap();
        assert_eq!(verify_with(&pk, &key), Err(LicenseError::Version));

        let json = r#"{"v":1,"id":"ord_1","issued":"2026-12-11","updates_until":"2027-12-11"}"#;
        let key = raw_token("MANTA1-", &sk, json);
        assert_eq!(verify_with(&pk, &key), Err(LicenseError::Format));
    }

    #[test]
    fn lease_round_trip_and_wrapped_whitespace() {
        let (sk, pk) = pair();
        let token = sign_lease(&sk, &lease_payload()).unwrap();
        assert!(token.starts_with("MANTAA1-"));
        assert_eq!(verify_lease_with(&pk, &token), Ok(active_lic()));

        let mut wrapped = String::from(" \n");
        for chunk in token.as_bytes().chunks(40) {
            wrapped.push_str(std::str::from_utf8(chunk).unwrap());
            wrapped.push('\n');
        }
        wrapped.push_str("  ");
        assert_eq!(verify_lease_with(&pk, &wrapped), Ok(active_lic()));
    }

    #[test]
    fn lease_rejects_bad_signature_prefix_version_and_fields() {
        let (sk, pk) = pair();
        let (_, other_pk) = pair();
        let token = sign_lease(&sk, &lease_payload()).unwrap();

        let mut other = lease_payload();
        other.email = "evil@x.com".into();
        let other_token = sign_lease(&sk, &other).unwrap();
        let forged = format!(
            "{}.{}",
            other_token.split('.').next().unwrap(),
            token.split('.').nth(1).unwrap()
        );
        assert_eq!(verify_lease_with(&pk, &forged), Err(LicenseError::Signature));
        assert_eq!(verify_lease_with(&other_pk, &token), Err(LicenseError::Signature));

        // Signature must be verified before JSON parsing.
        let non_json = format!(
            "MANTAA1-{}.{}",
            URL_SAFE_NO_PAD.encode(b"not json at all"),
            token.split('.').nth(1).unwrap()
        );
        assert_eq!(verify_lease_with(&pk, &non_json), Err(LicenseError::Signature));

        let wrong_prefix = token.replacen("MANTAA1-", "MANTA1-", 1);
        assert_eq!(verify_lease_with(&pk, &wrong_prefix), Err(LicenseError::Format));
        assert_eq!(verify_lease_with(&pk, "MANTAA1-!!!.???"), Err(LicenseError::Format));

        let mut v2 = lease_payload();
        v2.v = 2;
        assert_eq!(
            verify_lease_with(&pk, &sign_lease(&sk, &v2).unwrap()),
            Err(LicenseError::Version)
        );

        let mut empty_id = lease_payload();
        empty_id.activation_id = "".into();
        assert_eq!(
            verify_lease_with(&pk, &sign_lease(&sk, &empty_id).unwrap()),
            Err(LicenseError::Format)
        );

        let mut empty_email = lease_payload();
        empty_email.email = "   ".into();
        assert_eq!(
            verify_lease_with(&pk, &sign_lease(&sk, &empty_email).unwrap()),
            Err(LicenseError::Format)
        );

        let mut empty_device = lease_payload();
        empty_device.device_id = "".into();
        assert_eq!(
            verify_lease_with(&pk, &sign_lease(&sk, &empty_device).unwrap()),
            Err(LicenseError::Format)
        );

        let mut zero_max = lease_payload();
        zero_max.max_devices = 0;
        assert_eq!(
            verify_lease_with(&pk, &sign_lease(&sk, &zero_max).unwrap()),
            Err(LicenseError::Format)
        );

        let mut bad_date = lease_payload();
        bad_date.updates_until = "not-a-date".into();
        assert_eq!(
            verify_lease_with(&pk, &sign_lease(&sk, &bad_date).unwrap()),
            Err(LicenseError::Format)
        );

        let mut short_date = lease_payload();
        short_date.updates_until = "2027-2-5".into();
        assert_eq!(
            verify_lease_with(&pk, &sign_lease(&sk, &short_date).unwrap()),
            Err(LicenseError::Format)
        );
    }

    #[test]
    fn cross_repo_vector_matches_ts_format() {
        let sk = STANDARD.decode(VECTOR_PRIVATE_B64).unwrap();
        let pk = hex_to_32(VECTOR_PUBLIC_HEX);

        assert_eq!(issue(&sk, &payload()).unwrap(), VECTOR_KEY);

        let lease = sign_lease(&sk, &lease_payload()).unwrap();
        assert_eq!(lease, VECTOR_LEASE);

        let payload_b64 = lease
            .strip_prefix("MANTAA1-")
            .unwrap()
            .split('.')
            .next()
            .unwrap();
        let json = String::from_utf8(URL_SAFE_NO_PAD.decode(payload_b64).unwrap()).unwrap();
        assert_eq!(
            json,
            r#"{"v":1,"activation_id":"act_1","email":"a@b.c","device_id":"dev_1","updates_until":"2027-12-11","max_devices":3,"active_devices":1,"checked_at":1700000000}"#
        );

        assert_eq!(verify_lease_with(&pk, VECTOR_LEASE), Ok(active_lic()));
    }

    #[test]
    fn status_from_local_no_key_no_lease_no_notice_is_free() {
        let (_, pk) = pair();
        assert_eq!(
            status_from_local(Some(&pk), None, None, None, "dev_1", d("2026-12-11")),
            LicenseStatus::Free
        );
        assert_eq!(
            status_from_local(None, None, None, None, "dev_1", d("2026-12-11")),
            LicenseStatus::Free
        );
    }

    #[test]
    fn status_from_local_notice_without_key_or_lease_is_invalid() {
        let (_, pk) = pair();
        assert_eq!(
            status_from_local(
                Some(&pk),
                None,
                None,
                Some("This device was removed from your license."),
                "dev_1",
                d("2026-12-11")
            ),
            LicenseStatus::Invalid("This device was removed from your license.".into())
        );
    }

    #[test]
    fn status_from_local_key_without_lease_asks_to_reactivate() {
        let (sk, pk) = pair();
        let key = issue(&sk, &payload()).unwrap();
        assert_eq!(
            status_from_local(Some(&pk), Some(&key), None, None, "dev_1", d("2026-12-11")),
            LicenseStatus::Invalid("Please re-activate your license key on this device.".into())
        );
    }

    #[test]
    fn status_from_local_lease_with_wrong_device_id_is_rejected() {
        let (sk, pk) = pair();
        let lease = sign_lease(&sk, &lease_payload()).unwrap();
        assert_eq!(
            status_from_local(
                Some(&pk),
                Some("MANTA1-key"),
                Some(&lease),
                None,
                "other_device",
                d("2026-12-11")
            ),
            LicenseStatus::Invalid(
                "This license file belongs to another device. Please activate this device.".into()
            )
        );
    }

    #[test]
    fn status_from_local_valid_lease_is_pro_until_date_then_lapsed() {
        let (sk, pk) = pair();
        let lease = sign_lease(&sk, &lease_payload()).unwrap();
        assert_eq!(
            status_from_local(
                Some(&pk),
                Some("MANTA1-key"),
                Some(&lease),
                None,
                "dev_1",
                d("2027-12-11")
            ),
            LicenseStatus::Pro(active_lic())
        );
        assert_eq!(
            status_from_local(
                Some(&pk),
                Some("MANTA1-key"),
                Some(&lease),
                None,
                "dev_1",
                d("2027-12-12")
            ),
            LicenseStatus::Lapsed(active_lic())
        );
    }

    #[test]
    fn status_from_local_no_public_key_with_lease_is_invalid() {
        let (sk, _) = pair();
        let lease = sign_lease(&sk, &lease_payload()).unwrap();
        assert_eq!(
            status_from_local(None, None, Some(&lease), None, "dev_1", d("2026-12-11")),
            LicenseStatus::Invalid(LicenseError::NoPublicKey.to_string())
        );
    }

    #[test]
    fn status_from_local_garbage_lease_is_invalid() {
        let (_, pk) = pair();
        assert!(matches!(
            status_from_local(Some(&pk), None, Some("hello"), None, "dev_1", d("2026-12-11")),
            LicenseStatus::Invalid(_)
        ));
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
    fn notice_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("license.notice");
        save_notice(&path, "This license key has been revoked.").unwrap();
        assert_eq!(
            load_notice(&path),
            Some("This license key has been revoked.".to_string())
        );
        remove_notice(&path).unwrap();
        assert_eq!(load_notice(&path), None);
        remove_notice(&path).unwrap();
        assert!(remove_notice(dir.path()).is_err());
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

    #[test]
    fn should_revalidate_matches_status_and_24h_ttl() {
        let mut license = active_lic();
        license.checked_at = 1_700_000_000;

        assert!(!should_revalidate(&LicenseStatus::Free, 1_700_100_000));
        assert!(!should_revalidate(
            &LicenseStatus::Invalid("revoked".into()),
            1_700_100_000
        ));
        assert!(!should_revalidate(
            &LicenseStatus::Pro(license.clone()),
            license.checked_at + 3_600
        ));
        assert!(!should_revalidate(
            &LicenseStatus::Pro(license.clone()),
            license.checked_at + 86_399
        ));
        assert!(!should_revalidate(
            &LicenseStatus::Pro(license.clone()),
            i64::MIN
        ));
        assert!(should_revalidate(
            &LicenseStatus::Pro(license.clone()),
            license.checked_at + 86_400
        ));
        assert!(should_revalidate(
            &LicenseStatus::Lapsed(license.clone()),
            license.checked_at + 3_600
        ));
    }

    #[test]
    fn manage_url_for_encodes_email_query_param() {
        assert_eq!(manage_url_for(None), "https://billing.mantadb.dev/manage");
        assert_eq!(
            manage_url_for(Some("")),
            "https://billing.mantadb.dev/manage"
        );
        assert_eq!(
            manage_url_for(Some("   ")),
            "https://billing.mantadb.dev/manage"
        );

        let url = manage_url_for(Some("a+b@x.com"));
        assert!(url.starts_with("https://billing.mantadb.dev/manage?email="));
        assert_eq!(
            url,
            "https://billing.mantadb.dev/manage?email=a%2Bb%40x%2Ecom"
        );
        let parsed = url::Url::parse(&url).unwrap();
        let email = parsed
            .query_pairs()
            .find(|(k, _)| k == "email")
            .map(|(_, v)| v.into_owned());
        assert_eq!(email.as_deref(), Some("a+b@x.com"));

        assert_eq!(
            manage_url_with_email("https://custom.example/m?foo=1", "a@b.c"),
            "https://custom.example/m?foo=1&email=a%40b%2Ec"
        );
        assert_eq!(
            manage_url_with_email("https://custom.example/m?email=keep@b.c", "a@b.c"),
            "https://custom.example/m?email=keep@b.c"
        );
    }
}
