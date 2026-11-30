// A long list drawn a part at a time: the first items at once, so a page with hundreds of steps
// shows its top straight away, and the rest in chunks while the browser is otherwise idle, so the
// page stays responsive while it fills in. A list drawn whole that grows by a few (a live story, a
// new turn) is drawn whole at once: nothing drawn is taken away for a frame.
import { useEffect, useState } from "react";

const FIRST = 30;
const CHUNK = 40;

/** Where a list's drawing stands: of which subject, how many are drawn, of how many there were. */
export interface Progress {
  key: unknown;
  shown: number;
  count: number;
}

/** The progress for this render, from the last: a new subject starts again from the top; an item
 * that must be drawn is; and a list that was drawn whole and grew by no more than a chunk is drawn
 * whole again, rather than one item short until the next idle moment. */
export function progressOf(last: Progress | null, count: number, atLeast: number, chunk: number, first: number, key: unknown): Progress {
  if (!last || last.key !== key) return { key, shown: Math.max(first, atLeast + 1), count };
  let shown = Math.max(last.shown, atLeast + 1);
  const caughtUp = last.shown >= last.count;
  if (caughtUp && count > last.count && count - last.count <= chunk) shown = Math.max(shown, count);
  return shown === last.shown && count === last.count ? last : { key, shown, count };
}

/** How many of `count` items to draw now. `atLeast`: an item that must be drawn at once (one a deep
 * link points at). `chunk`: how many more each idle moment (fewer for heavy items, so one chunk
 * stays inside the moment). `key`: another subject starts again from the top. */
export function useProgressive(count: number, atLeast = 0, chunk = CHUNK, first = FIRST, key: unknown = null): number {
  const [state, setState] = useState<Progress>(() => progressOf(null, count, atLeast, chunk, first, key));
  const next = progressOf(state, count, atLeast, chunk, first, key);
  // Set while rendering, so this render already draws what it should (React renders it again
  // at once, before anything is shown).
  if (next !== state) setState(next);
  const { shown } = next;

  useEffect(() => {
    if (shown >= count) return;
    const idle = window.requestIdleCallback ?? ((run: () => void) => window.setTimeout(run, 16));
    const cancel = window.cancelIdleCallback ?? window.clearTimeout;
    const handle = idle(() => setState((s) => ({ ...s, shown: Math.min(s.count, s.shown + chunk) })));
    return () => cancel(handle);
  }, [shown, count, chunk]);

  return Math.min(count, shown);
}
