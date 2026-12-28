//! Indexes sub-tab renderer and Create/Drop Index drawer for `DocumentView`.

use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::document::indexes::{
    CreateIndexDraft, IndexKeyDir, build_create_index_mql, build_drop_index_mql,
    validate_index_draft,
};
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
use manta_core::driver::IndexInfo;

use crate::views::document_view::DocumentView;

/// Mutable UI state for the `Indexes` sub-tab of [`DocumentView`].
pub struct IndexesSubTabState {
    pub loading: bool,
    pub loaded: bool,
    pub indexes: Vec<IndexInfo>,
    pub error: Option<String>,
    pub drawer_open: bool,
    pub draft: CreateIndexDraft,
    pub name_input: Entity<InputState>,
    pub ttl_input: Entity<InputState>,
    pub partial_input: Entity<InputState>,
    pub key_inputs: Vec<Entity<InputState>>,
    pub key_subs: Vec<Subscription>,
    pub creating: bool,
    pub dropping: Option<String>,
    pub drop_confirm_input: Entity<InputState>,
    pub drop_running: bool,
    pub action_error: Option<String>,
    pub _input_subs: Vec<Subscription>,
}

impl IndexesSubTabState {
    pub fn new(window: &mut Window, cx: &mut Context<DocumentView>) -> Self {
        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Optional custom index name")));
        let ttl_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("e.g. 86400 (seconds)")));
        let partial_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(r#"e.g. { "status": "active" }"#)
        });
        let first_key =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Field path (e.g. email)")));
        let drop_confirm_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Type index name to confirm")));

        let mut input_subs = Vec::new();
        for inp in [&name_input, &ttl_input, &partial_input, &drop_confirm_input] {
            input_subs.push(cx.subscribe(inp, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        let first_key_sub = cx.subscribe(&first_key, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });

        Self {
            loading: false,
            loaded: false,
            indexes: Vec::new(),
            error: None,
            drawer_open: false,
            draft: CreateIndexDraft {
                name: None,
                keys: vec![(String::new(), IndexKeyDir::Asc)],
                unique: false,
                sparse: false,
                ttl_seconds: None,
                partial_filter_json: None,
            },
            name_input,
            ttl_input,
            partial_input,
            key_inputs: vec![first_key],
            key_subs: vec![first_key_sub],
            creating: false,
            dropping: None,
            drop_confirm_input,
            drop_running: false,
            action_error: None,
            _input_subs: input_subs,
        }
    }

    /// Resets the Create Index draft and all input widgets back to a clean initial form.
    pub fn reset_create_drawer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<DocumentView>,
    ) {
        self.name_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.ttl_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.partial_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let first_key =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Field path (e.g. email)")));
        let first_key_sub = cx.subscribe(&first_key, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.key_inputs = vec![first_key];
        self.key_subs = vec![first_key_sub];
        self.draft = CreateIndexDraft {
            name: None,
            keys: vec![(String::new(), IndexKeyDir::Asc)],
            unique: false,
            sparse: false,
            ttl_seconds: None,
            partial_filter_json: None,
        };
        self.action_error = None;
    }

    /// Reads the live GPUI input values into a [`CreateIndexDraft`] for validation and preview.
    pub fn current_draft(&self, cx: &App) -> (CreateIndexDraft, Option<String>) {
        let keys = self
            .key_inputs
            .iter()
            .zip(self.draft.keys.iter())
            .map(|(input, (_, dir))| (input.read(cx).value().to_string(), *dir))
            .collect();
        let name_raw = self.name_input.read(cx).value().trim().to_string();
        let ttl_raw = self.ttl_input.read(cx).value().trim().to_string();
        let (ttl_seconds, ttl_parse_err) = if ttl_raw.is_empty() {
            (None, None)
        } else {
            match ttl_raw.parse::<i64>() {
                Ok(n) => (Some(n), None),
                Err(_) => (None, Some(tr("TTL must be an integer number of seconds.").into())),
            }
        };
        let partial_raw = self.partial_input.read(cx).value().trim().to_string();
        let draft = CreateIndexDraft {
            name: (!name_raw.is_empty()).then_some(name_raw),
            keys,
            unique: self.draft.unique,
            sparse: self.draft.sparse,
            ttl_seconds,
            partial_filter_json: (!partial_raw.is_empty()).then_some(partial_raw),
        };
        (draft, ttl_parse_err)
    }
}

fn next_key_dir(dir: IndexKeyDir) -> IndexKeyDir {
    match dir {
        IndexKeyDir::Asc => IndexKeyDir::Desc,
        IndexKeyDir::Desc => IndexKeyDir::Text,
        IndexKeyDir::Text => IndexKeyDir::Geo2dSphere,
        IndexKeyDir::Geo2dSphere => IndexKeyDir::Hashed,
        IndexKeyDir::Hashed => IndexKeyDir::Asc,
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// Renders the `Indexes` sub-tab for `DocumentView`.
pub fn render_indexes_tab(
    view: &DocumentView,
    cx: &mut Context<DocumentView>,
) -> AnyElement {
    let p = palette(cx);
    let mono = mono_font(cx);
    let mono_px = mono_font_size(cx);
    let state = view.indexes_state();
    let read_only = view.is_read_only();
    let env_tag = view.env_tag();
    let object = view.object().to_string();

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
                        .type_role(TypeRole::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(trf!("{count} indexes", count = state.indexes.len())),
                )
                .when(state.loading, |d| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Loading…")),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    ghost_button("doc-idx-refresh", tr("Refresh"), Some(IconName::RefreshCw))
                        .disabled(state.loading)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.load_indexes(cx);
                        })),
                )
                .child(
                    primary_button(
                        "doc-idx-toggle-create",
                        if state.drawer_open {
                            tr("Close Create Drawer")
                        } else {
                            tr("Create Index")
                        },
                        Some(IconName::Plus),
                    )
                    .disabled(read_only)
                    .when(read_only, |b| b.tooltip(tr("Connection is read-only")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_create_index_drawer(cx);
                    })),
                ),
        );

    // Inline Drop Index confirmation banner
    let drop_banner = state.dropping.as_ref().map(|idx_name| {
        let drop_mql = build_drop_index_mql(&object, idx_name);
        let needs_confirm = env_tag == EnvTag::Prod;
        let typed = state.drop_confirm_input.read(cx).value().trim().to_string();
        let can_drop = !state.drop_running && (!needs_confirm || typed == *idx_name);
        let idx_name_owned = idx_name.clone();

        div()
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
                            .child(trf!("Drop index \"{index}\"?", index = idx_name)),
                    )
                    .child(
                        div()
                            .p_2()
                            .corner_sm()
                            .bg(rgb(p.bg))
                            .border_1()
                            .border_color(rgb(p.border))
                            .font_family(mono.clone())
                            .text_size(px(mono_px))
                            .text_color(rgb(p.text))
                            .child(drop_mql),
                    )
                    .when(needs_confirm, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(trf!("Production database: type \"{index}\" to confirm.", index = idx_name)),
                                )
                                .child(
                                    div().font_family(mono.clone()).child(
                                        Input::new(&state.drop_confirm_input)
                                            .manta_input(InputSize::Regular),
                                    ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1p5()
                            .child(
                                ghost_button("doc-idx-drop-cancel", tr("Cancel"), None)
                                    .disabled(state.drop_running)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.cancel_drop_index(cx);
                                    })),
                            )
                            .child(
                                danger_button(
                                    "doc-idx-drop-confirm",
                                    if state.drop_running {
                                        tr("Dropping…")
                                    } else {
                                        tr("Drop Index")
                                    },
                                    Some(IconName::Trash),
                                )
                                .disabled(!can_drop)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.confirm_drop_index(idx_name_owned.clone(), cx);
                                })),
                            ),
                    ),
            )
    });

    // Create Index drawer
    let create_drawer = state.drawer_open.then(|| {
        let (draft, ttl_parse_err) = state.current_draft(cx);
        let mut errors = validate_index_draft(&draft, &state.indexes);
        if let Some(err) = ttl_parse_err {
            errors.push(err);
        }
        let mql_preview = if errors.is_empty() {
            build_create_index_mql(&object, &draft).ok()
        } else {
            None
        };
        let can_create = !read_only && !state.creating && errors.is_empty() && mql_preview.is_some();

        div()
            .m_3()
            .mb_0()
            .p_3()
            .corner_md()
            .border_1()
            .border_color(rgb(p.accent))
            .bg(rgb(p.sidebar))
            .flex()
            .flex_col()
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child(trf!("Create Index on \"{collection}\"", collection = object)),
                    )
                    .child(
                        icon_button("doc-idx-drawer-close", IconName::Close, tr("Close"))
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_create_index_drawer(cx);
                            })),
                    ),
            )
            // Key fields list
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .type_role(TypeRole::GroupLabel)
                                    .text_color(rgb(p.muted))
                                    .child(tr("INDEX KEYS")),
                            )
                            .child(
                                ghost_button("doc-idx-add-key", tr("Add Field"), Some(IconName::Plus))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.add_index_key_row(window, cx);
                                    })),
                            ),
                    )
                    .children(state.key_inputs.iter().enumerate().map(|(i, input)| {
                        let dir = state
                            .draft
                            .keys
                            .get(i)
                            .map(|(_, d)| *d)
                            .unwrap_or(IndexKeyDir::Asc);
                        let can_remove = state.key_inputs.len() > 1;
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(mono.clone())
                                    .child(Input::new(input).manta_input(InputSize::Regular)),
                            )
                            .child(
                                ghost_button(("doc-idx-dir", i), dir.label(), None)
                                    .tooltip(tr("Click to cycle index direction / type"))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_index_key_dir(i, next_key_dir(dir), cx);
                                    })),
                            )
                            .when(can_remove, |d| {
                                d.child(
                                    icon_button(("doc-idx-rm-key", i), IconName::X, tr("Remove key"))
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.remove_index_key_row(i, cx);
                                        })),
                                )
                            })
                    })),
            )
            // Options grid
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        checkbox_sized(
                            Checkbox::new("doc-idx-unique")
                                .label(tr("Unique"))
                                .checked(state.draft.unique),
                        )
                        .on_click(cx.listener(|this, _: &bool, _, cx| {
                            this.toggle_index_unique(cx);
                        })),
                    )
                    .child(
                        checkbox_sized(
                            Checkbox::new("doc-idx-sparse")
                                .label(tr("Sparse"))
                                .checked(state.draft.sparse),
                        )
                        .on_click(cx.listener(|this, _: &bool, _, cx| {
                            this.toggle_index_sparse(cx);
                        })),
                    ),
            )
            .child(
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
                                    .child(tr("Index Name (optional)")),
                            )
                            .child(
                                div().font_family(mono.clone()).child(
                                    Input::new(&state.name_input).manta_input(InputSize::Regular),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .w(ui_rem(180.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(tr("TTL Seconds (optional)")),
                            )
                            .child(
                                div().font_family(mono.clone()).child(
                                    Input::new(&state.ttl_input).manta_input(InputSize::Regular),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Partial Filter Expression JSON (optional)")),
                    )
                    .child(
                        div().font_family(mono.clone()).child(
                            Input::new(&state.partial_input).manta_input(InputSize::Regular),
                        ),
                    ),
            )
            // Validation errors or live MQL preview
            .when(!errors.is_empty(), |d| {
                d.child(
                    div()
                        .p_2()
                        .corner_sm()
                        .bg(with_alpha(p.danger, 0.1))
                        .border_1()
                        .border_color(with_alpha(p.danger, 0.35))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .children(errors.into_iter().map(|e| {
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.danger))
                                .child(e)
                        })),
                )
            })
            .when_some(mql_preview, |d, mql| {
                d.child(
                    div()
                        .p_2()
                        .corner_sm()
                        .bg(rgb(p.bg))
                        .border_1()
                        .border_color(rgb(p.border))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(tr("MQL Preview")),
                        )
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_size(px(mono_px))
                                .text_color(rgb(p.text))
                                .child(mql),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        ghost_button("doc-idx-create-cancel", tr("Cancel"), None).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_create_index_drawer(cx);
                            }),
                        ),
                    )
                    .child(
                        primary_button(
                            "doc-idx-create-submit",
                            if state.creating {
                                tr("Creating…")
                            } else {
                                tr("Create Index")
                            },
                            Some(IconName::Check),
                        )
                        .disabled(!can_create)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.submit_create_index(window, cx);
                        })),
                    ),
            )
    });

    let list_body: AnyElement = if let Some(err) = &state.error {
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
    } else if state.indexes.is_empty() && !state.loading {
        empty_state(&p, tr("No indexes reported for this collection")).into_any_element()
    } else {
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .children(state.indexes.iter().enumerate().map(|(i, idx)| {
                let is_protected = idx.is_primary || idx.is_immutable || idx.name == "_id_";
                let spec_text = idx.key_spec.clone().unwrap_or_else(|| {
                    idx.columns
                        .iter()
                        .map(|c| format!("\"{c}\": 1"))
                        .collect::<Vec<_>>()
                        .join(", ")
                });
                let idx_name = idx.name.clone();

                div()
                    .p_2p5()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.bg))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .type_role(TypeRole::Body)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.text))
                                            .child(idx.name.clone()),
                                    )
                                    .when(idx.is_primary, |d| {
                                        d.child(pill(
                                            tr("Primary"),
                                            Some(IconName::Key),
                                            p.accent,
                                            with_alpha(p.accent, 0.14),
                                        ))
                                    })
                                    .when(idx.is_unique && !idx.is_primary, |d| {
                                        d.child(pill(
                                            tr("Unique"),
                                            None,
                                            p.success,
                                            with_alpha(p.success, 0.14),
                                        ))
                                    })
                                    .when(idx.is_sparse, |d| {
                                        d.child(pill(
                                            tr("Sparse"),
                                            None,
                                            p.warning,
                                            with_alpha(p.warning, 0.14),
                                        ))
                                    })
                                    .when_some(idx.ttl_seconds, |d, ttl| {
                                        d.child(pill(
                                            trf!("TTL {seconds}s", seconds = ttl),
                                            Some(IconName::Clock),
                                            p.warning,
                                            with_alpha(p.warning, 0.14),
                                        ))
                                    })
                                    .when(idx.partial_filter.is_some(), |d| {
                                        d.child(pill(
                                            tr("Partial"),
                                            Some(IconName::Funnel),
                                            p.accent,
                                            with_alpha(p.accent, 0.14),
                                        ))
                                    })
                                    .when_some(idx.size_bytes, |d, bytes| {
                                        d.child(
                                            div()
                                                .type_role(TypeRole::Micro)
                                                .text_color(rgb(p.muted))
                                                .child(format_bytes(bytes)),
                                        )
                                    }),
                            )
                            .child(
                                ghost_button(("doc-idx-drop", i), tr("Drop"), Some(IconName::Trash))
                                    .disabled(read_only || is_protected)
                                    .when(is_protected, |b| {
                                        b.tooltip(tr("Built-in _id_ index cannot be dropped"))
                                    })
                                    .when(!is_protected && read_only, |b| {
                                        b.tooltip(tr("Connection is read-only"))
                                    })
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.prompt_drop_index(idx_name.clone(), window, cx);
                                        },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .corner_sm()
                            .bg(rgb(p.sidebar))
                            .font_family(mono.clone())
                            .text_size(px(mono_px))
                            .text_color(rgb(p.text))
                            .child(spec_text),
                    )
                    .when_some(idx.partial_filter.clone(), |d, pf| {
                        d.child(
                            div()
                                .type_role(TypeRole::Micro)
                                .font_family(mono.clone())
                                .text_color(rgb(p.muted))
                                .child(format!("partialFilterExpression: {pf}")),
                        )
                    })
            }))
            .into_any_element()
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(toolbar)
        .child(
            div()
                .id("doc-indexes-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .when_some(state.action_error.clone(), |d, err| {
                    d.child(
                        div()
                            .m_3()
                            .mb_0()
                            .p_2()
                            .corner_sm()
                            .bg(with_alpha(p.danger, 0.1))
                            .border_1()
                            .border_color(with_alpha(p.danger, 0.35))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.danger))
                            .child(err),
                    )
                })
                .children(drop_banner)
                .children(create_drawer)
                .child(list_body),
        )
        .into_any_element()
}
