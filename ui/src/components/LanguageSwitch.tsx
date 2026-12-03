import type { ReactNode } from "react";
import { useI18n, type Lang } from "../lib/i18n";

/**
 * The language choice under Appearance. Arabic is the default; switching to English mirrors the layout
 * back to LTR immediately, and the choice is remembered.
 */
export function LanguageSwitch(): ReactNode {
  const { lang, setLang, t } = useI18n();
  const option = (value: Lang, label: string) => (
    <button
      type="button"
      aria-pressed={lang === value}
      onClick={() => setLang(value)}
      className="preference-option"
    >
      {label}
    </button>
  );
  return (
    <div data-pref-label={t("app.language")} className="preference-row flex flex-wrap items-center justify-between gap-2">
      <span className="text-sm font-medium text-primary">{t("app.language")}</span>
      <div role="group" aria-label={t("app.language")} className="flex flex-wrap gap-2">
        {option("ar", t("app.arabic"))}
        {option("en", t("app.english"))}
      </div>
    </div>
  );
}
