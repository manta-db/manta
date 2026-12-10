use manta_app::ui::palette_search::{
    AppAction, MAX_RESULTS, PaletteItem, PaletteKind, PaletteTarget, search,
};
use manta_core::connection::WorktreeKey;
use manta_core::driver::{RoutineInfo, RoutineKind};

fn key() -> WorktreeKey {
    WorktreeKey::new("c1", "app")
}

fn item(title: &str, kind: PaletteKind) -> PaletteItem {
    let target = match kind {
        PaletteKind::Connection => PaletteTarget::SelectConnection(title.into()),
        PaletteKind::Action => PaletteTarget::Action(AppAction::NewQuery),
        _ => PaletteTarget::OpenObject(key(), title.into()),
    };
    PaletteItem {
        title: title.into(),
        subtitle: None,
        kind,
        target,
    }
}

fn titles<'a>(items: &'a [PaletteItem], found: &[usize]) -> Vec<&'a str> {
    found.iter().map(|&i| items[i].title.as_str()).collect()
}

#[test]
fn search_ranks_prefix_first() {
    let items = vec![
        item("level_events", PaletteKind::Table),
        item("eaves", PaletteKind::Table),
        item("events", PaletteKind::Table),
    ];
    let found = search(&items, "ev", None);
    // Exact prefix, then word start, then subsequence.
    assert_eq!(titles(&items, &found), ["events", "level_events", "eaves"]);
    // Case-insensitive, and a shorter title wins within a rank.
    let items = vec![
        item("Events_archive", PaletteKind::Table),
        item("EVENTS", PaletteKind::Table),
    ];
    assert_eq!(
        titles(&items, &search(&items, "Ev", None)),
        ["EVENTS", "Events_archive"]
    );
}

#[test]
fn search_subsequence() {
    let items = vec![
        item("users", PaletteKind::Table),
        item("orders", PaletteKind::Table),
        item("Theme: Dark", PaletteKind::Action),
    ];
    assert_eq!(titles(&items, &search(&items, "usr", None)), ["users"]);
    assert_eq!(titles(&items, &search(&items, "USR", None)), ["users"]);
    assert_eq!(
        titles(&items, &search(&items, "theme dark", None)),
        ["Theme: Dark"]
    );
    assert!(search(&items, "xyz", None).is_empty());
}

#[test]
fn search_filter_tables() {
    let items = vec![
        item("users", PaletteKind::Connection),
        item("users", PaletteKind::Table),
        item("users_view", PaletteKind::View),
        item("Users report", PaletteKind::Action),
    ];
    let found = search(&items, "us", Some(PaletteKind::Table));
    assert_eq!(found, [1]);
    // An empty query with a filter lists just that kind.
    assert_eq!(search(&items, "", Some(PaletteKind::Table)), [1]);
    assert_eq!(search(&items, "us", None).len(), 4);
}

#[test]
fn search_empty_lists_actions_first() {
    let items = vec![
        item("query 1", PaletteKind::Tab),
        item("New Query", PaletteKind::Action),
        item("local", PaletteKind::Connection),
        item("Theme: Dark", PaletteKind::Action),
        item("users", PaletteKind::Table),
    ];
    // Actions first, then everything else in the order given.
    assert_eq!(search(&items, "", None), [1, 3, 0, 2, 4]);
    assert_eq!(search(&items, "   ", None), [1, 3, 0, 2, 4]);
}

#[test]
fn search_caps_results() {
    let items: Vec<PaletteItem> = (0..80)
        .map(|i| item(&format!("table_{i}"), PaletteKind::Table))
        .collect();
    assert_eq!(search(&items, "table", None).len(), MAX_RESULTS);
    assert_eq!(search(&items, "", None).len(), MAX_RESULTS);
}

#[test]
fn action_shortcut_labels() {
    assert_eq!(AppAction::NewQuery.shortcut(), Some("Ctrl+N"));
    assert_eq!(AppAction::OpenApprovals.shortcut(), Some("Ctrl+Shift+A"));
    assert_eq!(AppAction::ToggleExplorer.shortcut(), Some("Ctrl+B"));
    assert_eq!(AppAction::ToggleRightDock.shortcut(), Some("Ctrl+Shift+B"));
    assert_eq!(AppAction::ThemeDark.shortcut(), None);
}

#[test]
fn new_table_action_is_searchable() {
    let items = vec![
        item("users", PaletteKind::Table),
        PaletteItem {
            title: "New Query".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::NewQuery),
        },
        PaletteItem {
            title: "New Table".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::NewTable),
        },
    ];
    let found = search(&items, "new table", None);
    assert_eq!(found, [2]);
    assert_eq!(
        items[found[0]].target,
        PaletteTarget::Action(AppAction::NewTable)
    );
    assert_eq!(
        search(&items, "ntbl", Some(PaletteKind::Action)),
        [2],
        "subsequence match finds New Table"
    );
    assert_eq!(AppAction::NewTable.shortcut(), None);
}

#[test]
fn open_er_diagram_action_has_shortcut_and_ranks_cleanly() {
    assert_eq!(AppAction::OpenErDiagram.shortcut(), Some("Ctrl+Shift+D"));

    let items = vec![
        item("orders", PaletteKind::Table),
        PaletteItem {
            title: "New Query".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::NewQuery),
        },
        PaletteItem {
            title: "Export Data".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::Export),
        },
        PaletteItem {
            title: "View ER Diagram".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenErDiagram),
        },
        PaletteItem {
            title: "Open ER Diagram".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenErDiagram),
        },
        PaletteItem {
            title: "ER Diagram".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenErDiagram),
        },
    ];

    let found = search(&items, "er diagram", None);
    assert_eq!(found, [5, 3, 4]);
    assert_eq!(
        items[found[0]].target,
        PaletteTarget::Action(AppAction::OpenErDiagram)
    );
    assert_eq!(
        search(&items, "er diagram", Some(PaletteKind::Action)),
        [5, 3, 4]
    );
    assert_eq!(search(&items, "view er", Some(PaletteKind::Action)), [3]);
}

#[test]
fn open_compare_sync_action_has_shortcut_and_ranks_cleanly() {
    assert_eq!(AppAction::OpenCompareSync.shortcut(), Some("Ctrl+Shift+Y"));

    let items = vec![
        item("orders", PaletteKind::Table),
        PaletteItem {
            title: "New Query".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::NewQuery),
        },
        PaletteItem {
            title: "Open Compare & Sync".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenCompareSync),
        },
        PaletteItem {
            title: "Compare & Sync".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenCompareSync),
        },
    ];

    let found = search(&items, "compare", None);
    assert_eq!(found, [3, 2]);
    assert_eq!(
        items[found[0]].target,
        PaletteTarget::Action(AppAction::OpenCompareSync)
    );
    assert_eq!(
        search(&items, "compare", Some(PaletteKind::Action)),
        [3, 2]
    );
}

#[test]
fn routine_item_is_found_by_name() {
    let routine = RoutineInfo {
        kind: RoutineKind::Function,
        schema: Some("public".into()),
        name: "slugify".into(),
        signature: Some("text".into()),
        table: None,
    };
    let items = vec![
        item("orders", PaletteKind::Table),
        PaletteItem {
            title: "slugify".into(),
            subtitle: Some("local · app".into()),
            kind: PaletteKind::Routine,
            target: PaletteTarget::OpenRoutine(key(), routine),
        },
    ];
    assert_eq!(search(&items, "slug", None), [1]);
    assert_eq!(search(&items, "slug", Some(PaletteKind::Routine)), [1]);
    assert!(search(&items, "slug", Some(PaletteKind::Table)).is_empty());
}

#[test]
fn palette_lists_connection_hub_and_compact_density_actions() {
    assert_eq!(AppAction::ToggleExplorer.shortcut(), Some("Ctrl+B"));
    assert_eq!(AppAction::ToggleRightDock.shortcut(), Some("Ctrl+Shift+B"));
    assert_eq!(AppAction::OpenConnectionHub.shortcut(), None);
    assert_eq!(AppAction::ToggleCompactDensity.shortcut(), None);

    let items = vec![
        item("orders", PaletteKind::Table),
        PaletteItem {
            title: "Toggle Explorer".into(),
            subtitle: None,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::ToggleExplorer),
        },
        PaletteItem {
            title: "Toggle Right Dock".into(),
            subtitle: None,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::ToggleRightDock),
        },
        PaletteItem {
            title: "Open Connection Hub".into(),
            subtitle: None,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenConnectionHub),
        },
        PaletteItem {
            title: "Toggle Compact Grid Density".into(),
            subtitle: None,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::ToggleCompactDensity),
        },
    ];

    let hub_matches = search(&items, "hub", Some(PaletteKind::Action));
    assert_eq!(hub_matches, [3]);
    assert_eq!(
        items[hub_matches[0]].target,
        PaletteTarget::Action(AppAction::OpenConnectionHub)
    );

    let compact_matches = search(&items, "compact", Some(PaletteKind::Action));
    assert_eq!(compact_matches, [4]);
    assert_eq!(
        items[compact_matches[0]].target,
        PaletteTarget::Action(AppAction::ToggleCompactDensity)
    );
}

#[test]
fn palette_lists_settings_and_shortcuts_actions() {
    let expected_settings = if cfg!(target_os = "macos") { "Cmd+," } else { "Ctrl+," };
    let expected_shortcuts = if cfg!(target_os = "macos") { "Cmd+/" } else { "Ctrl+/" };
    assert_eq!(AppAction::OpenSettings.shortcut(), Some(expected_settings));
    assert_eq!(AppAction::OpenShortcuts.shortcut(), Some(expected_shortcuts));

    let items = vec![
        item("orders", PaletteKind::Table),
        PaletteItem {
            title: "Settings".into(),
            subtitle: None,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenSettings),
        },
        PaletteItem {
            title: "Keyboard Shortcuts".into(),
            subtitle: None,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::OpenShortcuts),
        },
    ];

    let settings_matches = search(&items, "settings", Some(PaletteKind::Action));
    assert_eq!(settings_matches, [1]);
    assert_eq!(
        items[settings_matches[0]].target,
        PaletteTarget::Action(AppAction::OpenSettings)
    );

    let shortcuts_matches = search(&items, "shortcuts", Some(PaletteKind::Action));
    assert_eq!(shortcuts_matches, [2]);
    assert_eq!(
        items[shortcuts_matches[0]].target,
        PaletteTarget::Action(AppAction::OpenShortcuts)
    );
}

#[test]
fn show_settled_tabs_is_in_palette() {
    let items = vec![
        item("orders", PaletteKind::Table),
        PaletteItem {
            title: "Show Settled Tabs".into(),
            subtitle: None,
            kind: PaletteKind::Action,
            target: PaletteTarget::Action(AppAction::ShowSettledTabs),
        },
    ];
    let found = search(&items, "settled", Some(PaletteKind::Action));
    assert_eq!(found, [1]);
    assert_eq!(
        items[found[0]].target,
        PaletteTarget::Action(AppAction::ShowSettledTabs)
    );
}

#[test]
fn only_a_running_agent_is_focused_others_show_their_tab() {
    let tab = manta_app::state::TabId(3);
    assert_eq!(
        PaletteTarget::agent_tab(true, &key(), tab, "s1"),
        PaletteTarget::FocusAgent("s1".into())
    );
    assert_eq!(
        PaletteTarget::agent_tab(false, &key(), tab, "s1"),
        PaletteTarget::ActivateTab(key(), tab)
    );
}
