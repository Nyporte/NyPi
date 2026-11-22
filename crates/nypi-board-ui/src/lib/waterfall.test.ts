// Waterfall geometry: bars on a shared axis, instants as marks, round ticks.
import { describe, expect, it } from "vitest";
import { axisSpan, barFor, ticks, visibleSpans } from "./waterfall";

describe("waterfall", () => {
  it("places a bar by its start and length", () => {
    expect(barFor(250, 500, 1000)).toEqual({ left: 25, width: 50, instant: false });
  });
  it("draws a step too short to see as a mark of minimum width", () => {
    const bar = barFor(500, 1, 100_000);
    expect(bar.instant).toBe(true);
    expect(bar.width).toBeCloseTo(0.6);
  });
  it("never runs past the axis", () => {
    const bar = barFor(990, 500, 1000);
    expect(bar.left + bar.width).toBeLessThanOrEqual(100);
  });
  it("the axis covers the longest span and the trace", () => {
    expect(axisSpan([{ startMs: 100, durationMs: 900 }], 500)).toBe(1000);
    expect(axisSpan([], 0)).toBe(1);
  });
  it("ticks at a round step from zero", () => {
    expect(ticks(1000, 5)).toEqual([0, 200, 400, 600, 800, 1000]);
    expect(ticks(95_000_000, 5)[1]).toBe(21_600_000);
  });
  it("folds a span's descendants and counts what is under each", () => {
    const spans = [
      { id: "a", parentId: null },
      { id: "b", parentId: "a" },
      { id: "c", parentId: "b" },
      { id: "d", parentId: "a" },
      { id: "e", parentId: null },
      { id: "f", parentId: "missing" },
    ];
    const ids = (folded: string[]) => visibleSpans(spans, new Set(folded)).map((v) => v.span.id);
    expect(ids([])).toEqual(["a", "b", "c", "d", "e", "f"]);
    expect(ids(["b"])).toEqual(["a", "b", "d", "e", "f"]);
    expect(ids(["a"])).toEqual(["a", "e", "f"]);
    expect(visibleSpans(spans, new Set()).map((v) => v.under)).toEqual([3, 1, 0, 0, 0, 0]);
  });
});
