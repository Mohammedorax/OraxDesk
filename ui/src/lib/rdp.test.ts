import { describe, expect, it } from "vitest";
import { blankRdpSettings, parseRdpSettings, serializeRdpSettings } from "./rdp";
import { diagnose, isAuthFailure, opensSecuritySettings } from "./diagnose";
import { translatorFor } from "./i18n";

describe("parseRdpSettings", () => {
  it("reads nothing as nothing", () => {
    expect(parseRdpSettings(null)).toBeNull();
    expect(parseRdpSettings("")).toBeNull();
    expect(parseRdpSettings("null")).toBeNull();
    expect(parseRdpSettings("not json")).toBeNull();
    expect(parseRdpSettings("[]")).toBeNull();
  });

  it("reads an empty object as the defaults", () => {
    expect(parseRdpSettings("{}")).toEqual(blankRdpSettings());
  });

  it("refuses to relax network level authentication on a value it does not know", () => {
    // Security relevant: an unrecognised NLA value must never read as the
    // fallback policy.
    expect(parseRdpSettings('{"nla":"nonsense"}')?.nla).toBe("required");
    expect(parseRdpSettings('{"nla":"allow-fallback"}')?.nla).toBe("allow-fallback");
  });

  it("reads legacy TLS off unless it is literally true", () => {
    expect(parseRdpSettings("{}")?.legacyTls).toBe(false);
    // "yes" is a string, JavaScript calls it truthy, and a blob written by
    // another tool must not turn a relaxation on by being sloppy.
    expect(parseRdpSettings('{"legacyTls":"yes"}')?.legacyTls).toBe(false);
    expect(parseRdpSettings('{"legacyTls":1}')?.legacyTls).toBe(false);
    expect(parseRdpSettings('{"legacyTls":true}')?.legacyTls).toBe(true);
  });

  it("never lets the uncompressed fallback be turned off", () => {
    expect(parseRdpSettings('{"codecs":{"uncompressed":false}}')?.codecs.uncompressed).toBe(true);
  });
});

describe("serializeRdpSettings", () => {
  it("writes null for an untouched object, so the column stays empty", () => {
    expect(serializeRdpSettings(null)).toBeNull();
    expect(serializeRdpSettings(blankRdpSettings())).toBeNull();
  });

  it("round trips a change", () => {
    const s = { ...blankRdpSettings(), domain: "CORP" };
    const text = serializeRdpSettings(s);
    expect(text).not.toBeNull();
    expect(parseRdpSettings(text)).toEqual(s);
  });

  it("re-emits a field this build has never heard of", () => {
    // The editor parses into a typed object and writes a fresh one, so
    // without this a UI predating a field drops it on every save. The field
    // that makes that bite is a security relaxation.
    const parsed = parseRdpSettings('{"v":1,"domain":"CORP","somethingNewer":{"a":1}}');
    const text = serializeRdpSettings(parsed);
    expect(text).toContain("somethingNewer");
    expect(JSON.parse(text as string).somethingNewer).toEqual({ a: 1 });
  });
});

describe("the disconnect copy", () => {
  // The diagnosis is a KEY now, and the wording lives in the catalogue, so a
  // test that wants to know WHAT the person is told looks the key up in the
  // catalogue and reads the sentence there.
  //
  // The assertions about the wording are not moved out of the test: they are
  // the only thing that says the sentence still names the setting the person
  // has to open. They just read it from where it now lives.
  const en = translatorFor("en");
  const said = (reason: unknown, symbol?: string | null): string => {
    const diagnosis = diagnose(reason, symbol);
    return en(diagnosis.key, diagnosis.args);
  };

  it("reads the protocol's own symbol when it sends one", () => {
    // The symbol is the stable name for the failure. The reason is a
    // sentence for a person to read and may be reworded at any time, so a
    // diagnosis that matches on prose alone breaks the day it is reworded.
    expect(said("the remote computer will not accept ntlm", "ntlm-refused-by-policy"))
      .toContain("Restrict NTLM");
    expect(said("only TLS 1.0 is offered here", "legacy-tls-required"))
      .toContain("Allow legacy TLS");
    expect(said("the server said no to that", "nla-refused"))
      .toContain("without network level authentication");
  });

  it("does not report a policy refusal as a wrong password, by symbol either", () => {
    expect(diagnose("anything at all", "ntlm-refused-by-policy").key).not.toBe(
      "diagnose.badPassword",
    );
    expect(isAuthFailure("anything at all", "ntlm-refused-by-policy")).toBe(false);
    expect(isAuthFailure("anything at all", "legacy-tls-unavailable")).toBe(false);
    expect(isAuthFailure("anything at all", "nla-refused")).toBe(false);
  });

  it("does not send the person to a port that is very much open", () => {
    // The server answered and refused the security methods. Reporting that
    // as "nothing is listening on that port" sends the person to check a port
    // that is open, and away from the thing that is actually wrong.
    const text = said("the server refused the requested security protocols: 0x2");
    expect(text).not.toContain("nothing is listening");
    expect(text).toContain("answered");
  });

  it("still calls a refused connection a refused connection", () => {
    expect(diagnose("connection refused").key).toBe("diagnose.refused");
    expect(said("connection refused")).toContain("The connection was refused.");
    expect(said("connection refused")).toContain("port and firewall settings");
  });

  it("names both Group Policy settings and says Kerberos comes later", () => {
    const text = said("ntlm-refused-by-policy");
    expect(text).toContain("Restrict NTLM");
    expect(text).toContain("LAN Manager authentication level");
    expect(text).toContain("later release");
  });

  it("names the setting and where to find it for a legacy TLS failure", () => {
    const text = said("legacy-tls-required");
    expect(text).toContain("Advanced");
    expect(text).toContain("Allow legacy TLS");
  });

  it("says there is no local fix when the build cannot do it", () => {
    const text = said("legacy-tls-unavailable");
    expect(text).toContain("built without");
    expect(text).toContain("Nothing you change here will help");
    expect(text).not.toContain("Advanced");
  });

  it("points an NLA refusal at the per-host switch", () => {
    expect(said("nla-refused")).toContain("without network level authentication");
    // The driver currently sends its English sentence rather than the token,
    // so the same branch has to catch that too.
    expect(said("the server would not accept network level authentication")).toContain(
      "without network level authentication",
    );
  });

  it("does not report a policy refusal as a wrong password", () => {
    expect(diagnose("ntlm-refused-by-policy").key).not.toBe("diagnose.badPassword");
  });

  // The message the core actually sends, fingerprint and all. It used to
  // arrive verbatim, so the user read a base64 blob and a colon.
  it("turns an untrusted ssh host key into something to do about it", () => {
    const text = said(
      "unknown ssh host key for 192.168.77.133:2222: ssh-ed25519 SHA256:uc22JZO9QG",
    );
    expect(text).toContain("Reconnect");
    expect(text).not.toContain("SHA256");
  });

  it("says what a changed ssh host key means and what to do", () => {
    const text = said(
      "the ssh host key for box.local:22 changed (expected SHA256:a, got SHA256:b)",
    );
    expect(text).toContain("different SSH identity");
    expect(text).toContain("forget the saved key");
    // Never the reassuring reading: a changed key is not a wrong password.
    expect(text).not.toContain("Incorrect password");
  });

  it("is still protocol neutral about a refused port", () => {
    expect(diagnose("connection refused").key).toBe("diagnose.refused");
  });

  it("keeps its old branches", () => {
    expect(diagnose("cancelled").key).toBe("diagnose.cancelled");
    expect(diagnose("authentication failed").key).toBe("diagnose.badPassword");
    expect(diagnose("tls handshake").key).toBe("diagnose.tlsUnverified");
    expect(diagnose(undefined).key).toBe("diagnose.ended");
  });

  it("shows the shell's own reason when there is one", () => {
    // The reason is a VALUE from the shell and is shown as it is. The
    // explanation around it is ours.
    const diagnosis = diagnose("the server said no");
    expect(diagnosis.key).toBe("diagnose.endedWith");
    expect(diagnosis.args?.reason).toBe("the server said no");
    expect(en(diagnosis.key, diagnosis.args)).toContain("the server said no");
  });
});

describe("isAuthFailure", () => {
  // Re-prompting after a refusal nothing the user types can fix walks them
  // through typing a password three times into a lockout counter.
  it("is false for every failure a password cannot fix", () => {
    expect(isAuthFailure("ntlm-refused-by-policy")).toBe(false);
    expect(isAuthFailure("legacy-tls-required")).toBe(false);
    expect(isAuthFailure("legacy-tls-unavailable")).toBe(false);
    expect(isAuthFailure("nla-refused")).toBe(false);
  });

  it("is still true for the failures it was always true for", () => {
    expect(isAuthFailure("cancelled")).toBe(true);
    expect(isAuthFailure("authentication failed")).toBe(true);
    expect(isAuthFailure("bad password")).toBe(true);
  });
});

describe("opensSecuritySettings", () => {
  it("offers the editor only where the editor holds the fix", () => {
    expect(opensSecuritySettings("legacy-tls-required")).toBe(true);
    expect(opensSecuritySettings("nla-refused")).toBe(true);
    // The build is the fix here, not a setting, and the copy says so.
    expect(opensSecuritySettings("legacy-tls-unavailable")).toBe(false);
    expect(opensSecuritySettings("authentication failed")).toBe(false);
  });
});
