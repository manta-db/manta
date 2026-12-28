//! Confirm dialogs, modals over the whole window: deleting a connection (its name, its
//! environment and what the delete tears down) and closing a tab while it exports. The safe
//! button has keyboard focus when a dialog opens; Esc takes it. While one is open the app
//! shortcuts do nothing and a click outside the panel only keeps focus in it.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::Disableable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_edit::{DeleteImpact, delete_message};
use manta_app::state::TabId;
use manta_app::table_ops::{TableOpKind, TableOpState};
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{
    checkbox_sized, composite, danger_button, env_dot, ghost_button, primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{EnvTag, WorktreeKey};

use crate::panes::Shell;
use crate::views::schema_inspector::highlighted_sql;

/// The open dialog; owned by the shell. Holds no secret, only what it shows.
pub struct DeleteConfirm {
    pub id: String,
    pub name: String,
    pub env_tag: EnvTag,
    /// Counted when the dialog opened.
    pub impact: DeleteImpact,
    /// The dialog panel; it traps Tab.
    pub focus: FocusHandle,
    /// Focus of the Cancel button, focused when the dialog opens.
    pub cancel_focus: FocusHandle,
    /// Where keyboard focus goes back to when the dialog closes.
    pub restore_focus: Option<FocusHandle>,
}

/// The dialog over the whole window; the backdrop takes every press.
pub fn render(
    state: &DeleteConfirm,
    window: &Window,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
    let shell = cx.entity().downgrade();
    let body = div()
        .p(ui_rem(18.))
        .type_role(TypeRole::Body)
        .text_color(rgb(palette(cx).muted))
        .child(delete_message(state.impact));
    let footer_right = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            ghost_button("delete-connection-cancel", tr("Cancel"), None)
                .size(ButtonSize::Dialog)
                .track_focus(&state.cancel_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.cancel_delete(window, cx)
                })),
        )
        .child(
            danger_button("delete-connection-confirm", tr("Delete"), None).size(ButtonSize::Dialog).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.confirm_delete(window, cx),
            )),
        );

    modal_shell(
        "delete-connection-dialog",
        size,
        window.viewport_size(),
        policy,
        allow_esc,
        move |window, cx| {
            if allow_esc {
                shell
                    .update(cx, |this, cx| this.cancel_delete(window, cx))
                    .ok();
            }
        },
        trf!("Delete \"{name}\"?", name = state.name),
        Some(env_dot(state.env_tag, cx).into_any_element()),
        body,
        None,
        footer_right,
        cx,
    )
    .track_focus(&state.focus)
    .focus_trap("delete-connection-dialog-trap", &state.focus)
}

/// The open "delete group" dialog; owned by the shell.
pub struct GroupDeleteConfirm {
    pub name: String,
    /// Connections that move to Ungrouped.
    pub count: usize,
    /// The dialog panel; it traps Tab.
    pub focus: FocusHandle,
    /// Focus of the Cancel button, focused when the dialog opens.
    pub cancel_focus: FocusHandle,
    /// Where keyboard focus goes back to when the dialog closes.
    pub restore_focus: Option<FocusHandle>,
}

/// The dialog over the whole window; the backdrop takes every press.
pub fn render_group_delete(
    state: &GroupDeleteConfirm,
    window: &Window,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
    let shell = cx.entity().downgrade();
    let body = div().p(ui_rem(18.)).type_role(TypeRole::Body).text_color(rgb(palette(cx).muted)).child(if state.count == 1 {
        tr("1 connection will move to Ungrouped.").to_string()
    } else {
        trf!("{count} connections will move to Ungrouped.", count = state.count)
    });
    let footer_right = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            ghost_button("delete-group-cancel", tr("Cancel"), None)
                .size(ButtonSize::Dialog)
                .track_focus(&state.cancel_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.cancel_group_delete(window, cx)
                })),
        )
        .child(
            danger_button("delete-group-confirm", tr("Delete group"), None).size(ButtonSize::Dialog).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.confirm_group_delete(window, cx),
            )),
        );

    modal_shell(
        "delete-group-dialog",
        size,
        window.viewport_size(),
        policy,
        allow_esc,
        move |window, cx| {
            if allow_esc {
                shell
                    .update(cx, |this, cx| this.cancel_group_delete(window, cx))
                    .ok();
            }
        },
        trf!("Delete group \"{name}\"?", name = state.name),
        None,
        body,
        None,
        footer_right,
        cx,
    )
    .track_focus(&state.focus)
    .focus_trap("delete-group-dialog-trap", &state.focus)
}

/// Why closing a pane asks first; declared most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CloseReason {
    Export,
    Agent,
    Terminal,
    Saving,
    Unsaved,
}

impl CloseReason {
    /// `(title, body, keep button, close button)`.
    fn copy(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Export => (
                tr("Cancel running export?"),
                tr("An export is running. Cancel it and close?"),
                tr("Keep exporting"),
                tr("Cancel export and close"),
            ),
            Self::Agent => (
                tr("Stop running agent?"),
                tr("The agent is still running. Closing stops it and cancels its pending approvals."),
                tr("Keep open"),
                tr("Stop agent and close"),
            ),
            Self::Terminal => (
                tr("Stop running terminal?"),
                tr("The terminal session is still running. Closing stops it."),
                tr("Keep open"),
                tr("Stop and close"),
            ),
            Self::Saving => (
                tr("Close while saving?"),
                tr("The save goes on after closing. If it fails, the edits are lost."),
                tr("Keep open"),
                tr("Close"),
            ),
            Self::Unsaved => (
                tr("Discard unsaved changes?"),
                tr("This pane has unsaved changes. Closing discards them."),
                tr("Keep open"),
                tr("Discard and close"),
            ),
        }
    }

    /// What closing loses, for the summary when several reasons apply.
    fn lost(self) -> &'static str {
        match self {
            Self::Export => tr("a running export"),
            Self::Agent => tr("a running agent and its pending approvals"),
            Self::Terminal => tr("a running terminal session"),
            Self::Saving => tr("the edits of a running save if it fails"),
            Self::Unsaved => tr("unsaved changes"),
        }
    }
}

/// `(title, body, keep button, close button)` for one confirm covering `reasons` (sorted,
/// deduplicated, not empty): one reason keeps its own copy, several are listed.
fn close_copy(reasons: &[CloseReason]) -> (&'static str, String, &'static str, &'static str) {
    if let [reason] = reasons {
        let (title, body, keep, close) = reason.copy();
        return (title, body.to_string(), keep, close);
    }
    let lost: Vec<&str> = reasons.iter().map(|r| r.lost()).collect();
    (
        tr("Close with live work?"),
        trf!("Closing loses {lost}.", lost = lost.join(", ")),
        tr("Keep open"),
        tr("Close anyway"),
    )
}

/// Why a Ctrl+W close asks first, if it does: a running export wins, then a live agent or
/// terminal, then unsaved work (staged rows, schema edits, query text).
pub fn close_reason(
    exporting: bool,
    running_agent: bool,
    running_terminal: bool,
    dirty: bool,
) -> Option<CloseReason> {
    if exporting {
        Some(CloseReason::Export)
    } else if running_agent {
        Some(CloseReason::Agent)
    } else if running_terminal {
        Some(CloseReason::Terminal)
    } else {
        dirty.then_some(CloseReason::Unsaved)
    }
}

/// The open "close this pane?" dialog (running export, live agent or terminal, unsaved work);
/// owned by the shell.
pub struct CloseExportConfirm {
    pub key: WorktreeKey,
    /// The panes closed on confirm: one pane, a whole tab, or every other tab.
    pub tabs: Vec<TabId>,
    /// Every reason among `tabs`, sorted and deduplicated.
    pub reasons: Vec<CloseReason>,
    /// The dialog panel; it traps Tab.
    pub focus: FocusHandle,
    /// Focus of the Keep exporting button, focused when the dialog opens.
    pub keep_focus: FocusHandle,
    /// Where keyboard focus goes back to when the dialog closes.
    pub restore_focus: Option<FocusHandle>,
}

/// The dialog over the whole window; the backdrop takes every press.
pub fn render_close_export(
    state: &CloseExportConfirm,
    window: &Window,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
    let shell = cx.entity().downgrade();
    let (title, message, keep, close) = close_copy(&state.reasons);
    let body = div()
        .p(ui_rem(18.))
        .type_role(TypeRole::Body)
        .text_color(rgb(palette(cx).muted))
        .child(message);
    let footer_right = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            ghost_button("close-export-keep", keep, None)
                .size(ButtonSize::Dialog)
                .track_focus(&state.keep_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.keep_exporting(window, cx)
                })),
        )
        .child(
            danger_button("close-export-confirm", close, None).size(ButtonSize::Dialog).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.confirm_close_export(window, cx)
                }),
            ),
        );

    modal_shell(
        "close-export-dialog",
        size,
        window.viewport_size(),
        policy,
        allow_esc,
        move |window, cx| {
            if allow_esc {
                shell
                    .update(cx, |this, cx| this.keep_exporting(window, cx))
                    .ok();
            }
        },
        title,
        None,
        body,
        None,
        footer_right,
        cx,
    )
    .track_focus(&state.focus)
    .focus_trap("close-export-dialog-trap", &state.focus)
}

/// The open "restart to update?" dialog, shown when work is still running; owned by the shell.
pub struct UpdateRestartConfirm {
    /// What is still running, as count phrases (`"2 agents are working"`).
    pub reasons: Vec<String>,
    /// The dialog panel; it traps Tab.
    pub focus: FocusHandle,
    /// Focus of the Cancel button, focused when the dialog opens.
    pub keep_focus: FocusHandle,
}

/// `"2 agents are working, a query is running. Restart anyway?"`, first letter capitalised.
pub fn restart_title(reasons: &[String]) -> String {
    let joined = reasons.join(", ");
    let mut chars = joined.chars();
    let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    trf!("{reasons}. Restart anyway?", reasons = format!("{first}{}", chars.as_str()))
}

/// The dialog over the whole window; the backdrop takes every press.
pub fn render_update_restart(
    state: &UpdateRestartConfirm,
    window: &Window,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
    let shell = cx.entity().downgrade();
    let body = div()
        .p(ui_rem(18.))
        .type_role(TypeRole::Body)
        .text_color(rgb(palette(cx).muted))
        .child(tr("Your tabs and drafts come back after the restart."));
    let footer_right = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            ghost_button("update-restart-cancel", tr("Cancel"), None)
                .size(ButtonSize::Dialog)
                .track_focus(&state.keep_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.cancel_update_restart(window, cx)
                })),
        )
        .child(
            primary_button("update-restart-confirm", tr("Restart"), None).size(ButtonSize::Dialog).on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| this.confirm_update_restart(cx)),
            ),
        );

    modal_shell(
        "update-restart-dialog",
        size,
        window.viewport_size(),
        policy,
        allow_esc,
        move |window, cx| {
            if allow_esc {
                shell
                    .update(cx, |this, cx| this.cancel_update_restart(window, cx))
                    .ok();
            }
        },
        restart_title(&state.reasons),
        None,
        body,
        None,
        footer_right,
        cx,
    )
    .track_focus(&state.focus)
    .focus_trap("update-restart-dialog-trap", &state.focus)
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
pub fn render_table_op(
    state: &TableOpConfirm,
    window: &Window,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let p = palette(cx);
    let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, state.running, false);
    let bare_name = state.state.bare_name();
    let input_val = state.input.read(cx).value().to_string();
    let validation = state.state.validation_error(&input_val);
    let can_confirm = state.state.can_confirm(&input_val);
    let sql_preview = state.state.preview_sql(&input_val);
    let shows_input = state.state.kind == TableOpKind::Rename || state.state.requires_name_confirm();

    let is_doc = state.state.is_document_model();
    let (title, consequence, confirm_label, is_danger) = match (state.state.kind, is_doc) {
        (TableOpKind::Rename, true) => (
            trf!("Rename collection \"{name}\"", name = bare_name),
            trf!("Rename collection \"{name}\" in this database.", name = state.state.object),
            if state.running { tr("Renaming…") } else { tr("Rename") },
            false,
        ),
        (TableOpKind::Rename, false) => (
            trf!("Rename \"{name}\"", name = bare_name),
            trf!("Rename \"{name}\" in this database.", name = state.state.object),
            if state.running { tr("Renaming…") } else { tr("Rename") },
            false,
        ),
        (TableOpKind::Truncate, true) => (
            trf!("Empty collection \"{name}\"?", name = bare_name),
            tr("Deletes every document in this collection while keeping its indexes. This cannot be undone.")
                .to_string(),
            if state.running {
                tr("Emptying…")
            } else {
                tr("Empty Collection")
            },
            true,
        ),
        (TableOpKind::Truncate, false) => (
            trf!("Truncate \"{name}\"?", name = bare_name),
            tr("Removes every row from the table while keeping its structure. This cannot be undone.")
                .to_string(),
            if state.running {
                tr("Truncating…")
            } else {
                tr("Truncate")
            },
            true,
        ),
        (TableOpKind::Drop, true) => (
            trf!("Drop collection \"{name}\"?", name = bare_name),
            tr("Permanently deletes the collection, all documents, and all indexes. This cannot be undone.")
                .to_string(),
            if state.running { tr("Dropping…") } else { tr("Drop Collection") },
            true,
        ),
        (TableOpKind::Drop, false) => (
            trf!("Drop \"{name}\"?", name = bare_name),
            tr("Permanently deletes the table and all of its data. This cannot be undone.")
                .to_string(),
            if state.running { tr("Dropping…") } else { tr("Drop") },
            true,
        ),
    };

    let confirm_btn = if is_danger {
        danger_button("table-op-confirm", confirm_label, None).size(ButtonSize::Dialog)
    } else {
        primary_button("table-op-confirm", confirm_label, None).size(ButtonSize::Dialog)
    }
    .disabled(!can_confirm || state.running)
    .when_some(validation.filter(|_| !state.running), |b, reason| {
        b.tooltip(reason)
    })
    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
        this.confirm_table_op(window, cx);
    }));

    let body = div()
        .id("table-op-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(ui_rem(18.))
        .flex()
        .flex_col()
        .gap(ui_rem(12.))
        .when(state.state.object != bare_name, |d| {
            d.child(
                div()
                    .min_w_0()
                    .font_family(mono_font(cx))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .truncate()
                    .child(state.state.object.clone()),
            )
        })
        .child(div().type_role(TypeRole::Body).text_color(rgb(p.muted)).child(consequence))
        .when(shows_input, |d| {
            let prompt = if state.state.kind == TableOpKind::Rename {
                if is_doc {
                    tr("New collection name").to_string()
                } else {
                    tr("New table name").to_string()
                }
            } else {
                trf!("Type \"{name}\" to confirm", name = bare_name)
            };
            let validation_line = validation.and_then(|msg| match state.state.kind {
                TableOpKind::Rename => {
                    let is_unchanged = msg == tr("Enter a different table name.")
                        || msg == tr("Enter a different collection name.");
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
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(prompt),
                    )
                    .child(
                        div().font_family(mono_font(cx)).child(
                            Input::new(&state.input)
                                .manta_input(InputSize::Regular)
                                .disabled(state.running),
                        ),
                    )
                    .when_some(validation_line, |col, (msg, color)| {
                        col.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(color))
                                .child(msg),
                        )
                    }),
            )
        })
        .when_some(sql_preview, |d, sql| {
            d.child(
                div()
                    .id("table-op-sql-preview")
                    .p_2p5()
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .overflow_x_scroll()
                    .font_family(mono_font(cx))
                    .text_size(px(mono_font_size(cx)))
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
                    .corner_md()
                    .border_1()
                    .border_color(rgb(composite(p.danger, 0.40, p.popover)))
                    .bg(rgb(composite(p.danger, 0.10, p.popover)))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(err.clone()),
            )
        });

    let footer_right = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            ghost_button("table-op-cancel", tr("Cancel"), None)
                .size(ButtonSize::Dialog)
                .disabled(state.running)
                .track_focus(&state.cancel_focus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.cancel_table_op(window, cx);
                })),
        )
        .child(confirm_btn);

    let shell = cx.entity().downgrade();
    modal_shell(
        "table-op-dialog",
        size,
        window.viewport_size(),
        policy,
        allow_esc,
        move |window, cx| {
            if allow_esc {
                shell
                    .update(cx, |this, cx| this.cancel_table_op(window, cx))
                    .ok();
            }
        },
        title,
        Some(env_dot(state.state.env_tag, cx).flex_none().into_any_element()),
        body,
        None,
        footer_right,
        cx,
    )
    .track_focus(&state.focus)
    .focus_trap("table-op-dialog-trap", &state.focus)
}

/// Open "New Collection…" modal (`DataModel::Document`); owned by the shell.
pub struct NewCollectionDialog {
    pub key: WorktreeKey,
    pub env_tag: EnvTag,
    pub existing_names: Vec<String>,
    pub focus: FocusHandle,
    pub name_input: Entity<InputState>,
    pub capped: bool,
    pub size_input: Entity<InputState>,
    pub max_docs_input: Entity<InputState>,
    pub _input_subs: Vec<Subscription>,
    pub running: bool,
    pub error: Option<String>,
    pub restore_focus: Option<FocusHandle>,
}

impl NewCollectionDialog {
    /// Builds the `db.createCollection(...)` MQL statement if inputs are valid.
    pub fn build_mql(&self, cx: &App) -> Result<String, String> {
        let name = self.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err(tr("Enter a collection name.").into());
        }
        if name.starts_with("system.") {
            return Err(tr("Collection names cannot start with `system.`.").into());
        }
        if self.existing_names.iter().any(|n| n == &name) {
            return Err(trf!("Collection \"{name}\" already exists.", name = name));
        }
        let name_json = serde_json::to_string(&name).unwrap_or_else(|_| format!("\"{name}\""));
        if !self.capped {
            return Ok(format!("db.createCollection({name_json})"));
        }
        let size_raw = self.size_input.read(cx).value().trim().to_string();
        let size_bytes = size_raw
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| tr("Capped collection requires a positive max size in bytes.").to_string())?;
        let mut opts = vec![format!("\"capped\":true"), format!("\"size\":{size_bytes}")];
        let max_raw = self.max_docs_input.read(cx).value().trim().to_string();
        if !max_raw.is_empty() {
            let max_docs = max_raw
                .parse::<u64>()
                .ok()
                .filter(|&v| v > 0)
                .ok_or_else(|| tr("Max documents must be a positive integer.").to_string())?;
            opts.push(format!("\"max\":{max_docs}"));
        }
        Ok(format!(
            "db.createCollection({name_json},{{{}}})",
            opts.join(",")
        ))
    }
}

/// Renders the "New Collection…" modal over the whole window.
pub fn render_new_collection(
    state: &NewCollectionDialog,
    window: &Window,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let p = palette(cx);
    let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, state.running, false);
    let mql_result = state.build_mql(cx);
    let can_create = !state.running && mql_result.is_ok();
    let preview = mql_result.as_ref().ok().cloned();
    let validation_err = mql_result.err();
    let name_not_empty = !state.name_input.read(cx).value().trim().is_empty();

    let body = div()
        .id("new-collection-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(ui_rem(18.))
        .flex()
        .flex_col()
        .gap(ui_rem(12.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .type_role(TypeRole::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(tr("Collection name")),
                )
                .child(
                    div().font_family(mono_font(cx)).child(
                        Input::new(&state.name_input)
                            .manta_input(InputSize::Regular)
                            .disabled(state.running),
                    ),
                ),
        )
        .child(
            checkbox_sized(
                Checkbox::new("new-coll-capped")
                    .label(tr("Capped collection (fixed maximum size)"))
                    .checked(state.capped)
                    .disabled(state.running),
            )
            .on_click(cx.listener(|this, _: &bool, _, cx| {
                this.toggle_new_collection_capped(cx);
            })),
        )
        .when(state.capped, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(tr("Max size (bytes)")),
                            )
                            .child(
                                div().font_family(mono_font(cx)).child(
                                    Input::new(&state.size_input)
                                        .manta_input(InputSize::Regular)
                                        .disabled(state.running),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(tr("Max documents (optional)")),
                            )
                            .child(
                                div().font_family(mono_font(cx)).child(
                                    Input::new(&state.max_docs_input)
                                        .manta_input(InputSize::Regular)
                                        .disabled(state.running),
                                ),
                            ),
                    ),
            )
        })
        .when_some(validation_err.filter(|_| name_not_empty || state.capped), |d, msg| {
            d.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(msg),
            )
        })
        .when_some(preview, |d, mql| {
            d.child(
                div()
                    .p_2p5()
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .font_family(mono_font(cx))
                    .text_size(px(mono_font_size(cx)))
                    .text_color(rgb(p.text))
                    .child(mql),
            )
        })
        .when_some(state.error.clone(), |d, err| {
            d.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        });

    let footer_right = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            ghost_button("new-coll-cancel", tr("Cancel"), None)
                .size(ButtonSize::Dialog)
                .disabled(state.running)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.cancel_new_collection(window, cx);
                })),
        )
        .child(
            primary_button(
                "new-coll-confirm",
                if state.running {
                    tr("Creating…")
                } else {
                    tr("Create Collection")
                },
                None,
            )
            .size(ButtonSize::Dialog)
            .disabled(!can_create)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.confirm_new_collection(window, cx);
            })),
        );

    let shell = cx.entity().downgrade();
    modal_shell(
        "new-collection-dialog",
        size,
        window.viewport_size(),
        policy,
        allow_esc,
        move |window, cx| {
            if allow_esc {
                shell
                    .update(cx, |this, cx| this.cancel_new_collection(window, cx))
                    .ok();
            }
        },
        trf!("New Collection in \"{database}\"", database = state.key.database),
        Some(env_dot(state.env_tag, cx).flex_none().into_any_element()),
        body,
        None,
        footer_right,
        cx,
    )
    .track_focus(&state.focus)
    .focus_trap("new-collection-dialog-trap", &state.focus)
}

#[cfg(test)]
mod close_reason_tests {
    use super::{CloseReason, close_copy, close_reason};

    #[test]
    fn ctrl_w_asks_for_running_work_and_unsaved_changes_only() {
        assert_eq!(close_reason(false, false, false, false), None);
        assert_eq!(close_reason(false, false, false, true), Some(CloseReason::Unsaved));
        assert_eq!(close_reason(false, false, true, false), Some(CloseReason::Terminal));
        assert_eq!(close_reason(false, true, false, true), Some(CloseReason::Agent));
        assert_eq!(close_reason(true, true, true, true), Some(CloseReason::Export));
    }

    #[test]
    fn one_reason_keeps_its_copy_several_are_listed() {
        assert_eq!(close_copy(&[CloseReason::Agent]).0, "Stop running agent?");
        let (title, body, _, close) = close_copy(&[CloseReason::Agent, CloseReason::Unsaved]);
        assert_eq!(title, "Close with live work?");
        assert_eq!(
            body,
            "Closing loses a running agent and its pending approvals, unsaved changes."
        );
        assert_eq!(close, "Close anyway");
    }

    #[test]
    fn a_running_save_is_not_called_discarded() {
        let (title, body, ..) = close_copy(&[CloseReason::Saving]);
        assert_eq!(title, "Close while saving?");
        assert!(body.starts_with("The save goes on after closing."), "{body}");
    }
}

#[cfg(test)]
mod update_restart_tests {
    use super::restart_title;

    #[test]
    fn restart_title_joins_reasons() {
        let reasons = ["2 agents are working".to_string(), "a query is running".to_string()];
        assert_eq!(
            restart_title(&reasons),
            "2 agents are working, a query is running. Restart anyway?"
        );
        assert_eq!(
            restart_title(&["a query is running".to_string()]),
            "A query is running. Restart anyway?"
        );
    }
}
