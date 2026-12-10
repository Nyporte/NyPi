// The seq rule of PlaneLive::take_delta and take_tool: a piece not above the flight's seq is already
// in it. And the step a piece moves a flight to, as the board's own copy moves (decision D148).
import { describe, expect, it } from "vitest";
import { TAIL_CHARS, type PlaneLive, type ToolLive, type ToolStatus } from "@/api/types";
import { acceptSnapshot, ended, isFlying, isFresher, isGap, takeDelta, takeTool, toolTally } from "./flight";

const BEGAN = "2026-11-30T09:00:00Z";
const NOW = "2026-11-30T09:00:05Z";

const live = (over: Partial<PlaneLive> = {}): PlaneLive => ({
  plane: "chat",
  id: "p1",
  step: { kind: "thinking", since: BEGAN },
  tail: "",
  origin: "",
  model: "",
  startedAt: "",
  thinking: "",
  thinkingNow: false,
  text: "",
  tools: [],
  seq: 3,
  originKind: "userSay",
  brief: false,
  ...over,
});
const tool = (callId: string, status: ToolStatus): ToolLive => ({ callId, name: "bash", summary: "ls", status, durationMs: null, outputTail: "" });

describe("takeDelta", () => {
  it("takes a newer piece of text and moves seq", () => {
    const next = takeDelta(live(), 4, false, "Hello", NOW);
    expect(next.text).toBe("Hello");
    expect(next.tail).toBe("Hello");
    expect(next.step).toEqual({ kind: "writing", since: NOW });
    expect(next.seq).toBe(4);
  });
  it("ignores a piece already taken in, returning the same object", () => {
    const before = live({ text: "Hi" });
    expect(takeDelta(before, 3, false, "again", NOW)).toBe(before);
    expect(takeDelta(before, 2, true, "old", NOW)).toBe(before);
  });
  it("puts reasoning apart from the reply", () => {
    const next = takeDelta(live({ step: { kind: "tool", since: BEGAN, name: "bash", summary: "ls" } }), 4, true, "hmm", NOW);
    expect(next.thinking).toBe("hmm");
    expect(next.thinkingNow).toBe(true);
    expect(next.text).toBe("");
    expect(next.step).toEqual({ kind: "thinking", since: NOW });
  });
  it("keeps a step's own start while more of the same comes", () => {
    const thinking = live();
    expect(takeDelta(thinking, 4, true, "more", NOW).step).toBe(thinking.step);
    const writing = takeDelta(thinking, 4, false, "He", NOW);
    expect(takeDelta(writing, 5, false, "llo", "2026-11-30T09:00:09Z").step).toBe(writing.step);
  });
  it("keeps only the last TAIL_CHARS characters in the tail", () => {
    const next = takeDelta(live({ tail: "x".repeat(TAIL_CHARS) }), 4, false, "yz", NOW);
    expect(Array.from(next.tail)).toHaveLength(TAIL_CHARS);
    expect(next.tail.endsWith("yz")).toBe(true);
  });
});

describe("takeTool", () => {
  it("adds a new call and replaces a known one", () => {
    const a = takeTool(live(), 4, tool("c1", "running"));
    expect(a.tools).toHaveLength(1);
    const b = takeTool(a, 5, tool("c1", "ok"));
    expect(b.tools).toHaveLength(1);
    expect(b.tools[0].status).toBe("ok");
    expect(b.seq).toBe(5);
  });
  it("ignores an old event", () => {
    const before = live({ seq: 9 });
    expect(takeTool(before, 9, tool("c1", "ok"))).toBe(before);
  });
});

describe("snapshots", () => {
  it("does not take an older snapshot of the same flight", () => {
    expect(acceptSnapshot(live({ seq: 8 }), live({ seq: 5 }))).toBe(false);
    expect(acceptSnapshot(live({ seq: 8 }), live({ seq: 8 }))).toBe(true);
    expect(acceptSnapshot(live({ seq: 8 }), live({ id: "p2", seq: 1 }))).toBe(true);
    expect(acceptSnapshot(null, live())).toBe(true);
  });
  it("never takes a brief of the flight held, but starts one it does not hold", () => {
    const brief = live({ seq: 0, brief: true, text: "" });
    expect(acceptSnapshot(live({ seq: 0 }), brief)).toBe(false);
    expect(acceptSnapshot(live({ seq: 8, text: "Hel" }), brief)).toBe(false);
    expect(acceptSnapshot(live({ id: "p0" }), brief)).toBe(true);
  });
  it("tells a fresher flight by the board's `brief`, not by what it lacks", () => {
    // A whole flight that has only just begun looks like a brief but is not one.
    const begun = live({ seq: 0, text: "" });
    const brief = live({ seq: 0, text: "", brief: true });
    expect(isFresher(brief, live({ seq: 3, text: "Hel" }))).toBe(false);
    expect(isFresher(begun, brief)).toBe(true);
    expect(isFresher(live({ seq: 2 }), live({ seq: 3 }))).toBe(false);
    expect(isFresher(live({ seq: 4 }), live({ seq: 3 }))).toBe(true);
  });
  it("treats an idle flight as none", () => {
    expect(isFlying(live({ step: { kind: "idle" } }))).toBe(false);
    expect(isFlying(null)).toBe(false);
    expect(isFlying(live())).toBe(true);
  });
  it("leaves an ended flight as it stood, with the board's own word for one that is over", () => {
    const flying = live({ text: "Done.", thinkingNow: true, seq: 7 });
    const over = ended(flying);
    expect(over).toEqual({ ...flying, step: { kind: "idle" }, thinkingNow: false });
    expect(isFlying(over)).toBe(false);
  });
});

describe("toolTally", () => {
  it("counts running, finished, and failed calls, with the longest time", () => {
    const tools = [tool("c1", "running"), { ...tool("c2", "ok"), durationMs: 420 }, { ...tool("c3", "failed"), durationMs: 1300 }, tool("c4", "ok")];
    expect(toolTally(tools)).toEqual({ running: 1, done: 2, failed: 1, ms: 1300 });
    expect(toolTally([])).toEqual({ running: 0, done: 0, failed: 0, ms: 0 });
  });
});

describe("pieces in order", () => {
  it("knows a missing piece", () => {
    const held = live({ seq: 4 });
    expect(isGap(held, 5)).toBe(false);
    expect(isGap(held, 7)).toBe(true);
    expect(isGap(held, 3)).toBe(false);
  });
});
