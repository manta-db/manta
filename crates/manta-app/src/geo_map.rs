//! Spatial geometry detection & projection for Map View in Query results.
//!
//! Automatically detects:
//! - WKT / EWKT columns (`POINT(lon lat)`, `LINESTRING(...)`, `POLYGON((...))`, `MULTIPOINT(...)`,
//!   with optional `SRID=4326;` prefix)
//! - GeoJSON columns (`Point`, `LineString`, `Polygon`, `Feature`)
//! - Numeric Latitude / Longitude column pairs (`lat`/`latitude` + `lon`/`lng`/`longitude`)

use manta_core::driver::{QueryResult, Value};

/// Maximum number of spatial features rendered to keep canvas painting responsive.
pub const MAX_MAP_FEATURES: usize = 20_000;

/// Geographic coordinate `(longitude, latitude)` in WGS84 degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LonLat {
    pub lon: f64,
    pub lat: f64,
}

/// One parsed spatial geometry feature from a query result row.
#[derive(Debug, Clone, PartialEq)]
pub enum MapGeometry {
    Point(LonLat),
    LineString(Vec<LonLat>),
    Polygon(Vec<LonLat>),
}

/// Feature with row index and optional display label.
#[derive(Debug, Clone, PartialEq)]
pub struct MapFeature {
    pub row_index: usize,
    pub label: Option<String>,
    pub geometry: MapGeometry,
}

/// How spatial features were detected from the result set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpatialSource {
    GeometryColumn(String),
    LatLngColumns { lat_col: String, lon_col: String },
}

/// Complete extracted map dataset ready for 2D projection.
#[derive(Debug, Clone, PartialEq)]
pub struct MapDataset {
    pub source: SpatialSource,
    pub features: Vec<MapFeature>,
    pub min_lon: f64,
    pub max_lon: f64,
    pub min_lat: f64,
    pub max_lat: f64,
    pub truncated: bool,
}

/// Projects normalized `[0..1, 0..1]` Mercator coordinates into a centered square region inside
/// `bounds_w × bounds_h` (with `pad` margin on all sides) so maps never stretch in wide panes.
pub fn project_uniform(
    bounds_w: f32,
    bounds_h: f32,
    pad: f32,
    nx: f32,
    ny: f32,
) -> (f32, f32) {
    let avail_w = (bounds_w - pad * 2.0).max(20.0);
    let avail_h = (bounds_h - pad * 2.0).max(20.0);
    let side = avail_w.min(avail_h);
    let ox = pad + (avail_w - side) * 0.5;
    let oy = pad + (avail_h - side) * 0.5;
    (ox + nx * side, oy + ny * side)
}

impl MapDataset {
    /// Lists all geometry/WKT/GeoJSON columns detected in `result`.
    pub fn spatial_columns(result: &QueryResult) -> Vec<(usize, String)> {
        if result.columns.is_empty() || result.rows.is_empty() {
            return Vec::new();
        }
        result
            .columns
            .iter()
            .enumerate()
            .filter_map(|(col_idx, col)| {
                let matches = result
                    .rows
                    .iter()
                    .take(25)
                    .filter_map(|r| r.get(col_idx))
                    .any(|v| !parse_value_geometries(v).is_empty());
                matches.then(|| (col_idx, col.name.clone()))
            })
            .collect()
    }

    /// Extracts spatial features from a specific geometry column index.
    pub fn from_geometry_column(result: &QueryResult, col_idx: usize) -> Option<Self> {
        let col = result.columns.get(col_idx)?;
        let label_col = result.columns.iter().position(|c| {
            let n = c.name.to_ascii_lowercase();
            matches!(n.as_str(), "name" | "title" | "label" | "city" | "id")
        });
        let mut features = Vec::new();
        let mut truncated = false;
        for (row_idx, row) in result.rows.iter().enumerate() {
            let Some(val) = row.get(col_idx) else {
                continue;
            };
            let label = label_col
                .and_then(|li| row.get(li))
                .filter(|v| !matches!(v, Value::Null))
                .map(ToString::to_string);
            for geometry in parse_value_geometries(val) {
                if features.len() >= MAX_MAP_FEATURES {
                    truncated = true;
                    break;
                }
                features.push(MapFeature {
                    row_index: row_idx,
                    label: label.clone(),
                    geometry,
                });
            }
            if truncated {
                break;
            }
        }
        if features.is_empty() {
            return None;
        }
        build_dataset(
            SpatialSource::GeometryColumn(col.name.clone()),
            features,
            truncated,
        )
    }

    /// Extracts spatial features from `result`, preferring geometry/WKT/GeoJSON columns first,
    /// then falling back to latitude/longitude column pairs.
    pub fn from_result(result: &QueryResult) -> Option<Self> {
        if result.columns.is_empty() || result.rows.is_empty() {
            return None;
        }
        let label_col = result.columns.iter().position(|c| {
            let n = c.name.to_ascii_lowercase();
            matches!(n.as_str(), "name" | "title" | "label" | "city" | "id")
        });

        // 1. Try geometry / WKT / GeoJSON column detection (inspect first 25 non-null rows).
        for (col_idx, col) in result.columns.iter().enumerate() {
            let sample_matches = result
                .rows
                .iter()
                .take(25)
                .filter_map(|r| r.get(col_idx))
                .any(|v| !parse_value_geometries(v).is_empty());
            if sample_matches {
                let mut features = Vec::new();
                let mut truncated = false;
                for (row_idx, row) in result.rows.iter().enumerate() {
                    let Some(val) = row.get(col_idx) else {
                        continue;
                    };
                    let label = label_col
                        .and_then(|li| row.get(li))
                        .filter(|v| !matches!(v, Value::Null))
                        .map(ToString::to_string);
                    for geom in parse_value_geometries(val) {
                        if features.len() >= MAX_MAP_FEATURES {
                            truncated = true;
                            break;
                        }
                        features.push(MapFeature {
                            row_index: row_idx,
                            label: label.clone(),
                            geometry: geom,
                        });
                    }
                    if truncated {
                        break;
                    }
                }
                if let Some(ds) = build_dataset(
                    SpatialSource::GeometryColumn(col.name.clone()),
                    features,
                    truncated,
                ) {
                    return Some(ds);
                }
            }
        }

        // 2. Fallback: numeric lat/lon column pair.
        let lat_idx = result.columns.iter().position(|c| {
            matches!(
                c.name.to_ascii_lowercase().as_str(),
                "lat" | "latitude" | "geo_lat" | "y_lat"
            )
        })?;
        let lon_idx = result.columns.iter().position(|c| {
            matches!(
                c.name.to_ascii_lowercase().as_str(),
                "lon" | "lng" | "long" | "longitude" | "geo_lon" | "geo_lng"
            )
        })?;

        let mut features = Vec::new();
        let mut truncated = false;
        for (row_idx, row) in result.rows.iter().enumerate() {
            let Some(lat) = row.get(lat_idx).and_then(value_as_f64) else {
                continue;
            };
            let Some(lon) = row.get(lon_idx).and_then(value_as_f64) else {
                continue;
            };
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                continue;
            }
            if features.len() >= MAX_MAP_FEATURES {
                truncated = true;
                break;
            }
            let label = label_col
                .and_then(|li| row.get(li))
                .filter(|v| !matches!(v, Value::Null))
                .map(ToString::to_string);
            features.push(MapFeature {
                row_index: row_idx,
                label,
                geometry: MapGeometry::Point(LonLat { lon, lat }),
            });
        }

        build_dataset(
            SpatialSource::LatLngColumns {
                lat_col: result.columns[lat_idx].name.clone(),
                lon_col: result.columns[lon_idx].name.clone(),
            },
            features,
            truncated,
        )
    }

    /// Projects a coordinate into normalized viewport space `[0.0..=1.0, 0.0..=1.0]`
    /// (with `y = 0.0` at north/top and `y = 1.0` at south/bottom).
    pub fn project(&self, pt: LonLat) -> (f32, f32) {
        let lon_span = (self.max_lon - self.min_lon).max(1e-5);
        let x = ((pt.lon - self.min_lon) / lon_span) as f32;

        let y_min = mercator_y(self.min_lat);
        let y_max = mercator_y(self.max_lat);
        let y_span = (y_max - y_min).max(1e-5);
        let y = (1.0 - (mercator_y(pt.lat) - y_min) / y_span) as f32;
        (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
    }

    /// Serializes all features into a standard GeoJSON `FeatureCollection`.
    pub fn to_geojson(&self) -> String {
        let features: Vec<serde_json::Value> = self
            .features
            .iter()
            .map(|f| {
                let geom = match &f.geometry {
                    MapGeometry::Point(p) => serde_json::json!({
                        "type": "Point",
                        "coordinates": [p.lon, p.lat]
                    }),
                    MapGeometry::LineString(pts) => serde_json::json!({
                        "type": "LineString",
                        "coordinates": pts.iter().map(|p| [p.lon, p.lat]).collect::<Vec<_>>()
                    }),
                    MapGeometry::Polygon(ring) => serde_json::json!({
                        "type": "Polygon",
                        "coordinates": [ring.iter().map(|p| [p.lon, p.lat]).collect::<Vec<_>>()]
                    }),
                };
                let mut props = serde_json::Map::new();
                props.insert("row_index".into(), serde_json::json!(f.row_index));
                if let Some(ref lbl) = f.label {
                    props.insert("label".into(), serde_json::json!(lbl));
                }
                serde_json::json!({
                    "type": "Feature",
                    "properties": props,
                    "geometry": geom
                })
            })
            .collect();
        serde_json::to_string_pretty(&serde_json::json!({
            "type": "FeatureCollection",
            "features": features
        }))
        .unwrap_or_else(|_| "{}".into())
    }
}

fn mercator_y(lat_deg: f64) -> f64 {
    let clamped = lat_deg.clamp(-85.05112878, 85.05112878).to_radians();
    (std::f64::consts::FRAC_PI_4 + clamped / 2.0).tan().ln()
}

fn build_dataset(
    source: SpatialSource,
    features: Vec<MapFeature>,
    truncated: bool,
) -> Option<MapDataset> {
    if features.is_empty() {
        return None;
    }
    let mut min_lon = f64::INFINITY;
    let mut max_lon = f64::NEG_INFINITY;
    let mut min_lat = f64::INFINITY;
    let mut max_lat = f64::NEG_INFINITY;

    let mut visit = |p: LonLat| {
        if p.lon.is_finite() && p.lat.is_finite() {
            min_lon = min_lon.min(p.lon);
            max_lon = max_lon.max(p.lon);
            min_lat = min_lat.min(p.lat);
            max_lat = max_lat.max(p.lat);
        }
    };

    for f in &features {
        match &f.geometry {
            MapGeometry::Point(p) => visit(*p),
            MapGeometry::LineString(pts) | MapGeometry::Polygon(pts) => {
                for p in pts {
                    visit(*p);
                }
            }
        }
    }

    if !min_lon.is_finite() {
        return None;
    }
    // Add gentle 8% padding (or 0.05 deg for a single point).
    let lon_pad = ((max_lon - min_lon) * 0.08).max(0.05);
    let lat_pad = ((max_lat - min_lat) * 0.08).max(0.05);
    Some(MapDataset {
        source,
        features,
        min_lon: (min_lon - lon_pad).max(-180.0),
        max_lon: (max_lon + lon_pad).min(180.0),
        min_lat: (min_lat - lat_pad).max(-85.0),
        max_lat: (max_lat + lat_pad).min(85.0),
        truncated,
    })
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Float(f) if f.is_finite() => Some(*f),
        Value::Int(i) => Some(*i as f64),
        Value::Text(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

/// Parses a single cell (`Text` or `Json`) as WKT/EWKT or GeoJSON geometry.
pub fn parse_value_geometries(v: &Value) -> Vec<MapGeometry> {
    match v {
        Value::Json(j) => parse_geojson(j),
        Value::Text(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{')
                && let Ok(j) = serde_json::from_str::<serde_json::Value>(trimmed)
            {
                return parse_geojson(&j);
            }
            parse_wkt(trimmed)
        }
        _ => Vec::new(),
    }
}

fn parse_geojson(v: &serde_json::Value) -> Vec<MapGeometry> {
    let Some(obj) = v.as_object() else {
        return Vec::new();
    };
    let Some(ty) = obj.get("type").and_then(|t| t.as_str()) else {
        return Vec::new();
    };
    match ty {
        "Feature" => obj.get("geometry").map(parse_geojson).unwrap_or_default(),
        "FeatureCollection" => obj
            .get("features")
            .and_then(|f| f.as_array())
            .map(|arr| arr.iter().flat_map(parse_geojson).collect())
            .unwrap_or_default(),
        "Point" => obj
            .get("coordinates")
            .and_then(parse_coord_pair)
            .map(|p| vec![MapGeometry::Point(p)])
            .unwrap_or_default(),
        "MultiPoint" => obj
            .get("coordinates")
            .and_then(|c| c.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(parse_coord_pair)
                    .map(MapGeometry::Point)
                    .collect()
            })
            .unwrap_or_default(),
        "LineString" => obj
            .get("coordinates")
            .and_then(parse_coord_list)
            .filter(|pts| pts.len() >= 2)
            .map(|pts| vec![MapGeometry::LineString(pts)])
            .unwrap_or_default(),
        "Polygon" => obj
            .get("coordinates")
            .and_then(|c| c.as_array())
            .and_then(|rings| rings.first())
            .and_then(parse_coord_list)
            .filter(|pts| pts.len() >= 3)
            .map(|pts| vec![MapGeometry::Polygon(pts)])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn parse_coord_pair(v: &serde_json::Value) -> Option<LonLat> {
    let arr = v.as_array()?;
    let lon = arr.first()?.as_f64()?;
    let lat = arr.get(1)?.as_f64()?;
    ((-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat))
        .then_some(LonLat { lon, lat })
}

fn parse_coord_list(v: &serde_json::Value) -> Option<Vec<LonLat>> {
    let arr = v.as_array()?;
    let pts: Vec<LonLat> = arr.iter().filter_map(parse_coord_pair).collect();
    (!pts.is_empty()).then_some(pts)
}

fn parse_wkt(raw: &str) -> Vec<MapGeometry> {
    // Strip optional EWKT `SRID=4326;` prefix.
    let s = if let Some(rest) = raw
        .strip_prefix("SRID=")
        .or_else(|| raw.strip_prefix("srid="))
        .and_then(|after| after.split_once(';'))
        .map(|(_, body)| body.trim())
    {
        rest
    } else {
        raw.trim()
    };
    let upper = s.to_ascii_uppercase();
    let Some(open) = s.find('(') else {
        return Vec::new();
    };
    let Some(close) = s.rfind(')').filter(|&c| c > open) else {
        return Vec::new();
    };
    let kind = upper[..open].split_whitespace().next().unwrap_or("");
    let inner = s[open + 1..close].trim();

    match kind {
        "POINT" => parse_wkt_point(inner)
            .map(|p| vec![MapGeometry::Point(p)])
            .unwrap_or_default(),
        "MULTIPOINT" => inner
            .split(',')
            .filter_map(|part| parse_wkt_point(part.trim().trim_matches(&['(', ')'][..])))
            .map(MapGeometry::Point)
            .collect(),
        "LINESTRING" => {
            let pts: Vec<LonLat> = inner.split(',').filter_map(parse_wkt_point).collect();
            if pts.len() >= 2 {
                vec![MapGeometry::LineString(pts)]
            } else {
                Vec::new()
            }
        }
        "POLYGON" => {
            let ring_str = inner.trim().trim_start_matches('(');
            let ring_end = ring_str.find(')').unwrap_or(ring_str.len());
            let pts: Vec<LonLat> = ring_str[..ring_end]
                .split(',')
                .filter_map(parse_wkt_point)
                .collect();
            if pts.len() >= 3 {
                vec![MapGeometry::Polygon(pts)]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

fn parse_wkt_point(s: &str) -> Option<LonLat> {
    let mut parts = s.split_whitespace();
    let lon: f64 = parts.next()?.parse().ok()?;
    let lat: f64 = parts.next()?.parse().ok()?;
    ((-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat))
        .then_some(LonLat { lon, lat })
}

#[cfg(test)]
mod tests {
    use manta_core::driver::ColumnInfo;

    use super::*;

    #[test]
    fn detects_wkt_ewkt_geojson_and_lat_lng_pairs() {
        let wkt_res = QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "name".into(),
                    ..Default::default()
                },
                ColumnInfo {
                    name: "geom".into(),
                    ..Default::default()
                },
            ],
            rows: vec![
                vec![
                    Value::Text("Hanoi".into()),
                    Value::Text("SRID=4326;POINT(105.8542 21.0285)".into()),
                ],
                vec![
                    Value::Text("Route".into()),
                    Value::Text("LINESTRING(105.8 21.0, 106.7 10.8)".into()),
                ],
                vec![
                    Value::Text("Zone".into()),
                    Value::Text(r#"{"type":"Polygon","coordinates":[[[105.0,20.0],[106.0,20.0],[106.0,21.0],[105.0,20.0]]]}"#.into()),
                ],
            ],
            ..Default::default()
        };
        let ds = MapDataset::from_result(&wkt_res).unwrap();
        assert_eq!(ds.features.len(), 3);
        let (x, y) = ds.project(LonLat { lon: 105.8542, lat: 21.0285 });
        assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y));
        assert!(ds.to_geojson().contains("FeatureCollection"));

        let latlng_res = QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "city".into(),
                    ..Default::default()
                },
                ColumnInfo {
                    name: "lat".into(),
                    ..Default::default()
                },
                ColumnInfo {
                    name: "lng".into(),
                    ..Default::default()
                },
            ],
            rows: vec![
                vec![Value::Text("SGN".into()), Value::Float(10.8231), Value::Float(106.6297)],
                vec![Value::Text("HAN".into()), Value::Float(21.0285), Value::Float(105.8542)],
            ],
            ..Default::default()
        };
        let ds2 = MapDataset::from_result(&latlng_res).unwrap();
        assert_eq!(
            ds2.source,
            SpatialSource::LatLngColumns {
                lat_col: "lat".into(),
                lon_col: "lng".into()
            }
        );
        assert_eq!(ds2.features.len(), 2);
    }

    #[test]
    fn project_uniform_preserves_square_aspect_in_wide_canvas() {
        let (x0, y0) = project_uniform(600.0, 200.0, 16.0, 0.0, 0.0);
        let (x1, y1) = project_uniform(600.0, 200.0, 16.0, 1.0, 1.0);
        let dx = x1 - x0;
        let dy = y1 - y0;
        assert!((dx - dy).abs() < 1e-3, "dx={dx} dy={dy}");
        assert!(x0 >= 16.0 && x1 <= 584.0);
        assert!(y0 >= 16.0 && y1 <= 184.0);
    }
}
