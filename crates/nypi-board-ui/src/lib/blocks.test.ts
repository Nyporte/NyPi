import { describe, expect, it } from "vitest";
import { blocksOf } from "./blocks";

describe("blocksOf", () => {
  it("splits after each blank line, keeping where each block starts", () => {
    expect(blocksOf("One.\n\nTwo is still")).toEqual([
      { at: 0, text: "One.\n\n" },
      { at: 6, text: "Two is still" },
    ]);
    expect(blocksOf("Just one")).toEqual([{ at: 0, text: "Just one" }]);
    expect(blocksOf("")).toEqual([]);
  });

  it("never splits inside a code fence", () => {
    const text = "Intro\n\n```\na\n\nb";
    expect(blocksOf(text).map((b) => b.text)).toEqual(["Intro\n\n", "```\na\n\nb"]);
    expect(blocksOf(`${text}\n\`\`\`\n\nAfter`).pop()).toEqual({ at: 21, text: "After" });
  });

  it("closes a fence only with a marker of its kind, at least as long", () => {
    const text = "````\n```\n\nstill code\n````\n\nAfter";
    expect(blocksOf(text).map((b) => b.text)).toEqual(["````\n```\n\nstill code\n````\n\n", "After"]);
    expect(blocksOf("~~~\n```\n\nx").length).toBe(1);
  });

  it("keeps a finished block's start as the reply grows, so it keeps its key", () => {
    const early = blocksOf("First paragraph.\n\nSecond");
    const later = blocksOf("First paragraph.\n\nSecond, longer now.\n\nThird");
    expect(later[0]).toEqual(early[0]);
    expect(later[1].at).toBe(early[1].at);
    // Joined again, the blocks are the text.
    expect(later.map((b) => b.text).join("")).toBe("First paragraph.\n\nSecond, longer now.\n\nThird");
  });
});
