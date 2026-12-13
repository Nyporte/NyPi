// The list of traces with its search, its window, and two rows of chips (what happened, and what
// began it) that combine; the newest first. Everything it is asked lives in the address. It is read
// for each question and kept current by the live stream's changed traces (decision D122): a trace
// shown takes its new summary in place, one that no longer answers leaves, and a new one comes in
// by time; it is read again only when the stream reconnected or missed some, or when a new trace
// may match the words searched for, which only the board can tell. A long list (pages loaded one
// after another) draws only the rows near what can be seen (lib/windowing.ts).
import clsx from "clsx";
import { CircleAlert, RotateCw, Search, TriangleAlert, Waypoints } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Link, useLocation, useNavigate, useSearchParams } from "react-router-dom";
import type { TraceList as TraceListData } from "@/api/types";
import { ago, cost, duration, pct } from "@/lib/format";
import { traceListQuery, useDebouncedParam, withParam, withoutKeys } from "@/lib/routes";
import { keepScroll, recallScroll } from "@/lib/scroll";
import { applyToList, type ListFilter } from "@/lib/traceIndex";
import { useApi } from "@/lib/useApi";
import { useWindow } from "@/lib/windowing";
import { TRACE_ORIGIN, spanWords } from "@/lib/words";
import { useBoard } from "@/store";
import { Button, Empty, ErrorNote, PlaneDot, RowGap, Skeleton, Spinner } from "@/components/ui";

/** What happened in a trace: `anomaly=` (running is one of them on the board's side). */
export const STATES: { id: string; label: string; title?: string }[] = [
  { id: "", label: "全部" },
  { id: "running", label: "运行中" },
  { id: "error", label: "错误" },
  { id: "retry", label: "重试" },
  { id: "slow", label: "缓慢", title: "耗时超过 30 秒" },
  { id: "low_cache", label: "低缓存", title: "Cache Hit 低于 50%" },
  { id: "unchecked", label: "未校验" },
];

/** What began it: `origin=`. */
export const ORIGINS: { id: string; label: string }[] = [
  { id: "", label: "全部" },
  { id: "user", label: "你发起" },
  { id: "autonomous", label: "自主" },
];

const PAGE = 200;
/** Past this many rows the list draws only those near the view. */
const WINDOW_FROM = 80;
/** A row's height before one is measured: two lines and their padding. */
const ROW_ESTIMATE = { trace: 62 } as const;
/** A new trace the search may match is asked for at most this often. */
const REREAD_MS = 1500;

export function TraceList({ selected, autoSelect }: { selected: string | null; autoSelect?: boolean }) {
  const navigate = useNavigate();
  const location = useLocation();
  const [params, setParams] = useSearchParams();
  const anomaly = params.get("anomaly") ?? "";
  const origin = params.get("origin") ?? "";
  const hours = Number(params.get("hours")) || 168;
  const q = params.get("q") ?? "";
  const [typed, setTyped] = useDebouncedParam("q");
  const [limit, setLimit] = useState(PAGE);
  const scroller = useRef<HTMLDivElement>(null);

  const set = (key: string, value: string) => setParams(withParam(params, key, value), { replace: true });

  const filterKey = `${anomaly}|${origin}|${hours}|${q}`;
  useEffect(() => setLimit(PAGE), [filterKey]);

  const query = `/api/traces?${traceListQuery(params, limit)}`;
  // What is shown answers these filters and this length; while another answer is on its way (not
  // a read again of the same one), it is dimmed.
  const { data: read, error, stale, reload } = useApi<TraceListData>(query, undefined, { keep: true });
  const data = useFollowed(read, query, { anomaly, origin, q, hours }, reload);

  const listSearch = withoutKeys(location.search, ["span"]);
  // On a wide screen the newest trace opens beside the list rather than an empty pane.
  const first = data?.traces[0]?.id;
  useEffect(() => {
    if (autoSelect && !selected && first) navigate({ pathname: `/trace/${encodeURIComponent(first)}`, search: listSearch }, { replace: true });
  }, [autoSelect, selected, first, navigate, listSearch]);

  // Back on the list with the same filters: where it was.
  const hasData = !!data;
  useLayoutEffect(() => {
    const top = recallScroll("traces", filterKey);
    if (hasData && scroller.current && top !== null) scroller.current.scrollTop = top;
  }, [hasData]);

  const rowsRef = useRef<HTMLUListElement>(null);
  const traces = data?.traces;
  const kinds = useMemo(() => (traces ?? []).map(() => "trace" as const), [traces]);
  const windowed = kinds.length > WINDOW_FROM;
  const { span } = useWindow({ scroller, list: rowsRef, kinds, estimates: ROW_ESTIMATE, enabled: windowed });

  const filtered = !!(anomaly || origin || q);
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="space-y-2.5 border-b px-4 pb-3 pt-4">
        <label className="relative block">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
          <input className="field h-8 pl-8 text-sm touch:text-base" placeholder="搜索 Trace" value={typed} onChange={(e) => setTyped(e.target.value)} aria-label="搜索 Trace" />
        </label>
        <div className="flex items-center gap-2">
          {/* What began it: three ways, one choice. */}
          <div className="segmented" role="group" aria-label="起因">
            {ORIGINS.map((x) => (
              <button key={x.id || "any"} type="button" aria-pressed={origin === x.id} onClick={() => set("origin", x.id)}>
                {x.label}
              </button>
            ))}
          </div>
          <span className="flex-1" />
          {stale && <Spinner className="h-3 w-3 shrink-0 text-ink-3" />}
          <select className="field h-8 w-auto text-sm touch:text-base" value={hours} onChange={(e) => set("hours", e.target.value === "168" ? "" : e.target.value)} aria-label="时间范围">
            <option value={24}>24 小时</option>
            <option value={72}>3 天</option>
            <option value={168}>7 天</option>
            <option value={720}>30 天</option>
          </select>
        </div>
        <ChipRow label="状况" options={STATES} value={anomaly} onChange={(v) => set("anomaly", v)} />
      </div>
      <div
        ref={scroller}
        className={clsx("min-h-0 flex-1 overflow-y-auto transition-opacity duration-200", stale && "opacity-60")}
        aria-busy={stale || undefined}
        onScroll={(e) => keepScroll("traces", e.currentTarget.scrollTop, filterKey)}
      >
        {!data ? (
          error ? <div className="p-4"><ErrorNote compact error={error} onRetry={reload} /></div> : <Skeleton lines={8} className="p-4" />
        ) : data.traces.length === 0 ? (
          <Empty compact icon={<Waypoints />} title="暂无 Trace">
            {filtered ? "没有匹配项，试试其他筛选或更长的时间范围。" : "此时间范围内还没有运行记录。"}
          </Empty>
        ) : (
          <div className="py-1.5">
            {error && <div className="px-5 pb-1.5 pt-1"><ErrorNote stale error={error} onRetry={reload} /></div>}
            <ul ref={rowsRef}>
            <RowGap as="li" px={span.before} />
            {data.traces.slice(span.start, span.end).map((t, i) => (
              <li key={t.id} className="px-2" data-row-kind="trace" aria-setsize={windowed ? data.traces.length : undefined} aria-posinset={windowed ? span.start + i + 1 : undefined}>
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
                    <span className="truncate text-sm font-medium text-ink">{spanWords(t.title)}</span>
                    <span className="flex-1" />
                    {t.status === "running" && <Spinner className="h-3 w-3 shrink-0 text-accent" />}
                    {(t.hasError || t.status === "error") && <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" aria-label="错误" />}
                    {t.hasRetry && <RotateCw className="h-3 w-3 shrink-0 text-warn" aria-label="已重试" />}
                    {t.uncheckedChange && <TriangleAlert className="h-3.5 w-3.5 shrink-0 text-warn" aria-label="未校验的改动" />}
                  </div>
                  <div className="num mt-1 flex items-center gap-1.5 overflow-hidden whitespace-nowrap pl-[30px] text-2xs text-ink-3">
                    <span>{TRACE_ORIGIN[t.origin]}</span>·<span>{ago(t.startedAt)}</span>·<span>{duration(t.durationMs)}</span>·<span>{cost(t.totalCost)}</span>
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
            <RowGap as="li" px={span.after} />
            </ul>
            {data.total > data.traces.length && (
              <div className="flex items-center gap-3 px-5 py-3 text-2xs text-ink-3">
                <span className="num">
                  已显示 {data.traces.length}/{data.total}
                </span>
                <Button size="sm" variant="quiet" onClick={() => setLimit((n) => n + PAGE)} disabled={stale}>
                  {stale ? <Spinner className="h-3 w-3" /> : null}
                  加载更多
                </Button>
              </div>
            )}
          </div>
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
  // Before paint, so a new answer is never drawn undimmed (`stale` ends with it) as the old list.
  useLayoutEffect(() => {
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
