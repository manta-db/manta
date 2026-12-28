//! Downloading an asset, staging it beside the install, and swapping it in.

use crate::i18n::{mark, tr};
use crate::trf;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::fetch::{command, curl_args, repo, system_tool};
use super::install::InstallKind;
use super::manifest::{Asset, sha256_hex};

const DAMAGED: &str = mark("the download is damaged (checksum mismatch)");

pub fn updates_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("manta")
        .join("updates")
}

pub fn asset_url(version: &str, asset: &Asset) -> String {
    format!(
        "https://github.com/{}/releases/download/v{version}/{}",
        repo(),
        asset.name
    )
}

/// Blocking: downloads `url` to `dest`, reporting its size in `received`
/// while curl runs, then checks size and SHA-256. Call off the UI thread.
pub fn download(url: &str, asset: &Asset, dest: &Path, received: &AtomicU64) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut child = command(system_tool("curl"))
        .args(curl_args(url, Some(dest), 1800))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    let status = loop {
        if let Ok(meta) = std::fs::metadata(dest) {
            received.store(meta.len(), Ordering::Relaxed);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => {
                let _ = child.kill();
                let _ = std::fs::remove_file(dest);
                return Err(format!("curl: {e}"));
            }
        }
    };
    if !status.success() {
        let mut err = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
        }
        let _ = std::fs::remove_file(dest);
        return Err(trf!("download failed: {reason}", reason = err.trim()));
    }
    let bytes = std::fs::read(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    received.store(bytes.len() as u64, Ordering::Relaxed);
    if bytes.len() as u64 != asset.size || sha256_hex(&bytes) != asset.sha256.to_ascii_lowercase() {
        let _ = std::fs::remove_file(dest);
        return Err(tr(DAMAGED).into());
    }
    Ok(())
}

/// `<root>.<suffix>`; on macOS with `.noindex` appended so Spotlight skips it.
pub fn beside(root: &Path, suffix: &str) -> PathBuf {
    let mut name = root.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    if cfg!(target_os = "macos") {
        name.push(".noindex");
    }
    root.with_file_name(name)
}

pub fn exe_in(root: &Path, kind: &InstallKind) -> PathBuf {
    match kind {
        InstallKind::MacBundle { .. } => root.join("Contents/MacOS/manta-app"),
        InstallKind::AppImage { .. } => root.to_path_buf(),
        _ => root.join(format!("manta-app{}", std::env::consts::EXE_SUFFIX)),
    }
}

/// What `<exe> --version` reports (`0.2.0`).
pub fn version_of(exe: &Path) -> Option<String> {
    let out = command(exe)
        .arg("--version")
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .strip_prefix("manta-app ")
        .map(str::to_owned)
}

pub fn stage_archive(
    archive: &Path,
    root: &Path,
    version: &str,
    kind: &InstallKind,
) -> Result<(), String> {
    stage_archive_with(archive, root, version, kind, &version_of)
}

/// Unpacks into `<root>.new`, checks the executable reports `version`, and
/// only then writes the receipt `<root>.new.json`.
pub(crate) fn stage_archive_with(
    archive: &Path,
    root: &Path,
    version: &str,
    kind: &InstallKind,
    version_of: &dyn Fn(&Path) -> Option<String>,
) -> Result<(), String> {
    let staging = beside(root, "staging");
    let new = beside(root, "new");
    let receipt = beside(root, "new.json");
    remove(&staging);
    remove(&new);
    remove(&receipt);
    let result = unpack(archive, &staging, &new, kind).and_then(|()| {
        if version_of(&exe_in(&new, kind)).as_deref() != Some(version) {
            return Err(trf!("the downloaded update is not v{version}", version = version));
        }
        let json = serde_json::json!({ "version": version }).to_string();
        std::fs::write(&receipt, json).map_err(|e| format!("{}: {e}", receipt.display()))
    });
    remove(&staging);
    if result.is_err() {
        remove(&new);
    }
    result
}

fn unpack(archive: &Path, staging: &Path, new: &Path, kind: &InstallKind) -> Result<(), String> {
    let err = |e: std::io::Error| e.to_string();
    if matches!(kind, InstallKind::AppImage { .. }) {
        std::fs::copy(archive, new).map_err(err)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755)).map_err(err)?;
        }
        return Ok(());
    }
    std::fs::create_dir_all(staging).map_err(err)?;
    let name = archive.to_string_lossy();
    if name.ends_with(".dmg") {
        return unpack_dmg(archive, staging, new);
    }
    if !(name.ends_with(".tar.gz") || name.ends_with(".zip")) {
        return Err(trf!("unsupported update file: {name}", name = name));
    }
    run(command(system_tool("tar"))
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(staging))?;
    let entries: Vec<_> = std::fs::read_dir(staging)
        .map_err(err)?
        .filter_map(Result::ok)
        .collect();
    match entries.as_slice() {
        [top] if top.path().is_dir() => std::fs::rename(top.path(), new).map_err(err),
        _ => Err(tr("unexpected layout in the update archive").into()),
    }
}

#[cfg(target_os = "macos")]
fn unpack_dmg(archive: &Path, staging: &Path, new: &Path) -> Result<(), String> {
    let mount = staging.join("mnt");
    std::fs::create_dir_all(&mount).map_err(|e| e.to_string())?;
    run(command("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount)
        .arg(archive))?;
    let copied = run(command("/usr/bin/ditto")
        .arg(mount.join("Manta.app"))
        .arg(new));
    let detached = run(command("/usr/bin/hdiutil").arg("detach").arg(&mount));
    copied.and(detached)
}

#[cfg(not(target_os = "macos"))]
fn unpack_dmg(_archive: &Path, _staging: &Path, _new: &Path) -> Result<(), String> {
    Err("a .dmg can only be installed on macOS".into())
}

fn run(cmd: &mut std::process::Command) -> Result<(), String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{:?}: {}",
            cmd.get_program(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Removes a file or a folder; missing is fine.
fn remove(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

pub fn staged_version(root: &Path, kind: &InstallKind) -> Option<String> {
    staged_version_with(root, kind, &version_of)
}

/// The verified staged version. A stage without a receipt, or whose
/// executable reports another version, is deleted.
pub(crate) fn staged_version_with(
    root: &Path,
    kind: &InstallKind,
    version_of: &dyn Fn(&Path) -> Option<String>,
) -> Option<String> {
    let new = beside(root, "new");
    let receipt = beside(root, "new.json");
    let version = std::fs::read(&receipt)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["version"].as_str().map(str::to_owned));
    match version {
        Some(v) if version_of(&exe_in(&new, kind)).as_deref() == Some(&v) => Some(v),
        _ => {
            remove(&new);
            remove(&receipt);
            None
        }
    }
}

/// Puts `<root>.new` in place of `root`, keeping the old one as `<root>.old`.
/// If the new one cannot be moved in, the old one is put back.
pub fn swap(root: &Path) -> std::io::Result<()> {
    let new = beside(root, "new");
    let old = beside(root, "old");
    remove(&old);
    std::fs::rename(root, &old)?;
    if let Err(e) = std::fs::rename(&new, root) {
        let _ = std::fs::rename(&old, root);
        return Err(e);
    }
    remove(&beside(root, "new.json"));
    Ok(())
}

pub fn cleanup_after_update(root: &Path) {
    remove(&beside(root, "old"));
    cleanup_downloads();
}

/// Deletes downloaded update files.
pub fn cleanup_downloads() {
    remove(&updates_dir());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::fetch::{command, system_tool};
    use crate::update::manifest::sha256_hex;
    use std::fs;
    use std::sync::atomic::Ordering;

    fn tarball(dir: &Path) -> InstallKind {
        InstallKind::LinuxTarball {
            dir: dir.to_path_buf(),
        }
    }

    /// Reports `version` only for an executable that exists where expected.
    fn reports(version: &'static str) -> impl Fn(&Path) -> Option<String> {
        move |exe: &Path| exe.is_file().then(|| version.to_string())
    }

    fn file_url(path: &Path) -> String {
        let p = path.to_string_lossy().replace('\\', "/");
        format!("file:///{}", p.trim_start_matches('/'))
    }

    #[test]
    fn swap_moves_new_into_place_and_keeps_old() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("manta");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a"), "old").unwrap();
        fs::create_dir(beside(&root, "new")).unwrap();
        fs::write(beside(&root, "new").join("a"), "new").unwrap();
        fs::write(beside(&root, "new.json"), r#"{"version":"0.2.0"}"#).unwrap();

        swap(&root).unwrap();

        assert_eq!(fs::read_to_string(root.join("a")).unwrap(), "new");
        assert_eq!(
            fs::read_to_string(beside(&root, "old").join("a")).unwrap(),
            "old"
        );
        assert!(!beside(&root, "new").exists());
        assert!(!beside(&root, "new.json").exists());
    }

    #[test]
    fn swap_works_on_files() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("Manta.AppImage");
        fs::write(&root, "old").unwrap();
        fs::write(beside(&root, "new"), "new").unwrap();
        fs::write(beside(&root, "old"), "older").unwrap();

        swap(&root).unwrap();

        assert_eq!(fs::read_to_string(&root).unwrap(), "new");
        assert_eq!(fs::read_to_string(beside(&root, "old")).unwrap(), "old");
    }

    #[test]
    fn swap_rolls_back_when_second_rename_fails() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("manta");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a"), "old").unwrap();

        assert!(swap(&root).is_err());

        assert_eq!(fs::read_to_string(root.join("a")).unwrap(), "old");
        assert!(!beside(&root, "old").exists());
    }

    #[test]
    fn stage_without_receipt_is_ignored() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("manta");
        let new = beside(&root, "new");
        fs::create_dir_all(&new).unwrap();
        fs::write(exe_in(&new, &tarball(&root)), "").unwrap();

        assert_eq!(
            staged_version_with(&root, &tarball(&root), &reports("0.2.0")),
            None
        );
        assert!(!new.exists());
    }

    #[test]
    fn stage_with_wrong_version_is_discarded() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("manta");
        let new = beside(&root, "new");
        fs::create_dir_all(&new).unwrap();
        fs::write(exe_in(&new, &tarball(&root)), "").unwrap();
        fs::write(beside(&root, "new.json"), r#"{"version":"0.2.0"}"#).unwrap();

        assert_eq!(
            staged_version_with(&root, &tarball(&root), &reports("0.1.9")),
            None
        );
        assert!(!new.exists());
        assert!(!beside(&root, "new.json").exists());
    }

    #[test]
    fn stage_with_matching_version_is_kept() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("manta");
        let new = beside(&root, "new");
        fs::create_dir_all(&new).unwrap();
        fs::write(exe_in(&new, &tarball(&root)), "").unwrap();
        fs::write(beside(&root, "new.json"), r#"{"version":"0.2.0"}"#).unwrap();

        assert_eq!(
            staged_version_with(&root, &tarball(&root), &reports("0.2.0")),
            Some("0.2.0".to_string())
        );
        assert!(new.exists());
    }

    /// A `.tar.gz` holding `manta-0.2.0-linux-x86_64/manta-app[.exe]`.
    fn make_tarball(t: &Path) -> PathBuf {
        let src = t.join("src");
        let top = src.join("manta-0.2.0-linux-x86_64");
        fs::create_dir_all(&top).unwrap();
        fs::write(
            top.join(format!("manta-app{}", std::env::consts::EXE_SUFFIX)),
            "bin",
        )
        .unwrap();
        let archive = t.join("manta-0.2.0-linux-x86_64.tar.gz");
        let ok = command(system_tool("tar"))
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg("manta-0.2.0-linux-x86_64")
            .status()
            .unwrap()
            .success();
        assert!(ok, "tar could not build the test archive");
        archive
    }

    #[test]
    fn stage_archive_unpacks_top_folder_and_writes_receipt() {
        let t = tempfile::tempdir().unwrap();
        let archive = make_tarball(t.path());
        let root = t.path().join("manta");
        fs::create_dir(&root).unwrap();

        stage_archive_with(&archive, &root, "0.2.0", &tarball(&root), &reports("0.2.0")).unwrap();

        let new = beside(&root, "new");
        assert_eq!(
            fs::read_to_string(exe_in(&new, &tarball(&root))).unwrap(),
            "bin"
        );
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(beside(&root, "new.json")).unwrap()).unwrap();
        assert_eq!(receipt["version"], "0.2.0");
        assert!(!beside(&root, "staging").exists());
    }

    #[test]
    fn stage_archive_rejects_wrong_version() {
        let t = tempfile::tempdir().unwrap();
        let archive = make_tarball(t.path());
        let root = t.path().join("manta");
        fs::create_dir(&root).unwrap();

        let r = stage_archive_with(&archive, &root, "0.2.0", &tarball(&root), &reports("0.1.9"));

        assert!(r.is_err());
        assert!(!beside(&root, "new.json").exists());
        assert!(!beside(&root, "new").exists());
        assert!(!beside(&root, "staging").exists());
    }

    #[test]
    fn stage_appimage_copies_the_file() {
        let t = tempfile::tempdir().unwrap();
        let download = t.path().join("Manta-0.2.0-x86_64.AppImage");
        fs::write(&download, "elf").unwrap();
        let root = t.path().join("Manta.AppImage");
        fs::write(&root, "old").unwrap();
        let kind = InstallKind::AppImage { file: root.clone() };

        stage_archive_with(&download, &root, "0.2.0", &kind, &reports("0.2.0")).unwrap();

        let new = beside(&root, "new");
        assert_eq!(fs::read_to_string(&new).unwrap(), "elf");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&new).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        assert_eq!(
            staged_version_with(&root, &kind, &reports("0.2.0")).as_deref(),
            Some("0.2.0")
        );
    }

    #[test]
    fn beside_adds_noindex_on_macos_only() {
        let root = Path::new("/x").join("Manta.app");
        let want = if cfg!(target_os = "macos") {
            Path::new("/x").join("Manta.app.new.noindex")
        } else {
            Path::new("/x").join("Manta.app.new")
        };
        assert_eq!(beside(&root, "new"), want);
    }

    #[test]
    fn exe_in_per_kind() {
        let root = Path::new("r");
        assert_eq!(
            exe_in(
                root,
                &InstallKind::MacBundle {
                    bundle: root.into()
                }
            ),
            root.join("Contents/MacOS/manta-app")
        );
        assert_eq!(
            exe_in(root, &tarball(root)),
            root.join(format!("manta-app{}", std::env::consts::EXE_SUFFIX))
        );
        assert_eq!(
            exe_in(root, &InstallKind::AppImage { file: root.into() }),
            root
        );
    }

    #[test]
    fn asset_url_points_at_the_release() {
        let asset = Asset {
            name: "manta-0.2.0-linux-x86_64.tar.gz".into(),
            sha256: String::new(),
            size: 0,
        };
        assert_eq!(
            asset_url("0.2.0", &asset),
            format!(
                "https://github.com/{}/releases/download/v0.2.0/manta-0.2.0-linux-x86_64.tar.gz",
                crate::update::fetch::repo()
            )
        );
    }

    #[test]
    fn download_rejects_checksum_mismatch() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src.bin");
        fs::write(&src, b"payload").unwrap();
        let dest = t.path().join("dl").join("out.bin");
        let asset = Asset {
            name: "out.bin".into(),
            sha256: sha256_hex(b"something else"),
            size: 7,
        };
        let received = AtomicU64::new(0);

        let r = download(&file_url(&src), &asset, &dest, &received);

        assert_eq!(
            r,
            Err("the download is damaged (checksum mismatch)".to_string())
        );
        assert!(!dest.exists());
    }

    #[test]
    fn download_accepts_matching_file() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src.bin");
        fs::write(&src, b"payload").unwrap();
        let dest = t.path().join("dl").join("out.bin");
        let asset = Asset {
            name: "out.bin".into(),
            sha256: sha256_hex(b"payload"),
            size: 7,
        };
        let received = AtomicU64::new(0);

        download(&file_url(&src), &asset, &dest, &received).unwrap();

        assert_eq!(fs::read(&dest).unwrap(), b"payload");
        assert_eq!(received.load(Ordering::Relaxed), 7);
    }
}
