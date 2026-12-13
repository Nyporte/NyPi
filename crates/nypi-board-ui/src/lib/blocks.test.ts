import { describe, expect, it } from "vitest";
import { BlockScanner, blocksOf } from "./blocks";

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

describe("blocksOf's edge cases", () => {
  it("keeps blank lines, trailing line breaks, and leading blank lines where they were", () => {
    expect(blocksOf("\n\nA")).toEqual([{ at: 0, text: "\n\n" }, { at: 2, text: "A" }]);
    expect(blocksOf("A\n\n\n\nB\n")).toEqual([{ at: 0, text: "A\n\n\n\n" }, { at: 5, text: "B\n" }]);
    expect(blocksOf("A\n\n")).toEqual([{ at: 0, text: "A\n\n" }]);
    expect(blocksOf("A\n  \t\nB").map((b) => b.text)).toEqual(["A\n  \t\n", "B"]);
  });

  it("opens and closes fences of backticks and tildes, each only by its own kind", () => {
    // A tilde fence holding a backtick one: the blank line inside stays in it.
    expect(blocksOf("~~~\n```\n\n~~~\n\nAfter").map((b) => b.text)).toEqual(["~~~\n```\n\n~~~\n\n", "After"]);
    // A backtick fence is not closed by a shorter one, nor by tildes.
    expect(blocksOf("````\n```\n~~~~\n\nstill\n````\n\nAfter").map((b) => b.text)).toEqual(["````\n```\n~~~~\n\nstill\n````\n\n", "After"]);
    // A fence indented by up to three spaces counts; by four it is code text.
    expect(blocksOf("   ```\n\nx\n   ```\n\nAfter").pop()?.text).toBe("After");
    expect(blocksOf("    ```\n\nx").map((b) => b.text)).toEqual(["    ```\n\n", "x"]);
  });

  it("never splits a fence left open, however long", () => {
    expect(blocksOf("```rust\nfn a() {}\n\n\nfn b() {}\n\n")).toHaveLength(1);
  });
});

describe("BlockScanner, as a reply streams in", () => {
  const replies = [
    "First paragraph.\n\nSecond, with `code`.\n\n```ts\nconst a = 1;\n\nconst b = 2;\n```\n\n- one\n- two\n\nLast words",
    "~~~\n```\n\n~~~\n\n````\n```\n\n````\nAfter\n\n\n",
    "\n\n# Title\n\nBody   \n\n  \n\n> quote\n\n",
  ];

  it("gives the same blocks as reading the whole text, however the text arrives", () => {
    for (const reply of replies) {
      for (const step of [1, 2, 3, 7, 13]) {
        const scanner = new BlockScanner();
        for (let end = 0; end <= reply.length; end += step) {
          const text = reply.slice(0, end);
          expect(scanner.blocks(text)).toEqual(blocksOf(text));
        }
        expect(scanner.blocks(reply)).toEqual(blocksOf(reply));
      }
    }
  });

  it("keeps a finished block as the very object it gave before, and reads afresh a text that does not go on", () => {
    const scanner = new BlockScanner();
    // A block is finished once a whole line after it began the next one.
    const early = scanner.blocks("One.\n\nTwo,\n");
    const later = scanner.blocks("One.\n\nTwo,\nlonger.\n\nThree");
    expect(later[0]).toBe(early[0]);
    expect(later.map((b) => b.text).join("")).toBe("One.\n\nTwo,\nlonger.\n\nThree");
    // Another reply in the same place: read from the top.
    expect(scanner.blocks("Other.\n\nText")).toEqual(blocksOf("Other.\n\nText"));
    expect(scanner.blocks("")).toEqual([]);
  });
});
