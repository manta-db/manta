//! GPUI-free ER Diagram export pipeline: standalone SVG, 2x PNG (`resvg` + embedded fonts),
//! and Mermaid `erDiagram`.

use crate::trf;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use resvg::usvg;

use crate::er::layout::{CANVAS_PAD, CardRect, ErLayout};
use crate::er::model::{Cardinality, DetailLevel, ErGraph, ErTable};
use crate::er::routing::{PathSegment, Pt, RoutedEdge};
use crate::er::{FOOTER_H, HEADER_H, ROW_H};
use crate::ui::assets::FONTS;
use crate::ui::components::composite;
use crate::ui::tokens::{ER_CLUSTER_SWATCHES, Palette, highlight_swatch_rgb};

/// Maximum pixel dimension (width or height) for rasterized PNG exports.
pub const MAX_PNG_DIM: u32 = 8192;

/// Options controlling standalone SVG export appearance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErExportOptions {
    pub detail_level: DetailLevel,
    pub cluster_colors: bool,
}

impl Default for ErExportOptions {
    fn default() -> Self {
        Self {
            detail_level: DetailLevel::AllColumns,
            cluster_colors: true,
        }
    }
}

fn hex(rgb: u32) -> String {
    format!("#{rgb:06x}")
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn expand_pt(pt: Pt, min_x: &mut f32, min_y: &mut f32, max_x: &mut f32, max_y: &mut f32) {
    if pt.x.is_finite() && pt.y.is_finite() {
        *min_x = min_x.min(pt.x);
        *min_y = min_y.min(pt.y);
        *max_x = max_x.max(pt.x);
        *max_y = max_y.max(pt.y);
    }
}

fn compute_svg_bounds(layout: &ErLayout, edges: &[RoutedEdge]) -> (f32, f32, f32, f32) {
    if layout.cards.is_empty() && edges.is_empty() {
        return (0.0, 0.0, 400.0, 200.0);
    }

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for card in layout.cards.values() {
        if card.x.is_finite() && card.y.is_finite() && card.w.is_finite() && card.h.is_finite() {
            min_x = min_x.min(card.x);
            min_y = min_y.min(card.y);
            max_x = max_x.max(card.right());
            max_y = max_y.max(card.bottom());
        }
    }

    for edge in edges {
        for seg in &edge.segments {
            match *seg {
                PathSegment::Line(a, b) => {
                    expand_pt(a, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    expand_pt(b, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                }
                PathSegment::Cubic(p0, c1, c2, p3) => {
                    expand_pt(p0, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    expand_pt(c1, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    expand_pt(c2, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                    expand_pt(p3, &mut min_x, &mut min_y, &mut max_x, &mut max_y);
                }
            }
        }
        for c in &edge.circles {
            if c.center.x.is_finite() && c.center.y.is_finite() && c.radius.is_finite() {
                min_x = min_x.min(c.center.x - c.radius);
                min_y = min_y.min(c.center.y - c.radius);
                max_x = max_x.max(c.center.x + c.radius);
                max_y = max_y.max(c.center.y + c.radius);
            }
        }
    }

    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return (0.0, 0.0, 400.0, 200.0);
    }

    let vb_x = min_x - CANVAS_PAD;
    let vb_y = min_y - CANVAS_PAD;
    let vb_w = (max_x - min_x + 2.0 * CANVAS_PAD).max(1.0);
    let vb_h = (max_y - min_y + 2.0 * CANVAS_PAD).max(1.0);
    (vb_x, vb_y, vb_w, vb_h)
}

struct SvgColors {
    bg: String,
    dot: String,
    panel: String,
    zebra: String,
    border: String,
    text: String,
    muted: String,
    edge: String,
    pk_bg: String,
    pk_fg: String,
    fk_bg: String,
    fk_fg: String,
}

impl SvgColors {
    fn from_palette(p: &Palette) -> Self {
        Self {
            bg: hex(p.bg),
            dot: hex(composite(p.muted, 0.22, p.bg)),
            panel: hex(p.panel),
            zebra: hex(p.zebra),
            border: hex(p.border),
            text: hex(p.text),
            muted: hex(p.muted),
            edge: hex(composite(p.muted, 0.78, p.bg)),
            pk_bg: hex(p.accent_fill),
            pk_fg: hex(p.on_accent),
            fk_bg: hex(p.selected),
            fk_fg: hex(p.muted),
        }
    }
}

const SVG_COL_TEXT_GAP: f32 = 8.0;

fn estimate_svg_char_width(ch: char, font_size: f32, is_mono: bool) -> f32 {
    if is_mono {
        let factor = if ch.is_ascii() { 0.62 } else { 0.85 };
        return font_size * factor;
    }
    let factor = match ch {
        'i' | 'l' | 'j' | 't' | 'f' | 'r' | '.' | ',' | ':' | ';' | '|' | '!' | '\'' | ' ' => {
            0.36
        }
        'm' | 'w' | 'M' | 'W' | 'Q' | 'G' | 'O' | '@' | '%' | '&' => 0.90,
        _ if ch.is_ascii_uppercase() => 0.74,
        _ if ch.is_ascii() => 0.58,
        _ => 0.85,
    };
    font_size * factor
}

fn estimate_svg_text_width(text: &str, font_size: f32, is_mono: bool) -> f32 {
    text.chars()
        .map(|ch| estimate_svg_char_width(ch, font_size, is_mono))
        .sum()
}

fn truncate_svg_text(text: &str, max_width: f32, font_size: f32, is_mono: bool) -> (String, f32) {
    if text.is_empty() || max_width <= 0.0 {
        return (String::new(), 0.0);
    }
    let full_w = estimate_svg_text_width(text, font_size, is_mono);
    if full_w <= max_width {
        return (text.to_string(), full_w);
    }
    let ellipsis = '…';
    let ellipsis_w = estimate_svg_char_width(ellipsis, font_size, is_mono);
    if ellipsis_w > max_width {
        return (String::new(), 0.0);
    }
    let mut out = String::new();
    let mut acc = 0.0_f32;
    for ch in text.chars() {
        let cw = estimate_svg_char_width(ch, font_size, is_mono);
        if acc + cw + ellipsis_w > max_width {
            break;
        }
        out.push(ch);
        acc += cw;
    }
    out.push(ellipsis);
    (out, acc + ellipsis_w)
}

fn row_text_budgets(card_w: f32, col_x: f32, right_x: f32) -> (f32, f32, f32) {
    let avail_w = (right_x - col_x).max(0.0);
    if avail_w <= SVG_COL_TEXT_GAP {
        return (avail_w, 0.0, 0.0);
    }
    let min_name_w = 48.0_f32.min((avail_w - SVG_COL_TEXT_GAP) * 0.45);
    let avail_for_type = (avail_w - SVG_COL_TEXT_GAP - min_name_w).max(0.0);
    let max_type_w = (card_w * 0.42).min(avail_for_type);
    let max_name_w = (avail_w - SVG_COL_TEXT_GAP - max_type_w).max(0.0);
    (max_name_w, max_type_w, SVG_COL_TEXT_GAP)
}

fn append_edge_svg(out: &mut String, edge: &RoutedEdge, colors: &SvgColors) {
    if !edge.segments.is_empty() {
        let mut d = String::with_capacity(edge.segments.len() * 32);
        for seg in &edge.segments {
            match *seg {
                PathSegment::Line(a, b) => {
                    let _ = write!(d, "M {:.2} {:.2} L {:.2} {:.2} ", a.x, a.y, b.x, b.y);
                }
                PathSegment::Cubic(p0, c1, c2, p3) => {
                    let _ = write!(
                        d,
                        "M {:.2} {:.2} C {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} ",
                        p0.x, p0.y, c1.x, c1.y, c2.x, c2.y, p3.x, p3.y
                    );
                }
            }
        }
        let _ = writeln!(
            out,
            r#"    <path d="{}" fill="none" stroke="{}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
            d.trim_end(),
            colors.edge
        );
    }

    for circle in &edge.circles {
        let _ = writeln!(
            out,
            r#"    <circle cx="{:.2}" cy="{:.2}" r="{:.2}" fill="{}" stroke="{}" stroke-width="1.5"/>"#,
            circle.center.x, circle.center.y, circle.radius, colors.bg, colors.edge
        );
    }
}

fn append_badge_svg(
    out: &mut String,
    x: f32,
    row_y: f32,
    label: &str,
    bg_hex: &str,
    fg_hex: &str,
) -> f32 {
    let badge_w = 20.0_f32;
    let badge_h = 13.0_f32;
    let badge_y = row_y + (ROW_H - badge_h) * 0.5;
    let text_y = badge_y + 9.5;
    let _ = writeln!(
        out,
        r#"      <rect x="{x:.1}" y="{badge_y:.1}" width="{badge_w:.1}" height="{badge_h:.1}" rx="3" fill="{bg_hex}"/>"#
    );
    let _ = writeln!(
        out,
        r#"      <text x="{:.1}" y="{text_y:.1}" text-anchor="middle" font-family="JetBrains Mono, monospace" font-size="8.5" font-weight="700" fill="{fg_hex}">{label}</text>"#,
        x + badge_w * 0.5
    );
    badge_w + 4.0
}

fn append_card_svg(
    out: &mut String,
    clip_idx: usize,
    card: &CardRect,
    table: &ErTable,
    palette: &Palette,
    colors: &SvgColors,
    opts: &ErExportOptions,
) {
    let (header_bg, accent_bar) = if opts.cluster_colors
        && let Some(cluster_idx) = table.cluster_color_index
    {
        let swatch =
            highlight_swatch_rgb(ER_CLUSTER_SWATCHES[cluster_idx % ER_CLUSTER_SWATCHES.len()]);
        (
            hex(composite(swatch, 0.14, palette.thead)),
            Some(hex(swatch)),
        )
    } else {
        (hex(palette.thead), None)
    };

    let _ = writeln!(out, r#"    <g clip-path="url(#card-clip-{clip_idx})">"#);
    let _ = writeln!(
        out,
        r#"      <rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{}"/>"#,
        card.x, card.y, card.w, card.h, colors.panel
    );
    let _ = writeln!(
        out,
        r#"      <rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{header_bg}"/>"#,
        card.x, card.y, card.w, HEADER_H
    );
    if let Some(bar_hex) = accent_bar {
        let _ = writeln!(
            out,
            r#"      <rect x="{:.1}" y="{:.1}" width="{:.1}" height="3" fill="{bar_hex}"/>"#,
            card.x, card.y, card.w
        );
    }
    let _ = writeln!(
        out,
        r#"      <line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="{}" stroke-width="1"/>"#,
        card.x,
        card.y + HEADER_H,
        card.right(),
        card.y + HEADER_H,
        colors.border
    );
    let (header_name, _) = truncate_svg_text(&table.name, (card.w - 20.0).max(0.0), 12.0, false);
    let _ = writeln!(
        out,
        r#"      <text x="{:.1}" y="{:.1}" font-family="Geist, sans-serif" font-size="12" font-weight="600" fill="{}">{}</text>"#,
        card.x + 10.0,
        card.y + HEADER_H * 0.5 + 4.0,
        colors.text,
        xml_escape(&header_name)
    );

    let visible = table.visible_columns(opts.detail_level);
    for (row_idx, (_, col)) in visible.iter().enumerate() {
        let row_y = card.y + HEADER_H + row_idx as f32 * ROW_H;
        if row_idx % 2 == 1 {
            let _ = writeln!(
                out,
                r#"      <rect x="{:.1}" y="{row_y:.1}" width="{:.1}" height="{ROW_H:.1}" fill="{}"/>"#,
                card.x, card.w, colors.zebra
            );
        }

        let mut col_x = card.x + 8.0;
        if col.is_pk {
            col_x += append_badge_svg(out, col_x, row_y, "PK", &colors.pk_bg, &colors.pk_fg);
        }
        if col.is_fk {
            col_x += append_badge_svg(out, col_x, row_y, "FK", &colors.fk_bg, &colors.fk_fg);
        }
        if !col.is_pk && !col.is_fk {
            col_x += 2.0;
        }

        let right_x = card.right() - 10.0;
        let (_max_name_w, max_type_w, gap) = row_text_budgets(card.w, col_x, right_x);
        let (type_text, type_w) = truncate_svg_text(&col.data_type, max_type_w, 10.5, true);
        let name_budget = if type_text.is_empty() {
            (right_x - col_x).max(0.0)
        } else {
            (right_x - col_x - gap - type_w).max(0.0)
        };
        let (name_text, _) = truncate_svg_text(&col.name, name_budget, 11.5, false);

        let text_y = row_y + ROW_H * 0.5 + 4.0;
        if !name_text.is_empty() {
            let _ = writeln!(
                out,
                r#"      <text x="{col_x:.1}" y="{text_y:.1}" font-family="Geist, sans-serif" font-size="11.5" fill="{}">{}</text>"#,
                colors.text,
                xml_escape(&name_text)
            );
        }
        if !type_text.is_empty() {
            let _ = writeln!(
                out,
                r#"      <text x="{right_x:.1}" y="{text_y:.1}" text-anchor="end" font-family="JetBrains Mono, monospace" font-size="10.5" fill="{}">{}</text>"#,
                colors.muted,
                xml_escape(&type_text)
            );
        }
    }

    let hidden = table.columns.len().saturating_sub(visible.len());
    if opts.detail_level == DetailLevel::KeysOnly && hidden > 0 {
        let footer_y = card.y + HEADER_H + visible.len() as f32 * ROW_H;
        let footer_raw = format!("+{hidden} more columns");
        let (footer_text, _) =
            truncate_svg_text(&footer_raw, (card.w - 20.0).max(0.0), 10.0, false);
        let _ = writeln!(
            out,
            r#"      <line x1="{:.1}" y1="{footer_y:.1}" x2="{:.1}" y2="{footer_y:.1}" stroke="{}" stroke-width="1"/>"#,
            card.x,
            card.right(),
            colors.border
        );
        let _ = writeln!(
            out,
            r#"      <text x="{:.1}" y="{:.1}" font-family="Geist, sans-serif" font-size="10" fill="{}">{}</text>"#,
            card.x + 10.0,
            footer_y + FOOTER_H * 0.5 + 3.5,
            colors.muted,
            xml_escape(&footer_text)
        );
    }

    let _ = writeln!(out, "    </g>");
    let _ = writeln!(
        out,
        r#"    <rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="6" fill="none" stroke="{}" stroke-width="1"/>"#,
        card.x, card.y, card.w, card.h, colors.border
    );
}

/// Renders the visible ER diagram into a self-contained SVG document styled with `palette`.
pub fn render_svg(
    graph: &ErGraph,
    layout: &ErLayout,
    edges: &[RoutedEdge],
    palette: &Palette,
    opts: &ErExportOptions,
) -> String {
    let (vb_x, vb_y, vb_w, vb_h) = compute_svg_bounds(layout, edges);
    let colors = SvgColors::from_palette(palette);
    let cards: Vec<(&CardRect, &ErTable)> = layout
        .ordered_cards()
        .into_iter()
        .filter_map(|card| graph.table(&card.table_id).map(|t| (card, t)))
        .collect();

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{vb_w:.1}" height="{vb_h:.1}" viewBox="{vb_x:.1} {vb_y:.1} {vb_w:.1} {vb_h:.1}">"#
    );

    let _ = writeln!(out, "  <defs>");
    let _ = writeln!(
        out,
        r#"    <pattern id="er-dots" width="20" height="20" patternUnits="userSpaceOnUse">"#
    );
    let _ = writeln!(
        out,
        r#"      <circle cx="1" cy="1" r="1" fill="{}"/>"#,
        colors.dot
    );
    let _ = writeln!(out, "    </pattern>");
    for (idx, (card, _)) in cards.iter().enumerate() {
        let _ = writeln!(
            out,
            r#"    <clipPath id="card-clip-{idx}"><rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="6"/></clipPath>"#,
            card.x, card.y, card.w, card.h
        );
    }
    let _ = writeln!(out, "  </defs>");

    let _ = writeln!(
        out,
        r#"  <rect x="{vb_x:.1}" y="{vb_y:.1}" width="{vb_w:.1}" height="{vb_h:.1}" fill="{}"/>"#,
        colors.bg
    );
    let _ = writeln!(
        out,
        r#"  <rect x="{vb_x:.1}" y="{vb_y:.1}" width="{vb_w:.1}" height="{vb_h:.1}" fill="url(#er-dots)"/>"#
    );

    let _ = writeln!(out, r#"  <g id="er-edges">"#);
    for edge in edges {
        append_edge_svg(&mut out, edge, &colors);
    }
    let _ = writeln!(out, "  </g>");

    let _ = writeln!(out, r#"  <g id="er-cards">"#);
    for (idx, (card, table)) in cards.iter().enumerate() {
        append_card_svg(&mut out, idx, card, table, palette, &colors, opts);
    }
    let _ = writeln!(out, "  </g>");
    let _ = writeln!(out, "</svg>");

    out
}

/// Rasterizes an SVG string to a 2x PNG byte buffer using embedded fonts only,
/// clamping the largest output dimension to [`MAX_PNG_DIM`].
pub fn render_png(svg: &str) -> Result<Vec<u8>, String> {
    let mut db = usvg::fontdb::Database::new();
    for (_, bytes) in FONTS {
        db.load_font_data(bytes.to_vec());
    }

    let opt = usvg::Options {
        font_family: "Geist".to_owned(),
        fontdb: Arc::new(db),
        ..Default::default()
    };

    let tree = usvg::Tree::from_str(svg, &opt).map_err(|e| trf!("SVG parse failed: {err}", err = e))?;
    let size = tree.size();
    let tree_w = size.width().max(1.0);
    let tree_h = size.height().max(1.0);
    let scale = 2.0_f32.min(MAX_PNG_DIM as f32 / tree_w.max(tree_h));

    let px_w = ((tree_w * scale).ceil() as u32).clamp(1, MAX_PNG_DIM);
    let px_h = ((tree_h * scale).ceil() as u32).clamp(1, MAX_PNG_DIM);

    let mut pixmap = tiny_skia::Pixmap::new(px_w, px_h)
        .ok_or_else(|| trf!("failed to allocate PNG pixmap ({width}x{height})", width = px_w, height = px_h))?;
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    pixmap
        .encode_png()
        .map_err(|e| trf!("PNG encode failed: {err}", err = e))
}

fn sanitize_mermaid_ident(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        return "_unnamed".to_string();
    }
    if out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }
    out
}

fn sanitize_mermaid_type(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "unknown".to_string()
    } else {
        out
    }
}

fn mermaid_left_card(c: Cardinality) -> &'static str {
    match c {
        Cardinality::One => "||",
        Cardinality::ZeroOrOne => "|o",
        Cardinality::OneOrMany => "}|",
        Cardinality::ZeroOrMany => "}o",
    }
}

fn mermaid_right_card(c: Cardinality) -> &'static str {
    match c {
        Cardinality::One => "||",
        Cardinality::ZeroOrOne => "o|",
        Cardinality::OneOrMany => "|{",
        Cardinality::ZeroOrMany => "o{",
    }
}

/// Renders an ER graph (optionally filtered to `visible_tables`) in Mermaid `erDiagram` syntax.
pub fn render_mermaid(
    graph: &ErGraph,
    visible_tables: Option<&HashSet<String>>,
    detail: DetailLevel,
) -> String {
    let tables: Vec<&ErTable> = graph
        .tables
        .iter()
        .filter(|t| visible_tables.is_none_or(|set| set.contains(&t.id)))
        .collect();

    let mut name_counts: HashMap<&str, usize> = HashMap::new();
    for t in &tables {
        *name_counts.entry(t.name.as_str()).or_insert(0) += 1;
    }

    let mut idents: HashMap<&str, String> = HashMap::with_capacity(tables.len());
    for t in &tables {
        let raw = if name_counts.get(t.name.as_str()).copied().unwrap_or(0) > 1 {
            t.id.as_str()
        } else {
            t.name.as_str()
        };
        idents.insert(t.id.as_str(), sanitize_mermaid_ident(raw));
    }

    let mut out = String::from("erDiagram\n");

    for table in &tables {
        let ident = &idents[table.id.as_str()];
        let _ = writeln!(out, "    {ident} {{");
        for (_, col) in table.visible_columns(detail) {
            let col_type = sanitize_mermaid_type(&col.data_type);
            let col_name = sanitize_mermaid_ident(&col.name);
            let key_tag = match (col.is_pk, col.is_fk) {
                (true, true) => " PK,FK",
                (true, false) => " PK",
                (false, true) => " FK",
                (false, false) => "",
            };
            let _ = writeln!(out, "        {col_type} {col_name}{key_tag}");
        }
        let _ = writeln!(out, "    }}");
    }

    for rel in &graph.relations {
        let (Some(parent_ident), Some(child_ident)) = (
            idents.get(rel.parent_table.as_str()),
            idents.get(rel.child_table.as_str()),
        ) else {
            continue;
        };
        let left = mermaid_left_card(rel.parent_cardinality);
        let right = mermaid_right_card(rel.child_cardinality);
        let label = rel.child_columns.join(", ").replace('"', "'");
        let _ = writeln!(
            out,
            r#"    {parent_ident} {left}--{right} {child_ident} : "{label}""#
        );
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::layout::{LayoutMetrics, compute_layout};
    use crate::er::model::build_er_graph;
    use crate::er::routing::route_edges;
    use crate::ui::tokens::{DARK, LIGHT};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectSchema};

    fn col(name: &str, data_type: &str, nullable: bool, is_primary_key: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            is_primary_key,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn unique_idx(name: &str, columns: &[&str]) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|s| (*s).into()).collect(),
            is_unique: true,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
            ..Default::default()
        }
    }

    fn fk(columns: &[&str], referenced_table: &str, referenced_columns: &[&str]) -> ForeignKeyInfo {
        ForeignKeyInfo {
            name: None,
            columns: columns.iter().map(|s| (*s).into()).collect(),
            referenced_table: referenced_table.into(),
            referenced_columns: referenced_columns.iter().map(|s| (*s).into()).collect(),
            referenced_database: None,
            on_delete: None,
            on_update: None,
        }
    }

    fn tbl(
        name: &str,
        columns: Vec<ColumnInfo>,
        indexes: Vec<IndexInfo>,
        foreign_keys: Vec<ForeignKeyInfo>,
    ) -> ObjectSchema {
        ObjectSchema {
            name: name.into(),
            schema: None,
            kind: "table".into(),
            columns,
            indexes,
            foreign_keys,
        }
    }

    #[test]
    fn svg_contains_tables_columns_crows_foot_and_escapes_xml() {
        let users = tbl(
            "users",
            vec![
                col("id", "int4", false, true),
                col("email", "text", false, false),
            ],
            vec![],
            vec![],
        );
        let orders = tbl(
            "orders",
            vec![
                col("id", "int4", false, true),
                col("user_id", "int4", false, false),
                col("meta<>&\"col", "varchar<10>&\"t", true, false),
            ],
            vec![],
            vec![fk(&["user_id"], "users", &["id"])],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[users, orders], None);
        let layout = compute_layout(
            &graph,
            DetailLevel::AllColumns,
            true,
            &LayoutMetrics::monospace_estimate(),
        );
        let edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        let opts = ErExportOptions::default();

        let dark_svg = render_svg(&graph, &layout, &edges, &DARK, &opts);
        let light_svg = render_svg(&graph, &layout, &edges, &LIGHT, &opts);

        for (theme, svg) in [("dark", &dark_svg), ("light", &light_svg)] {
            assert!(svg.starts_with("<svg"), "{theme}: missing <svg prefix");
            assert!(svg.contains("viewBox="), "{theme}: missing viewBox");
            assert!(svg.contains("users"), "{theme}: missing users table");
            assert!(svg.contains("orders"), "{theme}: missing orders table");
            assert!(svg.contains("PK"), "{theme}: missing PK label");
            assert!(svg.contains("FK"), "{theme}: missing FK label");
            assert!(svg.contains("<path"), "{theme}: missing <path elements");
            assert!(
                svg.contains("meta&lt;&gt;&amp;&quot;col"),
                "{theme}: column identifier not XML-escaped"
            );
            assert!(
                svg.contains("varchar&lt;10&gt;&amp;&quot;t"),
                "{theme}: data type not XML-escaped"
            );
            assert!(
                !svg.contains("meta<>&\"col"),
                "{theme}: raw unescaped identifier leaked into SVG"
            );
        }

        assert_ne!(dark_svg, light_svg);
        assert!(dark_svg.contains(&format!("#{:06x}", DARK.bg)));
        assert!(light_svg.contains(&format!("#{:06x}", LIGHT.bg)));
    }

    #[test]
    fn png_rasterizes_with_embedded_fonts_and_valid_header() {
        let users = tbl(
            "users",
            vec![
                col("id", "int4", false, true),
                col("name", "text", false, false),
            ],
            vec![],
            vec![],
        );
        let orders = tbl(
            "orders",
            vec![
                col("id", "int4", false, true),
                col("user_id", "int4", false, false),
            ],
            vec![],
            vec![fk(&["user_id"], "users", &["id"])],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[users, orders], None);
        let layout = compute_layout(
            &graph,
            DetailLevel::AllColumns,
            true,
            &LayoutMetrics::monospace_estimate(),
        );
        let edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        let svg = render_svg(&graph, &layout, &edges, &DARK, &ErExportOptions::default());

        let png = render_png(&svg).expect("PNG rasterization failed");
        assert!(
            png.starts_with(b"\x89PNG\r\n\x1a\n"),
            "invalid PNG magic header"
        );

        let pixmap = tiny_skia::Pixmap::decode_png(&png).expect("decode generated PNG");
        assert!(pixmap.width() > 0 && pixmap.height() > 0);

        let bg_r = ((DARK.bg >> 16) & 0xff) as u8;
        let bg_g = ((DARK.bg >> 8) & 0xff) as u8;
        let bg_b = (DARK.bg & 0xff) as u8;
        let non_bg_pixels = pixmap
            .pixels()
            .iter()
            .filter(|p| p.red() != bg_r || p.green() != bg_g || p.blue() != bg_b)
            .count();
        assert!(
            non_bg_pixels > 100,
            "expected cards/text to rasterize non-background pixels, got {non_bg_pixels}"
        );

        // Verify text pixels specifically rasterized using embedded fonts by rendering a
        // text-only SVG on DARK.bg and checking non-background pixels exist.
        let text_only_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60" viewBox="0 0 200 60">
                <rect width="200" height="60" fill="#{bg:06x}"/>
                <text x="16" y="36" font-family="Geist" font-size="20" fill="#{fg:06x}">users</text>
            </svg>"##,
            bg = DARK.bg,
            fg = DARK.text
        );
        let text_png = render_png(&text_only_svg).expect("text-only PNG failed");
        let text_pixmap = tiny_skia::Pixmap::decode_png(&text_png).expect("decode text-only PNG");
        let text_pixels = text_pixmap
            .pixels()
            .iter()
            .filter(|p| p.red() != bg_r || p.green() != bg_g || p.blue() != bg_b)
            .count();
        assert!(
            text_pixels > 50,
            "expected embedded Geist font to rasterize text pixels, got {text_pixels}"
        );
    }

    #[test]
    fn png_clamps_giant_canvas_to_max_dim() {
        let giant_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="12000" height="6000" viewBox="0 0 12000 6000">
                <rect width="12000" height="6000" fill="#{bg:06x}"/>
                <rect x="100" y="100" width="400" height="200" fill="#{panel:06x}"/>
            </svg>"##,
            bg = DARK.bg,
            panel = DARK.panel
        );

        let png = render_png(&giant_svg).expect("giant SVG rasterization should not fail");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let pixmap = tiny_skia::Pixmap::decode_png(&png).expect("decode clamped PNG");
        assert!(
            pixmap.width() <= MAX_PNG_DIM,
            "width {} exceeded MAX_PNG_DIM {MAX_PNG_DIM}",
            pixmap.width()
        );
        assert!(
            pixmap.height() <= MAX_PNG_DIM,
            "height {} exceeded MAX_PNG_DIM {MAX_PNG_DIM}",
            pixmap.height()
        );
        assert_eq!(pixmap.width(), MAX_PNG_DIM);
        assert_eq!(pixmap.height(), MAX_PNG_DIM / 2);
    }

    #[test]
    fn mermaid_emits_valid_erdiagram_for_all_cardinalities_and_respects_focus() {
        let parent = tbl(
            "parent",
            vec![
                col("id", "integer", false, true),
                col("label", "text", true, false),
            ],
            vec![],
            vec![],
        );
        let c_one_to_many = tbl(
            "order-items",
            vec![
                col("id", "integer", false, true),
                col("parent_id", "integer", false, false),
            ],
            vec![],
            vec![fk(&["parent_id"], "parent", &["id"])],
        );
        let c_zero_to_one = tbl(
            "user profiles",
            vec![
                col("id", "integer", false, true),
                col("parent_id", "integer", true, false),
            ],
            vec![unique_idx("ux_up_parent", &["parent_id"])],
            vec![fk(&["parent_id"], "parent", &["id"])],
        );
        let c_one_to_one = tbl(
            "c_one_one",
            vec![
                col("id", "integer", false, true),
                col("parent_id", "integer", false, false),
            ],
            vec![unique_idx("ux_oo_parent", &["parent_id"])],
            vec![fk(&["parent_id"], "parent", &["id"])],
        );
        let c_zero_to_many = tbl(
            "c_zero_many",
            vec![
                col("id", "integer", false, true),
                col("parent_id", "integer", true, false),
            ],
            vec![],
            vec![fk(&["parent_id"], "parent", &["id"])],
        );
        let hidden_tbl = tbl(
            "audit_log",
            vec![
                col("id", "integer", false, true),
                col("parent_id", "integer", false, false),
            ],
            vec![],
            vec![fk(&["parent_id"], "parent", &["id"])],
        );

        let graph = build_er_graph(
            EngineKind::Sqlite,
            "main",
            &[
                parent,
                c_one_to_many,
                c_zero_to_one,
                c_one_to_one,
                c_zero_to_many,
                hidden_tbl,
            ],
            None,
        );

        let all = render_mermaid(&graph, None, DetailLevel::AllColumns);
        assert!(all.starts_with("erDiagram\n"));
        assert!(all.contains("||--o{"), "missing ||--o{{ in:\n{all}");
        assert!(all.contains("|o--o|"), "missing |o--o| in:\n{all}");
        assert!(all.contains("||--o|"), "missing ||--o| in:\n{all}");
        assert!(all.contains("|o--o{"), "missing |o--o{{ in:\n{all}");
        assert!(
            all.contains("order_items"),
            "hyphenated table not sanitized"
        );
        assert!(all.contains("user_profiles"), "spaced table not sanitized");
        assert!(!all.contains("order-items"));
        assert!(!all.contains("user profiles"));
        assert!(all.contains("label"));
        assert!(all.contains("audit_log"));

        let visible: HashSet<String> = ["parent", "order-items"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let focused = render_mermaid(&graph, Some(&visible), DetailLevel::KeysOnly);
        assert!(focused.starts_with("erDiagram\n"));
        assert!(focused.contains("parent"));
        assert!(focused.contains("order_items"));
        assert!(!focused.contains("audit_log"));
        assert!(!focused.contains("c_one_one"));
        assert!(
            !focused.contains("label"),
            "KeysOnly should omit non-key column"
        );
    }

    fn parse_hex_color(s: &str) -> u32 {
        let hex = s.strip_prefix('#').expect("expected #rrggbb hex color");
        u32::from_str_radix(hex, 16).expect("valid 24-bit hex color")
    }

    #[test]
    fn svg_colors_meet_wcag_aa_contrast_in_dark_and_light() {
        use crate::ui::tokens::contrast;

        for (theme_name, p) in [("dark", DARK), ("light", LIGHT)] {
            let colors = SvgColors::from_palette(&p);
            let pk_fg = parse_hex_color(&colors.pk_fg);
            let pk_bg = parse_hex_color(&colors.pk_bg);
            let fk_fg = parse_hex_color(&colors.fk_fg);
            let fk_bg = parse_hex_color(&colors.fk_bg);
            let text = parse_hex_color(&colors.text);
            let muted = parse_hex_color(&colors.muted);
            let panel = parse_hex_color(&colors.panel);
            let zebra = parse_hex_color(&colors.zebra);

            assert_eq!(pk_bg, p.accent_fill, "{theme_name} pk_bg mismatch");
            assert_eq!(pk_fg, p.on_accent, "{theme_name} pk_fg mismatch");
            assert_eq!(fk_bg, p.selected, "{theme_name} fk_bg mismatch");
            assert_eq!(fk_fg, p.muted, "{theme_name} fk_fg mismatch");

            for (label, fg, bg) in [
                ("pk_badge", pk_fg, pk_bg),
                ("fk_badge", fk_fg, fk_bg),
                ("col_name_panel", text, panel),
                ("col_name_zebra", text, zebra),
                ("col_type_panel", muted, panel),
                ("col_type_zebra", muted, zebra),
                ("header_text", p.text, p.thead),
            ] {
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{theme_name} {label}: #{fg:06x} on #{bg:06x} contrast {ratio:.2} < 4.5"
                );
            }
        }
    }

    #[test]
    fn svg_truncates_long_types_and_names_without_overlap() {
        let long_enum = "enum('pending','processing','shipped','delivered','cancelled','refunded','chargeback','disputed','archived','expired_hold')";
        assert!(long_enum.len() >= 115);

        let long_col_name = "customer_fulfillment_status_transition_state_code";
        let long_table_name = "enterprise_order_fulfillment_audit_history_records_archive";

        let orders = tbl(
            long_table_name,
            vec![
                col("id", "int4", false, true),
                col(long_col_name, long_enum, false, false),
            ],
            vec![],
            vec![],
        );

        let graph = build_er_graph(EngineKind::MySql, "shop", &[orders], None);
        let layout = compute_layout(
            &graph,
            DetailLevel::AllColumns,
            true,
            &LayoutMetrics::monospace_estimate(),
        );
        let edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        let svg = render_svg(&graph, &layout, &edges, &DARK, &ErExportOptions::default());

        assert!(
            !svg.contains(long_enum),
            "full 120-char enum should be truncated in SVG:\n{svg}"
        );
        assert!(
            !svg.contains(long_col_name),
            "overlong column name should be truncated in SVG:\n{svg}"
        );
        assert!(
            !svg.contains(long_table_name),
            "overlong table name should be truncated in SVG:\n{svg}"
        );
        assert!(svg.contains('…'), "expected ellipsis truncation in SVG:\n{svg}");

        let card = layout.cards.values().next().unwrap();
        let col_x = card.x + 10.0;
        let right_x = card.right() - 10.0;
        let (_max_name_w, max_type_w, gap) = row_text_budgets(card.w, col_x, right_x);
        let (trunc_type, type_w) = truncate_svg_text(long_enum, max_type_w, 10.5, true);
        let name_budget = (right_x - col_x - gap - type_w).max(0.0);
        let (trunc_name, name_w) = truncate_svg_text(long_col_name, name_budget, 11.5, false);

        assert!(trunc_type.ends_with('…'));
        assert!(trunc_name.ends_with('…'));
        assert!(name_w > 40.0, "column name crushed to {name_w}px");
        assert!(
            col_x + name_w + gap <= right_x - type_w + 0.01,
            "name ({}..{}) collides with type ({}..{})",
            col_x,
            col_x + name_w,
            right_x - type_w,
            right_x
        );

        let png = render_png(&svg).expect("PNG rasterization with truncated labels failed");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
