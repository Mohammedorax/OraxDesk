export interface Contact {number: string; name: string}

export function toContact(number: unknown, name: unknown): Contact | null {
  if (typeof number !== "string" || !/^\d{9}$/.test(number) || typeof name !== "string") return null;
  const label = name.trim();
  if (!label || label.length > 60 || /[\p{Cc}\p{Bidi_Control}]/u.test(label)) return null;
  return {number, name:label};
}

export function parseContacts(raw: string | null): Contact[] {
  if (!raw || raw.length > 24000) return [];
  try {
    const rows:unknown = JSON.parse(raw);
    if (!Array.isArray(rows)) return [];
    const saved = new Map<string,Contact>();
    for (const row of rows) {
      const contact = toContact(row?.number,row?.name);
      if (contact) saved.set(contact.number,contact);
      if (saved.size >= 100) break;
    }
    return [...saved.values()];
  } catch { return []; }
}
