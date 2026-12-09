//! Modal dialog for executing `.sql` / `.sql.gz` files against the active database.

use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::size_label;
use manta_app::import::ImportFileKind;
use manta_app::import::dialog::ImportSqlModel;
use manta_app::import::run::SqlImportRequest;
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::components::{danger_button, ghost_button, kbd, primary_button};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::EnvTag;

const LABEL_W: f32 = 86.;

pub enum ImportSqlDialogEvent {
    Confirmed(SqlImportRequest, Box<ImportSqlModel>),
    ChangeFile,
    Cancelled,
}

impl EventEmitter<ImportSqlDialogEvent> for ImportSqlDialog {}

pub struct ImportSqlDialog {
    model: ImportSqlModel,
    subtitle: String,
    focus: FocusHandle,
    prod_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl ImportSqlDialog {
    pub fn new(
        model: ImportSqlModel,
        subtitle: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = model.database.clone();
        let prod_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(model.prod_confirm.clone())
        });
        let sub = cx.subscribe(&prod_input, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.model.prod_confirm = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        Self {
            model,
            subtitle,
            focus: cx.focus_handle(),
            prod_input,
            _subscriptions: vec![sub],
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Ok(req) = self.model.build_request() {
            cx.emit(ImportSqlDialogEvent::Confirmed(
                req,
                Box::new(self.model.clone()),
            ));
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(ImportSqlDialogEvent::Cancelled);
    }
}

impl Render for ImportSqlDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::ImportSql, false, false);
        let is_prod = self.model.env_tag == EnvTag::Prod;
        let can_submit = self.model.can_submit();
        let gzip = matches!(self.model.probe.kind, ImportFileKind::Sql { gzip: true });
        let badge = if gzip { "SQL · gzip" } else { "SQL" };
        let tx = self.model.single_transaction;
        let cont = self.model.continue_on_error;

        let submit_btn = if is_prod {
            danger_button("import-sql-run", "Run SQL", None)
                .size(ButtonSize::Dialog)
                .disabled(!can_submit)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)))
        } else {
            primary_button("import-sql-run", "Run SQL", None)
                .size(ButtonSize::Dialog)
                .disabled(!can_submit)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)))
        };

        let header_extra = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .truncate()
                    .child(self.subtitle.clone()),
            )
            .when(is_prod, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px_2()
                        .py(px(1.))
                        .rounded_full()
                        .border_1()
                        .border_color(with_alpha(p.danger, 0.55))
                        .bg(with_alpha(p.danger, 0.12))
                        .type_role(TypeRole::Micro)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.danger))
                        .child("PROD"),
                )
            })
            .into_any_element();

        let body = div()
            .id("import-sql-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .py_3()
            .type_role(TypeRole::Body)
                        // Source file chip
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    div()
                                        .w(ui_rem(LABEL_W))
                                        .flex_none()
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .child("Source file"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .px_2p5()
                                        .py_1()
                                        .corner_md()
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .bg(rgb(p.panel))
                                        .child(
                                            Icon::new(IconName::FileCode)
                                                .size_3p5()
                                                .text_color(rgb(p.muted)),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(mono_font(cx))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(self.model.probe.file_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.muted))
                                                .child(size_label(self.model.probe.file_size)),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_full()
                                                .border_1()
                                                .border_color(with_alpha(p.accent, 0.5))
                                                .bg(with_alpha(p.accent, 0.12))
                                                .type_role(TypeRole::Micro)
                                                .text_color(rgb(p.accent))
                                                .child(badge),
                                        )
                                        .child(div().flex_1())
                                        .child(
                                            ghost_button(
                                                "import-sql-change-file",
                                                "Change file…",
                                                None,
                                            )
                                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                                cx.emit(ImportSqlDialogEvent::ChangeFile);
                                            })),
                                        ),
                                ),
                        )
                        // SQL preview
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(if gzip {
                                            "Preview (first 30 lines, decompressed)"
                                        } else {
                                            "Preview (first 30 lines)"
                                        }),
                                )
                                .child(
                                    div()
                                        .id("import-sql-preview")
                                        .max_h(px(160.))
                                        .overflow_y_scroll()
                                        .overflow_x_scroll()
                                        .p_2p5()
                                        .corner_md()
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .bg(rgb(p.bg))
                                        .font_family(mono_font(cx))
                                        .text_size(px(mono_font_size(cx)))
                                        .child(self.model.preview_text.clone()),
                                ),
                        )
                        // Transaction toggle
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap_2p5()
                                .child(
                                    div()
                                        .w(ui_rem(LABEL_W))
                                        .flex_none()
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .child("Execution"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .id("import-sql-tx-toggle")
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .cursor_pointer()
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        this.model.set_single_transaction(
                                                            !this.model.single_transaction,
                                                        );
                                                        cx.notify();
                                                    },
                                                ))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .w(px(14.))
                                                        .h(px(14.))
                                                        .corner_sm()
                                                        .border_1()
                                                        .border_color(rgb(if tx {
                                                            p.accent_fill
                                                        } else {
                                                            p.muted
                                                        }))
                                                        .when(tx, |b| {
                                                            b.bg(rgb(p.accent_fill)).child(
                                                                Icon::new(IconName::Check)
                                                                    .size(px(10.))
                                                                    .text_color(rgb(p.on_accent)),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .type_role(TypeRole::Body)
                                                        .child("Wrap in a single transaction"),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.muted))
                                                .child("Dumps often contain their own BEGIN/COMMIT or DDL statements."),
                                        ),
                                ),
                        )
                        // On error
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    div()
                                        .w(ui_rem(LABEL_W))
                                        .flex_none()
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .child("On error"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .corner_md()
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .overflow_hidden()
                                        .child(
                                            MantaButton::new("import-sql-stop")
                                                .label("Stop immediately")
                                                .ghost()
                                                .selected(!cont)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        this.model.continue_on_error = false;
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                        .child(
                                            MantaButton::new("import-sql-continue")
                                                .label("Continue on error")
                                                .ghost()
                                                .selected(cont)
                                                .disabled(tx)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        this.model.continue_on_error = true;
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                ),
                        )
                        // Prod guard
                        .when(is_prod, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .px_2p5()
                                    .py_2()
                                    .corner_md()
                                    .border_1()
                                    .border_color(with_alpha(p.danger, 0.45))
                                    .bg(with_alpha(p.danger, 0.11))
                                    .type_role(TypeRole::Secondary)
                                    .child(format!(
                                        "Production database: statements will execute against \"{}\" on a dedicated connection (cross-database USE / ATTACH is blocked). Type \"{}\" to confirm.",
                                        self.model.database, self.model.database
                                    ))
                                    .child(
                                        div()
                                            .w(px(240.))
                                            .child(
                                                Input::new(&self.prod_input)
                                                    .manta_input(InputSize::Regular),
                                            ),
                                    ),
                            )
                        });

        let footer_left = kbd("Esc", cx).into_any_element();
        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("import-sql-cancel", "Cancel", None)
                    .size(ButtonSize::Dialog)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
            )
            .child(submit_btn);

        let weak = cx.entity().downgrade();
        modal_shell(
            "import-sql-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                if allow_esc {
                    weak.update(cx, |this, cx| this.cancel(cx)).ok();
                }
            },
            "Import SQL file",
            Some(header_extra),
            body,
            Some(footer_left),
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("import-sql-dialog", &self.focus)
    }
}
