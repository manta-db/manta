//! Menus opened from a button. Ported from gpui-component 0.11.0
//! (`src/menu/dropdown_menu.rs`), licensed under Apache-2.0. The library's `Popover` still
//! anchors the menu to its trigger.

use std::rc::Rc;

use gpui_kit::component::Selectable;
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::item::BoolHandler;
use super::popup::Menu;
use crate::ui::button::MantaButton;

type MenuBuilder = Rc<dyn Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu>;

/// Opens a [`Menu`] from a button.
pub trait DropdownMenuExt:
    Styled + Selectable + InteractiveElement + IntoElement + 'static
{
    /// A dropdown menu anchored to the trigger's top-left corner.
    fn dropdown_menu(
        self,
        f: impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static,
    ) -> DropdownMenuPopover<Self> {
        self.dropdown_menu_with_anchor(Anchor::TopLeft, f)
    }

    /// A dropdown menu anchored to the given corner.
    fn dropdown_menu_with_anchor(
        mut self,
        anchor: impl Into<Anchor>,
        f: impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static,
    ) -> DropdownMenuPopover<Self> {
        let id = self.interactivity().element_id.clone().unwrap_or(0.into());
        DropdownMenuPopover {
            id: SharedString::from(format!("manta-dropdown-menu:{:?}", id)).into(),
            anchor: anchor.into(),
            trigger: self,
            builder: Rc::new(f),
            on_open_change: None,
        }
    }
}

impl DropdownMenuExt for MantaButton {}

#[derive(IntoElement)]
pub struct DropdownMenuPopover<T: Selectable + IntoElement + 'static> {
    id: ElementId,
    anchor: Anchor,
    trigger: T,
    builder: MenuBuilder,
    on_open_change: Option<BoolHandler>,
}

impl<T: Selectable + IntoElement + 'static> DropdownMenuPopover<T> {
    /// Called with the new open state when the menu opens or closes.
    pub fn on_open_change(
        mut self,
        callback: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Rc::new(callback));
        self
    }
}

#[derive(Default)]
struct DropdownMenuState {
    menu: Option<Entity<Menu>>,
}

impl<T: Selectable + IntoElement + 'static> RenderOnce for DropdownMenuPopover<T> {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        TriggerFocus {
            id: self.id.clone(),
            build: Some(Box::new(move |trigger_focus, window, cx| {
                self.render_popover(trigger_focus, window, cx)
                    .into_any_element()
            })),
        }
    }
}

impl<T: Selectable + IntoElement + 'static> DropdownMenuPopover<T> {
    fn render_popover(
        self,
        trigger_focus: FocusHandle,
        window: &mut Window,
        cx: &mut App,
    ) -> Popover {
        let builder = self.builder.clone();
        let menu_state =
            window.use_keyed_state(self.id.clone(), cx, |_, _| DropdownMenuState::default());

        Popover::new(SharedString::from(format!("popover:{}", self.id)))
            .appearance(false)
            .overlay_closable(false)
            .trigger(self.trigger)
            .anchor(self.anchor)
            .when_some(self.on_open_change, |this, callback| {
                this.on_open_change(move |open, window, cx| callback(open, window, cx))
            })
            .content(move |_, window, cx| {
                // `content` runs on every render, so the menu is built once and
                // kept in state; it is dropped on dismiss so the next open
                // rebuilds its items.
                if let Some(menu) = menu_state.read(cx).menu.clone() {
                    return menu;
                }
                let builder = builder.clone();
                let menu = Menu::build(window, cx, move |menu, window, cx| {
                    builder(menu, window, cx)
                });
                menu.update(cx, |menu, cx| {
                    menu.set_trigger_focus(Some(trigger_focus.clone()), cx)
                });
                menu_state.update(cx, |state, _| state.menu = Some(menu.clone()));
                menu.focus_handle(cx).focus(window, cx);

                // Hold Weak handles here, not strong clones: the listener lives
                // as long as `menu`, which `menu_state` owns, so a strong capture
                // would close the cycle `menu_state -> menu -> listener ->
                // menu_state` and leak both when the trigger stops being rendered
                // while the menu is open.
                let popover_state = cx.entity().downgrade();
                window
                    .subscribe(&menu, cx, {
                        let menu_state = menu_state.downgrade();
                        move |_, _: &DismissEvent, window, cx| {
                            if let Some(popover_state) = popover_state.upgrade() {
                                popover_state.update(cx, |state, cx| state.dismiss(window, cx));
                            }
                            _ = menu_state.update(cx, |state, _| state.menu = None);
                        }
                    })
                    .detach();
                menu
            })
    }
}

type TriggerFocusBuild = Box<dyn FnOnce(FocusHandle, &mut Window, &mut App) -> AnyElement>;

/// Registers a focus handle on the trigger's dispatch node without ever
/// focusing it, so the menu opened from the trigger can resolve its shortcut
/// hints against the trigger's key contexts on the frame it opens. GPUI looks
/// a handle up in the previously rendered frame; the trigger was in it when
/// the menu was not yet.
struct TriggerFocus {
    id: ElementId,
    build: Option<TriggerFocusBuild>,
}

#[derive(Default)]
struct TriggerFocusState {
    focus_handle: Option<FocusHandle>,
}

struct TriggerFocusFrame {
    focus_handle: FocusHandle,
    child: AnyElement,
}

impl Element for TriggerFocus {
    type RequestLayoutState = TriggerFocusFrame;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let focus_handle =
            window.with_optional_element_state::<TriggerFocusState, _>(id, |state, _| {
                let mut state = state.flatten().unwrap_or_default();
                let focus_handle = state
                    .focus_handle
                    .get_or_insert_with(|| cx.focus_handle())
                    .clone();
                (focus_handle, Some(state))
            });
        let build = self.build.take().expect("TriggerFocus is laid out once");
        let mut child = build(focus_handle.clone(), window, cx);
        let layout_id = child.request_layout(window, cx);
        (
            layout_id,
            TriggerFocusFrame {
                focus_handle,
                child,
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        frame: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_focus_handle(&frame.focus_handle, cx);
        frame.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        frame: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        frame.child.paint(window, cx);
    }
}
