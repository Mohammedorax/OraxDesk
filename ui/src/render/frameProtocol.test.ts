import { describe, expect, it } from "vitest";
import { bindDetachedRgba, MSG_RGBA_HEADER } from "./frameProtocol";

describe("detached RGBA", () => {
  function descriptor(): ArrayBuffer {
    const header = new ArrayBuffer(26);
    const view = new DataView(header);
    view.setUint8(0, MSG_RGBA_HEADER);
    view.setUint16(2, 1, true);
    view.setUint16(4, 12, true);
    view.setUint16(8, 2, true);
    view.setUint16(10, 1, true);
    view.setUint16(12, 12, true);
    view.setUint16(16, 2, true);
    view.setUint16(18, 1, true);
    view.setUint32(22, 8, true);
    return header;
  }

  it("keeps the exact pixel allocation and rectangle coordinates", () => {
    const pixels = new ArrayBuffer(8);
    const frame = bindDetachedRgba(descriptor(), pixels);
    expect(frame?.damageX).toBe(12);
    expect(frame?.rects[0]).toMatchObject({ x: 12, w: 2, h: 1 });
    expect(frame?.rects[0]?.payload.buffer).toBe(pixels);
  });

  it("rejects incomplete payloads and descriptors with the wrong geometry", () => {
    expect(bindDetachedRgba(descriptor(), new ArrayBuffer(7))).toBeNull();
    const header = descriptor();
    new DataView(header).setUint16(16, 3, true);
    expect(bindDetachedRgba(header, new ArrayBuffer(8))).toBeNull();
  });
});
