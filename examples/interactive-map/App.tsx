import { mount, Scroll, signal, Text, View } from "nsh";
import { Window } from "nsh/desktop";
import { Map, MapView, type LngLat, type MapCamera, type MapMarker, type MapPolyline } from "nsh-map";

const TILE_URL_TEMPLATE = "asset:/tiles/{z}/{x}/{y}.png";
const MAP_WIDTH = 512;
const MAP_HEIGHT = 320;

const SAN_FRANCISCO: LngLat = { lng: -122.4194, lat: 37.7749 };
const HONOLULU: LngLat = { lng: -157.8583, lat: 21.3069 };
const TOKYO: LngLat = { lng: 139.6917, lat: 35.6895 };

const MARKERS: MapMarker[] = [
  {
    id: "sf",
    position: SAN_FRANCISCO,
    title: "San Francisco",
    color: "#ef4444",
  },
  {
    id: "tokyo",
    position: TOKYO,
    title: "Tokyo",
    color: "#2563eb",
  },
];

const POLYLINES: MapPolyline[] = [
  {
    id: "trans-pacific",
    points: [SAN_FRANCISCO, HONOLULU, TOKYO],
    color: "#0284c7",
    width: 3,
  },
];

const GEOJSON_OVERLAY = JSON.stringify({
  type: "FeatureCollection",
  features: [
    {
      type: "Feature",
      id: "pacific-zone",
      properties: {
        stroke: "#0f766e",
        "stroke-width": 2,
        fill: "#14b8a6",
        "fill-opacity": 0.25,
      },
      geometry: {
        type: "Polygon",
        coordinates: [
          [
            [-165, 15],
            [-115, 15],
            [-115, 42],
            [-165, 42],
            [-165, 15],
          ],
        ],
      },
    },
    {
      type: "Feature",
      id: "honolulu-waypoint",
      properties: {
        fill: "#f59e0b",
        "point-radius": 5,
      },
      geometry: {
        type: "Point",
        coordinates: [HONOLULU.lng, HONOLULU.lat],
      },
    },
  ],
});

interface MapRefHandle {
  flyTo(camera: MapCamera): void;
  setZoom(zoom: number): void;
}

function ActionButton(props: { label: string; primary?: boolean; onPress: () => void }) {
  const baseClass = props.primary
    ? "rounded-md bg-primary px-4 py-2 active:bg-primary/90"
    : "rounded-md border border-border bg-secondary px-4 py-2";
  const textClass = props.primary ? "text-primary-foreground" : "text-secondary-foreground";
  return (
    <View role="button" onPress={props.onPress} class={baseClass}>
      <Text class={textClass}>{props.label}</Text>
    </View>
  );
}

function App() {
  const geojsonCount = Map.validateGeojson(GEOJSON_OVERLAY);
  const camera = signal<MapCamera>({ center: SAN_FRANCISCO, zoom: 1 });
  const selectedMarker = signal("None");
  const lastMapPress = signal("None");
  const tileErrors = signal(0);
  const lastTileError = signal("");

  let mapRef: MapRefHandle | null = null;

  const zoomIn = () => {
    const nextZoom = Math.min(2, Math.round((camera().zoom + 1) * 10) / 10);
    mapRef?.setZoom(nextZoom);
  };

  const flyToTokyo = () => {
    mapRef?.flyTo({ center: TOKYO, zoom: 2 });
  };

  const resetSanFrancisco = () => {
    mapRef?.flyTo({ center: SAN_FRANCISCO, zoom: 1 });
  };

  const sfProjection = () => {
    const pt = Map.lngLatToScreen(SAN_FRANCISCO, camera(), MAP_WIDTH, MAP_HEIGHT);
    return `SF screen: (${Math.round(pt.x)}, ${Math.round(pt.y)})`;
  };

  return (
    <Scroll class="flex-1 bg-background">
      <View class="p-6 gap-4">
        <Text class="text-2xl font-semibold text-foreground">Interactive Offline Map Viewer</Text>
        <Text class="text-sm text-muted-foreground">
          {`Tile source: ${TILE_URL_TEMPLATE} · GeoJSON geometries: ${geojsonCount}`}
        </Text>

        <View class="flex-row gap-3">
          <ActionButton label="Zoom In" primary onPress={zoomIn} />
          <ActionButton label="Fly to Tokyo" onPress={flyToTokyo} />
          <ActionButton label="Reset San Francisco" onPress={resetSanFrancisco} />
        </View>

        <View
          class="overflow-hidden rounded-md border border-border"
          style={{ width: MAP_WIDTH, height: MAP_HEIGHT }}
        >
          <MapView
            ref={(api) => {
              mapRef = api as unknown as MapRefHandle;
            }}
            center={SAN_FRANCISCO}
            zoom={1}
            tileUrlTemplate={TILE_URL_TEMPLATE}
            markers={MARKERS}
            polylines={POLYLINES}
            geojson={GEOJSON_OVERLAY}
            interactive={true}
            mode="raster"
            renderWidth={MAP_WIDTH}
            renderHeight={MAP_HEIGHT}
            onRegionChange={(event) => {
              camera.set(event.camera);
            }}
            onMarkerPress={(event) => {
              selectedMarker.set(`${event.id} (${event.position.lng.toFixed(4)}, ${event.position.lat.toFixed(4)})`);
            }}
            onMapPress={(event) => {
              lastMapPress.set(`${event.position.lng.toFixed(2)}, ${event.position.lat.toFixed(2)}`);
            }}
            onTileError={(event) => {
              tileErrors.set(tileErrors() + 1);
              lastTileError.set(`${event.url}: ${event.message}`);
            }}
          />
        </View>

        <View class="gap-1 rounded-md border border-border bg-card p-4">
          <Text class="text-sm font-medium text-foreground">
            {`Camera: lng=${camera().center.lng.toFixed(4)}, lat=${camera().center.lat.toFixed(4)}, zoom=${camera().zoom.toFixed(1)}`}
          </Text>
          <Text class="text-sm text-foreground">{`Selected marker: ${selectedMarker()}`}</Text>
          <Text class="text-xs text-muted-foreground">
            {`${sfProjection()} · Last map press: ${lastMapPress()}`}
          </Text>
          <Text class="text-xs text-muted-foreground">
            {lastTileError() ? `Tile errors: ${tileErrors()} (${lastTileError()})` : `Tile errors: ${tileErrors()}`}
          </Text>
        </View>
      </View>
    </Scroll>
  );
}

mount(() => (
  <Window id="main" title="nsh-map Interactive Example" width={640} height={600}>
    {App}
  </Window>
));
