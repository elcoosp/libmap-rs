# libmap-rs

Pure-Rust Web Mercator projection, slippy-map tile cache and fetcher, RFC 7946 GeoJSON parser, and straight-RGBA8 software map compositor, shipped with its Native Shell (`nsh` `0.12.0`) module wrapper (`nsh-map`) and platform `NativeView` adapters.

Repository: <https://github.com/honsunrise/libmap-rs>

## Workspace Layout

- Root crate (`libmap-rs`): Pure-Rust map engine (`#![forbid(unsafe_code)]`) with zero `nsh-core` dependency by default (`default = []`) and optional `nsh` feature for `nsh-core` `JsObject` / `PropEnum` derives. Owns Web Mercator projection (`projection`), RFC 7946 GeoJSON parser (`geojson`), software RGBA8 compositor (`compositor`), tile URL expansion, LRU cache, bounded file/asset readers, PNG decoding, and HTTP tile fetching (`tiles`), CSS Color Level 4 parsing, and shared map data types (`types`, `error`).
- `crates/nsh-map` (`nsh-map`): Native Shell module (`#![forbid(unsafe_code)]`) re-exporting all public types, errors, and functions from `libmap-rs`, adding NSH capability-enforced tile authorization (`authorize_tile_url`, `fetch_tile_bytes_and_decode`), the `Map` module, the `<MapView />` and `native_map_view()` components, and the HTML/JS `bridge` protocol.
- `crates/nsh-map/examples/interactive-map`: Standalone offline TSX `<MapView />` example application verified headless via `nsh-testing`.
- Isolated platform adapter workspaces (`crates/linux`, `crates/apple`, `crates/windows`, `crates/gpui`): Host `NativeView` (`nsh-map.mapview`) bindings backed by WebKitGTK 6.0, `WKWebView`, WebView2, and GPUI + `lb-wry`.

## Features

- **Pure-Rust Web Mercator Engine**: `lng_lat_to_screen`, `screen_to_lng_lat`, `lng_lat_to_tile`, `visible_tiles`, polar latitude clamping (`±85.05112878°`), and antimeridian wrapping.
- **GeoJSON & Vector Overlays**: RFC 7946 `Point`, `MultiPoint`, `LineString`, `MultiLineString`, `Polygon`, `MultiPolygon`, `GeometryCollection`, `Feature`, and `FeatureCollection` parser and straight-RGBA8 raster compositor alongside `MapMarker` and `MapPolyline`.
- **Bounded Tile Fetcher & LRU Cache**: Pure-Rust `TileCache` with 128 MiB default byte budget, 8 MiB payload limit (`MAX_TILE_BYTES`), 1024×1024 PNG pre-decode limits, bounded regular-file/contained-asset reads, and policy-hooked HTTP(S) fetching (`fetch_http_tile`, `fetch_http_tile_with_policy`). In `nsh-map`, enforces `Access::http_url`, `RefuseConnections`, and `System::readable_file` across `http://`, `https://`, `file://`, and `asset:/` tile templates.
- **Dual Rendering Modes (`nsh-map`)**:
  - `raster` (default): Composites tiles, GeoJSON, polylines, and markers into straight RGBA8 via `ImageSrc::rgba` with pan, wheel zoom, and marker hit-testing.
  - `native`: Emits the `nsh-map.mapview` `NativeView` protocol backed by `[workspace]`-isolated adapters under `crates/linux`, `crates/apple`, `crates/windows`, and `crates/gpui`.

## Required NSH Capabilities

Declare tile host origins in `nsh.json`:

```json
{
  "capabilities": {
    "network": {
      "hosts": ["tile.openstreetmap.org"]
    }
  }
}
```

For `file://` tile templates, declare `capabilities.fs.read`.

## Usage

### Pure Rust (`libmap-rs`)

```rust
use libmap_rs::{
    DEFAULT_BACKGROUND_RGBA, DEFAULT_GRID_RGBA, LngLat, MapCamera, MapMarker, ViewportSize,
    composite_map_rgba,
};

let viewport = ViewportSize::new(512, 384)?;
let camera = MapCamera {
    center: LngLat::new(-122.4194, 37.7749),
    zoom: 12.0,
    bearing: None,
    pitch: None,
};
let markers = vec![MapMarker {
    id: "sf".to_owned(),
    position: LngLat::new(-122.4194, 37.7749),
    title: Some("San Francisco".to_owned()),
    color: Some("#ef4444".to_owned()),
}];
let rgba = composite_map_rgba(
    viewport,
    camera,
    &[],
    None,
    &[],
    &markers,
    DEFAULT_BACKGROUND_RGBA,
    DEFAULT_GRID_RGBA,
)?;
```

### Native Shell Rust Component (`nsh-map`)

```rust
use nsh_core::prelude::*;
use nsh_map::{LngLat, MapMarker, map_view};

fn example() -> impl IntoElement {
    map_view()
        .center(LngLat::new(-122.4194, 37.7749))
        .zoom(12.0)
        .tile_url_template(Some("https://tile.openstreetmap.org/{z}/{x}/{y}.png".to_owned()))
        .markers(vec![MapMarker {
            id: "sf".to_owned(),
            position: LngLat::new(-122.4194, 37.7749),
            title: Some("San Francisco".to_owned()),
            color: Some("#ef4444".to_owned()),
        }])
}
```

### Native Shell TSX (`nsh-map`)

```tsx
import { MapView } from "nsh-map";

export function App() {
  return (
    <MapView
      center={{ lng: -122.4194, lat: 37.7749 }}
      zoom={12}
      tileUrlTemplate="https://tile.openstreetmap.org/{z}/{x}/{y}.png"
      onRegionChange={(e) => console.log(e.camera)}
      onMarkerPress={(e) => console.log(e.id)}
    />
  );
}
```

## Examples

A standalone Native Shell (`0.12.0`) TSX example application lives under [`crates/nsh-map/examples/`](crates/nsh-map/examples/README.md):

- [`crates/nsh-map/examples/interactive-map`](crates/nsh-map/examples/interactive-map): Offline `<MapView />` viewer with bundled local PNG tiles, San Francisco and Tokyo markers, a trans-Pacific polyline, a GeoJSON overlay, and interactive camera controls (`Zoom In`, `Fly to Tokyo`, `Reset San Francisco`).

## Platform Support

| Target | Mode | Backing |
|---|---|---|
| Native & `wasm32-unknown-unknown` | `raster` (default) | Pure-Rust Mercator + GeoJSON + RGBA8 compositor (`libmap-rs` / `ImageSrc::rgba`); synchronous HTTP/file fetching is native-only |
| Linux (`crates/linux`) | `native` | GTK 4 + WebKitGTK 6.0 (`nsh-map.mapview`) |
| macOS / iOS (`crates/apple`) | `native` | AppKit / UIKit + `WKWebView` (`nsh-map.mapview`) |
| Windows (`crates/windows`) | `native` | Win32 + WebView2 (`nsh-map.mapview`) |
| GPUI (`crates/gpui`) | `native` | GPUI Fast + `lb-wry` (`nsh-map.mapview`) |

## Host Configuration & Limits

- **Placeholder path anchors (`${pluginDir}`, relative roots) & asset bases**: In NSH `0.12.0`, `Bundle::with_system_paths` and `EngineConfig.assets` are not exposed to component `Ambient` context (`nsh_core::element`). Hosts that authorize `file://` tile paths via `${pluginDir}` or relative roots for `<MapView>` / `native_map_view()` should pass `TrustedPaths` via `EngineConfig::context.with(paths)` (and optional `RefuseConnections` via `EngineConfig::context.with(refuse)`). Similarly, hosts that want `asset:/` tiles inside `<MapView>` / `native_map_view()` to enforce canonical directory containment (or route `AssetBase::Http` fetches and HTTP redirects through the app's `Access` network capabilities rather than `nsh-core 0.12.0`'s opaque `AssetReader`) should inject `AssetBase` via `EngineConfig::context.with(asset_base)`.
- **File opening, payload, cache & decoding bounds**: Local `file://` reads and contained directory-backed `asset:/` reads open paths with `O_NONBLOCK | O_NOFOLLOW` (Unix) or `FILE_FLAG_OPEN_REPARSE_POINT` (Windows), verify the opened handle is a regular file (and for contained assets re-verify root containment and Unix `(dev, ino)` identity before reading), and enforce an 8 MiB streaming read cap (`MAX_TILE_BYTES`) plus 1024×1024 pre-decode `image::Limits`. Note that `nsh-core 0.12.0`'s `System::readable_file()` returns a `PathBuf` rather than a directory descriptor, so ancestor-directory rename races above the leaf path remain an upstream `nsh-core 0.12.0` boundary. Component HTTP tile fetches enforce a 15 s end-to-end timeout per tile via `nsh_core::element::timer`; for transfers handled by `nsh-core 0.12.0`'s `element::fetch`, `nsh-core` buffers the full response body before delivering `HttpResponse`, and `nsh-map` enforces `MAX_TILE_BYTES` immediately upon receipt before decoding. In-memory tile caches enforce a 128 MiB hard byte budget (`DEFAULT_TILE_CACHE_MAX_BYTES`) across decoded RGBA pixels, retained encoded PNG bytes, and cached Native data URLs.
- **GPUI native surface clipping**: `crates/gpui` intersects the native WebView placement rectangle with GPUI's effective `ContentMask` from `window.content_mask()` and hides the child surface whenever the visible intersection is empty.

## Development

This repository uses [devenv](https://devenv.sh/) (native 2.x workflow) with:

- Pinned Rust toolchain in `rust-toolchain.toml` (`1.99.1`, MSRV `1.97`) via `oxalica/rust-overlay`
- Nightly `rustfmt` (`RUSTFMT`), `taplo`, and `nodejs` (for Native bridge JS verification tests)
- Native Shell CLI (`nsh 0.12.0`) via [`honsunrise/nsh-nix`](https://github.com/honsunrise/nsh-nix)

Enter the shell or run project commands directly (works identically in CI without direnv):

```sh
# Enter interactive development shell
devenv shell

# Verify tools provided by the environment
devenv shell -- nsh --version

# Format TOML and Rust sources
devenv shell -- taplo format
devenv shell -- cargo fmt --all

# Run the full check suite (taplo, rustfmt, clippy, tests, and docs)
devenv shell rust-check
```

## License

Apache-2.0
