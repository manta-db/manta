//! Menu items. Ported from gpui-component 0.11.0 (`src/menu/menu_item.rs` and `PopupMenuItem`
//! in `src/menu/popup_menu.rs`), licensed under Apache-2.0.

use std::rc::Rc;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::chrome::{CornerExt as _, TypeStyleExt as _, ui_rem};
use crate::ui::theme_runtime::palette;
use crate::ui::tokens::{MENU_ITEM_HEIGHT, TypeRole};

pub(super) type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
pub(super) type BoolHandler = Rc<dyn Fn(&bool, &mut Window, &mut App)>;

/// A menu entry that runs a click handler or dispatches an action.
pub struct MenuItem {
    pub(super) label: SharedString,
    pub(super) icon: Option<Icon>,
    /// `None` for a command; `Some` for an option, so an unchecked one reports its state.
    pub(super) checked: Option<bool>,
    pub(super) disabled: bool,
    pub(super) action: Option<Box<dyn Action>>,
    pub(super) handler: Option<ClickHandler>,
}

impl MenuItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            checked: None,
            disabled: false,
            action: None,
            handler: None,
        }
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Marks the item as an option; a checked one shows a check in the icon column.
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Runs on click or Enter; takes the place of the item's action.
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.handler = Some(Rc::new(handler));
        self
    }

    pub(super) fn action(mut self, action: Box<dyn Action>) -> Self {
        self.action = Some(action);
        self
    }
}

/// One rendered menu row: herdr's item height, padding and highlight.
#[derive(IntoElement)]
pub(super) struct MenuItemElement {
    id: ElementId,
    aria_label: Option<SharedString>,
    style: StyleRefinement,
    disabled: bool,
    selected: bool,
    checked: Option<bool>,
    on_click: Option<ClickHandler>,
    on_hover: Option<BoolHandler>,
    children: Vec<AnyElement>,
}

impl MenuItemElement {
    pub(super) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            aria_label: None,
            style: StyleRefinement::default(),
            disabled: false,
            selected: false,
            checked: None,
            on_click: None,
            on_hover: None,
            children: Vec::new(),
        }
    }

    pub(super) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// For assistive technology; the check mark itself is drawn by the menu.
    pub(super) fn checked(mut self, checked: Option<bool>) -> Self {
        self.checked = checked;
        self
    }

    pub(super) fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub(super) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(super) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    pub(super) fn on_hover(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_hover = Some(Rc::new(handler));
        self
    }
}

impl Styled for MenuItemElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for MenuItemElement {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for MenuItemElement {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        div()
            .id(self.id)
            .role(Role::MenuItem)
            .when_some(self.aria_label, |this, label| this.aria_label(label))
            .aria_selected(self.selected)
            .when_some(self.checked, |this, checked| {
                this.aria_toggled(if checked {
                    accesskit::Toggled::True
                } else {
                    accesskit::Toggled::False
                })
            })
            .flex()
            .flex_row()
            .relative()
            .items_center()
            .justify_between()
            .flex_shrink_0()
            .h(ui_rem(MENU_ITEM_HEIGHT))
            .px(ui_rem(8.))
            .gap(ui_rem(9.))
            .corner_md()
            .text_role(TypeRole::Menu)
            .text_color(rgb(p.text))
            .refine_style(&self.style)
            .when_some(self.on_hover, |this, on_hover| {
                this.on_hover(move |hovered, window, cx| (on_hover)(hovered, window, cx))
            })
            .when(!self.disabled, |this| {
                // Not `group_hover` on the item's own group: GPUI styles an
                // element before registering its group, and that fallback keeps
                // the pointer's item lit after a key moves the highlight away.
                this.hover(|this| this.bg(rgb(p.hover)))
                    .when(self.selected, |this| this.bg(rgb(p.selected)))
                    .when_some(self.on_click, |this, on_click| {
                        this.on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |event, window, cx| on_click(event, window, cx))
                    })
            })
            .when(self.disabled, |this| this.text_color(rgb(p.muted)))
            .children(self.children)
    }
}
