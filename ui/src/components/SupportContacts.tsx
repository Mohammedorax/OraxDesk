import { useState } from "react";
import { useLang } from "../lib/i18n";
import { parseContacts, toContact, type Contact } from "../lib/supportContacts";

const key = "oraxdesk.localContacts.v1";

export function SupportContacts({ number, choose }: {
  number: string | null;
  choose: (number: string) => void;
}) {
  const ar = useLang() === "ar";
  const [contacts,setContacts] = useState<Contact[]>(() => {
    try { return parseContacts(localStorage.getItem(key)); } catch { return []; }
  });
  const [name,setName] = useState("");
  const [error,setError] = useState(false);
  const item = number && toContact(number,name);
  const save = (next: Contact[]) => {
    try {
      if (next.length) localStorage.setItem(key,JSON.stringify(next));
      else localStorage.removeItem(key);
      setContacts(next);
      setName("");
      setError(false);
    } catch { setError(true); }
  };
  return (
    <details className="rounded-md border border-subtle p-3">
      <summary className="cursor-pointer text-sm font-medium text-primary">
        {ar ? "جهات الدعم المحفوظة" : "Saved support contacts"} ({contacts.length})
      </summary>
      <p className="mt-2 text-xs text-secondary">{ar
        ? "الأسماء محلية. الحفظ لا يمنح صلاحية الدخول. اختر رقمًا لمراجعته قبل الاتصال."
        : "Names stay on this device. Saving grants no access. Select a number to review before connecting."}</p>
      {contacts.map(contact => (
        <div className="mt-2 flex items-center gap-2" key={contact.number}>
          <button type="button" className="btn-secondary min-w-0 flex-1 flex-wrap" onClick={() => choose(contact.number)}>
            <bdi className="break-all">{contact.name}</bdi>
            <bdi dir="ltr" className="font-mono">{contact.number}</bdi>
          </button>
          <button type="button" className="btn-secondary" onClick={() => save(contacts.filter(c => c.number !== contact.number))}>
            {ar ? "إزالة" : "Remove"}
          </button>
        </div>
      ))}
      {number ? <div className="mt-3 flex gap-2">
        <input className="field min-w-0 flex-1" maxLength={60} value={name} dir="auto"
          aria-label={ar ? "اسم جهة الدعم" : "Contact name"} placeholder={ar ? "اسم جهة الدعم" : "Contact name"}
          onKeyDown={e=>{if(e.key==="Enter") e.preventDefault();}} autoComplete="off"
          onChange={e=>setName(e.target.value)}/>
        <button type="button" className="btn-secondary" disabled={!item || (contacts.length>=100 && !contacts.some(c=>c.number===number))}
          onClick={()=>{if(item)save([item,...contacts.filter(c=>c.number!==number)]);}}>
          {ar ? "حفظ الرقم" : "Save number"}
        </button>
      </div> : <p className="mt-2 text-xs text-secondary">{ar ? "أدخل رقم جهاز من تسعة أرقام أعلاه لحفظه." : "Enter a nine-digit device number above to save it."}</p>}
      {error && <p role="alert">{ar ? "تعذّر الحفظ على هذا الجهاز." : "Unable to save on this device."}</p>}
    </details>
  );
}
