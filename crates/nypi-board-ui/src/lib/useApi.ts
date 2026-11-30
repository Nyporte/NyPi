// Reading one endpoint for a view. The latest address wins; a poll never cuts short a read still on
// its way (the board would go on computing it anyway); polling rests while the tab is hidden and
// reads once on return; and a failed refresh keeps what is shown (`error` then says it is stale).
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { get, Locked } from "@/api/client";
import { clockOf } from "./clock";

export interface Loaded<T> {
  data: T | null;
  /** Why the last read failed. With `data` still set, what is shown is the last good answer. */
  error: string | null;
  /** A read is on its way. */
  loading: boolean;
  reload: () => void;
  set: (data: T | ((was: T | null) => T)) => void;
}

export interface ApiOptions {
  /** Keep what is shown while another address loads (a filter or a pace that changed), instead of
   * clearing it: for lists that should not flash empty. Off: a new subject starts blank. */
  keep?: boolean;
}

export function useApi<T>(path: string | null, refreshMs?: number, opts: ApiOptions = {}): Loaded<T> {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState<boolean>(!!path);
  const round = useRef(0);
  const inFlight = useRef(false);
  const shownPath = useRef<string | null>(null);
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
        setError(null);
        setLoading(false);
      })
      .catch((e: unknown) => {
        if (round.current !== mine) return;
        inFlight.current = false;
        setLoading(false);
        if (abort.signal.aborted) return;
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

  return { data, error, loading, reload, set: setData };
}

/** `value`, once it has held still for `ms`: a key that changes in bursts asks the server once.
 * Until `ready`, and on the first render it is, the value is taken as it is: the first real key
 * should not wait, nor be asked for twice. */
export function useSettled<T>(value: T, ms: number, ready = true): T {
  const [settled, setSettled] = useState(value);
  const wasReady = useRef(ready);
  const prompt = !ready || !wasReady.current;
  wasReady.current = ready;
  useEffect(() => {
    if (Object.is(value, settled)) return;
    if (prompt) {
      setSettled(value);
      return;
    }
    const timer = window.setTimeout(() => setSettled(value), ms);
    return () => window.clearTimeout(timer);
  }, [value, settled, ms, prompt]);
  return prompt ? value : settled;
}

/** The current time, ticking every `ms` on the page's one clock of that pace (`lib/clock`), for
 * clocks and "4 min ago". */
export function useNowTick(ms = 15_000): number {
  const clock = clockOf(ms);
  return useSyncExternalStore(clock.subscribe, clock.read);
}
