/**
 * The master-password door for the encrypted-file credential fallback.
 *
 * On a machine with no usable OS keychain the store keeps secrets in
 * `credentials.enc`, and that file starts LOCKED: every `save_password` fails
 * with `Error::Locked` until somebody opens it, and the error text points at
 * "the master password" without saying where to enter it. This dialog is
 * where. The password travels JS → Rust only (`unlock_credentials` returns
 * nothing), and the first unlock CREATES the vault, so the same dialog is
 * both "choose a master password" and "unlock".
 */
import { useRef, useState, type ReactNode } from "react";
import { Dialog } from "./primitives";
import { useT } from "../lib/i18n";
import { mustInvoke } from "../lib/tauri";

export function UnlockVaultPrompt({
  onDone,
  onCancel,
  pendingSave = false,
}: {
  /** Called after the vault opened. */
  onDone: () => void;
  /** Called when the person walks away; the vault stays locked. */
  onCancel: () => void;
  pendingSave?: boolean;
}): ReactNode {
  const t = useT();
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submitting = useRef(false);
  const inputRef = useRef<HTMLInputElement>(null);

  const submit = async (): Promise<void> => {
    if (submitting.current || !password) return;
    submitting.current = true;
    setBusy(true);
    setError(null);
    try {
      await mustInvoke("unlock_credentials", { masterPassword: password });
    } catch {
      // Never echo the Rust error verbatim: it may carry path details. The
      // failure classes are "wrong password" and "the file is unreadable",
      // and the sentence covers both.
      setError(t("vault.wrongPassword"));
      submitting.current = false;
      setBusy(false);
      inputRef.current?.select();
      return;
    }
    setPassword("");
    onDone();
  };
  const cancel = () => {
    if (!submitting.current) onCancel();
  };

  return (
    <Dialog
      title={t("vault.unlockTitle")}
      onClose={cancel}
      width={440}
      initialFocusSelector="input"
    >
      <form
        className="space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <p className="text-sm text-primary">{t("vault.unlockBody")}</p>
        {pendingSave ? <p className="text-sm text-secondary">{t("vault.pendingHostSave")}</p> : null}
        <label className="block space-y-1">
          <span className="text-xs font-medium text-secondary">{t("vault.masterPassword")}</span>
          <input
            ref={inputRef}
            type="password"
            autoComplete="new-password"
            readOnly={busy}
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            className="w-full rounded-md border border-subtle bg-inset px-2.5 py-1.5 text-sm text-primary"
            aria-invalid={error ? true : undefined}
          />
        </label>
        {error ? (
          <p role="alert" className="text-xs text-danger">
            {error}
          </p>
        ) : null}
        <div className="flex justify-end gap-2.5">
          <button type="button" data-cancel className="btn-secondary" onClick={cancel} disabled={busy}>
            {t("host.cancel")}
          </button>
          <button type="submit" className="btn-primary" disabled={busy || !password}>
            {t("vault.unlock")}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
