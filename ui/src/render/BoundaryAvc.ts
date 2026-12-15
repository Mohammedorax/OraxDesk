// One Annex B access unit per call. The session owns authentication, negotiation
// and serial assignment. Create one receiver per negotiated stream.
export interface AvcPicture {
  serial: number;
  cookie?: number;
  base: number | null;
  width: number;
  height: number;
  data: Uint8Array<ArrayBuffer>;
}

function check(ok: boolean): asserts ok {
  if (!ok) throw Error("Invalid Boundary AVC picture");
}

// Only parse the prefix needed for the progressive 4:2:0 v1 subset.
function bits(nal: Uint8Array) {
  const bytes: number[] = [];
  for (let i = 1; i < Math.min(nal.length, 128); ++i) {
    if (i >= 3 && nal[i] === 3 && !nal[i-1] && !nal[i-2]) continue;
    bytes.push(nal[i]);
  }
  let pos = 0;
  function read(n: number) {
    check(pos + n <= bytes.length * 8);
    let x = 0;
    while (n--) {
      x = x * 2 + ((bytes[pos >> 3] >> (7 - (pos & 7))) & 1);
      pos++;
    }
    return x;
  }
  function ue() {
    let n = 0;
    while (!read(1)) check(++n <= 20);
    return 2 ** n - 1 + read(n);
  }
  return { read, ue };
}

function sequence(nal: Uint8Array, p: AvcPicture) {
  const { read, ue } = bits(nal);
  const profile = read(8);
  check(profile === 66 || profile === 77 || profile === 100);
  read(16);
  const id = ue();
  check(id <= 31);
  if (profile === 100) check(ue() === 1 && !ue() && !ue() && !read(2));
  check(ue() <= 12);
  const order = ue();
  if (!order) check(ue() <= 12);
  else check(order === 2);
  check(ue() <= 16);
  read(1);
  const w = (ue()+1)*16, h = (ue()+1)*16;
  check(read(1) === 1 && w <= 1920 && h <= 1200);
  read(1);
  const crop = read(1);
  check(w - (crop ? 2*(ue()+ue()) : 0) === p.width);
  check(h - (crop ? 2*(ue()+ue()) : 0) === p.height);
  return id;
}

interface Config {
  codec: string;
  pps: number;
  parameters: Uint8Array;
  width: number;
  height: number;
}

function inspect(p: AvcPicture, prev?: Config): Config {
  const { data, width, height } = p;
  check(data.length > 4 && data.length <= 4*1024*1024 && width > 0 && height > 0);
  const key = p.base === null;
  let config = key ? undefined : prev;
  let start = -1, sps = -1, codec = "", last = -1, count = 0;
  function parse(end: number) {
    check(++count <= 256 && end > start+1);
    const nal = data.subarray(start, end);
    check(!(nal[0] & 128));
    const type = nal[0] & 31;
    if (type === 7) {
      check(key && sps < 0);
      sps = sequence(nal, p);
      codec = "avc1." + Array.from(nal.subarray(1,4), b => b.toString(16).padStart(2,"0")).join("");
    } else if (type === 8) {
      check(last < 0 && nal.length <= 1024);
      if (!key) {
        check(!!prev && prev.parameters.length === nal.length &&
          nal.every((b,i) => b === prev.parameters[i]));
        return;
      }
      check(key && sps >= 0 && !config);
      const { ue } = bits(nal);
      const pps = ue();
      check(pps <= 255 && ue() === sps);
      config = { codec, pps, width, height, parameters: nal.slice() };
    } else if (type === 1 || type === 5) {
      check(!!config && config.width === width && config.height === height && key === (type === 5));
      const { ue } = bits(nal);
      const first = ue(), kind = ue();
      check(last < 0 ? first === 0 : first > last);
      check(kind <= 9 && kind % 5 === (key ? 2 : 0) && ue() === config.pps);
      last = first;
    } else check(type === 6 || type === 12 || (type === 9 && count === 1));
  }
  for (let i=2; i<data.length; i++) {
    if (data[i] !== 1 || data[i-1] || data[i-2]) continue;
    if (start >= 0) parse(i-2);
    else check(i === 2 || (i === 3 && data[0] === 0));
    start = i+1;
  }
  check(start >= 0);
  parse(data.length);
  check(!!config && last >= 0);
  return config;
}

export type Recovery = "idr" | "full-image";

// Only reconsider hardware at an independent picture. Limit each decoder
// lifetime to one trial and at most one rollback. Explicit hints stay fixed.
export class DecodePolicy {
  private count = 0;
  private mean = 0;
  private baseline = 0;
  private rolledBack = false;

  observe(ms: number) {
    this.mean = this.count ? this.mean * 0.8 + ms * 0.2 : ms;
    this.count = Math.min(this.count + 1, 60);
  }

  choose(independent: boolean): HardwareAcceleration {
    if (independent && this.count >= 12 && !this.rolledBack) {
      if (!this.baseline && this.mean > 45) {
        this.baseline = this.mean;
        this.count = 0;
      } else if (this.baseline && this.mean >= this.baseline * 0.9) {
        this.rolledBack = true;
      }
    }
    return this.baseline && !this.rolledBack ? "prefer-software" : "prefer-hardware";
  }
}

export class BoundaryAvc {
  private readonly policy = new DecodePolicy();
  private selected?: HardwareAcceleration;
  private decoder?: VideoDecoder;
  private config?: Config;
  private serial = 0;
  private highest = 0;
  private pending?: { timestamp: number; started: number; cookie: number; finish: (ok: boolean) => void };
  private failureCount = 0;
  private stopped = false;
  private clock = 0;

  constructor(
    private readonly upload: (frame: VideoFrame, cookie: number) => void,
    private readonly recover: (action: Recovery) => void,
    private readonly acceleration?: HardwareAcceleration,
  ) {}

  private reset() {
    const decoder = this.decoder;
    this.decoder = undefined;
    this.config = undefined;
    this.pending?.finish(false);
    if (decoder && decoder.state !== "closed") decoder.close();
  }

  private fail(permanent = false) {
    if (this.stopped) return;
    this.reset();
    this.stopped = permanent || ++this.failureCount >= 2;
    this.recover(this.stopped ? "full-image" : "idr");
  }

  // Discard this instance on disconnect or software restart. A fresh
  // instance has no valid base and accepts only an independent picture.
  close() {
    this.stopped = true;
    this.reset();
  }

  async submit(p: AvcPicture): Promise<boolean> {
    if (this.stopped) return false;
    let config: Config;
    try {
      check(Number.isSafeInteger(p.serial) && p.serial > this.highest);
      this.highest = p.serial;
      check(!this.pending);
      check(p.base === null || (p.base === this.serial && p.serial === this.serial+1));
      config = inspect(p, this.config);
    } catch {
      this.fail();
      return false;
    }
    try {
      const hint = this.acceleration ?? this.policy.choose(p.base === null);
      if (hint !== this.selected || config.codec !== this.config?.codec || config.width !== this.config.width ||
          config.height !== this.config.height) {
        this.reset();
        const decoder: VideoDecoder = new VideoDecoder({
          output: frame => {
            try {
              if (decoder !== this.decoder) return;
              const pending = this.pending;
              if (!pending || frame.timestamp !== pending.timestamp ||
                  frame.displayWidth !== config.width || frame.displayHeight !== config.height ||
                  frame.visibleRect?.width !== config.width || frame.visibleRect.height !== config.height) {
                this.fail();
                return;
              }
              this.policy.observe(performance.now() - pending.started);
              this.upload(frame, pending.cookie);
              pending.finish(true);
            } catch {
              this.fail(true);
            } finally {
              frame.close();
            }
          },
          error: () => { if (decoder === this.decoder) this.fail(); },
        });
        this.decoder = decoder;
        decoder.configure({ codec: config.codec, codedWidth: config.width,
          codedHeight: config.height,
          // Match the Boundary v1 NV12 conversion even when the MFT omits VUI.
          colorSpace: { matrix: "smpte170m", primaries: "bt709", transfer: "iec61966-2-1", fullRange: false },
          optimizeForLatency: true, hardwareAcceleration: hint });
        this.selected = hint;
      }
      this.config = config;
      const timestamp = ++this.clock;
      const chunk = new EncodedVideoChunk({ type: p.base === null ? "key" : "delta",
        timestamp, data: p.data });
      const serial = p.serial;
      return new Promise(resolve => {
        const timer = setTimeout(() => this.fail(), 500);
        this.pending = { timestamp, started: performance.now(), cookie: p.cookie ?? 0, finish: ok => {
          clearTimeout(timer);
          this.pending = undefined;
          if (ok) {
            this.serial = serial;
            this.failureCount = 0;
          }
          resolve(ok);
        }};
        try { this.decoder!.decode(chunk); } catch { this.fail(); }
      });
    } catch {
      this.fail(true);
      return false;
    }
  }
}
