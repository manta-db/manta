//! GPUI-free Result Charts engine: auto-detects X/Y axes from a `QueryResult` (capped at
//! 50,000 rows), computes clean Y-axis ticks and plot geometry for Bar / Line / Area / Scatter
//! charts, and exports crisp SVG and 2x PNG via [`crate::er::export::render_png`].

use crate::i18n::tr;
use crate::trf;
use std::fmt::Write as _;

use manta_core::driver::{QueryResult, Value};

use crate::ui::components::composite;
use crate::ui::tokens::Palette;

/// Maximum rows plotted from a query result (matching TablePro's 50,000-row cap).
pub const MAX_CHART_ROWS: usize = 50_000;
/// Maximum bars rendered cleanly before downsampling bar buckets.
pub const MAX_BAR_POINTS: usize = 200;
/// Maximum line/area/scatter points rendered directly on canvas/SVG.
pub const MAX_SERIES_POINTS: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChartKind {
    #[default]
    Bar,
    Line,
    Area,
    Scatter,
}

impl ChartKind {
    pub const ALL: [Self; 4] = [Self::Bar, Self::Line, Self::Area, Self::Scatter];

    pub fn label(self) -> &'static str {
        match self {
            Self::Bar => tr("Bar"),
            Self::Line => tr("Line"),
            Self::Area => tr("Area"),
            Self::Scatter => tr("Scatter"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChartSpec {
    pub kind: ChartKind,
    pub x_col: usize,
    pub y_col: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartPoint {
    pub label: String,
    pub x_num: Option<f64>,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartData {
    pub x_label: String,
    pub y_label: String,
    pub points: Vec<ChartPoint>,
    pub y_min: f64,
    pub y_max: f64,
    pub x_min: Option<f64>,
    pub x_max: Option<f64>,
    pub total_rows: usize,
    pub downsampled: bool,
}

/// Extracts a finite `f64` from a SQL [`Value`] (including numeric strings such as `NUMERIC`).
pub fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) if f.is_finite() => Some(*f),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Text(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn value_label(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => format_compact_num(*f),
        Value::Text(s) => s.clone(),
        Value::Json(j) => j.to_string(),
        Value::Bytes(b) => format!("{} B", b.len()),
    }
}

/// Returns whether column `col_idx` contains at least one finite numeric value in the first 100 rows.
pub fn is_numeric_column(result: &QueryResult, col_idx: usize) -> bool {
    result
        .rows
        .iter()
        .take(100)
        .filter_map(|r| r.get(col_idx))
        .any(|v| value_as_f64(v).is_some())
}

/// Picks sensible initial `(kind, x_col, y_col)` for `result`, or `None` if there is no numeric column.
pub fn default_chart_spec(result: &QueryResult) -> Option<ChartSpec> {
    if result.columns.is_empty() || result.rows.is_empty() {
        return None;
    }
    let numeric: Vec<usize> = (0..result.columns.len())
        .filter(|&i| is_numeric_column(result, i))
        .collect();
    let &y_col = numeric.last()?;
    let x_col = (0..result.columns.len())
        .find(|&i| i != y_col && !numeric.contains(&i))
        .or_else(|| (0..result.columns.len()).find(|&i| i != y_col))
        .unwrap_or(y_col);
    let kind = if result.rows.len() > 40 {
        ChartKind::Line
    } else {
        ChartKind::Bar
    };
    Some(ChartSpec { kind, x_col, y_col })
}

/// Extracts plottable points and axis bounds from `result` according to `spec`.
pub fn build_chart_data(result: &QueryResult, spec: &ChartSpec) -> Result<ChartData, String> {
    let x_info = result
        .columns
        .get(spec.x_col)
        .ok_or_else(|| tr("Selected X column is out of range.").to_string())?;
    let y_info = result
        .columns
        .get(spec.y_col)
        .ok_or_else(|| tr("Selected Y column is out of range.").to_string())?;

    let total_rows = result.rows.len();
    let capped_rows = total_rows.min(MAX_CHART_ROWS);
    let mut raw: Vec<ChartPoint> = Vec::with_capacity(capped_rows.min(MAX_SERIES_POINTS));

    for (idx, row) in result.rows.iter().take(capped_rows).enumerate() {
        let Some(y) = row.get(spec.y_col).and_then(value_as_f64) else {
            continue;
        };
        let (label, x_num) = if spec.x_col == spec.y_col && result.columns.len() == 1 {
            (format!("#{}", idx + 1), Some((idx + 1) as f64))
        } else {
            let xv = row.get(spec.x_col).unwrap_or(&Value::Null);
            (value_label(xv), value_as_f64(xv))
        };
        raw.push(ChartPoint { label, x_num, y });
    }

    if raw.is_empty() {
        return Err(trf!("Column `{column}` has no numeric values to plot.", column = y_info.name));
    }

    let max_pts = match spec.kind {
        ChartKind::Bar => MAX_BAR_POINTS,
        ChartKind::Line | ChartKind::Area | ChartKind::Scatter => MAX_SERIES_POINTS,
    };
    let downsampled = raw.len() > max_pts || total_rows > MAX_CHART_ROWS;
    let points = if raw.len() > max_pts {
        let step = raw.len() as f64 / max_pts as f64;
        (0..max_pts)
            .map(|i| raw[((i as f64) * step) as usize].clone())
            .collect()
    } else {
        raw
    };

    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for pt in &points {
        y_min = y_min.min(pt.y);
        y_max = y_max.max(pt.y);
    }
    if spec.kind == ChartKind::Bar || spec.kind == ChartKind::Area {
        y_min = y_min.min(0.0);
        y_max = y_max.max(0.0);
    }
    if (y_max - y_min).abs() < 1e-12 {
        let pad = if y_max.abs() > 1e-6 {
            y_max.abs() * 0.2
        } else {
            1.0
        };
        y_min -= pad;
        y_max += pad;
    }

    let (x_min, x_max) = if spec.kind == ChartKind::Scatter && points.iter().all(|p| p.x_num.is_some())
    {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for pt in &points {
            if let Some(x) = pt.x_num {
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
        if (hi - lo).abs() < 1e-12 {
            (Some(lo - 1.0), Some(hi + 1.0))
        } else {
            (Some(lo), Some(hi))
        }
    } else {
        (None, None)
    };

    Ok(ChartData {
        x_label: x_info.name.clone(),
        y_label: y_info.name.clone(),
        points,
        y_min,
        y_max,
        x_min,
        x_max,
        total_rows,
        downsampled,
    })
}

/// Formats numbers cleanly for axis ticks (`1.2k`, `3.4M`, `42`, `0.25`).
pub fn format_compact_num(v: f64) -> String {
    let abs = v.abs();
    if abs >= 1_000_000_000.0 {
        format!("{:.1}B", v / 1_000_000_000.0)
    } else if abs >= 1_000_000.0 {
        format!("{:.1}M", v / 1_000_000.0)
    } else if abs >= 10_000.0 {
        format!("{:.1}k", v / 1_000.0)
    } else if (v - v.round()).abs() < 1e-9 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.2}")
    }
}

/// Five evenly spaced Y-axis ticks from `y_min` to `y_max`.
pub fn y_ticks(y_min: f64, y_max: f64) -> [f64; 5] {
    let span = y_max - y_min;
    [
        y_min,
        y_min + span * 0.25,
        y_min + span * 0.50,
        y_min + span * 0.75,
        y_max,
    ]
}

fn hex_color(rgb: u32) -> String {
    format!("#{rgb:06x}")
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Renders `data` as a standalone SVG string sized `(width, height)` using `palette`.
pub fn render_chart_svg(
    data: &ChartData,
    kind: ChartKind,
    width: f32,
    height: f32,
    p: &Palette,
) -> String {
    let w = width.max(320.0);
    let h = height.max(200.0);
    let pad_l = 64.0_f32;
    let pad_r = 24.0_f32;
    let pad_t = 24.0_f32;
    let pad_b = 46.0_f32;
    let plot_w = (w - pad_l - pad_r).max(40.0);
    let plot_h = (h - pad_t - pad_b).max(40.0);

    let bg = hex_color(p.panel);
    let grid = hex_color(composite(p.border, 0.75, p.panel));
    let muted = hex_color(p.muted);
    let text = hex_color(p.text);
    let accent = hex_color(p.accent);
    let area_fill = hex_color(composite(p.accent, 0.22, p.panel));

    let map_y = |val: f64| -> f32 {
        let t = ((val - data.y_min) / (data.y_max - data.y_min)).clamp(0.0, 1.0) as f32;
        pad_t + plot_h * (1.0 - t)
    };
    let map_x = |idx: usize, x_num: Option<f64>| -> f32 {
        if let (Some(xn), Some(lo), Some(hi)) = (x_num, data.x_min, data.x_max) {
            let t = ((xn - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
            pad_l + t * plot_w
        } else if data.points.len() <= 1 {
            pad_l + plot_w * 0.5
        } else {
            pad_l + (idx as f32 / (data.points.len() - 1) as f32) * plot_w
        }
    };

    let mut svg = String::with_capacity(4096);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#
    );
    let _ = writeln!(svg, r#"  <rect width="{w}" height="{h}" fill="{bg}"/>"#);

    // Horizontal gridlines & Y ticks.
    for tick in y_ticks(data.y_min, data.y_max) {
        let y = map_y(tick);
        let _ = writeln!(
            svg,
            r#"  <line x1="{pad_l}" y1="{y:.1}" x2="{:.1}" y2="{y:.1}" stroke="{grid}" stroke-width="1"/>"#,
            pad_l + plot_w
        );
        let _ = writeln!(
            svg,
            r#"  <text x="{:.1}" y="{:.1}" fill="{muted}" font-family="Geist, sans-serif" font-size="11" text-anchor="end">{}</text>"#,
            pad_l - 8.0,
            y + 4.0,
            xml_esc(&format_compact_num(tick))
        );
    }

    let zero_y = map_y(0.0_f64.clamp(data.y_min, data.y_max));
    let n = data.points.len();

    match kind {
        ChartKind::Bar => {
            let slot = plot_w / n.max(1) as f32;
            let bar_w = (slot * 0.72).clamp(2.0, 48.0);
            for (i, pt) in data.points.iter().enumerate() {
                let cx = pad_l + (i as f32 + 0.5) * slot;
                let y = map_y(pt.y);
                let top = y.min(zero_y);
                let bh = (y - zero_y).abs().max(1.0);
                let _ = writeln!(
                    svg,
                    r#"  <rect x="{:.1}" y="{top:.1}" width="{bar_w:.1}" height="{bh:.1}" rx="2" fill="{accent}"/>"#,
                    cx - bar_w * 0.5
                );
            }
        }
        ChartKind::Line | ChartKind::Area => {
            let coords: Vec<(f32, f32)> = data
                .points
                .iter()
                .enumerate()
                .map(|(i, pt)| (map_x(i, pt.x_num), map_y(pt.y)))
                .collect();
            if kind == ChartKind::Area && coords.len() >= 2 {
                let mut pts = String::new();
                let _ = write!(pts, "{:.1},{zero_y:.1} ", coords[0].0);
                for (x, y) in &coords {
                    let _ = write!(pts, "{x:.1},{y:.1} ");
                }
                let _ = write!(pts, "{:.1},{zero_y:.1}", coords[coords.len() - 1].0);
                let _ = writeln!(svg, r#"  <polygon points="{pts}" fill="{area_fill}"/>"#);
            }
            if coords.len() >= 2 {
                let pts: String = coords
                    .iter()
                    .map(|(x, y)| format!("{x:.1},{y:.1}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = writeln!(
                    svg,
                    r#"  <polyline points="{pts}" fill="none" stroke="{accent}" stroke-width="2" stroke-linejoin="round"/>"#
                );
            }
            if coords.len() <= 80 {
                for (x, y) in coords {
                    let _ = writeln!(
                        svg,
                        r#"  <circle cx="{x:.1}" cy="{y:.1}" r="3" fill="{accent}"/>"#
                    );
                }
            }
        }
        ChartKind::Scatter => {
            for (i, pt) in data.points.iter().enumerate() {
                let x = map_x(i, pt.x_num);
                let y = map_y(pt.y);
                let _ = writeln!(
                    svg,
                    r#"  <circle cx="{x:.1}" cy="{y:.1}" r="3.5" fill="{accent}" fill-opacity="0.82"/>"#
                );
            }
        }
    }

    // X-axis tick labels (at most 6 evenly spaced).
    let label_count = n.min(6);
    if label_count > 0 {
        for k in 0..label_count {
            let idx = if label_count == 1 {
                0
            } else {
                k * (n - 1) / (label_count - 1)
            };
            let pt = &data.points[idx];
            let x = if kind == ChartKind::Bar {
                pad_l + (idx as f32 + 0.5) * (plot_w / n as f32)
            } else {
                map_x(idx, pt.x_num)
            };
            let short: String = pt.label.chars().take(14).collect();
            let _ = writeln!(
                svg,
                r#"  <text x="{x:.1}" y="{:.1}" fill="{muted}" font-family="Geist, sans-serif" font-size="10.5" text-anchor="middle">{}</text>"#,
                pad_t + plot_h + 18.0,
                xml_esc(&short)
            );
        }
    }

    // Axis titles.
    let _ = writeln!(
        svg,
        r#"  <text x="{:.1}" y="{:.1}" fill="{text}" font-family="Geist, sans-serif" font-size="11" font-weight="600" text-anchor="middle">{} vs {}</text>"#,
        pad_l + plot_w * 0.5,
        h - 8.0,
        xml_esc(&data.x_label),
        xml_esc(&data.y_label),
    );
    svg.push_str("</svg>\n");
    svg
}

/// Rasterizes the chart to a 2x PNG byte buffer using Manta's embedded fonts + `resvg`.
pub fn render_chart_png(
    data: &ChartData,
    kind: ChartKind,
    width: f32,
    height: f32,
    p: &Palette,
) -> Result<Vec<u8>, String> {
    let svg = render_chart_svg(data, kind, width, height, p);
    crate::er::export::render_png(&svg)
}

/// Formats numeric min/mid/max X-axis ticks for Scatter plots using the true numeric domain.
pub fn scatter_x_ticks(min: f64, max: f64) -> [String; 3] {
    let mid = min + (max - min) * 0.5;
    [
        format_compact_num(min),
        format_compact_num(mid),
        format_compact_num(max),
    ]
}

/// Truncates a categorical axis label to at most `max_chars` characters, appending `…` if cut.
pub fn truncate_label(label: &str, max_chars: usize) -> String {
    let count = label.chars().count();
    if count <= max_chars {
        label.to_string()
    } else if max_chars <= 1 {
        "…".to_string()
    } else {
        let mut out: String = label.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tokens::DARK;
    use manta_core::driver::ColumnInfo;

    fn col(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: String::new(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn sample_result() -> QueryResult {
        QueryResult {
            columns: vec![col("month"), col("revenue"), col("profit")],
            rows: vec![
                vec![Value::Text("Jan".into()), Value::Int(120), Value::Float(-10.5)],
                vec![Value::Text("Feb".into()), Value::Int(240), Value::Float(45.0)],
                vec![Value::Text("Mar".into()), Value::Int(180), Value::Float(22.0)],
            ],
            ..Default::default()
        }
    }

    #[test]
    fn auto_detects_axes_and_renders_all_four_chart_kinds_plus_png() {
        let res = sample_result();
        let spec = default_chart_spec(&res).unwrap();
        assert_eq!(spec.x_col, 0);
        assert_eq!(spec.y_col, 2);

        for kind in ChartKind::ALL {
            let s = ChartSpec { kind, ..spec };
            let data = build_chart_data(&res, &s).unwrap();
            assert_eq!(data.points.len(), 3);
            let svg = render_chart_svg(&data, kind, 800.0, 400.0, &DARK);
            assert!(svg.starts_with("<svg"), "{kind:?}");
            assert!(svg.contains("</svg>"));
        }

        let data = build_chart_data(&res, &spec).unwrap();
        let png = render_chart_png(&data, ChartKind::Bar, 640.0, 360.0, &DARK).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn rejects_non_numeric_y_column() {
        let res = QueryResult {
            columns: vec![col("name"), col("city")],
            rows: vec![vec![Value::Text("Alice".into()), Value::Text("Hanoi".into())]],
            ..Default::default()
        };
        assert!(default_chart_spec(&res).is_none());
        let err = build_chart_data(
            &res,
            &ChartSpec {
                kind: ChartKind::Bar,
                x_col: 0,
                y_col: 1,
            },
        )
        .unwrap_err();
        assert!(err.contains("no numeric values"), "{err}");
    }

    #[test]
    fn scatter_x_ticks_uses_numeric_domain_not_row_order() {
        assert_eq!(scatter_x_ticks(10.0, 90.0), ["10", "50", "90"]);
    }
}
