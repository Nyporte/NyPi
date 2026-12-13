// Which decision the composer's draft still answers (decisions D171–D174). A draft addressed to a
// decision lets go of it once the decision is closed: answered in the conversation's record, settled
// on the board (gone from `Now.inbox`), or dismissed here after the board saved it. A message of the
// page's own still on its way is not a closing: its refusal puts the draft back with its target.
import type { InboxItem, Outcome } from "@/api/types";
import { type DecisionTurn, decisions } from "@/lib/decisions";
import { settledNeeds, waitingDecisions } from "@/lib/needs";

/** The decisions a draft may still address, by turn id, or null before the board's first snapshot
 * (nothing is known closed yet, so a draft restored from the tab keeps its target). Only the record
 * and confirmed dismissals count: the store's `settledNeeds` may also hold a send still on its way,
 * which a refusal undoes. */
export function openReplyTargets(inbox: readonly InboxItem[] | null, turns: readonly DecisionTurn[], dismissed: ReadonlySet<string>): ReadonlyMap<string, string> | null {
  if (!inbox) return null;
  return waitingDecisions(inbox, settledNeeds(inbox, decisions(turns), dismissed));
}

/** The draft's target as it stands: kept while it is open or while nothing is known yet. */
export function keptReplyTo(replyTo: string | undefined, open: ReadonlyMap<string, string> | null): string | undefined {
  if (!replyTo || !open) return replyTo;
  return open.has(replyTo) ? replyTo : undefined;
}

/** The target to put back with a refused message's words: a decision the user picked in the box
 * meanwhile (`picked`, another than the refused message's) stays as it is; else none when the board
 * said the decision had closed meanwhile (the words wait as a message of the user's own), nor when
 * something new was typed in the box since. */
export function reattachedReplyTo(target: string | undefined, outcome: Outcome | null, meanwhile: { typed: boolean; picked?: string }): string | undefined {
  if (meanwhile.picked && meanwhile.picked !== target) return meanwhile.picked;
  if (meanwhile.typed || outcome?.code === "decisionClosed") return undefined;
  return target;
}
