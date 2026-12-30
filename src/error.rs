//! Typed errors for `libmap-rs` (with optional NSH `JsError` mapping under the `nsh` feature).

use std::fmt;

/// Errors returned by map projection, GeoJSON parsing, tile fetching, and compositing.
#[derive(Debug)]
#[non_exhaustive]
pub enum MapError {
    /// Capability or connection policy denied access to a tile URL or local file.
    AccessDenied {
        /// Capability domain (`"network"` or `"fs"`).
        permission: &'static str,
        /// Target URL or path that was denied.
        resource: String,
        /// Human-readable reason.
        message: String,
    },
    /// Invalid coordinate, zoom level, viewport dimension, or URL template.
    InvalidInput(String),
    /// Invalid or malformed GeoJSON document.
    InvalidGeoJson(String),
    /// Tile or local resource was not found.
    NotFound(String),
    /// Failed to fetch or decode a map tile.
    TileFetch {
        /// Tile URL that failed.
        url: String,
        /// Failure diagnostic.
        message: String,
    },
    /// Underlying filesystem or network I/O failure.
    Io(std::io::Error),
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied { message, .. } => f.write_str(message),
            Self::InvalidInput(msg) | Self::InvalidGeoJson(msg) | Self::NotFound(msg) => f.write_str(msg),
            Self::TileFetch { url, message } => {
                write!(f, "tile request failed for {url}: {message}")
            },
            Self::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for MapError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MapError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

#[cfg(feature = "nsh")]
impl From<MapError> for nsh_core::element::JsError {
    fn from(err: MapError) -> Self {
        use nsh_core::element::{JsError, codes};

        match err {
            MapError::AccessDenied {
                permission,
                resource,
                message,
            } => JsError::access_denied(message, permission, resource),
            MapError::InvalidInput(msg) | MapError::InvalidGeoJson(msg) => {
                JsError::Type(msg).with_code("EINVAL")
            },
            MapError::NotFound(msg) => JsError::Error(msg).with_code("ENOENT"),
            MapError::TileFetch { url, message } => {
                JsError::Error(format!("tile fetch failed ({url}): {message}"))
                    .with_code("ERR_NSH_MAP_TILE")
                    .with("url", url)
            },
            MapError::Io(io_err) => {
                let code = match io_err.kind() {
                    std::io::ErrorKind::NotFound => Some("ENOENT"),
                    std::io::ErrorKind::PermissionDenied => Some(codes::ACCESS_DENIED),
                    std::io::ErrorKind::TimedOut => Some(codes::TIMED_OUT),
                    std::io::ErrorKind::InvalidInput => Some("EINVAL"),
                    _ => None,
                };
                let js = JsError::Error(io_err.to_string());
                match code {
                    Some(c) => js.with_code(c),
                    None => js,
                }
            },
        }
    }
}
