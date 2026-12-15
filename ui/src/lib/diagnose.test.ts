import { describe, expect, it } from "vitest";
import { diagnose, diagnoseConnection, diagnoseStartFailure, INVITATION_SPENT, isAuthFailure } from "./diagnose";
import { translatorFor } from "./i18n";

describe("connection diagnostics", () => {
  it("localizes start failures without returning unrecognized backend details", () => {
    expect(diagnoseStartFailure(new Error("Connection refused by lab-host:5900.")))
      .toEqual({ key: "diagnose.refused" });
    expect(diagnoseStartFailure(new Error("unrecognized backend detail")))
      .toEqual({ key: "diagnose.startFailed" });
  });
  it("distinguishes an unanswered transport from a pending approval", () => {
    expect(diagnose("timeout", "boundary-route-timeout").key).toBe("diagnose.boundaryRouteTimeout");
    expect(diagnoseConnection("timeout", "boundary-route-timeout", true).key).toBe("diagnose.localOffline");
  });
  it("uses machine-readable reasons and distinguishes password prompts from lockouts", () => {
    expect(diagnose("translated message", "boundary-approval-timeout").key).toBe("diagnose.boundaryApprovalTimeout");
    expect(diagnose("translated message", "boundary-input-stalled").key).toBe("diagnose.boundaryInputStalled");
    const locked = "Too many wrong passwords. Password access to that computer is paused for 15 minutes";
    expect(diagnose(locked).key).toBe("diagnose.passwordPaused");
    expect(isAuthFailure(locked)).toBe(false);
    expect(diagnose("This computer requires a password").key).toBe("diagnose.passwordRequired");
    expect(isAuthFailure("The host does not support password authentication")).toBe(false);
  });
  it.each([
    ["DNS resolution failed for lab-host", "diagnose.dns"],
    ['Could not find a computer named "lab-host".', "diagnose.dns"],
    ["No route to host (os error 113)", "diagnose.noRoute"],
    ["The computer did not respond. It may be asleep or unreachable.", "diagnose.timedOut"],
    ["Connection refused by lab-host:5900.", "diagnose.refused"],
    ["Connection closed", "diagnose.reset"],
    ["Approval timed out", "diagnose.boundaryApprovalTimeout"],
  ])("interprets %s", (reason, key) => {
    expect(diagnoseConnection(reason, undefined, false).key).toBe(key);
  });

  it("reports local offline status without losing a specific remote decision", () => {
    expect(diagnoseConnection("connection timed out", undefined, true).key).toBe("diagnose.localOffline");
    expect(diagnoseConnection("connection timed out", INVITATION_SPENT, true).key).toBe("diagnose.invitationSpent");
    expect(diagnoseConnection("Approval timed out", undefined, true).key).toBe("diagnose.boundaryApprovalTimeout");
    expect(diagnoseConnection("", "auth-failed", true).key).toBe("diagnose.badPassword");
  });
});

/**
 * The invitation a support session is opened with is single use, and the
 * driver says so with a symbol rather than a sentence (`invitation-spent`,
 * `crates/boundary-driver/src/lib.rs`). What the disconnect panel then shows
 * and offers — a new code, never a reconnect — is decided from that symbol.
 */
describe("a spent invitation", () => {
  const en = translatorFor("en");
  const ar = translatorFor("ar");
  const said = (reason: unknown, symbol?: string | null): string => {
    const diagnosis = diagnose(reason, symbol);
    return en(diagnosis.key, diagnosis.args);
  };

  it("says the code is spent, whatever the prose reads like", () => {
    // The person being helped may have "cancelled" and the link may have
    // been "reset"; the fact that decides what happens next is that the code
    // was single use, and it wins over every prose match below it.
    expect(diagnose("cancelled by the person at that computer", INVITATION_SPENT).key).toBe(
      "diagnose.invitationSpent",
    );
    expect(diagnose("connection reset by peer", INVITATION_SPENT).key).toBe(
      "diagnose.invitationSpent",
    );
    expect(said("the link went away", INVITATION_SPENT)).toContain("new code");
  });

  it("keeps an ordinary cancellation reading ordinary without the symbol", () => {
    // The symbol carries the fact. Prose alone must not swallow a real
    // cancellation into the invitation copy.
    expect(diagnose("authentication was cancelled").key).toBe("diagnose.cancelled");
  });

  it("is never treated as a password problem", () => {
    // No password can reopen a spent code, so the panel must not offer a
    // reconnect that would ask for one.
    expect(isAuthFailure("the password was rejected", INVITATION_SPENT)).toBe(false);
  });

  it("is written in both catalogues", () => {
    // The panel renders these keys in whichever language is in force; a key
    // present in only one shows the other as the key's own name.
    for (const t of [ar, en]) {
      expect(t("diagnose.invitationSpent")).not.toBe("diagnose.invitationSpent");
      expect(t("overlay.newCode")).not.toBe("overlay.newCode");
    }
  });
});
