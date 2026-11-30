// The chips beneath a reply and the reply–lookup pair: their words, icons, and the one trace card.
import { describe, expect, it } from "vitest";
import type { ChatTurn, TurnAttachment } from "@/api/types";
import { attachmentKey, basename, chipHint, chipIcon, chipLabel, isFollowUp, opensOutside, safeUrl, tracesShownOnce } from "./attachments";

const report = (title = "Compare the two release notes"): TurnAttachment => ({ kind: "report", taskId: "t-1", title, hasReportMd: true, chars: 900 });
const evidence = (over: Partial<Extract<TurnAttachment, { kind: "evidence" }>> = {}): TurnAttachment => ({
  kind: "evidence",
  taskId: "t-1",
  verified: 0,
  unknown: 0,
  changes: 0,
  uncheckedChange: false,
  ...over,
});
const lookups = (errors = 0, timedOut = 0): TurnAttachment => ({ kind: "lookups", count: 3, tools: ["memory", "web_fetch"], errors, timedOut });
type Linked = Pick<ChatTurn, "turnId" | "origin" | "parentTurnId">;
const turn = (turnId: string, origin: string, parentTurnId: string | null = null): Linked => ({ turnId, origin, parentTurnId });

describe("attachment chips", () => {
  it("names a report plainly, or by its task when there are several", () => {
    expect(chipLabel(report())).toBe("Report");
    expect(chipLabel(report(), 2)).toBe("Compare the two release not…");
    expect(chipLabel(report("Short"), 3)).toBe("Short");
    expect(chipLabel(report(""), 2)).toBe("Report");
  });
  it("counts evidence by checks, else by changes, and warns on what is unchecked", () => {
    expect(chipLabel(evidence({ verified: 1 }))).toBe("Evidence · 1 check");
    expect(chipLabel(evidence({ verified: 4, changes: 2 }))).toBe("Evidence · 4 checks");
    expect(chipLabel(evidence({ changes: 2 }))).toBe("Evidence · 2 changes");
    expect(chipLabel(evidence())).toBe("Evidence");
    expect(chipIcon(evidence({ verified: 3 }))).toBe("evidence");
    expect(chipIcon(evidence({ unknown: 1 }))).toBe("evidenceWarn");
    expect(chipIcon(evidence({ uncheckedChange: true }))).toBe("evidenceWarn");
    expect(chipHint(evidence({ uncheckedChange: true }))).toBe("unchecked change");
    expect(chipHint(evidence({ verified: 2 }))).toBeNull();
  });
  it("names a vault note by its file and an artifact by its label", () => {
    expect(chipLabel({ kind: "vaultNote", path: "10-projects/atlas/plan.md", label: "Atlas plan" })).toBe("plan");
    expect(chipIcon({ kind: "vaultNote", path: "a.md", label: "" })).toBe("note");
    expect(chipLabel({ kind: "artifact", artifactKind: "file", label: "", target: "/tmp/out/summary.csv" })).toBe("summary.csv");
    expect(chipLabel({ kind: "artifact", artifactKind: "url", label: "Release page", target: "https://api.example.com/r" })).toBe("Release page");
    expect(chipIcon({ kind: "artifact", artifactKind: "url", label: "", target: "https://api.example.com" })).toBe("link");
    expect(chipIcon({ kind: "artifact", artifactKind: "file", label: "", target: "x" })).toBe("file");
  });
  it("counts lookups with a quiet hint when some went wrong", () => {
    expect(chipLabel(lookups())).toBe("3 lookups");
    expect(chipLabel({ kind: "lookups", count: 1, tools: [], errors: 0, timedOut: 0 })).toBe("1 lookup");
    expect(chipHint(lookups())).toBeNull();
    expect(chipHint(lookups(1, 2))).toBe("1 failed, 2 timed out");
  });
  it("opens only plain web links outside the board", () => {
    expect(opensOutside({ kind: "artifact", artifactKind: "url", label: "", target: "https://api.example.com/x" })).toBe(true);
    expect(opensOutside({ kind: "artifact", artifactKind: "url", label: "", target: "javascript:alert(1)" })).toBe(false);
    expect(opensOutside({ kind: "artifact", artifactKind: "file", label: "", target: "https://api.example.com" })).toBe(false);
    expect(opensOutside(report())).toBe(false);
    expect(safeUrl(" http://nypi.example.com/a ")).toBe("http://nypi.example.com/a");
    expect(safeUrl("data:text/html,hi")).toBeNull();
  });
  it("keys chips stably and finds basenames", () => {
    expect(attachmentKey(report(), 0)).toBe("report:t-1");
    expect(attachmentKey(evidence(), 1)).toBe("evidence:t-1");
    expect(basename("20-playbooks/deploy.md")).toBe("deploy");
    expect(basename("folder/")).toBe("folder");
  });
});

describe("a reply and its lookup", () => {
  const turns = [turn("u1", "userSay"), turn("l1", "chatLookup", "u1"), turn("u2", "userSay"), turn("p1", "principalStimulus"), turn("l2", "chatLookup", "u2")];

  it("is a follow-up only straight after its own reply", () => {
    expect(isFollowUp(turns, 1)).toBe(true);
    expect(isFollowUp(turns, 0)).toBe(false);
    expect(isFollowUp(turns, 4)).toBe(false);
    expect(isFollowUp([turn("l0", "chatLookup", "u0")], 0)).toBe(false);
  });
  it("shows the pair's trace card once, on the lookup", () => {
    const traces: Record<string, string> = { u1: "tr1", l1: "tr1", u2: "tr2", l2: "tr2" };
    expect([...tracesShownOnce(turns, (id) => traces[id])]).toEqual(["u1"]);
  });
  it("keeps both cards only when the two are known to be in different traces", () => {
    expect(tracesShownOnce(turns, (id) => ({ u1: "tr1", l1: "tr9" })[id]).size).toBe(0);
    // Not known yet: the card is on the lookup from the start, so it never moves when they load.
    expect([...tracesShownOnce(turns, (id) => ({ u1: "tr1" })[id])]).toEqual(["u1"]);
    expect([...tracesShownOnce(turns, () => undefined)]).toEqual(["u1"]);
  });
});
