import { expect, it } from "vitest";
import { translatorFor } from "./i18n";
import { findPreferences } from "./preferencesSearch";

it("finds Arabic settings without requiring diacritics or matching hamza", () => {
  const t = translatorFor("ar");
  expect(findPreferences("اِخفاء شريط", t)).toContainEqual({
    tab: "Session", label: t("prefs.autoHideToolbar"),
  });
  expect(findPreferences("الحافظة", t).some(({ tab }) => tab === "Clipboard")).toBe(true);
});

it("finds individual settings or falls back to an exact section name", () => {
  const t = translatorFor("en");
  expect(findPreferences("TOOLBAR auto-hide", t)).toEqual([
    { tab: "Session", label: t("prefs.autoHideToolbar") },
  ]);
  expect(findPreferences("Appearance", t)).toEqual([{ tab: "Appearance", label: t("prefs.tabAppearance") }]);
  expect(findPreferences("compact library", t)).toEqual([
    { tab: "Appearance", label: t("prefs.compactDensity") },
  ]);
  expect(findPreferences("    ", t)).toEqual([]);
  expect(findPreferences("no such settings xyz", t)).toEqual([]);
});
