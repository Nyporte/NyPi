// Merging a plane's flight with the pieces that stream in, as PlaneLive::take_delta and take_tool do
// in nypi-board-proto/src/planes.rs: a piece whose `seq` is not above the flight's is already in it.
import { TAIL_CHARS, type PlaneLive, type ToolLive } from "@/api/types";

/** The flight with a piece of reasoning or reply text taken in, or the same object when it is old. */
export function takeDelta(live: PlaneLive, seq: number, thinking: boolean, text: string): PlaneLive {
  if (seq <= live.seq) return live;
  if (thinking) {
    return { ...live, seq, thinkingNow: true, thinking: live.thinking + text, step: "Thinking" };
  }
  let tail = live.tail + text;
  const chars = Array.from(tail);
  if (chars.length > TAIL_CHARS) tail = chars.slice(chars.length - TAIL_CHARS).join("");
  return { ...live, seq, thinkingNow: false, text: live.text + text, step: "Writing", tail };
}

/** The flight with a tool call that began or finished, or the same object when it is old. */
export function takeTool(live: PlaneLive, seq: number, tool: ToolLive): PlaneLive {
  if (seq <= live.seq) return live;
  const known = live.tools.findIndex((t) => t.callId === tool.callId);
  const tools = known >= 0 ? live.tools.map((t, i) => (i === known ? tool : t)) : [...live.tools, tool];
  return { ...live, seq, thinkingNow: false, tools };
}

/** Whether a snapshot should replace what is held: not when it is an older state of the same flight. */
export function acceptSnapshot(current: PlaneLive | null | undefined, next: PlaneLive): boolean {
  if (!current) return true;
  return !(current.id === next.id && next.seq < current.seq);
}

/** A flight that is doing nothing is no flight. */
export function isFlying(live: PlaneLive | null | undefined): boolean {
  return !!live && live.step !== "" && live.step !== "idle";
}
