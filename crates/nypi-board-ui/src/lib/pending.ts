// Which messages the user just sent the conversation's record now holds, so their bubbles give way
// to the recorded turns one for one. A sent message becomes part of a user turn recorded after the
// user turn that was newest when it was sent; the hub joins messages said before chat took the
// first up into one turn, a blank line between them (decision D136). So each message claims the
// next stretch of a turn's words, in the order they were sent, and a stretch claimed once is never
// claimed again: "好" sent twice is two bubbles until the second "好" is recorded too.
//
// A message with files (decision D141) is known by them: each upload is kept under a path of its
// own, so a turn naming one of its paths is its turn, whatever the words; its words, if any, still
// claim their stretch there, so the same words sent again alone wait for their own. The hub keeps
// no more than eight files a turn; a message whose files all fell past that is known by its words
// (one of files alone is then never known, and its bubble stays until the view is opened again).

/** What is matched of a message sent: its words (trimmed as sent, empty with files alone), the files
 * it named, the newest user turn when it was sent, and when. */
export interface Sent {
  text: string;
  attachments?: readonly { path: string }[];
  lastUserTurnId: string | null;
  sentAt: string;
}

/** What is matched of a turn. */
export interface RecordedTurn {
  turnId: string;
  at: string;
  origin: string;
  userText: string | null;
  userAttachments: readonly { path: string }[];
}

/** The most files the hub keeps in one turn (`attachments::MAX_PER_MESSAGE`). */
const TURN_FILES = 8;

/** How far into each turn's words messages have claimed, by turn id. Kept between reconciliations:
 * a message dropped once must not leave its stretch for the next one to claim. */
export type Claims = ReadonlyMap<string, number>;

/** The messages still not in the record, and the claims with those just found added (and those of
 * turns no longer in the record let go). `pending` is in the order it was sent. Returns the same
 * arrays and map when nothing changed. */
export function reconcile<P extends Sent>(pending: readonly P[], turns: readonly RecordedTurn[], claims: Claims): { pending: readonly P[]; claims: Claims } {
  const said = turns.filter(isSaid);
  let next: Map<string, number> | null = null;
  const left: P[] = [];
  for (const p of pending) {
    const now: Claims = next ?? claims;
    const hit = claimIn(p, turns, said, now);
    if (!hit) {
      left.push(p);
      continue;
    }
    next ??= new Map(claims);
    next.set(hit.turnId, hit.end);
  }
  // Claims of turns gone from the window are let go, so the map stays as small as the window.
  const held = new Set(said.map((t) => t.turnId));
  let pruned = next;
  for (const id of (next ?? claims).keys()) {
    if (held.has(id)) continue;
    pruned ??= new Map(claims);
    pruned.delete(id);
  }
  return { pending: left.length === pending.length ? pending : left, claims: pruned ?? claims };
}

/** The turn and the end of the stretch of its words `p` claims, if a turn after it was sent holds
 * them next. */
function claimIn(p: Sent, turns: readonly RecordedTurn[], said: readonly RecordedTurn[], claims: Claims): { turnId: string; end: number } | null {
  const paths = p.attachments?.map((a) => a.path) ?? [];
  for (const turn of after(p, turns, said)) {
    const words = turn.userText ?? "";
    const from = claims.get(turn.turnId) ?? 0;
    if (paths.length) {
      if (turn.userAttachments.some((a) => paths.includes(a.path))) {
        const end = p.text ? stretchEnd(words, from, p.text) : null;
        return { turnId: turn.turnId, end: end ?? from };
      }
      // Files are told by their paths: only a full turn may have dropped these, and then only the
      // words can tell (files alone cannot: another message's files may fill the turn).
      if (turn.userAttachments.length < TURN_FILES || !p.text) continue;
    }
    const end = stretchEnd(words, from, p.text);
    if (end !== null) return { turnId: turn.turnId, end };
  }
  return null;
}

/** The user turns recorded after `p` was sent: those after the newest one then, or, when that one is
 * gone from the window, those recorded since it was sent. */
function after(p: Sent, turns: readonly RecordedTurn[], said: readonly RecordedTurn[]): readonly RecordedTurn[] {
  if (p.lastUserTurnId === null) return said;
  const at = turns.findIndex((t) => t.turnId === p.lastUserTurnId);
  if (at >= 0) return turns.slice(at + 1).filter(isSaid);
  const sent = Date.parse(p.sentAt);
  return said.filter((t) => Date.parse(t.at) >= sent);
}

function isSaid(turn: RecordedTurn): boolean {
  return turn.origin === "userSay" && (!!turn.userText || turn.userAttachments.length > 0);
}

/** Where `text` ends in `words` when the stretch from `from` on (past the blank line between joined
 * messages) is exactly it, ending at the end or at a line break; else null. */
function stretchEnd(words: string, from: number, text: string): number | null {
  let start = from;
  while (start < words.length && /\s/.test(words[start])) start++;
  if (!text || !words.startsWith(text, start)) return null;
  const end = start + text.length;
  if (!/^\s*(\n|$)/.test(words.slice(end))) return null;
  return end;
}
