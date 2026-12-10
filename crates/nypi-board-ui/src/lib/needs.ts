// What waits on the user, as the conversation draws it (decision D146). The board's inbox
// (`Now.inbox`) is the one list of it; here it is only placed: a decision Lucia asked for is the
// bubble of its own turn, marked while it waits, and everything else (an approval, a machine asking
// to join, an alert, and a task's own question where no chat is in front) is an entity of Lucia's at
// the conversation's tail. Nothing is drawn twice, and nothing here decides what waits: only which
// of it the page already knows is settled, before the board's next snapshot says so.
import type { InboxItem } from "@/api/types";
import type { Decision } from "./decisions";

/** An inbox item drawn at the conversation's tail: every kind but a decision. */
export type TailNeed = Exclude<InboxItem, { kind: "decision" }>;

/** The DOM id of a turn's bubble. */
export function turnAnchor(turnId: string): string {
  return `turn-${turnId}`;
}

/** The DOM id of the entity an inbox item is drawn as: a decision is its turn's bubble, anything
 * else an entity of its own. */
export function needAnchor(item: InboxItem): string {
  return item.kind === "decision" ? turnAnchor(item.turnId) : `need-${item.key}`;
}

/** The inbox keys the page knows are settled ahead of the board's next snapshot: what the user
 * dismissed here, and each decision they have answered since (a turn the stream brought, or a
 * message on its way: `decided`). Only keys the inbox still holds, so it never grows; `before` is
 * given back when it already says the same, so what reads it is not drawn again. */
export function settledNeeds(
  inbox: readonly InboxItem[],
  decided: ReadonlyMap<string, Decision>,
  dismissed: ReadonlySet<string>,
  before: ReadonlySet<string> = NONE,
): ReadonlySet<string> {
  const settled = new Set<string>();
  for (const item of inbox) {
    if (dismissed.has(item.key) || (item.kind === "decision" && decided.get(item.turnId)?.state === "answered")) settled.add(item.key);
  }
  if (settled.size === before.size && [...settled].every((key) => before.has(key))) return before;
  return settled;
}

const NONE: ReadonlySet<string> = new Set();

/** How many items wait, as the page knows it: the inbox less what is settled here. */
export function openCount(inbox: readonly InboxItem[] | undefined, settled: ReadonlySet<string>): number {
  if (!inbox) return 0;
  if (!settled.size) return inbox.length;
  let open = 0;
  for (const item of inbox) if (!settled.has(item.key)) open += 1;
  return open;
}

/** The turns that wait on the user, by turn id, each with the inbox key that dismisses it. */
export function waitingDecisions(inbox: readonly InboxItem[], settled: ReadonlySet<string>): Map<string, string> {
  const waiting = new Map<string, string>();
  for (const item of inbox) {
    if (item.kind === "decision" && !settled.has(item.key)) waiting.set(item.turnId, item.key);
  }
  return waiting;
}

/** Where each kind stands at the tail, top to bottom: what can wait for a glance first, and what
 * somebody is waiting on (a paused tool call, a person at another screen) nearest the box the user
 * talks in. */
const TAIL_ORDER: Record<TailNeed["kind"], number> = { alert: 0, stuck: 1, blocked: 2, approval: 3, join: 4 };

/** The entities of the conversation's tail, in the order they are drawn; items of a kind keep the
 * inbox's order. */
export function tailNeeds(inbox: readonly InboxItem[], settled: ReadonlySet<string>): TailNeed[] {
  const tail = inbox.filter((item): item is TailNeed => item.kind !== "decision" && !settled.has(item.key));
  return tail.sort((a, b) => TAIL_ORDER[a.kind] - TAIL_ORDER[b.kind]);
}

/** Every open entity by its DOM id, in the order the conversation draws them, top to bottom: the
 * turns that wait where they stand, then the tail. A decision whose turn the page does not hold yet
 * is left out until it does. */
export function needOrder(turns: readonly { turnId: string }[], waiting: ReadonlyMap<string, string>, tail: readonly TailNeed[]): string[] {
  const order: string[] = [];
  if (waiting.size) {
    for (const turn of turns) if (waiting.has(turn.turnId)) order.push(turnAnchor(turn.turnId));
  }
  for (const item of tail) order.push(needAnchor(item));
  return order;
}

/** An entity the reader was led to, and where it stood among the open ones then. */
export interface Visit {
  anchor: string;
  index: number;
}

/** Where "what waits" leads next: the first open entity, then the one after the last visited, round
 * again from the top after the last; when the one visited is gone (answered), the one now in its
 * place. Null when nothing waits. */
export function nextNeed(order: readonly string[], last: Visit | null): Visit | null {
  if (!order.length) return null;
  if (!last) return { anchor: order[0], index: 0 };
  const at = order.indexOf(last.anchor);
  const index = at >= 0 ? (at + 1) % order.length : last.index % order.length;
  return { anchor: order[index], index };
}

/** The entity an approval's or a join request's link names (`/?approval=<id>`, `/?join=<code>`), if
 * it still waits. */
export function linkedNeed(inbox: readonly InboxItem[], approval: string | null, join: string | null): string | null {
  for (const item of inbox) {
    if (approval && item.kind === "approval" && item.id === approval) return needAnchor(item);
    if (join && item.kind === "join" && (item.code === join || item.id === join)) return needAnchor(item);
  }
  return null;
}
