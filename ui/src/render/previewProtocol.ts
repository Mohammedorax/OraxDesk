/**
 * Binary framing for the live-preview Channel (little-endian throughout).
 * Byte-exact contract: src-tauri/FRAME_FORMAT.md, encoder src-tauri/src/framing.rs.
 *
 * msg_type = 4:
 *   u8 msg_type(=4) | u8 reserved | u16 key_len | u16 width | u16 height
 *   | u32 payload_len | key bytes | JPEG bytes
 *
 * The key is resolved by the shell from its session registry; a webview cannot
 * name another tile's key. Unknown msg_types and malformed messages are
 * ignored, the same rule the framebuffer channel follows.
 */

export const MSG_PREVIEW = 4;

/** Reasonable upper bounds; the encoder enforces the same ones in Rust. */
export const PREVIEW_HEADER_LEN = 12;
export const MAX_PREVIEW_KEY_LEN = 256;
export const MAX_PREVIEW_BYTES = 1024 * 1024;
export const MAX_PREVIEW_DIMENSION = 4096;

export interface PreviewMessage {
  key: string;
  width: number;
  height: number;
  /** Zero-copy view into the incoming message. */
  jpeg: Uint8Array;
}

/**
 * Parse one live-preview message. Returns null when the message is not a
 * preview, or when any length field disagrees with the buffer it came in.
 */
export function parsePreviewMessage(buffer: ArrayBuffer): PreviewMessage | null {
  if (buffer.byteLength < PREVIEW_HEADER_LEN) return null;
  const dv = new DataView(buffer);
  if (dv.getUint8(0) !== MSG_PREVIEW) return null;
  const keyLen = dv.getUint16(2, true);
  const width = dv.getUint16(4, true);
  const height = dv.getUint16(6, true);
  const payloadLen = dv.getUint32(8, true);
  if (keyLen === 0 || keyLen > MAX_PREVIEW_KEY_LEN) return null;
  if (width === 0 || height === 0) return null;
  if (width > MAX_PREVIEW_DIMENSION || height > MAX_PREVIEW_DIMENSION) return null;
  if (payloadLen === 0 || payloadLen > MAX_PREVIEW_BYTES) return null;
  const total = PREVIEW_HEADER_LEN + keyLen + payloadLen;
  if (buffer.byteLength !== total) return null;
  const keyBytes = new Uint8Array(buffer, PREVIEW_HEADER_LEN, keyLen);
  let key: string;
  try {
    key = new TextDecoder("utf-8", { fatal: true }).decode(keyBytes);
  } catch {
    return null;
  }
  if (!key) return null;
  return {
    key,
    width,
    height,
    jpeg: new Uint8Array(buffer, PREVIEW_HEADER_LEN + keyLen, payloadLen),
  };
}
