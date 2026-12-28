//! Spatial Map View panel for QueryView (renders WKT/EWKT, GeoJSON, and Lat/Lng results
//! using Mercator projection on a GPUI canvas, with GeoJSON export).

use manta_app::i18n::tr;
use manta_app::trf;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::geo_map::{MapDataset, MapGeometry, SpatialSource, project_uniform};
use manta_app::ui::chrome::{TypeStyleExt, empty_state};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{ghost_button, icon_button};
use manta_app::ui::theme_runtime::{current_ui_prefs, mono_font, palette, save_ui_prefs, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::driver::QueryResult;

pub struct MapPanel {
    result: QueryResult,
    spatial_cols: Vec<(usize, String)>,
    selected_col: Option<usize>,
    dataset: Option<MapDataset>,
    exporting: bool,
    status: Option<(bool, String)>,
}

impl MapPanel {
    pub fn new(result: &QueryResult) -> Self {
        let spatial_cols = MapDataset::spatial_columns(result);
        let selected_col = spatial_cols.first().map(|(i, _)| *i);
        Self {
            result: result.clone(),
            spatial_cols,
            selected_col,
            dataset: MapDataset::from_result(result),
            exporting: false,
            status: None,
        }
    }

    pub fn has_features(&self) -> bool {
        self.dataset
            .as_ref()
            .is_some_and(|ds| !ds.features.is_empty())
    }

    pub fn set_result(&mut self, result: &QueryResult, cx: &mut Context<Self>) {
        self.result = result.clone();
        self.spatial_cols = MapDataset::spatial_columns(result);
        self.selected_col = self.spatial_cols.first().map(|(i, _)| *i);
        self.dataset = MapDataset::from_result(result);
        self.status = None;
        cx.notify();
    }

    fn select_column(&mut self, col_idx: usize, cx: &mut Context<Self>) {
        self.selected_col = Some(col_idx);
        self.dataset = MapDataset::from_geometry_column(&self.result, col_idx)
            .or_else(|| MapDataset::from_result(&self.result));
        self.status = None;
        cx.notify();
    }

    fn export_geojson(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.exporting {
            return;
        }
        let Some(ds) = self.dataset.as_ref() else {
            return;
        };
        let geojson = ds.to_geojson();
        let default_dir = current_ui_prefs(cx)
            .export_dir
            .filter(|d| d.is_dir())
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        self.exporting = true;
        cx.notify();
        let rx = cx.prompt_for_new_path(&default_dir, Some("query_map.geojson"));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut path))) = rx.await else {
                let _ = this.update(cx, |panel, cx| {
                    panel.exporting = false;
                    cx.notify();
                });
                return;
            };
            if path.extension().is_none() {
                path.set_extension("geojson");
            }
            let res = cx
                .background_executor()
                .spawn({
                    let p = path.clone();
                    async move { std::fs::write(&p, geojson).map_err(|e| e.to_string()) }
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.exporting = false;
                panel.status = Some(match res {
                    Ok(()) => {
                        if let Some(parent) = path.parent().map(PathBuf::from) {
                            save_ui_prefs(cx, |prefs| prefs.export_dir = Some(parent));
                        }
                        let name = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("query_map.geojson");
                        (false, trf!("Exported {file}", file = name))
                    }
                    Err(e) => (true, trf!("GeoJSON export failed: {err}", err = e)),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for MapPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);

        let Some(ds) = self.dataset.clone() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(empty_state(
                    &p,
                    tr("No spatial columns detected — select WKT/EWKT (POINT, LINESTRING, POLYGON), GeoJSON, or lat/lng columns."),
                ))
                .into_any_element();
        };

        let source_desc = match &ds.source {
            SpatialSource::GeometryColumn(col) => trf!("Geometry: {column}", column = col),
            SpatialSource::LatLngColumns { lat_col, lon_col } => {
                trf!("Coordinates: {lat_col}, {lon_col}", lat_col = lat_col, lon_col = lon_col)
            }
        };
        let bounds_desc = trf!(
            "Lat {min_lat}..{max_lat} · Lon {min_lon}..{max_lon}",
            min_lat = format!("{:.3}", ds.min_lat),
            max_lat = format!("{:.3}", ds.max_lat),
            min_lon = format!("{:.3}", ds.min_lon),
            max_lon = format!("{:.3}", ds.max_lon),
        );
        let count_desc = if ds.truncated {
            trf!("{count} feature(s) (capped)", count = ds.features.len())
        } else {
            trf!("{count} feature(s)", count = ds.features.len())
        };

        let spatial_cols = self.spatial_cols.clone();
        let has_multi_cols = spatial_cols.len() > 1;
        let selected_col = self.selected_col;
        let weak_col = cx.entity().downgrade();
        let toolbar = div()
            .flex_none()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .flex()
            .items_center()
            .gap_3()
            .when(has_multi_cols, |d| {
                d.child(
                    ghost_button("map-col-picker", source_desc.clone(), Some(IconName::ChevronDown))
                        .dropdown_menu(move |mut m, _, _| {
                            for (idx, name) in &spatial_cols {
                                let idx = *idx;
                                let w = weak_col.clone();
                                m = m.item(
                                    MenuItem::new(name.clone())
                                        .checked(selected_col == Some(idx))
                                        .on_click(move |_, _, cx| {
                                            w.update(cx, |this, cx| this.select_column(idx, cx))
                                                .ok();
                                        }),
                                );
                            }
                            m
                        }),
                )
            })
            .when(!has_multi_cols, |d| {
                d.child(
                    div()
                        .type_role(TypeRole::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(source_desc),
                )
            })
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(count_desc),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono)
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(bounds_desc),
            )
            .when_some(self.status.clone(), |d, (is_err, msg)| {
                let color = if is_err { p.danger } else { p.success };
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(color))
                                .child(msg),
                        )
                        .child(
                            icon_button("map-dismiss-status", IconName::Close, tr("Dismiss"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.status = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                ghost_button("map-export-geojson", tr("Export GeoJSON…"), Some(IconName::Download))
                    .flex_none()
                    .loading(self.exporting)
                    .disabled(self.exporting)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.export_geojson(window, cx);
                    })),
            );

        let grid_color = with_alpha(p.border, 0.7);
        let point_fill = rgb(p.accent);
        let line_color = rgb(p.accent);
        let poly_fill = with_alpha(p.accent, 0.22);
        let bg_color = rgb(p.bg);

        let map_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window.paint_quad(fill(bounds, bg_color));
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let pad = 20.0_f32;
                let (gx0, gy0) = project_uniform(w, h, pad, 0.0, 0.0);
                let (gx1, gy1) = project_uniform(w, h, pad, 1.0, 1.0);
                let box_w = (gx1 - gx0).max(1.0);
                let box_h = (gy1 - gy0).max(1.0);
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);

                // Graticule lines (4x4) fitted to the uniform square region.
                for step in 0..=4 {
                    let t = step as f32 / 4.0;
                    let gx = px(ox + gx0 + t * box_w);
                    let gy = px(oy + gy0 + t * box_h);
                    window.paint_quad(fill(
                        Bounds::new(point(gx, px(oy + gy0)), size(px(1.), px(box_h))),
                        grid_color,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(px(ox + gx0), gy), size(px(box_w), px(1.))),
                        grid_color,
                    ));
                }

                let to_pt = |ll| {
                    let (nx, ny) = ds.project(ll);
                    let (ux, uy) = project_uniform(w, h, pad, nx, ny);
                    point(px(ox + ux), px(oy + uy))
                };

                for feat in &ds.features {
                    match &feat.geometry {
                        MapGeometry::Point(ll) => {
                            let pt = to_pt(*ll);
                            let r = px(4.);
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(pt.x - r, pt.y - r),
                                    size(r * 2., r * 2.),
                                ),
                                Corners::all(r),
                                point_fill,
                                Edges::all(px(1.)),
                                bg_color,
                                BorderStyle::Solid,
                            ));
                        }
                        MapGeometry::LineString(pts) => {
                            if pts.len() >= 2 {
                                let mut pb = PathBuilder::stroke(px(2.));
                                pb.move_to(to_pt(pts[0]));
                                for p in &pts[1..] {
                                    pb.line_to(to_pt(*p));
                                }
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, line_color);
                                }
                            }
                        }
                        MapGeometry::Polygon(ring) => {
                            if ring.len() >= 3 {
                                let mut fill_pb = PathBuilder::fill();
                                fill_pb.move_to(to_pt(ring[0]));
                                for p in &ring[1..] {
                                    fill_pb.line_to(to_pt(*p));
                                }
                                fill_pb.close();
                                if let Ok(path) = fill_pb.build() {
                                    window.paint_path(path, poly_fill);
                                }
                                let mut stroke_pb = PathBuilder::stroke(px(1.5));
                                stroke_pb.move_to(to_pt(ring[0]));
                                for p in &ring[1..] {
                                    stroke_pb.line_to(to_pt(*p));
                                }
                                stroke_pb.close();
                                if let Ok(path) = stroke_pb.build() {
                                    window.paint_path(path, line_color);
                                }
                            }
                        }
                    }
                }
            },
        )
        .size_full();

        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(map_canvas))
            .into_any_element()
    }
}
