//! Schema Sampling sub-tab renderer for `DocumentView`.

use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::document::schema::{MAX_SCHEMA_DEPTH, SchemaAnalysis, build_field_filter_json};
use manta_app::ui::button::MantaButton;
use manta_app::ui::chrome::{
    CornerExt as _, TypeStyleExt as _, empty_state, segmented_switch, ui_rem,
};
use manta_app::ui::components::{ghost_button, pill, primary_button};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::TypeRole;

use crate::views::document_tree::bson_kind_color;
use crate::views::document_view::DocumentView;

/// Mutable UI state for the `Schema` sub-tab of [`DocumentView`].
pub struct SchemaSubTabState {
    pub sample_size: usize,
    pub loading: bool,
    pub analysis: Option<SchemaAnalysis>,
    pub error: Option<String>,
}

impl Default for SchemaSubTabState {
    fn default() -> Self {
        Self {
            sample_size: 100,
            loading: false,
            analysis: None,
            error: None,
        }
    }
}

/// Renders the `Schema` sub-tab for `DocumentView`.
pub fn render_schema_tab(
    view: &DocumentView,
    cx: &mut Context<DocumentView>,
) -> AnyElement {
    let p = palette(cx);
    let mono = mono_font(cx);
    let mono_px = mono_font_size(cx);
    let state = view.schema_state();

    let size_switch = segmented_switch(
        &p,
        [100usize, 500, 1000].into_iter().map(|sz| {
            MantaButton::new(("doc-schema-sz", sz))
                .label(format!("{sz}"))
                .ghost()
                .selected(state.sample_size == sz)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_schema_sample_size(sz, cx);
                }))
        }),
    );

    let toolbar = div()
        .flex_none()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.sidebar))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("Sample size")),
                )
                .child(size_switch)
                .child(
                    primary_button(
                        "doc-schema-run",
                        if state.loading {
                            tr("Sampling…")
                        } else {
                            tr("Analyze Schema")
                        },
                        Some(IconName::Play),
                    )
                    .disabled(state.loading)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.run_schema_sample(cx);
                    })),
                ),
        )
        .when_some(state.analysis.as_ref(), |d, analysis| {
            d.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(trf!("{docs} sampled docs · {fields} fields · depth ≤ {depth}", docs = analysis.sample_size, fields = analysis.fields.len(), depth = MAX_SCHEMA_DEPTH)),
            )
        });

    let body: AnyElement = if let Some(err) = &state.error {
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
    } else if state.loading && state.analysis.is_none() {
        empty_state(&p, tr("Sampling documents with $sample…")).into_any_element()
    } else {
        match &state.analysis {
            None => empty_state(
                &p,
                tr("Click Analyze Schema to inspect field types, coverage, and mixed-type anomalies."),
            )
            .into_any_element(),
            Some(analysis) if analysis.fields.is_empty() => {
                empty_state(&p, tr("Collection is empty — no fields to analyze.")).into_any_element()
            }
            Some(analysis) => div()
                .id("doc-schema-fields")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .children(analysis.fields.iter().enumerate().map(|(i, stat)| {
                    let indent = (stat.depth.saturating_sub(1) as f32) * 16.0;
                    let pct_clamped = stat.coverage_pct.clamp(0.0, 100.0) as f32;
                    let filter_exists = build_field_filter_json(&stat.path, None);

                    div()
                        .ml(px(indent))
                        .p_2p5()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(if stat.mixed_types {
                            p.warning
                        } else {
                            p.border
                        }))
                        .bg(rgb(p.bg))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        // Row 1: path + coverage bar + 1-click filter
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .text_size(px(mono_px))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(p.text))
                                                .truncate()
                                                .child(stat.path.clone()),
                                        )
                                        .when(stat.mixed_types, |d| {
                                            d.child(pill(
                                                tr("Mixed types"),
                                                None,
                                                p.warning,
                                                with_alpha(p.warning, 0.16),
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .w(ui_rem(84.))
                                                .h(px(6.))
                                                .corner_sm()
                                                .bg(rgb(p.sidebar))
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(pct_clamped / 100.0))
                                                        .bg(rgb(p.accent)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .w(ui_rem(82.))
                                                .text_right()
                                                .type_role(TypeRole::Micro)
                                                .text_color(rgb(p.muted))
                                                .child(format!(
                                                    "{:.0}% ({}/{})",
                                                    stat.coverage_pct,
                                                    stat.present_count,
                                                    analysis.sample_size
                                                )),
                                        )
                                        .child(
                                            ghost_button(
                                                ("doc-schema-filter", i),
                                                tr("Filter"),
                                                Some(IconName::Funnel),
                                            )
                                            .tooltip(tr("Filter Documents by this field"))
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, window, cx| {
                                                    this.apply_schema_filter(
                                                        filter_exists.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )),
                                        ),
                                ),
                        )
                        // Row 2: type breakdown pills + min/max
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .children(stat.types.iter().map(|ts| {
                                    let c = bson_kind_color(ts.kind, &p);
                                    pill(
                                        format!("{} {:.0}%", ts.kind.label(), ts.pct),
                                        None,
                                        c,
                                        with_alpha(c, 0.14),
                                    )
                                }))
                                .when_some(
                                    stat.min_value.as_ref().zip(stat.max_value.as_ref()),
                                    |d, (min_v, max_v)| {
                                        d.child(
                                            div()
                                                .ml_2()
                                                .type_role(TypeRole::Micro)
                                                .font_family(mono.clone())
                                                .text_color(rgb(p.muted))
                                                .child(trf!("range: {min} … {max}", min = min_v, max = max_v)),
                                        )
                                    },
                                ),
                        )
                        // Row 3: sample values
                        .when(!stat.sample_values.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .type_role(TypeRole::Micro)
                                            .text_color(rgb(p.muted))
                                            .child(tr("Samples:")),
                                    )
                                    .children(stat.sample_values.iter().map(|val| {
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .corner_sm()
                                            .bg(rgb(p.sidebar))
                                            .font_family(mono.clone())
                                            .type_role(TypeRole::Micro)
                                            .text_color(rgb(p.text))
                                            .max_w(ui_rem(180.))
                                            .truncate()
                                            .child(val.clone())
                                    })),
                            )
                        })
                }))
                .into_any_element(),
        }
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(toolbar)
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
        .into_any_element()
}
