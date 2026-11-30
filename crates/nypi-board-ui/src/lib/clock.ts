// One clock per pace for the whole page (decision D119): every view that shows "4 min ago" or a
// running time reads the same tick, so they are drawn again together, once, rather than each on a
// timer of its own. A clock runs only while something reads it: its timer stops with its last
// reader, and a reader that comes later reads the time as it is, not as it was when the clock
// last ticked.

export interface Clock {
  /** For `useSyncExternalStore`: the same function for the clock's whole life. */
  subscribe: (listener: () => void) => () => void;
  /** The time of the last tick, or now when the clock rests and that tick is a pace old. */
  read: () => number;
}

const clocks = new Map<number, Clock>();

const hidden = () => typeof document !== "undefined" && document.hidden;

function makeClock(ms: number): Clock {
  let now = Date.now();
  let timer: ReturnType<typeof setInterval> | null = null;
  const listeners = new Set<() => void>();
  const tick = () => {
    // Out of sight, nothing ticks; back in sight, it catches up at once.
    if (hidden()) return;
    now = Date.now();
    listeners.forEach((listener) => listener());
  };
  // Brought up to date only when a whole pace old: two reads in one render must agree.
  const catchUp = () => {
    if (Date.now() - now >= ms) now = Date.now();
  };
  return {
    subscribe(listener) {
      listeners.add(listener);
      if (!timer) {
        catchUp();
        timer = setInterval(tick, ms);
        if (typeof document !== "undefined") document.addEventListener("visibilitychange", tick);
      }
      return () => {
        listeners.delete(listener);
        if (listeners.size || !timer) return;
        clearInterval(timer);
        timer = null;
        if (typeof document !== "undefined") document.removeEventListener("visibilitychange", tick);
      };
    },
    read() {
      if (!timer) catchUp();
      return now;
    },
  };
}

/** The page's clock that ticks every `ms`. */
export function clockOf(ms: number): Clock {
  let clock = clocks.get(ms);
  if (!clock) {
    clock = makeClock(ms);
    clocks.set(ms, clock);
  }
  return clock;
}
