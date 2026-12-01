// The seq rule of PlaneLive::take_delta and take_tool: a piece not above the flight's seq is already in it.
import { describe, expect, it } from "vitest";
import { TAIL_CHARS, type PlaneLive, type ToolLive } from "@/api/types";
import { acceptSnapshot, isFlying, isFresher, isGap, takeDelta, takeTool, toolTally } from "./flight";

const live = (over: Partial<PlaneLive> = {}): PlaneLive => ({
  plane: "chat",
  id: "p1",
  step: "Thinking",
  tail: "",
  at: "",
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
const tool = (callId: string, status: string): ToolLive => ({ callId, name: "bash", summary: "ls", status, durationMs: null, outputTail: "" });

describe("takeDelta", () => {
  it("takes a newer piece of text and moves seq", () => {
    const next = takeDelta(live(), 4, false, "Hello");
    expect(next.text).toBe("Hello");
    expect(next.tail).toBe("Hello");
    expect(next.step).toBe("Writing");
    expect(next.seq).toBe(4);
  });
  it("ignores a piece already taken in, returning the same object", () => {
    const before = live({ text: "Hi" });
    expect(takeDelta(before, 3, false, "again")).toBe(before);
    expect(takeDelta(before, 2, true, "old")).toBe(before);
  });
  it("puts reasoning apart from the reply", () => {
    const next = takeDelta(live(), 4, true, "hmm");
    expect(next.thinking).toBe("hmm");
    expect(next.thinkingNow).toBe(true);
    expect(next.text).toBe("");
  });
  it("keeps only the last TAIL_CHARS characters in the tail", () => {
    const next = takeDelta(live({ tail: "x".repeat(TAIL_CHARS) }), 4, false, "yz");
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
    const begun = live({ seq: 0, at: "", text: "" });
    const brief = live({ seq: 0, at: "", text: "", brief: true });
    expect(isFresher(brief, live({ seq: 3, text: "Hel" }))).toBe(false);
    expect(isFresher(begun, brief)).toBe(true);
    expect(isFresher(live({ seq: 2 }), live({ seq: 3 }))).toBe(false);
    expect(isFresher(live({ seq: 4 }), live({ seq: 3 }))).toBe(true);
  });
  it("treats an idle flight as none", () => {
    expect(isFlying(live({ step: "idle" }))).toBe(false);
    expect(isFlying(null)).toBe(false);
    expect(isFlying(live())).toBe(true);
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
