import { useT } from "../lib/i18n";
import type { BoundaryGrants } from "../lib/support";

export function BoundaryPermissions({ grants, audioAvailable, onChange }: {
  grants: BoundaryGrants;
  audioAvailable: boolean;
  onChange: (grants: BoundaryGrants) => void;
}) {
  const t = useT();
  const choices = [
    ["files", "gethelp.allowFiles"],
    ["clipboard", "gethelp.allowClipboard"],
    ["audio", "gethelp.allowAudio"],
    ["tools", "gethelp.allowCommands"],
  ] as const;
  const choice = ([key, label]: (typeof choices)[number]) => (
        <label key={key} className="flex min-h-8 items-center gap-2">
          <input type="checkbox" checked={grants[key]}
            onChange={(event) => onChange({ ...grants, [key]: event.target.checked })} />
          {t(label)}
        </label>
  );
  return (
    <fieldset className="space-y-1 text-sm">
      <legend className="mb-1 font-medium">{t("support.additionalPermissions")}</legend>
      {choices.filter(([key]) => key !== "tools" && (key !== "audio" || audioAvailable)).map(choice)}
      {!audioAvailable ? <p className="text-xs text-secondary">{t("support.systemAudioUnavailable")}</p> : null}
      <details open={grants.tools || undefined} className="rounded-md border border-subtle px-2 py-1.5">
        <summary className="cursor-pointer text-secondary">{t("support.advanced")}</summary>
        {choice(choices[3])}
        <p className="text-xs text-secondary">{t("support.commandPermissionHint")}</p>
      </details>
    </fieldset>
  );
}
