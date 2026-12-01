// Old addresses keep working: each goes where it lives now.
import { describe, expect, it } from "vitest";
import { isBoardPath, legacyRedirect, traceListQuery, withoutKeys } from "./routes";

describe("legacyRedirect", () => {
  it.each([
    ["/chat", "", "/"],
    ["/vault", "", "/brain?tab=vault"],
    ["/vault", "?goal=g-1", "/work?tab=goals&goal=g-1"],
    ["/notes", "?path=10-projects/site/plan.md", "/brain?tab=vault&path=10-projects%2Fsite%2Fplan.md"],
    ["/notes", "", "/brain?tab=vault"],
    ["/principal", "", "/traces"],
    ["/activity", "?view=plans", "/traces"],
    ["/devices", "", "/health?tab=devices"],
    ["/system", "", "/health?tab=system"],
    ["/chat/", "", "/"],
  ])("%s%s → %s", (path, search, to) => {
    expect(legacyRedirect(path, search)).toBe(to);
  });
  it("leaves current addresses alone", () => {
    for (const p of ["/", "/traces", "/trace/t-1", "/work", "/task/x", "/activation/a-1", "/brain", "/health", "/settings"]) {
      expect(legacyRedirect(p, "")).toBeNull();
    }
  });
});

describe("addresses that keep a list's filters", () => {
  it("drops only the keys of one subject", () => {
    expect(withoutKeys("?span=s-1&anomaly=error&q=deploy", ["span"])).toBe("?anomaly=error&q=deploy");
    expect(withoutKeys("?span=s-1", ["span"])).toBe("");
  });
  it("combines a status or anomaly with an origin", () => {
    const q = traceListQuery(new URLSearchParams("anomaly=error&origin=user&q=%20tests%20&tab=raw"), 200);
    expect(q).toBe("hours=168&limit=200&anomaly=error&origin=user&q=tests");
    expect(traceListQuery(new URLSearchParams("hours=24"), 400)).toBe("hours=24&limit=400");
  });
});

describe("isBoardPath", () => {
  it("routes the board's own paths in place, and never a protocol-relative address", () => {
    expect(isBoardPath("/task/t-1")).toBe(true);
    expect(isBoardPath("/?approval=a-1")).toBe(true);
    expect(isBoardPath("//evil.example.com/x")).toBe(false);
    expect(isBoardPath("/\\evil.example.com/x")).toBe(false);
    expect(isBoardPath("https://example.com/")).toBe(false);
    expect(isBoardPath("relative/path")).toBe(false);
    expect(isBoardPath(undefined)).toBe(false);
    expect(isBoardPath("")).toBe(false);
  });
});
