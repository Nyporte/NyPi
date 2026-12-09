import { describe, expect, it } from "vitest";
import { type Claims, type RecordedTurn, reconcile, type Sent } from "./pending";

const NONE: Claims = new Map();

function said(turnId: string, userText: string | null, at = "2026-12-08T10:00:00Z", files: string[] = []): RecordedTurn {
  return { turnId, at, origin: "userSay", userText, userAttachments: files.map((path) => ({ path })) };
}

/** A turn with files: its words (empty or none with files alone) and the paths it names. */
function withFiles(turnId: string, userText: string | null, files: string[]): RecordedTurn {
  return said(turnId, userText, "2026-12-08T10:00:00Z", files);
}

function stimulus(turnId: string, at = "2026-12-08T10:00:00Z"): RecordedTurn {
  return { turnId, at, origin: "principalStimulus", userText: null, userAttachments: [] };
}

function sent(id: number, text: string, lastUserTurnId: string | null, sentAt = "2026-12-08T10:00:00Z", files: string[] = []): Sent & { id: number } {
  return { id, text, lastUserTurnId, sentAt, attachments: files.map((path) => ({ path })) };
}

/** A message with files, sent after `u0`. */
function sentFiles(id: number, text: string, files: string[], lastUserTurnId: string | null = "u0"): Sent & { id: number } {
  return sent(id, text, lastUserTurnId, "2026-12-08T10:00:00Z", files);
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

describe("reconcile with files", () => {
  const hello = said("u0", "hello");

  it("drops a message of files alone once a turn names one of them", () => {
    const pending = [sentFiles(1, "", ["attachments/shot.png"])];
    expect(ids(reconcile(pending, [hello], NONE).pending)).toEqual([1]);
    // Recorded with no words at all, as the hub keeps a message of files alone.
    expect(ids(reconcile(pending, [hello, withFiles("u1", "", ["attachments/shot.png"])], NONE).pending)).toEqual([]);
    expect(ids(reconcile(pending, [hello, withFiles("u1", null, ["attachments/shot.png"])], NONE).pending)).toEqual([]);
  });

  it("never takes a turn of other files, or of words alone, for a message of files", () => {
    const pending = [sentFiles(1, "", ["attachments/shot-2.png"])];
    expect(ids(reconcile(pending, [hello, withFiles("u1", "", ["attachments/shot.png"])], NONE).pending)).toEqual([1]);
    expect(ids(reconcile(pending, [hello, said("u1", "看看")], NONE).pending)).toEqual([1]);
  });

  it("drops words with files together, and claims the words so the same words alone still wait", () => {
    const pending = [sentFiles(1, "看这个", ["attachments/a.png"]), sent(2, "看这个", "u0")];
    const one = reconcile(pending, [hello, withFiles("u1", "看这个", ["attachments/a.png"])], NONE);
    expect(ids(one.pending)).toEqual([2]);
    expect(one.claims.get("u1")).toBe(3);
    const both = reconcile(one.pending, [hello, withFiles("u1", "看这个", ["attachments/a.png"]), said("u2", "看这个")], one.claims);
    expect(ids(both.pending)).toEqual([]);
  });

  it("takes words with files by the files even when the turn's words begin elsewhere", () => {
    // The words alone were joined first: the files still tell this message's turn.
    const pending = [sentFiles(1, "第二句", ["attachments/b.pdf"])];
    const turns = [hello, withFiles("u1", "第一句\n\n第二句", ["attachments/b.pdf"])];
    expect(ids(reconcile(pending, turns, NONE).pending)).toEqual([]);
  });

  it("takes messages the hub joined into one turn, files and words alike", () => {
    const pending = [sentFiles(1, "", ["attachments/a.png"]), sent(2, "这两张有什么不同？", "u0"), sentFiles(3, "", ["attachments/b.png"]), sentFiles(4, "", ["attachments/c.png"])];
    // The hub leaves out the empty words and keeps the files in the order they were said.
    const turns = [hello, withFiles("u1", "这两张有什么不同？", ["attachments/a.png", "attachments/b.png"])];
    const joined = reconcile(pending, turns, NONE);
    expect(ids(joined.pending)).toEqual([4]);
    expect(ids(reconcile(joined.pending, [...turns, withFiles("u2", "", ["attachments/c.png"])], joined.claims).pending)).toEqual([]);
  });

  it("keeps the second of two sends of the same image until its own upload is recorded", () => {
    // The same picture attached twice is two uploads, two paths.
    const pending = [sentFiles(1, "", ["attachments/shot.png"]), sentFiles(2, "", ["attachments/shot-2.png"])];
    const first = [hello, withFiles("u1", "", ["attachments/shot.png"])];
    const one = reconcile(pending, first, NONE);
    expect(ids(one.pending)).toEqual([2]);
    expect(ids(reconcile(one.pending, [...first, stimulus("s1")], one.claims).pending)).toEqual([2]);
    expect(ids(reconcile(one.pending, [...first, withFiles("u2", "", ["attachments/shot-2.png"])], one.claims).pending)).toEqual([]);
  });

  it("knows words and files whose files the hub left out of a full turn by their words", () => {
    const eight = Array.from({ length: 8 }, (_, i) => `attachments/p${i}.png`);
    const pending = [sentFiles(1, "", eight), sentFiles(2, "还有这个", ["attachments/p8.png"])];
    const turns = [hello, withFiles("u1", "还有这个", eight)];
    expect(ids(reconcile(pending, turns, NONE).pending)).toEqual([]);
  });

  it("never takes a full turn of another message's files for a message of files alone", () => {
    const eight = Array.from({ length: 8 }, (_, i) => `attachments/p${i}.png`);
    const pending = [sentFiles(1, "", eight), sentFiles(2, "", ["attachments/q.png"])];
    expect(ids(reconcile(pending, [hello, withFiles("u1", "", eight)], NONE).pending)).toEqual([2]);
  });

  it("counts a turn of files alone as the user's newest when later messages are sent", () => {
    // Sent after a turn of files alone (no words): the turns after that one count, not older ones.
    const pending = [sent(1, "好", "u1")];
    const turns = [said("u0", "好"), withFiles("u1", "", ["attachments/a.png"])];
    expect(ids(reconcile(pending, turns, NONE).pending)).toEqual([1]);
    expect(ids(reconcile(pending, [...turns, said("u2", "好")], NONE).pending)).toEqual([]);
  });
});
