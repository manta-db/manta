//! Stable per-device identifier and metadata for license activation leases.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::OnceLock;

use crate::update::fetch::command;
#[cfg(target_os = "windows")]
use crate::update::fetch::system_tool;

/// Hashes a raw machine identifier into a 64-char lowercase hex SHA-256 digest.
pub fn hash_device_id(raw: &str) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(b"manta-device-v1:");
    ctx.update(raw.as_bytes());
    let digest = ctx.finish();
    let mut out = String::with_capacity(64);
    for b in digest.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Returns the cached hashed identifier for this device.
pub fn device_id() -> &'static str {
    static DEVICE_ID: OnceLock<String> = OnceLock::new();
    DEVICE_ID.get_or_init(|| hash_device_id(&raw_device_id()))
}

/// Returns a sanitized human-readable name for this device.
pub fn device_name() -> String {
    sanitize_device_name(raw_device_name().as_deref().unwrap_or(""))
}

/// Returns the normalized operating system tag (`"macos"`, `"windows"`, or `"linux"`).
pub fn device_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

fn raw_device_id() -> String {
    if let Some(id) = os_machine_id() {
        return id;
    }
    match dirs::config_dir().map(|d| d.join("manta").join("device.id")) {
        Some(path) => load_or_create_fallback_id(&path),
        None => uuid::Uuid::new_v4().to_string(),
    }
}

#[cfg(target_os = "windows")]
fn os_machine_id() -> Option<String> {
    let stdout = cmd_stdout(
        system_tool("reg"),
        &[
            "query",
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "/v",
            "MachineGuid",
        ],
    )?;
    parse_reg_machine_guid(&stdout)
}

#[cfg(target_os = "macos")]
fn os_machine_id() -> Option<String> {
    let stdout = cmd_stdout("ioreg", &["-rd1", "-c", "IOPlatformExpertDevice"])?;
    parse_ioreg_uuid(&stdout)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn os_machine_id() -> Option<String> {
    read_trimmed("/etc/machine-id").or_else(|| read_trimmed("/var/lib/dbus/machine-id"))
}

#[cfg(target_os = "windows")]
fn raw_device_name() -> Option<String> {
    non_empty_env("COMPUTERNAME").or_else(|| cmd_stdout(system_tool("hostname"), &[]))
}

#[cfg(target_os = "macos")]
fn raw_device_name() -> Option<String> {
    cmd_stdout("scutil", &["--get", "ComputerName"]).or_else(|| cmd_stdout("hostname", &["-s"]))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn raw_device_name() -> Option<String> {
    read_trimmed("/etc/hostname")
        .or_else(|| non_empty_env("HOSTNAME"))
        .or_else(|| cmd_stdout("hostname", &[]))
}

fn cmd_stdout(program: impl AsRef<OsStr>, args: &[&str]) -> Option<String> {
    let out = command(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(not(target_os = "macos"))]
fn non_empty_env(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|s| !s.trim().is_empty())
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(crate) fn load_or_create_fallback_id(path: &Path) -> String {
    if let Ok(existing) = std::fs::read_to_string(path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, &id);
    id
}

pub(crate) fn sanitize_device_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect();
    let final_name = cleaned.trim();
    if final_name.is_empty() {
        fallback_device_name().to_string()
    } else {
        final_name.to_string()
    }
}

fn fallback_device_name() -> &'static str {
    match device_os() {
        "macos" => "macOS device",
        "windows" => "Windows device",
        _ => "Linux device",
    }
}

#[allow(dead_code)]
pub(crate) fn parse_reg_machine_guid(output: &str) -> Option<String> {
    for line in output.lines() {
        let Some((left, right)) = line.split_once("REG_SZ") else {
            continue;
        };
        if left.trim() == "MachineGuid" {
            let value = right.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

#[allow(dead_code)]
pub(crate) fn parse_ioreg_uuid(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("\"IOPlatformUUID\"") else {
            continue;
        };
        let Some((before_eq, value)) = rest.split_once('=') else {
            continue;
        };
        if !before_eq.trim().is_empty() {
            continue;
        }
        let value = value.trim().trim_matches('"').trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_device_id_matches_sha256_vector() {
        let got = hash_device_id("abc");
        assert_eq!(got.len(), 64);
        assert_eq!(
            got,
            "3924a62d36eea78bb54f8eb0943bc962d79f8d37fd5cc4a4017f98409e8e7d50"
        );
    }

    #[test]
    fn fallback_id_creates_uuid_v4_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manta").join("device.id");

        let first = load_or_create_fallback_id(&path);
        let parsed = uuid::Uuid::parse_str(&first).expect("valid UUID");
        assert_eq!(parsed.get_version(), Some(uuid::Version::Random));
        assert!(path.exists());

        let second = load_or_create_fallback_id(&path);
        assert_eq!(second, first);
    }

    #[test]
    fn sanitize_device_name_strips_control_chars_clamps_unicode_and_falls_back() {
        assert_eq!(sanitize_device_name("  \x00My\t Mac\x1b\n  "), "My Mac");

        let crabs = "🦀".repeat(80);
        let clamped = sanitize_device_name(&crabs);
        assert_eq!(clamped.chars().count(), 64);
        assert_eq!(clamped, "🦀".repeat(64));

        let with_trailing_space = format!("{}   tail", "a".repeat(62));
        assert_eq!(sanitize_device_name(&with_trailing_space), "a".repeat(62));

        let expected_fallback = match device_os() {
            "macos" => "macOS device",
            "windows" => "Windows device",
            _ => "Linux device",
        };
        assert_eq!(sanitize_device_name(""), expected_fallback);
        assert_eq!(sanitize_device_name("  \n\t\x7f  "), expected_fallback);
    }

    #[test]
    fn parse_reg_machine_guid_extracts_guid_from_reg_output() {
        let sample = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Cryptography\r\n    MachineGuid    REG_SZ    69fbce80-9054-445a-93b4-9d7c2a4c3139\r\n\r\n";
        assert_eq!(
            parse_reg_machine_guid(sample).as_deref(),
            Some("69fbce80-9054-445a-93b4-9d7c2a4c3139")
        );
        assert_eq!(parse_reg_machine_guid("ERROR: The system was unable to find..."), None);
        assert_eq!(parse_reg_machine_guid("    MachineGuid    REG_SZ    \r\n"), None);
    }

    #[test]
    fn parse_ioreg_uuid_extracts_uuid_from_ioreg_output() {
        let sample = r#"
+-o Root  <class IORegistryEntry, id 0x100000100, retain 25>
  +-o J314sAP  <class IOPlatformExpertDevice, id 0x100000110, registered, active, matched, builtin, hierarchy, retain 9>
    {
      "IOPlatformSerialNumber" = "C02XYZ123456"
      "IOPlatformUUID" = "12345678-1234-1234-1234-123456789ABC"
      "model" = <"MacBookPro18,3">
    }
"#;
        assert_eq!(
            parse_ioreg_uuid(sample).as_deref(),
            Some("12345678-1234-1234-1234-123456789ABC")
        );
        assert_eq!(parse_ioreg_uuid(r#""IOPlatformUUIDExtra" = "bad""#), None);
        assert_eq!(parse_ioreg_uuid(r#""IOPlatformUUID" = """#), None);
        assert_eq!(parse_ioreg_uuid("no uuid here"), None);
    }

    #[test]
    fn device_os_returns_known_platform_tag() {
        assert!(["macos", "windows", "linux"].contains(&device_os()));
    }

    #[test]
    fn device_id_is_cached_64_lowercase_hex_chars() {
        let first = device_id();
        let second = device_id();
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }

    #[test]
    fn device_name_is_non_empty_and_sanitized() {
        let name = device_name();
        assert!(!name.is_empty());
        assert!(name.chars().count() <= 64);
        assert!(!name.chars().any(|c| c.is_ascii_control()));
    }
}
