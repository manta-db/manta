//! How this copy of Manta was installed, and which release asset updates it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq)]
pub enum InstallKind {
    WindowsInstaller { dir: PathBuf },
    WindowsPortable { dir: PathBuf },
    MacBundle { bundle: PathBuf },
    LinuxTarball { dir: PathBuf },
    AppImage { file: PathBuf },
    LinuxPackage { manager: Option<PackageManager> },
    Source,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PackageManager {
    Apt,
    Dnf,
    Zypper,
    Pacman,
}

pub struct Probe {
    pub exe: PathBuf,
    pub appimage: Option<PathBuf>,
    pub xdg_data_home: PathBuf,
    /// `unins000.exe` sits beside the exe (Inno Setup always writes it).
    pub has_uninstaller: bool,
}

/// Drop the `\\?\` prefix `canonicalize` adds on Windows so paths compare.
fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p.to_path_buf(),
    }
}

pub fn classify(p: &Probe, os: &str) -> InstallKind {
    // Stored paths go to Inno `/DIR=` and `Start-Process`, which reject `\\?\`.
    let exe = strip_verbatim(&p.exe);
    if exe.components().any(|c| c.as_os_str() == "target") {
        return InstallKind::Source;
    }
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    match os {
        "windows" => {
            if p.has_uninstaller {
                InstallKind::WindowsInstaller { dir }
            } else {
                InstallKind::WindowsPortable { dir }
            }
        }
        "macos" => {
            // X.app/Contents/MacOS/manta-app
            let bundle = dir
                .parent()
                .filter(|_| dir.file_name().is_some_and(|n| n == "MacOS"))
                .filter(|c| c.file_name().is_some_and(|n| n == "Contents"))
                .and_then(Path::parent)
                .filter(|b| b.extension().is_some_and(|e| e == "app"));
            match bundle {
                Some(b) => InstallKind::MacBundle {
                    bundle: b.to_path_buf(),
                },
                None => InstallKind::Source,
            }
        }
        "linux" => {
            if let Some(file) = &p.appimage {
                InstallKind::AppImage { file: file.clone() }
            } else if exe.starts_with(p.xdg_data_home.join("manta")) {
                InstallKind::LinuxTarball { dir }
            } else if exe == Path::new("/usr/bin/manta-app") {
                InstallKind::LinuxPackage { manager: None }
            } else {
                InstallKind::Source
            }
        }
        _ => InstallKind::Source,
    }
}

pub fn detect() -> InstallKind {
    let Ok(raw) = std::env::current_exe() else {
        return InstallKind::Source;
    };
    let exe = raw.canonicalize().unwrap_or(raw);
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
        .unwrap_or_default();
    let xdg_data_home = xdg_data_home.canonicalize().unwrap_or(xdg_data_home);
    let probe = Probe {
        appimage: std::env::var_os("APPIMAGE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        xdg_data_home,
        has_uninstaller: exe
            .parent()
            .is_some_and(|d| d.join("unins000.exe").exists()),
        exe,
    };
    let mut kind = classify(&probe, std::env::consts::OS);
    if let InstallKind::LinuxPackage { manager } = &mut kind {
        *manager = detect_manager(&probe.exe);
    }
    kind
}

fn owns(cmd: &str, args: &[&str], exe: &Path) -> bool {
    Command::new(cmd)
        .args(args)
        .arg(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn detect_manager(exe: &Path) -> Option<PackageManager> {
    if owns("dpkg", &["-S"], exe) {
        Some(PackageManager::Apt)
    } else if owns("rpm", &["-qf"], exe) {
        let suse = std::fs::read_to_string("/etc/os-release")
            .is_ok_and(|s| s.to_lowercase().contains("opensuse"));
        Some(if suse {
            PackageManager::Zypper
        } else {
            PackageManager::Dnf
        })
    } else if owns("pacman", &["-Qo"], exe) {
        Some(PackageManager::Pacman)
    } else {
        None
    }
}

pub fn asset_key(os: &str, arch: &str, kind: &InstallKind) -> Option<&'static str> {
    use InstallKind::*;
    Some(match (os, kind) {
        ("windows", WindowsInstaller { .. }) => "windows-x86_64-setup",
        ("windows", WindowsPortable { .. }) => "windows-x86_64-portable",
        ("macos", MacBundle { .. }) if arch == "aarch64" => "macos-arm64",
        ("macos", MacBundle { .. }) => "macos-x86_64",
        // Linux ships x86_64 and aarch64 only; any other CPU gets no update, never a wrong binary.
        ("linux", LinuxTarball { .. }) if arch == "x86_64" => "linux-x86_64-tar",
        ("linux", LinuxTarball { .. }) if arch == "aarch64" => "linux-aarch64-tar",
        ("linux", AppImage { .. }) if arch == "x86_64" => "linux-x86_64-appimage",
        ("linux", AppImage { .. }) if arch == "aarch64" => "linux-aarch64-appimage",
        ("linux", LinuxPackage { manager: Some(m) }) if arch == "x86_64" => match m {
            PackageManager::Apt => "linux-amd64-deb",
            PackageManager::Dnf | PackageManager::Zypper => "linux-x86_64-rpm",
            PackageManager::Pacman => "linux-x86_64-arch",
        },
        ("linux", LinuxPackage { manager: Some(m) }) if arch == "aarch64" => match m {
            PackageManager::Apt => "linux-arm64-deb",
            PackageManager::Dnf | PackageManager::Zypper => "linux-aarch64-rpm",
            PackageManager::Pacman => "linux-aarch64-arch",
        },
        _ => return None,
    })
}

pub fn package_command(manager: PackageManager, file: &Path) -> String {
    let prefix = match manager {
        PackageManager::Apt => "sudo apt install",
        PackageManager::Dnf => "sudo dnf install",
        PackageManager::Zypper => "sudo zypper install",
        PackageManager::Pacman => "sudo pacman -U",
    };
    let f = file.display().to_string();
    if f.contains(' ') {
        format!("{prefix} '{f}'")
    } else {
        format!("{prefix} {f}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(exe: &str) -> Probe {
        Probe {
            exe: PathBuf::from(exe),
            appimage: None,
            xdg_data_home: PathBuf::from("/home/u/.local/share"),
            has_uninstaller: false,
        }
    }

    #[test]
    #[cfg(windows)]
    fn classify_windows_installer() {
        let mut p = probe(r"C:\Users\u\AppData\Local\Programs\Manta\manta-app.exe");
        p.has_uninstaller = true;
        assert_eq!(
            classify(&p, "windows"),
            InstallKind::WindowsInstaller {
                dir: PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Manta")
            }
        );
    }

    #[test]
    #[cfg(windows)]
    fn classify_windows_portable() {
        let p = probe(r"D:\tools\Manta\manta-app.exe");
        assert_eq!(
            classify(&p, "windows"),
            InstallKind::WindowsPortable {
                dir: PathBuf::from(r"D:\tools\Manta")
            }
        );
    }

    #[test]
    fn classify_mac_bundle() {
        let p = probe("/Applications/Manta.app/Contents/MacOS/manta-app");
        assert_eq!(
            classify(&p, "macos"),
            InstallKind::MacBundle {
                bundle: PathBuf::from("/Applications/Manta.app")
            }
        );
        assert_eq!(
            classify(&probe("/usr/local/bin/manta-app"), "macos"),
            InstallKind::Source
        );
    }

    #[test]
    fn classify_linux_tarball() {
        let p = probe("/home/u/.local/share/manta/manta-app");
        assert_eq!(
            classify(&p, "linux"),
            InstallKind::LinuxTarball {
                dir: PathBuf::from("/home/u/.local/share/manta")
            }
        );
    }

    #[test]
    fn classify_appimage_wins_over_path() {
        let mut p = probe("/tmp/.mount_Manta123/usr/bin/manta-app");
        p.appimage = Some(PathBuf::from("/home/u/Manta.AppImage"));
        assert_eq!(
            classify(&p, "linux"),
            InstallKind::AppImage {
                file: PathBuf::from("/home/u/Manta.AppImage")
            }
        );
    }

    #[test]
    fn classify_usr_bin_is_package() {
        assert_eq!(
            classify(&probe("/usr/bin/manta-app"), "linux"),
            InstallKind::LinuxPackage { manager: None }
        );
    }

    #[test]
    fn classify_target_dir_is_source() {
        let p = probe("/home/u/manta/target/release/manta-app");
        assert_eq!(classify(&p, "linux"), InstallKind::Source);
    }

    #[test]
    #[cfg(windows)]
    fn classify_windows_target_dir_is_source() {
        let mut w = probe(r"C:\src\manta\target\debug\manta-app.exe");
        w.has_uninstaller = true;
        assert_eq!(classify(&w, "windows"), InstallKind::Source);
    }

    #[test]
    #[cfg(windows)]
    fn classify_windows_verbatim_exe_strips_prefix() {
        let mut p = probe(r"\\?\C:\Program Files\Manta\manta-app.exe");
        p.has_uninstaller = true;
        assert_eq!(
            classify(&p, "windows"),
            InstallKind::WindowsInstaller {
                dir: PathBuf::from(r"C:\Program Files\Manta")
            }
        );
        let p = probe(r"\\?\D:\tools\Manta\manta-app.exe");
        assert_eq!(
            classify(&p, "windows"),
            InstallKind::WindowsPortable {
                dir: PathBuf::from(r"D:\tools\Manta")
            }
        );
    }

    #[test]
    fn asset_key_per_kind() {
        use InstallKind::*;
        let d = PathBuf::from("x");
        let pkg = |m| LinuxPackage { manager: m };
        let cases: Vec<(&str, &str, InstallKind, Option<&str>)> = vec![
            (
                "windows",
                "x86_64",
                WindowsInstaller { dir: d.clone() },
                Some("windows-x86_64-setup"),
            ),
            (
                "windows",
                "x86_64",
                WindowsPortable { dir: d.clone() },
                Some("windows-x86_64-portable"),
            ),
            (
                "macos",
                "aarch64",
                MacBundle { bundle: d.clone() },
                Some("macos-arm64"),
            ),
            (
                "macos",
                "x86_64",
                MacBundle { bundle: d.clone() },
                Some("macos-x86_64"),
            ),
            (
                "linux",
                "x86_64",
                LinuxTarball { dir: d.clone() },
                Some("linux-x86_64-tar"),
            ),
            (
                "linux",
                "x86_64",
                AppImage { file: d.clone() },
                Some("linux-x86_64-appimage"),
            ),
            (
                "linux",
                "x86_64",
                pkg(Some(PackageManager::Apt)),
                Some("linux-amd64-deb"),
            ),
            (
                "linux",
                "x86_64",
                pkg(Some(PackageManager::Dnf)),
                Some("linux-x86_64-rpm"),
            ),
            (
                "linux",
                "x86_64",
                pkg(Some(PackageManager::Zypper)),
                Some("linux-x86_64-rpm"),
            ),
            (
                "linux",
                "x86_64",
                pkg(Some(PackageManager::Pacman)),
                Some("linux-x86_64-arch"),
            ),
            ("linux", "x86_64", pkg(None), None),
            ("linux", "x86_64", Source, None),
            (
                "linux",
                "aarch64",
                LinuxTarball { dir: d.clone() },
                Some("linux-aarch64-tar"),
            ),
            (
                "linux",
                "aarch64",
                AppImage { file: d.clone() },
                Some("linux-aarch64-appimage"),
            ),
            (
                "linux",
                "aarch64",
                pkg(Some(PackageManager::Apt)),
                Some("linux-arm64-deb"),
            ),
            (
                "linux",
                "aarch64",
                pkg(Some(PackageManager::Dnf)),
                Some("linux-aarch64-rpm"),
            ),
            (
                "linux",
                "aarch64",
                pkg(Some(PackageManager::Pacman)),
                Some("linux-aarch64-arch"),
            ),
            // No build for other Linux CPUs: never hand them an x86_64 file.
            ("linux", "riscv64", LinuxTarball { dir: d.clone() }, None),
        ];
        for (os, arch, kind, want) in cases {
            assert_eq!(asset_key(os, arch, &kind), want, "{os} {arch} {kind:?}");
        }
    }

    #[test]
    fn package_command_per_manager() {
        let f = Path::new("/tmp/m.pkg");
        assert_eq!(
            package_command(PackageManager::Apt, f),
            "sudo apt install /tmp/m.pkg"
        );
        assert_eq!(
            package_command(PackageManager::Dnf, f),
            "sudo dnf install /tmp/m.pkg"
        );
        assert_eq!(
            package_command(PackageManager::Zypper, f),
            "sudo zypper install /tmp/m.pkg"
        );
        assert_eq!(
            package_command(PackageManager::Pacman, f),
            "sudo pacman -U /tmp/m.pkg"
        );
        assert_eq!(
            package_command(PackageManager::Apt, Path::new("/home/a b/m.deb")),
            "sudo apt install '/home/a b/m.deb'"
        );
    }
}
