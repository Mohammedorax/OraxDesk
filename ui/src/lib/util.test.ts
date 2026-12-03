import { expect, it } from "vitest";
import { fuzzyMatch, matchesNormalizedSearch, normalizeArabicSearch } from "./util";

it("finds Arabic variants while preserving positions in the original device name", () => {
  expect(fuzzyMatch("اجهزة", "أَجْهِـزة المكتب")?.positions).toEqual([0, 2, 4, 7, 8]);
  expect(fuzzyMatch("علي", "على")).not.toBeNull();
  expect(fuzzyMatch("ادارة", "إدارة المكتب")).not.toBeNull();
  expect(fuzzyMatch("office", "Office desk")?.positions).toEqual([0, 1, 2, 3, 4, 5]);
  const indexedName = normalizeArabicSearch("أَجْهِـزة المكتب");
  expect(matchesNormalizedSearch(normalizeArabicSearch("اجهزة"), indexedName)).toBe(true);
  expect(matchesNormalizedSearch(normalizeArabicSearch("أجهزة الشبكة"), indexedName)).toBe(false);
});
