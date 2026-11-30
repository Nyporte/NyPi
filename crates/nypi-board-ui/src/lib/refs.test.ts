// A worker's citations: tool steps by their [tN] mark or their place.
import { describe, expect, it } from "vitest";
import type { StoryStep } from "@/api/types";
import { citedStep, citeOf, citedRefs, linkCitations, pickCitedTask, splitRefs, stepRefs, taskIdsIn } from "./refs";

const tool = (output: string | null): StoryStep => ({ kind: "tool", at: "", callId: "", name: "read", summary: "", arguments: "", output, truncated: false, isError: false, durationMs: null, device: null });

describe("refs", () => {
  it("cites a tool step by its mark, else by its place", () => {
    const steps: StoryStep[] = [{ kind: "prompt", at: "", text: "", from: "" }, tool("[t1] fn main() {}"), tool("no mark"), tool("[t7] marked"), tool(null)];
    expect(stepRefs(steps)).toEqual([null, "t1", "t2", "t7", "t4"]);
  });
  it("finds and splits citations", () => {
    expect(citedRefs("a [t1] b [t2] c [t1]")).toEqual(["t1", "t2"]);
    expect(splitRefs("x [t3] y")).toEqual([
      { text: "x ", ref: null },
      { text: "[t3]", ref: "t3" },
      { text: " y", ref: null },
    ]);
  });
  it("links citations outside code, unwrapping code that holds only citations", () => {
    expect(linkCitations("done [t1].")).toBe("done [t1](#cite-t1).");
    expect(linkCitations("49% `[t1][t2][t3]`.")).toBe("49% [t1](#cite-t1)[t2](#cite-t2)[t3](#cite-t3).");
    expect(linkCitations("run `echo [t1]` and\n```\n[t2]\n```")).toBe("run `echo [t1]` and\n```\n[t2]\n```");
    expect(linkCitations("[t4](#cite-t4) [[t5]]")).toBe("[t4](#cite-t4) [[t5]]");
    expect(citeOf("#cite-t12")).toBe("t12");
    expect(citeOf("#cite-x")).toBeNull();
    expect(citeOf("/task/x")).toBeNull();
  });
  it("finds the cited step and the task a turn means", () => {
    const a: StoryStep[] = [tool("[t1] a"), tool("[t2] b")];
    const b: StoryStep[] = [tool("[t1] x"), tool("[t2] y"), tool("[t3] z")];
    expect(citedStep(b, "t3")?.output).toBe("[t3] z");
    expect(citedStep(a, "t3")).toBeNull();
    expect(pickCitedTask([{ steps: a, report: "" }, { steps: b, report: "see [t2]" }], "t2")?.steps).toBe(b);
    expect(pickCitedTask([{ steps: a }, { steps: b }], "t3")?.steps).toBe(b);
    expect(pickCitedTask([], "t1")).toBeNull();
    expect(taskIdsIn('{"id":"t-2f2269621898"} and t-2f2269621898, t-abc')).toEqual(["t-2f2269621898"]);
  });
});
