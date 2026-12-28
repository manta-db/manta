//! Shared pane and modal chrome primitives, coloured from the active palette.

use crate::i18n::tr;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::Escape;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_core::connection::{AccessMode, EnvTag};

use super::components::{COUNT_CHIP_ALPHA, icon_button};
use super::shortcuts::{CloseOverlay, swallow_app_shortcuts};
use super::theme_runtime::{palette, ui_scale_factor, with_alpha};
use super::tokens::{
    MODAL_FOOTER_HEIGHT, MODAL_HEADER_HEIGHT, MODAL_LG_WIDTH, MODAL_MD_WIDTH, MODAL_SM_WIDTH,
    PANE_FOOTER_HEIGHT, PANE_HEADER_HEIGHT, Palette, RADIUS_LG, RADIUS_MD, RADIUS_POPOVER, RADIUS_SM, RADIUS_TAB, SUB_STRIP_HEIGHT, TypeRole,
    env_color,
    ui_rem_factor,
};

/// Corner radius scale: `corner_sm`/`corner_md`/`corner_lg`; use `rounded_full()` for pills.
pub trait CornerExt: Styled {
    fn corner_sm(self) -> Self {
        self.rounded(px(RADIUS_SM))
    }
    fn corner_md(self) -> Self {
        self.rounded(px(RADIUS_MD))
    }
    fn corner_lg(self) -> Self {
        self.rounded(px(RADIUS_LG))
    }
    fn corner_popover(self) -> Self {
        self.rounded(px(RADIUS_POPOVER))
    }
    fn corner_tab(self) -> Self {
        self.rounded(px(RADIUS_TAB))
    }
    /// Top corners only, for a tab that sits on the content surface.
    fn corner_tab_top(self) -> Self {
        self.rounded_tl(px(RADIUS_TAB)).rounded_tr(px(RADIUS_TAB))
    }
}

impl<T: Styled> CornerExt for T {}

/// A resize handle with no resting line: an edge between two surfaces of different colour
/// needs no hairline. A muted pill shows while the pointer is on it.
pub fn quiet_resize_handle() -> gpui_kit::base::ResizeHandleRenderer {
    use gpui_kit::base::ResizeHandleState as S;
    Rc::new(|handle, _, cx| {
        let length = match handle.state() {
            S::Idle => return Some(div().into_any_element()),
            S::Hovered => px(20.),
            S::Pressed => px(28.),
            _ => px(44.),
        };
        let p = palette(cx);
        let pill = div().flex_none().rounded_full().bg(rgb(p.muted));
        let pill = if handle.axis() == Axis::Horizontal {
            pill.w(px(3.)).h(length).ml(px(-1.))
        } else {
            pill.h(px(3.)).w(length).mt(px(-1.))
        };
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(handle.axis() == Axis::Horizontal, |d| d.w(px(1.)).h_full())
                .when(handle.axis() != Axis::Horizontal, |d| d.h(px(1.)).w_full())
                .child(pill)
                .into_any_element(),
        )
    })
}

/// Converts a pixel size at 100% UI scale to a `rem` length against [`super::tokens::BASE_REM_PX`].
pub const fn ui_rem(px_at_100: f32) -> Rems {
    rems(ui_rem_factor(px_at_100))
}

/// Semantic typography role styling helpers for GPUI elements.
pub trait TypeStyleExt: Styled {
    /// Applies the role's `rem` font size and canonical `FontWeight`.
    fn type_role(self, role: TypeRole) -> Self;
    /// Applies only the role's `rem` font size without setting `FontWeight`.
    fn text_role(self, role: TypeRole) -> Self;
}

impl<T: Styled> TypeStyleExt for T {
    fn type_role(self, role: TypeRole) -> Self {
        let weight = FontWeight(role.weight() as f32);
        self.text_role(role).font_weight(weight)
    }

    fn text_role(self, role: TypeRole) -> Self {
        self.text_size(ui_rem(role.px_at_100()))
    }
}

/// Black at ~55% alpha for full-window modal backdrops.
pub const BACKDROP_RGBA: u32 = 0x0000_008c;

/// Canonical modal width tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalSize {
    Small,
    Medium,
    Large,
}

impl ModalSize {
    pub const fn target_width(self) -> f32 {
        match self {
            Self::Small => MODAL_SM_WIDTH,
            Self::Medium => MODAL_MD_WIDTH,
            Self::Large => MODAL_LG_WIDTH,
        }
    }

    pub fn clamp_width(self, window_width: f32, ui_scale: f32) -> f32 {
        let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
            ui_scale
        } else {
            1.0
        };
        (window_width - 48.0)
            .max(280.0)
            .min(self.target_width() * scale)
    }
}

/// How a modal backdrop handles pointer presses outside the modal card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalBackdropPolicy {
    DismissOnClick,
    RetainFocus,
}

/// Canonical modal dialog families, used by [`modal_spec`] to classify width,
/// backdrop click behavior, and Esc dismissal safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalKind {
    Confirm,
    CompareSyncConfirm,
    Export,
    ImportSql,
    Mcp,
    ConnectionForm,
    ConnectionImport,
    ImportData,
    BackupRestore,
    DataRewind,
    Settings,
    Shortcuts,
}

/// Returns `(size, backdrop_policy, allow_esc)` for a modal dialog.
///
/// - Idle `Mcp`, `Export`, `Settings`, and `Shortcuts` dismiss on backdrop click.
/// - Any running job (`is_running == true`) retains focus and disallows Esc.
/// - `CompareSyncConfirm` steps up from `Small` to `Medium` when `has_sql_preview` is true.
pub const fn modal_spec(
    kind: ModalKind,
    is_running: bool,
    has_sql_preview: bool,
) -> (ModalSize, ModalBackdropPolicy, bool) {
    let size = match kind {
        ModalKind::Confirm => ModalSize::Small,
        ModalKind::CompareSyncConfirm => {
            if has_sql_preview {
                ModalSize::Medium
            } else {
                ModalSize::Small
            }
        }
        ModalKind::Export | ModalKind::ImportSql | ModalKind::Mcp | ModalKind::Shortcuts => {
            ModalSize::Medium
        }
        ModalKind::ConnectionForm
        | ModalKind::ConnectionImport
        | ModalKind::ImportData
        | ModalKind::BackupRestore
        | ModalKind::DataRewind
        | ModalKind::Settings => ModalSize::Large,
    };

    let policy = if is_running {
        ModalBackdropPolicy::RetainFocus
    } else {
        match kind {
            ModalKind::Mcp | ModalKind::Export | ModalKind::Settings | ModalKind::Shortcuts => {
                ModalBackdropPolicy::DismissOnClick
            }
            _ => ModalBackdropPolicy::RetainFocus,
        }
    };

    (size, policy, !is_running)
}

/// Given `available_px` for right-side actions, item `(width_px, pinned)` pairs, `gap_px`,
/// and `overflow_btn_px` (28.0), returns `(inline_indices, overflow_indices)` preserving order.
/// Pinned items always stay inline; unpinned items fold from the right/lowest-priority end
/// whenever total width exceeds `available_px`.
pub fn partition_toolbar_actions(
    available_px: f32,
    items: &[(f32, bool)],
    gap_px: f32,
    overflow_btn_px: f32,
) -> (Vec<usize>, Vec<usize>) {
    let total_sum: f32 = items.iter().map(|(w, _)| *w).sum();
    let total_width = total_sum + gap_px * items.len().saturating_sub(1) as f32;
    if total_width <= available_px {
        return ((0..items.len()).collect(), Vec::new());
    }

    let mut is_overflow = vec![false; items.len()];
    let mut inline_count = items.len();
    let mut inline_sum = total_sum;

    for idx in (0..items.len()).rev() {
        if items[idx].1 {
            continue;
        }
        is_overflow[idx] = true;
        inline_count -= 1;
        inline_sum -= items[idx].0;

        // With `inline_count` inline items and 1 overflow trigger button, there are
        // `(inline_count + 1) - 1 = inline_count` gaps in the row.
        let used = inline_sum + (inline_count as f32) * gap_px + overflow_btn_px;
        if used <= available_px {
            break;
        }
    }

    let mut inline = Vec::with_capacity(inline_count);
    let mut overflow = Vec::with_capacity(items.len() - inline_count);
    for (idx, &ov) in is_overflow.iter().enumerate() {
        if ov {
            overflow.push(idx);
        } else {
            inline.push(idx);
        }
    }
    (inline, overflow)
}

/// Lowercase environment label shown next to its colour.
pub fn env_label(tag: EnvTag) -> &'static str {
    match tag {
        EnvTag::Local => tr("local"),
        EnvTag::Staging => tr("staging"),
        EnvTag::Prod => tr("prod"),
    }
}

/// Access-mode label shown in the status strips.
pub fn access_mode_label(mode: AccessMode) -> &'static str {
    match mode {
        AccessMode::ReadOnly => tr("read-only"),
        AccessMode::ApprovalRequired => tr("approval required"),
        AccessMode::AutoApprove => tr("auto-approve"),
    }
}

/// Muted placeholder text for empty panes.
pub fn empty_state(p: &Palette, text: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_4()
        .type_role(TypeRole::Body)
        .text_color(rgb(p.muted))
        .child(text.into())
}

/// Secondary view sub-strip (`SUB_STRIP_HEIGHT` scaled via `rem`, `sidebar2` background, bottom border).
pub fn sub_strip_frame(p: &Palette) -> Div {
    div()
        .h(ui_rem(SUB_STRIP_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .px_3()
        .bg(rgb(p.sidebar2))
        .border_b_1()
        .border_color(rgb(p.border))
}

/// Floating card: `panel` (content) surface, no outline, large corners, clipped
/// column. Focus shows in the header title (see `pane_header`), not on the frame.
pub fn card_frame(p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(rgb(p.panel))
        .corner_lg()
}

/// Card header row (`PANE_HEADER_HEIGHT` scaled via `rem`, no rule, secondary text, no background).
pub fn pane_header_frame() -> Div {
    div()
        .h(ui_rem(PANE_HEADER_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .gap(ui_rem(8.))
        .px(ui_rem(14.))
        .type_role(TypeRole::Control)
}

/// Card footer row (`PANE_FOOTER_HEIGHT` scaled via `rem`, no rule, muted secondary text).
pub fn pane_footer_frame(p: &Palette) -> Div {
    div()
        .h(ui_rem(PANE_FOOTER_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .px_3()
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.muted))
}

/// Compact segmented switch track wrapping mutually exclusive mode buttons.
pub fn segmented_switch(p: &Palette, items: impl IntoIterator<Item = impl IntoElement>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .corner_md()
        .bg(rgb(p.bg))
        .border_1()
        .border_color(rgb(p.border))
        .children(items)
}

/// One tab inside a section strip (e.g. Structure Editor or Server Dashboard), with optional
/// count badge (muted or accent-filled) and dirty indicator dot.
pub fn section_tab_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    count: Option<usize>,
    dirty: bool,
    active: bool,
    accent_badge: bool,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .h_full()
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .text_role(TypeRole::Body)
        .cursor_pointer()
        .border_b_2()
        .when(active, |d| {
            d.text_color(rgb(p.text))
                .font_weight(FontWeight::SEMIBOLD)
                .border_color(rgb(p.accent))
        })
        .when(!active, |d| {
            d.text_color(rgb(p.muted))
                .font_weight(FontWeight::NORMAL)
                .border_color(rgba(0x0000_0000))
                .hover(|s| s.text_color(rgb(p.text)))
        })
        .child(label.into())
        .when(dirty, |d| {
            d.child(div().size(px(5.0)).rounded_full().flex_none().bg(rgb(p.accent)))
        })
        .when_some(count, |d, n| {
            let badge = div()
                .px_1()
                .corner_md()
                .type_role(TypeRole::Micro)
                .child(n.to_string());
            let badge = if accent_badge {
                badge
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(rgb(p.accent_fill))
                    .text_color(rgb(p.on_accent))
            } else {
                badge
                    .bg(with_alpha(p.muted, COUNT_CHIP_ALPHA))
                    .text_color(rgb(p.text))
            };
            d.child(badge)
        })
}

type CloseHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Full-window modal backdrop and centered dialog shell with header, flexible body, and footer.
#[allow(clippy::too_many_arguments)]
pub fn modal_shell(
    id: impl Into<ElementId>,
    size: ModalSize,
    window_size: Size<Pixels>,
    policy: ModalBackdropPolicy,
    allow_esc: bool,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    header_title: impl Into<SharedString>,
    header_extra: Option<AnyElement>,
    body: impl IntoElement,
    footer_left: Option<AnyElement>,
    footer_right: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let p = palette(cx);
    let id: ElementId = id.into();
    let id_arc = Arc::new(id.clone());
    let panel_id = ElementId::NamedChild(id_arc.clone(), "panel".into());
    let close_id = ElementId::NamedChild(id_arc, "close".into());

    let panel_w = size.clamp_width(f32::from(window_size.width), ui_scale_factor(cx));
    let max_h = (f32::from(window_size.height) - 48.0).max(240.0);

    let on_close: CloseHandler = Rc::new(on_close);
    let overlay_close = on_close.clone();
    let escape_close = on_close.clone();
    let backdrop_close = on_close.clone();
    let btn_close = on_close;

    let backdrop = swallow_app_shortcuts(div().id(id))
        .on_action(move |_: &CloseOverlay, window, cx| {
            if allow_esc {
                overlay_close(window, cx);
            }
        })
        .on_action(move |_: &Escape, window, cx| {
            if allow_esc {
                escape_close(window, cx);
            }
        })
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(rgba(BACKDROP_RGBA))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            match policy {
                ModalBackdropPolicy::DismissOnClick => {
                    if !window.default_prevented() {
                        backdrop_close(window, cx);
                    }
                }
                ModalBackdropPolicy::RetainFocus => {
                    if !window.default_prevented() {
                        window.prevent_default();
                    }
                }
            }
            cx.stop_propagation();
        });

    let panel = div()
        .id(panel_id)
        .w(px(panel_w))
        .max_h(px(max_h))
        .corner_lg()
        .border_1()
        .border_color(rgb(p.popover_border))
        .bg(rgb(p.popover))
        .shadow_lg()
        .text_color(rgb(p.text))
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .h(ui_rem(MODAL_HEADER_HEIGHT))
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .pl_4()
                .pr_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .type_role(TypeRole::ModalTitle)
                                .truncate()
                                .child(header_title.into()),
                        )
                        .when_some(header_extra, |d, extra| d.child(extra)),
                )
                .child(
                    icon_button(close_id, IconName::Close, tr("Close"))
                        .disabled(!allow_esc)
                        .on_click(move |_, window, cx| {
                            if allow_esc {
                                btn_close(window, cx);
                            }
                        }),
                ),
        )
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
        .child(
            div()
                .h(ui_rem(MODAL_FOOTER_HEIGHT))
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_4()
                .border_t_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .when_some(footer_left, |d, left| d.child(left)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(footer_right),
                ),
        );

    backdrop.child(panel)
}

/// 2px full-width safety bar in `env_color(Prod)` when `env == EnvTag::Prod`.
pub fn prod_safety_strip(env: EnvTag) -> Option<Div> {
    (env == EnvTag::Prod)
        .then(|| div().w_full().h(px(2.0)).flex_none().bg(rgb(env_color(EnvTag::Prod))))
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AbsoluteLength, FontWeight, Styled as _, div};

    use super::{ModalSize, TypeRole, TypeStyleExt as _, ui_rem};
    use crate::ui::tokens::BASE_REM_PX;

    #[test]
    fn modal_clamp_width_scales_and_clamps_to_small_window() {
        assert_eq!(ModalSize::Small.clamp_width(1400.0, 1.3), 420.0 * 1.3);
        assert_eq!(ModalSize::Medium.clamp_width(640.0, 1.3), 640.0 - 48.0);
        assert_eq!(ModalSize::Small.clamp_width(300.0, 1.3), 280.0);
        assert_eq!(ModalSize::Large.clamp_width(1200.0, f32::NAN), 760.0);
    }

    #[test]
    fn ui_rem_and_type_style_ext_apply_expected_sizes_and_weights() {
        assert!((ui_rem(BASE_REM_PX).0 - 1.0).abs() < 1e-6);

        let cases = [
            (TypeRole::PageTitle, FontWeight::SEMIBOLD),
            (TypeRole::ModalTitle, FontWeight::SEMIBOLD),
            (TypeRole::SectionTitle, FontWeight::SEMIBOLD),
            (TypeRole::Body, FontWeight::NORMAL),
            (TypeRole::Menu, FontWeight::NORMAL),
            (TypeRole::Control, FontWeight::NORMAL),
            (TypeRole::ColHeader, FontWeight::SEMIBOLD),
            (TypeRole::Secondary, FontWeight::NORMAL),
            (TypeRole::GroupLabel, FontWeight::MEDIUM),
            (TypeRole::Micro, FontWeight::MEDIUM),
        ];
        for (role, expected_weight) in cases {
            let mut styled = div().type_role(role);
            assert_eq!(
                styled.text_style().font_size,
                Some(AbsoluteLength::Rems(ui_rem(role.px_at_100())))
            );
            assert_eq!(styled.text_style().font_weight, Some(expected_weight));

            let mut text_only = div().text_role(role);
            assert_eq!(
                text_only.text_style().font_size,
                Some(AbsoluteLength::Rems(ui_rem(role.px_at_100())))
            );
            assert_eq!(text_only.text_style().font_weight, None);
        }
    }
}
