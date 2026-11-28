//! Confirm dialog for deleting a connection: a modal over the whole window with the
//! connection's name, its environment and what the delete tears down. Cancel has keyboard
//! focus when it opens; Esc cancels. While it is open the app shortcuts do nothing and a
//! click outside the panel only keeps focus in it.

use gpui_kit::*;
use manta_app::connection_edit::{DeleteImpact, delete_message};
use manta_app::state::TabId;
use manta_app::ui::components::{danger_button, env_dot, ghost_button};
use manta_app::ui::shortcuts::{
    CloseOverlay, ExportData, NewQuery, OpenApprovals, OpenPalette, OpenTable, ToggleConnections,
    ToggleWorktree,
};
use manta_app::ui::theme_runtime::palette;
use manta_core::connection::{EnvTag, WorktreeKey};

use crate::panes::Shell;

const WIDTH: f32 = 420.;

/// The open dialog; owned by the shell. Holds no secret, only what it shows.
pub struct DeleteConfirm {
    pub id: String,
    pub name: String,
    pub env_tag: EnvTag,
    /// Counted when the dialog opened.
    pub impact: DeleteImpact,
    /// Focus of the Cancel button, focused when the dialog opens.
    pub cancel_focus: FocusHandle,
    /// Where keyboard focus goes back to when the dialog closes.
    pub restore_focus: Option<FocusHandle>,
}

/// The dialog over the whole window; the backdrop takes every press.
pub fn render(state: &DeleteConfirm, cx: &mut Context<Shell>) -> Stateful<Div> {
    let p = palette(cx);
    let cancel_focus = state.cancel_focus.clone();
    let panel = div()
        .id("delete-connection-dialog")
        .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| this.cancel_delete(window, cx)))
        // Modal: the app shortcuts wait until the dialog is closed.
        .on_action(|_: &OpenPalette, _, _| {})
        .on_action(|_: &OpenTable, _, _| {})
        .on_action(|_: &NewQuery, _, _| {})
        .on_action(|_: &OpenApprovals, _, _| {})
        .on_action(|_: &ToggleConnections, _, _| {})
        .on_action(|_: &ToggleWorktree, _, _| {})
        .on_action(|_: &ExportData, _, _| {})
        .w(px(WIDTH))
        .max_w(relative(0.9))
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(p.popover_border))
        .bg(rgb(p.popover))
        .shadow_lg()
        .text_color(rgb(p.text))
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Delete \"{}\"?", state.name)),
        )
        .child(env_dot(state.env_tag, cx))
        .child(div().text_sm().child(delete_message(state.impact)))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    ghost_button("delete-connection-cancel", "Cancel", None)
                        .track_focus(&state.cancel_focus)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.cancel_delete(window, cx)
                        })),
                )
                .child(
                    danger_button("delete-connection-confirm", "Delete", None).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.confirm_delete(window, cx)
                        }),
                    ),
                ),
        );

    div()
        .id("delete-connection-backdrop")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        // A press anywhere but on a button keeps keyboard focus in the dialog.
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if !window.default_prevented() {
                cancel_focus.focus(window, cx);
                window.prevent_default();
            }
            cx.stop_propagation();
        })
        .child(panel)
}

/// The open "close tab while exporting" dialog; owned by the shell.
pub struct CloseExportConfirm {
    pub key: WorktreeKey,
    pub tab: TabId,
    /// Focus of the Keep exporting button, focused when the dialog opens.
    pub keep_focus: FocusHandle,
    /// Where keyboard focus goes back to when the dialog closes.
    pub restore_focus: Option<FocusHandle>,
}

/// The dialog over the whole window; the backdrop takes every press.
pub fn render_close_export(state: &CloseExportConfirm, cx: &mut Context<Shell>) -> Stateful<Div> {
    let p = palette(cx);
    let keep_focus = state.keep_focus.clone();
    let panel = div()
        .id("close-export-dialog")
        .on_action(
            cx.listener(|this, _: &CloseOverlay, window, cx| this.keep_exporting(window, cx)),
        )
        // Modal: the app shortcuts wait until the dialog is closed.
        .on_action(|_: &OpenPalette, _, _| {})
        .on_action(|_: &OpenTable, _, _| {})
        .on_action(|_: &NewQuery, _, _| {})
        .on_action(|_: &OpenApprovals, _, _| {})
        .on_action(|_: &ToggleConnections, _, _| {})
        .on_action(|_: &ToggleWorktree, _, _| {})
        .on_action(|_: &ExportData, _, _| {})
        .w(px(WIDTH))
        .max_w(relative(0.9))
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(p.popover_border))
        .bg(rgb(p.popover))
        .shadow_lg()
        .text_color(rgb(p.text))
        .child(
            div()
                .text_sm()
                .child("An export is running. Cancel it and close?"),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    ghost_button("close-export-keep", "Keep exporting", None)
                        .track_focus(&state.keep_focus)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.keep_exporting(window, cx)
                        })),
                )
                .child(
                    danger_button("close-export-confirm", "Cancel export and close", None)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.confirm_close_export(window, cx)
                        })),
                ),
        );

    div()
        .id("close-export-backdrop")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        // A press anywhere but on a button keeps keyboard focus in the dialog.
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if !window.default_prevented() {
                keep_focus.focus(window, cx);
                window.prevent_default();
            }
            cx.stop_propagation();
        })
        .child(panel)
}
