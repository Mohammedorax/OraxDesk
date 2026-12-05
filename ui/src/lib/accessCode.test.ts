import { expect, it } from "vitest";
import { accessCodeAlphabets, accessCodeStrength, generateAccessCode } from "./accessCode";

it("respects the selected length and character sets", () => {
  expect(generateAccessCode(16, ["digits"])).toMatch(/^\d{16}$/);
  const groups = ["upper", "symbols"] as const;
  const code = generateAccessCode(24, groups);
  expect(code).toHaveLength(24);
  for (const group of groups) expect([...code].some((c) => accessCodeAlphabets[group].includes(c))).toBe(true);
  expect([...code].every((c) => groups.some((group) => accessCodeAlphabets[group].includes(c)))).toBe(true);
  expect(() => generateAccessCode(20, [])).toThrow(RangeError);
});
it("does not score repetitive or underlength text as strong", () => {
  expect(accessCodeStrength("11111111111111111111", 16)).toBe(0);
  expect(accessCodeStrength("Qa7-!", 16)).toBe(0);
  expect(accessCodeStrength("xYKhu27-MbA9PD!L", 16)).toBe(3);
});
