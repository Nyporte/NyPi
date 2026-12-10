// Reading one endpoint for a view. The latest address wins; a poll never cuts short a read still on
// its way (the board would go on computing it anyway); polling rests while the tab is hidden and
// reads once on return; a failed refresh keeps what is shown (`error` then says it is stale); and,
// with `keep`, `stale` says what is shown answers an address asked for before.
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { get, Locked } from "@/api/client";
import { clockOf } from "./clock";

export interface Loaded<T> {
  data: T | null;
  /** Why the last read failed. With `data` still set, what is shown is the last good answer. */
  error: string | null;
  /** A read is on its way. */
  loading: boolean;
  /** With `keep`: what is shown answers another address than the one asked for now, whose own
   * answer is still on its way (a filter changed), so a view dims it. Never for a poll or a read
   * again of the same address. */
  stale: boolean;
  reload: () => void;
  set: (data: T | ((was: T | null) => T)) => void;
}

export interface ApiOptions {
  /** Keep what is shown while another address loads (a filter that changed, a read again), instead of
   * clearing it: for lists that should not flash empty. Off: a new subject starts blank. */
  keep?: boolean;
}

/** Whether what is shown is another address's answer, awaited for `path`: kept (`keep`), shown,
 * from another address than `path`, and `path`'s own read not yet settled (still `loading`, or
 * not yet begun in the render the address changed). A failed read for `path` ends it: the view
 * then shows the error beside the last answer instead. */
export function isStale(at: { keep: boolean; path: string | null; hasData: boolean; shownFor: string | null; settledFor: string | null; loading: boolean }): boolean {
  if (!at.keep || !at.path || !at.hasData || at.shownFor === at.path) return false;
  return at.loading || at.settledFor !== at.path;
}

export function useApi<T>(path: string | null, refreshMs?: number, opts: ApiOptions = {}): Loaded<T> {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState<boolean>(!!path);
  const round = useRef(0);
  const inFlight = useRef(false);
  const shownPath = useRef<string | null>(null);
  // The address the shown answer is of, and the last address whose read settled, for `stale`.
  const [shownFor, setShownFor] = useState<string | null>(null);
  const [settledFor, setSettledFor] = useState<string | null>(null);
  const currentPath = useRef(path);
  currentPath.current = path;
  const reading = useRef<AbortController | null>(null);
  const [tick, setTick] = useState(0);
  const keep = !!opts.keep;

  // A poll tick: skipped while a read is still on its way.
  const poll = useCallback(() => {
    if (!inFlight.current) setTick((t) => t + 1);
  }, []);
  const reload = useCallback(() => setTick((t) => t + 1), []);

  useEffect(() => {
    if (!path) {
      setLoading(false);
      return;
    }
    if (shownPath.current !== path && !keep && shownPath.current !== null) {
      // Another subject: what was shown is not its answer.
      setData(null);
      setError(null);
    }
    const mine = ++round.current;
    const abort = new AbortController();
    reading.current = abort;
    inFlight.current = true;
    setLoading(true);
    get<T>(path, abort.signal)
      // The answer and the end of loading in one render, not two.
      .then((value) => {
        if (round.current !== mine) return;
        inFlight.current = false;
        shownPath.current = path;
        setData(value);
        setShownFor(path);
        setSettledFor(path);
        setError(null);
        setLoading(false);
      })
      .catch((e: unknown) => {
        if (round.current !== mine) return;
        inFlight.current = false;
        setLoading(false);
        if (abort.signal.aborted) return;
        setSettledFor(path);
        if (!(e instanceof Locked)) setError(e instanceof Error ? e.message : String(e));
      });
    // Only a new address cuts a read short; a reload leaves it to finish (its answer is ignored).
    return () => {
      if (currentPath.current !== path) abort.abort();
    };
  }, [path, tick, keep]);

  // The view going away: drop its read.
  useEffect(
    () => () => {
      round.current += 1;
      reading.current?.abort();
    },
    [],
  );

  useEffect(() => {
    if (!refreshMs || !path) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) poll();
    }, refreshMs);
    const onVisible = () => {
      if (!document.hidden) poll();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refreshMs, path, poll]);

  const stale = isStale({ keep, path, hasData: data !== null, shownFor, settledFor, loading });
  return { data, error, loading, stale, reload, set: setData };
}

/** The current time, ticking every `ms` on the page's one clock of that pace (`lib/clock`), for
 * clocks and "4 min ago". Drawn to text (a test), it is the time the clock reads then. */
export function useNowTick(ms = 15_000): number {
  const clock = clockOf(ms);
  return useSyncExternalStore(clock.subscribe, clock.read, clock.read);
}
