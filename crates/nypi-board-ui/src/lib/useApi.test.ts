// When a kept answer belongs to an address asked for before (`useApi`'s `stale`).
import { describe, expect, it } from "vitest";
import { isStale } from "./useApi";

const base = { keep: true, path: "/api/x?q=b", hasData: true, shownFor: "/api/x?q=a", settledFor: "/api/x?q=a", loading: true };

describe("isStale", () => {
  it("dims another address's answer while the new one is read", () => {
    expect(isStale(base)).toBe(true);
    // The render the address changed in, before its read began.
    expect(isStale({ ...base, loading: false })).toBe(true);
  });

  it("never for a poll or a read again of the address shown", () => {
    expect(isStale({ ...base, shownFor: base.path, settledFor: base.path })).toBe(false);
    expect(isStale({ ...base, shownFor: base.path, settledFor: base.path, loading: false })).toBe(false);
  });

  it("ends when the new address's read failed, and starts again on its retry", () => {
    expect(isStale({ ...base, settledFor: base.path, loading: false })).toBe(false);
    expect(isStale({ ...base, settledFor: base.path, loading: true })).toBe(true);
  });

  it("never without keep, without an answer shown, or without an address", () => {
    expect(isStale({ ...base, keep: false })).toBe(false);
    expect(isStale({ ...base, hasData: false })).toBe(false);
    expect(isStale({ ...base, path: null })).toBe(false);
  });
});
