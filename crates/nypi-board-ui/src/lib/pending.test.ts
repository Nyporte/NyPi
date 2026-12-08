import { describe, expect, it } from "vitest";
import { type Claims, type RecordedTurn, reconcile, type Sent } from "./pending";

const NONE: Claims = new Map();

function said(turnId: string, userText: string, at = "2026-12-08T10:00:00Z"): RecordedTurn {
  return { turnId, at, origin: "userSay", userText };
}

function stimulus(turnId: string, at = "2026-12-08T10:00:00Z"): RecordedTurn {
  return { turnId, at, origin: "principalStimulus", userText: null };
}

function sent(id: number, text: string, lastUserTurnId: string | null, sentAt = "2026-12-08T10:00:00Z"): Sent & { id: number } {
  return { id, text, lastUserTurnId, sentAt };
}

const ids = (list: readonly { id: number }[]) => list.map((p) => p.id);

describe("reconcile", () => {
  it("drops a message once its turn is recorded, and not before", () => {
    const pending = [sent(1, "Is the backup done?", "u0")];
    const before = [said("u0", "hello")];
    const waiting = reconcile(pending, before, NONE);
    expect(waiting.pending).toBe(pending);
    expect(waiting.claims).toBe(NONE);
    expect(ids(reconcile(pending, [...before, said("u1", "Is the backup done?")], NONE).pending)).toEqual([]);
  });

  it("matches the words exactly, not as a part of other words", () => {
    const pending = [sent(1, "好", "u0")];
    const turns = [said("u0", "hello"), said("u1", "好的，继续吧")];
    expect(ids(reconcile(pending, turns, NONE).pending)).toEqual([1]);
  });

  it("never takes an older turn with the same words", () => {
    const pending = [sent(1, "继续", "u1")];
    const turns = [said("u0", "继续"), said("u1", "继续")];
    expect(ids(reconcile(pending, turns, NONE).pending)).toEqual([1]);
  });

  it("keeps the second of two identical messages until it too is recorded", () => {
    // Both sent before the record of the first arrived: both after u0.
    const pending = [sent(1, "好", "u0"), sent(2, "好", "u0")];
    const first = [said("u0", "hello"), said("u1", "好")];
    const one = reconcile(pending, first, NONE);
    expect(ids(one.pending)).toEqual([2]);
    // Reconciled again with nothing new (another turn's record changed): the claim stands.
    const again = reconcile(one.pending, [...first, stimulus("s1")], one.claims);
    expect(ids(again.pending)).toEqual([2]);
    const both = reconcile(again.pending, [...first, stimulus("s1"), said("u2", "好")], again.claims);
    expect(ids(both.pending)).toEqual([]);
  });

  it("takes messages the hub joined into one turn, each its own stretch", () => {
    const pending = [sent(1, "好", "u0"), sent(2, "好", "u0"), sent(3, "再查一下", "u0")];
    const turns = [said("u0", "hello"), said("u1", "好\n\n好")];
    const joined = reconcile(pending, turns, NONE);
    expect(ids(joined.pending)).toEqual([3]);
    expect(ids(reconcile(joined.pending, [...turns, said("u2", "再查一下")], joined.claims).pending)).toEqual([]);
  });

  it("finds the first message sent into an empty conversation", () => {
    expect(ids(reconcile([sent(1, "hi", null)], [said("u1", "hi")], NONE).pending)).toEqual([]);
  });

  it("goes by when it was sent once its turn is gone from the window", () => {
    // u0 scrolled out of the window the board keeps: the turns recorded since the message count.
    const pending = [sent(1, "好", "u0", "2026-12-08T10:00:00Z")];
    const older = [said("u5", "好", "2026-12-08T09:59:00Z")];
    expect(ids(reconcile(pending, older, NONE).pending)).toEqual([1]);
    const newer = [...older, said("u6", "好", "2026-12-08T10:00:02.5+00:00")];
    expect(ids(reconcile(pending, newer, NONE).pending)).toEqual([]);
  });

  it("lets go of the claims of turns gone from the window", () => {
    const claims: Claims = new Map([
      ["gone", 3],
      ["u1", 1],
    ]);
    const kept = reconcile([] as Sent[], [said("u1", "好")], claims);
    expect([...kept.claims.keys()]).toEqual(["u1"]);
    expect(reconcile([] as Sent[], [said("u1", "好")], kept.claims).claims).toBe(kept.claims);
  });
});
