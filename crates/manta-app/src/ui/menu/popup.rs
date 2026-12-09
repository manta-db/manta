//! The menu entity. Ported from gpui-component 0.11.0 (`src/menu/popup_menu.rs`), licensed
//! under Apache-2.0. Highlight stepping and submenu placement come from [`super::nav`].

use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, POPUP_PRIORITY};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::item::{MenuItem, MenuItemElement};
use super::nav::{self, MENU_PADDING};
use super::{
    CONTEXT, Cancel, Confirm, SelectDown, SelectFirst, SelectLast, SelectLeft, SelectRight,
    SelectUp,
};
use crate::ui::chrome::{CornerExt as _, TypeStyleExt as _, ui_rem};
use crate::ui::theme_runtime::palette;
use crate::ui::tokens::TypeRole;

/// How many frames a newly opened scrollable menu waits for its items to be
/// measured before it gives up scrolling to the checked item.
const SCROLL_TO_CHECKED_FRAMES: u8 = 4;
/// Icon column and submenu chevron (px at 100%).
const ICON_PX: f32 = 14.0;
const MIN_WIDTH_PX: f32 = 200.0;
/// How far a submenu stays inside the window edges.
const WINDOW_MARGIN: f32 = 4.0;

enum Entry {
    Separator,
    Label(SharedString),
    Item(MenuItem),
    Submenu {
        icon: Option<Icon>,
        label: SharedString,
        disabled: bool,
        menu: Entity<Menu>,
    },
}

impl Entry {
    fn nav(&self) -> nav::Entry {
        match self {
            Entry::Separator => nav::Entry::Separator,
            Entry::Label(_) => nav::Entry::Label,
            Entry::Item(item) => nav::Entry::Item {
                disabled: item.disabled,
            },
            Entry::Submenu { disabled, .. } => nav::Entry::Item {
                disabled: *disabled,
            },
        }
    }

    fn is_clickable(&self) -> bool {
        self.nav() == nav::Entry::Item { disabled: false }
    }

    fn is_checked(&self) -> bool {
        matches!(self, Entry::Item(item) if item.checked == Some(true))
    }

    fn has_left_icon(&self) -> bool {
        match self {
            Entry::Item(item) => item.icon.is_some() || item.checked == Some(true),
            Entry::Submenu { icon, .. } => icon.is_some(),
            _ => false,
        }
    }
}

/// A menu: items, labels, separators and submenus, driven by mouse and keyboard.
pub struct Menu {
    pub(super) focus_handle: FocusHandle,
    entries: Vec<Entry>,
    /// The focus handle of Entity to handle actions.
    pub(super) action_context: Option<FocusHandle>,
    /// The focus to restore on dismiss. Unlike `action_context`, this does not
    /// change where actions are dispatched: they still bubble from the menu's
    /// own focus path (through the trigger element's ancestors).
    pub(super) previous_focus_handle: Option<FocusHandle>,
    /// A focus handle on the trigger's dispatch path, so shortcut hints can
    /// resolve against the key contexts the menu's actions bubble through on
    /// the very frame the menu opens. GPUI looks a handle up in the previously
    /// rendered frame, and the trigger was in it when the menu was not yet.
    pub(super) trigger_focus_handle: Option<FocusHandle>,
    selected_index: Option<usize>,
    max_height: Option<Pixels>,
    /// Design-px minimum width; scaled by `ui_rem` at render.
    min_width: Option<f32>,
    /// Where this menu was last drawn; its size places the menu and its submenus.
    pub(super) bounds: Bounds<Pixels>,
    /// Which submenu item was last drawn highlighted, and where.
    submenu_item_bounds: Option<(usize, Bounds<Pixels>)>,
    /// Where the highlighted submenu opens; updated on render.
    submenu_origin: Option<Point<Pixels>>,
    submenu_opens_left: bool,
    /// The parent menu of this menu, if this is a submenu
    parent_menu: Option<WeakEntity<Self>>,
    scrollable: bool,
    /// Frames left to scroll the checked item into view on open. Zero once
    /// done, so the user's scrolling is not overridden afterwards.
    scroll_to_checked_frames: u8,
    scroll_handle: ScrollHandle,
    key_context: Option<SharedString>,
    /// Paint priority for this menu layer. The top-level menu relies on its
    /// container to `deferred`-draw it, and each submenu is deferred once in
    /// `render_entry` with `priority + 1`, so deeper levels are drawn on top.
    /// Deferring also lets a submenu open from a `scrollable` menu: a deferred
    /// draw has no inherited content mask.
    priority: usize,
}

impl Menu {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            entries: Vec::new(),
            action_context: None,
            previous_focus_handle: None,
            trigger_focus_handle: None,
            selected_index: None,
            max_height: None,
            min_width: None,
            bounds: Bounds::default(),
            submenu_item_bounds: None,
            submenu_origin: None,
            submenu_opens_left: false,
            parent_menu: None,
            scrollable: false,
            scroll_to_checked_frames: SCROLL_TO_CHECKED_FRAMES,
            scroll_handle: ScrollHandle::default(),
            key_context: None,
            priority: POPUP_PRIORITY,
        }
    }

    pub fn build(
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(Self, &mut Window, &mut Context<Menu>) -> Self,
    ) -> Entity<Self> {
        cx.new(|cx| f(Self::new(cx), window, cx))
    }

    /// Set the focus handle of Entity to handle actions.
    ///
    /// When the menu is dismissed or before an action is triggered, the focus will be returned
    /// to this handle, and the action is dispatched to it. Submenus without their own action
    /// context use the nearest parent's.
    pub fn action_context(mut self, handle: FocusHandle) -> Self {
        self.action_context = Some(handle);
        self
    }

    /// An extra key context on the menu, next to `MantaMenu`.
    pub fn key_context(mut self, context: impl Into<SharedString>) -> Self {
        self.key_context = Some(context.into());
        self
    }

    /// Set the focus to restore when the menu is dismissed, without changing
    /// where actions are dispatched.
    pub(super) fn set_previous_focus(
        &mut self,
        handle: Option<FocusHandle>,
        cx: &mut Context<Self>,
    ) {
        self.previous_focus_handle = handle.clone();
        for menu in self.submenus() {
            menu.update(cx, |menu, cx| menu.set_previous_focus(handle.clone(), cx));
        }
    }

    /// Set the focus handle on the trigger's dispatch path that shortcut hints
    /// resolve against, without changing focus or where actions are dispatched.
    pub(super) fn set_trigger_focus(
        &mut self,
        handle: Option<FocusHandle>,
        cx: &mut Context<Self>,
    ) {
        self.trigger_focus_handle = handle.clone();
        for menu in self.submenus() {
            menu.update(cx, |menu, cx| menu.set_trigger_focus(handle.clone(), cx));
        }
    }

    fn submenus(&self) -> Vec<Entity<Menu>> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Submenu { menu, .. } => Some(menu.clone()),
                _ => None,
            })
            .collect()
    }

    /// Max height of a scrollable menu; default is half the window height, at most 450px.
    pub fn max_h(mut self, height: impl Into<Pixels>) -> Self {
        self.max_height = Some(height.into());
        self
    }

    /// Minimum width in design px (default 200); scaled with the UI size.
    pub fn min_w(mut self, width: impl Into<Pixels>) -> Self {
        self.min_width = Some(f32::from(width.into()));
        self
    }

    /// Scroll the items past the max height, with a vertical scrollbar.
    pub fn scrollable(mut self, scrollable: bool) -> Self {
        self.scrollable = scrollable;
        self
    }

    /// An item that dispatches `action`.
    pub fn menu(self, label: impl Into<SharedString>, action: Box<dyn Action>) -> Self {
        self.menu_with_disabled(label, action, false)
    }

    pub fn menu_with_disabled(
        self,
        label: impl Into<SharedString>,
        action: Box<dyn Action>,
        disabled: bool,
    ) -> Self {
        self.item(MenuItem::new(label).action(action).disabled(disabled))
    }

    /// A non-interactive label.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.entries.push(Entry::Label(label.into()));
        self
    }

    pub fn item(mut self, item: MenuItem) -> Self {
        self.entries.push(Entry::Item(item));
        self
    }

    /// A separator; skipped at the top and after another separator.
    pub fn separator(mut self) -> Self {
        if !matches!(self.entries.last(), None | Some(Entry::Separator)) {
            self.entries.push(Entry::Separator);
        }
        self
    }

    pub fn submenu(
        self,
        label: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static,
    ) -> Self {
        self.submenu_with_icon(None, label, window, cx, f)
    }

    pub fn submenu_with_icon(
        mut self,
        icon: Option<Icon>,
        label: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static,
    ) -> Self {
        let menu = Menu::build(window, cx, f);
        let parent_menu = cx.entity().downgrade();
        let priority = self.priority + 1;
        menu.update(cx, |menu, _| {
            menu.parent_menu = Some(parent_menu);
            menu.priority = priority;
        });
        self.entries.push(Entry::Submenu {
            icon,
            label: label.into(),
            disabled: false,
            menu,
        });
        self
    }

    fn active_submenu(&self) -> Option<Entity<Menu>> {
        match self.entries.get(self.selected_index?)? {
            Entry::Submenu { menu, .. } => Some(menu.clone()),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn nav_entries(&self) -> Vec<nav::Entry> {
        self.entries.iter().map(Entry::nav).collect()
    }

    fn on_click(
        &mut self,
        ix: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        window.prevent_default();
        self.selected_index = Some(ix);
        self.activate(event, window, cx);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(&ClickEvent::default(), window, cx);
    }

    fn activate(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_index.and_then(|ix| self.entries.get(ix)) else {
            return;
        };
        if !entry.is_clickable() {
            return;
        }
        match entry {
            Entry::Item(item) => {
                if let Some(handler) = item.handler.clone() {
                    handler(event, window, cx);
                } else if let Some(action) = item.action.as_ref().map(|a| a.boxed_clone()) {
                    self.dispatch_confirm_action(action, window, cx);
                }
                self.dismiss(&Cancel, window, cx)
            }
            Entry::Submenu { .. } => {
                self.select_submenu(window, cx);
            }
            _ => {}
        }
    }

    fn dispatch_confirm_action(
        &self,
        action: Box<dyn Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(context) = self.resolved_action_context(cx) {
            context.focus(window, cx);
        }
        window.dispatch_action(action, cx);
    }

    fn resolved_action_context(&self, cx: &App) -> Option<FocusHandle> {
        self.action_context.clone().or_else(|| {
            let parent = self.parent_menu.as_ref()?.upgrade()?;
            parent.read(cx).resolved_action_context(cx)
        })
    }

    fn set_selected_index(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        if self.selected_index != ix {
            self.selected_index = ix;
            if let Some(ix) = ix {
                self.scroll_handle.scroll_to_item(ix);
            }
            cx.notify();
        }
    }

    /// Scroll a scrollable menu once, as it opens, so its checked item is the
    /// first one in view, the way a native picker opens on its current value.
    ///
    /// The offset is the distance between the first item and the checked one,
    /// measured in the same frame, so it does not depend on where the just-opened
    /// container is. Items are measured on the first prepaint, so until then this
    /// asks for another frame, up to `SCROLL_TO_CHECKED_FRAMES` times.
    fn scroll_to_checked_item(&mut self, cx: &mut Context<Self>) {
        if !self.scrollable || self.scroll_to_checked_frames == 0 {
            return;
        }
        // Only a trailing separator is not rendered, so an entry's index is
        // also its index among the scroll container's children.
        let checked_ix = self.entries.iter().position(Entry::is_checked);
        let Some(ix) = checked_ix.filter(|ix| *ix > 0) else {
            self.scroll_to_checked_frames = 0;
            return;
        };
        match (
            self.scroll_handle.bounds_for_item(0),
            self.scroll_handle.bounds_for_item(ix),
        ) {
            (Some(first), Some(checked)) => {
                self.scroll_to_checked_frames = 0;
                let mut offset = self.scroll_handle.offset();
                offset.y = first.top() - checked.top();
                self.scroll_handle.set_offset(offset);
            }
            _ => {
                self.scroll_to_checked_frames -= 1;
                cx.notify();
            }
        }
    }

    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let ix = nav::step(&self.nav_entries(), self.selected_index, -1);
        self.set_selected_index(ix.or(self.selected_index), cx);
    }

    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let ix = nav::step(&self.nav_entries(), self.selected_index, 1);
        self.set_selected_index(ix.or(self.selected_index), cx);
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let ix = nav::edge(&self.nav_entries(), false);
        self.set_selected_index(ix.or(self.selected_index), cx);
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let ix = nav::edge(&self.nav_entries(), true);
        self.set_selected_index(ix.or(self.selected_index), cx);
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        let handled = if self.submenu_opens_left {
            self.select_submenu(window, cx)
        } else {
            self.unselect_submenu(cx)
        };
        if !self.opens_left_of_parent(cx) {
            self.focus_parent_menu(window, cx);
        }
        if !handled && self.parent_menu.is_none() {
            cx.propagate();
        }
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        let handled = if self.submenu_opens_left {
            self.unselect_submenu(cx)
        } else {
            self.select_submenu(window, cx)
        };
        if self.opens_left_of_parent(cx) {
            self.focus_parent_menu(window, cx);
        }
        if !handled && self.parent_menu.is_none() {
            cx.propagate();
        }
    }

    fn select_submenu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(submenu) = self.active_submenu() else {
            return false;
        };
        // Focus the submenu, so that it handles the keys.
        submenu.update(cx, |menu, cx| {
            let first = nav::edge(&menu.nav_entries(), false);
            menu.set_selected_index(first, cx);
            menu.focus_handle.focus(window, cx);
        });
        cx.notify();
        true
    }

    fn unselect_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(submenu) = self.active_submenu() else {
            return false;
        };
        submenu.update(cx, |menu, cx| menu.set_selected_index(None, cx));
        true
    }

    fn focus_parent_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.parent_menu.as_ref().and_then(|p| p.upgrade()) else {
            return;
        };
        self.selected_index = None;
        parent.update(cx, |menu, cx| {
            menu.focus_handle.focus(window, cx);
            cx.notify();
        });
    }

    fn opens_left_of_parent(&self, cx: &App) -> bool {
        self.parent_menu
            .as_ref()
            .and_then(|p| p.upgrade())
            .is_some_and(|parent| parent.read(cx).submenu_opens_left)
    }

    /// Dismiss the menu and the entire parent chain, same as macOS menus.
    fn dismiss(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_index = None;
        cx.emit(DismissEvent);

        // Focus back to the previous focused handle, unless the item's click
        // handler has already moved focus elsewhere (e.g. opened a dialog and
        // focused its input) -- stealing focus back would break that.
        let focus_moved_away =
            window.focused(cx).is_some() && !self.focus_handle.contains_focused(window, cx);
        if !focus_moved_away
            && let Some(handle) = self
                .previous_focus_handle
                .as_ref()
                .or(self.action_context.as_ref())
        {
            window.focus(handle, cx);
        }

        if let Some(parent_menu) = self.parent_menu.clone() {
            _ = parent_menu.update(cx, |menu, cx| menu.dismiss(&Cancel, window, cx));
        }
    }

    fn on_mouse_down_out(
        &mut self,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Do not dismiss on a click inside the parent menu.
        if let Some(parent) = self.parent_menu.as_ref().and_then(|p| p.upgrade())
            && parent.read(cx).bounds.contains(&e.position)
        {
            return;
        }
        // With a submenu open the click may be inside it; let the submenu handle
        // it, otherwise the submenu is dismissed before its item's `on_click`.
        if self.active_submenu().is_some() {
            return;
        }
        self.dismiss(&Cancel, window, cx);
    }

    fn render_key_binding(
        &self,
        action: &dyn Action,
        window: &mut Window,
        cx: &App,
    ) -> Option<Div> {
        // Each handle names a dispatch path GPUI can resolve in the previously
        // rendered frame: the explicit action target, the trigger the menu
        // opened from, the focus the menu interrupted, then the menu's own path
        // once it has been rendered. A binding without a key context is the
        // last resort.
        let action_context = self.resolved_action_context(cx);
        let kbd = [
            action_context.as_ref(),
            self.trigger_focus_handle.as_ref(),
            self.previous_focus_handle.as_ref(),
            Some(&self.focus_handle),
        ]
        .into_iter()
        .flatten()
        .find_map(|handle| Kbd::binding_for_action_in(action, handle, window))
        .or_else(|| Kbd::global_binding_for_action(action, window))?;
        Some(
            div()
                .flex_shrink_0()
                .text_role(TypeRole::Micro)
                .text_color(rgb(palette(cx).muted))
                .child(kbd.appearance(false)),
        )
    }

    fn render_icon(has_icon: bool, checked: bool, icon: Option<Icon>, cx: &App) -> Option<Icon> {
        if !has_icon {
            return None;
        }
        let icon = match icon {
            Some(icon) => icon,
            None if checked => Icon::new(IconName::Check),
            None => Icon::empty(),
        };
        Some(
            icon.size(ui_rem(ICON_PX))
                .text_color(rgb(palette(cx).muted)),
        )
    }

    /// Where the highlighted submenu opens, from where it and its item were last drawn.
    fn update_submenu_placement(&mut self, window: &Window, cx: &App) {
        let item = self
            .submenu_item_bounds
            .filter(|(ix, _)| Some(*ix) == self.selected_index)
            .map(|(_, bounds)| bounds);
        let (Some(submenu), Some(item)) = (self.active_submenu(), item) else {
            self.submenu_origin = None;
            return;
        };
        let sub = submenu.read(cx).bounds.size;
        let viewport = window.viewport_size();
        let parent = (
            f32::from(self.bounds.origin.x),
            f32::from(item.origin.y),
            f32::from(self.bounds.size.width),
            f32::from(item.size.height),
        );
        // shortcut: nav assumes the 5px padding at 100% scale, so at other UI scales the
        // submenu's first item sits a pixel or two off its parent item; pass the scaled
        // padding to nav if that shows.
        let (x, y) = nav::place_submenu(
            parent,
            (f32::from(sub.width), f32::from(sub.height)),
            (f32::from(viewport.width), f32::from(viewport.height)),
            WINDOW_MARGIN,
        );
        self.submenu_opens_left = x < parent.0;
        self.submenu_origin = Some(point(px(x), px(y)));
    }

    fn render_entry(
        &self,
        ix: usize,
        entry: &Entry,
        has_left_icon: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let selected = self.selected_index == Some(ix);
        let is_submenu = matches!(entry, Entry::Submenu { .. });

        let this = MenuItemElement::new(ix)
            .selected(selected)
            .on_hover(cx.listener(move |this, hovered, window, cx| {
                if *hovered {
                    // Pointing elsewhere closes the open submenu; take back
                    // the focus the keyboard may have moved into it.
                    if this.selected_index != Some(ix)
                        && this.active_submenu().is_some_and(|submenu| {
                            submenu.focus_handle(cx).contains_focused(window, cx)
                        })
                    {
                        this.focus_handle.focus(window, cx);
                    }
                    this.selected_index = Some(ix);
                } else if !is_submenu
                    && this.selected_index == Some(ix)
                    // A key press ends hover under a still pointer; keep the
                    // highlight so the next arrow key moves on from this item.
                    && !window.last_input_was_keyboard()
                {
                    this.selected_index = None;
                }
                cx.notify();
            }));
        let click =
            cx.listener(move |this, event, window, cx| this.on_click(ix, event, window, cx));

        match entry {
            Entry::Separator => div()
                .h(px(1.))
                .mx(ui_rem(7.))
                .my(ui_rem(4.))
                .bg(rgb(p.border))
                .into_any_element(),
            Entry::Label(label) => this
                .aria_label(label.clone())
                .disabled(true)
                .cursor_default()
                .children(Self::render_icon(has_left_icon, false, None, cx))
                .child(div().flex_1().child(label.clone()))
                .into_any_element(),
            Entry::Item(item) => {
                let key = item
                    .action
                    .as_ref()
                    .and_then(|action| self.render_key_binding(action.as_ref(), window, cx));
                this.aria_label(item.label.clone())
                    .checked(item.checked)
                    .when(!item.disabled, |this| this.on_click(click))
                    .disabled(item.disabled)
                    .children(Self::render_icon(
                        has_left_icon,
                        item.checked == Some(true),
                        item.icon.clone(),
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(item.label.clone())
                            .children(key),
                    )
                    .into_any_element()
            }
            Entry::Submenu {
                icon,
                label,
                menu,
                disabled,
            } => {
                let view = cx.entity().downgrade();
                this.aria_label(label.clone())
                    .when(!disabled, |this| this.on_click(click))
                    .disabled(*disabled)
                    .children(Self::render_icon(has_left_icon, false, icon.clone(), cx))
                    .child(div().flex_1().child(label.clone()))
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(ui_rem(ICON_PX))
                            .text_color(rgb(p.muted)),
                    )
                    .when(selected, |this| {
                        this.on_prepaint(move |bounds, _, cx| {
                            _ = view.update(cx, |menu, cx| {
                                if menu.submenu_item_bounds != Some((ix, bounds)) {
                                    menu.submenu_item_bounds = Some((ix, bounds));
                                    cx.notify();
                                }
                            });
                        })
                    })
                    .when_some(self.submenu_origin.filter(|_| selected), |this, origin| {
                        this.child(
                            deferred(
                                anchored()
                                    .position(origin)
                                    .child(div().id("submenu").occlude().child(menu.clone())),
                            )
                            .with_priority(self.priority + 1),
                        )
                    })
                    .into_any_element()
            }
        }
    }
}

impl EventEmitter<DismissEvent> for Menu {}

impl Focusable for Menu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_submenu_placement(window, cx);
        self.scroll_to_checked_item(cx);

        let p = palette(cx);
        let view = cx.entity();
        let count = self.entries.len();
        let max_height = self.max_height.unwrap_or_else(|| {
            let window_half_height = window.window_bounds().get_bounds().size.height * 0.5;
            window_half_height.min(rems(28.125).to_pixels(window.rem_size()))
        });
        let has_left_icon = self.entries.iter().any(Entry::has_left_icon);
        let key_context = match &self.key_context {
            Some(extra) => format!("{CONTEXT} {extra}"),
            None => CONTEXT.to_string(),
        };

        v_flex()
            .id("manta-menu")
            .role(Role::Menu)
            .key_context(key_context.as_str())
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::dismiss))
            .on_mouse_down_out(cx.listener(Self::on_mouse_down_out))
            .bg(rgb(p.popover))
            .border_1()
            .border_color(rgb(p.popover_border))
            .corner_popover()
            .shadow_lg()
            .text_color(rgb(p.text))
            .relative()
            .occlude()
            .child(
                v_flex()
                    .id("items")
                    .p(ui_rem(MENU_PADDING))
                    .min_w(ui_rem(self.min_width.unwrap_or(MIN_WIDTH_PX)))
                    .max_w(rems(31.25))
                    .when(self.scrollable, |this| {
                        this.max_h(max_height)
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                    })
                    .children(
                        self.entries
                            .iter()
                            .enumerate()
                            // Ignore last separator
                            .filter(|(ix, entry)| {
                                !(*ix + 1 == count && matches!(entry, Entry::Separator))
                            })
                            .map(|(ix, entry)| {
                                self.render_entry(ix, entry, has_left_icon, window, cx)
                            }),
                    ),
            )
            // Measure on this element, not on the scrolling `items` container:
            // the probe is a full-size absolute child, which would count as
            // scrollable content there.
            .on_prepaint(move |bounds, _, cx| {
                view.update(cx, |menu, cx| {
                    let resized = menu.bounds.size != bounds.size;
                    menu.bounds = bounds;
                    if resized {
                        // A new size re-places this menu (context menu) and its
                        // place beside the parent item (submenu).
                        cx.notify();
                        if let Some(parent) = menu.parent_menu.as_ref().and_then(|p| p.upgrade()) {
                            parent.update(cx, |_, cx| cx.notify());
                        }
                    }
                });
            })
            .when(self.scrollable, |this| {
                this.vertical_scrollbar(&self.scroll_handle)
            })
    }
}
