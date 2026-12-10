import { describe, expect, it } from "vitest";
import { type DecisionTurn, decisions, pickedChoice } from "./decisions";

const CHOICES = [{ reply: "Merge nypi/fix into main." }, { reply: "Keep nypi/fix for now." }];

function offer(turnId: string, at: string, choices = CHOICES): DecisionTurn {
  return { turnId, at, origin: "principalStimulus", userText: null, userAttachments: [], stimulus: { choices } };
}

function said(turnId: string, at: string, userText: string | null, files: unknown[] = []): DecisionTurn {
  return { turnId, at, origin: "userSay", userText, userAttachments: files, stimulus: null };
}

function update(turnId: string, at: string): DecisionTurn {
  return { turnId, at, origin: "principalStimulus", userText: null, userAttachments: [], stimulus: { choices: [] } };
}

describe("decisions", () => {
  it("leaves a decision open while the user has said nothing since", () => {
    const out = decisions([said("u1", "2026-12-10T09:00:00Z", "fix it"), offer("d1", "2026-12-10T10:00:00Z")]);
    expect(out.get("d1")).toEqual({ state: "open" });
    // Only turns with choices are in it.
    expect([...out.keys()]).toEqual(["d1"]);
  });

  it("stays open past another of Lucia's updates", () => {
    const out = decisions([offer("d1", "2026-12-10T10:00:00Z"), update("x", "2026-12-10T10:05:00Z")]);
    expect(out.get("d1")).toEqual({ state: "open" });
  });

  it("settles once the user said something after it, marking the choice their words were", () => {
    const out = decisions([offer("d1", "2026-12-10T10:00:00Z"), said("u2", "2026-12-10T10:01:00Z", "Keep nypi/fix for now. ")]);
    expect(out.get("d1")).toEqual({ state: "answered", picked: 1 });
  });

  it("settles without a pick when the user answered in words of their own", () => {
    const out = decisions([offer("d1", "2026-12-10T10:00:00Z"), said("u2", "2026-12-10T10:01:00Z", "Let me think.")]);
    expect(out.get("d1")).toEqual({ state: "answered", picked: null });
  });

  it("reads the first words the user said after it, not the last", () => {
    const out = decisions([
      offer("d1", "2026-12-10T10:00:00Z"),
      said("u2", "2026-12-10T10:01:00Z", "Merge nypi/fix into main."),
      said("u3", "2026-12-10T10:02:00Z", "and tell me when done"),
      offer("d2", "2026-12-10T10:03:00Z"),
    ]);
    expect(out.get("d1")).toEqual({ state: "answered", picked: 0 });
    expect(out.get("d2")).toEqual({ state: "open" });
  });

  it("counts files alone as saying something", () => {
    const out = decisions([offer("d1", "2026-12-10T10:00:00Z"), said("u2", "2026-12-10T10:01:00Z", null, [{ path: "a.png" }])]);
    expect(out.get("d1")).toEqual({ state: "answered", picked: null });
  });

  it("settles on a message sent since it arrived, before the record has it", () => {
    const turns = [offer("d1", "2026-12-10T10:00:00Z")];
    expect(decisions(turns, [{ text: "Merge nypi/fix into main.", sentAt: "2026-12-10T10:00:30Z" }]).get("d1")).toEqual({ state: "answered", picked: 0 });
    // A message sent before the decision arrived does not answer it.
    expect(decisions(turns, [{ text: "hello", sentAt: "2026-12-10T09:59:00Z" }]).get("d1")).toEqual({ state: "open" });
  });
});

describe("pickedChoice", () => {
  it("matches words whole, spaces aside, or the first of joined messages", () => {
    expect(pickedChoice(CHOICES, "  Merge   nypi/fix into main.")).toBe(0);
    expect(pickedChoice(CHOICES, "Keep nypi/fix for now.\n\nAlso run the tests")).toBe(1);
    expect(pickedChoice(CHOICES, "Merge nypi/fix into main, then deploy")).toBeNull();
    expect(pickedChoice(CHOICES, null)).toBeNull();
    expect(pickedChoice([{ reply: "  " }], " ")).toBeNull();
  });
});
