// A list's place, kept per list and given back only to the list showing what it showed.
import { describe, expect, it } from "vitest";
import { keepScroll, recallScroll } from "./scroll";

function storage() {
  const items = new Map<string, string>();
  return { getItem: (k: string) => items.get(k) ?? null, setItem: (k: string, v: string) => void items.set(k, v) };
}

describe("scroll memory", () => {
  it("gives a list its place back for the same filters only", () => {
    const kept = storage();
    expect(recallScroll("traces", "a", kept)).toBeNull();
    keepScroll("traces", 120.4, "a", kept);
    expect(recallScroll("traces", "a", kept)).toBe(120);
    expect(recallScroll("traces", "b", kept)).toBeNull();
    keepScroll("traces", 40, "b", kept);
    expect(recallScroll("traces", "a", kept)).toBeNull();
    expect(recallScroll("traces", "b", kept)).toBe(40);
  });

  it("keeps each list apart, and reads nothing from what it cannot parse or reach", () => {
    const kept = storage();
    keepScroll("vault", 300, "", kept);
    expect(recallScroll("vault", "", kept)).toBe(300);
    expect(recallScroll("traces", "", kept)).toBeNull();
    kept.setItem("nypi.scroll.vault", "{not json");
    expect(recallScroll("vault", "", kept)).toBeNull();
    expect(recallScroll("vault", "", null)).toBeNull();
    expect(() => keepScroll("vault", 1, "", null)).not.toThrow();
  });
});
