//! Spatial Map View panel for QueryView (renders WKT/EWKT, GeoJSON, and Lat/Lng results
//! using Mercator projection on a GPUI canvas, with GeoJSON export).

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::geo_map::{MapDataset, MapGeometry, SpatialSource};
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::ghost_button;
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_core::driver::QueryResult;

pub struct MapPanel {
    dataset: Option<MapDataset>,
    status: Option<String>,
}

impl MapPanel {
    pub fn new(result: &QueryResult) -> Self {
        Self {
            dataset: MapDataset::from_result(result),
            status: None,
        }
    }

    pub fn set_result(&mut self, result: &QueryResult, cx: &mut Context<Self>) {
        self.dataset = MapDataset::from_result(result);
        self.status = None;
        cx.notify();
    }

    fn export_geojson(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ds) = self.dataset.as_ref() else {
            return;
        };
        let geojson = ds.to_geojson();
        let default_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&default_dir, Some("query_map.geojson"));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn({
                    let p = path.clone();
                    async move { std::fs::write(&p, geojson).map_err(|e| e.to_string()) }
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.status = Some(match res {
                    Ok(()) => format!("Exported GeoJSON to {}", path.display()),
                    Err(e) => format!("GeoJSON export failed: {e}"),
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
                    p,
                    "No spatial columns detected — select WKT/EWKT (POINT, LINESTRING, POLYGON), GeoJSON, or lat/lng columns.",
                ))
                .into_any_element();
        };

        let source_desc = match &ds.source {
            SpatialSource::GeometryColumn(col) => format!("Geometry: {col}"),
            SpatialSource::LatLngColumns { lat_col, lon_col } => {
                format!("Coordinates: {lat_col}, {lon_col}")
            }
        };
        let bounds_desc = format!(
            "Lat {:.3}..{:.3} · Lon {:.3}..{:.3}",
            ds.min_lat, ds.max_lat, ds.min_lon, ds.max_lon
        );
        let count_desc = format!(
            "{} feature(s){}",
            ds.features.len(),
            if ds.truncated { " (capped)" } else { "" }
        );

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
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.text))
                    .child(source_desc),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(count_desc),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono)
                    .text_size(px(11.))
                    .text_color(rgb(p.muted))
                    .child(bounds_desc),
            )
            .when_some(self.status.clone(), |d, msg| {
                d.child(div().text_xs().text_color(rgb(p.success)).child(msg))
            })
            .child(
                ghost_button("map-export-geojson", "Export GeoJSON…", Some(IconName::Download))
                    .xsmall()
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
                let pad = px(20.);
                let inner_w = (f32::from(bounds.size.width) - 40.).max(20.);
                let inner_h = (f32::from(bounds.size.height) - 40.).max(20.);
                let origin_x = f32::from(bounds.origin.x + pad);
                let origin_y = f32::from(bounds.origin.y + pad);

                // Graticule lines (4x4).
                for step in 0..=4 {
                    let t = step as f32 / 4.0;
                    let gx = px(origin_x + t * inner_w);
                    let gy = px(origin_y + t * inner_h);
                    window.paint_quad(fill(
                        Bounds::new(point(gx, bounds.origin.y + pad), size(px(1.), px(inner_h))),
                        grid_color,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.origin.x + pad, gy), size(px(inner_w), px(1.))),
                        grid_color,
                    ));
                }

                let to_pt = |ll| {
                    let (nx, ny) = ds.project(ll);
                    point(px(origin_x + nx * inner_w), px(origin_y + ny * inner_h))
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
