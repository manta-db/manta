//! Manta's button. Ported from gpui-component 0.11.0 (`src/button/button.rs`,
//! `src/button/button_icon.rs` and the focus helpers in `src/styled.rs`),
//! licensed under Apache-2.0. Behaviour and colours are the library's; the
//! library's `Size` table is replaced by herdr's metrics ([`ButtonSize`]), and
//! only the variants Manta uses are kept.

use crate::i18n::tr;
use crate::trf;
use gpui_kit::assets::IconName;
use gpui_kit::base::{Button as BaseButton, StyledExt as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, GlobalState, Icon, Selectable, Sizable as _, Size, h_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;
use std::sync::Arc;

use super::chrome::{CornerExt as _, TypeStyleExt as _, ui_rem};
use super::components::tooltip_sized;
use super::menu::{DropdownMenuExt, Menu};
use super::theme_runtime::palette;
use super::tokens::{
    COMPACT_HEIGHT, CONTROL_HEIGHT, DIALOG_BUTTON_HEIGHT, ICON_BUTTON, ICON_BUTTON_SM, RADIUS_MD,
    RADIUS_POPOVER, RADIUS_SM, TypeRole,
};

/// Ink of the focus line a filled button draws inside its fill: its own
/// foreground, which the theme already keeps legible against that fill.
const FOCUS_LINE_OPACITY: f32 = 0.6;
const FOCUS_RING_WIDTH: Pixels = px(3.);
const FOCUS_RING_OPACITY: f32 = 0.5;
const FOCUS_LINE_GAP: f32 = 0.125;
/// The loading spinner replaces the icon at this size (px at 100%).
const SPINNER_PX: f32 = 12.0;
/// The trailing dropdown caret (px at 100%).
const CARET_PX: f32 = 12.0;

type SplitMenu = Rc<dyn Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu>;

/// Herdr's button sizes. Labeled: `Compact`, `Regular`, `Dialog`; icon-only:
/// `Icon`, `IconSm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonSize {
    Compact,
    #[default]
    Regular,
    Dialog,
    Icon,
    IconSm,
}

/// Pixel metrics at 100% UI scale. `px`, `gap` and `text_px` are 0 for
/// icon-only sizes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ButtonMetrics {
    pub height: f32,
    pub px: f32,
    pub gap: f32,
    pub text_px: f32,
    pub icon_px: f32,
    pub radius: f32,
}

impl ButtonSize {
    pub const fn metrics(self) -> ButtonMetrics {
        let text_px = self.text_role().px_at_100();
        let (height, px, gap, text_px, icon_px, radius) = match self {
            Self::Compact => (COMPACT_HEIGHT, 8.0, 5.0, text_px, 13.0, RADIUS_SM),
            Self::Regular => (CONTROL_HEIGHT, 10.0, 6.0, text_px, 14.0, RADIUS_MD),
            Self::Dialog => (
                DIALOG_BUTTON_HEIGHT,
                14.0,
                6.0,
                text_px,
                14.0,
                RADIUS_POPOVER,
            ),
            Self::Icon => (ICON_BUTTON, 0.0, 0.0, 0.0, 15.0, RADIUS_MD),
            Self::IconSm => (ICON_BUTTON_SM, 0.0, 0.0, 0.0, 14.0, RADIUS_SM),
        };
        ButtonMetrics {
            height,
            px,
            gap,
            text_px,
            icon_px,
            radius,
        }
    }

    const fn text_role(self) -> TypeRole {
        match self {
            Self::Regular => TypeRole::Control,
            _ => TypeRole::Secondary,
        }
    }

    /// The radius from [`Self::metrics`], applied through `CornerExt`.
    fn corner<E: Styled>(self, element: E) -> E {
        match self {
            Self::Compact | Self::IconSm => element.corner_sm(),
            Self::Regular | Self::Icon => element.corner_md(),
            Self::Dialog => element.corner_popover(),
        }
    }
}

/// Whether `key` activates a focused button: GPUI fires a focused element's
/// `on_click` on exactly these keys, unmodified.
pub fn button_activates(key: &str) -> bool {
    matches!(key, "enter" | "space")
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Variant {
    #[default]
    Default,
    Primary,
    Ghost,
    Danger,
    Success,
}

/// A button: label and/or icon, herdr sizes, library colours, focus ring,
/// Enter/Space activation.
#[derive(IntoElement)]
pub struct MantaButton {
    id: ElementId,
    base: BaseButton,
    label: Option<SharedString>,
    icon: Option<Icon>,
    accessibility_label: Option<SharedString>,
    tooltip: Option<SharedString>,
    variant: Variant,
    outline: bool,
    size: ButtonSize,
    selected: bool,
    disabled: bool,
    loading: bool,
    expanded: Option<bool>,
    dropdown_caret: bool,
    icon_size: Option<f32>,
    content_gap: Option<f32>,
    focus_handle: Option<FocusHandle>,
    split: Option<(Anchor, SplitMenu)>,
}

impl MantaButton {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            base: BaseButton::new(id.clone()),
            id,
            label: None,
            icon: None,
            accessibility_label: None,
            tooltip: None,
            variant: Variant::Default,
            outline: false,
            size: ButtonSize::default(),
            selected: false,
            disabled: false,
            loading: false,
            expanded: None,
            dropdown_caret: false,
            icon_size: None,
            content_gap: None,
            focus_handle: None,
            split: None,
        }
    }

    /// Without a label the button is icon-only and square.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn primary(mut self) -> Self {
        self.variant = Variant::Primary;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.variant = Variant::Ghost;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = Variant::Danger;
        self
    }

    pub fn success(mut self) -> Self {
        self.variant = Variant::Success;
        self
    }

    pub fn outline(mut self) -> Self {
        self.outline = true;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// Icon size in design px, replacing the size's metrics value.
    pub fn icon_size(mut self, px: f32) -> Self {
        self.icon_size = Some(px);
        self
    }

    /// Icon-to-label gap in design px, replacing the size's metrics value.
    pub fn content_gap(mut self, px: f32) -> Self {
        self.content_gap = Some(px);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Shows a spinner in place of the icon and ignores the pointer.
    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    /// Shown on hover; also the button's accessible description.
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// The announced name when the visible label is not it (or there is none).
    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Expose whether the disclosure this button controls is expanded.
    pub fn aria_expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// Show a trailing caret: the button opens a menu.
    pub fn dropdown_caret(mut self, dropdown_caret: bool) -> Self {
        self.dropdown_caret = dropdown_caret;
        self
    }

    /// Split button: this button plus a chevron half that opens a menu below it.
    pub fn split(
        self,
        f: impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static,
    ) -> Self {
        self.split_with_anchor(Anchor::TopLeft, f)
    }

    /// [`Self::split`] with the menu's anchor corner, as in `dropdown_menu_with_anchor`.
    pub fn split_with_anchor(
        mut self,
        anchor: Anchor,
        f: impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static,
    ) -> Self {
        self.split = Some((anchor, Rc::new(f)));
        self
    }

    /// Runs on pointer click and on Enter/Space while focused.
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.base = self.base.on_click(handler);
        self
    }

    /// Use a caller-owned focus handle instead of the button's own.
    pub fn track_focus(mut self, focus_handle: &FocusHandle) -> Self {
        self.focus_handle = Some(focus_handle.clone());
        self
    }

    pub fn tab_index(mut self, tab_index: isize) -> Self {
        self.base = self.base.tab_index(tab_index);
        self
    }

    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.base = self.base.tab_stop(tab_stop);
        self
    }
}

/// Popovers and dropdown menus mark their trigger open; open looks selected,
/// as in the library.
impl Selectable for MantaButton {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl Styled for MantaButton {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for MantaButton {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl RenderOnce for MantaButton {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        match self.split.take() {
            Some((anchor, menu)) => self.render_split(anchor, menu, cx).into_any_element(),
            None => self.render_button(window, cx).into_any_element(),
        }
    }
}

impl MantaButton {
    /// The two halves share one outer radius and sit 1px apart on a `border` line; each is
    /// its own Tab stop.
    fn render_split(self, anchor: Anchor, menu: SplitMenu, cx: &App) -> Div {
        let chevron_label = match &self.label {
            Some(label) => trf!("{label} options", label = label),
            None => tr("More options").to_string(),
        };
        let chevron = MantaButton::new(ElementId::NamedChild(
            Arc::new(self.id.clone()),
            "menu".into(),
        ))
        .icon(Icon::new(IconName::ChevronDown))
        .accessibility_label(chevron_label)
        .size(self.size)
        .disabled(self.disabled)
        .map(|mut this| {
            this.variant = self.variant;
            this.outline = self.outline;
            this
        })
        .rounded_l(px(0.));
        let chevron =
            DropdownMenuExt::dropdown_menu_with_anchor(chevron, anchor, move |m, window, cx| {
                menu(m, window, cx)
            });
        h_flex()
            .flex_shrink_0()
            .child(self.rounded_r(px(0.)))
            .child(div().w(px(1.)).self_stretch().bg(rgb(palette(cx).border)))
            .child(chevron)
    }

    fn render_button(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let variant = self.variant;
        let outline = self.outline;
        let disabled = self.disabled;
        let selected = self.selected;
        let loading = self.loading;
        // A loading button is as inert as a disabled one, but keeps its look.
        let interactive = !(disabled || loading);
        let m = self.size.metrics();
        let normal = variant.normal(outline, cx);
        let hovered = variant.hovered(outline, cx);
        let active = variant.active(outline, cx);
        let selected_style = variant.selected(outline, cx);
        let disabled_style = variant.disabled(outline, cx);
        let focus_line = if variant == Variant::Ghost {
            FocusLine::Edge
        } else {
            FocusLine::Inside(normal.fg.opacity(FOCUS_LINE_OPACITY))
        };

        let focus_handle = self.focus_handle.clone().unwrap_or_else(|| {
            window
                .use_keyed_state(self.id.clone(), cx, |_, cx| cx.focus_handle())
                .read(cx)
                .clone()
        });
        let is_focused = focus_handle.is_focused(window);

        let mut base = self.base;
        let instance_style = base.style().clone();
        let icon_only = self.label.is_none();
        let root = self
            .size
            .corner(base)
            .cursor_default()
            .flex_shrink_0()
            .map(|this| {
                if icon_only {
                    this.size(ui_rem(m.height))
                } else {
                    this.h(ui_rem(m.height)).px(ui_rem(m.px))
                }
            })
            .when(variant == Variant::Default || outline, |this| {
                this.border_1()
            })
            .when(!disabled && !selected, |this| {
                this.border_color(normal.border)
                    .bg(normal.bg)
                    .text_color(normal.fg)
                    // A loading button must not react to the pointer.
                    .when(interactive, |this| {
                        this.active(|this| {
                            this.bg(active.bg)
                                .border_color(active.border)
                                .text_color(active.fg)
                        })
                    })
            })
            .hover(|this| {
                // Always register the hover style: GPUI only refreshes the cached
                // hover state while one is present. If a selected button skipped it,
                // the stale state would keep hover colors after unselecting.
                if !interactive || selected {
                    return this;
                }
                this.bg(hovered.bg)
                    .border_color(hovered.border)
                    .text_color(hovered.fg)
            })
            .line_height(relative(1.25))
            .refine_style(&instance_style);

        let accessibility_label = self.accessibility_label.or_else(|| self.label.clone());
        let icon = if loading {
            let spinner_px = ui_rem(SPINNER_PX).to_pixels(window.rem_size());
            Some(
                Spinner::new()
                    .with_size(Size::Size(spinner_px))
                    .into_any_element(),
            )
        } else {
            self.icon
                .map(|icon| icon.size(ui_rem(self.icon_size.unwrap_or(m.icon_px))).into_any_element())
        };
        let content = h_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .justify_center()
            .gap(ui_rem(self.content_gap.unwrap_or(m.gap)))
            .text_role(self.size.text_role())
            .font_weight(if selected {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .children(icon)
            .when_some(self.label, |this, label| {
                this.child(
                    div()
                        .min_w_0()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(label),
                )
            })
            .when(self.dropdown_caret, |this| {
                this.justify_between().child(
                    Icon::new(IconName::ChevronDown)
                        .size(ui_rem(CARET_PX))
                        .text_color(normal.fg.opacity(0.75)),
                )
            });

        root.selected(selected)
            .disabled(disabled)
            // Base layers semantic states over the builder chain, so the caller's
            // own style is replayed inside each state to keep it the closest layer.
            .styles(|styles| {
                styles
                    .selected(|style| {
                        style
                            .bg(selected_style.bg)
                            .border_color(selected_style.border)
                            .text_color(selected_style.fg)
                            .refine_style(&instance_style)
                    })
                    .disabled(|style| {
                        style
                            .bg(disabled_style.bg)
                            .text_color(disabled_style.fg)
                            .border_color(disabled_style.border)
                            .shadow_none()
                            .refine_style(&instance_style)
                    })
            })
            .when_some(accessibility_label, |this, label| {
                this.accessibility_label(label)
            })
            // Like an HTML `title`, the tooltip describes the button.
            .when_some(self.tooltip.clone(), |this, tooltip| {
                this.aria_description(tooltip)
            })
            .when_some(self.expanded, |this, expanded| this.aria_expanded(expanded))
            .track_focus(&focus_handle)
            .child(content)
            // Fade the whole button while loading, so every variant dims alike.
            .when(loading && !disabled, |this| this.opacity(0.8))
            .when(!disabled, |this| {
                this.on_any_mouse_down(move |event, window, cx| {
                    // A press with any mouse button must not focus the button.
                    window.prevent_default();
                    if event.button != MouseButton::Left {
                        return;
                    }
                    if loading {
                        cx.stop_propagation();
                        return;
                    }
                    // Pressing a button must not start the window-level text selection.
                    GlobalState::suppress_text_selection(cx);
                })
            })
            // Replaces the caller's handler: a loading button swallows the click.
            .when(loading, |this| {
                this.on_click(|_, _, cx| cx.stop_propagation())
            })
            .when_some(self.tooltip, |this, tooltip| {
                this.tooltip(move |window, cx| {
                    tooltip_sized(Tooltip::new(tooltip.clone())).build(window, cx)
                })
            })
            .when(is_focused, |this| focus_style(this, focus_line, window, cx))
    }
}

#[derive(Clone, Copy)]
struct VariantStyle {
    bg: Background,
    border: Hsla,
    fg: Hsla,
}

#[derive(Clone, Copy)]
enum StyleState {
    Normal,
    Hovered,
    Active,
}

impl Variant {
    fn outline_background(self, state: StyleState, cx: &App) -> Background {
        let t = &cx.theme().tokens;
        let (token, alpha) = match (self, state) {
            (Self::Default, StyleState::Normal) => return cx.theme().input_background().into(),
            (Self::Default, StyleState::Hovered) => {
                return cx
                    .theme()
                    .input
                    .mix_oklab(cx.theme().transparent, 0.5)
                    .into();
            }
            (Self::Default, StyleState::Active) => {
                return cx
                    .theme()
                    .input
                    .mix_oklab(cx.theme().transparent, 0.7)
                    .into();
            }
            (Self::Ghost, _) => return cx.theme().transparent.into(),
            (Self::Primary, StyleState::Normal) => (t.primary, 0.1),
            (Self::Primary, StyleState::Hovered) => (t.primary_hover, 0.2),
            (Self::Primary, StyleState::Active) => (t.primary_active, 0.4),
            (Self::Danger, StyleState::Normal) => (t.danger, 0.1),
            (Self::Danger, StyleState::Hovered) => (t.danger_hover, 0.2),
            (Self::Danger, StyleState::Active) => (t.danger_active, 0.4),
            (Self::Success, StyleState::Normal) => (t.success, 0.1),
            (Self::Success, StyleState::Hovered) => (t.success_hover, 0.2),
            (Self::Success, StyleState::Active) => (t.success_active, 0.4),
        };
        token.background.opacity(alpha)
    }

    fn bg_color(self, outline: bool, cx: &App) -> Background {
        if outline {
            return self.outline_background(StyleState::Normal, cx);
        }
        let t = &cx.theme().tokens;
        match self {
            Self::Default => t.button.into(),
            Self::Primary => t.button_primary.into(),
            Self::Danger => t.button_danger.into(),
            Self::Success => t.button_success.into(),
            Self::Ghost => cx.theme().transparent.into(),
        }
    }

    fn text_color(self, outline: bool, cx: &App) -> Hsla {
        let theme = cx.theme();
        match self {
            Self::Default => theme.button_foreground,
            Self::Ghost => theme.secondary_foreground,
            Self::Primary if outline => theme.primary,
            Self::Primary => theme.button_primary_foreground,
            Self::Danger if outline => theme.danger,
            Self::Danger => theme.button_danger_foreground,
            Self::Success if outline => theme.success,
            Self::Success => theme.button_success_foreground,
        }
    }

    fn border_color(self, outline: bool, cx: &App) -> Hsla {
        let theme = cx.theme();
        match self {
            Self::Default => theme.input,
            Self::Primary => theme.primary,
            Self::Danger if outline => theme.danger.mix_oklab(transparent_white(), 0.4),
            Self::Danger => theme.button_danger,
            Self::Success if outline => theme.success.mix_oklab(transparent_white(), 0.4),
            Self::Success => theme.button_success,
            Self::Ghost => theme.transparent,
        }
    }

    fn normal(self, outline: bool, cx: &App) -> VariantStyle {
        VariantStyle {
            bg: self.bg_color(outline, cx),
            border: self.border_color(outline, cx),
            fg: self.text_color(outline, cx),
        }
    }

    fn hovered(self, outline: bool, cx: &App) -> VariantStyle {
        let t = &cx.theme().tokens;
        let bg: Background = match self {
            Self::Ghost => {
                let accent: Background = t.accent.into();
                if cx.theme().mode.is_dark() {
                    accent.opacity(0.5)
                } else {
                    accent
                }
            }
            _ if outline => self.outline_background(StyleState::Hovered, cx),
            Self::Default => t.button_hover.into(),
            Self::Primary => t.button_primary_hover.into(),
            Self::Danger => t.button_danger_hover.into(),
            Self::Success => t.button_success_hover.into(),
        };
        let fg = match self {
            Self::Ghost => cx.theme().accent_foreground,
            _ => self.text_color(outline, cx),
        };
        VariantStyle {
            bg,
            border: self.border_color(outline, cx),
            fg,
        }
    }

    fn active(self, outline: bool, cx: &App) -> VariantStyle {
        let t = &cx.theme().tokens;
        let bg: Background = match self {
            Self::Ghost => t.button_active.into(),
            _ if outline => self.outline_background(StyleState::Active, cx),
            Self::Default => t.button_active.into(),
            Self::Primary => t.button_primary_active.into(),
            Self::Danger => t.button_danger_active.into(),
            Self::Success => t.button_success_active.into(),
        };
        VariantStyle {
            bg,
            border: self.border_color(outline, cx),
            fg: self.text_color(outline, cx),
        }
    }

    fn selected(self, outline: bool, cx: &App) -> VariantStyle {
        if outline {
            return self.active(outline, cx);
        }
        let t = &cx.theme().tokens;
        let bg: Background = match self {
            Self::Default => t.button_active.into(),
            Self::Primary => t.button_primary_active.into(),
            Self::Ghost => t.secondary_active.into(),
            Self::Danger => t.button_danger_active.into(),
            Self::Success => t.button_success_active.into(),
        };
        VariantStyle {
            bg,
            border: self.border_color(outline, cx),
            fg: self.text_color(false, cx),
        }
    }

    fn disabled(self, outline: bool, cx: &App) -> VariantStyle {
        let theme = cx.theme();
        let fg = theme.muted_foreground.opacity(0.5);
        let (bg, border) = if outline {
            (
                self.outline_background(StyleState::Normal, cx).opacity(0.5),
                self.border_color(true, cx).opacity(0.5),
            )
        } else {
            let t = &theme.tokens;
            match self {
                Self::Default => (
                    theme.input_background().opacity(0.5).into(),
                    theme.input.opacity(0.5),
                ),
                Self::Ghost => (theme.transparent.into(), theme.transparent),
                Self::Primary => (
                    t.button_primary.background.opacity(0.15),
                    theme.button_primary.opacity(0.15),
                ),
                Self::Danger => (
                    t.button_danger.background.opacity(0.15),
                    theme.button_danger.opacity(0.15),
                ),
                Self::Success => (
                    t.button_success.background.opacity(0.15),
                    theme.button_success.opacity(0.15),
                ),
            }
        };
        VariantStyle { bg, border, fg }
    }
}

/// Where a borderless element draws its 1px focus line when the theme's
/// `focus_ring` is off.
#[derive(Clone, Copy)]
enum FocusLine {
    /// On the element's edge, in the `ring` colour, for elements without a fill.
    Edge,
    /// Inset from the edge, in the given colour, for filled elements.
    Inside(Hsla),
}

/// The library's focus look: an outside ring when the theme turns it on,
/// otherwise a `ring` border, or a 1px line placed by `line`.
fn focus_style<T: Styled + ParentElement>(
    mut element: T,
    line: FocusLine,
    window: &Window,
    cx: &App,
) -> T {
    let theme = cx.theme();
    let rem_size = window.rem_size();
    let borders = border_widths(element.style(), rem_size);
    if theme.focus_ring {
        let color = theme.ring.alpha(FOCUS_RING_OPACITY);
        let radius = corner_radii(element.style(), rem_size).map(|r| *r + FOCUS_RING_WIDTH);
        let inset = FOCUS_RING_WIDTH;
        return element.border_color(theme.ring).child(
            div()
                .flex_none()
                .absolute()
                .top(-(inset + borders.top))
                .left(-(inset + borders.left))
                .right(-(inset + borders.right))
                .bottom(-(inset + borders.bottom))
                .border(FOCUS_RING_WIDTH)
                .border_color(color)
                .refine_style(&corner_radii_refinement(radius)),
        );
    }

    // The ring is painted outside the border, so a clipping ancestor cuts it
    // off. An application whose layout clips heavily turns it off in the theme
    // and keeps the tinted border, which takes no space.
    if borders.any(|width| *width > Pixels::ZERO) {
        return element.border_color(theme.ring);
    }

    let (color, inset) = match line {
        FocusLine::Edge => (theme.ring, Pixels::ZERO),
        FocusLine::Inside(color) => (color, rem_size * FOCUS_LINE_GAP),
    };
    // Shrinking the box by `inset` keeps the line concentric with the corners.
    let radius = corner_radii(element.style(), rem_size).map(|r| (*r - inset).max(Pixels::ZERO));
    element.child(
        div()
            .flex_none()
            .absolute()
            .top(inset)
            .left(inset)
            .right(inset)
            .bottom(inset)
            .border_1()
            .border_color(color)
            .refine_style(&corner_radii_refinement(radius)),
    )
}

fn border_widths(style: &StyleRefinement, rem_size: Pixels) -> Edges<Pixels> {
    let width =
        |value: Option<AbsoluteLength>| value.map(|v| v.to_pixels(rem_size)).unwrap_or_default();
    let widths = &style.border_widths;
    Edges {
        top: width(widths.top),
        bottom: width(widths.bottom),
        left: width(widths.left),
        right: width(widths.right),
    }
}

fn corner_radii(style: &StyleRefinement, rem_size: Pixels) -> Corners<Pixels> {
    let radius =
        |value: Option<AbsoluteLength>| value.map(|v| v.to_pixels(rem_size)).unwrap_or_default();
    let radii = &style.corner_radii;
    Corners {
        top_left: radius(radii.top_left),
        top_right: radius(radii.top_right),
        bottom_left: radius(radii.bottom_left),
        bottom_right: radius(radii.bottom_right),
    }
}

fn corner_radii_refinement(radius: Corners<Pixels>) -> StyleRefinement {
    let mut style = StyleRefinement::default();
    style.corner_radii.top_left = Some(radius.top_left.into());
    style.corner_radii.top_right = Some(radius.top_right.into());
    style.corner_radii.bottom_left = Some(radius.bottom_left.into());
    style.corner_radii.bottom_right = Some(radius.bottom_right.into());
    style
}
