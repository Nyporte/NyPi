// The choices the Principal offers beneath one of chat's replies (decision D144): whether a decision
// is still open or the user has answered it since, and which choice the answer was. A decision is
// answered once the user said anything after it (a recorded turn, or a message sent and not yet
// recorded): the conversation moved on, so its cards settle into a quiet line instead of calling
// for a click while the reader scrolls back.

/** What is read of a turn. */
export interface DecisionTurn {
  turnId: string;
  at: string;
  origin: string;
  userText: string | null;
  userAttachments: readonly unknown[];
  stimulus: { choices?: readonly { reply: string }[] } | null;
}

/** What is read of a message sent and not yet recorded. */
export interface SentWords {
  text: string;
  sentAt: string;
}

/** A decision's standing: `open` until the user says anything after it; once `answered`, the choice
 * whose words the answer was (`picked`, else null when they answered in words of their own). */
export type Decision = { state: "open" } | { state: "answered"; picked: number | null };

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
  return turn.origin === "userSay" && (!!turn.userText || turn.userAttachments.length > 0);
}

/** The standing of every turn that offers choices, by turn id (other turns are left out). `pending`
 * are the messages sent and not yet recorded, oldest first. */
export function decisions(turns: readonly DecisionTurn[], pending: readonly SentWords[] = []): Map<string, Decision> {
  const out = new Map<string, Decision>();
  // The first words the user said after each turn, found walking back once.
  let next: string | null | undefined;
  let saidAfter = false;
  for (let i = turns.length - 1; i >= 0; i--) {
    const turn = turns[i];
    const choices = turn.stimulus?.choices;
    if (choices?.length) {
      if (saidAfter) {
        out.set(turn.turnId, { state: "answered", picked: pickedChoice(choices, next) });
      } else {
        // Nothing recorded after it: a message sent since it arrived answers it.
        const since = pending.find((p) => Date.parse(p.sentAt) >= Date.parse(turn.at));
        out.set(turn.turnId, since ? { state: "answered", picked: pickedChoice(choices, since.text) } : { state: "open" });
      }
    }
    if (isUserSay(turn)) {
      saidAfter = true;
      next = turn.userText;
    }
  }
  return out;
}
