// A worker's citations: tool steps by their [tN] mark or their place.
import { describe, expect, it } from "vitest";
import type { StoryStep } from "@/api/types";
import { CITE_TASKS_BATCH, CITE_TASKS_MAX, citedStep, citeOf, citedRefs, citesSurely, linkCitations, linkReferences, loadCitedTasks, pickCitedTask, stepRefs, stimulusTaskIds, taskIdsIn } from "./refs";
import { wikiHref } from "./wikilinks";

const tool = (output: string | null): StoryStep => ({ kind: "tool", at: "", callId: "", name: "read", summary: "", arguments: "", output, truncated: false, isError: false, durationMs: null, device: null });

describe("refs", () => {
  it("cites a tool step by its mark, else by its place", () => {
    const steps: StoryStep[] = [{ kind: "prompt", at: "", text: "", from: "" }, tool("[t1] fn main() {}"), tool("no mark"), tool("[t7] marked"), tool(null)];
    expect(stepRefs(steps)).toEqual([null, "t1", "t2", "t7", "t4"]);
  });
  it("finds citations", () => {
    expect(citedRefs("a [t1] b [t2] c [t1]")).toEqual(["t1", "t2"]);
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
  it("links citations beside wikilinks, never one inside a wikilink's label", () => {
    const plan = wikiHref("10-projects/site/plan");
    expect(linkReferences("[[10-projects/site/plan|[t1] report]] says so [t2].", true)).toBe(`[\\[t1\\] report](${plan}) says so [t2](#cite-t2).`);
    expect(linkReferences("[[10-projects/site/plan|report [t1]]][t3]", true)).toBe(`[report \\[t1\\]](${plan})[t3](#cite-t3)`);
    expect(linkReferences("[[t5]] and [[10-projects/site/plan|t1]]", true)).toBe(`[t5](${wikiHref("t5")}) and [t1](${plan})`);
    expect(linkReferences("[[10-projects/site/plan|the plan]] [t1]", false)).toBe(`[the plan](${plan}) [t1]`);
  });
  it("leaves code as written when both are linked", () => {
    const code = "`[[a|[t1]]]` and\n```\n[[b|[t2]]] [t3]\n```";
    expect(linkReferences(code, true)).toBe(code);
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

  it("takes a fast-lane task's verified ref over another task's report or step place", () => {
    const fast = { steps: [tool("[t1] built"), tool("[t2] tested")], report: null, verifiedRefs: ["t2"] };
    const other = { steps: [tool("[t1] x"), tool("[t2] y")], report: "also [t2]", verifiedRefs: [] };
    // The other task comes first, cites `[t2]` in its report, and has a step at t2: still the
    // fast-lane task's verified evidence wins.
    expect(pickCitedTask([other, fast], "t2")).toBe(fast);
    // Without verified evidence anywhere, the report decides, then the step's place.
    expect(pickCitedTask([{ ...fast, verifiedRefs: [] }, other], "t2")).toBe(other);
    expect(citesSurely(fast, "t2")).toBe(true);
    expect(citesSurely(fast, "t1")).toBe(false);
    // A report's mention alone is not sure: a later task's verified evidence may still outrank it.
    expect(citesSurely(other, "t2")).toBe(false);
  });
});

describe("the tasks a reply's citations are looked for in", () => {
  type T = { id: string; steps: StoryStep[]; report: string | null; verifiedRefs: string[] };
  const ids = Array.from({ length: 32 }, (_, i) => `t-${String(i + 1).padStart(6, "0")}`);
  /** Each task of `cites` cites its ref in its report and, unless `unverified`, in its evidence. */
  const reader = (cites: Record<string, string>, unverified: ReadonlySet<string> = new Set()) => {
    const asked: string[] = [];
    let inFlight = 0;
    let most = 0;
    const read = async (id: string): Promise<T | null> => {
      asked.push(id);
      inFlight += 1;
      most = Math.max(most, inFlight);
      await Promise.resolve();
      inFlight -= 1;
      if (id === "t-missing") throw new Error("404");
      return { id, steps: [], report: cites[id] ? `done [${cites[id]}]` : "", verifiedRefs: cites[id] && !unverified.has(id) ? [cites[id]] : [] };
    };
    return { read, asked, most: () => most };
  };

  it("names the stimulus's tasks once each, in order", () => {
    expect(stimulusTaskIds({ stimulus: { taskIds: ["t-b", "t-a", "t-b"] } })).toEqual(["t-b", "t-a"]);
    expect(stimulusTaskIds({ stimulus: null })).toEqual([]);
  });

  it("finds task #8 past the old cap of six, a batch at a time", async () => {
    const { read, asked, most } = reader({ [ids[7]]: "t3" });
    const loaded = new Map<string, T | null>();
    await loadCitedTasks(ids.slice(0, 10), "t3", read, loaded);
    expect(pickCitedTask([...loaded.values()].filter((t): t is T => !!t), "t3")?.id).toBe(ids[7]);
    // Two batches: never all ten at once, and nothing past the batch that held it.
    expect(asked).toEqual(ids.slice(0, 10));
    expect(most()).toBeLessThanOrEqual(CITE_TASKS_BATCH);
  });

  it("reads no further when an early task already cites it, and on for another citation", async () => {
    const { read, asked } = reader({ [ids[0]]: "t1", [ids[30]]: "t9" });
    const loaded = new Map<string, T | null>();
    await loadCitedTasks(ids, "t1", read, loaded);
    expect(asked).toHaveLength(CITE_TASKS_BATCH);
    // The reply's other citation reads on from where it stopped, not again from the top.
    await loadCitedTasks(ids, "t9", read, loaded);
    expect(new Set(asked).size).toBe(asked.length);
    expect(loaded.get(ids[30])?.id).toBe(ids[30]);
  });

  it("reads on past an early report that only names the ref, to a later fast-lane task whose evidence verified it", async () => {
    // Task #1's report mentions [t2] without its evidence verifying it; task #8 (batch 2) writes no
    // report but verified t2.
    const read = async (id: string): Promise<T | null> => {
      asked.push(id);
      await Promise.resolve();
      if (id === ids[0]) return { id, steps: [], report: "see [t2]", verifiedRefs: [] };
      if (id === ids[7]) return { id, steps: [], report: null, verifiedRefs: ["t2"] };
      return { id, steps: [], report: "", verifiedRefs: [] };
    };
    const asked: string[] = [];
    const loaded = new Map<string, T | null>();
    await loadCitedTasks(ids, "t2", read, loaded);
    // Batch 2 was read, and nothing past it once #8 verified the ref.
    expect(asked).toEqual(ids.slice(0, 2 * CITE_TASKS_BATCH));
    const tasks = [...loaded.values()].filter((t): t is T => !!t);
    expect(pickCitedTask(tasks, "t2")?.id).toBe(ids[7]);
  });

  it("falls back to a report's mention once every task is read and none verified the ref", async () => {
    const { read, asked } = reader({ [ids[0]]: "t2" }, new Set([ids[0]]));
    const loaded = new Map<string, T | null>();
    await loadCitedTasks(ids, "t2", read, loaded);
    expect(asked).toHaveLength(CITE_TASKS_MAX);
    expect(pickCitedTask([...loaded.values()].filter((t): t is T => !!t), "t2")?.id).toBe(ids[0]);
  });

  it("looks through up to 32 tasks, keeps one that does not read as nothing, and stops when aborted", async () => {
    const { read, asked } = reader({});
    const loaded = new Map<string, T | null>();
    await loadCitedTasks([...ids, "t-extra"], "t1", read, loaded);
    expect(asked).toHaveLength(CITE_TASKS_MAX);
    expect(asked).not.toContain("t-extra");
    const missing = reader({});
    const kept = new Map<string, T | null>();
    await loadCitedTasks(["t-missing", ids[0]], "t1", missing.read, kept);
    expect(kept.get("t-missing")).toBeNull();
    const stopped = reader({});
    await loadCitedTasks(ids, "t1", stopped.read, new Map(), () => true);
    expect(stopped.asked).toEqual([]);
  });
});
