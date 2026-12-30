import { expect, open, test } from "nsh/test";

test("renders offline tiles, updates camera via controls, and handles marker press", async () => {
  const app = await open("./App.tsx");

  await app.waitFor("text:Camera: lng=-122.4194, lat=37.7749, zoom=1.0");
  expect(app.texts().some((line) => line.includes("GeoJSON geometries: 2"))).toBe(true);

  await app.press("label:Interactive Map");
  await app.waitFor("text:Selected marker: sf (-122.4194, 37.7749)");

  await app.press("Zoom In");
  await app.waitFor("text:Camera: lng=-122.4194, lat=37.7749, zoom=2.0");

  await app.press("Fly to Tokyo");
  await app.waitFor("text:Camera: lng=139.6917, lat=35.6895, zoom=2.0");

  await app.press("label:Interactive Map");
  await app.waitFor("text:Selected marker: tokyo (139.6917, 35.6895)");

  await app.press("Reset San Francisco");
  await app.waitFor("text:Camera: lng=-122.4194, lat=37.7749, zoom=1.0");

  expect(app.texts().some((line) => line.includes("Tile errors: 0"))).toBe(true);
});
