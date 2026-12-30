# nsh-map Examples

Standalone [Native Shell (NSH)](https://nsh.dev) (`0.12.0`) TSX application demonstrating interactive offline Web Mercator tile rendering, vector overlays, and camera controls with `nsh-map`.

| Example | APIs Demonstrated | Capabilities |
| --- | --- | --- |
| [`interactive-map`](./interactive-map) | `<MapView />`, `MapViewApi` (`flyTo`, `setZoom`), `onRegionChange`, `onMarkerPress`, `onMapPress`, `onTileError`, `Map.validateGeojson`, `Map.lngLatToScreen` | `windows` |

## Integrating `nsh-map` into Your NSH App

Add `nsh-map` to your app's `nsh.json` via the NSH CLI:

```sh
nsh add --path /path/to/libmap-rs/crates/nsh-map
```

Bundled `asset:/` tile templates require no network or filesystem capabilities. For remote HTTP(S) tile servers, declare `capabilities.network.hosts`; for local `file://` tile directories, declare `capabilities.fs.read`:

```json
{
  "capabilities": {
    "windows": true
  },
  "dependencies": {
    "nsh-map": {
      "path": "../.."
    }
  }
}
```

## Running the Example

Launch the interactive example with the NSH CLI (uses bundled offline PNG tiles under `examples/interactive-map/tiles/` with zero external network calls):

```sh
devenv shell -- nsh run crates/nsh-map/examples/interactive-map
```

## Automated Headless Verification

The example application (`App.tsx` and `App.test.tsx`) is verified end-to-end by the integration test suite:

```sh
devenv shell -- cargo test -p nsh-map --test examples_e2e
```
