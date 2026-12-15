import { afterEach, expect, it, vi } from "vitest";
import { WebGLRenderer } from "./WebGLRenderer";
import { RectFormat } from "./frameProtocol";

afterEach(() => vi.unstubAllGlobals());

// Drive the real presentation scheduler with deterministic animation ticks.
function harness() {
  const waiting = new Map<number, FrameRequestCallback>();
  let next = 0;
  let callbacks = 0;
  vi.stubGlobal("requestAnimationFrame", (f: FrameRequestCallback) => {
    waiting.set(next, f);
    return next++;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => waiting.delete(id));
  const draw = vi.fn();
  const renderer = Object.assign(Object.create(WebGLRenderer.prototype) as WebGLRenderer,
    { draw, running: false, disposed: false, dirty: false, rafId: null } as object);
  function tick() {
    const current = [...waiting.values()];
    waiting.clear();
    callbacks += current.length;
    current.forEach(f => f(performance.now()));
  }
  return { renderer, draw, tick, count: () => callbacks, waiting };
}

it("coalesces a burst and sleeps for an idle minute at 60 Hz", () => {
  const { renderer, draw, tick, count } = harness();
  renderer.start();
  for (let i = 0; i < 500; i++) renderer.markDirty();
  tick();
  const first = count();
  for (let i = 0; i < 3600; i++) tick();
  console.log("idle presentation callbacks over 3600 synthetic ticks:", count() - first);
  expect(draw).toHaveBeenCalledTimes(1);
  expect(count() - first).toBe(0);
});

it("does not paint when stopped and presents the newest state on resume", () => {
  const { renderer, draw, tick } = harness();
  renderer.start();
  renderer.markDirty();
  renderer.stop();
  renderer.markDirty();
  tick();
  expect(draw).not.toHaveBeenCalled();
  renderer.start();
  tick();
  expect(draw).toHaveBeenCalledTimes(1);
});

it("reports the first actual picture once, after drawing rather than uploading", () => {
  const { renderer, tick } = harness();
  const submitted = vi.fn();
  const first = vi.fn();
  const noop = () => {};
  const state = {
    fbWidth: 1, fbHeight: 1, canvas: { width: 1, height: 1 }, pending: [],
    gl: {
      viewport: noop, clear: noop, useProgram: noop, activeTexture: noop,
      bindTexture: noop, uniform1f: noop, uniform4f: noop, texSubImage2D: noop,
      drawArrays: submitted, isContextLost: () => false,
    },
    contentTransform: () => ({ x: 0, y: 0, scaleX: 1, scaleY: 1 }),
    viewRect: () => ({ x: 0, y: 0, w: 1, h: 1 }),
    onFirstPictureDrawn: first,
  };
  Object.assign(renderer, state);
  Reflect.deleteProperty(renderer, "draw"); // exercise the actual renderer
  renderer.start();
  renderer.markDirty();
  tick();
  expect(first).not.toHaveBeenCalled();
  submitted.mockClear();
  renderer.applyFrame({
    damageX: 0, damageY: 0, damageW: 1, damageH: 1,
    rects: [{ x: 0, y: 0, w: 1, h: 1, format: RectFormat.Rgba,
      payload: new Uint8Array(4), srcX: 0, srcY: 0 }],
  });
  expect(first).toHaveBeenCalledTimes(1);
  tick();
  expect(submitted).toHaveBeenCalledTimes(1);
  renderer.markDirty();
  tick();
  expect(first).toHaveBeenCalledTimes(1);
  expect(submitted).toHaveBeenCalledBefore(first);
});
