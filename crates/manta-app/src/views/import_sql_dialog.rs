//! Modal dialog for executing `.sql` / `.sql.gz` files against the active database.

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::size_label;
use manta_app::import::ImportFileKind;
use manta_app::import::dialog::ImportSqlModel;
use manta_app::import::run::SqlImportRequest;
use manta_app::ui::components::{danger_button, ghost_button, kbd, primary_button};
use manta_app::ui::shortcuts::{CloseOverlay, swallow_app_shortcuts};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_core::connection::EnvTag;

const WIDTH: f32 = 600.;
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let is_prod = self.model.env_tag == EnvTag::Prod;
        let can_submit = self.model.can_submit();
        let gzip = matches!(self.model.probe.kind, ImportFileKind::Sql { gzip: true });
        let badge = if gzip { "SQL · gzip" } else { "SQL" };
        let tx = self.model.single_transaction;
        let cont = self.model.continue_on_error;

        let submit_btn = if is_prod {
            danger_button("import-sql-run", "Run SQL", None)
                .disabled(!can_submit)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)))
        } else {
            primary_button("import-sql-run", "Run SQL", None)
                .disabled(!can_submit)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)))
        };

        let scrim = with_alpha(
            if p.bg < 0x808080 { 0x000000 } else { 0x14141e },
            if p.bg < 0x808080 { 0.50 } else { 0.28 },
        );

        swallow_app_shortcuts(
            div()
                .id("import-sql-scrim")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_start()
                .justify_center()
                .pt(px(36.))
                .pb(px(24.))
                .bg(scrim)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
        )
        .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.cancel(cx)))
        .on_action(cx.listener(|this, _: &Escape, _, cx| this.cancel(cx)))
        .child(
            div()
                .id("import-sql-dialog")
                .track_focus(&self.focus)
                .focus_trap("import-sql-dialog", &self.focus)
                .w(px(WIDTH))
                .max_w(relative(0.94))
                .max_h(relative(0.86))
                .flex()
                .flex_col()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(p.popover_border))
                .bg(rgb(p.popover))
                .shadow_xl()
                .text_size(px(12.))
                .text_color(rgb(p.text))
                .on_click(|_, _, cx| cx.stop_propagation())
                // Header
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Import SQL file"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(self.subtitle.clone()),
                                ),
                        )
                        .when(is_prod, |d| {
                            d.child(
                                div()
                                    .px_2()
                                    .py(px(1.))
                                    .rounded(px(99.))
                                    .border_1()
                                    .border_color(with_alpha(p.danger, 0.55))
                                    .bg(with_alpha(p.danger, 0.12))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.danger))
                                    .child("PROD"),
                            )
                        }),
                )
                // Body
                .child(
                    div()
                        .id("import-sql-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .px_4()
                        .py_3()
                        // Source file chip
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    div()
                                        .w(px(LABEL_W))
                                        .flex_none()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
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
                                        .rounded(px(6.))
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
                                                .text_xs()
                                                .text_color(rgb(p.muted))
                                                .child(size_label(self.model.probe.file_size)),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(99.))
                                                .border_1()
                                                .border_color(with_alpha(p.accent, 0.5))
                                                .bg(with_alpha(p.accent, 0.12))
                                                .text_size(px(10.))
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
                                            .xsmall()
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
                                        .text_size(px(11.))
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
                                        .rounded(px(7.))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .bg(rgb(p.bg))
                                        .font_family(mono_font(cx))
                                        .text_size(px(11.))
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
                                        .w(px(LABEL_W))
                                        .flex_none()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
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
                                                        .rounded(px(3.))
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
                                                        .text_xs()
                                                        .child("Wrap in a single transaction"),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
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
                                        .w(px(LABEL_W))
                                        .flex_none()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
                                        .child("On error"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .rounded(px(7.))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .overflow_hidden()
                                        .child(
                                            Button::new("import-sql-stop")
                                                .label("Stop immediately")
                                                .small()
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
                                            Button::new("import-sql-continue")
                                                .label("Continue on error")
                                                .small()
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
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(with_alpha(p.danger, 0.45))
                                    .bg(with_alpha(p.danger, 0.11))
                                    .text_xs()
                                    .child(format!(
                                        "Production database: statements will execute against \"{}\" on a dedicated connection (cross-database USE / ATTACH is blocked). Type \"{}\" to confirm.",
                                        self.model.database, self.model.database
                                    ))
                                    .child(
                                        div()
                                            .w(px(240.))
                                            .child(Input::new(&self.prod_input).small()),
                                    ),
                            )
                        }),
                )
                // Footer
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2p5()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(kbd("Esc", cx))
                        .child(div().flex_1())
                        .child(
                            ghost_button("import-sql-cancel", "Cancel", None)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                        )
                        .child(submit_btn),
                ),
        )
    }
}
