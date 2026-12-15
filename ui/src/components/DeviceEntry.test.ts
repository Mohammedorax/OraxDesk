import { act, createElement, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { blankHostProfile, type HostProfile, type ProtocolKind } from "../lib/types";
import { I18nProvider, translatorFor } from "../lib/i18n";
import type { QuickMode } from "../lib/quickConnect";
import { QuickConnect } from "./QuickConnect";
import { HostDialog, draftFromHost } from "./HostDialog";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const t = translatorFor("ar");
let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function type(input: HTMLInputElement, text: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

function quick(hosts: HostProfile[] = [], recents: string[] = []) {
  const focusRef = createRef<(mode: QuickMode, protocol?: ProtocolKind) => void>();
  const inputRef = createRef<HTMLInputElement>();
  const onConnectAddress = vi.fn(), onConnectHost = vi.fn(), onRemember = vi.fn(), onSearch = vi.fn();
  act(() => root.render(createElement(I18nProvider, { children: createElement(QuickConnect, {
    hosts, recents, focusRef, inputRef, discovered: [], showSupport: false,
    onConnectAddress, onConnectHost, onRemember, onSearch,
  }) })));
  const enter = (text: string) => {
    type(inputRef.current!, text);
    act(() => { inputRef.current!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); });
  };
  const focus = (protocol?: ProtocolKind) => act(() => focusRef.current!("connect", protocol));
  return { enter, focus, onConnectAddress, onConnectHost, onRemember, onSearch };
}

it("keeps explicit protocol choices while typing and respects an explicit scheme", () => {
  const q = quick([{ ...blankHostProfile(), address: "desk", id: "pc-2" }]);
  q.focus("ssh");
  q.enter("desk:22");
  expect(q.onConnectAddress).toHaveBeenLastCalledWith("ssh", "desk", 22);
  q.focus("rdp");
  q.enter("desk");
  expect(q.onConnectAddress).toHaveBeenLastCalledWith("rdp", "desk", 3389);
  q.focus("rdp");
  q.enter("ssh://desk");
  expect(q.onConnectAddress).toHaveBeenLastCalledWith("ssh", "desk", 22);
  expect(q.onConnectHost).not.toHaveBeenCalled();
});

it("routes profile IDs to saved profiles and Arabic support numbers to registry resolution", () => {
  const saved = { ...blankHostProfile("rdp"), id: "pc-9", address: "rdp.test" };
  const q = quick([saved]);
  q.enter("pc-9");
  expect(q.onConnectHost).toHaveBeenCalledWith(saved);
  q.enter("١٢٣ ٤٥٦ ٧٨٩");
  expect(q.onConnectAddress).toHaveBeenCalledWith("boundary", "123456789", 0);
  q.enter("a".repeat(64));
  expect(q.onConnectAddress).toHaveBeenLastCalledWith("boundary", "a".repeat(64), 0);
  expect(q.onRemember).not.toHaveBeenCalledWith(expect.stringContaining("::0"));
  q.enter("192.168.1.20");
  expect(q.onConnectAddress).toHaveBeenLastCalledWith("vnc", "192.168.1.20", 5900);
});

it("prevents embedded credentials, invalid addresses and unsupported schemes from reaching dispatch", () => {
  const q = quick([], ["ssh://test:private@desk"]);
  q.focus();
  expect(container.textContent).not.toContain("private");
  for (const entry of ["ssh://test:private@desk", "test%3Aprivate@desk", "192.168.2.999", "rdp://desk:70000", "sftp://desk"]) {
    q.enter(entry);
  }
  expect(q.onConnectAddress).not.toHaveBeenCalled();
  expect(q.onRemember).not.toHaveBeenCalled();
  expect(q.onSearch).not.toHaveBeenCalledWith(expect.stringContaining("private"));
  q.enter("ssh://user@desk");
  expect(q.onRemember).toHaveBeenCalledWith("ssh://desk");
});

it("validates the endpoint before entering credentials and saves the full typed port once", async () => {
  const onSave = vi.fn();
  await act(async () => root.render(createElement(HostDialog, {
    draft: draftFromHost(null, { protocol: "rdp" }), groups: [], tags: [],
    existingHosts: [], onSave, onClose: vi.fn(),
  })));
  const submit = () => act(() => container.querySelector<HTMLButtonElement>("button[type=submit]")!.click());
  const address = container.querySelector<HTMLInputElement>('[aria-required="true"]')!;
  const port = container.querySelector<HTMLInputElement>('input[inputmode=numeric]')!;
  type(address, "rdp://user:private@desk");
  submit();
  expect(container.querySelector("input[type=password]")).toBeNull();
  type(address, "desk");
  type(port, "70000");
  submit();
  expect(container.textContent).toContain(t("host.portRange"));
  expect(onSave).not.toHaveBeenCalled();
  type(address, "desk:3388");
  submit();
  expect(onSave).not.toHaveBeenCalled();
  expect(container.querySelector("input[type=password]")).toBeTruthy();
  submit();
  expect(onSave).toHaveBeenCalledOnce();
  expect(onSave).toHaveBeenCalledWith(expect.objectContaining({ address: "desk", port: 3388, friendlyName: "desk" }));
});

it("normalizes Arabic and Persian port edits, rejects junk and supersedes the address port", async () => {
  const onSave = vi.fn();
  await act(async () => root.render(createElement(HostDialog, {
    draft: draftFromHost(null, { address: "desk:5901" }), groups: [], tags: [],
    existingHosts: [], onSave, onClose: vi.fn(),
  })));
  const submit = () => act(() => container.querySelector<HTMLButtonElement>("button[type=submit]")!.click());
  const port = container.querySelector<HTMLInputElement>('input[inputmode=numeric]')!;
  expect(port.dir).toBe("ltr");
  expect(port.value).toBe("5901");
  for (const invalid of ["5902x", "١٢٣ ٤", "1e3", "-1", "0", "65536", ""]) {
    type(port, invalid);
    submit();
    expect(port.getAttribute("aria-invalid")).toBe("true");
    expect(container.querySelector('input[type=password]')).toBeNull();
  }
  type(port, "٥٩٠٢");
  expect(port.value).toBe("5902");
  type(port, "۵۹۰۳");
  expect(port.value).toBe("5903");
  submit();
  submit();
  expect(onSave).toHaveBeenCalledWith(expect.objectContaining({ address: "desk", port: 5903 }));
});

it("requires a key file when selected and discards the passphrase when switching to agent authentication", async () => {
  const onSave = vi.fn();
  const draft = draftFromHost(null, { protocol: "ssh", address: "run.test" });
  draft.ssh = { ...draft.ssh!, auth: "key-file", keyPath: null };
  await act(async () => root.render(createElement(HostDialog, {
    draft, groups: [], tags: [], existingHosts: [], onSave, onClose: vi.fn(),
  })));
  const submit = () => act(() => container.querySelector<HTMLButtonElement>("button[type=submit]")!.click());
  await act(async () => { submit(); });
  type(container.querySelector<HTMLInputElement>("input[type=password]")!, "test-passphrase");
  submit();
  expect(onSave).not.toHaveBeenCalled();
  const agent = [...container.querySelectorAll<HTMLButtonElement>('button[role=radio]')]
    .find(button => button.textContent === t("host.sshAuthAgent"));
  act(() => agent!.click());
  submit();
  expect(onSave).toHaveBeenCalledWith(expect.objectContaining({ password: "", protocol: "ssh" }));
});
