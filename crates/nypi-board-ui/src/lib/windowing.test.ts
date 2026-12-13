// A long list drawn only where it can be seen: which rows meet the view, the room kept for the rest
// so the list is as tall as it is whole, and where the view must go to show a row not drawn.
import { describe, expect, it } from "vitest";
import { kindsToMeasure, offsetsOf, topToShow, windowOf } from "./windowing";

describe("where rows stand (offsetsOf)", () => {
  it("adds the heights up, the last being the list's height", () => {
    expect(offsetsOf([10, 20, 30])).toEqual([0, 10, 30, 60]);
    expect(offsetsOf([])).toEqual([0]);
  });
});

describe("the rows to draw (windowOf)", () => {
  const rows = offsetsOf(Array.from({ length: 1000 }, () => 50));

  it("draws the rows that meet the view and its margin, keeping room for the others", () => {
    const span = windowOf(rows, 10_000, 500, 100);
    // From 9,900 to 10,600: rows 198 to 211.
    expect(span).toEqual({ start: 198, end: 212, before: 9_900, after: 50_000 - 212 * 50 });
    // Drawn and kept, the list is as tall as it is whole.
    expect(span.before + (span.end - span.start) * 50 + span.after).toBe(50_000);
  });

  it("starts at the top and stops at the bottom", () => {
    expect(windowOf(rows, 0, 400, 100)).toEqual({ start: 0, end: 10, before: 0, after: 49_500 });
    const bottom = windowOf(rows, 49_600, 400, 100);
    expect(bottom.end).toBe(1000);
    expect(bottom.after).toBe(0);
    // Scrolled past the end (a list that just shrank): the last row is still drawn.
    expect(windowOf(rows, 80_000, 400, 0)).toEqual({ start: 999, end: 1000, before: 49_950, after: 0 });
  });

  it("works with rows of several heights, and with none", () => {
    const mixed = offsetsOf([28, 30, 32, 32, 44, 32]);
    expect(windowOf(mixed, 60, 40, 0)).toEqual({ start: 2, end: 4, before: 58, after: 76 });
    expect(windowOf(offsetsOf([]), 0, 400, 100)).toEqual({ start: 0, end: 0, before: 0, after: 0 });
  });
});

describe("leading the view to a row not drawn (topToShow)", () => {
  const rows = offsetsOf(Array.from({ length: 100 }, () => 40));
  it("brings a row above the view to its top, one below to its bottom, and leaves one in view", () => {
    expect(topToShow(rows, 10, 2_000, 400)).toBe(400);
    expect(topToShow(rows, 80, 0, 400)).toBe(80 * 40 + 40 - 400);
    expect(topToShow(rows, 52, 2_000, 400)).toBeNull();
    expect(topToShow(rows, -1, 0, 400)).toBeNull();
    expect(topToShow(rows, 100, 0, 400)).toBeNull();
  });
});

describe("the kinds still to measure (kindsToMeasure)", () => {
  const kinds = ["folderFirst", "note", "note", "group", "note", "folder", "note"] as const;
  it("names each kind drawn and not yet measured once, in the order drawn", () => {
    expect(kindsToMeasure(kinds, 0, kinds.length, new Set())).toEqual(["folderFirst", "note", "group", "folder"]);
    expect(kindsToMeasure(kinds, 1, 4, new Set())).toEqual(["note", "group"]);
  });
  it("names none once every kind drawn is measured, so scrolling reads nothing of the page", () => {
    const all = new Set<(typeof kinds)[number]>(["folderFirst", "note", "group", "folder"]);
    expect(kindsToMeasure(kinds, 0, kinds.length, all)).toEqual([]);
    // A kind not drawn waits for a row of it to be drawn, rather than being looked for.
    expect(kindsToMeasure(kinds, 1, 3, new Set(["note"] as const))).toEqual([]);
    expect(kindsToMeasure(kinds, 4, 7, new Set(["note"] as const))).toEqual(["folder"]);
  });
  it("keeps inside the list", () => {
    expect(kindsToMeasure(kinds, -3, 2, new Set())).toEqual(["folderFirst", "note"]);
    expect(kindsToMeasure(kinds, 6, 50, new Set())).toEqual(["note"]);
    expect(kindsToMeasure([], 0, 10, new Set())).toEqual([]);
  });
});
