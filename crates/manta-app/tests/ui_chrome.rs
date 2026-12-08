use gpui_kit::{App, IntoElement, ParentElement as _, Pixels, Size, div};
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::chrome::{
    card_frame, pane_footer_frame, pane_header_frame, ModalBackdropPolicy, ModalKind, ModalSize, modal_shell, modal_spec,
    partition_toolbar_actions, prod_safety_strip, section_tab_item, segmented_switch,
    status_footer_frame, sub_strip_frame, view_toolbar_frame,
};
use manta_app::ui::tokens::{DARK, LIGHT};
use manta_core::connection::EnvTag;

#[test]
fn partition_toolbar_keeps_all_when_wide() {
    let items = [(70.0, false), (70.0, false), (70.0, false), (70.0, false)];
    let (inline, overflow) = partition_toolbar_actions(500.0, &items, 6.0, 28.0);
    assert_eq!(inline, vec![0, 1, 2, 3]);
    assert!(overflow.is_empty());
}

#[test]
fn partition_toolbar_folds_unpinned_and_reserves_ellipsis_width() {
    let items = [(80.0, false), (80.0, false), (80.0, false), (32.0, true)];
    let gap_px = 6.0;
    let overflow_btn_px = 28.0;
    let available_px = 210.0;
    let (inline, overflow) =
        partition_toolbar_actions(available_px, &items, gap_px, overflow_btn_px);

    assert!(inline.contains(&3), "pinned item 3 must stay inline");
    assert_eq!(inline, vec![0, 3]);
    assert_eq!(overflow, vec![1, 2]);

    let inline_width: f32 = inline.iter().map(|&i| items[i].0).sum();
    let total_with_ellipsis =
        inline_width + (inline.len() as f32) * gap_px + overflow_btn_px;
    assert!(
        total_with_ellipsis <= available_px,
        "total {total_with_ellipsis} exceeded {available_px}"
    );
}

#[test]
fn partition_toolbar_preserves_order_and_handles_edge_cases() {
    // Empty input.
    assert_eq!(partition_toolbar_actions(200.0, &[], 6.0, 28.0), (vec![], vec![]));

    // All pinned items remain inline even when wider than available_px.
    let all_pinned = [(100.0, true), (100.0, true)];
    assert_eq!(
        partition_toolbar_actions(120.0, &all_pinned, 6.0, 28.0),
        (vec![0, 1], vec![])
    );

    // Interleaved pinned item stays inline while rightmost unpinned folds first.
    let interleaved = [(80.0, false), (40.0, true), (80.0, false)];
    assert_eq!(
        partition_toolbar_actions(160.0, &interleaved, 4.0, 28.0),
        (vec![0, 1], vec![2])
    );

    // Very narrow viewport folds all unpinned items.
    let unpinned = [(80.0, false), (80.0, false)];
    assert_eq!(
        partition_toolbar_actions(40.0, &unpinned, 4.0, 28.0),
        (vec![], vec![0, 1])
    );
}

#[test]
fn modal_size_clamps_to_narrow_viewport() {
    assert_eq!(ModalSize::Small.target_width(), 420.0);
    assert_eq!(ModalSize::Medium.target_width(), 560.0);
    assert_eq!(ModalSize::Large.target_width(), 760.0);

    assert_eq!(ModalSize::Large.clamp_width(600.0, 1.0), 552.0);
    assert_eq!(ModalSize::Large.clamp_width(1200.0, 1.0), 760.0);
    assert_eq!(ModalSize::Small.clamp_width(300.0, 1.0), 280.0);
    assert_eq!(ModalSize::Medium.clamp_width(500.0, 1.0), 452.0);
    assert_eq!(ModalSize::Medium.clamp_width(900.0, 1.0), 560.0);
}

#[test]
fn modal_backdrop_policy_variants_are_distinct() {
    assert_ne!(
        ModalBackdropPolicy::DismissOnClick,
        ModalBackdropPolicy::RetainFocus
    );
}

#[test]
fn prod_safety_strip_only_renders_for_prod() {
    assert!(prod_safety_strip(EnvTag::Local).is_none());
    assert!(prod_safety_strip(EnvTag::Staging).is_none());
    assert!(prod_safety_strip(EnvTag::Prod).is_some());
}

#[test]
fn chrome_builders_construct_for_dark_and_light() {
    for p in [&DARK, &LIGHT] {
        let _ = view_toolbar_frame(p);
        let _ = div().corner_sm().corner_md().corner_lg();
        let _ = card_frame(p, true);
        let _ = card_frame(p, false);
        let _ = pane_header_frame(p);
        let _ = pane_footer_frame(p);
        let _ = sub_strip_frame(p);
        let _ = status_footer_frame(p);
        let _ = segmented_switch(p, [div().child("A").into_any_element(), div().child("B").into_any_element()]);
        let _ = section_tab_item("tab-cols", "Columns", Some(4), false, true, false, p);
        let _ = section_tab_item("tab-fk", "Foreign Keys", Some(2), true, false, true, p);
        let _ = section_tab_item("tab-sql", "SQL", None, false, false, false, p);
    }
}

#[test]
fn modal_policy_classification() {
    // Idle Mcp, Export, Settings, and Shortcuts are the DismissOnClick modals.
    assert_eq!(
        modal_spec(ModalKind::Mcp, false, false),
        (ModalSize::Medium, ModalBackdropPolicy::DismissOnClick, true)
    );
    assert_eq!(
        modal_spec(ModalKind::Export, false, false),
        (ModalSize::Medium, ModalBackdropPolicy::DismissOnClick, true)
    );
    assert_eq!(
        modal_spec(ModalKind::Settings, false, false),
        (ModalSize::Large, ModalBackdropPolicy::DismissOnClick, true)
    );
    assert_eq!(
        modal_spec(ModalKind::Shortcuts, false, false),
        (ModalSize::Medium, ModalBackdropPolicy::DismissOnClick, true)
    );

    // Running jobs force RetainFocus and disable Esc regardless of modal kind.
    for kind in [
        ModalKind::Confirm,
        ModalKind::CompareSyncConfirm,
        ModalKind::Export,
        ModalKind::ImportSql,
        ModalKind::Mcp,
        ModalKind::ConnectionForm,
        ModalKind::ConnectionImport,
        ModalKind::ImportData,
        ModalKind::BackupRestore,
        ModalKind::DataRewind,
        ModalKind::Settings,
        ModalKind::Shortcuts,
    ] {
        let (_size, policy, allow_esc) = modal_spec(kind, true, false);
        assert_eq!(policy, ModalBackdropPolicy::RetainFocus);
        assert!(!allow_esc, "{kind:?} must disallow Esc while running");
    }

    // CompareSyncConfirm steps up from Small to Medium when SQL preview is present.
    assert_eq!(
        modal_spec(ModalKind::CompareSyncConfirm, false, false),
        (ModalSize::Small, ModalBackdropPolicy::RetainFocus, true)
    );
    assert_eq!(
        modal_spec(ModalKind::CompareSyncConfirm, false, true),
        (ModalSize::Medium, ModalBackdropPolicy::RetainFocus, true)
    );

    // Remaining size & policy tiers when idle.
    assert_eq!(
        modal_spec(ModalKind::Confirm, false, false),
        (ModalSize::Small, ModalBackdropPolicy::RetainFocus, true)
    );
    assert_eq!(
        modal_spec(ModalKind::ImportSql, false, false),
        (ModalSize::Medium, ModalBackdropPolicy::RetainFocus, true)
    );
    for large in [
        ModalKind::ConnectionForm,
        ModalKind::ConnectionImport,
        ModalKind::ImportData,
        ModalKind::BackupRestore,
        ModalKind::DataRewind,
    ] {
        assert_eq!(
            modal_spec(large, false, false),
            (ModalSize::Large, ModalBackdropPolicy::RetainFocus, true)
        );
    }
}

#[test]
fn partition_toolbar_keeps_pinned_controls_visible_for_narrow_er_and_dashboard_toolbars() {
    // ER Diagram toolbar spec: Refresh (6) and Inspector (7) pinned; Detail, Export, Auto-layout,
    // Focus, Isolated, Cluster tinting fold into Ellipsis on narrow splits.
    let er_spec = [
        (112.0, false),
        (86.0, false),
        (100.0, false),
        (66.0, false),
        (96.0, false),
        (28.0, false),
        (28.0, true),
        (28.0, true),
    ];
    let (inline_wide, overflow_wide) = partition_toolbar_actions(640.0, &er_spec, 4.0, 28.0);
    assert_eq!(inline_wide, vec![0, 1, 2, 3, 4, 5, 6, 7]);
    assert!(overflow_wide.is_empty());

    let (inline_narrow, overflow_narrow) = partition_toolbar_actions(180.0, &er_spec, 4.0, 28.0);
    assert!(inline_narrow.contains(&6) && inline_narrow.contains(&7));
    assert!(!overflow_narrow.is_empty());

    // Server Dashboard Sessions toolbar spec: Refresh (3) and Inspector (4) pinned.
    let sd_spec = [
        (76.0, false),
        (104.0, false),
        (88.0, false),
        (28.0, true),
        (28.0, true),
    ];
    let (sd_inline, sd_overflow) = partition_toolbar_actions(150.0, &sd_spec, 8.0, 28.0);
    assert!(sd_inline.contains(&3) && sd_inline.contains(&4));
    assert!(sd_overflow.contains(&1) && sd_overflow.contains(&2));
}

#[allow(dead_code)]
fn typecheck_modal_shell(window_size: Size<Pixels>, cx: &App) {
    let _ = modal_shell(
        "test-modal",
        ModalSize::Medium,
        window_size,
        ModalBackdropPolicy::DismissOnClick,
        false,
        |_, _| {},
        "Modal Title",
        Some(div().child("extra").into_any_element()),
        div().child("body"),
        Some(div().child("left").into_any_element()),
        div().child("right"),
        cx,
    );
}
