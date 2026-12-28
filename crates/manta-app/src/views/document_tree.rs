//! Interactive BSON Tree cards renderer for `DocumentView` Tree Mode and read-only
//! Document Tree result rendering for `QueryView`.

use manta_app::i18n::tr;
use manta_app::trf;
use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::document::bson_view::{
    BsonDisplayKind, classify_extjson, format_bson_badge, parse_typed_bson_input,
};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt as _, empty_state, ui_rem};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, ghost_button, icon_button, primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use serde_json::Value as JsonValue;

use crate::views::document_view::DocumentView;

/// Available BSON types for the inline type selector when editing or adding a field.
pub const EDITABLE_BSON_KINDS: &[BsonDisplayKind] = &[
    BsonDisplayKind::String,
    BsonDisplayKind::Int32,
    BsonDisplayKind::Int64,
    BsonDisplayKind::Double,
    BsonDisplayKind::Decimal128,
    BsonDisplayKind::Bool,
    BsonDisplayKind::Null,
    BsonDisplayKind::ObjectId,
    BsonDisplayKind::Date,
    BsonDisplayKind::Uuid,
    BsonDisplayKind::Binary,
    BsonDisplayKind::Regex,
    BsonDisplayKind::Object,
    BsonDisplayKind::Array,
];

/// Semantic accent color for a BSON display kind using only theme palette tokens.
pub fn bson_kind_color(kind: BsonDisplayKind, p: &Palette) -> u32 {
    match kind {
        BsonDisplayKind::String => p.success,
        BsonDisplayKind::Int32
        | BsonDisplayKind::Int64
        | BsonDisplayKind::Double
        | BsonDisplayKind::Decimal128
        | BsonDisplayKind::ObjectId
        | BsonDisplayKind::Uuid => p.accent,
        BsonDisplayKind::Date | BsonDisplayKind::Bool | BsonDisplayKind::Regex => p.warning,
        BsonDisplayKind::Null | BsonDisplayKind::Binary => p.muted,
        BsonDisplayKind::Object | BsonDisplayKind::Array => p.text,
    }
}

/// Compact BSON type badge pill.
pub fn render_bson_badge(kind: BsonDisplayKind, p: &Palette) -> Div {
    let color = bson_kind_color(kind, p);
    div()
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .corner_sm()
        .bg(with_alpha(color, 0.14))
        .type_role(TypeRole::Micro)
        .text_color(rgb(color))
        .child(kind.label())
}

/// Editable text representation for a BSON leaf (including `subType:base64` for `Binary`).
pub fn editable_bson_leaf_text(kind: BsonDisplayKind, val: &JsonValue) -> String {
    match kind {
        BsonDisplayKind::Binary => {
            let bin = val.get("$binary").and_then(JsonValue::as_object);
            let sub = bin
                .and_then(|b| b.get("subType"))
                .and_then(JsonValue::as_str)
                .unwrap_or("00");
            let b64 = bin
                .and_then(|b| b.get("base64"))
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            format!("{sub}:{b64}")
        }
        BsonDisplayKind::Object | BsonDisplayKind::Array => {
            serde_json::to_string(val).unwrap_or_else(|_| val.to_string())
        }
        _ => format_bson_badge(val).1,
    }
}

/// Cycles to the next editable BSON display kind.
pub fn next_bson_kind(current: BsonDisplayKind) -> BsonDisplayKind {
    let idx = EDITABLE_BSON_KINDS
        .iter()
        .position(|k| *k == current)
        .unwrap_or(0);
    EDITABLE_BSON_KINDS[(idx + 1) % EDITABLE_BSON_KINDS.len()]
}

/// One flattened node row inside a BSON document tree card.
#[derive(Clone)]
pub struct FlatTreeNode {
    pub collapse_key: String,
    pub field_path: String,
    pub label: String,
    pub depth: usize,
    pub value: JsonValue,
    pub kind: BsonDisplayKind,
    pub is_container: bool,
    pub is_id: bool,
    /// True when this node is a direct array element (`[i]`), where MongoDB `$unset` replaces
    /// the slot with `null` rather than removing the element.
    pub is_array_element: bool,
}

/// Flattens a single document object into visible tree nodes respecting `collapsed`.
pub fn flatten_document_nodes(
    doc_idx: usize,
    doc: &JsonValue,
    collapsed: &HashSet<String>,
) -> Vec<FlatTreeNode> {
    let mut out = Vec::new();
    match doc {
        JsonValue::Object(map) => {
            // Pin `_id` first if present.
            if let Some(id_val) = map.get("_id") {
                push_node(
                    doc_idx,
                    "_id",
                    "_id",
                    0,
                    id_val,
                    true,
                    false,
                    collapsed,
                    &mut out,
                );
            }
            for (k, v) in map {
                if k == "_id" {
                    continue;
                }
                push_node(doc_idx, k, k, 0, v, false, false, collapsed, &mut out);
            }
        }
        other => {
            push_node(doc_idx, "$", "$", 0, other, false, false, collapsed, &mut out);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn push_node(
    doc_idx: usize,
    field_path: &str,
    label: &str,
    depth: usize,
    val: &JsonValue,
    is_id: bool,
    is_array_element: bool,
    collapsed: &HashSet<String>,
    out: &mut Vec<FlatTreeNode>,
) {
    let kind = classify_extjson(val);
    let is_container = matches!(kind, BsonDisplayKind::Object | BsonDisplayKind::Array);
    let collapse_key = format!("{doc_idx}:{field_path}");
    out.push(FlatTreeNode {
        collapse_key: collapse_key.clone(),
        field_path: field_path.to_string(),
        label: label.to_string(),
        depth,
        value: val.clone(),
        kind,
        is_container,
        is_id,
        is_array_element,
    });
    if !is_container || collapsed.contains(&collapse_key) || depth >= 12 {
        return;
    }
    match kind {
        BsonDisplayKind::Object => {
            if let Some(map) = val.as_object() {
                for (k, child) in map {
                    let child_path = format!("{field_path}.{k}");
                    push_node(
                        doc_idx,
                        &child_path,
                        k,
                        depth + 1,
                        child,
                        is_id,
                        false,
                        collapsed,
                        out,
                    );
                }
            }
        }
        BsonDisplayKind::Array => {
            if let Some(arr) = val.as_array() {
                for (i, child) in arr.iter().enumerate() {
                    let child_path = format!("{field_path}.{i}");
                    let child_label = format!("[{i}]");
                    push_node(
                        doc_idx,
                        &child_path,
                        &child_label,
                        depth + 1,
                        child,
                        is_id,
                        true,
                        collapsed,
                        out,
                    );
                }
            }
        }
        _ => {}
    }
}

/// Active inline edit state inside `DocumentView` Tree Mode.
pub struct TreeEditState {
    pub row_idx: usize,
    pub field_path: String,
    pub kind: BsonDisplayKind,
    pub input: Entity<InputState>,
    pub error: Option<String>,
}

/// Active `+ Add field` inline form inside a document card in Tree Mode.
pub struct TreeAddFieldState {
    pub row_idx: usize,
    pub key_input: Entity<InputState>,
    pub value_input: Entity<InputState>,
    pub kind: BsonDisplayKind,
    pub error: Option<String>,
}

/// Renders the interactive BSON Tree cards list for `DocumentView` Tree Mode.
pub fn render_document_tree_view(
    view: &DocumentView,
    cx: &mut Context<DocumentView>,
) -> AnyElement {
    let p = palette(cx);
    let mono = mono_font(cx);
    let mono_px = mono_font_size(cx);

    let Some(page) = view.page() else {
        return empty_state(&p, tr("No documents loaded")).into_any_element();
    };
    if page.raw_docs.is_empty() {
        return empty_state(&p, tr("Collection has no matching documents")).into_any_element();
    }

    let read_only = view.is_read_only();
    let total_docs = page.raw_docs.len();

    div()
        .id("doc-tree-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p_3()
        .flex()
        .flex_col()
        .gap_2p5()
        .children((0..total_docs).map(|row_idx| {
            render_document_card(view, row_idx, read_only, &p, mono.clone(), mono_px, cx)
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_document_card(
    view: &DocumentView,
    row_idx: usize,
    read_only: bool,
    p: &Palette,
    mono: SharedString,
    mono_px: f32,
    cx: &mut Context<DocumentView>,
) -> Div {
    let effective_doc = view.effective_doc_for_row(row_idx);
    let is_selected = view.selected_row() == Some(row_idx);
    let is_deleted = view.staged().is_deleted(row_idx);
    let patch = view.staged().field_patch_for(row_idx);
    let has_staged = patch.is_some() || view.staged().full_replace_for(row_idx).is_some();
    let card_collapsed = view.tree_collapsed_cards().contains(&row_idx);

    let id_summary = effective_doc
        .get("_id")
        .map(|v| {
            let (k, text) = format_bson_badge(v);
            format!("_id ({}) {}", k.label(), text)
        })
        .unwrap_or_else(|| trf!("Document #{number}", number = row_idx + 1));

    let border_color = if is_deleted {
        p.danger
    } else if has_staged {
        p.staged
    } else if is_selected {
        p.accent
    } else {
        p.border
    };

    let copy_doc_json = serde_json::to_string_pretty(&effective_doc).unwrap_or_default();
    let duplicate_doc = effective_doc.clone();

    let header = div()
        .flex()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(p.border))
        .bg(rgb(if is_selected { p.selected } else { p.sidebar }))
        .child(
            div()
                .id(("doc-card-toggle", row_idx))
                .cursor_pointer()
                .text_color(rgb(p.muted))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_tree_card_collapsed(row_idx, cx);
                }))
                .child(
                    Icon::new(if card_collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .size_3p5(),
                ),
        )
        .child(
            div()
                .id(("doc-card-title", row_idx))
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .font_family(mono.clone())
                .text_size(px(mono_px))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if is_deleted { p.danger } else { p.text }))
                .when(is_deleted, |d| d.line_through())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.select_row_col(row_idx, 0, window, cx);
                }))
                .child(id_summary),
        )
        .when(has_staged && !is_deleted, |d| {
            d.child(
                div()
                    .px_1p5()
                    .py(px(1.))
                    .corner_sm()
                    .bg(with_alpha(p.staged, 0.16))
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.staged))
                    .child(tr("Edited")),
            )
        })
        .when(is_deleted, |d| {
            d.child(
                div()
                    .px_1p5()
                    .py(px(1.))
                    .corner_sm()
                    .bg(with_alpha(p.danger, 0.16))
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.danger))
                    .child(tr("Deleted")),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .when(!read_only && !is_deleted, |d| {
                    d.child(
                        icon_button(("doc-tree-add", row_idx), IconName::Plus, tr("Add field"))
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.start_tree_add_field(row_idx, window, cx);
                            })),
                    )
                })
                .child(
                    icon_button(("doc-tree-copy", row_idx), IconName::Copy, tr("Copy JSON"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_doc_json.clone()));
                            this.set_status(tr("Copied document JSON"), false, cx);
                        })),
                )
                .when(!read_only, |d| {
                    d.child(
                        icon_button(
                            ("doc-tree-dup", row_idx),
                            IconName::Braces,
                            tr("Duplicate document…"),
                        )
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                this.open_duplicate_modal(&duplicate_doc, window, cx);
                            },
                        )),
                    )
                    .child(
                        icon_button(
                            ("doc-tree-del", row_idx),
                            if is_deleted {
                                IconName::RotateCcw
                            } else {
                                IconName::Trash
                            },
                            if is_deleted {
                                tr("Restore document")
                            } else {
                                tr("Mark document for deletion")
                            },
                        )
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.toggle_delete_row(row_idx, cx);
                            },
                        )),
                    )
                }),
        );

    let mut card = div()
        .corner_md()
        .border_1()
        .border_color(rgb(border_color))
        .bg(rgb(p.bg))
        .overflow_hidden()
        .child(header);

    if card_collapsed {
        return card;
    }

    let nodes = flatten_document_nodes(row_idx, &effective_doc, view.tree_collapsed_nodes());
    let mut rows_col = div().p_2().flex().flex_col().gap_0p5();

    for (node_idx, node) in nodes.into_iter().enumerate() {
        let indent = (node.depth as f32) * 16.0;
        let field_staged_set = patch.is_some_and(|rp| rp.sets.contains_key(&node.field_path));
        let is_editing = view.tree_edit().is_some_and(|e| {
            e.row_idx == row_idx && e.field_path == node.field_path
        });
        let can_edit_field = !read_only && !is_deleted && !node.is_id;

        let value_el: AnyElement = if is_editing {
            let edit = view.tree_edit().expect("checked is_editing");
            let edit_kind = edit.kind;
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            ghost_button(
                                ("doc-tree-type", row_idx * 10_000 + node_idx),
                                edit_kind.label(),
                                None,
                            )
                            .tooltip(tr("Click to cycle BSON type"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.cycle_tree_edit_kind(cx);
                            })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono.clone())
                                .child(Input::new(&edit.input).manta_input(InputSize::Regular)),
                        )
                        .child(
                            icon_button(
                                ("doc-tree-ok", row_idx * 10_000 + node_idx),
                                IconName::Check,
                                tr("Stage $set edit"),
                            )
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.commit_tree_edit(cx);
                            })),
                        )
                        .child(
                            icon_button(
                                ("doc-tree-cancel", row_idx * 10_000 + node_idx),
                                IconName::X,
                                tr("Cancel"),
                            )
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.cancel_tree_edit(cx);
                            })),
                        ),
                )
                .when_some(edit.error.clone(), |d, err| {
                    d.child(
                        div()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.danger))
                            .child(err),
                    )
                })
                .into_any_element()
        } else if node.is_container {
            let summary = format_bson_badge(&node.value).1;
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .child(render_bson_badge(node.kind, p))
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(summary),
                )
                .into_any_element()
        } else {
            let (_, display) = format_bson_badge(&node.value);
            let display_text = if node.kind == BsonDisplayKind::String {
                format!("\"{display}\"")
            } else {
                display
            };
            let val_color = bson_kind_color(node.kind, p);
            let fp_click = node.field_path.clone();
            let val_click = node.value.clone();
            let kind_click = node.kind;
            div()
                .id(("doc-tree-leaf", row_idx * 10_000 + node_idx))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .px_1()
                .corner_sm()
                .when(can_edit_field, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.start_tree_edit(
                                row_idx,
                                fp_click.clone(),
                                kind_click,
                                &val_click,
                                window,
                                cx,
                            );
                        }))
                })
                .child(render_bson_badge(node.kind, p))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .text_size(px(mono_px))
                        .text_color(rgb(val_color))
                        .when(node.kind == BsonDisplayKind::Null, |d| d.italic())
                        .child(display_text),
                )
                .into_any_element()
        };

        let collapse_key = node.collapse_key.clone();
        let is_collapsed = view.tree_collapsed_nodes().contains(&collapse_key);
        let unset_path = node.field_path.clone();

        rows_col = rows_col.child(
            div()
                .pl(px(indent))
                .py_0p5()
                .px_1()
                .corner_sm()
                .when(field_staged_set, |d| d.bg(with_alpha(p.staged, 0.12)))
                .hover(|s| s.bg(rgb(p.hover)))
                .flex()
                .items_center()
                .gap_1()
                .child(if node.is_container {
                    div()
                        .id(("doc-node-chev", row_idx * 10_000 + node_idx))
                        .w(px(14.))
                        .h(px(14.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(rgb(p.muted))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_tree_node_collapsed(collapse_key.clone(), cx);
                        }))
                        .child(
                            Icon::new(if is_collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .size_3(),
                        )
                        .into_any_element()
                } else {
                    div().w(px(14.)).flex_none().into_any_element()
                })
                .child(
                    div()
                        .flex_none()
                        .max_w(ui_rem(180.))
                        .truncate()
                        .font_family(mono.clone())
                        .text_size(px(mono_px))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if node.is_id { p.accent } else { p.text }))
                        .child(format!("{}:", node.label)),
                )
                .child(value_el)
                .when(can_edit_field && !is_editing && !node.is_array_element, |d| {
                    d.child(
                        icon_button(
                            ("doc-tree-unset", row_idx * 10_000 + node_idx),
                            IconName::X,
                            tr("Unset field ($unset)"),
                        )
                        .size(ButtonSize::IconSm)
                        .flex_none()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.stage_unset_field(row_idx, unset_path.clone(), cx);
                        })),
                    )
                }),
        );
    }

    // Show staged $unset pills so the user can see removed fields before committing.
    if let Some(rp) = patch
        && !rp.unsets.is_empty()
    {
        rows_col = rows_col.child(
            div()
                .mt_1()
                .pt_1()
                .border_t_1()
                .border_color(rgb(p.border))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(tr("Pending $unset:")),
                )
                .children(rp.unsets.iter().map(|field| {
                    div()
                        .px_1p5()
                        .py(px(1.))
                        .corner_sm()
                        .bg(with_alpha(p.danger, 0.14))
                        .font_family(mono.clone())
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.danger))
                        .line_through()
                        .child(field.clone())
                })),
        );
    }

    // Inline "+ Add field" form when active for this row.
    if let Some(add) = view.tree_add_field()
        && add.row_idx == row_idx
    {
        let add_kind = add.kind;
        rows_col = rows_col.child(
            div()
                .mt_1p5()
                .p_2()
                .corner_md()
                .border_1()
                .border_color(rgb(p.accent))
                .bg(rgb(p.sidebar))
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .w(ui_rem(160.))
                                .font_family(mono.clone())
                                .child(
                                    Input::new(&add.key_input).manta_input(InputSize::Regular),
                                ),
                        )
                        .child(
                            ghost_button(("doc-add-kind", row_idx), add_kind.label(), None)
                                .tooltip(tr("Click to cycle BSON type"))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.cycle_tree_add_kind(cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono.clone())
                                .child(
                                    Input::new(&add.value_input).manta_input(InputSize::Regular),
                                ),
                        )
                        .child(
                            primary_button(("doc-add-ok", row_idx), tr("Stage"), None).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.commit_tree_add_field(cx);
                                }),
                            ),
                        )
                        .child(
                            ghost_button(("doc-add-cancel", row_idx), tr("Cancel"), None).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.cancel_tree_add_field(cx);
                                }),
                            ),
                        ),
                )
                .when_some(add.error.clone(), |d, err| {
                    d.child(
                        div()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.danger))
                            .child(err),
                    )
                }),
        );
    }

    card = card.child(rows_col);
    card
}

/// Parses a BSON leaf input for Tree Mode edits or field additions.
pub fn parse_tree_leaf_value(kind: BsonDisplayKind, raw: &str) -> Result<JsonValue, String> {
    parse_typed_bson_input(kind, raw)
}

/// Renders a read-only BSON Tree list for `QueryView` Document Tree mode (and Aggregations preview).
pub fn render_readonly_bson_tree(
    id_prefix: &'static str,
    docs: &[JsonValue],
    collapsed: &HashSet<String>,
    on_toggle: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    p: &Palette,
    mono: SharedString,
    mono_px: f32,
) -> AnyElement {
    if docs.is_empty() {
        return empty_state(p, tr("No documents returned")).into_any_element();
    }

    div()
        .id(id_prefix)
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p_2p5()
        .flex()
        .flex_col()
        .gap_2()
        .children(docs.iter().enumerate().map(|(doc_idx, doc)| {
            let nodes = flatten_document_nodes(doc_idx, doc, collapsed);
            let header_text = doc
                .get("_id")
                .map(|v| {
                    let (k, text) = format_bson_badge(v);
                    format!("#{} · _id ({}) {}", doc_idx + 1, k.label(), text)
                })
                .unwrap_or_else(|| trf!("Document #{number}", number = doc_idx + 1));

            div()
                .corner_md()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .overflow_hidden()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .bg(rgb(p.sidebar))
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .font_family(mono.clone())
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .truncate()
                        .child(header_text),
                )
                .child(
                    div()
                        .p_1p5()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .children(nodes.into_iter().enumerate().map(|(ni, node)| {
                            let indent = (node.depth as f32) * 14.0;
                            let is_collapsed = collapsed.contains(&node.collapse_key);
                            let toggle_key = node.collapse_key.clone();
                            let on_toggle_row = on_toggle.clone();
                            let (_, display) = format_bson_badge(&node.value);
                            let val_text = if node.kind == BsonDisplayKind::String {
                                format!("\"{display}\"")
                            } else {
                                display
                            };
                            let val_color = bson_kind_color(node.kind, p);

                            div()
                                .pl(px(indent))
                                .py(px(1.))
                                .px_1()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(if node.is_container {
                                    div()
                                        .id((
                                            SharedString::from(format!("{id_prefix}-tog")),
                                            doc_idx * 10_000 + ni,
                                        ))
                                        .w(px(14.))
                                        .h(px(14.))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_color(rgb(p.muted))
                                        .on_click(move |_, window, cx| {
                                            on_toggle_row(toggle_key.clone(), window, cx);
                                        })
                                        .child(
                                            Icon::new(if is_collapsed {
                                                IconName::ChevronRight
                                            } else {
                                                IconName::ChevronDown
                                            })
                                            .size_3(),
                                        )
                                        .into_any_element()
                                } else {
                                    div().w(px(14.)).flex_none().into_any_element()
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .max_w(ui_rem(160.))
                                        .truncate()
                                        .font_family(mono.clone())
                                        .text_size(px(mono_px))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(if node.is_id { p.accent } else { p.text }))
                                        .child(format!("{}:", node.label)),
                                )
                                .child(render_bson_badge(node.kind, p))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .text_size(px(mono_px))
                                        .text_color(rgb(val_color))
                                        .when(node.kind == BsonDisplayKind::Null, |d| d.italic())
                                        .child(val_text),
                                )
                        })),
                )
        }))
        .into_any_element()
}
