import { useState, type ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { useSupport } from "../lib/support";
import { BoundaryConnect, type BoundaryConnectProps } from "./BoundaryConnect";
import { DeviceIdentityChip } from "./DeviceIdentityChip";
import { GetHelpBody } from "./GetHelp";
import { InboxDialog } from "./InboxDialog";
import { Dialog } from "./primitives";

/**
 * One place for the four things that used to be scattered across the Library
 * header, the sidebar footer and two separate dialogs: this machine's number,
 * connecting to another machine, receiving help, and the support inbox.
 *
 * The entry button lives in the sidebar's support footer, next to Runbooks and
 * Preferences. The sections are the existing components in their embedded
 * forms, so the behaviour (registry lookups, consent, approval, rate-limited
 * checks) stays exactly as it was; only the entry point moved.
 */
export function HelpCenter({ openMachine, openInvitationTab }: Pick<BoundaryConnectProps, "openMachine" | "openInvitationTab"> = {}): ReactNode {
  const { t } = useI18n();
  const view = useSupport();
  const [open, setOpen] = useState(false);

  return (
    <>
      <button
        type="button"
        className="flex min-h-9 w-full items-center justify-center gap-1.5 rounded-md border border-subtle bg-surface px-3 text-sm font-medium text-primary transition-colors hover:bg-inset"
        aria-haspopup="dialog"
        aria-expanded={open}
        title={t("helpCenter.intro")}
        onClick={() => setOpen(true)}
      >
        <span aria-hidden="true">✚</span>
        {t("helpCenter.button")}
      </button>
      {open ? (
        <Dialog title={t("helpCenter.title")} onClose={() => setOpen(false)} width={900}>
          <div className="flex flex-col gap-4">
            <section className="flex flex-col items-center rounded-lg border border-subtle bg-inset/40 p-4 text-center">
              <h3 className="mb-2 text-sm font-semibold text-secondary">{t("helpCenter.device")}</h3>
              <DeviceIdentityChip />
            </section>
            <div className="grid gap-4 md:grid-cols-2">
              <section className="rounded-lg border border-subtle p-4">
                <h3 className="mb-3 text-sm font-semibold text-secondary">{t("helpCenter.connect")}</h3>
                <BoundaryConnect embedded openMachine={openMachine} openInvitationTab={openInvitationTab}
                  onClosed={() => setOpen(false)} />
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
      ) : null}
    </>
  );
}
