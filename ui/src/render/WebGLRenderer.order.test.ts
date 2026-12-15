import { expect, it } from "vitest";
import { WebGLRenderer } from "./WebGLRenderer";
import { RectFormat, type FrameMessage } from "./frameProtocol";

function packet(format: RectFormat, x: number): FrameMessage {
  return {
    damageX: x, damageY: 0, damageW: 1, damageH: 1,
    rects: [{ x, y: 0, w: 1, h: 1, format, payload: new Uint8Array(4), srcX: 0, srcY: 0 }],
  };
}

it("keeps raw uploads behind a pending video decode and its dependent copy", async () => {
  const calls: string[] = [];
  let release!: () => void;
  const gate = new Promise<void>((ok) => { release = ok; });
  const renderer = Object.assign(Object.create(WebGLRenderer.prototype) as WebGLRenderer, {
    pending: [], batch: [], pendingBytes: 0, droppedRects: 0, droppedUpdates: 0,
    draining: false, generation: 1, disposed: false,
    gl: {
      bindTexture() {},
      texSubImage2D(_target: number, _level: number, x: number) { calls.push("rgba" + x); },
    },
    markDirty() {},
    copyRect() { calls.push("copy"); },
    async decodeH264() { await gate; calls.push("video"); },
  } as object);
  renderer.applyFrame(packet(RectFormat.Rgba, 0));
  expect(calls).toEqual(["rgba0"]);
  renderer.applyFrame(packet(RectFormat.H264, 1));
  renderer.applyFrame(packet(RectFormat.CopyRect, 2));
  renderer.applyFrame(packet(RectFormat.Rgba, 3));
  expect(calls).toEqual(["rgba0"]);
  release();
  for (let i = 0; i < 12; i++) await Promise.resolve();
  expect(calls).toEqual(["rgba0", "video", "copy", "rgba3"]);
  expect(renderer.getQueueStats().bytes).toBe(0);
});

it("never accepts a Boundary prediction without video state or after a geometry mismatch", async () => {
  const renderer = Object.assign(Object.create(WebGLRenderer.prototype) as WebGLRenderer, {
    fbWidth: 1, fbHeight: 1, disposed: false,
  } as object);
  const [rect] = packet(RectFormat.H264, 0).rects;
  expect(await renderer.applyBoundaryVideo(rect)).toBe(false);
  expect(await renderer.applyBoundaryVideo({ ...rect, w: 2, h264Key: true })).toBe(false);
  expect(await renderer.applyBoundaryVideo({ ...rect, x: 1, h264Key: true })).toBe(false);
});

it("requires a complete software base after video and retires the decoder", async () => {
  const calls: string[] = [];
  const renderer = Object.assign(Object.create(WebGLRenderer.prototype) as WebGLRenderer, {
    pending: [], draining: false, disposed: false, fbWidth: 2, fbHeight: 1,
    video: { close() { calls.push("close"); } },
    needFullImage(action: string) { calls.push(action); },
    gl: { bindTexture() {}, texSubImage2D() { calls.push("upload"); } },
    markDirty() {},
  } as object);
  renderer.applyFrame(packet(RectFormat.Rgba, 0));
  const image = packet(RectFormat.Rgba, 0);
  image.rects[0].w = 2;
  renderer.applyFrame(image); // truncated payload
  expect(calls).toEqual(["close", "full-image", "full-image"]);
  image.rects[0].payload = new Uint8Array(8);
  renderer.applyFrame(image);
  renderer.applyFrame(packet(RectFormat.Rgba, 1));
  expect(calls.slice(3)).toEqual(["upload", "upload"]);
  expect(await renderer.applyBoundaryVideo({ ...image.rects[0], format: RectFormat.H264 })).toBe(false);
});
