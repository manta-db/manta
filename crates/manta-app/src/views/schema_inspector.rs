//! Shared SQL syntax-highlighting helper for schema DDL and table lifecycle previews.

use gpui_kit::component::highlighter::SyntaxHighlighter;
use gpui_kit::component::{ActiveTheme as _, Rope};
use gpui_kit::*;

/// `sql` with the SQL editor's syntax colours.
pub(crate) fn highlighted_sql(sql: String, cx: &App) -> StyledText {
    let mut highlighter = SyntaxHighlighter::new("sql");
    highlighter.update(None, &Rope::from(sql.as_str()), None);
    let styles = highlighter.styles(&(0..sql.len()), &*cx.theme().highlight_theme);
    StyledText::new(sql).with_highlights(styles)
}
