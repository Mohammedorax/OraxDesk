import { expect, it } from "vitest";
import { updateCheckDue } from "./updater";

it("checks on first launch, limits attempts to once per day and recovers from clock changes", () => {
  const now = Date.UTC(2026, 11, 1);
  const day = 86_400_000;
  expect(updateCheckDue(now, 0)).toBe(true);
  expect(updateCheckDue(now, now - day + 1)).toBe(false);
  expect(updateCheckDue(now, now - day)).toBe(true);
  expect(updateCheckDue(now, now + day)).toBe(true);
  expect(updateCheckDue(now, NaN)).toBe(true);
});
