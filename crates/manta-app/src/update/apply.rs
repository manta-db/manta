//! Applying a downloaded update for each install kind, and relaunching
//! once this process has exited.

use crate::i18n::tr;
use crate::trf;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64};

use super::fetch::command;
use super::install::{InstallKind, asset_key, package_command};
use super::manifest::{Asset, Manifest, sha256_hex};
use super::stage::{
    asset_url, download, exe_in, stage_archive_with, staged_version_with, swap, updates_dir,
    version_of,
};

/// Set on the relaunched app (and the installer) to the version it should be.
pub const EXPECTED_ENV: &str = "MANTA_UPDATE_EXPECTED";

/// Set at startup when a relaunch came up as another version than expected:
/// no update checks this session, so a broken update is not retried in a loop.
pub static SKIP_THIS_SESSION: AtomicBool = AtomicBool::new(false);

/// Whether a relaunch expecting `expected` came up as `running` instead.
pub fn skip_after_relaunch(expected: Option<&str>, running: &str) -> bool {
    expected.is_some_and(|v| v != running)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Prepared {
    Swap {
        root: PathBuf,
        relaunch: PathBuf,
        bundle: bool,
    },
    Installer {
        setup: PathBuf,
        dir: PathBuf,
    },
    Manual {
        file: PathBuf,
        command: Option<String>,
    },
}

fn powershell() -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(root) => PathBuf::from(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe"),
        None => PathBuf::from("powershell"),
    }
}

/// A PowerShell single-quoted string literal.
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn ps_wait(pid: u32) -> String {
    format!("Wait-Process -Id {pid} -ErrorAction SilentlyContinue")
}

fn ps_args(script: String) -> Vec<OsString> {
    vec![
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-Command".into(),
        script.into(),
    ]
}

fn relaunch_args_windows(pid: u32, target: &Path) -> Vec<OsString> {
    ps_args(format!(
        "{}; Start-Process {}",
        ps_wait(pid),
        ps_quote(&target.to_string_lossy())
    ))
}

/// `open` does not hand our environment to the app it launches, so a
/// bundle gets the expected version through `open --env`.
fn relaunch_args_unix(
    pid: u32,
    target: &Path,
    macos_bundle: bool,
    expected: &str,
) -> Vec<OsString> {
    let open = if macos_bundle {
        r#"open "$@""#
    } else {
        r#"exec "$1""#
    };
    let mut args: Vec<OsString> = vec![
        "-c".into(),
        format!("while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; {open}").into(),
        pid.to_string().into(),
    ];
    if macos_bundle {
        args.push("--env".into());
        args.push(format!("{EXPECTED_ENV}={expected}").into());
    }
    args.push(target.into());
    args
}

/// The program and arguments that wait for `pid` to exit, then open `target`.
pub fn relaunch_script(
    pid: u32,
    target: &Path,
    macos_bundle: bool,
    expected: &str,
) -> (PathBuf, Vec<OsString>) {
    if cfg!(windows) {
        (powershell(), relaunch_args_windows(pid, target))
    } else {
        (
            PathBuf::from("sh"),
            relaunch_args_unix(pid, target, macos_bundle, expected),
        )
    }
}

/// Spawns a detached waiter with `EXPECTED_ENV` set and null stdio.
fn spawn_detached(program: PathBuf, args: Vec<OsString>, expected: &str) -> std::io::Result<()> {
    let mut cmd = command(program);
    cmd.args(args)
        .env(EXPECTED_ENV, expected)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map(drop)
}

pub fn spawn_relaunch(target: &Path, macos_bundle: bool, expected: &str) -> Result<(), String> {
    let (program, args) = relaunch_script(std::process::id(), target, macos_bundle, expected);
    spawn_detached(program, args, expected).map_err(|e| format!("cannot reopen Manta: {e}"))
}

/// No `/CURRENTUSER` or `/ALLUSERS`: Inno reuses the previous install's mode.
fn installer_args(dir: &Path) -> Vec<String> {
    vec![
        "/VERYSILENT".into(),
        "/SUPPRESSMSGBOXES".into(),
        "/NORESTART".into(),
        "/RELAUNCH=1".into(),
        format!("/DIR=\"{}\"", dir.display()),
    ]
}

/// Waits for `pid` to exit, then runs the setup silently over `dir`; the
/// setup relaunches the app (`/RELAUNCH=1`).
fn installer_script(pid: u32, setup: &Path, dir: &Path) -> String {
    let list: Vec<String> = installer_args(dir)
        .iter()
        .map(|a| ps_quote(a))
        .collect();
    format!(
        "{}; Start-Process {} -ArgumentList {}",
        ps_wait(pid),
        ps_quote(&setup.to_string_lossy()),
        list.join(",")
    )
}

pub fn run_installer_after_exit(setup: &Path, dir: &Path, expected: &str) -> Result<(), String> {
    let script = installer_script(std::process::id(), setup, dir);
    spawn_detached(powershell(), ps_args(script), expected)
        .map_err(|e| trf!("cannot start the installer: {err}", err = e))
}

/// Whether a file can be created in `dir` (the probe file is removed again).
pub(crate) fn folder_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".manta-write-test-{}", std::process::id()));
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    if ok {
        let _ = std::fs::remove_file(&probe);
    }
    ok
}

/// Downloads `asset` to `dest` unless a file with the right size and
/// SHA-256 is already there.
fn fetch_asset(
    version: &str,
    asset: &Asset,
    dest: &Path,
    received: &AtomicU64,
) -> Result<(), String> {
    let ok = std::fs::read(dest).is_ok_and(|b| {
        b.len() as u64 == asset.size && sha256_hex(&b) == asset.sha256.to_ascii_lowercase()
    });
    if ok {
        return Ok(());
    }
    download(&asset_url(version, asset), asset, dest, received)
}

/// Blocking: downloads (and for swap kinds stages) the update for `kind`.
/// Call off the UI thread.
pub fn prepare(kind: &InstallKind, m: &Manifest, received: &AtomicU64) -> Result<Prepared, String> {
    prepare_with(
        kind,
        m,
        received,
        std::env::consts::OS,
        std::env::consts::ARCH,
        &version_of,
    )
}

pub(crate) fn prepare_with(
    kind: &InstallKind,
    m: &Manifest,
    received: &AtomicU64,
    os: &str,
    arch: &str,
    version_of: &dyn Fn(&Path) -> Option<String>,
) -> Result<Prepared, String> {
    let key = asset_key(os, arch, kind).ok_or(tr("this install cannot update itself"))?;
    let asset = m
        .assets
        .get(key)
        .ok_or_else(|| trf!("the release has no {key} download", key = key))?;
    let (root, bundle) = match kind {
        InstallKind::WindowsInstaller { dir } => {
            let setup = updates_dir().join(&asset.name);
            fetch_asset(&m.version, asset, &setup, received)?;
            return Ok(Prepared::Installer {
                setup,
                dir: dir.clone(),
            });
        }
        InstallKind::LinuxPackage { manager } => {
            let file = dirs::download_dir()
                .or_else(dirs::home_dir)
                .unwrap_or_else(std::env::temp_dir)
                .join(&asset.name);
            fetch_asset(&m.version, asset, &file, received)?;
            let command = manager.map(|mgr| package_command(mgr, &file));
            return Ok(Prepared::Manual { file, command });
        }
        InstallKind::WindowsPortable { dir } | InstallKind::LinuxTarball { dir } => (dir, false),
        InstallKind::MacBundle { bundle }
            if !bundle.parent().is_some_and(folder_writable) =>
        {
            // The new bundle cannot go beside this one: the user installs the dmg.
            let file = updates_dir().join(&asset.name);
            fetch_asset(&m.version, asset, &file, received)?;
            return Ok(Prepared::Manual {
                file,
                command: None,
            });
        }
        InstallKind::MacBundle { bundle } => (bundle, true),
        InstallKind::AppImage { file } => (file, false),
        InstallKind::Source => return Err(tr("this install cannot update itself").into()),
    };
    if staged_version_with(root, kind, version_of).as_deref() != Some(&m.version) {
        let archive = updates_dir().join(&asset.name);
        fetch_asset(&m.version, asset, &archive, received)?;
        stage_archive_with(&archive, root, &m.version, kind, version_of)?;
    }
    let relaunch = if bundle {
        root.clone()
    } else {
        exe_in(root, kind)
    };
    Ok(Prepared::Swap {
        root: root.clone(),
        relaunch,
        bundle,
    })
}

/// Applies the update now; the caller quits the app right after `Ok`.
/// A swap that fails (files in use) returns `Err("in use")`; a relaunch
/// that fails after a good swap is only logged.
pub fn install_now(p: &Prepared, version: &str) -> Result<(), String> {
    match p {
        Prepared::Swap {
            root,
            relaunch,
            bundle,
        } => {
            swap(root).map_err(|_| "in use".to_string())?;
            // The update is in place; if Manta cannot reopen, the user does.
            if let Err(e) = spawn_relaunch(relaunch, *bundle, version) {
                log::warn!("update: {e}");
            }
            Ok(())
        }
        Prepared::Installer { setup, dir } => run_installer_after_exit(setup, dir, version),
        Prepared::Manual { .. } => Err(tr("this update is installed from a terminal").into()),
    }
}

/// Swaps the staged update in as the app quits, without relaunching.
pub fn install_on_quit(p: &Prepared) {
    if let Prepared::Swap { root, .. } = p
        && let Err(e) = swap(root)
    {
        log::warn!("update: cannot install on quit: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::manifest::{Asset, Manifest};
    use crate::update::stage::{beside, exe_in};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn expected_env_mismatch_skips() {
        assert!(!skip_after_relaunch(None, "0.2.0"));
        assert!(!skip_after_relaunch(Some("0.2.0"), "0.2.0"));
        assert!(skip_after_relaunch(Some("0.2.1"), "0.2.0"));
    }

    #[test]
    fn relaunch_script_waits_for_pid() {
        let target = Path::new("/opt/manta/manta-app");

        let win = relaunch_args_windows(4242, target);
        let script = win.last().unwrap().to_string_lossy().into_owned();
        let wait = script.find("Wait-Process -Id 4242").unwrap();
        let start = script.find("Start-Process").unwrap();
        assert!(wait < start);
        assert_eq!(&win[..3], ["-NoProfile", "-NonInteractive", "-Command"]);

        let unix = relaunch_args_unix(4242, target, false, "0.2.0");
        assert_eq!(unix[0], "-c");
        assert!(unix[1].to_string_lossy().contains("kill -0 \"$0\""));
        assert!(unix[1].to_string_lossy().contains("exec \"$1\""));
        assert_eq!(unix[2], "4242");
        assert_eq!(unix[3], OsString::from(target));

        assert_eq!(unix.len(), 4);

        let app = Path::new("/Applications/Manta.app");
        let bundle = relaunch_args_unix(4242, app, true, "0.2.0");
        assert!(bundle[1].to_string_lossy().contains("open \"$@\""));
        assert_eq!(bundle[2], "4242");
        assert_eq!(
            &bundle[3..],
            [
                OsString::from("--env"),
                OsString::from("MANTA_UPDATE_EXPECTED=0.2.0"),
                OsString::from(app),
            ]
        );
    }

    #[test]
    fn relaunch_script_quotes_single_quotes_for_powershell() {
        let args = relaunch_args_windows(1, Path::new(r"C:\Users\o'neil\manta-app.exe"));
        assert!(
            args.last()
                .unwrap()
                .to_string_lossy()
                .ends_with(r"Start-Process 'C:\Users\o''neil\manta-app.exe'")
        );
    }

    #[test]
    fn installer_args_keep_previous_privileges() {
        let dir = Path::new(r"C:\Users\u\AppData\Local\Programs\Manta");
        let args = installer_args(dir);
        assert!(args.iter().any(|a| a == "/RELAUNCH=1"));
        assert!(args.iter().any(|a| a.contains(&*dir.to_string_lossy())));
        assert!(!args.iter().any(|a| a == "/ALLUSERS"));
        assert!(!args.iter().any(|a| a == "/CURRENTUSER"));
    }

    #[test]
    fn installer_script_waits_then_runs_setup() {
        let script = installer_script(
            4242,
            Path::new(
                r"C:\Users\u\AppData\Local\manta\updates\manta-0.2.0-windows-x86_64-setup.exe",
            ),
            Path::new(r"C:\Program Files\Manta"),
        );
        assert_eq!(
            script,
            "Wait-Process -Id 4242 -ErrorAction SilentlyContinue; \
             Start-Process 'C:\\Users\\u\\AppData\\Local\\manta\\updates\\manta-0.2.0-windows-x86_64-setup.exe' \
             -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/RELAUNCH=1',\
             '/DIR=\"C:\\Program Files\\Manta\"'"
        );
    }

    #[test]
    fn folder_writable_probe() {
        let t = tempfile::tempdir().unwrap();
        assert!(folder_writable(t.path()));
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 0);
        assert!(!folder_writable(&t.path().join("missing")));
    }

    #[test]
    fn prepare_reuses_existing_stage() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("manta");
        fs::create_dir(&root).unwrap();
        let kind = InstallKind::LinuxTarball { dir: root.clone() };
        let new = beside(&root, "new");
        fs::create_dir(&new).unwrap();
        fs::write(exe_in(&new, &kind), "").unwrap();
        fs::write(beside(&root, "new.json"), r#"{"version":"0.2.0"}"#).unwrap();
        let m = Manifest {
            version: "0.2.0".into(),
            prerelease: false,
            released: String::new(),
            key: "k1".into(),
            assets: BTreeMap::from([(
                "linux-x86_64-tar".to_string(),
                Asset {
                    name: "manta-test-not-downloaded.tar.gz".into(),
                    sha256: String::new(),
                    size: 1,
                },
            )]),
        };
        let received = AtomicU64::new(0);
        let reports = |exe: &Path| exe.is_file().then(|| "0.2.0".to_string());

        let p = prepare_with(&kind, &m, &received, "linux", "x86_64", &reports).unwrap();

        assert_eq!(
            p,
            Prepared::Swap {
                root: root.clone(),
                relaunch: exe_in(&root, &kind),
                bundle: false,
            }
        );
        assert_eq!(received.load(Ordering::Relaxed), 0);
        assert!(new.exists());
    }

    #[test]
    fn prepare_rejects_kind_without_asset() {
        let m = Manifest {
            version: "0.2.0".into(),
            prerelease: false,
            released: String::new(),
            key: "k1".into(),
            assets: BTreeMap::new(),
        };
        let received = AtomicU64::new(0);
        let none = |_: &Path| None;
        assert!(
            prepare_with(
                &InstallKind::Source,
                &m,
                &received,
                "linux",
                "x86_64",
                &none
            )
            .is_err()
        );
        let tar = InstallKind::LinuxTarball { dir: "/x".into() };
        assert!(prepare_with(&tar, &m, &received, "linux", "x86_64", &none).is_err());
    }
}
