import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { act } from "react";
import { HostDialog, draftFromHost, type HostDraft } from "./HostDialog";
import { UnlockVaultPrompt } from "./UnlockVaultPrompt";
import { blankHostProfile } from "../lib/types";
import { vncCredentialPayload, vncTakesUsername } from "../lib/hostDraft";
import { translatorFor } from "../lib/i18n";
import { listHostHistory, mustInvoke } from "../lib/tauri";

// The editor asks the keychain for saved names and whether a password is
// there. Those answers are what a host saved by 0.29.0 would give.
vi.mock("../lib/tauri", async (orig) => ({
  ...(await orig<typeof import("../lib/tauri")>()),
  mustInvoke: vi.fn(),
  savedUserNames: vi.fn(async () => ({ vncUser: "alice", rdpUser: null, rdpDomain: null, sshUser: null })),
  hasSavedPassword: vi.fn(async () => true),
  listHostHistory: vi.fn(async () => []),
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

/**
 * The labels the dialog will show.
 *
 * They come from the catalogue rather than from a literal, because the
 * dialog is rendered here WITHOUT the i18n provider, and the provider-less
 * fallback is the language the app starts in: ARABIC. A test that hardcoded
 * the English label would have been testing a build of the app that does not
 * exist.
 *
 * So the test asks the catalogue what the label is, in the language the
 * dialog will use, and a change to the wording moves the test with it.
 */
const t = translatorFor("ar");

/** A Mac saved with Apple Screen Sharing whose library row says "no password". */
function savedMac(): HostDraft {
  return draftFromHost({
    ...blankHostProfile(),
    id: "mac-1",
    friendlyName: "Office Mac",
    address: "192.168.1.3",
    port: 5900,
    osHint: "macos",
    securityPref: "apple-dh",
    hasPassword: false,
  });
}

function field(label: string): HTMLInputElement {
  const labels = [...document.querySelectorAll("label")];
  const found = labels.find((l) => l.textContent?.startsWith(label));
  const input = found?.querySelector("input") ?? found?.parentElement?.querySelector("input");
  if (!input) throw new Error(`no field ${label}`);
  return input as HTMLInputElement;
}

/** Type the way a person does: React only hears a native input event. */
function type(input: HTMLInputElement, text: string): void {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  act(() => {
    setter.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

function button(text: string): HTMLButtonElement {
  const b = [...document.querySelectorAll("button")].find((x) => x.textContent?.trim() === text);
  if (!b) throw new Error(`no button ${text}`);
  return b as HTMLButtonElement;
}

describe("unlocking before saving credentials", () => {
  it("keeps the pending save open through unlock and confirms only after success", async () => {
    let finishUnlock!: () => void;
    const pending = new Promise<void>((resolve) => { finishUnlock = resolve; });
    vi.mocked(mustInvoke).mockReturnValueOnce(pending);
    const onDone = vi.fn();
    const onCancel = vi.fn();
    await act(async () => root.render(
      createElement(UnlockVaultPrompt, { pendingSave: true, onDone, onCancel }),
    ));
    expect(host.textContent).toContain(t("vault.pendingHostSave"));
    type(field(t("vault.masterPassword")), "test-password");
    await act(async () => button(t("vault.unlock")).click());

    expect(mustInvoke).toHaveBeenLastCalledWith("unlock_credentials", { masterPassword: "test-password" });
    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      button(t("host.cancel")).click();
    });
    expect(onCancel).not.toHaveBeenCalled();
    expect(onDone).not.toHaveBeenCalled();

    await act(async () => finishUnlock());
    expect(onDone).toHaveBeenCalledOnce();
    expect(field(t("vault.masterPassword")).value).toBe("");
  });
});

async function open(onSave: (d: HostDraft) => void): Promise<void> {
  await act(async () => {
    root.render(
      createElement(HostDialog, {
        draft: savedMac(),
        groups: [],
        tags: [],
        existingHosts: [],
        onSave,
        onClose: () => {},
      }),
    );
  });
  // let the keychain answers land
  await act(async () => {
    await Promise.resolve();
  });
}

describe("editing a saved Mac", () => {
  it("shows the saved user name and says a password is kept", async () => {
    await open(() => {});
    expect(field(t("host.userName")).value).toBe("alice");
    expect(field(t("host.password")).placeholder).toContain(t("host.unchanged"));
  });

  it("shows the saved connection history for an existing host", async () => {
    vi.mocked(listHostHistory).mockResolvedValueOnce([
      {
        id: 1,
        hostId: "mac-1",
        connectedAt: 1_700_000_000,
        durationS: 42,
        securityType: "apple-dh",
        disconnectReason: null,
        protocol: "vnc",
      },
    ]);
    await open(() => {});
    expect(listHostHistory).toHaveBeenCalledWith("mac-1", 10);
    expect(host.textContent).toContain(t("host.history"));
    expect(host.textContent).toContain(t("host.historyDuration", { seconds: 42 }));
  });

  it("saves a new user name and password typed over the old ones", async () => {
    const saved: HostDraft[] = [];
    await open((d) => saved.push(d));
    type(field(t("host.userName")), "bob");
    type(field(t("host.password")), "new-secret");
    await act(async () => {
      button(t("host.saveChanges")).click();
    });
    expect(saved).toHaveLength(1);
    const d = saved[0];
    // The exact payload Library sends to `save_password` for this draft.
    expect(vncCredentialPayload(d.vncUser, d.password, vncTakesUsername(d.securityPref, d.osHint))).toEqual({
      vencryptUser: "bob",
      vencryptPass: "new-secret",
    });
  });

  it("keeps the saved login when the boxes are left alone", async () => {
    const saved: HostDraft[] = [];
    await open((d) => saved.push(d));
    await act(async () => {
      button(t("host.saveChanges")).click();
    });
    const d = saved[0];
    expect(d.password).toBe("");
    // Only the name goes back, and the Rust merge keeps the stored password.
    expect(vncCredentialPayload(d.vncUser, d.password, true)).toEqual({ vencryptUser: "alice" });
  });
});

describe("duplicate endpoints", () => {
  it("lets an existing duplicate be renamed but refuses moving it onto another saved endpoint", async () => {
    const onSave = vi.fn();
    await act(async () => {
      root.render(
        createElement(HostDialog, {
          draft: savedMac(),
          groups: [],
          tags: [],
          existingHosts: [
            {
              ...blankHostProfile(),
              id: "another-mac",
              friendlyName: "Another Mac",
              address: "192.168.1.3",
              port: 5900,
            },
            { ...blankHostProfile(), id: "desk", friendlyName: "Desk", address: "desk.test" },
          ],
          onSave,
          onClose: () => {},
        }),
      );
    });
    type(field(t("host.name")), "Office");
    await act(async () => button(t("host.saveChanges")).click());
    expect(onSave).toHaveBeenCalledOnce();
    type(field(t("host.address")), "DESK.TEST.");
    expect(host.textContent).toContain(t("host.duplicateWarning", { name: "Desk" }));
    await act(async () => button(t("host.saveChanges")).click());
    expect(onSave).toHaveBeenCalledOnce();
  });

  it("returns to the address when a matching host appears while entering access settings", async () => {
    const onSave = vi.fn();
    const draft = draftFromHost(null, { address: "[2001:db8::1]" });
    const other = { ...blankHostProfile(), id: "other", friendlyName: "Lab", address: "2001:db8:0:0:0:0:0:1" };
    const render = async (existingHosts: typeof other[]) => {
      await act(async () => root.render(createElement(HostDialog, {
        draft, groups: [], tags: [], existingHosts, onSave, onClose: vi.fn(),
      })));
    };
    const submit = () => act(() => host.querySelector<HTMLButtonElement>("button[type=submit]")!.click());
    await render([]);
    submit();
    expect(host.querySelector("input[type=password]")).toBeTruthy();
    await render([other]);
    expect(host.textContent).toContain(t("host.duplicateWarning", { name: "Lab" }));
    submit();
    expect(document.activeElement).toBe(field(t("host.address")));
    submit();
    expect(onSave).not.toHaveBeenCalled();
    type(field(t("host.port")), "5901");
    submit();
    submit();
    expect(onSave).toHaveBeenCalledOnce();
  });
});
