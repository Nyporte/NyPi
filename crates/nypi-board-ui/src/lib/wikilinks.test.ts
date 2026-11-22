// `[[wikilinks]]` become Vault links outside code, and resolve to notes by path or by name.
import { describe, expect, it } from "vitest";
import { linkWikilinks, resolveWikilink, wikiHref } from "./wikilinks";

describe("wikilinks", () => {
  it("turns a wikilink into a Markdown link to the Vault", () => {
    expect(linkWikilinks("see [[plan]] now")).toBe(`see [plan](${wikiHref("plan")}) now`);
    expect(linkWikilinks("[[10-projects/site/plan|the plan]]")).toBe(`[the plan](${wikiHref("10-projects/site/plan")})`);
  });
  it("leaves code alone", () => {
    const text = "`[[x]]` and\n```\n[[y]]\n```\n[[z]]";
    const out = linkWikilinks(text);
    expect(out).toContain("`[[x]]`");
    expect(out).toContain("[[y]]");
    expect(out).toContain(`[z](${wikiHref("z")})`);
  });
  it("resolves by path, by path without .md, and by name", () => {
    const paths = ["10-projects/site/plan.md", "30-entities/host.example.com.md", "00-inbox/welcome.md"];
    expect(resolveWikilink("10-projects/site/plan.md", paths)).toBe(paths[0]);
    expect(resolveWikilink("10-projects/site/plan", paths)).toBe(paths[0]);
    expect(resolveWikilink("site/plan", paths)).toBe(paths[0]);
    expect(resolveWikilink("Welcome", paths)).toBe(paths[2]);
    expect(resolveWikilink("host.example.com", paths)).toBe(paths[1]);
    expect(resolveWikilink("nowhere", paths)).toBeNull();
  });
});
