// Settings offers the models with a key, and always the one chosen.
import { describe, expect, it } from "vitest";
import type { ModelChoice } from "@/api/types";
import { byProvider, modelLabel, offered } from "./models";

const m = (reference: string, provider: string, ready: boolean): ModelChoice => ({ reference, name: reference, provider, ready, reasoning: false, contextWindow: 0 });

describe("models", () => {
  it("offers the chosen model even without a key", () => {
    const catalog = [m("a/one", "a", true), m("b/two", "b", false)];
    const refs = (l: ModelChoice[]) => l.map((x) => x.reference);
    expect(refs(offered(catalog, false, null))).toEqual(["a/one"]);
    expect(refs(offered(catalog, false, "b/two"))).toEqual(["a/one", "b/two"]);
    expect(refs(offered(catalog, true, null))).toEqual(["a/one", "b/two"]);
    expect(refs(offered(catalog, false, "c/gone"))).toEqual(["c/gone", "a/one"]);
    expect(modelLabel(offered(catalog, false, "c/gone")[0])).toContain("not known");
    expect(modelLabel(catalog[1])).toMatch(/no key$/);
  });
  it("groups by provider in order", () => {
    expect(byProvider([m("a/1", "a", true), m("b/1", "b", true), m("a/2", "a", true)]).map(([p, l]) => [p, l.length])).toEqual([
      ["a", 2],
      ["b", 1],
    ]);
  });
});
