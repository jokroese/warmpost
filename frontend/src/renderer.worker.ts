import init, { render_post } from "./generated/warmpost_renderer.js";

const ready = init();

self.onmessage = async (
  event: MessageEvent<{ text: string; name: string; image: string | null }>,
) => {
  try {
    await ready;
    const raster = render_post(
      event.data.text,
      event.data.name,
      event.data.image,
    );
    const height = raster.height;
    const packed = raster.packed();
    const png = raster.preview_png();
    raster.free();
    self.postMessage(
      { height, packed, png },
      { transfer: [packed.buffer, png.buffer] },
    );
  } catch (failure) {
    self.postMessage({ error: String(failure) });
  }
};
