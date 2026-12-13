// What a draft addressed to a decision becomes as the decision closes (decisions D171–D174): a
// settled card's chip never addresses its closed turn, a draft lets go of a decision answered,
// settled, or dismissed, but not before the board's first snapshot, and a message the board refused
// because its decision had closed comes back as words addressed to nothing. Beside it, the place a
// picked `@` mention brings (P2-13) and what is still being taken in (受理中).
import { describe, expect, it } from "vitest";
import type { InboxItem, Outcome } from "@/api/types";
import { acceptingDecisions, type DecisionTurn } from "@/lib/decisions";
import { mentionPlace } from "@/lib/mentions";
import { editTarget } from "./decide";
import { keptReplyTo, openReplyTargets, reattachedReplyTo } from "./replyTarget";

type Of<K extends InboxItem["kind"]> = Extract<InboxItem, { kind: K }>;
const item = (turnId: string): Of<"decision"> => ({ kind: "decision", key: `decision:${turnId}`, turnId, headline: "Merge?", question: "Merge it?", choices: ["Merge", "Not now"], since: "2026-12-10T10:00:00Z" });
const asked = (turnId: string): DecisionTurn => ({ turnId, at: "2026-12-10T10:00:00Z", origin: "principalStimulus", userText: null, userAttachments: [], stimulus: { choices: [{ reply: "Merge it." }] } });
const answer = (turnId: string, replyTo: string, pending = false): DecisionTurn => ({
  turnId,
  at: "2026-12-10T10:01:00Z",
  origin: "userSay",
  input: { replyTo, ...(pending ? { pending: true } : {}) },
  userText: "Merge it.",
  userAttachments: [],
  stimulus: null,
});
const NONE: ReadonlySet<string> = new Set();

describe("a settled decision's choices", () => {
  it("put their words in the box addressed to nothing, while an open one's address its turn", () => {
    expect(editTarget({ state: "answered", picked: 0 }, "d1")).toBeUndefined();
    expect(editTarget({ state: "answered", picked: null }, "d1")).toBeUndefined();
    expect(editTarget({ state: "open" }, "d1")).toBe("d1");
  });
});

describe("the decision a draft addresses", () => {
  const turns = [asked("d1"), asked("d2")];
  const inbox = [item("d1"), item("d2")];

  it("is kept as restored until the board's first snapshot says what is open", () => {
    const open = openReplyTargets(null, turns, NONE);
    expect(open).toBeNull();
    expect(keptReplyTo("d1", open)).toBe("d1");
    expect(keptReplyTo("gone-long-ago", open)).toBe("gone-long-ago");
  });

  it("is kept while the decision waits", () => {
    expect(keptReplyTo("d1", openReplyTargets(inbox, turns, NONE))).toBe("d1");
    expect(keptReplyTo(undefined, openReplyTargets(inbox, turns, NONE))).toBeUndefined();
  });

  it("is let go of once the decision is answered in the record, settled on the board, or dismissed", () => {
    // Answered from another tab: the record holds the answer while the inbox still lists it.
    expect(keptReplyTo("d1", openReplyTargets(inbox, [...turns, answer("u1", "d1")], NONE))).toBeUndefined();
    // Settled on the board: the snapshot no longer lists it.
    expect(keptReplyTo("d1", openReplyTargets([item("d2")], turns, NONE))).toBeUndefined();
    // Dismissed here, the board having saved it.
    expect(keptReplyTo("d1", openReplyTargets(inbox, turns, new Set(["decision:d1"])))).toBeUndefined();
    // The other decision is untouched.
    expect(keptReplyTo("d2", openReplyTargets(inbox, [...turns, answer("u1", "d1")], NONE))).toBe("d2");
  });

  it("stays while an answer to it did not finish, which leaves it open for another", () => {
    expect(keptReplyTo("d1", openReplyTargets(inbox, [...turns, answer("u1", "d1", true)], NONE))).toBe("d1");
  });
});

describe("a message the board refused", () => {
  const closed: Outcome = { code: "decisionClosed" };
  const failed: Outcome = { code: "failed" };
  it("comes back as words of the user's own when its decision closed meanwhile", () => {
    expect(reattachedReplyTo("d1", closed, { typed: false })).toBeUndefined();
  });
  it("comes back addressed as it was for any other refusal or a lost connection", () => {
    expect(reattachedReplyTo("d1", failed, { typed: false })).toBe("d1");
    expect(reattachedReplyTo("d1", null, { typed: false })).toBe("d1");
    expect(reattachedReplyTo(undefined, failed, { typed: false })).toBeUndefined();
  });
  it("leaves a box the user wrote in meanwhile as it is", () => {
    expect(reattachedReplyTo("d1", failed, { typed: true })).toBeUndefined();
  });
  it("never takes the place of another decision picked to answer while it was on its way", () => {
    // The user clicked 回复 on d2 while the send to d1 was in flight: d2 stays addressed, for any refusal.
    expect(reattachedReplyTo("d1", failed, { typed: false, picked: "d2" })).toBe("d2");
    expect(reattachedReplyTo("d1", null, { typed: false, picked: "d2" })).toBe("d2");
    expect(reattachedReplyTo("d1", closed, { typed: false, picked: "d2" })).toBe("d2");
    expect(reattachedReplyTo("d1", failed, { typed: true, picked: "d2" })).toBe("d2");
    expect(reattachedReplyTo(undefined, failed, { typed: false, picked: "d2" })).toBe("d2");
    // The same decision picked again is put back as it was, or let go when it closed.
    expect(reattachedReplyTo("d1", failed, { typed: false, picked: "d1" })).toBe("d1");
    expect(reattachedReplyTo("d1", closed, { typed: false, picked: "d1" })).toBeUndefined();
  });
});

describe("what is still being taken in (受理中)", () => {
  it("is a decision an answer is on its way to, until its record arrives", () => {
    expect([...acceptingDecisions([asked("d1")], [{ replyTo: "d1", text: "Merge it.", sentAt: "2026-12-10T10:00:30Z" }])]).toEqual(["d1"]);
    expect(acceptingDecisions([asked("d1"), answer("u1", "d1")]).size).toBe(0);
  });
  it("is a recorded answer that did not finish, and the decision it addresses, until another finishes", () => {
    const unfinished = acceptingDecisions([asked("d1"), answer("u1", "d1", true)]);
    expect([...unfinished].sort()).toEqual(["d1", "u1"]);
    const lookup: DecisionTurn = { ...answer("l1", "d1"), origin: "chatLookup", userText: null };
    expect(acceptingDecisions([asked("d1"), answer("u1", "d1", true), lookup]).size).toBe(0);
    expect(acceptingDecisions([asked("d1"), answer("u1", "d1", true), answer("u2", "d1")]).size).toBe(0);
  });
  it("lets a recorded unfinished answer go once its decision is dismissed or gone from the inbox", () => {
    const turns = [asked("d1"), asked("d2"), answer("u1", "d1", true)];
    const inbox = [item("d1"), item("d2")];
    // Open: both the decision and the answer carrying it are still being taken in.
    expect([...acceptingDecisions(turns, [], openReplyTargets(inbox, turns, NONE))].sort()).toEqual(["d1", "u1"]);
    // Dismissed here, or settled on the board: neither is.
    expect(acceptingDecisions(turns, [], openReplyTargets(inbox, turns, new Set(["decision:d1"]))).size).toBe(0);
    expect(acceptingDecisions(turns, [], openReplyTargets([item("d2")], turns, NONE)).size).toBe(0);
    // Before the board's first snapshot nothing is known closed.
    expect([...acceptingDecisions(turns, [], openReplyTargets(null, turns, NONE))].sort()).toEqual(["d1", "u1"]);
  });
  it("keeps a message of the page's own on its way to a closed decision until its record arrives", () => {
    const sent = [{ replyTo: "d1", text: "Merge it.", sentAt: "2026-12-10T10:00:30Z" }];
    const turns = [asked("d1"), answer("u1", "d1", true)];
    const accepting = acceptingDecisions(turns, sent, openReplyTargets([], turns, NONE));
    expect([...accepting]).toEqual(["d1"]);
  });
  it("is nothing for a conversation with no answer under way", () => {
    expect(acceptingDecisions([asked("d1")]).size).toBe(0);
  });
});

describe("the place a picked mention brings", () => {
  const hubFolder = { device: null, folder: "~/projects/site" };
  it("keeps a device the user chose by hand, even with no folder yet", () => {
    expect(mentionPlace(hubFolder, "vps", "")).toBeNull();
    expect(mentionPlace({ device: "laptop", folder: "~/x" }, "vps", "  ")).toBeNull();
  });
  it("keeps a folder the user set", () => {
    expect(mentionPlace(hubFolder, null, "~/elsewhere")).toBeNull();
  });
  it("becomes the place when neither a device nor a folder is set", () => {
    expect(mentionPlace(hubFolder, null, "")).toEqual(hubFolder);
    expect(mentionPlace({ device: "vps", folder: "/srv/app" }, null, " ")).toEqual({ device: "vps", folder: "/srv/app" });
    expect(mentionPlace(undefined, null, "")).toBeNull();
  });
});
