// Old addresses keep working: each goes where it lives now.
import { describe, expect, it } from "vitest";
import { isBoardPath, legacyRedirect, linkKind, pageParams, tabOf, traceListQuery, withParam, withoutKeys } from "./routes";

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
    ["/system", "", "/health"],
    ["/chat/", "", "/"],
    ["/chat", "?turn=c-1", "/?turn=c-1"],
    ["/chat", "?approval=a-1", "/?approval=a-1"],
    ["/chat/", "?join=ABCD-1234", "/?join=ABCD-1234"],
    ["/vault", "?path=20-areas/a%20%26%20b.md", "/brain?tab=vault&path=20-areas%2Fa%20%26%20b.md"],
    ["/vault", "?goal=g-1&path=x.md", "/work?tab=goals&goal=g-1"],
    ["/notes", "?goal=g-1&path=x.md", "/brain?tab=vault&path=x.md"],
    ["/activity", "", "/traces?tab=raw"],
    ["/activity", "?kind=alert", "/traces?tab=raw&kind=alert"],
    ["/activity", "?kind=task&q=a%26b%20c&hours=168", "/traces?tab=raw&kind=task&eq=a%26b+c&ehours=168"],
    // The Global Duty Review's tab, by the id it had before decision D149.
    ["/brain", "?tab=dmn", "/brain?tab=review"],
    ["/brain/", "?tab=dmn", "/brain?tab=review"],
  ])("%s%s → %s", (path, search, to) => {
    expect(legacyRedirect(path, search)).toBe(to);
  });
  it("never carries the board's token on", () => {
    expect(legacyRedirect("/chat", "?token=secret&turn=c-1")).toBe("/?turn=c-1");
    expect(legacyRedirect("/chat", "?token=secret")).toBe("/");
    expect(legacyRedirect("/activity", "?token=secret&kind=task")).toBe("/traces?tab=raw&kind=task");
    expect(legacyRedirect("/brain", "?token=secret&tab=dmn")).toBe("/brain?tab=review");
  });
  it("leaves current addresses alone", () => {
    for (const p of ["/", "/traces", "/trace/t-1", "/work", "/task/x", "/activation/a-1", "/brain", "/health", "/settings"]) {
      expect(legacyRedirect(p, "")).toBeNull();
    }
    for (const tab of ["review", "vault", "memory", "assets"]) expect(legacyRedirect("/brain", `?tab=${tab}`)).toBeNull();
    expect(legacyRedirect("/brain", "?tab=vault&path=dmn")).toBeNull();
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

describe("tabOf", () => {
  const health = ["economics", "tools", "reliability", "outbox", "devices"];
  it("opens the tab an address names, and the first when it names none", () => {
    expect(tabOf("devices", health)).toBe("devices");
    expect(tabOf(null, health)).toBe("economics");
  });
  it("opens the first for a tab the view no longer has, as the System Map's", () => {
    expect(tabOf("system", health)).toBe("economics");
    expect(tabOf("", health)).toBe("economics");
    expect(tabOf("Devices", health)).toBe("economics");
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

describe("linkKind", () => {
  it("tells a link of the board, within the page, outside, and one emptied by the sanitizer apart", () => {
    expect(linkKind("/task/t-1")).toBe("board");
    expect(linkKind("#user-content-fn-1")).toBe("fragment");
    expect(linkKind("https://example.com/#top")).toBe("outside");
    expect(linkKind("//example.com/x")).toBe("outside");
    expect(linkKind("mailto:user@example.com")).toBe("outside");
    for (const none of ["", " ", null, undefined]) expect(linkKind(none)).toBe("none");
  });
});

describe("pageParams", () => {
  it("never carries the board's token on to the next address", () => {
    const next = pageParams("?q=tests&token=secret&origin=user");
    next.set("anomaly", "error");
    expect(next.toString()).toBe("q=tests&origin=user&anomaly=error");
    expect(withoutKeys("?token=secret&span=s-1", ["span"])).toBe("");
    expect(traceListQuery(new URLSearchParams("token=secret&q=a"), 10)).toBe("hours=168&limit=10&q=a");
  });
  it("leaves the parameters it was given as they were", () => {
    const params = new URLSearchParams("token=secret&q=a");
    pageParams(params).delete("q");
    expect(params.toString()).toBe("token=secret&q=a");
  });
});

describe("withParam", () => {
  it("sets a filter, takes an empty one off, and never keeps the token", () => {
    expect(withParam("?token=secret&kind=task", "eq", "a b").toString()).toBe("kind=task&eq=a+b");
    expect(withParam("?kind=task&eq=x", "eq", "").toString()).toBe("kind=task");
    expect(withParam(new URLSearchParams("q=old"), "q", "new").toString()).toBe("q=new");
  });
});
