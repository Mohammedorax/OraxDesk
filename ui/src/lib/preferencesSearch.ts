import type { MessageKey, Translate } from "./i18n";

const INDEX = {
  General: ["prefs.tabGeneral", "library.aboutAndHelp"],
  Appearance: ["prefs.tabAppearance", "prefs.theme", "app.language", "prefs.compactDensity", "prefs.sessionImage",
    "host.scaling", "host.quality", "prefs.sharpenOnStop"],
  Connections: ["prefs.tabConnections", "prefs.tabsInOneWindow", "prefs.multipleTabs", "prefs.multipleWindows",
    "prefs.rdpDefaults", "prefs.resolutionForNew", "prefs.playRemoteSound", "prefs.shareClipboardRdp"],
  Session: ["prefs.tabSession", "prefs.hideToolbar", "prefs.autoHideToolbar", "session.lockZoom", "session.panByEdges",
    "prefs.viewOnly", "session.alwaysFresh", "session.passShortcuts"],
  Input: ["prefs.tabInput", "prefs.quickConnectShortcut", "prefs.sessionToolbarShortcut", "prefs.matchScroll", "prefs.matchKeyboard", "prefs.typeDictation",
    "prefs.typeLocalPaste", "session.showRemotePointer", "session.myPointer"],
  Clipboard: ["prefs.tabClipboard", "prefs.clipboardSync", "prefs.clipboardOnFocus", "prefs.clipboardOnPaste"],
  Security: ["prefs.tabSecurity", "prefs.credentialStorage"],
  Network: ["prefs.tabNetwork", "prefs.deepNames", "prefs.probeRdp", "prefs.socks5", "prefs.registryCheckTitle"],
  Agents: ["prefs.tabAgents", "prefs.hideAgentCounts"],
  Other: ["prefs.tabOther", "prefs.showRunbooks", "prefs.showSessionMenu"],
} as const satisfies Record<string, readonly MessageKey[]>;

function normalize(text: string) {
  return text.toLowerCase().normalize("NFKD").replace(/\p{M}|ـ/gu, "")
    .replace(/[أإآٱ]/g, "ا").replace(/ى/g, "ي").replace(/ة/g, "ه");
}

export function findPreferences(query: string, t: Translate, windowsStartup = false) {
  const words = normalize(query).trim().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  return (Object.keys(INDEX) as (keyof typeof INDEX)[]).flatMap((tab) => {
    const [heading, ...entries] = INDEX[tab];
    const title = t(heading);
    const keys: readonly MessageKey[] = tab === "Other" && windowsStartup ? [...entries, "prefs.windowsStartup"] : entries;
    const matches = keys.map((key) => t(key)).filter((label) =>
      words.every((word) => normalize(label).includes(word)),
    );
    return matches.length ? matches.map((label) => ({ tab, label })) :
      words.every((word) => normalize(title).includes(word)) ? [{ tab, label: title }] : [];
  });
}
