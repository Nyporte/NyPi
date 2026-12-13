// Merging a plane's flight with the pieces that stream in, as PlaneLive::take_delta and take_tool do
// in nypi-board-proto/src/planes.rs: a piece whose `seq` is not above the flight's is already in it.
import { TAIL_CHARS, type PlaneLive, type Step, type ToolLive } from "@/api/types";

/** Whether a piece is not the next one: one went missing between, and the flight must be read again. */
export function isGap(live: PlaneLive, seq: number): boolean {
  return seq > live.seq + 1;
}

/** The flight with a piece of reasoning or reply text taken in, or the same object when it is old.
 * Its step becomes thinking or writing, since `at` (when the piece came) unless it was that already.
 * With `trim` false the tail may run past `TAIL_CHARS` until `trimTail` is called, so a burst of
 * pieces taken in together cuts it once (`takePieces` in the store). */
export function takeDelta(live: PlaneLive, seq: number, thinking: boolean, text: string, at: string, trim = true): PlaneLive {
  if (seq <= live.seq) return live;
  if (thinking) {
    const step: Step = live.step.kind === "thinking" ? live.step : { kind: "thinking", since: at };
    return { ...live, seq, thinkingNow: true, thinking: live.thinking + text, step };
  }
  const step: Step = live.step.kind === "writing" ? live.step : { kind: "writing", since: at };
  const next = { ...live, seq, thinkingNow: false, text: live.text + text, step, tail: live.tail + text };
  return trim ? trimTail(next) : next;
}

/** The flight with its tail cut to its last `TAIL_CHARS` characters (code points, as the board counts
 * them), or the same object when it is within them. A tail no longer in UTF-16 units than the limit
 * is within it in code points too, so only a long one is counted. */
export function trimTail(live: PlaneLive): PlaneLive {
  if (live.tail.length <= TAIL_CHARS) return live;
  const chars = Array.from(live.tail);
  if (chars.length <= TAIL_CHARS) return live;
  return { ...live, tail: chars.slice(chars.length - TAIL_CHARS).join("") };
}

/** The flight as it stands once it ended: the board's own word for one that is over (`idle`). */
export function ended(live: PlaneLive): PlaneLive {
  return { ...live, step: { kind: "idle" }, thinkingNow: false };
}

/** The flight with a tool call that began or finished, or the same object when it is old. */
export function takeTool(live: PlaneLive, seq: number, tool: ToolLive): PlaneLive {
  if (seq <= live.seq) return live;
  const known = live.tools.findIndex((t) => t.callId === tool.callId);
  const tools = known >= 0 ? live.tools.map((t, i) => (i === known ? tool : t)) : [...live.tools, tool];
  return { ...live, seq, thinkingNow: false, tools };
}

/** Whether a snapshot should replace what is held: not when it is an older state of the same
 * flight, nor when it only names the flight held (`brief`, decision D120). */
export function acceptSnapshot(current: PlaneLive | null | undefined, next: PlaneLive): boolean {
  if (!current || current.id !== next.id) return true;
  return !next.brief && next.seq >= current.seq;
}

/** Whether `next`, of the same flight as `current`, should replace it: never a brief (the board
 * marks the home snapshot's, `brief`), and a whole flight when it is further on or when what is
 * held is only a brief. */
export function isFresher(next: PlaneLive, current: PlaneLive): boolean {
  if (next.brief) return false;
  return next.seq > current.seq || current.brief;
}

/** A flight that is doing nothing is no flight. */
export function isFlying(live: PlaneLive | null | undefined): boolean {
  return !!live && live.step.kind !== "idle";
}

/** A flight's tool calls in brief, for the quiet line a lookup shows while it runs. */
export function toolTally(tools: ToolLive[]): { running: number; done: number; failed: number; ms: number } {
  let running = 0;
  let done = 0;
  let failed = 0;
  let ms = 0;
  for (const t of tools) {
    if (t.status === "running") running += 1;
    else if (t.status === "failed") failed += 1;
    else done += 1;
    ms = Math.max(ms, t.durationMs ?? 0);
  }
  return { running, done, failed, ms };
}
