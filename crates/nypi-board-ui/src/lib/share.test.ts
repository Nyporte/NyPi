// Keeping unchanged items as the same objects, compared field by field.
import { describe, expect, it } from "vitest";
import { same, shareById, shareList } from "./share";

describe("same", () => {
  it("compares the board's JSON values field by field", () => {
    expect(same({ a: 1, b: [1, { c: "x" }] }, { b: [1, { c: "x" }], a: 1 })).toBe(true);
    expect(same({ a: 1, b: [1, { c: "x" }] }, { a: 1, b: [1, { c: "y" }] })).toBe(false);
    expect(same([1, 2], [1, 2, 3])).toBe(false);
    expect(same({ a: null }, { a: null })).toBe(true);
    expect(same({ a: null }, {})).toBe(false);
    expect(same([], {})).toBe(false);
    expect(same("1", 1)).toBe(false);
  });

  it("reads a field left out as one sent empty of a value", () => {
    expect(same({ a: 1, b: undefined }, { a: 1 })).toBe(true);
    expect(same({ a: 1 }, { a: 1, b: 2 })).toBe(false);
  });
});

describe("shareList", () => {
  it("keeps what did not change as the same objects", () => {
    const a = [{ k: 1 }, { k: 2 }];
    expect(shareList(a, [{ k: 1 }, { k: 2 }])).toBe(a);
    const grown = shareList(a, [{ k: 1 }, { k: 2 }, { k: 3 }]);
    expect(grown).not.toBe(a);
    expect(grown[0]).toBe(a[0]);
    expect(grown[1]).toBe(a[1]);
  });
});

describe("shareById", () => {
  it("keeps an unchanged item by its id wherever it moved", () => {
    const a = [
      { id: "p1", step: "idle" },
      { id: "p2", step: "tool" },
    ];
    expect(shareById(a, [{ id: "p1", step: "idle" }, { id: "p2", step: "tool" }], (p) => p.id)).toBe(a);
    const moved = shareById(a, [{ id: "p2", step: "tool" }, { id: "p3", step: "idle" }, { id: "p1", step: "writing" }], (p) => p.id);
    expect(moved[0]).toBe(a[1]);
    expect(moved[2]).not.toBe(a[0]);
    expect(moved[2].step).toBe("writing");
  });
});
