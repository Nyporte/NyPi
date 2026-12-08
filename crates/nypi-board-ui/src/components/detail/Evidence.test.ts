// report.md as Evidence draws it: whole Markdown however its citations sit (in a list, a table, a
// link's sentence, beside emphasis), each `[tN]` outside code a mark colored by how it was matched.
// Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { Markdown } from "../Markdown";
import { Evidence } from "./Evidence";

const draw = (report: string, verifiedRefs: string[] = [], unknownRefs: string[] = [], manifest = "") =>
  renderToStaticMarkup(createElement(Evidence, { report, manifest, verifiedRefs, unknownRefs, uncheckedChange: false }));

/** The marks drawn for `[tN]`: each one's text and whether it is verified, unknown, or neither. */
const marks = (html: string) =>
  [...html.matchAll(/<span tabindex="0" class="([^"]*)">(t\d+)<\/span>/g)].map(([, cls, id]) => [
    id,
    cls.includes("bg-warn/15") ? "unknown" : cls.includes("bg-ok/10") ? "verified" : "plain",
  ]);

describe("report.md beside the Evidence Manifest", () => {
  it("keeps a cited list a list, with its emphasis, code, and links", () => {
    const html = draw(
      "Done:\n\n- *Built* the crate [t1]\n- ran `cargo test` [t2]\n1. see [the docs](https://example.com/docs) [t3]\n\n> quoted [t1]",
      ["t1", "t2", "t3"],
    );
    expect(html).toContain("<ul>");
    expect(html).toContain("<ol>");
    expect(html).toContain("<em>Built</em>");
    expect(html).toContain("<code>cargo test</code>");
    expect(html).toContain('<a href="https://example.com/docs" target="_blank" rel="noreferrer noopener">the docs</a>');
    expect(html).toContain("<blockquote>");
    expect(html).not.toContain("- *Built*");
    expect(marks(html)).toEqual([
      ["t1", "verified"],
      ["t2", "verified"],
      ["t3", "verified"],
      ["t1", "verified"],
    ]);
  });

  it("marks citations in a table and a heading, amber when they match nothing", () => {
    const html = draw("## Result [t2]\n\n| step | proof |\n| --- | --- |\n| build | [t1] |\n| test | [t9] |", ["t1", "t2"], ["t9"]);
    expect(html).toContain("<table");
    expect(html).toContain("<h2>");
    expect(html).not.toContain("| --- |");
    expect(marks(html)).toEqual([
      ["t2", "verified"],
      ["t1", "verified"],
      ["t9", "unknown"],
    ]);
  });

  it("leaves a citation inside code as written", () => {
    const html = draw("Run `grep [t4]` then:\n\n```\necho [t5]\n```\n\nand [t6].");
    expect(html).toContain("<code>grep [t4]</code>");
    expect(html).toContain("echo [t5]");
    expect(marks(html)).toEqual([["t6", "plain"]]);
  });

  it("draws the manifest's citations with the same marks", () => {
    const html = draw("ok [t1]", ["t1"], [], "# Evidence\n- [t1] bash: cargo test\n- [t7] matches no tool result");
    expect(marks(html)).toEqual([
      ["t1", "verified"],
      ["t1", "verified"],
      ["t7", "plain"],
    ]);
    expect(html).not.toContain("#cite-");
  });
});

describe("Markdown's own citation marks", () => {
  it("are drawn by the reader's component when it gives one", () => {
    const Mark = ({ id }: { id: string }) => createElement("mark", null, id);
    const html = renderToStaticMarkup(createElement(Markdown, { text: "- one [t1]\n- two [t2]", cite: Mark }));
    expect(html).toContain("<li>one <mark>t1</mark></li>");
    expect(html).toContain("<li>two <mark>t2</mark></li>");
  });

  it("stay text when the reader asks for none", () => {
    const html = renderToStaticMarkup(createElement(Markdown, { text: "plain [t1]" }));
    expect(html).toContain("plain [t1]");
    expect(html).not.toContain("<button");
  });
});
