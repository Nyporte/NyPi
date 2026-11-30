import { describe, expect, it } from "vitest";
import { exitPending } from "./presence";
import { progressOf, type Progress } from "./useProgressive";

/** What a list draws through a run of renders with these counts, with an idle step between each. */
function drawn(counts: number[], chunk = 10, first = 20): number[] {
  let state: Progress | null = null;
  const out: number[] = [];
  for (const count of counts) {
    state = progressOf(state, count, 0, chunk, first, "k");
    out.push(Math.min(count, state.shown));
    // An idle moment, as the hook's effect takes it.
    if (state.shown < count) state = { ...state, shown: Math.min(state.count, state.shown + chunk) };
  }
  return out;
}

describe("a list drawn a part at a time", () => {
  it("draws the first items at once and the rest a chunk at a time", () => {
    expect(drawn([55, 55, 55, 55])).toEqual([20, 30, 40, 50]);
  });

  it("draws an item appended after it caught up in the same render, never one short", () => {
    // Between twenty and two hundred turns (the Live view): caught up at 55, then a turn a time.
    const counts = [55, 55, 55, 55, 55, 56, 57, 58];
    expect(drawn(counts)).toEqual([20, 30, 40, 50, 55, 56, 57, 58]);
    // A short list that grows past its first chunk.
    expect(drawn([15, 21, 22])).toEqual([15, 21, 22]);
  });

  it("still draws a large jump a part at a time", () => {
    expect(drawn([0, 300, 300])).toEqual([0, 20, 30]);
    expect(drawn([55, 55, 55, 55, 55, 200])).toEqual([20, 30, 40, 50, 55, 55]);
  });

  it("starts again from the top for another subject, and draws a linked item at once", () => {
    const caught = progressOf({ key: "a", shown: 80, count: 80 }, 81, 0, 10, 20, "b");
    expect(caught.shown).toBe(20);
    expect(progressOf(null, 300, 149, 10, 20, "a").shown).toBe(150);
  });

  it("keeps its state object when nothing changed, so rendering settles", () => {
    const state = progressOf(null, 5, 0, 10, 20, "a");
    expect(progressOf(state, 5, 0, 10, 20, "a")).toBe(state);
  });
});

describe("presence", () => {
  it("sets a timer only for a closed thing still kept for its way out", () => {
    expect(exitPending(false, false)).toBe(false);
    expect(exitPending(true, true)).toBe(false);
    expect(exitPending(false, true)).toBe(true);
  });
});
