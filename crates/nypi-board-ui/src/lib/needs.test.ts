// What waits on the user as the conversation places it (decision D146): which items are bubbles of
// their own turns and which stand at the tail, what the page knows is settled before the board says
// so, the order the entities are drawn in, and where the top bar's capsule leads next.
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { InboxItem } from "@/api/types";
import { decisions, type DecisionTurn } from "./decisions";
import { linkedNeed, needAnchor, needOrder, nextNeed, openCount, settledNeeds, tailNeeds, turnAnchor, waitingDecisions } from "./needs";

type Of<K extends InboxItem["kind"]> = Extract<InboxItem, { kind: K }>;

const approval = (id: string): Of<"approval"> => ({ kind: "approval", key: `approval:${id}`, id, process: "p", agent: "lucia", tool: "bash", summary: "cargo test", reason: "", task: null, since: "2026-12-10T10:00:00Z" });
const decision = (turnId: string): Of<"decision"> => ({ kind: "decision", key: `decision:${turnId}`, turnId, headline: "The fix is ready", question: "Merge it?", choices: ["Merge", "Not now"], since: "2026-12-10T10:00:00Z" });
const alert = (record: string): Of<"alert"> => ({ kind: "alert", key: `alert:${record}`, record, level: "warning", message: `Alert ${record}`, since: "2026-12-10T09:00:00Z" });
const join = (id: string, code: string): Of<"join"> => ({ kind: "join", key: `join:${id}`, id, asker: "computer", name: "studio", system: "macOS", from: "192.0.2.7", code, expires: "2026-12-10T10:10:00Z" });
const blocked = (id: string): Of<"blocked"> => ({ kind: "blocked", key: `blocked:${id}@2026-12-10T09:30:00Z`, task: { id, goal: "Fix the importer" }, question: "Blocked: which branch?", since: "2026-12-10T09:30:00Z" });
const stuck = (id: string): Of<"stuck"> => ({ kind: "stuck", key: `stuck:${id}@2026-12-10T09:40:00Z`, task: { id, goal: "Index the vault" }, state: "stalled", note: "", since: "2026-12-10T09:40:00Z" });

const NONE: ReadonlySet<string> = new Set();

function asked(turnId: string, at: string): DecisionTurn {
  return { turnId, at, origin: "principalStimulus", userText: null, userAttachments: [], stimulus: { choices: [{ reply: "Merge it." }, { reply: "Not now." }] } };
}
function said(turnId: string, at: string): DecisionTurn {
  return { turnId, at, origin: "userSay", userText: "Not now.", userAttachments: [], stimulus: null };
}

describe("where each thing that waits is drawn", () => {
  it("draws a decision as the bubble of its own turn, and anything else as an entity of its own", () => {
    expect(needAnchor(decision("c-9"))).toBe("turn-c-9");
    expect(needAnchor(decision("c-9"))).toBe(turnAnchor("c-9"));
    expect(needAnchor(approval("ap-1"))).toBe("need-approval:ap-1");
    expect(needAnchor(join("j-1", "123456"))).toBe("need-join:j-1");
    // Every kind the wire carries has a place, and no two items share one.
    const anchors = golden.InboxItem.map(needAnchor);
    expect(new Set(anchors).size).toBe(anchors.length);
    for (const item of golden.InboxItem) expect(needAnchor(item).startsWith(item.kind === "decision" ? "turn-" : "need-")).toBe(true);
  });

  it("puts everything but the decisions at the tail, what can wait first and what somebody waits on nearest the box", () => {
    const inbox = [join("j-1", "123456"), approval("ap-1"), decision("c-9"), blocked("t-1"), stuck("t-2"), alert("a-1"), approval("ap-2"), alert("a-2")];
    expect(tailNeeds(inbox, NONE).map((item) => item.key)).toEqual([
      "alert:a-1",
      "alert:a-2",
      "stuck:t-2@2026-12-10T09:40:00Z",
      "blocked:t-1@2026-12-10T09:30:00Z",
      "approval:ap-1",
      "approval:ap-2",
      "join:j-1",
    ]);
    // Nothing is drawn twice: a decision is never also at the tail.
    expect(tailNeeds([decision("c-9")], NONE)).toEqual([]);
    // What was dismissed here is gone at once.
    expect(tailNeeds(inbox, new Set(["alert:a-1", "blocked:t-1@2026-12-10T09:30:00Z"])).map((item) => item.kind)).toEqual(["alert", "stuck", "approval", "approval", "join"]);
  });
});

describe("a decision as it waits, is answered, and is dismissed", () => {
  const inbox = [decision("d1"), approval("ap-1")];
  const turns = [asked("d1", "2026-12-10T10:00:00Z")];

  it("waits while the inbox holds it and the user has said nothing since", () => {
    const settled = settledNeeds(inbox, decisions(turns), NONE);
    expect([...settled]).toEqual([]);
    expect([...waitingDecisions(inbox, settled)]).toEqual([["d1", "decision:d1"]]);
    expect(openCount(inbox, settled)).toBe(2);
  });

  it("is settled the moment the user picks or replies, before the board's snapshot says so", () => {
    // A message on its way (a choice picked sends one).
    const sent = settledNeeds(inbox, decisions(turns, [{ text: "Merge it.", sentAt: "2026-12-10T10:00:20Z" }]), NONE);
    expect([...sent]).toEqual(["decision:d1"]);
    expect(waitingDecisions(inbox, sent).size).toBe(0);
    expect(openCount(inbox, sent)).toBe(1);
    // A turn of the user's the stream brought, with the inbox still as it was.
    const recorded = settledNeeds(inbox, decisions([...turns, said("u2", "2026-12-10T10:01:00Z")]), NONE);
    expect([...recorded]).toEqual(["decision:d1"]);
    // A message that did not go leaves it waiting again.
    expect(waitingDecisions(inbox, settledNeeds(inbox, decisions(turns, []), NONE)).has("d1")).toBe(true);
  });

  it("is settled when the user dismisses it, and the approval beside it still waits", () => {
    const settled = settledNeeds(inbox, decisions(turns), new Set(["decision:d1"]));
    expect(waitingDecisions(inbox, settled).size).toBe(0);
    expect(tailNeeds(inbox, settled).map((item) => item.key)).toEqual(["approval:ap-1"]);
    expect(openCount(inbox, settled)).toBe(1);
  });

  it("is gone with the inbox's next snapshot, and what was remembered of it with it", () => {
    const dismissed = new Set(["decision:d1", "alert:long-gone"]);
    const before = settledNeeds(inbox, decisions(turns), dismissed);
    expect([...before]).toEqual(["decision:d1"]);
    const after = settledNeeds([approval("ap-1")], decisions(turns), dismissed, before);
    expect(after.size).toBe(0);
    expect(openCount([approval("ap-1")], after)).toBe(1);
  });

  it("gives back the set it was given when nothing changed, so nothing is drawn again", () => {
    const before = settledNeeds(inbox, decisions(turns), new Set(["decision:d1"]));
    expect(settledNeeds(inbox, decisions(turns), new Set(["decision:d1"]), before)).toBe(before);
    expect(settledNeeds(inbox, decisions(turns), NONE, before)).not.toBe(before);
  });

  it("counts nothing before the board's first snapshot", () => {
    expect(openCount(undefined, NONE)).toBe(0);
  });
});

describe("where the top bar's capsule leads", () => {
  const turns = [{ turnId: "u1" }, { turnId: "d1" }, { turnId: "x" }, { turnId: "d2" }];
  const inbox = [join("j-1", "123456"), approval("ap-1"), decision("d1"), decision("d2"), alert("a-1")];
  const order = needOrder(turns, waitingDecisions(inbox, NONE), tailNeeds(inbox, NONE));

  it("goes through the open entities as the conversation draws them, top to bottom", () => {
    expect(order).toEqual(["turn-d1", "turn-d2", "need-alert:a-1", "need-approval:ap-1", "need-join:j-1"]);
    // A decision whose turn the page does not hold yet is not led to.
    expect(needOrder([{ turnId: "d2" }], waitingDecisions(inbox, NONE), [])).toEqual(["turn-d2"]);
  });

  it("starts at the first, takes the next each time, and comes round again after the last", () => {
    let visit = nextNeed(order, null);
    const seen = [visit!.anchor];
    for (let i = 0; i < order.length; i++) {
      visit = nextNeed(order, visit);
      seen.push(visit!.anchor);
    }
    expect(seen).toEqual([...order, order[0]]);
  });

  it("goes on from where the one just answered stood", () => {
    const at = nextNeed(order, nextNeed(order, null)); // turn-d2
    expect(at).toEqual({ anchor: "turn-d2", index: 1 });
    const left = order.filter((anchor) => anchor !== "turn-d2");
    expect(nextNeed(left, at)).toEqual({ anchor: "need-alert:a-1", index: 1 });
    // The last one answered: round to the first.
    expect(nextNeed(["turn-d1"], { anchor: "need-join:j-1", index: 4 })).toEqual({ anchor: "turn-d1", index: 0 });
    expect(nextNeed([], at)).toBeNull();
  });

  it("stays on the only one there is", () => {
    const only = nextNeed(["turn-d1"], null);
    expect(nextNeed(["turn-d1"], only)).toEqual({ anchor: "turn-d1", index: 0 });
  });
});

describe("a link to an approval or a join request", () => {
  const inbox = [join("j-1", "123456"), approval("ap-1"), decision("d1")];
  it("names its entity while it waits, by the approval's id or the request's code or id", () => {
    expect(linkedNeed(inbox, "ap-1", null)).toBe("need-approval:ap-1");
    expect(linkedNeed(inbox, null, "123456")).toBe("need-join:j-1");
    expect(linkedNeed(inbox, null, "j-1")).toBe("need-join:j-1");
  });
  it("names nothing once it was answered", () => {
    expect(linkedNeed(inbox, "ap-9", null)).toBeNull();
    expect(linkedNeed(inbox, null, "000000")).toBeNull();
    expect(linkedNeed([], "ap-1", "123456")).toBeNull();
  });
});
