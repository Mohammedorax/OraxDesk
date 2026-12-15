import { useRef, type ReactNode } from "react";
import { useSettings, type ThemeChoice } from "../state/SettingsContext";
import { radioMove } from "../lib/radioGroup";
import { useLang, useT, type MessageKey } from "../lib/i18n";
import "../styles/supportTools.css";

/** Fixed order: the arrow keys walk this list, not whatever the DOM holds. */
const THEMES: readonly ThemeChoice[] = ["system", "light", "dark"];
const THEME_LABELS: Record<ThemeChoice, MessageKey> = {
  system: "prefs.themeSystem", light: "prefs.themeLight", dark: "prefs.themeDark",
};

export function Onboarding({
  onDone,
}: {
  onDone: () => void;
}): ReactNode {
  const t = useT();
  const lang = useLang();
  const themeRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const { settings, update } = useSettings();
  const finish = (): void => {
    update({ onboarded: true });
    onDone();
  };

  return (
    <div className="support-tools support-welcome flex h-full flex-col items-center overflow-y-auto bg-canvas p-4">
      <div className="my-auto w-[548px] max-w-full shrink-0 rounded-lg border border-subtle bg-surface">
          <div className="space-y-5">
            <div className="flex justify-center">
              <img
                src="/brand/icon-256.png"
                alt=""
                aria-hidden="true"
                className="size-16 rounded-xl"
              />
            </div>
            <h1 className="text-center text-2xl font-semibold text-primary">{t("onboarding.welcome")}</h1>
            <p className="text-center text-sm text-secondary">{t("onboarding.tagline")}</p>
              <label className="block text-sm text-primary">
                {t("prefs.deviceName")}
                <input dir="auto" maxLength={40} className="mt-1 block w-full rounded-md border border-subtle bg-raised px-3 py-2"
                  value={settings.deviceName ?? ""} onChange={(e) => update({ deviceName: e.currentTarget.value })} />
              </label>
            <div>
              <p className="mb-2 text-sm font-semibold text-primary">{t("onboarding.appearance")}</p>
              <div className="flex flex-wrap gap-2" role="radiogroup" aria-label={t("onboarding.themeAria")}>
                {THEMES.map((theme, i) => (
                  <button
                    key={theme}
                    ref={(el) => {
                      themeRefs.current[i] = el;
                    }}
                    type="button"
                    role="radio"
                    aria-checked={settings.theme === theme}
                    tabIndex={settings.theme === theme ? 0 : -1}
                    className="preference-option min-h-10 flex-1"
                    onClick={() => update({ theme })}
                    onKeyDown={(e) => {
                      // Selection and focus move together; Left/Right follow
                      // the document direction, see `radioMove`.
                      const next = radioMove(e.key, i, THEMES.length, lang === "ar" ? "rtl" : "ltr");
                      if (next === null) return;
                      e.preventDefault();
                      update({ theme: THEMES[next] });
                      themeRefs.current[next]?.focus();
                    }}
                  >
                    {t(THEME_LABELS[theme])}
                  </button>
                ))}
              </div>
            </div>
          </div>
        <div className="mt-6 flex items-center justify-between gap-3 border-t border-subtle pt-4">
          <button type="button" className="min-h-9 text-sm text-secondary hover:text-primary" onClick={finish}>
            {t("onboarding.skip")}
          </button>
          <button type="button" className="btn-primary" onClick={finish}>{t("onboarding.continue")}</button>
        </div>
      </div>
    </div>
  );
}
