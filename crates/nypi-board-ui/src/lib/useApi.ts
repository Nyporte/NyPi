// Reading one endpoint for a view: the latest answer wins, and a reload keeps what is shown meanwhile.
import { useCallback, useEffect, useRef, useState } from "react";
import { get, Locked } from "@/api/client";

export interface Loaded<T> {
  data: T | null;
  error: string | null;
  loading: boolean;
  reload: () => void;
  set: (data: T) => void;
}

export function useApi<T>(path: string | null, refreshMs?: number): Loaded<T> {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState<boolean>(!!path);
  const round = useRef(0);
  const [tick, setTick] = useState(0);
  const reload = useCallback(() => setTick((t) => t + 1), []);

  useEffect(() => {
    if (!path) {
      setLoading(false);
      return;
    }
    const mine = ++round.current;
    const abort = new AbortController();
    setLoading(true);
    get<T>(path, abort.signal)
      .then((value) => {
        if (round.current !== mine) return;
        setData(value);
        setError(null);
      })
      .catch((e: unknown) => {
        if (round.current !== mine || abort.signal.aborted) return;
        if (!(e instanceof Locked)) setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => {
        if (round.current === mine) setLoading(false);
      });
    return () => abort.abort();
  }, [path, tick]);

  useEffect(() => {
    if (!refreshMs || !path) return;
    const timer = window.setInterval(reload, refreshMs);
    return () => window.clearInterval(timer);
  }, [refreshMs, path, reload]);

  return { data, error, loading, reload, set: setData };
}

/** The current time, ticking every `ms`, for clocks and "4 min ago". */
export function useNowTick(ms = 15_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), ms);
    return () => window.clearInterval(timer);
  }, [ms]);
  return now;
}
