// A task's 执行报告 (report.md) as Evidence draws it: whole Markdown however its citations sit (in a
// list, a table, a link's sentence, beside emphasis), each `[tN]` outside code a mark colored by how
// it was matched; and its 核验记录 drawn from the typed manifest, one closed line per step (decision
// D159). Drawn to text, so no browser is needed.
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { Markdown } from "../Markdown";
import type { EvidenceManifest } from "@/api/types";
import { Evidence, hoverStore } from "./Evidence";

const draw = (report: string, verifiedRefs: string[] = [], unknownRefs: string[] = [], manifest: EvidenceManifest | null = null) =>
  renderToStaticMarkup(createElement(Evidence, { report, manifest, verifiedRefs, unknownRefs, uncheckedChange: false }));

const step = (reference: string, over: Partial<EvidenceManifest["entries"][number]> = {}): EvidenceManifest["entries"][number] => ({
  reference,
  action: "command",
  tool: "bash",
  device: null,
  headline: "cargo test -p nypi-core",
  call: 'export PATH="$HOME/.cargo/bin:$PATH" && cd /work && cargo test -p nypi-core',
  output: "test result: ok. 12 passed",
  ok: true,
  durationMs: 268,
  ...over,
});

/** The marks drawn for `[tN]`: each one's text and whether it is verified, unknown, or neither. */
const marks = (html: string) =>
  [...html.matchAll(/<span tabindex="0" class="([^"]*)">(t\d+)<\/span>/g)].map(([, cls, id]) => [
    id,
    cls.includes("bg-warn/15") ? "unknown" : cls.includes("bg-ok/10") ? "verified" : "plain",
  ]);

describe("the 执行报告 beside the 核验记录", () => {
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

  it("draws the manifest's citations with the same marks, a line each, closed", () => {
    const manifest: EvidenceManifest = {
      entries: [step("t1"), step("t2", { action: "edit", tool: "edit", headline: "src/lib.rs (1 edit(s))", ok: false, durationMs: null })],
      runSteps: 5,
      fileChanges: 1,
      lastChange: "t2",
      checkedAfter: null,
    };
    const html = draw("ok [t1]", ["t1", "t2"], ["t7"], manifest);
    expect(marks(html)).toEqual([
      ["t1", "verified"],
      ["t2", "verified"],
      ["t1", "verified"],
      ["t2", "verified"],
      ["t7", "unknown"],
    ]);
    expect(html).toContain("核验记录");
    expect(html).toContain("系统独立采集");
    expect(html).toContain("执行报告");
    expect(html).toContain("命令");
    expect(html).toContain("编辑");
    expect(html).toContain("cargo test -p nypi-core");
    expect(html).toContain("✓ 268ms");
    expect(html).toContain("✗ 失败");
    expect(html).toContain("之后没有任何校验");
    expect(html).toContain("无对应的工具调用");
    // Closed: the call as written and what came back wait for a click.
    expect(html).not.toContain("export PATH");
    expect(html).not.toContain("test result: ok");
    expect(html).toContain('aria-expanded="false"');
    for (const english of ["Evidence Manifest", "Harness", "report.md", "Drawn by the harness"]) expect(html).not.toContain(english);
    expect(html).not.toContain("#cite-");
  });

  it("offers filters only when the list is long, and says when nothing was cited", () => {
    const few: EvidenceManifest = { entries: [step("t1")], runSteps: 1, fileChanges: 0, lastChange: null, checkedAfter: null };
    expect(draw("", ["t1"], [], few)).not.toContain("筛选核验记录");
    const many = { ...few, entries: Array.from({ length: 8 }, (_, i) => step(`t${i + 1}`)) };
    const html = draw("", [], [], many);
    expect(html).toContain("筛选核验记录");
    expect(html).toContain("全部");
    expect(html).toContain("改动");
    expect(html).toContain("异常");
    expect(draw("", [], [], { ...few, entries: [] })).toContain("执行报告没有引用任何工具调用");
    expect(draw("", [], [], null)).toContain("此任务没有核验记录");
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

describe("which [tN] is pointed at (hoverStore)", () => {
  it("tells its readers of a change once, and of no change at all", () => {
    const hover = hoverStore();
    const heard: (string | null)[] = [];
    const stop = hover.subscribe(() => heard.push(hover.get()));
    hover.set("t2");
    hover.set("t2");
    hover.set(null);
    hover.set(null);
    expect(heard).toEqual(["t2", null]);
    stop();
    hover.set("t3");
    expect(heard).toEqual(["t2", null]);
    expect(hover.get()).toBe("t3");
  });

  it("draws nothing lit on the server, wherever a mark stands", () => {
    const html = draw("See [t1].", ["t1"], [], { entries: [step("t1")], fileChanges: 0, runSteps: 1, lastChange: null, checkedAfter: null, oversizedSessionBytes: null } as unknown as EvidenceManifest);
    expect(html).not.toContain("on-fill bg-accent ring-1 ring-accent");
    expect(html).not.toContain("bg-accent/[0.08]");
  });
});
