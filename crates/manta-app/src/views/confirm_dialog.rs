//! Confirm dialogs, modals over the whole window: deleting a connection (its name, its
//! environment and what the delete tears down) and closing a tab while it exports. The safe
//! button has keyboard focus when a dialog opens; Esc takes it. While one is open the app
//! shortcuts do nothing and a click outside the panel only keeps focus in it.

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{Escape, Input, InputState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_edit::{DeleteImpact, delete_message};
use manta_app::state::TabId;
use manta_app::table_ops::{TableOpKind, TableOpState};
use manta_app::ui::components::{composite, danger_button, env_dot, ghost_button, primary_button};
use manta_app::ui::shortcuts::{CloseOverlay, swallow_app_shortcuts};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_core::connection::{EnvTag, WorktreeKey};

use crate::panes::Shell;
use crate::views::data_grid::MONO_SIZE;
use crate::views::schema_inspector::highlighted_sql;

const WIDTH: f32 = 420.;
const TABLE_OP_WIDTH: f32 = 440.;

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
    let panel = swallow_app_shortcuts(div().id("delete-connection-dialog"))
        .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| this.cancel_delete(window, cx)))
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
    let panel = swallow_app_shortcuts(div().id("close-export-dialog"))
        .on_action(
            cx.listener(|this, _: &CloseOverlay, window, cx| this.keep_exporting(window, cx)),
        )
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

/// The open table lifecycle dialog (`Rename`, `Truncate`, or `Drop`); owned by the shell.
pub struct TableOpConfirm {
    pub state: TableOpState,
    /// The dialog panel; it traps Tab.
    pub focus: FocusHandle,
    /// Input for the new table name (`Rename`) or `Prod` confirmation (`Drop`/`Truncate`).
    pub input: Entity<InputState>,
    /// Subscription keeping the dialog synced with `input` edits and Enter presses.
    pub _input_sub: Subscription,
    /// `true` while the DDL statement is executing against the database.
    pub running: bool,
    /// Database error from a failed attempt, shown inline so the user can retry or cancel.
    pub error: Option<String>,
    /// Focus of the Cancel button, focused when the dialog opens.
    pub cancel_focus: FocusHandle,
    /// Where keyboard focus goes back to when the dialog closes.
    pub restore_focus: Option<FocusHandle>,
}

/// Table lifecycle modal (`Rename`, `Truncate`, `Drop`) over the whole window.
pub fn render_table_op(state: &TableOpConfirm, cx: &mut Context<Shell>) -> Stateful<Div> {
    let p = palette(cx);
    let cancel_focus = state.cancel_focus.clone();
    let bare_name = state.state.bare_name();
    let input_val = state.input.read(cx).value().to_string();
    let validation = state.state.validation_error(&input_val);
    let can_confirm = state.state.can_confirm(&input_val);
    let sql_preview = state.state.preview_sql(&input_val);
    let shows_input = state.state.kind == TableOpKind::Rename || state.state.requires_name_confirm();

    let (title, consequence, confirm_label, is_danger) = match state.state.kind {
        TableOpKind::Rename => (
            format!("Rename \"{bare_name}\""),
            format!("Rename \"{}\" in this database.", state.state.object),
            if state.running { "Renaming…" } else { "Rename" },
            false,
        ),
        TableOpKind::Truncate => (
            format!("Truncate \"{bare_name}\"?"),
            "Removes every row from the table while keeping its structure. This cannot be undone."
                .to_string(),
            if state.running {
                "Truncating…"
            } else {
                "Truncate"
            },
            true,
        ),
        TableOpKind::Drop => (
            format!("Drop \"{bare_name}\"?"),
            "Permanently deletes the table and all of its data. This cannot be undone."
                .to_string(),
            if state.running { "Dropping…" } else { "Drop" },
            true,
        ),
    };

    let confirm_btn = if is_danger {
        danger_button("table-op-confirm", confirm_label, None)
    } else {
        primary_button("table-op-confirm", confirm_label, None)
    }
    .disabled(!can_confirm || state.running)
    .when_some(validation.filter(|_| !state.running), |b, reason| {
        b.tooltip(reason)
    })
    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
        this.confirm_table_op(window, cx);
    }));

    let panel = swallow_app_shortcuts(div().id("table-op-dialog"))
        .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
            this.cancel_table_op(window, cx);
        }))
        .on_action(cx.listener(|this, _: &Escape, window, cx| {
            this.cancel_table_op(window, cx);
        }))
        .w(px(TABLE_OP_WIDTH))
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
                .child(title),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(env_dot(state.state.env_tag, cx).flex_none())
                .when(state.state.object != bare_name, |d| {
                    d.child(
                        div()
                            .min_w_0()
                            .font_family(mono_font(cx))
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .truncate()
                            .child(state.state.object.clone()),
                    )
                }),
        )
        .child(div().text_sm().child(consequence))
        .when(shows_input, |d| {
            let prompt = if state.state.kind == TableOpKind::Rename {
                "New table name".to_string()
            } else {
                format!("Type \"{bare_name}\" to confirm")
            };
            let validation_line = validation.and_then(|msg| match state.state.kind {
                TableOpKind::Rename => {
                    let is_unchanged = msg == "Enter a different table name.";
                    Some((msg, if is_unchanged { p.muted } else { p.danger }))
                }
                TableOpKind::Truncate | TableOpKind::Drop => {
                    (!input_val.trim().is_empty()).then_some((msg, p.danger))
                }
            });
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(p.muted)).child(prompt))
                    .child(
                        div()
                            .font_family(mono_font(cx))
                            .child(Input::new(&state.input).small().disabled(state.running)),
                    )
                    .when_some(validation_line, |col, (msg, color)| {
                        col.child(div().text_xs().text_color(rgb(color)).child(msg))
                    }),
            )
        })
        .when_some(sql_preview, |d, sql| {
            d.child(
                div()
                    .id("table-op-sql-preview")
                    .p_2p5()
                    .rounded(px(7.))
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .overflow_x_scroll()
                    .font_family(mono_font(cx))
                    .text_size(px(MONO_SIZE))
                    .text_color(rgb(p.text))
                    .child(div().whitespace_nowrap().child(highlighted_sql(sql, cx))),
            )
        })
        .when_some(state.error.as_ref(), |d, err| {
            d.child(
                div()
                    .id("table-op-error")
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgb(composite(p.danger, 0.40, p.popover)))
                    .bg(rgb(composite(p.danger, 0.10, p.popover)))
                    .text_xs()
                    .text_color(rgb(p.danger))
                    .child(err.clone()),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    ghost_button("table-op-cancel", "Cancel", None)
                        .track_focus(&state.cancel_focus)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.cancel_table_op(window, cx);
                        })),
                )
                .child(confirm_btn),
        )
        .focus_trap("table-op-dialog-trap", &state.focus);

    div()
        .id("table-op-backdrop")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        // A press anywhere outside an input/button keeps keyboard focus in the dialog.
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if !window.default_prevented() {
                cancel_focus.focus(window, cx);
                window.prevent_default();
            }
            cx.stop_propagation();
        })
        .child(panel)
}
