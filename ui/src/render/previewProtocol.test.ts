import { describe, expect, it } from "vitest";
import {
  MSG_PREVIEW,
  MAX_PREVIEW_BYTES,
  PREVIEW_HEADER_LEN,
  parsePreviewMessage,
} from "./previewProtocol";

function message(key: string, width: number, height: number, jpeg: number[]): ArrayBuffer {
  const keyBytes = new TextEncoder().encode(key);
  const out = new ArrayBuffer(PREVIEW_HEADER_LEN + keyBytes.length + jpeg.length);
  const dv = new DataView(out);
  dv.setUint8(0, MSG_PREVIEW);
  dv.setUint16(2, keyBytes.length, true);
  dv.setUint16(4, width, true);
  dv.setUint16(6, height, true);
  dv.setUint32(8, jpeg.length, true);
  new Uint8Array(out, PREVIEW_HEADER_LEN, keyBytes.length).set(keyBytes);
  new Uint8Array(out, PREVIEW_HEADER_LEN + keyBytes.length, jpeg.length).set(jpeg);
  return out;
}

describe("parsePreviewMessage", () => {
  it("reads the key, geometry and JPEG from a valid message", () => {
    const msg = parsePreviewMessage(message("host-id", 360, 225, [0xff, 0xd8, 0xff, 0xd9]));
    expect(msg).not.toBeNull();
    expect(msg!.key).toBe("host-id");
    expect(msg!.width).toBe(360);
    expect(msg!.height).toBe(225);
    expect(Array.from(msg!.jpeg)).toEqual([0xff, 0xd8, 0xff, 0xd9]);
  });

  it("ignores unknown message types", () => {
    const buf = message("k", 4, 4, [1]);
    new DataView(buf).setUint8(0, 1); // framebuffer, not preview
    expect(parsePreviewMessage(buf)).toBeNull();
  });

  it("rejects a truncated or lying payload", () => {
    const buf = message("k", 4, 4, [1, 2, 3]);
    new DataView(buf).setUint32(8, 4, true);
    expect(parsePreviewMessage(buf)).toBeNull();
  });

  it("rejects zero geometry, an empty key and an oversize payload", () => {
    expect(parsePreviewMessage(message("k", 0, 4, [1]))).toBeNull();
    expect(parsePreviewMessage(message("", 4, 4, [1]))).toBeNull();
    const huge = new DataView(new ArrayBuffer(PREVIEW_HEADER_LEN + 1 + 4));
    huge.setUint8(0, MSG_PREVIEW);
    huge.setUint16(2, 1, true);
    huge.setUint16(4, 4, true);
    huge.setUint16(6, 4, true);
    huge.setUint32(8, MAX_PREVIEW_BYTES + 1, true);
    expect(parsePreviewMessage(huge.buffer)).toBeNull();
  });

  it("rejects invalid UTF-8 in the key", () => {
    const buf = message("k", 4, 4, [1]);
    new Uint8Array(buf, PREVIEW_HEADER_LEN, 1).set([0xff]);
    expect(parsePreviewMessage(buf)).toBeNull();
  });
});
