// Whether someone is looking at the page, as the board's live streams tell the hub (decision
// D104): a page out of sight (a hidden tab, NyPi.app's window closed or minimized) reconnects its
// streams with `passive=1`, which brings the same events without counting as a viewer, so the hub
// sends its notices (Telegram, the outbox) again. A short look away (switching tabs for a moment)
// changes nothing: only a page hidden for `AWAY_MS` goes passive; one seen again is active at once.

/** How long a page stays hidden before its streams stop counting as somebody reading. */
export const AWAY_MS = 20_000;

/** What the watcher needs of its surroundings; the page's own document and timers by default. */
export interface Surroundings {
  hidden(): boolean;
  /** Calls `changed` whenever visibility may have changed; returns how to stop. */
  listen(changed: () => void): () => void;
  setTimer(run: () => void, ms: number): number;
  clearTimer(id: number): void;
}

/** Whether the page is out of sight now. */
export function pageHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

const documentSurroundings: Surroundings = {
  hidden: pageHidden,
  listen: (changed) => {
    if (typeof document === "undefined") return () => {};
    document.addEventListener("visibilitychange", changed);
    return () => document.removeEventListener("visibilitychange", changed);
  },
  setTimer: (run, ms) => window.setTimeout(run, ms),
  clearTimer: (id) => window.clearTimeout(id),
};

/** Follow whether the page is attended. `onChange(passive)` is called each time it turns, never
 * twice the same way; `current()` says how it stands now (a page that opens hidden, in a window
 * NyPi.app keeps closed, starts passive). `opening()` is for a stream about to open: while the
 * page is hidden it opens passive at once, without the wait, since it is being opened anyway (a
 * retry after an error, a page stream opened out of sight); it does not call `onChange`, whose
 * caller is the one opening. Returns how to stop. */
export function watchAttendance(
  onChange: (passive: boolean) => void,
  around: Surroundings = documentSurroundings,
  awayMs: number = AWAY_MS,
): { current(): boolean; opening(): boolean; stop(): void } {
  let passive = around.hidden();
  let timer: number | null = null;
  const settle = (next: boolean) => {
    if (next === passive) return;
    passive = next;
    onChange(passive);
  };
  const changed = () => {
    if (around.hidden()) {
      if (timer === null && !passive) {
        timer = around.setTimer(() => {
          timer = null;
          if (around.hidden()) settle(true);
        }, awayMs);
      }
      return;
    }
    if (timer !== null) {
      around.clearTimer(timer);
      timer = null;
    }
    settle(false);
  };
  const unlisten = around.listen(changed);
  return {
    current: () => passive,
    opening: () => {
      if (around.hidden() && !passive) {
        passive = true;
        if (timer !== null) around.clearTimer(timer);
        timer = null;
      }
      return passive;
    },
    stop: () => {
      unlisten();
      if (timer !== null) around.clearTimer(timer);
      timer = null;
    },
  };
}

/** A live stream's address with `passive=1` added when the page is out of sight. */
export function liveAddress(query: string, passive: boolean): string {
  return `/api/live?${query}${passive ? "&passive=1" : ""}`;
}
