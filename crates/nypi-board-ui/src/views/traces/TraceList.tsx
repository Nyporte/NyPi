// The list of traces with its search and anomaly chips; the newest first.
import clsx from "clsx";
import { CircleAlert, RotateCw, Search, TriangleAlert, Waypoints } from "lucide-react";
import { useEffect, useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import type { TraceList as TraceListData } from "@/api/types";
import { ago, cost, durationShort, pct } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { Empty, PlaneDot, Skeleton, Spinner } from "@/components/ui";

export const FILTERS: { id: string; label: string; query: string }[] = [
  { id: "all", label: "All", query: "" },
  { id: "running", label: "Running", query: "status=running" },
  { id: "error", label: "Error", query: "anomaly=error" },
  { id: "retry", label: "Retry", query: "anomaly=retry" },
  { id: "slow", label: "Slow >30s", query: "anomaly=slow" },
  { id: "low_cache", label: "Low Cache <50%", query: "anomaly=low_cache" },
  { id: "unchecked", label: "Unchecked", query: "anomaly=unchecked" },
  { id: "user", label: "User", query: "origin=user" },
  { id: "autonomous", label: "Autonomous", query: "origin=autonomous" },
];

const ORIGIN: Record<string, string> = { user: "User", schedule: "Schedule", webhook: "Webhook", dmn: "DMN", direct: "Direct" };

export function TraceList({ selected, onPick, autoSelect }: { selected: string | null; onPick?: () => void; autoSelect?: boolean }) {
  const navigate = useNavigate();
  const [typed, setTyped] = useState("");
  const [q, setQ] = useState("");
  const [filter, setFilter] = useState("all");
  const [hours, setHours] = useState(168);
  // New turns and settled runs bring new traces: listen to the day's counters.
  const pace = useBoard((s) => `${s.chat?.turns.length ?? 0}:${s.now?.today.done ?? 0}:${s.now?.today.failed ?? 0}:${s.now?.planes?.principal.decisionsToday ?? 0}`);
  useEffect(() => {
    const t = window.setTimeout(() => setQ(typed.trim()), 200);
    return () => window.clearTimeout(t);
  }, [typed]);
  const f = FILTERS.find((x) => x.id === filter)!;
  const query = `/api/traces?hours=${hours}&limit=200${f.query ? `&${f.query}` : ""}${q ? `&q=${encodeURIComponent(q)}` : ""}&p=${encodeURIComponent(pace)}`;
  const { data, error } = useApi<TraceListData>(query);
  // On a wide screen the newest trace opens beside the list rather than an empty pane.
  const first = data?.traces[0]?.id;
  useEffect(() => {
    if (autoSelect && !selected && first) navigate(`/trace/${encodeURIComponent(first)}`, { replace: true });
  }, [autoSelect, selected, first, navigate]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="space-y-3 border-b px-4 pb-3 pt-4">
        <div className="flex gap-2">
          <label className="relative flex-1">
            <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
            <input className="field h-8 pl-8 text-sm" placeholder="Search traces" value={typed} onChange={(e) => setTyped(e.target.value)} aria-label="Search traces" />
          </label>
          <select className="field h-8 w-auto text-sm" value={hours} onChange={(e) => setHours(Number(e.target.value))} aria-label="Time range">
            <option value={24}>24 h</option>
            <option value={72}>3 days</option>
            <option value={168}>7 days</option>
            <option value={720}>30 days</option>
          </select>
        </div>
        <div className="no-scrollbar -mx-4 flex gap-1.5 overflow-x-auto px-4">
          {FILTERS.map((x) => (
            <button key={x.id} type="button" className="chip shrink-0" data-on={filter === x.id} onClick={() => setFilter(x.id)}>
              {x.label}
            </button>
          ))}
        </div>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto">
        {error ? (
          <p className="p-4 text-sm text-ink-3">{error}</p>
        ) : !data ? (
          <Skeleton lines={8} className="p-4" />
        ) : data.traces.length === 0 ? (
          <Empty compact icon={<Waypoints />} title="No traces here">
            {filter === "all" && !q ? "Nothing ran in this window yet." : "Nothing matches. Try another filter or a longer window."}
          </Empty>
        ) : (
          <ul className="py-1.5">
            {data.traces.map((t) => (
              <li key={t.id} className="px-2">
                <Link
                  to={`/trace/${encodeURIComponent(t.id)}`}
                  onClick={onPick}
                  className={clsx("block rounded-[10px] px-3 py-2.5 transition-colors", selected === t.id ? "bg-raised shadow-soft ring-1 ring-ink/[0.06]" : "hover:bg-ink/[0.03]")}
                >
                  <div className="flex items-center gap-2">
                    <span className="flex w-[22px] shrink-0 -space-x-[2px]">
                      {t.planes.map((p) => (
                        <PlaneDot key={p} plane={p} className="h-[6px] w-[6px] ring-[1.5px] ring-surface" />
                      ))}
                    </span>
                    <span className="truncate text-[13px] font-medium text-ink">{t.title}</span>
                    <span className="flex-1" />
                    {t.status === "running" && <Spinner className="h-3 w-3 shrink-0 text-accent" />}
                    {(t.hasError || t.status === "error") && <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" />}
                    {t.hasRetry && <RotateCw className="h-3 w-3 shrink-0 text-warn" />}
                    {t.uncheckedChange && <TriangleAlert className="h-3.5 w-3.5 shrink-0 text-warn" />}
                  </div>
                  <div className="num mt-1 flex items-center gap-1.5 pl-[30px] text-2xs text-ink-3">
                    <span>{ORIGIN[t.origin] ?? t.origin}</span>·<span>{ago(t.startedAt)}</span>·<span>{durationShort(t.durationMs)}</span>·<span>{cost(t.totalCost)}</span>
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
            {data.total > data.traces.length && <li className="px-5 py-3 text-2xs text-ink-3">Showing {data.traces.length} of {data.total}.</li>}
          </ul>
        )}
      </div>
    </div>
  );
}
