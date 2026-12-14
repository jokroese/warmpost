import init, { render_post } from "./generated/warmpost_renderer.js";

const ready = init();

self.onmessage = async (
  event: MessageEvent<{
    requestId?: number;
    text: string;
    name: string;
    image: string | null;
  }>,
) => {
  const { requestId, text, name, image } = event.data;
  try {
    await ready;
    const raster = render_post(text, name, image);
    const height = raster.height;
    const packed = raster.packed();
    const png = raster.preview_png();
    raster.free();
    self.postMessage(
      { requestId, height, packed, png },
      { transfer: [packed.buffer, png.buffer] },
    );
  } catch (failure) {
    self.postMessage({ requestId, error: String(failure) });
  }
};
