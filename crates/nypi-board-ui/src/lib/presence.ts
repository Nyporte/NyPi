// Things that come and go (a drawer, a popover, a revealed block) without an animation library:
// they enter with a CSS animation, and stay in the page for their way out so CSS can play that
// too. The animations run on the compositor; nothing measures the page or runs a frame loop.
import { useEffect, useState } from "react";

/** Whether something kept in the page for its way out still needs a timer to take it away: only
 * while it is closed and still kept. A row that starts closed never was, and needs none (a list of
 * a few hundred collapsed rows set as many timers on mounting). */
export function exitPending(open: boolean, kept: boolean): boolean {
  return !open && kept;
}

/** Whether to keep it in the page (`mounted`) and whether it is on its way out (`leaving`):
 * mounted at once when it opens, kept for `ms` after it closes. */
export function usePresence(open: boolean, ms = 180): { mounted: boolean; leaving: boolean } {
  const [kept, setKept] = useState(open);
  // Kept from the render it opens in, not an effect later.
  if (open && !kept) setKept(true);
  const leaving = exitPending(open, kept);
  useEffect(() => {
    if (!leaving) return;
    const timer = window.setTimeout(() => setKept(false), ms);
    return () => window.clearTimeout(timer);
  }, [leaving, ms]);
  return { mounted: open || kept, leaving };
}
