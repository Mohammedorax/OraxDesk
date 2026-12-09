import { describe, expect, it } from "vitest";
import { bindDetachedRgba, parseFrameMessage, MSG_FRAMEBUFFER, MSG_RGBA_HEADER } from "./frameProtocol";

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

  it("reads capture time from packed and detached frames without touching pixels", () => {
    const packed = new Uint8Array(42);
    packed.set(new Uint8Array(descriptor()));
    packed[0] = MSG_FRAMEBUFFER;
    packed[1] = 1;
    new DataView(packed.buffer).setBigUint64(34, 1234567890123n, true);
    expect(parseFrameMessage(packed.buffer)?.rects[0]?.capturedMs).toBe(1234567890123);
    const detached = new Uint8Array(34);
    detached.set(new Uint8Array(descriptor()));
    detached[1] = 1;
    new DataView(detached.buffer).setBigUint64(26, 1234567890123n, true);
    expect(bindDetachedRgba(detached.buffer, new ArrayBuffer(8))?.rects[0]?.capturedMs).toBe(1234567890123);
  });

  it("reads a presentation token alongside the capture timestamp", () => {
    const header=new Uint8Array(38);
    header.set(new Uint8Array(descriptor()));
    header[1]=3;
    const view=new DataView(header.buffer);
    view.setBigUint64(26,1234567890123n,true);
    view.setUint32(34,42,true);
    const rect=bindDetachedRgba(header.buffer,new ArrayBuffer(8))?.rects[0];
    expect(rect?.capturedMs).toBe(1234567890123);
    expect(rect?.presentationToken).toBe(42);
    const packed=new Uint8Array(46);
    packed.set(header.subarray(0,26));
    packed[0]=MSG_FRAMEBUFFER;
    packed.set(header.subarray(26),34);
    expect(parseFrameMessage(packed.buffer)?.rects[0]?.presentationToken).toBe(42);
  });

  it("acknowledges frames when protocol tracing is disabled", () => {
    const detached=new Uint8Array(30);
    detached.set(new Uint8Array(descriptor()));
    detached[1]=2;
    new DataView(detached.buffer).setUint32(26,0xf1234567,true);
    const rect=bindDetachedRgba(detached.buffer,new ArrayBuffer(8))?.rects[0];
    expect(rect?.capturedMs).toBeUndefined();
    expect(rect?.presentationToken).toBe(0xf1234567);
    const packed=new Uint8Array(38);
    packed.set(detached.subarray(0,26));
    packed[0]=MSG_FRAMEBUFFER;
    packed.set(detached.subarray(26),34);
    expect(parseFrameMessage(packed.buffer)?.rects[0]?.presentationToken).toBe(0xf1234567);
  });

  it("rejects incomplete payloads and descriptors with the wrong geometry", () => {
    expect(bindDetachedRgba(descriptor(), new ArrayBuffer(7))).toBeNull();
    const header = descriptor();
    new DataView(header).setUint16(16, 3, true);
    expect(bindDetachedRgba(header, new ArrayBuffer(8))).toBeNull();
  });
});
