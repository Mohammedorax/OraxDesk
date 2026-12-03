import { beforeEach, describe, expect, it } from "vitest";
import { canAutoResume, readRecovery, recoveryKey, updateRecovery, type TransferRecovery } from "./transferRecovery";

const id = "598ee1e8-bafb-49bf-b85b-4b61015aebaa";
const record: TransferRecovery = {
  id, resumeId: id, direction: "download", path: "/report.bin", dir: "C:/Downloads", savedAt: Date.now(),
};

beforeEach(() => localStorage.clear());

describe("transfer recovery", () => {
  it("restores an alternate destination name and ignores a stored path used as a name", () => {
    const key = recoveryKey("saved-machine", "peer-one");
    const alternate = { ...record, destinationName: "report (1).bin" };
    updateRecovery(key, undefined, alternate);
    expect(readRecovery(key)).toEqual([alternate]);
    updateRecovery(key, undefined, { ...alternate, destinationName: "../different/report.bin" });
    expect(readRecovery(key)).toEqual([]);
  });

  it("restores a saved transfer only for the authenticated peer and expires stale rows", () => {
    const key = recoveryKey("saved-machine", "peer-one");
    updateRecovery(key, undefined, record);
    expect(readRecovery(key)).toEqual([record]);
    expect(readRecovery(recoveryKey("saved-machine", "peer-two"))).toEqual([]);
    expect(readRecovery(key, record.savedAt + 30 * 60 * 1000)).toEqual([]);
    updateRecovery(key, id);
    expect(readRecovery(key)).toEqual([]);
  });

  it("restores quick transfers for the same authenticated peer without crossing profiles", () => {
    const key = recoveryKey(null, "peer-one");
    updateRecovery(key, undefined, record);
    expect(readRecovery(recoveryKey(null, "peer-one"))).toEqual([record]);
    expect(readRecovery(recoveryKey(null, "peer-two"))).toEqual([]);
    expect(readRecovery(recoveryKey("saved-machine", "peer-one"))).toEqual([]);
  });

  it("automatically retries an interruption once on a fresh authorized connection", () => {
    expect(canAutoResume(true, 3, 4, undefined, false, true)).toBe(true);
    expect(canAutoResume(true, 3, 3, undefined, false, true)).toBe(false);
    expect(canAutoResume(true, 3, 4, 4, false, true)).toBe(false);
    expect(canAutoResume(true, 3, 4, undefined, false, false)).toBe(false);
    expect(canAutoResume(true, 3, 4, undefined, true, true)).toBe(false);
    expect(canAutoResume(false, 3, 4, undefined, false, true)).toBe(false);
  });
});
