// The selected choice on a historical decision, or one whose reply is on its way.
import type { UserInput } from "@/api/types";

/** What is read of a turn. */
export interface DecisionTurn {
  turnId: string;
  at: string;
  origin: string;
  input?: UserInput;
  userText: string | null;
  userAttachments: readonly unknown[];
  stimulus: { choices?: readonly { reply: string }[] } | null;
}

/** What is read of a message sent and not yet recorded. */
export interface SentWords {
  text: string;
  sentAt: string;
  replyTo?: string;
}

/** A decision's standing and, for an answer, the choice
 * whose words the answer was (`picked`, else null when they answered in words of their own, or it
 * offered none). */
export type Decision = { state: "open" } | { state: "answered"; picked: number | null };

// One object for each standing, so a turn drawn from its standing (memoized by object) is not drawn
// again each time the standings are worked out anew.
const OPEN: Decision = { state: "open" };
const ANSWERED: Decision = { state: "answered", picked: null };
const PICKED: Decision[] = [];

function answered(picked: number | null): Decision {
  return picked === null ? ANSWERED : (PICKED[picked] ??= { state: "answered", picked });
}

/** The words a choice sends and the user's words compared: the same once spaces are set aside at
 * the ends and inside collapsed, so a reply edited only by a trailing space still counts as picked. */
function same(a: string, b: string): boolean {
  const norm = (s: string) => s.trim().replace(/\s+/g, " ");
  return norm(a) === norm(b) && norm(a) !== "";
}

/** The choice `words` picked, if any: the words whole, or the first of messages the hub joined into
 * one turn (a blank line between them, decision D136). */
export function pickedChoice(choices: readonly { reply: string }[], words: string | null | undefined): number | null {
  if (!words) return null;
  const first = words.split(/\n\s*\n/)[0];
  const at = choices.findIndex((c) => same(c.reply, words) || same(c.reply, first));
  return at >= 0 ? at : null;
}

function isUserSay(turn: DecisionTurn): boolean {
  return turn.origin === "userSay" && (!!turn.userText?.trim() || turn.userAttachments.length > 0);
}

/** Match answers to the turns they address, including pending sends, in conversation order.
 * The inbox remains the authority on dismissals and which cards still need a reply. */
export function decisions(turns: readonly DecisionTurn[], pending: readonly SentWords[] = []): Map<string, Decision> {
  const out = new Map<string, Decision>();
  const open = new Map<string, DecisionTurn>();
  // A completed lookup settles the same choice its initiating answer carried.
  const attemptedWords = new Map<string, string | null>();
  const resolve = (id: string, words: string | null) => {
    const turn = open.get(id);
    if (!turn) return;
    out.set(id, answered(pickedChoice(turn.stimulus?.choices ?? [], words)));
    open.delete(id);
  };
  for (const turn of turns) {
    if (turn.stimulus) {
      open.set(turn.turnId, turn);
      out.set(turn.turnId, OPEN);
    }
    const target = turn.input?.replyTo;
    if (turn.origin === "chatLookup" && target && !turn.input?.pending) {
      resolve(target, attemptedWords.get(target) ?? null);
    }
    if (!isUserSay(turn)) continue;
    if (turn.input?.pending) {
      if (target) attemptedWords.set(target, turn.userText);
      continue;
    }
    if (!turn.input) {
      // A recorded legacy user message advanced every decision then open.
      for (const id of open.keys()) resolve(id, turn.userText);
    } else if (turn.input.replyTo) resolve(turn.input.replyTo, turn.userText);
  }
  for (const message of pending) {
    if (message.replyTo) resolve(message.replyTo, message.text);
  }
  return out;
}

/** What is still being taken in (`受理中`): each decision an answer is on its way to, or addressed by
 * a recorded answer whose turn did not finish (`input.pending`, decision D174), and the user turns
 * that carry such an answer. A later turn that finishes an answer to the same decision lets both go,
 * and so does the decision's closing (dismissed, or gone from the inbox): with `open` known (the
 * decisions still open, by turn id; null before the board's first snapshot), a recorded unfinished
 * answer counts only while its decision is open. A message the page sent counts until its record
 * arrives, whatever the board says meanwhile. */
export function acceptingDecisions(turns: readonly DecisionTurn[], pending: readonly SentWords[] = [], open: ReadonlyMap<string, unknown> | null = null): ReadonlySet<string> {
  const carriers = new Map<string, string[]>();
  for (const turn of turns) {
    const target = turn.input?.replyTo;
    if (!target) continue;
    if (turn.input?.pending) {
      if (isUserSay(turn)) carriers.set(target, [...(carriers.get(target) ?? []), turn.turnId]);
    } else if (turn.origin === "chatLookup" || isUserSay(turn)) {
      carriers.delete(target);
    }
  }
  const accepting = new Set<string>();
  for (const [target, ids] of carriers) {
    if (open && !open.has(target)) continue;
    accepting.add(target);
    for (const id of ids) accepting.add(id);
  }
  for (const message of pending) if (message.replyTo) accepting.add(message.replyTo);
  return accepting.size ? accepting : NOTHING;
}

const NOTHING: ReadonlySet<string> = new Set();
