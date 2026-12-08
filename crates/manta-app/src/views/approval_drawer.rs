//! Approval Review Drawer: one card per approval an agent requested with `manta mutate`
//! (agent, reason, highlighted SQL, `--preview` rows, the agent's wait state and the TTL), with
//! Approve & Run, Edit & Run and Reject. Cards dock under the requesting agent's pane when it
//! is visible, otherwise they sit in the drawer on the right of the workspace, above the
//! session history.
//!
//! The card only records the decision through [`ApprovalManager::decide`]; the bridge runs the
//! approved statement (and re-checks an edited one against the policy).

use manta_app::ui::chrome::CornerExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Editor, EditorState, Input, InputState};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, Theme};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::{
    HistoryEntry, card_actions_enabled, card_status, expiry_text, now_ms, sql_block_height,
    statement_kind_label,
};
use manta_app::ui::chrome::TypeStyleExt;
use manta_app::ui::components::{
    card, danger_button, empty_view, ghost_button, icon_button, kind_pill_colors, pill,
    primary_button,
};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::MantaError;
use manta_core::approval::{ApprovalDecision, ApprovalManager, ApprovalRecord, ApprovalState};
use manta_core::connection::{AccessMode, ConnectionConfig};
use manta_core::policy::{ExecutionIntent, check_execution};
use tokio::runtime::Handle;

use crate::views::result_grid::ResultGrid;

/// The user dismissed a finished (expired) card.
pub struct DismissCard;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    View,
    /// Edit & Run: the SQL is editable until it is run or the edit is cancelled.
    Edit,
    /// Reject: the optional note is being typed.
    Reject,
}

enum Message {
    Error(String),
    Info(String),
}

/// What the card shows and checks besides the approval record.
pub struct CardMeta {
    /// The connection's access mode, for pre-checking an edited statement.
    pub access: AccessMode,
    /// Icon of the requesting agent's kind.
    pub agent_icon: IconName,
    /// `connection/database` of the approval.
    pub location: SharedString,
}

pub struct ApprovalCard {
    record: ApprovalRecord,
    meta: CardMeta,
    editor: Entity<EditorState>,
    note: Entity<InputState>,
    preview: Option<Entity<ResultGrid>>,
    mode: Mode,
    /// A decision was sent; buttons stay disabled so a double click cannot decide twice.
    busy: bool,
    message: Option<Message>,
    approvals: ApprovalManager,
    runtime: Handle,
}

impl EventEmitter<DismissCard> for ApprovalCard {}

impl ApprovalCard {
    pub fn new(
        record: ApprovalRecord,
        meta: CardMeta,
        approvals: ApprovalManager,
        runtime: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let statement = record.request.statement.clone();
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .default_value(statement);
            editor.set_line_number(false, window, cx);
            editor
        });
        let note =
            cx.new(|cx| InputState::new(window, cx).placeholder("Note for the agent (optional)"));
        let preview = record
            .request
            .preview
            .as_ref()
            .map(|p| cx.new(|_| ResultGrid::new_compact(p.result.clone())));
        Self {
            record,
            meta,
            editor,
            note,
            preview,
            mode: Mode::View,
            busy: false,
            message: None,
            approvals,
            runtime,
        }
    }

    /// Takes the edited connection's access mode (for pre-checking an edited statement) and
    /// name (for the location line).
    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        self.meta.access = connection.access_mode;
        self.meta.location = format!(
            "{}/{}",
            connection.name, self.record.request.worktree.database
        )
        .into();
        cx.notify();
    }

    /// Takes the latest state of the approval (decision, waiters, outcome).
    pub fn set_record(&mut self, record: ApprovalRecord, cx: &mut Context<Self>) {
        if record.state != ApprovalState::Pending {
            self.mode = Mode::View;
        }
        self.record = record;
        cx.notify();
    }

    fn pending(&self) -> bool {
        self.record.state == ApprovalState::Pending
    }

    /// Whether a decision can still be made from this card (see [`card_actions_enabled`]).
    fn enabled(&self) -> bool {
        card_actions_enabled(self.busy, &self.record.state)
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled() {
            return;
        }
        self.message = None;
        if self.mode == Mode::Edit && mode != Mode::Edit {
            let original = self.record.request.statement.clone();
            self.editor
                .update(cx, |editor, cx| editor.set_value(original, window, cx));
        }
        self.mode = mode;
        match mode {
            Mode::Edit => self.editor.update(cx, |e, cx| e.focus(window, cx)),
            Mode::Reject => self.note.update(cx, |n, cx| n.focus(window, cx)),
            Mode::View => {}
        }
        cx.notify();
    }

    /// Edit & Run: refuses statements the policy would block before asking the bridge.
    fn run_edited(&mut self, cx: &mut Context<Self>) {
        let statement = self.editor.read(cx).value().trim().to_string();
        if statement.is_empty() {
            self.message = Some(Message::Error("The statement is empty".into()));
            cx.notify();
            return;
        }
        let engine = self.record.request.engine;
        if let Err(err) = check_execution(
            engine,
            self.meta.access,
            ExecutionIntent::Mutate,
            &statement,
        ) {
            self.message = Some(Message::Error(err.to_string()));
            cx.notify();
            return;
        }
        self.decide(ApprovalDecision::EditAndApprove { statement }, cx);
    }

    fn reject(&mut self, cx: &mut Context<Self>) {
        let note = self.note.read(cx).value().trim().to_string();
        let note = (!note.is_empty()).then_some(note);
        self.decide(ApprovalDecision::Reject { note }, cx);
    }

    /// Sends the decision once. A card decided elsewhere first (or whose session closed) gets a
    /// soft notice; the approval events bring the new state either way.
    fn decide(&mut self, decision: ApprovalDecision, cx: &mut Context<Self>) {
        if !self.enabled() {
            return;
        }
        self.busy = true;
        self.message = None;
        let approvals = self.approvals.clone();
        let id = self.record.request.id.clone();
        let job = self
            .runtime
            .spawn(async move { approvals.decide(&id, decision).await });
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            this.update(cx, |card, cx| {
                match outcome {
                    Ok(Ok(_)) => {}
                    Ok(Err(
                        MantaError::ApprovalNotPending(_) | MantaError::ApprovalNotFound(_),
                    )) => {
                        card.message = Some(Message::Info(
                            "This approval was already decided or its agent session closed".into(),
                        ));
                    }
                    Ok(Err(err)) => {
                        card.busy = false;
                        card.message = Some(Message::Error(err.to_string()));
                    }
                    Err(err) => {
                        card.busy = false;
                        card.message =
                            Some(Message::Error(format!("background task failed: {err}")));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Shield + "Write approval", the statement kind, the agent and its connection/database,
    /// then the TTL (pending) or × (finished) on the right.
    fn header(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let r = &self.record;
        let right = match &r.state {
            ApprovalState::Pending => div()
                .flex_none()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(expiry_text(r, now_ms()))
                .into_any_element(),
            state if state.is_terminal() => icon_button("dismiss-card", IconName::Close, "Dismiss")
                .xsmall()
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DismissCard)))
                .into_any_element(),
            _ => div().into_any_element(),
        };
        let (kind_fg, kind_bg) = kind_pill_colors(r.request.statement_kind, &p);
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                Icon::new(IconName::Shield)
                    .size(px(14.))
                    .flex_none()
                    .text_color(rgb(p.accent)),
            )
            .child(
                div()
                    .flex_none()
                    .type_role(TypeRole::SectionTitle)
                    .child("Write approval"),
            )
            .child(
                pill(
                    statement_kind_label(r.request.statement_kind),
                    None,
                    kind_fg,
                    rgb(kind_bg),
                )
                .flex_none(),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(Icon::new(self.meta.agent_icon).size_3().flex_none())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(format!("{} · {}", r.request.agent_name, self.meta.location)),
                    ),
            )
            .child(right)
    }

    /// Reject (danger outline), Edit & Run (ghost) and Approve & Run (primary); while editing,
    /// Run edited statement + Cancel; while rejecting, the note + Reject + Cancel. Every button
    /// is disabled once a decision was sent.
    fn actions(&self, cx: &mut Context<Self>) -> Div {
        let off = !self.enabled();
        let row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2();
        match self.mode {
            Mode::View => row
                .child(
                    danger_button("reject", "Reject", None)
                        .disabled(off)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.set_mode(Mode::Reject, window, cx)
                        })),
                )
                .child(
                    ghost_button("edit", "Edit & Run", Some(IconName::FileCode))
                        .disabled(off)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.set_mode(Mode::Edit, window, cx)
                        })),
                )
                .child(
                    primary_button("approve", "Approve & Run", Some(IconName::Play))
                        .disabled(off)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.decide(ApprovalDecision::Approve, cx)
                        })),
                ),
            Mode::Edit => row.child(cancel_button(off, cx)).child(
                primary_button("run-edited", "Run edited statement", Some(IconName::Play))
                    .disabled(off)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.run_edited(cx))),
            ),
            Mode::Reject => row
                .child(
                    div()
                        .w_full()
                        .child(Input::new(&self.note).small().disabled(off)),
                )
                .child(cancel_button(off, cx))
                .child(
                    danger_button("confirm-reject", "Reject", None)
                        .disabled(off)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reject(cx))),
                ),
        }
    }

    /// The statement in a mono block: the read-only SQL editor (highlighted, selectable and
    /// copyable) while viewing, editable while editing (Edit & Run).
    fn sql_block(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let editing = self.mode == Mode::Edit;
        let editor = Editor::new(&self.editor)
            .bordered(false)
            .readonly(!editing || !self.enabled());
        div()
            .corner_md()
            .border_1()
            .border_color(rgb(if editing { p.accent } else { p.border }))
            .bg(rgb(p.bg))
            .overflow_hidden()
            .child(if editing {
                editor.h(px(96.))
            } else {
                // The code editor does not size to its content, so give it the statement's
                // wrapped rows, kept between Phase 1's fixed height and a cap.
                let font = f32::from(Theme::global(cx).mono_font_size);
                editor.h(px(sql_block_height(&self.editor.read(cx).value(), font)))
            })
    }
}

fn cancel_button(disabled: bool, cx: &mut Context<ApprovalCard>) -> Button {
    ghost_button("cancel-mode", "Cancel", None)
        .disabled(disabled)
        .on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.set_mode(Mode::View, window, cx)),
        )
}

fn status_color(p: &Palette, record: &ApprovalRecord) -> u32 {
    match &record.state {
        ApprovalState::Pending if record.active_waiters > 0 => p.warning,
        ApprovalState::Executed { .. } => p.success,
        ApprovalState::Failed { .. } | ApprovalState::Rejected { .. } => p.danger,
        _ => p.muted,
    }
}

impl Render for ApprovalCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let r = &self.record;
        let pending = self.pending();
        let expired = r.state == ApprovalState::Expired;
        let status = card_status(r, now_ms());
        let color = status_color(&p, r);
        let preview = r.request.preview.as_ref().map(|p| p.query.clone());
        let reason = r.request.reason.clone();
        let status_line = div()
            .flex()
            .items_center()
            .gap_1p5()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(color))
            .child(div().flex_none().size(px(7.)).rounded_full().bg(rgb(color)))
            .child(status);
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2p5()
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(reason),
            )
            .child(self.sql_block(cx))
            .when_some(preview, |d, query| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .truncate()
                        .child(format!("Preview: {query}")),
                )
            })
            .when_some(self.preview.clone(), |d, grid| {
                d.child(
                    div()
                        .h(px(140.))
                        .corner_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(grid),
                )
            })
            .when_some(self.message.as_ref(), |d, message| {
                let (text, color) = match message {
                    Message::Error(text) => (text.clone(), p.danger),
                    Message::Info(text) => (text.clone(), p.muted),
                };
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(color))
                        .child(text),
                )
            });
        // Viewing: status left, buttons right (wrapping under it when narrow). Editing or
        // rejecting: the status, then the mode's own row.
        let footer = if pending && self.mode == Mode::View {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(status_line)
                .child(div().flex_1())
                .child(self.actions(cx))
        } else if pending {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(status_line)
                .child(self.actions(cx))
        } else {
            status_line
        };
        card(cx)
            .flex()
            .flex_col()
            .flex_none()
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| {
                if this.mode != Mode::View {
                    this.mode = Mode::View;
                    this.message = None;
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .when(pending, |d| d.border_color(with_alpha(p.accent, 0.45)))
            .when(expired, |d| d.opacity(0.5))
            .child(self.header(cx))
            .child(body.child(footer))
    }
}

/// Cards in a scrollable column (docked under an agent pane or inside the drawer).
pub fn card_stack(id: impl Into<ElementId>, cards: Vec<Entity<ApprovalCard>>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_2p5()
        .p_2p5()
        .overflow_y_scroll()
        .children(cards)
}

/// Approvals body hosted inside `RightDock`: cards that are not docked under a visible agent
/// pane, then the collapsible session history (newest first; entries still shown on a card are
/// left out).
pub fn content(
    cx: &App,
    cards: Vec<Entity<ApprovalCard>>,
    empty_text: &'static str,
    history: Vec<&HistoryEntry>,
    history_open: bool,
    on_toggle_history: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let p = palette(cx);
    let toggle = div()
        .id("toggle-history")
        .flex()
        .items_center()
        .gap_1()
        .px_3()
        .py_1p5()
        .border_t_1()
        .border_color(rgb(p.border))
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.muted))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        .on_click(on_toggle_history)
        .child(
            Icon::new(if history_open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size_3(),
        )
        .child(format!("Session history ({})", history.len()));
    let body = if cards.is_empty() {
        div()
            .flex_1()
            .min_h_0()
            .child(empty_view(IconName::ShieldCheck, empty_text, cx))
            .into_any_element()
    } else {
        card_stack("drawer-cards", cards)
            .flex_1()
            .min_h_0()
            .into_any_element()
    };
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(body)
        .child(toggle)
        .when(history_open, |d| {
            d.child(
                div()
                    .id("session-history")
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .children(history.into_iter().rev().map(|e| history_row(cx, e))),
            )
        })
}

fn history_row(cx: &App, entry: &HistoryEntry) -> Div {
    let p = palette(cx);
    let color = if entry.outcome.starts_with('✓') || entry.outcome.starts_with("executed") {
        p.success
    } else if entry.outcome.starts_with('✗') || entry.outcome.starts_with("failed") {
        p.danger
    } else {
        p.muted
    };
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .px_3()
        .py_1p5()
        .border_t_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(color))
                .child(div().flex_none().size(px(6.)).rounded_full().bg(rgb(color)))
                .child(div().min_w_0().truncate().child(entry.outcome.clone())),
        )
        .child(
            div()
                .text_size(px(mono_font_size(cx)))
                .font_family(mono_font(cx))
                .truncate()
                .child(entry.statement.clone()),
        )
}
