import { describe, expect, it } from "vitest";
import { blocksOf, cutAt, endHandover, LAG_S, MAX_CPS, noteShown, startPace, stepPace, takeHandover, wordEnd } from "./pace";

/** Text arriving in bursts of `burst` characters every `every` ms, revealed at 60 frames a second. */
function run(burst: number, every: number, seconds: number, doneAt = Infinity) {
  let pace = startPace(0, 0);
  let length = 0;
  const steps: number[] = [];
  for (let frame = 1; frame <= seconds * 60; frame += 1) {
    const at = (frame * 1000) / 60;
    if (at < doneAt && Math.floor(at / every) > Math.floor((at - 1000 / 60) / every)) length += burst;
    const before = pace.shown;
    pace = stepPace(pace, length, at, 1 / 60, at >= doneAt);
    steps.push(pace.shown - before);
  }
  return { pace, length, steps };
}

describe("stepPace", () => {
  it("reveals a model's bursts evenly, a little behind them", () => {
    // 20 characters every half second: 40 a second, slower than reading pace, in lumps.
    const { pace, length, steps } = run(20, 500, 6);
    const late = steps.slice(-120);
    const mean = late.reduce((a, b) => a + b, 0) / late.length;
    expect(mean * 60).toBeGreaterThan(30);
    expect(mean * 60).toBeLessThan(55);
    // No frame shows more than a few times the average: no lumps.
    expect(Math.max(...late)).toBeLessThan(mean * 3);
    expect(length - pace.shown).toBeLessThan(40 * (LAG_S + 0.6));
  });

  it("holds a fast model to a reading pace, letting it run only so far ahead", () => {
    // 120 characters a second, faster than the reading pace.
    const { pace, length, steps } = run(60, 500, 8);
    const late = steps.slice(-60);
    const mean = (late.reduce((a, b) => a + b, 0) / late.length) * 60;
    expect(mean).toBeGreaterThan(MAX_CPS * 0.9);
    expect(length - pace.shown).toBeLessThan(120 * 2.5 + 60);
  });

  it("drains what is left soon after the text is whole", () => {
    const { pace, length } = run(60, 500, 5, 3000);
    expect(pace.shown).toBe(length);
  });

  it("skips ahead when far behind instead of playing it back", () => {
    const pace = stepPace(startPace(0, 0), 10_000, 16, 1 / 60, false);
    expect(pace.shown).toBeGreaterThan(9_000);
  });
});

describe("blocksOf", () => {
  it("parts the blocks, each with where it starts", () => {
    expect(blocksOf("One.\n\nTwo is still")).toEqual([
      { at: 0, text: "One.\n\n" },
      { at: 6, text: "Two is still" },
    ]);
    expect(blocksOf("Just one")).toEqual([{ at: 0, text: "Just one" }]);
  });

  it("never splits inside a code fence", () => {
    const text = "Intro\n\n```\na\n\nb";
    expect(blocksOf(text).map((b) => b.text)).toEqual(["Intro\n\n", "```\na\n\nb"]);
    expect(blocksOf(`${text}\n\`\`\`\n\nAfter`).pop()).toEqual({ at: 21, text: "After" });
  });
});

describe("wordEnd", () => {
  it("shows whole words only", () => {
    expect(wordEnd("Hello there world", 8)).toBe(6);
    expect(wordEnd("Hello there world", 17)).toBe(17);
  });
});

describe("cutAt and the handover", () => {
  it("never cuts a surrogate pair", () => {
    expect(cutAt("a😀b", 2)).toBe("a");
  });

  it("lets a turn's record go on from where its reply's stream left off, until that is over", () => {
    noteShown("turn-1", "Hello there, this is");
    expect(takeHandover("turn-1", "Hello there, this is the whole reply.")).toBe(20);
    expect(takeHandover("turn-1", "Hello there, this is the whole reply.")).toBe(20);
    endHandover("turn-1");
    expect(takeHandover("turn-1", "Hello there, this is the whole reply.")).toBeNull();
    noteShown("turn-2", "Something else");
    expect(takeHandover("turn-2", "Hello there")).toBeNull();
  });

  it("hands over by the turn's id, not by time or by which reply wrote last", () => {
    // A reply and its lookup written one after the other: each record takes its own.
    noteShown("turn-a", "The reply so");
    noteShown("turn-b", "The lookup so");
    expect(takeHandover("turn-a", "The reply so far, whole.")).toBe(12);
    expect(takeHandover("turn-b", "The lookup so far, whole.")).toBe(13);
    // Another turn with the same words takes nothing.
    expect(takeHandover("turn-c", "The reply so far, whole.")).toBeNull();
    // A flight that names no turn (a board before D127) hands nothing over.
    noteShown(undefined, "The reply so");
    expect(takeHandover("", "The reply so far, whole.")).toBeNull();
    endHandover("turn-a");
    endHandover("turn-b");
  });
});
