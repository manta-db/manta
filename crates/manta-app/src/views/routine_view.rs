//! Routine tabs (`TabKind::Routine`): the read-only DDL of a function, procedure, trigger,
//! sequence, event or macro, fetched lazily, with its properties and links in a header.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::ui::chrome::{TypeStyleExt, empty_state, sub_strip_frame, view_toolbar_frame};
use manta_app::ui::components::{
    COUNT_CHIP_ALPHA, composite, error_state, ghost_button, icon_button, pill, primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::WorktreeKey;
use manta_core::driver::{DriverProvider as _, RoutineDefinition, RoutineInfo, RoutineKind};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;

use crate::Services;
use crate::views::schema_inspector::highlighted_sql;

/// Lucide icon for a routine kind, in the sidebar, the tab strip and the palette.
pub(crate) fn routine_icon(kind: RoutineKind) -> IconName {
    match kind {
        RoutineKind::Function => IconName::SquareFunction,
        RoutineKind::Procedure => IconName::Cog,
        RoutineKind::Trigger => IconName::Zap,
        RoutineKind::Sequence => IconName::Hash,
        RoutineKind::Event => IconName::CalendarClock,
        RoutineKind::Macro => IconName::Braces,
    }
}

/// What the tab asks the shell to do.
pub enum RoutineEvent {
    /// Open a Query tab holding this DDL.
    OpenInQuery(String),
    /// Open this table (a driver object reference) in its Table tab.
    OpenTable(String),
    /// Open the routine a trigger calls, as the driver printed it (`schema.name()`).
    OpenFunction(String),
    /// Close this tab (the object no longer exists).
    Close,
}

pub struct RoutineView {
    key: WorktreeKey,
    routine: RoutineInfo,
    manager: Arc<ConnectionManager>,
    runtime: Handle,
    state: Loadable<Option<RoutineDefinition>>,
    /// The fetch in flight; replacing it drops a stale one before it lands.
    load: Task<()>,
}

impl EventEmitter<RoutineEvent> for RoutineView {}

impl RoutineView {
    pub fn new(
        key: WorktreeKey,
        routine: RoutineInfo,
        services: &Services,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            key,
            routine,
            manager: services.manager.clone(),
            runtime: services.runtime.clone(),
            state: Loadable::Loading,
            load: Task::ready(()),
        };
        view.refresh(cx);
        view
    }

    /// Fetches the definition again off the UI thread.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.state = Loadable::Loading;
        let manager = self.manager.clone();
        let (conn, db, routine) = (
            self.key.connection_id.clone(),
            self.key.database.clone(),
            self.routine.clone(),
        );
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.routine_definition(&db, &routine).await?)
        });
        self.load = cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(format!("background task failed: {e}"))));
            this.update(cx, |view, cx| {
                view.state = result.into();
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn ddl(&self) -> Option<&str> {
        match &self.state {
            Loadable::Ready(Some(RoutineDefinition { ddl: Some(ddl), .. })) => Some(ddl),
            _ => None,
        }
    }

    /// Primary 36px toolbar: routine icon, qualified name (`→ returns` when known), and actions.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let props = match &self.state {
            Loadable::Ready(Some(def)) => def.properties.as_slice(),
            _ => &[],
        };
        let name = match &self.routine.schema {
            Some(schema) => format!("{schema}.{}", self.routine.display_name()),
            None => self.routine.display_name(),
        };
        let title = match props.iter().find(|(k, _)| k == "returns") {
            Some((_, returns)) => format!("{name} → {returns}"),
            None => name,
        };
        let ddl = self.ddl().map(str::to_string);
        let copy = ddl.clone();

        view_toolbar_frame(&p)
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(routine_icon(self.routine.kind))
                            .size_4()
                            .flex_none()
                            .text_color(rgb(p.accent)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font(cx))
                            .type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .child(title),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1p5()
                    .child(
                        ghost_button("routine-copy", "Copy", Some(IconName::Copy))
                            .xsmall()
                            .disabled(copy.is_none())
                            .on_click(move |_, _, cx| {
                                if let Some(ddl) = &copy {
                                    cx.write_to_clipboard(ClipboardItem::new_string(ddl.clone()));
                                }
                            }),
                    )
                    .child(
                        primary_button("routine-open-query", "Open in Query", None)
                            .xsmall()
                            .disabled(ddl.is_none())
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                if let Some(ddl) = &ddl {
                                    cx.emit(RoutineEvent::OpenInQuery(ddl.clone()));
                                }
                            })),
                    )
                    .child(
                        icon_button("routine-refresh", IconName::RefreshCw, "Refresh")
                            .xsmall()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx))),
                    ),
            )
    }

    /// Secondary 32px properties sub-strip: property pills, clickable table/function links, and
    /// read-only indicator.
    fn render_properties_strip(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let props = match &self.state {
            Loadable::Ready(Some(def)) => def.properties.as_slice(),
            _ => &[],
        };
        let pill_bg = rgb(composite(p.muted, COUNT_CHIP_ALPHA, p.panel));
        let has_props = !props.is_empty();
        let meta = props.iter().map(|(k, v)| {
            let is_table = match k.as_str() {
                "table" => true,
                "function" => false,
                _ => return pill(format!("{k}: {v}"), None, p.muted, pill_bg).into_any_element(),
            };
            let target = v.clone();
            div()
                .flex()
                .flex_none()
                .gap_1()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(format!("{k}:"))
                .child(
                    div()
                        .id(SharedString::from(format!("routine-link-{k}")))
                        .text_color(rgb(p.accent))
                        .underline()
                        .cursor_pointer()
                        .child(v.clone())
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(if is_table {
                                RoutineEvent::OpenTable(target.clone())
                            } else {
                                RoutineEvent::OpenFunction(target.clone())
                            })
                        })),
                )
                .into_any_element()
        });

        sub_strip_frame(&p)
            .justify_between()
            .overflow_hidden()
            .child(
                div()
                    .id("routine-props")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .items_center()
                    .gap_1p5()
                    .children(meta)
                    .when(!has_props, |d| {
                        d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child("Definition"),
                        )
                    }),
            )
            .when(self.ddl().is_some(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child("read-only"),
                )
            })
    }
}

impl Render for RoutineView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let body =
            match &self.state {
                Loadable::Loading => empty_state(&p, "Loading…").into_any_element(),
                Loadable::Failed(err) => error_state(
                    err.to_string(),
                    "routine-retry",
                    cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx)),
                    cx,
                )
                .into_any_element(),
                Loadable::Ready(None) => div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_2()
                    .px_3()
                    .py_4()
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .text_color(rgb(p.muted))
                            .child("This object no longer exists."),
                    )
                    .child(ghost_button("routine-close", "Close", None).on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(RoutineEvent::Close)),
                    ))
                    .into_any_element(),
                Loadable::Ready(Some(RoutineDefinition { ddl: None, .. })) => {
                    empty_state(&p, "Definition hidden: needs SHOW_ROUTINE or ownership")
                        .into_any_element()
                }
                Loadable::Ready(Some(RoutineDefinition { ddl: Some(ddl), .. })) => div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("routine-ddl")
                            .size_full()
                            .overflow_scroll()
                            .p_3()
                            .font_family(mono_font(cx))
                            .text_size(px(mono_font_size(cx)))
                            .text_color(rgb(p.text))
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .child(highlighted_sql(ddl.clone(), cx)),
                            ),
                    )
                    .into_any_element(),
            };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(cx))
            .child(self.render_properties_strip(cx))
            .child(body)
    }
}
