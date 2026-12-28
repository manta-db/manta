//! Fetching manifests over the system `curl`, and choosing an offer.

use crate::i18n::tr;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::manifest::{self, Manifest, UPDATE_KEYS};
use super::version::{VERSION, newer};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Channel {
    Stable,
    Beta,
}

pub fn repo() -> &'static str {
    option_env!("MANTA_UPDATE_REPO").unwrap_or("manta-db/manta")
}

/// Absolute System32 path on Windows (avoids PATH lookups), bare name elsewhere.
pub fn system_tool(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        PathBuf::from(root)
            .join("System32")
            .join(format!("{name}.exe"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(name)
    }
}

/// Command with null stdin and no console window on Windows.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn curl_args(url: &str, out: Option<&Path>, max_time_secs: u32) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-fsSL".into(),
        "--max-time".into(),
        max_time_secs.to_string().into(),
        "-A".into(),
        format!("Manta/{VERSION}").into(),
    ];
    if let Some(out) = out {
        args.push("-o".into());
        args.push(out.into());
    }
    args.push(url.into());
    args
}

fn host(url: &str) -> &str {
    url.strip_prefix("https://")
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
}

pub fn fetch_text(url: &str) -> Result<Vec<u8>, String> {
    let mut args = curl_args(url, None, 30);
    if url.starts_with("https://api.github.com/") {
        let at = args.len() - 1;
        args.insert(at, "Accept: application/vnd.github+json".into());
        args.insert(at, "-H".into());
    }
    let out = command(system_tool("curl"))
        .args(args)
        .output()
        .map_err(|e| format!("{}: {e}", host(url)))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!(
            "{}: {}",
            host(url),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Highest-version release (pre-release or not) carrying both manifest assets:
/// `(version, manifest_url, sig_url)`.
pub fn pick_beta(releases_json: &[u8]) -> Result<Option<(String, String, String)>, String> {
    let releases: Vec<GhRelease> = serde_json::from_slice(releases_json)
        .map_err(|_| tr("unexpected reply from GitHub").to_string())?;
    let mut best: Option<(String, String, String)> = None;
    for r in releases {
        let url = |name: &str| {
            r.assets
                .iter()
                .find(|a| a.name == name)
                .map(|a| a.browser_download_url.clone())
        };
        let (Some(m), Some(s)) = (url("manifest.json"), url("manifest.json.sig")) else {
            continue;
        };
        let version = r
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&r.tag_name)
            .to_string();
        if best.as_ref().is_none_or(|b| newer(&version, &b.0)) {
            best = Some((version, m, s));
        }
    }
    Ok(best)
}

/// Blocking: fetches, verifies the signature, and returns the manifest only
/// when strictly newer than `running`. Call off the UI thread.
pub fn find_offer(channel: Channel, running: &str) -> Result<Option<Manifest>, String> {
    let (manifest_url, sig_url) = match channel {
        Channel::Stable => {
            let base = format!("https://github.com/{}/releases/latest/download", repo());
            (
                format!("{base}/manifest.json"),
                format!("{base}/manifest.json.sig"),
            )
        }
        Channel::Beta => {
            let json = fetch_text(&format!(
                "https://api.github.com/repos/{}/releases?per_page=10",
                repo()
            ))?;
            match pick_beta(&json)? {
                Some((_, m, s)) => (m, s),
                None => return Ok(None),
            }
        }
    };
    let bytes = fetch_text(&manifest_url)?;
    let sig = fetch_text(&sig_url)?;
    let m = manifest::verify(&bytes, &sig, &UPDATE_KEYS)?;
    Ok(newer(&m.version, running).then_some(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::version::VERSION;
    use std::ffi::OsString;
    use std::path::Path;

    fn release(tag: &str, assets: &[&str]) -> String {
        let a: Vec<String> = assets
            .iter()
            .map(|n| {
                format!(
                    r#"{{"name":"{n}","browser_download_url":"https://github.com/x/y/{tag}/{n}"}}"#
                )
            })
            .collect();
        format!(r#"{{"tag_name":"{tag}","assets":[{}]}}"#, a.join(","))
    }

    #[test]
    fn pick_beta_takes_highest_with_manifest() {
        let json = format!(
            "[{},{},{}]",
            release("v0.2.0-rc.1", &["manifest.json", "manifest.json.sig"]),
            release("v0.2.0-rc.2", &["manifest.json", "manifest.json.sig"]),
            release("v0.3.0-rc.1", &["manifest.json"]),
        );
        let got = pick_beta(json.as_bytes()).unwrap().unwrap();
        assert_eq!(got.0, "0.2.0-rc.2");
        assert_eq!(got.1, "https://github.com/x/y/v0.2.0-rc.2/manifest.json");
        assert_eq!(
            got.2,
            "https://github.com/x/y/v0.2.0-rc.2/manifest.json.sig"
        );
    }

    #[test]
    fn pick_beta_none_when_no_manifest() {
        let json = format!("[{}]", release("v0.2.0-rc.1", &["Manta.zip"]));
        assert_eq!(pick_beta(json.as_bytes()), Ok(None));
    }

    #[test]
    fn pick_beta_rejects_non_array_json() {
        assert_eq!(
            pick_beta(br#"{"message":"API rate limit exceeded"}"#),
            Err("unexpected reply from GitHub".to_string())
        );
    }

    #[test]
    fn curl_args_has_user_agent_and_output() {
        let args = curl_args("https://github.com/a", Some(Path::new("out.bin")), 30);
        let ua = OsString::from(format!("Manta/{VERSION}"));
        let i = args.iter().position(|a| a == "-A").unwrap();
        assert_eq!(args[i + 1], ua);
        let o = args.iter().position(|a| a == "-o").unwrap();
        assert_eq!(args[o + 1], OsString::from("out.bin"));
        assert_eq!(args.last().unwrap(), "https://github.com/a");
    }
}
