export const accessCodeAlphabets = {
  lower: "abcdefghijklmnopqrstuvwxyz",
  upper: "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
  digits: "0123456789",
  symbols: "!@#$%&*+-=?_",
} as const;

export type AccessCodeGroup = keyof typeof accessCodeAlphabets;

export function generateAccessCode(length: number, groups: readonly AccessCodeGroup[]): string {
  const alphabets = [...new Set(groups)].map((group) => accessCodeAlphabets[group]);
  if (!Number.isInteger(length) || length > 128 || !alphabets.length || length < alphabets.length) {
    throw new RangeError("Invalid access code options");
  }
  const alphabet = alphabets.join("");
  const random = new Uint32Array(1);
  const choose = (size: number): number => {
    const limit = 2 ** 32 - (2 ** 32 % size);
    do crypto.getRandomValues(random); while (random[0] >= limit);
    return random[0] % size;
  };
  const result = alphabets.map((chars) => chars[choose(chars.length)]);
  while (result.length < length) result.push(alphabet[choose(alphabet.length)]);
  for (let i = result.length - 1; i > 0; i--) {
    const j = choose(i + 1);
    [result[i], result[j]] = [result[j], result[i]];
  }
  return result.join("");
}

export function accessCodeStrength(password: string, minimum: number): 0 | 1 | 2 | 3 {
  const characters = Array.from(password);
  const unique = new Set(characters).size;
  if (characters.length < minimum || unique < 5) return 0;
  const groups = [/\p{Ll}/u, /\p{Lu}/u, /\p{N}/u, /[^\p{L}\p{N}\s]/u].filter((group) => group.test(password)).length;
  if (unique >= 12 && (characters.length >= 20 || (characters.length >= 16 && groups >= 3))) return 3;
  return unique >= 8 && (characters.length >= 14 || groups >= 3) ? 2 : 1;
}
