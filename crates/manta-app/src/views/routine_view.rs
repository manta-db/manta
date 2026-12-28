//! Routine tabs (`TabKind::Routine`): the read-only DDL of a function, procedure, trigger,
//! sequence, event or macro, fetched lazily, with its properties and links in a header.

use manta_app::i18n::tr;
use manta_app::trf;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::ui::chrome::{TypeStyleExt, empty_state, partition_toolbar_actions, sub_strip_frame};
use manta_app::ui::button::ButtonSize;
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
use crate::views::data_grid::width_probe;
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
    /// The pane's width, measured each frame so the header can fold its controls.
    toolbar_width: Rc<Cell<Pixels>>,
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
            toolbar_width: Rc::default(),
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
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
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

    /// The routine's controls for its pane header: Open in Query (primary), Copy, Refresh and
    /// `⋯`, which holds whatever the pane is too narrow for (Refresh first, Open in Query last).
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let ddl = self.ddl().map(str::to_string);
        let measured = f32::from(self.toolbar_width.get());
        let pane_px = if measured > 0.0 { measured } else { 800.0 };
        let (inline, overflow) = routine_header_partition(pane_px);
        let is_inline = |c: RoutineControl| inline.contains(&c);
        let is_overflow = |c: RoutineControl| overflow.contains(&c);
        let (fold_open, fold_copy, fold_refresh) = (
            is_overflow(RoutineControl::OpenInQuery),
            is_overflow(RoutineControl::Copy),
            is_overflow(RoutineControl::Refresh),
        );

        let (open_ddl, copy_ddl) = (ddl.clone(), ddl.clone());
        let weak = cx.entity().downgrade();
        let more_menu = icon_button("routine-more-actions", IconName::Ellipsis, tr("More actions"))
            .size(ButtonSize::IconSm)
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                if fold_open {
                    let (w, ddl) = (weak.clone(), open_ddl.clone());
                    menu = menu.item(
                        MenuItem::new(tr("Open in Query"))
                            .disabled(ddl.is_none())
                            .on_click(move |_, _, cx| {
                                if let Some(ddl) = &ddl {
                                    w.update(cx, |_, cx| {
                                        cx.emit(RoutineEvent::OpenInQuery(ddl.clone()))
                                    })
                                    .ok();
                                }
                            }),
                    );
                }
                if fold_copy {
                    let ddl = copy_ddl.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Copy"))
                            .icon(IconName::Copy)
                            .disabled(ddl.is_none())
                            .on_click(move |_, _, cx| {
                                if let Some(ddl) = &ddl {
                                    cx.write_to_clipboard(ClipboardItem::new_string(ddl.clone()));
                                }
                            }),
                    );
                }
                if fold_refresh {
                    let w = weak.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Refresh"))
                            .icon(IconName::RefreshCw)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| this.refresh(cx)).ok();
                            }),
                    );
                }
                menu
            });

        // Not shrinkable: the header's controls box is right-aligned, so any overflow spills off
        // its left and `⋯` (last) stays visible.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .when(is_inline(RoutineControl::Copy), |d| {
                let copy = ddl.clone();
                d.child(
                    ghost_button("routine-copy", tr("Copy"), Some(IconName::Copy))
                        .disabled(copy.is_none())
                        .on_click(move |_, _, cx| {
                            if let Some(ddl) = &copy {
                                cx.write_to_clipboard(ClipboardItem::new_string(ddl.clone()));
                            }
                        }),
                )
            })
            .when(is_inline(RoutineControl::OpenInQuery), |d| {
                d.child(
                    primary_button("routine-open-query", tr("Open in Query"), None)
                        .disabled(ddl.is_none())
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            if let Some(ddl) = &ddl {
                                cx.emit(RoutineEvent::OpenInQuery(ddl.clone()));
                            }
                        })),
                )
            })
            .when(is_inline(RoutineControl::Refresh), |d| {
                d.child(
                    icon_button("routine-refresh", IconName::RefreshCw, tr("Refresh"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx))),
                )
            })
            .when(!overflow.is_empty(), |d| d.child(more_menu))
            .into_any_element()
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
                                .child(tr("Definition")),
                        )
                    }),
            )
            .when(self.ddl().is_some(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("read-only")),
                )
            })
    }
}

/// A control in the routine pane header, in fold-last-first order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RoutineControl {
    OpenInQuery,
    Copy,
    Refresh,
}

/// Splits the header's controls into inline and folded ones for a pane `pane_px` wide (the
/// header keeps ~220px for its icon, title and close button); `⋯` takes 28px when anything folds.
fn routine_header_partition(pane_px: f32) -> (Vec<RoutineControl>, Vec<RoutineControl>) {
    let controls = [
        (RoutineControl::OpenInQuery, 120.0),
        (RoutineControl::Copy, 70.0),
        (RoutineControl::Refresh, 28.0),
    ];
    let spec: Vec<(f32, bool)> = controls.iter().map(|&(_, w)| (w, false)).collect();
    let (inline, overflow) = partition_toolbar_actions((pane_px - 220.0).max(0.0), &spec, 6.0, 28.0);
    let pick = |idx: Vec<usize>| idx.into_iter().map(|i| controls[i].0).collect();
    (pick(inline), pick(overflow))
}

impl Render for RoutineView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let body =
            match &self.state {
                Loadable::Loading => empty_state(&p, tr("Loading…")).into_any_element(),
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
                            .child(tr("This object no longer exists.")),
                    )
                    .child(ghost_button("routine-close", tr("Close"), None).on_click(
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(RoutineEvent::Close)),
                    ))
                    .into_any_element(),
                Loadable::Ready(Some(RoutineDefinition { ddl: None, .. })) => {
                    empty_state(&p, tr("Definition hidden: needs SHOW_ROUTINE or ownership"))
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
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(width_probe(self.toolbar_width.clone(), cx.entity().downgrade()))
            .child(self.render_properties_strip(cx))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{RoutineControl::*, routine_header_partition};

    #[test]
    fn header_folds_at_boundaries() {
        // 120 + 70 + 28 + 2 gaps of 6 = 230, plus 220 reserved.
        let (_, overflow) = routine_header_partition(450.0);
        assert!(overflow.is_empty());
        // Below that `⋯` (28 + a 6 gap each side of the inline items) is reserved too.
        let (inline, overflow) = routine_header_partition(449.0);
        assert_eq!(inline, vec![OpenInQuery]);
        assert_eq!(overflow, vec![Copy, Refresh]);
        // Open in Query + gap + `⋯` = 154, plus 220 reserved: the primary action folds last.
        let (inline, _) = routine_header_partition(374.0);
        assert_eq!(inline, vec![OpenInQuery]);
        let (inline, overflow) = routine_header_partition(373.0);
        assert!(inline.is_empty());
        assert_eq!(overflow, vec![OpenInQuery, Copy, Refresh]);
        let (inline, overflow) = routine_header_partition(140.0);
        assert!(inline.is_empty());
        assert_eq!(overflow, vec![OpenInQuery, Copy, Refresh]);
    }
}
