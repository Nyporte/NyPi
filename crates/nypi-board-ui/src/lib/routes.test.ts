// Old addresses keep working: each goes where it lives now.
import { describe, expect, it } from "vitest";
import { legacyRedirect } from "./routes";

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
