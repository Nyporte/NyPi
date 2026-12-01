// Text that streams in is shown at a steady pace, not in the bursts it arrives in. The model and the
// network deliver a reply unevenly (a dozen words at once, then a pause); the page keeps a small
// buffer and reveals it at the rate the text has been arriving, so the words flow evenly a fraction
// of a second behind, a word at a time. The speed eases toward that rate instead of jumping, is held
// to a reading pace unless the text runs well ahead, the buffer is drained in a second and a half once the
// reply is done, and text far behind (a tab that was hidden) is skipped to rather than played back.

/** How far behind what has arrived the reveal aims to be, in seconds. */
export const LAG_S = 0.6;
/** The slowest reveal, and the fastest while the text does not run ahead, in characters a second. */
export const MIN_CPS = 20;
export const MAX_CPS = 90;
/** How long the speed takes to settle on a new rate, in seconds. */
const EASE_S = 0.5;
/** How long a buffer left when the reply is done takes to show. */
const FINISH_S = 1.5;
/** How far ahead the text may run, in seconds of reveal, before the pace gives way to it. */
const AHEAD_S = 2.5;
/** The window the arrival rate is measured over, in milliseconds. */
const WINDOW_MS = 1500;
/** Characters behind past which the reveal skips ahead instead of catching up. */
const SKIP_AFTER = 3000;

export interface Pace {
  /** Characters shown, fractional between frames. */
  shown: number;
  /** The reveal's speed now, in characters a second. */
  speed: number;
  /** When the text reached which length, over the last `WINDOW_MS`. */
  arrivals: { at: number; length: number }[];
  /** Once the text is whole: the speed that shows what is left in `FINISH_S`, set then. */
  drain?: number;
}

export function startPace(shown: number, at: number): Pace {
  return { shown, speed: 0, arrivals: [{ at, length: shown }] };
}

/** The reveal one frame on: `length` is how much text has arrived, `at` the time now (ms), `dt` the
 * frame's length (s), `done` whether the text is whole. */
export function stepPace(pace: Pace, length: number, at: number, dt: number, done: boolean): Pace {
  const last = pace.arrivals[pace.arrivals.length - 1];
  let arrivals = last && last.length === length ? pace.arrivals : [...pace.arrivals, { at, length }];
  // Keep one sample older than the window, so the rate always spans it.
  const older = arrivals.findIndex((a) => a.at >= at - WINDOW_MS);
  if (older > 1) arrivals = arrivals.slice(older - 1);
  const first = arrivals[0];
  const span = Math.max(0.5, (at - first.at) / 1000);
  const rate = Math.max(0, (length - first.length) / span);
  const backlog = Math.max(0, length - pace.shown);
  if (backlog > SKIP_AFTER) return { shown: length - Math.min(300, LAG_S * Math.max(rate, MIN_CPS)), speed: Math.min(rate, MAX_CPS), arrivals };
  const drain = done ? (pace.drain ?? Math.max(MIN_CPS, backlog / FINISH_S)) : undefined;
  // Reveal as fast as the text comes, a little faster or slower to hold the buffer at LAG_S.
  let want = rate + (backlog - rate * LAG_S) / 0.6;
  if (drain !== undefined) want = Math.max(want, drain);
  want = Math.min(Math.max(MAX_CPS, backlog / AHEAD_S, drain ?? 0), Math.max(backlog > 0 ? MIN_CPS : 0, want));
  const speed = pace.speed + (want - pace.speed) * Math.min(1, dt / EASE_S);
  const shown = Math.min(length, pace.shown + Math.max(speed, backlog > 0 ? MIN_CPS : 0) * dt);
  return { shown, speed, arrivals, drain };
}

const words = typeof Intl !== "undefined" && "Segmenter" in Intl ? new Intl.Segmenter(undefined, { granularity: "word" }) : null;

/** Where the last whole word at or before `count` ends: a reveal shows whole words, never half of
 * one (a CJK word is a character or two, as `Intl.Segmenter` finds them). */
export function wordEnd(text: string, count: number): number {
  const at = Math.max(0, Math.min(text.length, Math.floor(count)));
  if (at === text.length || at === 0) return at;
  if (!words) {
    const space = text.lastIndexOf(" ", at);
    return space > 0 ? space : at;
  }
  const from = Math.max(0, at - 64);
  let end = from;
  for (const part of words.segment(text.slice(from, at + 64))) {
    const stop = from + part.index + part.segment.length;
    if (stop > at) break;
    end = stop;
  }
  return end;
}

/** `text` up to `count` code units, never ending inside a surrogate pair. */
export function cutAt(text: string, count: number): string {
  let end = Math.max(0, Math.min(text.length, Math.floor(count)));
  const code = text.charCodeAt(end - 1);
  if (end > 0 && code >= 0xd800 && code <= 0xdbff) end -= 1;
  return text.slice(0, end);
}

/** Markdown being written, in its blocks: split after each blank line outside a code fence, each
 * with where it starts. A block is parsed alone, so only the one being written is parsed again. */
export function blocksOf(text: string): { at: number; text: string }[] {
  const cuts = [0];
  let fence: string | null = null;
  let at = 0;
  let blank = false;
  for (const line of text.split("\n")) {
    const next = at + line.length + 1;
    const marker = /^\s{0,3}(`{3,}|~{3,})/.exec(line)?.[1];
    if (fence === null && blank && line.trim() !== "" && at > 0) cuts.push(at);
    if (marker && (fence === null || (marker[0] === fence[0] && marker.length >= fence.length))) {
      fence = fence === null ? marker : null;
    }
    blank = fence === null && line.trim() === "";
    at = next;
  }
  return cuts.map((cut, i) => ({ at: cut, text: text.slice(cut, cuts[i + 1] ?? text.length) })).filter((b) => b.text);
}

/** What each reply being written has shown so far, by the turn it writes (the flight's `turnId`,
 * decision D127): the record of that turn, when it arrives, goes on from there. A few at most are
 * written at once (a reply, its lookup); the oldest is let go past `HANDOVERS`. */
const handedOver = new Map<string, string>();
const HANDOVERS = 8;

export function noteShown(turnId: string | undefined, text: string): void {
  if (!turnId) return;
  handedOver.delete(turnId);
  if (!text) return;
  handedOver.set(turnId, text);
  if (handedOver.size > HANDOVERS) handedOver.delete(handedOver.keys().next().value!);
}

/** Where the record of turn `turnId` should begin its reveal: where its reply being written left
 * off, when that had not shown it all. Asked again for the same turn, the same answer (React may
 * build a view twice); `endHandover` once that reveal is over. */
export function takeHandover(turnId: string, full: string): number | null {
  const shown = handedOver.get(turnId)?.trimEnd();
  // The record is the reply as kept (markers off, scrubbed): it goes on only from words it shares.
  if (!shown || shown.length >= full.length || !full.startsWith(shown)) return null;
  return shown.length;
}

export function endHandover(turnId: string): void {
  handedOver.delete(turnId);
}
