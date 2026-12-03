// The list of traces with its search, its window, and two rows of chips (what happened, and what
// began it) that combine; the newest first. Everything it is asked lives in the address. It is read
// for each question and kept current by the live stream's changed traces (decision D122): a trace
// shown takes its new summary in place, one that no longer answers leaves, and a new one comes in
// by time; it is read again only when the stream reconnected or missed some, or when a new trace
// may match the words searched for, which only the board can tell.
import clsx from "clsx";
import { CircleAlert, RotateCw, Search, TriangleAlert, Waypoints } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Link, useLocation, useNavigate, useSearchParams } from "react-router-dom";
import type { TraceList as TraceListData } from "@/api/types";
import { ago, cost, duration, pct } from "@/lib/format";
import { pageParams, traceListQuery, withoutKeys } from "@/lib/routes";
import { applyToList, type ListFilter } from "@/lib/traceIndex";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { Button, Empty, ErrorNote, PlaneDot, Skeleton, Spinner } from "@/components/ui";

/** What happened in a trace: `anomaly=` (running is one of them on the board's side). */
export const STATES: { id: string; label: string; title?: string }[] = [
  { id: "", label: "All" },
  { id: "running", label: "Running" },
  { id: "error", label: "Error" },
  { id: "retry", label: "Retry" },
  { id: "slow", label: "Slow", title: "Took longer than 30 seconds" },
  { id: "low_cache", label: "Low Cache", title: "Cache Hit under 50%" },
  { id: "unchecked", label: "Unchecked" },
];

/** What began it: `origin=`. */
export const ORIGINS: { id: string; label: string }[] = [
  { id: "", label: "Any" },
  { id: "user", label: "User" },
  { id: "autonomous", label: "Autonomous" },
];

const ORIGIN: Record<string, string> = { user: "User", schedule: "Schedule", webhook: "Webhook", dmn: "DMN", direct: "Direct" };

const PAGE = 200;
/** A new trace the search may match is asked for at most this often. */
const REREAD_MS = 1500;

// Where the list was scrolled, kept while the page lives, so a phone coming back from a trace
// finds its place again.
let keptScroll = { key: "", top: 0 };

export function TraceList({ selected, autoSelect }: { selected: string | null; autoSelect?: boolean }) {
  const navigate = useNavigate();
  const location = useLocation();
  const [params, setParams] = useSearchParams();
  const anomaly = params.get("anomaly") ?? "";
  const origin = params.get("origin") ?? "";
  const hours = Number(params.get("hours")) || 168;
  const q = params.get("q") ?? "";
  const [typed, setTyped] = useState(q);
  const [limit, setLimit] = useState(PAGE);
  const scroller = useRef<HTMLDivElement>(null);

  const set = (key: string, value: string) => {
    const next = pageParams(params);
    if (value) next.set(key, value);
    else next.delete(key);
    setParams(next, { replace: true });
  };
  // Words typed settle into the address after a breath; words the address brings (back, a link)
  // fill the field.
  const pushed = useRef(q);
  useEffect(() => {
    const words = typed.trim();
    if (words === pushed.current) return;
    const t = window.setTimeout(() => {
      pushed.current = words;
      set("q", words);
    }, 250);
    return () => window.clearTimeout(t);
  }, [typed]);
  useEffect(() => {
    if (q === pushed.current) return;
    pushed.current = q;
    setTyped(q);
  }, [q]);

  const filterKey = `${anomaly}|${origin}|${hours}|${q}`;
  useEffect(() => setLimit(PAGE), [filterKey]);

  const query = `/api/traces?${traceListQuery(params, limit)}`;
  const { data: read, error, loading, reload } = useApi<TraceListData>(query, undefined, { keep: true });
  const data = useFollowed(read, query, { anomaly, origin, q, hours }, reload);
  // What is shown answers these filters; while another answer is on its way, it is dimmed.
  const [shownFor, setShownFor] = useState(`${filterKey}|${limit}`);
  useEffect(() => setShownFor(`${filterKey}|${limit}`), [data]);
  const stale = loading && !!data && shownFor !== `${filterKey}|${limit}`;

  const listSearch = withoutKeys(location.search, ["span"]);
  // On a wide screen the newest trace opens beside the list rather than an empty pane.
  const first = data?.traces[0]?.id;
  useEffect(() => {
    if (autoSelect && !selected && first) navigate({ pathname: `/trace/${encodeURIComponent(first)}`, search: listSearch }, { replace: true });
  }, [autoSelect, selected, first, navigate, listSearch]);

  // Back on the list with the same filters: where it was.
  const hasData = !!data;
  useLayoutEffect(() => {
    if (hasData && scroller.current && keptScroll.key === filterKey) scroller.current.scrollTop = keptScroll.top;
  }, [hasData]);

  const filtered = !!(anomaly || origin || q);
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="space-y-2.5 border-b px-4 pb-3 pt-4">
        <label className="relative block">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
          <input className="field h-8 pl-8 text-sm touch:text-base" placeholder="Search traces" value={typed} onChange={(e) => setTyped(e.target.value)} aria-label="Search traces" />
        </label>
        <div className="flex items-center gap-2">
          {/* What began it: three ways, one choice. */}
          <div className="segmented" role="group" aria-label="What began it">
            {ORIGINS.map((x) => (
              <button key={x.id || "any"} type="button" aria-pressed={origin === x.id} onClick={() => set("origin", x.id)}>
                {x.label}
              </button>
            ))}
          </div>
          <span className="flex-1" />
          {stale && <Spinner className="h-3 w-3 shrink-0 text-ink-3" />}
          <select className="field h-8 w-auto text-sm touch:text-base" value={hours} onChange={(e) => set("hours", e.target.value === "168" ? "" : e.target.value)} aria-label="Time range">
            <option value={24}>24 h</option>
            <option value={72}>3 days</option>
            <option value={168}>7 days</option>
            <option value={720}>30 days</option>
          </select>
        </div>
        <ChipRow label="What happened" options={STATES} value={anomaly} onChange={(v) => set("anomaly", v)} />
      </div>
      <div
        ref={scroller}
        className={clsx("min-h-0 flex-1 overflow-y-auto transition-opacity duration-200", stale && "opacity-60")}
        aria-busy={stale || undefined}
        onScroll={(e) => (keptScroll = { key: filterKey, top: e.currentTarget.scrollTop })}
      >
        {!data ? (
          error ? <div className="p-4"><ErrorNote compact error={error} onRetry={reload} /></div> : <Skeleton lines={8} className="p-4" />
        ) : data.traces.length === 0 ? (
          <Empty compact icon={<Waypoints />} title="No traces here">
            {filtered ? "Nothing matches. Try another filter or a longer window." : "Nothing ran in this window yet."}
          </Empty>
        ) : (
          <ul className="py-1.5">
            {error && <li className="px-5 pb-1.5 pt-1"><ErrorNote stale error={error} onRetry={reload} /></li>}
            {data.traces.map((t) => (
              <li key={t.id} className="px-2">
                <Link
                  to={{ pathname: `/trace/${encodeURIComponent(t.id)}`, search: listSearch }}
                  className={clsx("block rounded-md px-3 py-2.5 transition-colors", selected === t.id ? "bg-raised shadow-soft ring-1 ring-ink/[0.06]" : "hover:bg-ink/[0.03]")}
                  aria-current={selected === t.id ? "page" : undefined}
                >
                  <div className="flex items-center gap-2">
                    <span className="flex w-[22px] shrink-0 -space-x-[2px]">
                      {t.planes.map((p) => (
                        <PlaneDot key={p} plane={p} className="h-[6px] w-[6px] ring-[1.5px] ring-surface" />
                      ))}
                    </span>
                    <span className="truncate text-sm font-medium text-ink">{t.title}</span>
                    <span className="flex-1" />
                    {t.status === "running" && <Spinner className="h-3 w-3 shrink-0 text-accent" />}
                    {(t.hasError || t.status === "error") && <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" aria-label="Error" />}
                    {t.hasRetry && <RotateCw className="h-3 w-3 shrink-0 text-warn" aria-label="Retried" />}
                    {t.uncheckedChange && <TriangleAlert className="h-3.5 w-3.5 shrink-0 text-warn" aria-label="Unchecked change" />}
                  </div>
                  <div className="num mt-1 flex items-center gap-1.5 overflow-hidden whitespace-nowrap pl-[30px] text-2xs text-ink-3">
                    <span>{ORIGIN[t.origin] ?? t.origin}</span>·<span>{ago(t.startedAt)}</span>·<span>{duration(t.durationMs)}</span>·<span>{cost(t.totalCost)}</span>
                    {t.cacheHitPct != null && (
                      <>
                        ·<span className={t.cacheHitPct < 50 ? "text-warn" : undefined}>{pct(t.cacheHitPct)}</span>
                      </>
                    )}
                    {t.rounds > 1 && <span className="tag ml-auto h-[17px]">R{t.rounds}</span>}
                  </div>
                </Link>
              </li>
            ))}
            {data.total > data.traces.length && (
              <li className="flex items-center gap-3 px-5 py-3 text-2xs text-ink-3">
                <span className="num">
                  Showing {data.traces.length} of {data.total}
                </span>
                <Button size="sm" variant="quiet" onClick={() => setLimit((n) => n + PAGE)} disabled={stale}>
                  {stale ? <Spinner className="h-3 w-3" /> : null}
                  Load more
                </Button>
              </li>
            )}
          </ul>
        )}
      </div>
    </div>
  );
}

/** `read`, the board's answer, with the stream's changed traces laid over it as they come (decision
 * D122); the list is read again (`reload`) when that cannot be done from the summaries alone. */
function useFollowed(read: TraceListData | null, query: string, filter: ListFilter, reload: () => void): TraceListData | null {
  const rev = useBoard((s) => s.traceRev);
  const sync = useBoard((s) => s.traceSync);
  const [shown, setShown] = useState<TraceListData | null>(read);
  // The index's count when the answer shown was asked for: what changed after it is laid over.
  const since = useRef(useBoard.getState().traceIndex.rev);
  const base = useRef<TraceListData | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const filterRef = useRef(filter);
  filterRef.current = filter;
  const again = useCallback(() => {
    if (timer.current !== undefined) return;
    timer.current = window.setTimeout(() => {
      timer.current = undefined;
      since.current = useBoard.getState().traceIndex.rev;
      reload();
    }, REREAD_MS);
  }, [reload]);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  // A new question is asked from the index as it stands now.
  useEffect(() => {
    since.current = useBoard.getState().traceIndex.rev;
  }, [query]);
  // The stream reconnected or missed some: read the list again.
  const firstSync = useRef(sync);
  useEffect(() => {
    if (sync === firstSync.current) return;
    since.current = useBoard.getState().traceIndex.rev;
    reload();
  }, [sync, reload]);
  useEffect(() => {
    if (!read) {
      setShown(null);
      return;
    }
    // A new answer is laid over from when it was asked; one shown already, from the last change.
    const from = read !== base.current ? read : (shown ?? read);
    base.current = read;
    const index = useBoard.getState().traceIndex;
    const { list, refetch } = applyToList(from, index, since.current, filterRef.current, Date.now());
    since.current = index.rev;
    if (list !== shown) setShown(list);
    if (refetch) again();
    // `shown` is what this effect itself sets.
  }, [read, rev, again]);
  return shown;
}

function ChipRow({ label, options, value, onChange, aside }: { label: string; options: { id: string; label: string; title?: string }[]; value: string; onChange: (id: string) => void; aside?: ReactNode }) {
  return (
    <div className="flex items-center gap-2">
      {/* Wrapped, not scrolled: a chip hidden past the panel's edge is one nobody finds. */}
      <div role="group" aria-label={label} className="flex min-w-0 flex-1 flex-wrap gap-1.5">
        {options.map((x) => (
          <button key={x.id || "all"} type="button" className="chip chip-sm shrink-0" title={x.title} data-on={value === x.id} aria-pressed={value === x.id} onClick={() => onChange(x.id)}>
            {x.label}
          </button>
        ))}
      </div>
      {aside}
    </div>
  );
}
