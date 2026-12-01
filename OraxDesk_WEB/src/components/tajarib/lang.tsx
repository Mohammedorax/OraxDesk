"use client";

import { createContext, useContext, type ReactNode } from "react";
import { content, type Dict, type Lang } from "@/lib/tajarib/content";

interface LangContextValue {
  lang: Lang;
  t: Dict;
  rtl: boolean;
}

const LangContext = createContext<LangContextValue | null>(null);

export function LangProvider({ children, lang }: { children: ReactNode; lang: Lang }) {
  return <LangContext.Provider value={{ lang, t: content[lang], rtl: lang === "ar" }}>
    {children}
  </LangContext.Provider>;
}

export function useLang(): LangContextValue {
  const ctx = useContext(LangContext);
  if (!ctx) throw new Error("useLang must be used inside <LangProvider>");
  return ctx;
}

export function LanguageLink() {
  const { lang } = useLang();
  const next = lang === "ar" ? "en" : "ar";
  const base = process.env.NEXT_PUBLIC_BASE_PATH ?? "";
  return <a
    href={base + (next === "en" ? "/en/" : "/")}
    hrefLang={next}
    lang={next}
    className="inline-flex min-h-11 items-center rounded-full px-2 text-xs font-semibold text-ink hover:underline"
  >
    {next === "en" ? "English" : "العربية"}
  </a>;
}
