//! Approval Review Drawer & Docked Approval Sheet: one card per approval an agent requested
//! with `manta mutate` (agent, reason, highlighted SQL, `--preview` rows, single priority wait
//! or expiry status), with Approve & Run, Edit & Run and Reject. Cards dock full-bleed under
//! the requesting agent's pane when it is visible, otherwise they sit in `RightDock::Approvals`,
//! while off-tab/external-MCP approvals also surface in a slim floating toast.
//!
//! The card only records the decision through [`ApprovalManager::decide`]; the bridge runs the
//! approved statement (and re-checks an edited one against the policy).

use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Editor, EditorState, Escape, Input, InputState};
use gpui_kit::component::{Icon, Theme};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::{
    ApprovalRisk, HistoryEntry, OffScreenToastSummary, approval_strip_text, card_actions_enabled,
    card_status, classify_approval_risk, docked_preview_height, docked_preview_label,
    docked_sql_height, now_ms, outcome_text, sql_block_height,
};
use manta_app::ui::brand::IconRef;
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt};
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, InputSize, MantaInputExt as _, card, composite, danger_button, empty_view,
    ghost_button, icon_button, logo_or, pill, primary_button,
};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::MantaError;
use manta_core::approval::{ApprovalDecision, ApprovalManager, ApprovalRecord, ApprovalState};
use manta_core::connection::{AccessMode, ConnectionConfig, EnvTag};
use manta_core::policy::{ExecutionIntent, check_execution};
use tokio::runtime::Handle;

use crate::views::result_grid::{ResultGrid, grid_metrics};

/// The user dismissed a finished (expired) card.
pub struct DismissCard;

/// Presentation mode of an [`ApprovalCard`], set by `Shell::sync_approval_sheets` before render.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum CardPresentation {
    #[default]
    Drawer,
    Docked {
        wide: bool,
        max_h_px: u16,
        index: usize,
        total: usize,
        /// The approval targets another worktree than the asking agent's tab.
        foreign: bool,
    },
}

/// Sheet chrome actions emitted by a docked [`ApprovalCard`] for `Shell` to handle.
pub enum SheetAction {
    Collapse,
    StepPager(isize),
}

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
    /// Environment tag of the connection (`Local`, `Staging`, `Prod`) for risk framing.
    pub env_tag: EnvTag,
    /// Icon of the requesting agent's kind.
    pub agent_icon: IconRef,
    /// `connection/database` of the approval.
    pub location: SharedString,
}

pub struct ApprovalCard {
    record: ApprovalRecord,
    meta: CardMeta,
    presentation: CardPresentation,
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
impl EventEmitter<SheetAction> for ApprovalCard {}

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
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Note for the agent (optional)")));
        let preview = record
            .request
            .preview
            .as_ref()
            .map(|p| cx.new(|_| ResultGrid::new_compact(p.result.clone())));
        Self {
            record,
            meta,
            presentation: CardPresentation::Drawer,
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

    /// Updates how this card will paint in the upcoming frame. Does not call `cx.notify()`, so it
    /// is safe to invoke from `Shell::render`.
    pub fn set_presentation(&mut self, presentation: CardPresentation) {
        self.presentation = presentation;
    }

    /// Takes the edited connection's access mode, environment tag, and name.
    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        self.meta.access = connection.access_mode;
        self.meta.env_tag = connection.env_tag;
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
            self.message = Some(Message::Error(tr("The statement is empty").into()));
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
                            tr("This approval was already decided or its agent session closed").into(),
                        ));
                    }
                    Ok(Err(err)) => {
                        card.busy = false;
                        card.message = Some(Message::Error(err.to_string()));
                    }
                    Err(err) => {
                        card.busy = false;
                        card.message =
                            Some(Message::Error(trf!("background task failed: {err}", err = err)));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn risk(&self) -> ApprovalRisk {
        classify_approval_risk(&self.record.request, self.meta.env_tag)
    }

    /// Drawer card header: top row with shield + truncatable title + verb/PROD pills + terminal ×
    /// dismiss button (never clips in a 280–320px RightDock), second line with agent & location.
    fn drawer_header(&self, risk: &ApprovalRisk, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let r = &self.record;
        let accent = if risk.high_risk { p.danger } else { p.accent };
        let right = match &r.state {
            state if state.is_terminal() => icon_button("dismiss-card", IconName::Close, tr("Dismiss"))
                .size(ButtonSize::IconSm)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DismissCard)))
                .into_any_element(),
            _ => div().into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Icon::new(IconName::Shield)
                            .size(px(14.))
                            .flex_none()
                            .text_color(rgb(accent)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .type_role(TypeRole::SectionTitle)
                            .when(risk.high_risk, |d| d.text_color(rgb(p.danger)))
                            .child(risk.title()),
                    )
                    .child(verb_pill(risk, &p))
                    .when(risk.is_prod, |d| d.child(prod_pill(&p)))
                    .child(div().flex_1().min_w_0())
                    .child(right),
            )
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(logo_or(self.meta.agent_icon, 10., cx, |i| {
                        i.size_3().flex_none()
                    }))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(format!("{} · {}", r.request.agent_name, self.meta.location)),
                    ),
            )
    }

    /// Docked sheet header (no bottom divider): a sentence row — status dot, agent, "wants to
    /// run", verb pill, optional PROD pill, "on" location — with wait status, optional
    /// `‹ 1 / N ›` pager and collapse on the right. The reason sits at the top of the body.
    fn docked_header(
        &self,
        risk: &ApprovalRisk,
        index: usize,
        total: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        let accent = if risk.high_risk { p.danger } else { p.accent };
        let foreign = matches!(
            self.presentation,
            CardPresentation::Docked { foreign: true, .. }
        );
        let words = |text: &'static str, color: u32| {
            div()
                .flex_none()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(color))
                .child(text)
        };
        // The sentence clips first in narrow panes so status, pager and collapse stay visible.
        let sentence = div()
            .flex()
            .flex_1()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .size(px(6.))
                    .rounded_full()
                    .bg(rgb(accent)),
            )
            .child(
                div()
                    .flex_none()
                    .type_role(TypeRole::Control)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.text))
                    .child(self.record.request.agent_name.clone()),
            )
            .child(words(
                tr("wants to run"),
                if risk.high_risk { p.danger } else { p.muted },
            ))
            .child(verb_pill(risk, &p))
            .when(risk.is_prod, |d| d.child(prod_pill(&p)))
            .child(words(tr("on"), p.muted))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.text))
                    .child(if foreign {
                        format!("→ {}", self.meta.location).into()
                    } else {
                        self.meta.location.clone()
                    }),
            )
            .when(foreign, |d| d.child(foreign_pill(&p)));
        let top = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(sentence)
            .child(self.status_line(cx).flex_none())
            .when(total > 1, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_0p5()
                        .child(
                            icon_button(
                                "sheet-pager-prev",
                                IconName::ChevronLeft,
                                tr("Previous approval"),
                            )
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(SheetAction::StepPager(-1))
                            })),
                        )
                        .child(
                            div()
                                .px_1()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(format!("{} / {total}", index + 1)),
                        )
                        .child(
                            icon_button(
                                "sheet-pager-next",
                                IconName::ChevronRight,
                                tr("Next approval"),
                            )
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(SheetAction::StepPager(1))
                            })),
                        ),
                )
            })
            .child(
                icon_button("sheet-collapse", IconName::ChevronDown, tr("Collapse"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SheetAction::Collapse)
                    })),
            );
        top.flex_none().px_3().pt_2().pb_1()
    }

    /// Reject, Edit / Edit & Run, and Approve & Run (solid accent or solid danger on high-risk);
    /// while editing, Cancel + Run edited statement; while rejecting, note input + Cancel + Reject.
    fn actions(&self, risk: &ApprovalRisk, docked: bool, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let off = !self.enabled();
        let size = ButtonSize::Regular;
        let row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_1p5();
        match self.mode {
            Mode::View => {
                let reject_btn = if docked {
                    MantaButton::new("reject")
                        .label(tr("Reject"))
                        .ghost()
                        .outline()
                        .size(size)
                        .text_color(rgb(p.danger))
                } else {
                    danger_button("reject", tr("Reject"), None).size(size)
                };
                let edit_btn = if docked {
                    ghost_button("edit", tr("Edit"), Some(IconName::FileCode))
                        .outline()
                        .size(size)
                } else {
                    ghost_button("edit", tr("Edit & Run"), Some(IconName::FileCode)).size(size)
                };
                let approve_btn = approve_button("approve", risk.approve_label(), risk.high_risk, size);
                row.child(reject_btn.disabled(off).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.set_mode(Mode::Reject, window, cx),
                )))
                .child(edit_btn.disabled(off).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.set_mode(Mode::Edit, window, cx),
                )))
                .child(approve_btn.disabled(off).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| this.decide(ApprovalDecision::Approve, cx),
                )))
            }
            Mode::Edit => row.child(cancel_button(off, size, cx)).child(
                approve_button("run-edited", tr("Run edited statement"), risk.high_risk, size)
                    .disabled(off)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.run_edited(cx))),
            ),
            Mode::Reject => row
                .child(
                    div().w_full().child(
                        Input::new(&self.note)
                            .manta_input(InputSize::Regular)
                            .disabled(off),
                    ),
                )
                .child(cancel_button(off, size, cx))
                .child(
                    danger_button("confirm-reject", tr("Reject"), None)
                        .size(size)
                        .disabled(off)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reject(cx))),
                ),
        }
    }

    /// The statement in a mono block: read-only highlighted SQL while viewing, editable while
    /// editing (`Edit & Run`). Uses content-fit sizing in docked mode and drawer floor in drawer.
    fn sql_block(&self, docked: bool, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let editing = self.mode == Mode::Edit;
        let editor = Editor::new(&self.editor)
            .bordered(false)
            .readonly(!editing || !self.enabled());
        let height = if editing {
            96.
        } else {
            let font = f32::from(Theme::global(cx).mono_font_size);
            let sql = self.editor.read(cx).value();
            if docked {
                docked_sql_height(&sql, font)
            } else {
                sql_block_height(&sql, font)
            }
        };
        div()
            .corner_md()
            .border_1()
            .border_color(rgb(if editing { p.accent } else { p.border }))
            .bg(rgb(p.bg))
            .overflow_hidden()
            .child(editor.h(px(height)))
    }

    fn message_banner(&self, cx: &App) -> Option<Div> {
        let p = palette(cx);
        self.message.as_ref().map(|message| {
            let (text, color) = match message {
                Message::Error(text) => (text.clone(), p.danger),
                Message::Info(text) => (text.clone(), p.muted),
            };
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(color))
                .child(text)
        })
    }

    fn status_line(&self, cx: &App) -> Div {
        let p = palette(cx);
        let status = card_status(&self.record, now_ms());
        let color = status_color(&p, &self.record);
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(color))
            .child(div().flex_none().size(px(6.)).rounded_full().bg(rgb(color)))
            .child(status)
    }

    fn render_drawer(&self, risk: &ApprovalRisk, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = palette(cx);
        let r = &self.record;
        let pending = self.pending();
        let expired = r.state == ApprovalState::Expired;
        let preview_query = r.request.preview.as_ref().map(|p| p.query.clone());
        let reason = r.request.reason.clone();
        let status_line = self.status_line(cx);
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
            .child(self.sql_block(false, cx))
            .when_some(preview_query, |d, query| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .truncate()
                        .child(trf!("Preview: {query}", query = query)),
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
            .children(self.message_banner(cx));
        let footer = if pending && self.mode == Mode::View {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(status_line)
                .child(div().flex_1())
                .child(self.actions(risk, false, cx))
        } else if pending {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(status_line)
                .child(self.actions(risk, false, cx))
        } else {
            status_line
        };
        let border_color = if risk.high_risk {
            with_alpha(p.danger, 0.55)
        } else {
            with_alpha(p.accent, 0.45)
        };
        card(cx)
            .id(SharedString::from(format!("drawer-card-{}", r.request.id)))
            .flex()
            .flex_col()
            .flex_none()
            .overflow_hidden()
            .when(pending, |d| d.border_color(border_color))
            .when(expired, |d| d.opacity(0.5))
            .child(self.drawer_header(risk, cx))
            .child(body.child(footer))
    }

    fn render_docked(
        &self,
        risk: &ApprovalRisk,
        wide: bool,
        max_h_px: u16,
        index: usize,
        total: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = palette(cx);
        let r = &self.record;
        let pending = self.pending();
        let top_hairline = if risk.high_risk { p.danger } else { p.accent };
        let reason = r.request.reason.trim().to_string();
        let preview_rows = r
            .request
            .preview
            .as_ref()
            .map(|pr| (pr.result.rows.len(), pr.result.truncated));
        // Side by side, both blocks stretch to the taller one; stacked, each keeps its own height.
        let side_by_side = wide && self.mode == Mode::View && self.preview.is_some();
        let section = |label: String, block: Div| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w_0()
                .when(side_by_side, |d| d.flex_1())
                .child(
                    div()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(label),
                )
                .child(block)
        };
        let m = grid_metrics(cx);
        let preview_pane = self
            .preview
            .clone()
            .zip(preview_rows)
            .map(|(grid, (rows, cut))| {
                let h = px(docked_preview_height(rows, m.header_height, m.row_height));
                section(
                    docked_preview_label(rows, cut),
                    div()
                        // Grows to match a taller SQL block; the row measures its basis, not
                        // the list's full height, so long previews scroll inside.
                        .when(side_by_side, |d| d.flex_grow(1.).flex_basis(h))
                        .when(!side_by_side, |d| d.h(h))
                        .corner_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.bg))
                        .child(grid),
                )
            });
        let sql_pane = section(
            "SQL".into(),
            self.sql_block(true, cx)
                .when(side_by_side, |d| d.flex_grow(1.)),
        );
        let content = div()
            .flex()
            .gap_2()
            .when(!side_by_side, |d| d.flex_col())
            .child(sql_pane)
            .children(preview_pane);
        let body = div()
            .id(SharedString::from(format!(
                "docked-sheet-body-{}",
                r.request.id
            )))
            .flex_1()
            .min_h_0()
            .px_3()
            .py_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1p5()
            .when(!reason.is_empty(), |d| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(with_alpha(p.text, 0.8))
                        .child(reason),
                )
            })
            .child(content)
            .children(self.message_banner(cx));
        // Status lives in the header, so the footer is only the actions, right under the content.
        let footer = if pending {
            self.actions(risk, true, cx)
                .flex_none()
                .px_3()
                .pt_2()
                .pb_2()
        } else {
            div().flex_none().h_2()
        };
        div()
            .id(SharedString::from(format!("docked-sheet-{}", r.request.id)))
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .max_h(px(f32::from(max_h_px)))
            .overflow_hidden()
            .bg(rgb(p.panel))
            .border_t_2()
            .border_color(rgb(top_hairline))
            .child(self.docked_header(risk, index, total, cx))
            .child(body)
            .child(footer)
    }

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::View {
            if self.mode == Mode::Edit {
                let original = self.record.request.statement.clone();
                self.editor
                    .update(cx, |editor, cx| editor.set_value(original, window, cx));
            }
            self.mode = Mode::View;
            self.message = None;
            cx.notify();
        } else {
            cx.propagate();
        }
    }
}

fn verb_pill(risk: &ApprovalRisk, p: &Palette) -> Div {
    let fg = if risk.high_risk { p.danger } else { p.accent };
    let bg = composite(fg, ACCESS_PILL_ALPHA, p.panel);
    pill(risk.verb.clone(), None, fg, rgb(bg)).flex_none()
}

fn prod_pill(p: &Palette) -> Div {
    let bg = composite(p.danger, 0.16, p.panel);
    pill("PROD", None, p.danger, rgb(bg))
        .font_weight(FontWeight::SEMIBOLD)
        .flex_none()
}

fn foreign_pill(p: &Palette) -> Div {
    let bg = composite(p.warning, 0.16, p.panel);
    pill(tr("not this tab's database"), None, p.warning, rgb(bg)).flex_none()
}

fn approve_button(
    id: impl Into<ElementId>,
    label: &'static str,
    high_risk: bool,
    size: ButtonSize,
) -> MantaButton {
    if high_risk {
        MantaButton::new(id)
            .label(label)
            .icon(Icon::new(IconName::Play))
            .danger()
            .size(size)
    } else {
        primary_button(id, label, Some(IconName::Play)).size(size)
    }
}

fn cancel_button(disabled: bool, size: ButtonSize, cx: &mut Context<ApprovalCard>) -> MantaButton {
    ghost_button("cancel-mode", tr("Cancel"), None)
        .size(size)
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
        let risk = self.risk();
        let el = match self.presentation {
            CardPresentation::Drawer => self.render_drawer(&risk, cx),
            CardPresentation::Docked {
                wide,
                max_h_px,
                index,
                total,
                ..
            } => self.render_docked(&risk, wide, max_h_px, index, total, cx),
        };
        el.on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
            this.handle_escape(window, cx);
        }))
        .on_action(cx.listener(|this, _: &Escape, window, cx| {
            this.handle_escape(window, cx);
        }))
    }
}

/// Collapsed 1-line docked bar shown below an agent terminal when the user minimized its sheet.
pub fn collapsed_docked_bar(
    record: &ApprovalRecord,
    env_tag: EnvTag,
    total_waiting: usize,
    on_expand: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let p = palette(cx);
    let risk = classify_approval_risk(&record.request, env_tag);
    let accent = if risk.high_risk { p.danger } else { p.accent };
    let status = card_status(record, now_ms());
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h(px(36.))
        .px_3()
        .w_full()
        .bg(rgb(p.panel))
        .border_t_2()
        .border_color(rgb(accent))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(rgb(accent)))
        .child(
            div()
                .flex_none()
                .type_role(TypeRole::Secondary)
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if risk.high_risk { p.danger } else { p.text }))
                .child(tr("Approval waiting")),
        )
        .child(verb_pill(&risk, &p))
        .when(risk.is_prod, |d| d.child(prod_pill(&p)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(mono_font(cx))
                .text_size(px(mono_font_size(cx) - 1.))
                .text_color(rgb(p.muted))
                .child(approval_strip_text(&record.request)),
        )
        .child(
            div()
                .flex_none()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(status_color(&p, record)))
                .child(status),
        )
        .when(total_waiting > 1, |d| {
            d.child(
                div()
                    .flex_none()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child(trf!("{count} waiting", count = total_waiting)),
            )
        })
        .child(
            ghost_button(
                format!("expand-sheet-{}", record.request.id),
                tr("Expand"),
                Some(IconName::ChevronUp),
            )
            .size(ButtonSize::Compact)
            .on_click(on_expand),
        )
}

/// Slim 1-line finished feedback bar shown briefly under an agent pane after decision, or until
/// dismissed when an approval expired.
pub fn finished_docked_bar(
    record: &ApprovalRecord,
    on_dismiss: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
    cx: &App,
) -> Div {
    let p = palette(cx);
    let (accent, text) = match &record.state {
        ApprovalState::Executed { result } => {
            let n = result.rows_affected;
            (
                p.success,
                if n == 1 {
                    tr("✓ Approved & executed · 1 row affected").to_string()
                } else {
                    trf!("✓ Approved & executed · {count} rows affected", count = n)
                },
            )
        }
        ApprovalState::Failed { .. } => (p.danger, outcome_text(&record.state)),
        ApprovalState::Expired => (p.muted, tr("Approval expired").to_string()),
        _ => (p.muted, outcome_text(&record.state)),
    };
    let text_color = match &record.state {
        ApprovalState::Executed { .. } => p.success,
        ApprovalState::Failed { .. } => p.danger,
        _ => p.muted,
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .min_h(px(32.))
        .px_3()
        .py_1()
        .w_full()
        .bg(rgb(p.panel))
        .border_t_2()
        .border_color(rgb(accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(text_color))
                .child(text),
        )
        .when_some(on_dismiss, |d, dismiss| {
            d.child(
                icon_button(
                    format!("dismiss-finished-{}", record.request.id),
                    IconName::Close,
                    tr("Dismiss"),
                )
                .size(ButtonSize::IconSm)
                .on_click(move |ev, window, cx| dismiss(ev, window, cx)),
            )
        })
}

/// Clickable compact placeholder shown in `RightDock::Approvals` for approvals whose owning
/// agent pane is currently docked on screen (preserving GPUI's single-paint invariant).
pub fn docked_placeholder_row(
    record: &ApprovalRecord,
    env_tag: EnvTag,
    agent_icon: IconRef,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let p = palette(cx);
    let risk = classify_approval_risk(&record.request, env_tag);
    let border = if risk.high_risk {
        with_alpha(p.danger, 0.45)
    } else {
        rgb(p.border).into()
    };
    div()
        .id(SharedString::from(format!(
            "docked-placeholder-{}",
            record.request.id
        )))
        .flex()
        .flex_col()
        .gap_1()
        .px_2p5()
        .py_2()
        .corner_md()
        .border_1()
        .border_color(border)
        .bg(rgb(p.panel))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        .on_click(on_click)
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(logo_or(agent_icon, 12., cx, |i| {
                    i.size_3().flex_none().text_color(rgb(p.muted))
                }))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .type_role(TypeRole::Secondary)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(record.request.agent_name.clone()),
                )
                .child(verb_pill(&risk, &p))
                .when(risk.is_prod, |d| d.child(prod_pill(&p)))
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(tr("Shown below agent chat")),
                ),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(mono_font(cx))
                .text_size(px(mono_font_size(cx) - 1.))
                .text_color(rgb(p.muted))
                .child(approval_strip_text(&record.request)),
        )
}

/// Floating bottom-right workspace toast alerting off-tab or external-MCP pending approvals.
pub fn offscreen_toast(
    summary: &OffScreenToastSummary<'_>,
    env_tag: EnvTag,
    bottom_offset_px: f32,
    on_review: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let p = palette(cx);
    let record = summary.primary;
    let risk = classify_approval_risk(&record.request, env_tag);
    let high_risk = summary.any_high_risk || risk.high_risk;
    let accent = if high_risk { p.danger } else { p.accent };
    let border: Hsla = if high_risk {
        rgb(p.danger).into()
    } else {
        with_alpha(p.accent, 0.7).into()
    };
    let review_btn = if high_risk {
        MantaButton::new("offscreen-toast-review")
            .label(tr("Review"))
            .danger()
            .size(ButtonSize::Compact)
    } else {
        primary_button("offscreen-toast-review", tr("Review"), None).size(ButtonSize::Compact)
    };
    div()
        .id("offscreen-approval-toast")
        .occlude()
        .absolute()
        .right(px(14.))
        .bottom(px(bottom_offset_px))
        .max_w(px(500.))
        .px_2p5()
        .py_1p5()
        .corner_md()
        .bg(rgb(p.popover))
        .border_1()
        .border_color(border)
        .shadow_lg()
        .flex()
        .items_center()
        .gap_2()
        .child(div().flex_none().size(px(6.)).rounded_full().bg(rgb(accent)))
        .child(
            div()
                .flex_none()
                .type_role(TypeRole::Secondary)
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child(record.request.agent_name.clone()),
        )
        .child(verb_pill(&risk, &p))
        .when(risk.is_prod, |d| d.child(prod_pill(&p)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(mono_font(cx))
                .text_size(px(mono_font_size(cx) - 1.))
                .text_color(rgb(p.muted))
                .child(approval_strip_text(&record.request)),
        )
        .when(summary.extra_count > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .px_1p5()
                    .py_0p5()
                    .rounded_full()
                    .bg(with_alpha(accent, 0.15))
                    .text_color(rgb(accent))
                    .type_role(TypeRole::Micro)
                    .child(format!("+{}", summary.extra_count)),
            )
        })
        .child(review_btn.on_click(on_review))
        .child(
            icon_button("offscreen-toast-dismiss", IconName::Close, tr("Dismiss"))
                .size(ButtonSize::IconSm)
                .on_click(on_dismiss),
        )
}

/// Approvals body hosted inside the right panel: every pending item (live card or clickable
/// docked placeholder; the `highlighted` one with a 2px accent border), or `empty_text`.
pub fn content(
    cx: &App,
    items: Vec<(String, AnyElement)>,
    highlighted: Option<&str>,
    scroll: &ScrollHandle,
    empty_text: &'static str,
) -> Div {
    let p = palette(cx);
    let body = if items.is_empty() {
        div()
            .flex_1()
            .min_h_0()
            .child(empty_view(IconName::ShieldCheck, empty_text, cx))
            .into_any_element()
    } else {
        div()
            .id("drawer-cards")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2p5()
            .p_2p5()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .children(items.into_iter().map(|(id, item)| {
                let on = highlighted == Some(id.as_str());
                div()
                    .corner_md()
                    .border_2()
                    .border_color(if on {
                        rgb(p.accent).into()
                    } else {
                        transparent_black()
                    })
                    .child(item)
            }))
            .into_any_element()
    };
    div().flex_1().min_h_0().flex().flex_col().child(body)
}

/// The History panel body: `history` newest first, or a note when empty.
pub fn history_list(history: &[&HistoryEntry], cx: &App) -> Div {
    let body = if history.is_empty() {
        div()
            .flex_1()
            .min_h_0()
            .child(empty_view(IconName::Bot, tr("No agent activity yet"), cx))
            .into_any_element()
    } else {
        div()
            .id("session-history")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .children(history.iter().rev().map(|e| history_row(cx, e)))
            .into_any_element()
    };
    div().flex_1().min_h_0().flex().flex_col().child(body)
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
