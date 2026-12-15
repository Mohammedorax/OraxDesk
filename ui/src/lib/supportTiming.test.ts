import { expect, it, vi } from "vitest";
import { markSupportDial, clearSupportDial, supportTiming } from "./supportTiming";

it("keeps parallel lookups separate and ignores late cleanup from a previous attempt", () => {
  const clock = vi.spyOn(performance, "now").mockReturnValue(500);
  try {
    markSupportDial("a", 10);
    const old = supportTiming("a")!;
    markSupportDial("b", 100);
    markSupportDial("a", 300);
    clearSupportDial("a", old);
    expect(supportTiming("a")).toMatchObject({ start: 300, resolved: 500 });
    expect(supportTiming("a")!.attemptId).not.toBe(old.attemptId);
    expect(supportTiming("b")?.start).toBe(100);
    clearSupportDial("a", supportTiming("a")!);
    expect(supportTiming("a")).toBeUndefined();
    clock.mockReturnValue(15500);
    expect(supportTiming("b")).toBeUndefined();
    markSupportDial("slow", 1);
    expect(supportTiming("slow")?.start).toBe(1);
    clearSupportDial("slow", supportTiming("slow")!);
  } finally {
    clock.mockRestore();
  }
});
