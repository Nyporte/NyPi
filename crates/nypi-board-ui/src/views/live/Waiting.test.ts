// What waits on the user as the conversation draws it (decision D146): each thing once, as an
// entity of Lucia's with what it is, the mark of what waits, its answer on it, and a DOM id a link
// and the top bar's capsule lead to; a decision as the bubble of its own turn, marked while it waits
// and not after. Drawn to text, so no browser is needed.
import { createElement, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { StaticRouter } from "react-router-dom/server";
import { describe, expect, it } from "vitest";
import { golden } from "@/api/golden";
import type { ChatTurn, InboxItem } from "@/api/types";
import { acceptingDecisions, decisions } from "@/lib/decisions";
import { needAnchor, settledNeeds, tailNeeds, waitingDecisions } from "@/lib/needs";
import { JoinRequests } from "@/components/needs/Needs";
import { openReplyTargets } from "./replyTarget";
import { Turn } from "./Turn";
import { WaitingTail } from "./Waiting";

type Of<K extends InboxItem["kind"]> = Extract<InboxItem, { kind: K }>;

const draw = (element: ReactElement) => renderToStaticMarkup(createElement(StaticRouter, { location: "/" }, element));
const NONE: ReadonlySet<string> = new Set();
const inbox: InboxItem[] = golden.InboxItem;
const tail = (items: InboxItem[], lit: string | null = null) => draw(createElement(WaitingTail, { items: tailNeeds(items, NONE), lit }));
const count = (html: string, piece: string) => html.split(piece).length - 1;
/** The entities drawn, by what each says it is. */
const entities = (html: string) => [...html.matchAll(/<article[^>]*aria-label="([^"]*)"/g)].map((m) => m[1]);

describe("a failed chat message", () => {
  it("tells the user whether the Principal actually accepted the handoff", () => {
    const turn = { ...golden.ChatTurn[0], replyText: "(the chat model failed: service unavailable)" };
    const refused = draw(createElement(Turn, { turn: { ...turn, signals: [] } }));
    expect(refused).toContain("消息未能转交 Principal");
    expect(refused).not.toContain("已原样转交");
    const accepted = draw(createElement(Turn, { turn: { ...turn, signals: [{ topic: "Request", urgency: "normal", activation: "a-one" }] } }));
    expect(accepted).toContain("已原样转交 Principal");
  });
});

describe("the conversation's tail", () => {
  it("draws every item of the inbox that is not a decision once, as an entity of Lucia's with its answer", () => {
    const html = tail(inbox);
    const drawn = tailNeeds(inbox, NONE);
    // The fixture holds every kind the wire carries, and a task's own question or standstill is
    // none of them (decision D152).
    expect(new Set(inbox.map((item) => item.kind))).toEqual(new Set(["approval", "decision", "alert", "join"]));
    for (const item of drawn) expect(count(html, `id="${needAnchor(item)}"`)).toBe(1);
    // A decision is its turn's bubble: never a card here.
    for (const item of inbox) if (item.kind === "decision") expect(html).not.toContain(item.headline);
    expect(entities(html)).toEqual(["审批，待你处理", "设备加入，待你处理", "警报，待你处理"]);
    expect(count(html, ">Lucia<")).toBe(3);
    expect(count(html, "待你处理</span>")).toBe(3);
    // The answers are on the entities.
    for (const control of [">允许<", ">拒绝<", ">作为我的电脑接纳<", ">仅执行任务<", ">忽略<"]) expect(html).toContain(control);
    // The board's Content-Security-Policy: every colour is a class.
    expect(html).not.toContain("style=");
    expect(html).toContain("bg-spark-fill");
  });

  it("stands approvals and join requests above the routine alerts, a tier each, in the order the capsule leads", () => {
    const html = tail(inbox);
    const decide = html.indexOf('data-tier="decide"');
    const routine = html.indexOf('data-tier="routine"');
    expect(decide).toBeGreaterThanOrEqual(0);
    expect(routine).toBeGreaterThan(decide);
    // Every approval and join request is drawn before the first alert, as `tailNeeds` orders them.
    const at = (item: InboxItem) => html.indexOf(`id="${needAnchor(item)}"`);
    const drawn = tailNeeds(inbox, NONE);
    const firstAlert = Math.min(...drawn.filter((item) => item.kind === "alert").map(at));
    for (const item of drawn) if (item.kind !== "alert") expect(at(item)).toBeLessThan(firstAlert);
    expect(drawn.map(at)).toEqual([...drawn.map(at)].sort((a, b) => a - b));
    // Alerts alone stand with no rule above them.
    const alone = tail(inbox.filter((item) => item.kind === "alert"));
    expect(alone).not.toContain('data-tier="decide"');
    expect(alone).not.toContain("border-t");
  });

  it("marks only the entity the reader was led to", () => {
    const approval = inbox.find((item): item is Of<"approval"> => item.kind === "approval")!;
    const alert = inbox.find((item): item is Of<"alert"> => item.kind === "alert")!;
    const lit = (html: string) => [...html.matchAll(/<(article|li)[^>]*id="([^"]*)"[^>]*class="[^"]*bg-accent[^"]*"/g)].map((m) => m[2]);
    expect(lit(tail(inbox))).toEqual([]);
    expect(lit(tail(inbox, needAnchor(approval)))).toEqual([needAnchor(approval)]);
    // An alert is a row of the alerts' entity, led to by itself.
    expect(lit(tail(inbox, needAnchor(alert)))).toEqual([needAnchor(alert)]);
  });

  it("says several alerts together, a row and a Dismiss each", () => {
    const alerts: InboxItem[] = ["a", "b", "c"].map((record) => ({ kind: "alert", key: `alert:${record}`, record, level: record === "a" ? "error" : "warning", message: `Alert ${record}`, since: "2026-12-10T09:00:00Z" }));
    const html = tail(alerts);
    expect(entities(html)).toEqual(["警报 3，待你处理"]);
    expect(count(html, "<li ")).toBe(3);
    expect(count(html, ">忽略<")).toBe(3);
    expect(count(html, "text-err")).toBe(1);
  });

  it("draws nothing when nothing waits there", () => {
    expect(tail([])).toBe("");
    expect(tail(inbox.filter((item) => item.kind === "decision"))).toBe("");
  });
});

describe("Health's join requests", () => {
  it("shows each request with the same card and answers", () => {
    const joins = inbox.filter((item): item is Of<"join"> => item.kind === "join");
    const html = draw(createElement(JoinRequests, { items: joins }));
    expect(count(html, "仅当对方屏幕显示此验证码时才允许。")).toBe(joins.length);
    expect(html).toContain("待你处理");
    expect(html).toContain(">拒绝<");
    expect(html).not.toContain("style=");
    expect(draw(createElement(JoinRequests, { items: [] }))).toBe("");
  });
});

function turn(over: Partial<ChatTurn>): ChatTurn {
  return { turnId: "c-9", at: "2026-12-10T10:00:00Z", origin: "principalStimulus", parentTurnId: null, ttftMs: 0, focus: null, userText: null, userAttachments: [], stimulus: null, recalledMemories: [], thinking: "", toolCalls: [], signals: [], replyText: "The importer fix is ready on its own branch. Merge it now?", skipped: false, tokens: 0, cost: 0, model: "", durationMs: 0, inputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, outputTokens: 0, traceId: null, attachments: [], ...over };
}

describe("a decision Lucia asked for", () => {
  const asked = turn({
    stimulus: {
      activation: "a-1",
      kind: "question",
      headline: "The importer fix is ready",
      mustConvey: [],
      askUser: "Merge it now?",
      taskIds: [],
      choices: [
        { label: "Merge", reply: "Merge nypi/fix-importer into main.", recommended: true },
        { label: "Not now", reply: "Keep nypi/fix-importer for now." },
      ],
    },
  });
  const item: Of<"decision"> = { kind: "decision", key: "decision:c-9", turnId: "c-9", headline: "The importer fix is ready", question: "Merge it now?", choices: ["Merge", "Not now"], since: asked.at };
  /** The bubble as the Live view draws it from the inbox, the turns, and what was sent or dismissed. */
  const bubble = (held: InboxItem[], turns: ChatTurn[], sent: { replyTo?: string; text: string; sentAt: string }[] = [], dismissed: ReadonlySet<string> = NONE) => {
    const decided = decisions(turns, sent);
    const waiting = waitingDecisions(held, settledNeeds(held, decided, dismissed));
    return draw(createElement(Turn, { turn: asked, decision: decided.get(asked.turnId), waiting: waiting.get(asked.turnId) }));
  };

  it("is one bubble while it waits: the mark, its choices as cards, and a quiet Dismiss", () => {
    const html = bubble([item], [asked]);
    expect(count(html, 'id="turn-c-9"')).toBe(1);
    expect(count(html, "待你处理</span>")).toBe(1);
    expect(html).toContain('role="group" aria-label="请选择"');
    expect(html).toContain(">Merge<");
    expect(count(html, ">忽略<")).toBe(1);
    // The same words once: the reply, not a second card of the headline or the question.
    expect(count(html, "The importer fix is ready")).toBe(1);
    expect(html).not.toContain("style=");
  });

  it("loses the mark and the Dismiss the moment a choice is on its way, and its cards settle", () => {
    const html = bubble([item], [asked], [{ replyTo: "c-9", text: "Merge nypi/fix-importer into main.", sentAt: "2026-12-10T10:00:30Z" }]);
    expect(html).not.toContain("待你处理");
    expect(html).not.toContain(">忽略<");
    expect(html).toContain('aria-label="已回答的选项"');
  });

  it("recognizes the implicit answer in a legacy user turn", () => {
    const reply = turn({ turnId: "c-10", at: "2026-12-10T10:02:00Z", origin: "userSay", userText: "Let me think.", replyText: "Sure." });
    const html = bubble([item], [asked, reply]);
    expect(html).not.toContain("待你处理");
    expect(html).toContain('aria-label="已回答的选项"');
  });

  it("loses them when dismissed, its choices retained in history", () => {
    const html = bubble([item], [asked], [], new Set([item.key]));
    expect(html).not.toContain("待你处理");
    expect(html).not.toContain(">忽略<");
    expect(html).toContain('aria-label="已回答的选项"');
  });

  it("wears no mark when the inbox does not hold it (acknowledged, or answered before)", () => {
    const html = bubble([], [asked]);
    expect(html).not.toContain("待你处理");
    expect(html).not.toContain(">忽略<");
  });

  it("is marked the same way when it asks in words alone", () => {
    const words = turn({ stimulus: { ...asked.stimulus!, choices: undefined } });
    const decided = decisions([words]);
    const html = draw(createElement(Turn, { turn: words, decision: decided.get(words.turnId), waiting: "decision:c-9" }));
    expect(count(html, "待你处理</span>")).toBe(1);
    expect(count(html, ">忽略<")).toBe(1);
    expect(html).not.toContain("请选择");
  });

  it("wears a calm 受理中 instead of the mark while an answer to it is being taken in, and so does that answer", () => {
    const pendingAnswer = turn({
      turnId: "c-10",
      at: "2026-12-10T10:01:00Z",
      origin: "userSay",
      input: { replyTo: "c-9", pending: true },
      userText: "Merge nypi/fix-importer into main.",
      replyText: "",
    });
    const turns = [asked, pendingAnswer];
    const decided = decisions(turns);
    const accepting = acceptingDecisions(turns);
    const waiting = waitingDecisions([item], settledNeeds([item], decided, NONE));
    const question = draw(createElement(Turn, { turn: asked, decision: decided.get("c-9"), waiting: waiting.get("c-9"), accepting: accepting.has("c-9") }));
    expect(question).toContain("受理中");
    expect(question).not.toContain("待你处理</span>");
    // It is still open: its cards and Dismiss stay, so another answer can be given.
    expect(question).toContain('role="group" aria-label="请选择"');
    const said = draw(createElement(Turn, { turn: pendingAnswer, accepting: accepting.has("c-10") }));
    expect(said).toContain("受理中");
    // Once an answer finishes, neither wears it.
    const done = acceptingDecisions([asked, { ...pendingAnswer, input: { replyTo: "c-9" } }]);
    expect(draw(createElement(Turn, { turn: asked, decision: decisions([asked]).get("c-9"), waiting: "decision:c-9", accepting: done.has("c-9") }))).not.toContain("受理中");
    expect(question).not.toContain("style=");
  });

  it("lets 受理中 go on the question and its unfinished answer once the decision is dismissed or closed", () => {
    const pendingAnswer = turn({
      turnId: "c-10",
      at: "2026-12-10T10:01:00Z",
      origin: "userSay",
      input: { replyTo: "c-9", pending: true },
      userText: "Merge nypi/fix-importer into main.",
      replyText: "",
    });
    const turns = [asked, pendingAnswer];
    const decided = decisions(turns);
    // Still open: both wear it.
    const open = acceptingDecisions(turns, [], openReplyTargets([item], turns, NONE));
    expect([...open].sort()).toEqual(["c-10", "c-9"]);
    for (const [inbox, dismissed] of [
      // Dismissed here, the board having saved it.
      [[item], new Set([item.key])],
      // Settled elsewhere: the snapshot no longer lists it.
      [[], NONE],
    ] as const) {
      const shut = openReplyTargets(inbox, turns, dismissed);
      const accepting = acceptingDecisions(turns, [], shut);
      expect(accepting.size).toBe(0);
      const waiting = waitingDecisions(inbox, settledNeeds(inbox, decided, dismissed));
      const question = draw(createElement(Turn, { turn: asked, decision: decided.get("c-9"), waiting: waiting.get("c-9"), accepting: accepting.has("c-9") }));
      expect(question).not.toContain("受理中");
      expect(question).not.toContain("待你处理</span>");
      expect(draw(createElement(Turn, { turn: pendingAnswer, accepting: accepting.has("c-10") }))).not.toContain("受理中");
    }
  });
});
