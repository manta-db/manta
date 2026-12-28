//! Shared view components. Colours come from the active palette; buttons are
//! [`MantaButton`]s at herdr's sizes.

use crate::i18n::tr;
use crate::ui::chrome::CornerExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::*;
use manta_core::classifier::StatementKind;
use manta_core::connection::{AccessMode, EngineKind, EnvTag};

use super::brand::{BrandIcon, IconRef, resolve_engine_icon};
use super::button::{ButtonSize, MantaButton};
use super::chrome::{TypeStyleExt as _, access_mode_label, env_label, ui_rem};
use super::theme_runtime::{mono_font, palette, ui_scale_factor, with_alpha};
use super::tokens::{
    CONTROL_HEIGHT, INPUT_HEIGHT, INPUT_LARGE_HEIGHT, Palette, RADIUS_MD, RADIUS_TAB, TypeRole, env_color,
};

const WHITE: u32 = 0xffffff;

fn labelled(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
) -> MantaButton {
    let b = MantaButton::new(id).label(label);
    match icon {
        Some(icon) => b.icon(Icon::new(icon)),
        None => b,
    }
}

/// The one primary (accent-filled) button.
pub fn primary_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
) -> MantaButton {
    labelled(id, label, icon).primary()
}

/// The one ghost button: no fill until hovered.
pub fn ghost_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
) -> MantaButton {
    labelled(id, label, icon).ghost()
}

/// Secondary outlined button.
pub fn outline_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
) -> MantaButton {
    labelled(id, label, icon).outline()
}

/// The one danger button: outlined, never filled.
pub fn danger_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
) -> MantaButton {
    labelled(id, label, icon).danger().outline()
}

/// Icon-only ghost button; the tooltip is mandatory and doubles as the
/// accessible label.
pub fn icon_button(id: impl Into<ElementId>, icon: IconName, tooltip: &'static str) -> MantaButton {
    MantaButton::new(id)
        .icon(Icon::new(icon))
        .ghost()
        .size(ButtonSize::Icon)
        .tooltip(tooltip)
        .accessibility_label(tooltip)
}

/// Ghost icon button at the tab row's 28px, icon 15.
pub fn tab_row_button(
    id: impl Into<ElementId>,
    icon: IconName,
    tooltip: &'static str,
) -> MantaButton {
    icon_button(id, icon, tooltip)
        .w(ui_rem(CONTROL_HEIGHT))
        .h(ui_rem(CONTROL_HEIGHT))
}

/// Herdr's input sizes. `Large` is for the command palette and the plus-menu
/// search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSize {
    Regular,
    Large,
}

impl InputSize {
    /// `(height, px, text, radius)` in px at 100% UI scale.
    pub const fn metrics(self) -> (f32, f32, f32, f32) {
        let text = TypeRole::Menu.px_at_100();
        match self {
            Self::Regular => (INPUT_HEIGHT, 10.0, text, RADIUS_MD),
            Self::Large => (INPUT_LARGE_HEIGHT, 10.0, text, RADIUS_TAB),
        }
    }
}

pub trait MantaInputExt {
    fn manta_input(self, size: InputSize) -> Self;
}

/// Sizes the library `Input` frame directly. `Input::render` applies the
/// caller's style with `refine_style` (gpui-component 0.11.0
/// `src/input/input.rs:876`) after its own size table (`input_px`/`input_py`
/// :855, `input_h` :857, `input_text_size` :858, `rounded` :866), so height,
/// padding, radius and text size all take; the text element reads the
/// inherited `window.text_style()` (gpui-base `input/base/element.rs:1800`),
/// so no wrapping element is needed. `Size::Medium` keeps the suffix padding
/// and prefix gap in step with the 10px padding.
impl MantaInputExt for Input {
    fn manta_input(self, size: InputSize) -> Self {
        let (h, px, text, _) = size.metrics();
        let input = self
            .with_size(Size::Medium)
            .h(ui_rem(h))
            .px(ui_rem(px))
            .text_size(ui_rem(text));
        match size {
            InputSize::Regular => input.corner_md(),
            InputSize::Large => input.corner_tab(),
        }
    }
}

/// Herdr's popover surface on a library `Popover` (its style refines the
/// content panel): `popover` fill, 1px `popover_border`, `RADIUS_POPOVER`,
/// `shadow_lg`, 5px padding.
pub fn popover_frame<E: Styled>(e: E, cx: &App) -> E {
    let p = palette(cx);
    e.bg(rgb(p.popover))
        .border_1()
        .border_color(rgb(p.popover_border))
        .corner_popover()
        .shadow_lg()
        .p(ui_rem(5.))
}

/// A library `Checkbox` with a `Body` label. Its box only comes in rem steps
/// (gpui-component 0.11.0 `src/checkbox.rs:265`); `Large` (1.125rem, 14.6px at
/// 100%) is the nearest to herdr's 16px.
pub fn checkbox_sized(c: Checkbox) -> Checkbox {
    c.large().text_role(TypeRole::Body)
}

/// Herdr's tooltip look on a library `Tooltip`, which refines its own
/// padding, radius and text size with the caller's style (gpui-component
/// 0.11.0 `src/tooltip.rs:118-132`): `Secondary` text, px 8, py 4, `RADIUS_SM`.
pub fn tooltip_sized(t: Tooltip) -> Tooltip {
    t.text_role(TypeRole::Secondary)
        .px(ui_rem(8.))
        .py(ui_rem(4.))
        .corner_sm()
}

/// Side of the logo inside a badge of `size` px (herdr: a 15px glyph on a 26px
/// tile); inline tiles under 20px give the logo more room so it stays legible.
pub fn badge_inner_px(size: f32) -> f32 {
    let ratio = if size < 20.0 { 0.7 } else { 15.0 / 26.0 };
    (size * ratio).round().max(1.0)
}

/// Font size for the letters fallback in a badge of `size` px.
pub fn badge_letters_px(size: f32) -> f32 {
    (size * 0.5).round().max(8.0)
}

/// Engine logo tile ([`brand_badge`]).
pub fn engine_badge(engine: EngineKind, size: Pixels, cx: &App) -> Div {
    brand_badge(resolve_engine_icon(engine, cx.asset_source().as_ref()), size)
}

/// A multi-colour agent logo `size_px` wide (at 100% UI scale) in its own colours,
/// bare: a tile would ring it on the sidebar's dark rows. Any other icon (Lucide or
/// one-colour logo) as `lucide` styles it.
pub fn logo_or(
    icon: IconRef,
    size_px: f32,
    cx: &App,
    lucide: impl FnOnce(Icon) -> Icon,
) -> AnyElement {
    match icon {
        IconRef::Logo {
            tile: BrandIcon::Picture { path, .. },
            ..
        } => img(path)
            .size(px(size_px * ui_scale_factor(cx)))
            .flex_none()
            .into_any_element(),
        _ => lucide(Icon::new(icon)).into_any_element(),
    }
}

/// herdr's program tile: the brand colour with a faint light rim, the logo on it.
pub fn brand_badge(icon: BrandIcon, size: Pixels) -> Div {
    let px_size = f32::from(size);
    let inner = px(badge_inner_px(px_size));
    let chip = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        // A fixed RADIUS_MD turns small (sidebar) tiles nearly round; keep the radius proportional.
        .rounded(px((px_size * 0.25).min(RADIUS_MD)))
        .border_1()
        .border_color(with_alpha(WHITE, 0.08));
    match icon {
        BrandIcon::Mono { path, fg, bg } => chip
            .bg(rgb(bg))
            .child(Icon::default().path(path).size(inner).text_color(rgb(fg))),
        BrandIcon::Picture { path, bg } => chip.bg(rgb(bg)).child(img(path).size(inner)),
        BrandIcon::Letters { text, fg, bg } => chip
            .bg(rgb(bg))
            .text_color(rgb(fg))
            .text_size(px(badge_letters_px(px_size)))
            .font_weight(FontWeight::SEMIBOLD)
            .child(text),
    }
}

/// 6px environment-coloured dot plus the lowercase label (never colour alone).
pub fn env_dot(tag: EnvTag, cx: &App) -> Div {
    let p = palette(cx);
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .child(div().size(ui_rem(6.0)).rounded_full().bg(rgb(env_color(tag))))
        .child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(if tag == EnvTag::Prod { p.text } else { p.muted }))
                .child(env_label(tag)),
        )
}

/// Small rounded label chip. Callers pick an AA-passing `fg`/`bg` pair.
pub fn pill(label: impl Into<SharedString>, icon: Option<IconName>, fg: u32, bg: Rgba) -> Div {
    let d = div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(bg)
        .text_color(rgb(fg))
        .type_role(TypeRole::Secondary);
    let d = match icon {
        Some(icon) => d.child(Icon::new(icon).size_3()),
        None => d,
    };
    d.child(label.into())
}

/// Alpha of the access pill's tint of its own text colour.
pub const ACCESS_PILL_ALPHA: f32 = 0.12;

/// Access pill text and (opaque) fill: read-only is safe, approval asks, auto-approve
/// writes. The tint is laid over `panel`, not the strip below, so the pill keeps AA
/// contrast on the darker light-theme tab bar too.
pub fn access_pill_colors(mode: AccessMode, p: &Palette) -> (u32, u32) {
    let fg = match mode {
        AccessMode::ReadOnly => p.success,
        AccessMode::ApprovalRequired => p.warning,
        AccessMode::AutoApprove => p.danger,
    };
    (fg, composite(fg, ACCESS_PILL_ALPHA, p.panel))
}

/// Access-mode pill with the Shield icon.
pub fn access_pill(mode: AccessMode, cx: &App) -> Div {
    let (fg, bg) = access_pill_colors(mode, &palette(cx));
    pill(access_mode_label(mode), Some(IconName::Shield), fg, rgb(bg)).flex_none()
}

/// Statement-kind pill text and (opaque, over `panel`) fill on an approval card: writes,
/// DDL and unrecognized statements read as danger, the rest as warning.
pub fn kind_pill_colors(kind: StatementKind, p: &Palette) -> (u32, u32) {
    let fg = match kind {
        StatementKind::Write | StatementKind::Ddl | StatementKind::Unknown => p.danger,
        StatementKind::Read | StatementKind::SessionSwitch => p.warning,
    };
    (fg, composite(fg, ACCESS_PILL_ALPHA, p.panel))
}

/// Centered empty state: a muted icon and one line; callers add the primary action.
pub fn empty_view(icon: IconName, text: impl Into<SharedString>, cx: &App) -> Div {
    let p = palette(cx);
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .p_4()
        .child(Icon::new(icon).size(px(28.)).text_color(rgb(p.muted)))
        .child(
            div()
                .type_role(TypeRole::Body)
                .text_color(rgb(p.muted))
                .text_center()
                .child(text.into()),
        )
}

/// Inline load failure: the error in danger text, then a ghost `Retry`.
pub fn error_state(
    text: impl Into<SharedString>,
    retry_id: impl Into<ElementId>,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let p = palette(cx);
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap_2()
        .px_3()
        .py_3()
        .child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.danger))
                .child(text.into()),
        )
        .child(ghost_button(retry_id, tr("Retry"), Some(IconName::RefreshCw)).on_click(on_retry))
}

/// Alpha of the count chip's `muted` tint over its surface.
pub const COUNT_CHIP_ALPHA: f32 = 0.15;

/// Opaque `0xRRGGBB` of `fg` at `alpha` laid over `bg`.
pub fn composite(fg: u32, alpha: f32, bg: u32) -> u32 {
    let ch = |shift: u32| {
        let (f, b) = (((fg >> shift) & 0xff) as f32, ((bg >> shift) & 0xff) as f32);
        (f * alpha + b * (1.0 - alpha)).round() as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Title-case section heading (`GroupLabel`) with an optional count (`Micro`).
pub fn section_label(text: &str, count: Option<usize>, cx: &App) -> Div {
    let p = palette(cx);
    let d = div()
        .flex()
        .items_center()
        .gap_1p5()
        .type_role(TypeRole::GroupLabel)
        .text_color(rgb(p.muted))
        .child(text.to_string());
    match count {
        Some(n) => d.child(
            div()
                .type_role(TypeRole::Micro)
                .text_color(rgb(p.text))
                .bg(with_alpha(p.muted, COUNT_CHIP_ALPHA))
                .corner_md()
                .px_1()
                .child(n.to_string()),
        ),
        None => d,
    }
}

/// Keyboard-shortcut hint, e.g. `kbd("Ctrl K")`.
pub fn kbd(keys: &str, cx: &App) -> Div {
    let p = palette(cx);
    div()
        .px_1p5()
        .py_0p5()
        .corner_md()
        .border_1()
        .border_color(rgb(p.border))
        .text_color(rgb(p.muted))
        .type_role(TypeRole::Micro)
        .font_family(mono_font(cx))
        .child(keys.to_string())
}

/// Panel container: 10px radius, border, panel background.
pub fn card(cx: &App) -> Div {
    let p = palette(cx);
    div()
        .corner_lg()
        .border_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.panel))
}

/// Mouse-down listener for a container (an agent tab, a Query tab) whose presses give
/// keyboard focus to `target` (its terminal, its editor). A focusable child under the
/// pointer (a button, an input, the terminal itself) is painted later, so its own
/// focus-on-press runs first in GPUI's bubble phase and marks the event default-prevented;
/// then this leaves focus where the child put it. Otherwise it focuses `target` and prevents
/// the default, so the shell root behind does not take focus instead.
pub fn focus_on_press(
    target: FocusHandle,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| {
        if !window.default_prevented() {
            target.focus(window, cx);
            window.prevent_default();
        }
    }
}
