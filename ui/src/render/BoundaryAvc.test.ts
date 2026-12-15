import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { BoundaryAvc, DecodePolicy } from "./BoundaryAvc";

// Prefixes captured from the Phase 6.1 Intel MFT. Mock the compressed slice body only.
const bytes = (s: string) => Uint8Array.from(s.split(" "), x => parseInt(x,16));
const sps = "00 00 01 27 4D 00 1F 95 A0 14 01 6E C0 44";
const pps = "00 00 01 28 EE 3C 80";
const idr = "00 00 01 65 B8 40";
const key = { serial:1, base:null, width:1280, height:720, data:bytes([sps,pps,idr].join(" ")) };
const delta = { ...key, serial:2, base:1, data:bytes(pps+" 00 00 01 21 9A 02 3F") };
const upload = vi.fn(), recover = vi.fn();
let receiver: BoundaryAvc;
let callbacks: VideoDecoderInit;
function emit(timestamp:number, init=callbacks) {
  const close=vi.fn();
  init.output({timestamp, displayWidth:1280,displayHeight:720,
    visibleRect:{width:1280,height:720},close} as unknown as VideoFrame);
  expect(close).toHaveBeenCalledOnce();
}
beforeEach(()=>{
  vi.clearAllMocks();
  vi.useFakeTimers();
  vi.stubGlobal("VideoDecoder",class {
    constructor(init:VideoDecoderInit){ callbacks=init; }
    configure(){}
    decode(){}
    close(){}
  });
  vi.stubGlobal("EncodedVideoChunk",class {});
  receiver=new BoundaryAvc(upload,recover);
});
afterEach(()=>{
  receiver.close();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("accepts matching repeated PPS and invalidates the dependency chain on loss",async()=>{
  const first=receiver.submit(key);
  emit(1);
  expect(await first).toBe(true);
  const next=receiver.submit(delta);
  emit(2);
  expect(await next).toBe(true);
  expect(await receiver.submit({...delta,serial:4,base:3})).toBe(false);
  expect(recover).toHaveBeenCalledWith("idr");
  const restart=receiver.submit({...key,serial:5});
  emit(3);
  expect(await restart).toBe(true);
  expect(upload).toHaveBeenCalledTimes(3);
});

it.each([idr,pps+" "+idr,sps+" "+idr, [pps,sps,idr].join(" "),
  [sps,pps,idr,idr].join(" "),[sps,pps,"00 00 01 21 9A"].join(" ")])(
  "rejects an incomplete or ambiguous key %s",async data=>{
    expect(await receiver.submit({...key,data:bytes(data)})).toBe(false);
    expect(recover).toHaveBeenCalledWith("idr");
  });

it("does not carry a changed PPS or resolution across a delta",async()=>{
  const first=receiver.submit(key);
  emit(1);
  await first;
  const data=delta.data.slice();
  data[5]^=1;
  expect(await receiver.submit({...delta,data})).toBe(false);
  expect(await receiver.submit({...key,serial:3,width:1920})).toBe(false);
  expect(recover).toHaveBeenLastCalledWith("full-image");
});

it("retires both pictures on overload and closes stale output after reconnect",async()=>{
  const first=receiver.submit(key);
  const stale=callbacks;
  expect(await receiver.submit(delta)).toBe(false);
  expect(await first).toBe(false);
  const fresh=receiver.submit({...key,serial:3});
  emit(1,stale);
  expect(upload).not.toHaveBeenCalled();
  receiver.close();
  expect(await fresh).toBe(false);
  emit(2);
  expect(upload).not.toHaveBeenCalled();
});

it("falls back on timeout followed by wrong output timestamp",async()=>{
  const first=receiver.submit(key);
  vi.advanceTimersByTime(501);
  expect(await first).toBe(false);
  const next=receiver.submit({...key,serial:2});
  emit(5);
  expect(await next).toBe(false);
  expect(recover).toHaveBeenLastCalledWith("full-image");
  expect(await receiver.submit(key)).toBe(false);
  expect(upload).not.toHaveBeenCalled();
});

it("tries software only at an IDR after sustained delay and bounds reversals", () => {
  const p = new DecodePolicy();
  for (let i=0;i<11;i++) p.observe(60);
  expect(p.choose(true)).toBe("prefer-hardware");
  p.observe(60);
  expect(p.choose(false)).toBe("prefer-hardware");
  expect(p.choose(true)).toBe("prefer-software");
  for (let i=0;i<12;i++) p.observe(70);
  expect(p.choose(false)).toBe("prefer-software");
  expect(p.choose(true)).toBe("prefer-hardware");
  expect(p.choose(true)).toBe("prefer-hardware");
});
