use manta_app::ui::prefs::{
    DEFAULT_EDITOR_SHARE, EDITOR_SHARE_MAX, EDITOR_SHARE_MIN, HistoryRetentionDays, PageSize,
    PrefsWriter, ThemePref, UiPrefs,
};
use manta_app::state::RightDockTab;
use manta_app::ui::tokens::GridDensity;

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
    assert!(got.explorer_collapsed);
    assert!(got.right_panel_open);

    let want = UiPrefs {
        theme: ThemePref::Light,
        explorer_collapsed: true,
        right_panel_open: false,
        ..UiPrefs::default()
    };
    let p = d.path().join("sub").join("rt.json");
    want.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p), want);
}

#[test]
fn ai_agent_prefs_round_trip_and_default_on_legacy_json() {
    use manta_core::agent::{AgentId, BuiltInAgent, BuiltInAgentOverride, CustomAgentProfile};
    let d = tempfile::tempdir().unwrap();
    // Legacy ui.json without `ai_agents` loads cleanly with defaults.
    let legacy = write(&d, r#"{"theme":"dark"}"#);
    let loaded = UiPrefs::load(&legacy);
    assert_eq!(loaded.ai_agents, Default::default());

    let mut prefs = UiPrefs::default();
    prefs.ai_agents.default_agent = Some(AgentId::BuiltIn(BuiltInAgent::GeminiCli));
    prefs.ai_agents.builtin_overrides.insert(
        BuiltInAgent::Codex,
        BuiltInAgentOverride {
            enabled: false,
            binary_path: Some("/usr/local/bin/codex".into()),
            extra_args: "--model o3".into(),
            permission_mode: None,
        },
    );
    prefs.ai_agents.custom_profiles.push(CustomAgentProfile {
        id: "prof-1".into(),
        name: "My Wrapper".into(),
        command: "my-cli --skill \"{{skill_file}}\"".into(),
        enabled: true,
    });
    let p = d.path().join("ai.json");
    prefs.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p), prefs);
}

#[test]
fn ai_agent_permission_mode_round_trips_and_tolerates_invalid_values() {
    use manta_core::agent::{
        AgentId, AgentPermissionMode, BuiltInAgent, BuiltInAgentOverride,
    };
    let d = tempfile::tempdir().unwrap();
    let mut prefs = UiPrefs::default();
    assert_eq!(
        prefs.ai_agents.permission_mode,
        AgentPermissionMode::AgentDefault
    );
    assert_eq!(
        prefs
            .ai_agents
            .effective_permission_mode(BuiltInAgent::ClaudeCode),
        AgentPermissionMode::AgentDefault
    );

    prefs.ai_agents.permission_mode = AgentPermissionMode::FullAccess;
    prefs.ai_agents.builtin_overrides.insert(
        BuiltInAgent::ClaudeCode,
        BuiltInAgentOverride {
            permission_mode: Some(AgentPermissionMode::Ask),
            ..Default::default()
        },
    );
    assert_eq!(
        prefs
            .ai_agents
            .effective_permission_mode(BuiltInAgent::ClaudeCode),
        AgentPermissionMode::Ask
    );
    assert_eq!(
        prefs
            .ai_agents
            .effective_permission_mode(BuiltInAgent::Antigravity),
        AgentPermissionMode::FullAccess
    );

    let p = d.path().join("perm.json");
    prefs.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p).ai_agents, prefs.ai_agents);

    let corrupt = write(
        &d,
        r#"{
            "ai_agents": {
                "default_agent": {"type": "built-in", "id": "claude-code"},
                "permission_mode": "bogus-mode",
                "builtin_overrides": {
                    "claude-code": { "enabled": true, "permission_mode": "not-real" }
                },
                "custom_profiles": [{ "id": "p1", "name": "KeepMe", "command": "echo hi" }]
            }
        }"#,
    );
    let loaded = UiPrefs::load(&corrupt);
    assert_eq!(
        loaded.ai_agents.permission_mode,
        AgentPermissionMode::AgentDefault
    );
    assert_eq!(
        loaded.ai_agents.default_agent,
        Some(AgentId::BuiltIn(BuiltInAgent::ClaudeCode))
    );
    assert_eq!(loaded.ai_agents.custom_profiles.len(), 1);
    assert_eq!(
        loaded
            .ai_agents
            .builtin_override(BuiltInAgent::ClaudeCode)
            .permission_mode,
        None
    );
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

#[test]
fn prefs_toggle_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("ui.json");
    let mut prefs = UiPrefs {
        theme: ThemePref::Dark,
        ..UiPrefs::default()
    };
    prefs.toggle_explorer();
    prefs.toggle_right_dock();
    assert!(prefs.explorer_collapsed && !prefs.right_panel_open);
    prefs.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p), prefs);

    prefs.toggle_explorer();
    prefs.save(&p).unwrap();
    let back = UiPrefs::load(&p);
    assert!(!back.explorer_collapsed);
    assert!(!back.right_panel_open);
    assert_eq!(back.theme, ThemePref::Dark);
}

#[test]
fn prefs_writer_keeps_every_field_and_writes_the_latest() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("ui.json");
    let writer = PrefsWriter::new(UiPrefs::default());
    // A column toggle and a theme switch update different fields of the same state, so
    // neither save can overwrite the other with a stale value.
    writer.update(|prefs| prefs.explorer_collapsed = true);
    writer.update(|prefs| prefs.theme = ThemePref::Light);
    writer.update(|prefs| prefs.right_panel_open = false);
    writer.flush(&p);
    let want = UiPrefs {
        theme: ThemePref::Light,
        explorer_collapsed: true,
        right_panel_open: false,
        ..UiPrefs::default()
    };
    assert_eq!(UiPrefs::load(&p), want);

    // Nothing changed since: a later flush leaves the file alone.
    std::fs::remove_file(&p).unwrap();
    writer.flush(&p);
    assert!(!p.exists());
}

#[test]
fn prefs_writer_update_does_not_wait_for_a_running_save() {
    use std::sync::mpsc;
    use std::time::Duration;

    let writer = PrefsWriter::new(UiPrefs::default());
    writer.update(|prefs| prefs.explorer_collapsed = true);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let saving = {
        let writer = writer.clone();
        std::thread::spawn(move || {
            let mut seen = None;
            writer.flush_with(|prefs| {
                seen = Some(prefs.clone());
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap(); // A slow disk.
            });
            seen
        })
    };
    started_rx.recv().unwrap();

    // The UI thread changes a pref while the save is still running.
    let (done_tx, done_rx) = mpsc::channel();
    {
        let writer = writer.clone();
        std::thread::spawn(move || {
            writer.update(|prefs| prefs.right_panel_open = false);
            done_tx.send(()).unwrap();
        });
    }
    assert!(
        done_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "update blocked on the running save"
    );
    release_tx.send(()).unwrap();
    let first = saving.join().unwrap().expect("first save ran");
    assert!(first.explorer_collapsed && first.right_panel_open);

    // The change made during the save is written by the next flush.
    let mut second = None;
    writer.flush_with(|prefs| second = Some(prefs.clone()));
    let second = second.expect("second save ran");
    assert!(second.explorer_collapsed && !second.right_panel_open);
}

#[test]
fn mcp_prefs_round_trip_and_fall_back() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("ui.json");
    let mut prefs = UiPrefs::default();
    prefs.mcp.enabled = true;
    prefs.mcp.disabled_connections = vec!["conn-prod".into()];
    prefs.save(&p).unwrap();

    let back = UiPrefs::load(&p);
    assert!(back.mcp.enabled);
    assert_eq!(back.mcp.disabled_connections, vec!["conn-prod".to_string()]);

    // Malformed mcp field falls back gracefully without losing other fields.
    let bad = write(
        &d,
        r#"{"theme":"dark","mcp":{"enabled":"yes","disabled_connections":123}}"#,
    );
    let got = UiPrefs::load(&bad);
    assert_eq!(got.theme, ThemePref::Dark);
    assert!(!got.mcp.enabled);
    assert!(got.mcp.disabled_connections.is_empty());
}

#[test]
fn history_prefs_round_trip_and_fall_back() {
    let d = tempfile::tempdir().unwrap();
    let defaults = UiPrefs::default();
    assert_eq!(
        (
            defaults.history_open,
            defaults.history_share,
            defaults.history_paused
        ),
        (false, 0.5, false)
    );
    let want = UiPrefs {
        history_open: true,
        history_share: 0.3,
        history_paused: true,
        ..UiPrefs::default()
    };
    let p = d.path().join("ui.json");
    want.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p), want);
    for bad in [
        r#"{"history_share":7}"#,
        r#"{"history_share":0}"#,
        r#"{"history_share":"x"}"#,
    ] {
        assert_eq!(UiPrefs::load(&write(&d, bad)).history_share, 0.5, "{bad}");
    }
    let old = UiPrefs::load(&write(&d, r#"{"theme":"dark"}"#));
    assert_eq!((old.history_open, old.history_paused), (false, false));
}

#[test]
fn legacy_ui_prefs_migrates_collapsed_and_clamps_shares() {
    let d = tempfile::tempdir().unwrap();
    let legacy = UiPrefs::load(&write(
        &d,
        r#"{"connections_collapsed": true, "editor_share": 0.99, "default_page_size": 42}"#,
    ));
    assert!(legacy.explorer_collapsed);
    assert_eq!(legacy.editor_share, EDITOR_SHARE_MAX);
    assert_eq!(legacy.default_page_size, PageSize::P500);
    assert_eq!(legacy.grid_density, GridDensity::Standard);
    assert!(legacy.right_panel_open);

    // Lower clamp and non-numeric fallback for editor_share.
    let low = UiPrefs::load(&write(&d, r#"{"editor_share": 0.01}"#));
    assert_eq!(low.editor_share, EDITOR_SHARE_MIN);
    let bad_share = UiPrefs::load(&write(&d, r#"{"editor_share": "wide"}"#));
    assert_eq!(bad_share.editor_share, DEFAULT_EDITOR_SHARE);

    // Explicit explorer_collapsed=false takes precedence over legacy connections_collapsed=true.
    let explicit = UiPrefs::load(&write(
        &d,
        r#"{"connections_collapsed": true, "explorer_collapsed": false}"#,
    ));
    assert!(!explicit.explorer_collapsed);

    // Numeric page sizes and PageSize helpers.
    assert_eq!(
        PageSize::ALL,
        [PageSize::P100, PageSize::P500, PageSize::P1000]
    );
    assert_eq!(PageSize::P100.as_usize(), 100);
    assert_eq!(PageSize::P500.as_usize(), 500);
    assert_eq!(PageSize::P1000.as_usize(), 1000);
    assert_eq!(PageSize::from_u64(100), Some(PageSize::P100));
    assert_eq!(PageSize::from_u64(500), Some(PageSize::P500));
    assert_eq!(PageSize::from_u64(1000), Some(PageSize::P1000));
    assert_eq!(PageSize::from_u64(42), None);
    let num_page = UiPrefs::load(&write(&d, r#"{"default_page_size": 1000}"#));
    assert_eq!(num_page.default_page_size, PageSize::P1000);

    // Round-trip all new v2 fields and toggles.
    let mut want = UiPrefs {
        explorer_collapsed: false,
        right_panel_open: true,
        grid_density: GridDensity::Compact,
        default_page_size: PageSize::P100,
        editor_share: 0.35,
        ..UiPrefs::default()
    };
    want.toggle_explorer();
    want.toggle_right_dock();
    assert!(want.explorer_collapsed);
    assert!(!want.right_panel_open);

    let p = d.path().join("v2.json");
    want.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p), want);
}

#[test]
fn history_retention_days_parses_numbers_variants_and_falls_back() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(
        HistoryRetentionDays::ALL,
        [
            HistoryRetentionDays::D30,
            HistoryRetentionDays::D90,
            HistoryRetentionDays::D365,
        ]
    );
    assert_eq!(HistoryRetentionDays::D30.days(), 30);
    assert_eq!(HistoryRetentionDays::D90.days(), 90);
    assert_eq!(HistoryRetentionDays::D365.days(), 365);
    assert_eq!(HistoryRetentionDays::D30.retention_ms(), 30 * 86_400_000);
    assert_eq!(HistoryRetentionDays::from_u64(30), Some(HistoryRetentionDays::D30));
    assert_eq!(HistoryRetentionDays::from_u64(90), Some(HistoryRetentionDays::D90));
    assert_eq!(HistoryRetentionDays::from_u64(365), Some(HistoryRetentionDays::D365));
    assert_eq!(HistoryRetentionDays::from_u64(7), None);

    assert_eq!(
        UiPrefs::default().history_retention_days,
        HistoryRetentionDays::D90
    );
    assert_eq!(
        UiPrefs::load(&write(&d, r#"{"history_retention_days": 30}"#)).history_retention_days,
        HistoryRetentionDays::D30
    );
    assert_eq!(
        UiPrefs::load(&write(&d, r#"{"history_retention_days": "D30"}"#)).history_retention_days,
        HistoryRetentionDays::D30
    );
    assert_eq!(
        UiPrefs::load(&write(&d, r#"{"history_retention_days": 365}"#)).history_retention_days,
        HistoryRetentionDays::D365
    );
    assert_eq!(
        UiPrefs::load(&write(&d, r#"{"history_retention_days": 7}"#)).history_retention_days,
        HistoryRetentionDays::D90
    );
    assert_eq!(
        UiPrefs::load(&write(&d, r#"{"history_retention_days": "bogus"}"#)).history_retention_days,
        HistoryRetentionDays::D90
    );

    let want = UiPrefs {
        history_retention_days: HistoryRetentionDays::D365,
        ..UiPrefs::default()
    };
    let p = d.path().join("retention.json");
    want.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p), want);
}

#[test]
fn right_panel_prefs_default_open_on_inspector_and_ignore_legacy_key() {
    let d = tempfile::tempdir().unwrap();
    let got = UiPrefs::load(&write(&d, r#"{"right_dock_open": false}"#));
    assert!(got.right_panel_open);
    assert_eq!(got.right_panel_tab, RightDockTab::Inspector);

    let want = UiPrefs {
        right_panel_tab: RightDockTab::History,
        ..UiPrefs::default()
    };
    let p = d.path().join("rt.json");
    want.save(&p).unwrap();
    assert_eq!(UiPrefs::load(&p).right_panel_tab, RightDockTab::History);
}

#[test]
fn legacy_pin_connections_key_is_ignored() {
    let d = tempfile::tempdir().unwrap();
    let prefs = UiPrefs::load(&write(
        &d,
        r#"{"explorer_pin_connections": true, "explorer_collapsed": true}"#,
    ));
    assert!(prefs.explorer_collapsed);
    let p = d.path().join("saved.json");
    prefs.save(&p).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    assert!(saved.get("explorer_pin_connections").is_none());
}
