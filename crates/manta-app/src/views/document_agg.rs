//! Aggregations sub-tab renderer (ordered stage cards, templates, live per-stage preview)
//! for `DocumentView`.

use manta_app::i18n::tr;
use manta_app::trf;
use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::document::agg::{AGG_STAGE_TEMPLATES, PipelineState};
use manta_app::document::table::flatten_document_page;
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::{
    CornerExt as _, TypeStyleExt as _, empty_state, prod_safety_strip, ui_rem,
};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, checkbox_sized, danger_button, ghost_button, icon_button, pill,
    primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::EnvTag;
use manta_core::driver::QueryResult;

use crate::views::document_tree::render_readonly_bson_tree;
use crate::views::document_view::DocumentView;

/// Mutable UI state for the `Aggregations` sub-tab of [`DocumentView`].
pub struct AggSubTabState {
    pub pipeline: PipelineState,
    pub stage_inputs: HashMap<u64, Entity<TextareaState>>,
    pub stage_subs: HashMap<u64, Subscription>,
    pub preview_stage_idx: Option<usize>,
    pub preview_loading: bool,
    pub preview_result: Option<QueryResult>,
    pub preview_error: Option<String>,
    pub preview_is_full_run: bool,
    pub preview_collapsed: HashSet<String>,
    pub import_open: bool,
    pub import_input: Entity<TextareaState>,
    pub import_error: Option<String>,
    pub template_picker_open: bool,
    pub confirm_write_open: bool,
    pub write_confirm_input: Entity<InputState>,
    pub _write_confirm_sub: Subscription,
}

impl AggSubTabState {
    pub fn new(window: &mut Window, cx: &mut Context<DocumentView>) -> Self {
        let import_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(r#"[ { "$match": { "status": "active" } }, { "$limit": 20 } ]"#)
        });
        let write_confirm_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Type collection name to confirm"))
        });
        let write_confirm_sub =
            cx.subscribe(&write_confirm_input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
        Self {
            pipeline: PipelineState::new(),
            stage_inputs: HashMap::new(),
            stage_subs: HashMap::new(),
            preview_stage_idx: None,
            preview_loading: false,
            preview_result: None,
            preview_error: None,
            preview_is_full_run: false,
            preview_collapsed: HashSet::new(),
            import_open: false,
            import_input,
            import_error: None,
            template_picker_open: false,
            confirm_write_open: false,
            write_confirm_input,
            _write_confirm_sub: write_confirm_sub,
        }
    }
}

/// Renders the `Aggregations` sub-tab for `DocumentView`.
pub fn render_agg_tab(
    view: &DocumentView,
    cx: &mut Context<DocumentView>,
) -> AnyElement {
    let p = palette(cx);
    let mono = mono_font(cx);
    let mono_px = mono_font_size(cx);
    let state = view.agg_state();
    let read_only = view.is_read_only();
    let env_tag = view.env_tag();
    let object = view.object().to_string();
    let has_write = state.pipeline.has_write_stage();
    let has_stages = !state.pipeline.stages.is_empty();

    let run_btn = if has_write {
        danger_button(
            "doc-agg-run",
            if state.preview_loading && state.preview_is_full_run {
                tr("Running…")
            } else {
                tr("Run Pipeline (Write)")
            },
            Some(IconName::Play),
        )
        .disabled(read_only || !has_stages || state.preview_loading)
        .when(read_only, |b| {
            b.tooltip(tr("Read-only connection: $out / $merge pipelines cannot execute"))
        })
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.request_run_full_agg_pipeline(window, cx);
        }))
    } else {
        primary_button(
            "doc-agg-run",
            if state.preview_loading && state.preview_is_full_run {
                tr("Running…")
            } else {
                tr("Run Pipeline")
            },
            Some(IconName::Play),
        )
        .disabled(!has_stages || state.preview_loading)
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.request_run_full_agg_pipeline(window, cx);
        }))
    };

    let toolbar = div()
        .flex_none()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.sidebar))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    primary_button("doc-agg-add-stage", tr("Add Stage"), Some(IconName::Plus))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.toggle_agg_template_picker(cx);
                        })),
                )
                .child(
                    ghost_button("doc-agg-import", tr("Import JSON"), Some(IconName::FileUp))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.toggle_agg_import(cx);
                        })),
                )
                .child(
                    ghost_button("doc-agg-export", tr("Copy JSON"), Some(IconName::Copy))
                        .disabled(!has_stages)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.export_agg_json(cx);
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .when(has_write, |d| {
                    d.child(pill(
                        tr("Write stage ($out/$merge)"),
                        None,
                        p.warning,
                        with_alpha(p.warning, 0.16),
                    ))
                })
                .child(
                    ghost_button("doc-agg-open-query", tr("Open in Query"), Some(IconName::SquareCode))
                        .disabled(!has_stages)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.open_agg_in_query(cx);
                        })),
                )
                .child(
                    ghost_button("doc-agg-explain", tr("Explain"), Some(IconName::Search))
                        .disabled(!has_stages || has_write)
                        .when(has_write, |b| {
                            b.tooltip(tr("Explain is disabled when a write stage ($out/$merge) is enabled"))
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.explain_agg_pipeline(cx);
                        })),
                )
                .child(run_btn),
        );

    // Stage template palette bar (when toggled open or when pipeline is empty)
    let template_bar = (state.template_picker_open || !has_stages).then(|| {
        div()
            .flex_none()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                div()
                    .mr_1()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child(tr("Stage templates:")),
            )
            .children(AGG_STAGE_TEMPLATES.iter().enumerate().map(|(i, (op, _))| {
                let op_str = *op;
                ghost_button(("doc-agg-tpl", i), op_str, None).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.add_agg_stage(op_str, window, cx);
                    },
                ))
            }))
    });

    // Inline JSON import panel
    let import_panel = state.import_open.then(|| {
        div()
            .flex_none()
            .p_3()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.text))
                    .child(tr("Paste MongoDB Aggregation Pipeline JSON Array")),
            )
            .child(
                div().font_family(mono.clone()).child(
                    Textarea::new(&state.import_input)
                        .small()
                        .h(px(120.)),
                ),
            )
            .when_some(state.import_error.clone(), |d, err| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        ghost_button("doc-agg-import-cancel", tr("Cancel"), None).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_agg_import(cx);
                            }),
                        ),
                    )
                    .child(
                        primary_button("doc-agg-import-apply", tr("Import Pipeline"), None).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.apply_agg_import(window, cx);
                            }),
                        ),
                    ),
            )
    });

    // Left column: ordered stage cards
    let stages_pane: AnyElement = if !has_stages {
        empty_state(&p, tr("Pick a stage template above or import a JSON pipeline to start."))
            .into_any_element()
    } else {
        let total = state.pipeline.stages.len();
        div()
            .id("doc-agg-stages")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_2p5()
            .children(state.pipeline.stages.iter().enumerate().map(|(idx, stage)| {
                let is_write = matches!(stage.operator.as_str(), "$out" | "$merge");
                let is_previewed =
                    !state.preview_is_full_run && state.preview_stage_idx == Some(idx);
                let border_color = if is_previewed {
                    p.accent
                } else if is_write && stage.enabled {
                    p.warning
                } else {
                    p.border
                };
                let input_entity = state.stage_inputs.get(&stage.id);

                div()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(border_color))
                    .bg(rgb(p.bg))
                    .when(!stage.enabled, |d| d.opacity(0.6))
                    .overflow_hidden()
                    .child(
                        div()
                            .px_2p5()
                            .py_1p5()
                            .border_b_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.sidebar))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        checkbox_sized(
                                            Checkbox::new(("doc-agg-en", idx))
                                                .checked(stage.enabled),
                                        )
                                        .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                            this.toggle_agg_stage(idx, cx);
                                        })),
                                    )
                                    .child(
                                        div()
                                            .type_role(TypeRole::Micro)
                                            .text_color(rgb(p.muted))
                                            .child(format!("#{}", idx + 1)),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .type_role(TypeRole::Body)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(if is_write { p.warning } else { p.accent }))
                                            .child(stage.operator.clone()),
                                    )
                                    .when(is_write, |d| {
                                        d.child(pill(
                                            tr("Writes collection"),
                                            None,
                                            p.warning,
                                            with_alpha(p.warning, 0.14),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_0p5()
                                    .child(
                                        ghost_button(
                                            ("doc-agg-prev", idx),
                                            tr("Preview"),
                                            Some(IconName::Play),
                                        )
                                        .disabled(!stage.enabled || state.preview_loading)
                                        .tooltip(tr("Preview output up to this stage (capped at 20 docs, skips $out/$merge)"))
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.preview_agg_stage(idx, cx);
                                            },
                                        )),
                                    )
                                    .child(
                                        icon_button(
                                            ("doc-agg-up", idx),
                                            IconName::ArrowUp,
                                            tr("Move stage up"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .disabled(idx == 0)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.move_agg_stage(idx, idx.saturating_sub(1), cx);
                                            },
                                        )),
                                    )
                                    .child(
                                        icon_button(
                                            ("doc-agg-dn", idx),
                                            IconName::ArrowDown,
                                            tr("Move stage down"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .disabled(idx + 1 >= total)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.move_agg_stage(idx, idx + 1, cx);
                                            },
                                        )),
                                    )
                                    .child(
                                        icon_button(
                                            ("doc-agg-dup", idx),
                                            IconName::Copy,
                                            tr("Duplicate stage"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.duplicate_agg_stage(idx, window, cx);
                                            },
                                        )),
                                    )
                                    .child(
                                        icon_button(
                                            ("doc-agg-rm", idx),
                                            IconName::Trash,
                                            tr("Delete stage"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.remove_agg_stage(idx, cx);
                                            },
                                        )),
                                    ),
                            ),
                    )
                    .when_some(input_entity, |d, input| {
                        d.child(
                            div().p_2().font_family(mono.clone()).child(
                                Textarea::new(input)
                                    .small()
                                    .h(px(96.)),
                            ),
                        )
                    })
            }))
            .into_any_element()
    };

    // Right column: per-stage live preview or full pipeline result
    let preview_title = if state.preview_is_full_run {
        tr("Pipeline Output").to_string()
    } else if let Some(idx) = state.preview_stage_idx {
        trf!("Stage #{number} Preview (limit 20)", number = idx + 1)
    } else {
        tr("Stage Preview").to_string()
    };

    let preview_meta = state.preview_result.as_ref().map(|r| {
        trf!("{count} docs · {duration} ms", count = r.rows.len(), duration = r.execution_time_ms)
    });

    let weak_view = cx.entity().downgrade();
    let preview_body: AnyElement = if let Some(err) = &state.preview_error {
        div()
            .p_3()
            .child(
                div()
                    .p_2p5()
                    .corner_md()
                    .bg(with_alpha(p.danger, 0.1))
                    .border_1()
                    .border_color(with_alpha(p.danger, 0.35))
                    .type_role(TypeRole::Body)
                    .text_color(rgb(p.danger))
                    .child(err.clone()),
            )
            .into_any_element()
    } else if state.preview_loading {
        empty_state(&p, tr("Running aggregation…")).into_any_element()
    } else if let Some(res) = &state.preview_result {
        let flat = flatten_document_page(res, 24);
        render_readonly_bson_tree(
            "doc-agg-preview-tree",
            &flat.raw_docs,
            &state.preview_collapsed,
            move |key, _, cx| {
                weak_view
                    .update(cx, |this, cx| this.toggle_agg_preview_collapsed(key, cx))
                    .ok();
            },
            &p,
            mono.clone(),
            mono_px,
        )
    } else {
        empty_state(
            &p,
            tr("Click Preview on any stage or Run Pipeline to inspect documents."),
        )
        .into_any_element()
    };

    let preview_pane = div()
        .w(ui_rem(420.))
        .min_w(ui_rem(300.))
        .flex_none()
        .h_full()
        .border_l_1()
        .border_color(rgb(p.border))
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div()
                .flex_none()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.sidebar))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(preview_title),
                )
                .when_some(preview_meta, |d, meta| {
                    d.child(
                        div()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.muted))
                            .child(meta),
                    )
                }),
        )
        .child(div().flex_1().min_h_0().flex().flex_col().child(preview_body));

    // Inline Production confirmation banner for `$out` / `$merge` write pipelines
    let prod_write_banner = (state.confirm_write_open && has_write && env_tag == EnvTag::Prod).then(|| {
        let mql_preview = state.pipeline.full_pipeline_mql(&object).ok();
        let typed = state.write_confirm_input.read(cx).value().trim().to_string();
        let can_confirm = !read_only && !state.preview_loading && typed == object;

        div()
            .flex_none()
            .m_3()
            .mb_0()
            .corner_md()
            .border_1()
            .border_color(rgb(p.danger))
            .bg(with_alpha(p.danger, 0.08))
            .overflow_hidden()
            .children(prod_safety_strip(env_tag))
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child(trf!("Run write aggregation pipeline ($out / $merge) on \"{collection}\"?", collection = object)),
                    )
                    .when_some(mql_preview, |d, mql| {
                        d.child(
                            div()
                                .p_2()
                                .corner_sm()
                                .bg(rgb(p.bg))
                                .border_1()
                                .border_color(rgb(p.border))
                                .font_family(mono.clone())
                                .text_size(px(mono_px))
                                .text_color(rgb(p.text))
                                .child(mql),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(trf!("Production database: type \"{collection}\" to confirm writing results.", collection = object)),
                            )
                            .child(
                                div().font_family(mono.clone()).child(
                                    Input::new(&state.write_confirm_input)
                                        .manta_input(InputSize::Regular),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1p5()
                            .child(
                                ghost_button("doc-agg-write-cancel", tr("Cancel"), None)
                                    .disabled(state.preview_loading)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.cancel_agg_write_confirm(cx);
                                    })),
                            )
                            .child(
                                danger_button(
                                    "doc-agg-write-confirm",
                                    if state.preview_loading {
                                        tr("Running…")
                                    } else {
                                        tr("Run Write Pipeline")
                                    },
                                    Some(IconName::Play),
                                )
                                .disabled(!can_confirm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.confirm_agg_write_pipeline(cx);
                                })),
                            ),
                    ),
            )
    });

    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(toolbar)
        .children(prod_write_banner)
        .children(template_bar)
        .children(import_panel)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .overflow_hidden()
                .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(stages_pane))
                .child(preview_pane),
        )
        .into_any_element()
}
