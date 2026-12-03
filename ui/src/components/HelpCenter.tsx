import type { ComponentProps, ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { useSupport } from "../lib/support";
import { BoundaryConnect, type BoundaryConnectProps } from "./BoundaryConnect";
import { DeviceIdentityChip } from "./DeviceIdentityChip";
import { GetHelpBody } from "./GetHelp";
import { HostDialog, draftFromHost, type HostDraft } from "./HostDialog";
import { InboxDialog } from "./InboxDialog";
import { Dialog } from "./primitives";

export type HelpCenterView = "overview" | HostDraft | null;

export function HelpCenter({
  mode,
  onModeChange,
  openMachine,
  openInvitationTab,
  groups,
  tags,
  existingHosts,
  onSaveHost,
}: Pick<BoundaryConnectProps, "openMachine" | "openInvitationTab">
  & Pick<ComponentProps<typeof HostDialog>, "groups" | "tags" | "existingHosts">
  & {
    mode: HelpCenterView;
    onModeChange: (mode: HelpCenterView) => void;
    onSaveHost: (draft: HostDraft, close: () => void) => Promise<void>;
  }): ReactNode {
  const { t } = useI18n();
  const view = useSupport();
  const close = () => onModeChange(null);

  return (
    <>
      <button
        type="button"
        className="flex min-h-9 w-full items-center justify-center gap-1.5 rounded-md border border-subtle bg-surface px-3 text-sm font-medium text-primary transition-colors hover:bg-inset"
        aria-haspopup="dialog"
        aria-expanded={mode !== null}
        title={t("helpCenter.intro")}
        onClick={() => onModeChange("overview")}
      >
        <span aria-hidden="true">✚</span>
        {t("helpCenter.button")}
      </button>
      {mode === "overview" ? (
        <Dialog title={t("helpCenter.title")} onClose={close} width={900}>
          <div className="flex flex-col gap-4">
            <section className="flex flex-col items-center rounded-lg border border-subtle bg-inset/40 p-4 text-center">
              <h3 className="mb-2 text-sm font-semibold text-secondary">{t("helpCenter.device")}</h3>
              <DeviceIdentityChip />
            </section>
            <div className="grid gap-4 md:grid-cols-2">
              <section className="rounded-lg border border-subtle p-4">
                <h3 className="mb-3 text-sm font-semibold text-secondary">{t("helpCenter.connect")}</h3>
                <BoundaryConnect embedded openMachine={openMachine} openInvitationTab={openInvitationTab}
                  onClosed={close} />
                <div className="mt-4 border-t border-subtle pt-3">
                  <button type="button" className="btn-secondary" onClick={() => onModeChange(draftFromHost(null))}>
                    {t("library.addManually")}
                  </button>
                </div>
              </section>
              <section className="rounded-lg border border-subtle p-4">
                <h3 className="mb-3 text-sm font-semibold text-secondary">{t("helpCenter.getHelp")}</h3>
                {view ? (
                  <GetHelpBody view={view} showDeviceNumber={false} />
                ) : (
                  <p className="py-6 text-center text-sm text-secondary">{t("gethelp.loading")}</p>
                )}
              </section>
            </div>
            <section className="rounded-lg border border-subtle p-4">
              <h3 className="mb-3 text-sm font-semibold text-secondary">{t("helpCenter.requests")}</h3>
              <InboxDialog embedded />
            </section>
          </div>
        </Dialog>
      ) : mode ? (
        <HostDialog
          draft={mode}
          groups={groups}
          tags={tags}
          existingHosts={existingHosts}
          onSave={(draft) => onSaveHost(draft, close)}
          onClose={() => onModeChange("overview")}
          withinHelpCenter
        />
      ) : null}
    </>
  );
}
