//! Pure-Rust RFC 7946 GeoJSON parser and style extractor.

use serde_json::Value;

use crate::error::MapError;
use crate::types::{
    LngLat, MAX_POINT_RADIUS_PX, MAX_STROKE_WIDTH_PX, parse_css_color, validate_point_radius,
    validate_stroke_width,
};

/// Styling hints extracted from a GeoJSON `Feature`'s `properties` object.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoJsonStyle {
    /// Stroke RGBA color for lines and polygon outlines.
    pub stroke: [u8; 4],
    /// Stroke width in logical points.
    pub stroke_width: f32,
    /// Fill RGBA color for polygons and points.
    pub fill: [u8; 4],
    /// Marker/point radius in logical points.
    pub point_radius: f32,
}

impl Default for GeoJsonStyle {
    fn default() -> Self {
        Self {
            stroke: [37, 99, 235, 255],
            stroke_width: 2.5,
            fill: [59, 130, 246, 96],
            point_radius: 6.0,
        }
    }
}

/// Parsed GeoJSON geometry primitive.
#[derive(Clone, Debug, PartialEq)]
pub enum GeoJsonGeometry {
    /// Single point.
    Point(LngLat),
    /// Multiple points.
    MultiPoint(Vec<LngLat>),
    /// Polyline sequence of coordinates.
    LineString(Vec<LngLat>),
    /// Collection of polylines.
    MultiLineString(Vec<Vec<LngLat>>),
    /// Polygon with outer ring and optional inner hole rings.
    Polygon(Vec<Vec<LngLat>>),
    /// Collection of polygons.
    MultiPolygon(Vec<Vec<Vec<LngLat>>>),
    /// Nested collection of geometries.
    GeometryCollection(Vec<GeoJsonGeometry>),
}

/// A parsed GeoJSON feature with geometry, style, and optional identifier/title.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoJsonFeature {
    /// Optional feature `id` or `properties.id`.
    pub id: Option<String>,
    /// Optional `properties.title` or `properties.name`.
    pub title: Option<String>,
    /// Geometry payload (`None` if the GeoJSON feature had `"geometry": null`).
    pub geometry: Option<GeoJsonGeometry>,
    /// Resolved rendering style.
    pub style: GeoJsonStyle,
}

/// Collection of parsed GeoJSON features ready for rendering or inspection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GeoJsonDocument {
    /// Ordered features contained in the document.
    pub features: Vec<GeoJsonFeature>,
}

impl GeoJsonDocument {
    /// Parses a GeoJSON JSON string (`FeatureCollection`, `Feature`, or bare Geometry).
    pub fn parse(input: &str) -> Result<Self, MapError> {
        let value: Value = serde_json::from_str(input)
            .map_err(|err| MapError::InvalidGeoJson(format!("invalid JSON: {err}")))?;
        Self::from_value(&value)
    }

    /// Parses a GeoJSON [`serde_json::Value`] (`FeatureCollection`, `Feature`, or bare Geometry).
    pub fn from_value(value: &Value) -> Result<Self, MapError> {
        let obj = value
            .as_object()
            .ok_or_else(|| MapError::InvalidGeoJson("GeoJSON root must be a JSON object".to_owned()))?;
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| MapError::InvalidGeoJson("missing GeoJSON `type` field".to_owned()))?;

        match kind {
            "FeatureCollection" => {
                let raw_features = obj.get("features").and_then(Value::as_array).ok_or_else(|| {
                    MapError::InvalidGeoJson("FeatureCollection must have a `features` array".to_owned())
                })?;
                let mut features = Vec::with_capacity(raw_features.len());
                for item in raw_features {
                    features.push(parse_feature(item)?);
                }
                Ok(Self { features })
            },
            "Feature" => Ok(Self {
                features: vec![parse_feature(value)?],
            }),
            _ => Ok(Self {
                features: vec![GeoJsonFeature {
                    id: None,
                    title: None,
                    geometry: Some(parse_geometry(value)?),
                    style: GeoJsonStyle::default(),
                }],
            }),
        }
    }

    /// Total number of individual geometries across all features.
    pub fn geometry_count(&self) -> usize {
        self.features
            .iter()
            .filter_map(|f| f.geometry.as_ref())
            .map(count_geometry)
            .sum()
    }
}

fn count_geometry(geom: &GeoJsonGeometry) -> usize {
    match geom {
        GeoJsonGeometry::GeometryCollection(items) => items.iter().map(count_geometry).sum(),
        _ => 1,
    }
}

fn parse_feature(value: &Value) -> Result<GeoJsonFeature, MapError> {
    let obj = value
        .as_object()
        .ok_or_else(|| MapError::InvalidGeoJson("GeoJSON Feature must be a JSON object".to_owned()))?;
    let kind = obj.get("type").and_then(Value::as_str);
    if kind != Some("Feature") {
        return Err(MapError::InvalidGeoJson(format!(
            "expected `Feature`, got `{}`",
            kind.unwrap_or("<missing>")
        )));
    }
    let geometry = match obj.get("geometry") {
        None => {
            return Err(MapError::InvalidGeoJson(
                "GeoJSON Feature must have a `geometry` member".to_owned(),
            ));
        },
        Some(Value::Null) => None,
        Some(geom_val) => Some(parse_geometry(geom_val)?),
    };
    let mut style = GeoJsonStyle::default();
    let mut title = None;
    let mut id = obj.get("id").and_then(id_as_string);

    let props_opt = match obj.get("properties") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => {
            return Err(MapError::InvalidGeoJson(
                "GeoJSON Feature `properties` must be a JSON object or null".to_owned(),
            ));
        },
    };
    if let Some(props) = props_opt {
        if id.is_none() {
            id = props.get("id").and_then(id_as_string);
        }
        title = props
            .get("title")
            .or_else(|| props.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(stroke) = props.get("stroke").and_then(Value::as_str) {
            style.stroke = parse_css_color(stroke)?;
        }
        if let Some(width) = props.get("stroke-width").and_then(Value::as_f64) {
            if !width.is_finite() {
                return Err(MapError::InvalidGeoJson(format!(
                    "GeoJSON `stroke-width` must be finite in (0, {MAX_STROKE_WIDTH_PX}], got {width}"
                )));
            }
            style.stroke_width = validate_stroke_width(width as f32).map_err(|_| {
                MapError::InvalidGeoJson(format!(
                    "GeoJSON `stroke-width` must be finite and representable as positive f32 in (0, {MAX_STROKE_WIDTH_PX}], got {width}"
                ))
            })?;
        }
        if let Some(fill) = props
            .get("fill")
            .and_then(Value::as_str)
            .or_else(|| props.get("marker-color").and_then(Value::as_str))
        {
            style.fill = parse_css_color(fill)?;
        }
        if let Some(opacity) = props.get("fill-opacity").and_then(Value::as_f64)
            && opacity.is_finite()
        {
            style.fill[3] = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        if let Some(radius) = props.get("point-radius").and_then(Value::as_f64) {
            if !radius.is_finite() {
                return Err(MapError::InvalidGeoJson(format!(
                    "GeoJSON `point-radius` must be finite in (0, {MAX_POINT_RADIUS_PX}], got {radius}"
                )));
            }
            style.point_radius = validate_point_radius(radius as f32).map_err(|_| {
                MapError::InvalidGeoJson(format!(
                    "GeoJSON `point-radius` must be finite and representable as positive f32 in (0, {MAX_POINT_RADIUS_PX}], got {radius}"
                ))
            })?;
        }
    }

    Ok(GeoJsonFeature {
        id,
        title,
        geometry,
        style,
    })
}

fn id_as_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_geometry(value: &Value) -> Result<GeoJsonGeometry, MapError> {
    let obj = value
        .as_object()
        .ok_or_else(|| MapError::InvalidGeoJson("GeoJSON geometry must be a JSON object".to_owned()))?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| MapError::InvalidGeoJson("GeoJSON geometry missing `type` field".to_owned()))?;

    if kind == "GeometryCollection" {
        let items = obj.get("geometries").and_then(Value::as_array).ok_or_else(|| {
            MapError::InvalidGeoJson("GeometryCollection missing `geometries` array".to_owned())
        })?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(parse_geometry(item)?);
        }
        return Ok(GeoJsonGeometry::GeometryCollection(out));
    }

    let coords = obj
        .get("coordinates")
        .ok_or_else(|| MapError::InvalidGeoJson(format!("geometry `{kind}` missing `coordinates`")))?;

    match kind {
        "Point" => Ok(GeoJsonGeometry::Point(parse_pos(coords)?)),
        "MultiPoint" => Ok(GeoJsonGeometry::MultiPoint(parse_pos_list(coords, 0)?)),
        "LineString" => Ok(GeoJsonGeometry::LineString(parse_pos_list(coords, 2)?)),
        "MultiLineString" => {
            let lines = coords.as_array().ok_or_else(|| {
                MapError::InvalidGeoJson("MultiLineString coordinates must be an array".to_owned())
            })?;
            let mut out = Vec::with_capacity(lines.len());
            for line in lines {
                out.push(parse_pos_list(line, 2)?);
            }
            Ok(GeoJsonGeometry::MultiLineString(out))
        },
        "Polygon" => Ok(GeoJsonGeometry::Polygon(parse_polygon_rings(coords)?)),
        "MultiPolygon" => {
            let polys = coords.as_array().ok_or_else(|| {
                MapError::InvalidGeoJson("MultiPolygon coordinates must be an array".to_owned())
            })?;
            let mut out = Vec::with_capacity(polys.len());
            for poly in polys {
                out.push(parse_polygon_rings(poly)?);
            }
            Ok(GeoJsonGeometry::MultiPolygon(out))
        },
        other => Err(MapError::InvalidGeoJson(format!("unsupported GeoJSON geometry type `{other}`"))),
    }
}

fn parse_pos_raw(value: &Value) -> Result<(LngLat, Vec<f64>), MapError> {
    let arr = value
        .as_array()
        .ok_or_else(|| MapError::InvalidGeoJson("GeoJSON position must be a coordinate array".to_owned()))?;
    if arr.len() < 2 {
        return Err(MapError::InvalidGeoJson(
            "GeoJSON position must contain at least [lng, lat]".to_owned(),
        ));
    }
    let mut coords = Vec::with_capacity(arr.len());
    for (idx, elem) in arr.iter().enumerate() {
        let coord = elem.as_f64().filter(|v| v.is_finite()).ok_or_else(|| match idx {
            0 => MapError::InvalidGeoJson("invalid GeoJSON longitude".to_owned()),
            1 => MapError::InvalidGeoJson("invalid GeoJSON latitude".to_owned()),
            _ => MapError::InvalidGeoJson(format!("invalid GeoJSON coordinate at index {idx}")),
        })?;
        coords.push(coord);
    }
    Ok((LngLat::new(coords[0], coords[1]), coords))
}

fn parse_pos(value: &Value) -> Result<LngLat, MapError> {
    Ok(parse_pos_raw(value)?.0)
}

fn parse_pos_list(value: &Value, min_len: usize) -> Result<Vec<LngLat>, MapError> {
    let arr = value
        .as_array()
        .ok_or_else(|| MapError::InvalidGeoJson("expected coordinate array".to_owned()))?;
    if arr.len() < min_len {
        return Err(MapError::InvalidGeoJson(format!(
            "expected at least {min_len} positions, got {}",
            arr.len()
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(parse_pos(item)?);
    }
    Ok(out)
}

fn parse_polygon_rings(value: &Value) -> Result<Vec<Vec<LngLat>>, MapError> {
    let rings = value
        .as_array()
        .ok_or_else(|| MapError::InvalidGeoJson("Polygon coordinates must be an array".to_owned()))?;
    if rings.is_empty() {
        return Err(MapError::InvalidGeoJson(
            "Polygon must have at least an exterior ring".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(rings.len());
    for ring in rings {
        let arr = ring
            .as_array()
            .ok_or_else(|| MapError::InvalidGeoJson("expected coordinate array".to_owned()))?;
        if arr.len() < 4 {
            return Err(MapError::InvalidGeoJson(format!(
                "expected at least 4 positions, got {}",
                arr.len()
            )));
        }
        let mut positions = Vec::with_capacity(arr.len());
        let mut first_raw: Option<Vec<f64>> = None;
        let mut last_raw: Option<Vec<f64>> = None;
        for item in arr {
            let (pos, raw) = parse_pos_raw(item)?;
            if first_raw.is_none() {
                first_raw = Some(raw.clone());
            }
            last_raw = Some(raw);
            positions.push(pos);
        }
        if first_raw != last_raw {
            return Err(MapError::InvalidGeoJson(
                "Polygon linear ring must be closed (first and last positions must match)".to_owned(),
            ));
        }
        out.push(positions);
    }
    Ok(out)
}
