use manta_app::ui::prefs::{ThemePref, UiPrefs};

fn write(dir: &tempfile::TempDir, s: &str) -> std::path::PathBuf {
    let p = dir.path().join("ui.json");
    std::fs::write(&p, s).unwrap();
    p
}

#[test]
fn prefs_fallbacks() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(
        UiPrefs::load(&d.path().join("missing.json")),
        UiPrefs::default()
    );
    assert_eq!(UiPrefs::load(&write(&d, "{not json")), UiPrefs::default());

    let p = write(
        &d,
        r#"{"theme":"neon","connections_collapsed":true,"extra":1}"#,
    );
    let got = UiPrefs::load(&p);
    assert_eq!(got.theme, ThemePref::System);
    assert!(got.connections_collapsed);
    assert!(!got.worktree_collapsed);

    let want = UiPrefs {
        theme: ThemePref::Light,
        connections_collapsed: true,
        worktree_collapsed: false,
    };
    let p = d.path().join("sub").join("rt.json");
    want.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p), want);
}

#[cfg(unix)]
#[test]
fn save_into_readonly_dir_errors() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = UiPrefs::default().save(&d.path().join("ui.json"));
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    // root ignores directory permissions, so only assert when the dir was unwritable
    if !d.path().join("ui.json").exists() {
        assert!(r.is_err());
    }
}
