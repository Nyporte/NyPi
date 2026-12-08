// Raw Events: the audit's own record, newest first (what `/activity` was): tasks with how they
// ended, alerts, approvals, schedules that fired, reflections, and what the user did. Its kind,
// words, and window live in the address (`kind`, `eq`, `ehours`), beside the Traces tab's own.
import { useProgressive } from "@/lib/useProgressive";
import clsx from "clsx";
import { Search, ScrollText } from "lucide-react";
import { Fragment, useEffect, useRef, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import type { ActivityRow } from "@/api/types";
import { clock, dayLabel } from "@/lib/format";
import { pageParams } from "@/lib/routes";
import { useApi } from "@/lib/useApi";
import { Empty, ErrorNote, Skeleton, Spinner, StatusTag } from "@/components/ui";

const KINDS: [string, string][] = [
  ["", "全部"],
  ["task", "任务"],
  ["alert", "警报"],
  ["approval", "审批"],
  ["trigger", "定时任务"],
  ["reflection", "反思"],
  ["board", "你的操作"],
];

/** An event's kind as the row's corner names it. */
const KIND_NAME: Record<string, string> = { task: "任务", alert: "警报", approval: "审批", trigger: "定时任务", reflection: "反思", dmn: "DMN", board: "你的操作" };

const DOT: Record<string, string> = { task: "bg-worker", alert: "bg-err", approval: "bg-spark", trigger: "bg-principal", reflection: "bg-accent", dmn: "bg-principal", board: "bg-ink-3" };

export function RawEvents() {
  const [params, setParams] = useSearchParams();
  const kind = params.get("kind") ?? "";
  const hours = Number(params.get("ehours")) || 72;
  const q = params.get("eq") ?? "";
  const [typed, setTyped] = useState(q);
  const set = (key: string, value: string) => {
    const next = pageParams(params);
    if (value) next.set(key, value);
    else next.delete(key);
    setParams(next, { replace: true });
  };
  const pushed = useRef(q);
  useEffect(() => {
    const words = typed.trim();
    if (words === pushed.current) return;
    const t = window.setTimeout(() => {
      pushed.current = words;
      set("eq", words);
    }, 250);
    return () => window.clearTimeout(t);
  }, [typed]);
  useEffect(() => {
    if (q === pushed.current) return;
    pushed.current = q;
    setTyped(q);
  }, [q]);

  const filterKey = `${hours}|${kind}|${q}`;
  const { data, error, loading, reload } = useApi<ActivityRow[]>(`/api/activity?hours=${hours}&kind=${encodeURIComponent(kind)}&q=${encodeURIComponent(q)}`, 15_000, { keep: true });
  const drawn = useProgressive(data?.length ?? 0);
  const [shownFor, setShownFor] = useState(filterKey);
  useEffect(() => setShownFor(filterKey), [data]);
  const stale = loading && !!data && shownFor !== filterKey;
  let lastDay = "";
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="max-w-[1000px] px-6 pb-16 pt-6 md:px-10">
        <div className="mb-5 flex flex-wrap items-center gap-2">
          <div role="group" aria-label="事件类型" className="no-scrollbar flex max-w-full gap-1.5 overflow-x-auto">
            {KINDS.map(([id, label]) => (
              <button key={id || "all"} type="button" className="chip shrink-0" data-on={kind === id} aria-pressed={kind === id} onClick={() => set("kind", id)}>
                {label}
              </button>
            ))}
          </div>
          <span className="flex-1" />
          {stale && <Spinner className="h-3.5 w-3.5 text-ink-3" />}
          <label className="relative w-full sm:w-56">
            <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
            <input className="field h-8 pl-8 text-sm touch:text-base" placeholder="搜索事件" aria-label="搜索事件" value={typed} onChange={(e) => setTyped(e.target.value)} />
          </label>
          <select className="field h-8 w-auto text-sm touch:text-base" value={hours} onChange={(e) => set("ehours", e.target.value === "72" ? "" : e.target.value)} aria-label="时间范围">
            <option value={24}>24 小时</option>
            <option value={72}>3 天</option>
            <option value={168}>7 天</option>
            <option value={720}>30 天</option>
          </select>
        </div>
        {!data ? (
          error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={10} />
        ) : data.length === 0 ? (
          <Empty icon={<ScrollText />} title="暂无事件">
            {kind || q ? "此时间范围内没有匹配的事件，试试其他类型或更长的时间范围。" : "此时间范围内没有发生任何事。"}
          </Empty>
        ) : (
          <>
            {error && <div className="mb-2"><ErrorNote stale error={error} onRetry={reload} /></div>}
            <ol className={clsx("rounded-lg border bg-raised shadow-soft transition-opacity duration-200", stale && "opacity-60")} aria-busy={stale || undefined}>
              {data.slice(0, drawn).map((row, i) => {
                const day = dayLabel(row.at);
                const head = day !== lastDay;
                lastDay = day;
                return (
                  <Fragment key={i}>
                    {head && <li className="sticky top-0 z-[1] border-b bg-raised px-5 py-2 text-2xs font-medium text-ink-3 first:rounded-t-lg">{day}</li>}
                    <li className="cv-auto grid grid-cols-[52px_1fr] gap-3 border-b px-5 py-3 last:border-b-0">
                      <span className="num pt-px text-xs text-ink-3">{clock(row.at)}</span>
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <span className={`dot ${DOT[row.kind] ?? "bg-ink-3"}`} />
                          <span className="truncate text-sm font-medium text-ink">{row.title}</span>
                          {row.state && <StatusTag status={row.state} />}
                          <span className="flex-1" />
                          <span className="hidden text-2xs text-ink-3 sm:inline">{KIND_NAME[row.kind] ?? row.kind}</span>
                        </div>
                        {row.detail && <p className="mt-0.5 line-clamp-2 pl-[15px] text-sm text-ink-2">{row.detail}</p>}
                        {row.task && (
                          <Link to={`/task/${encodeURIComponent(row.task.id)}`} className="ml-[15px] mt-1 inline-block font-mono text-2xs text-ink-3 hover:text-ink">
                            {row.task.id}
                          </Link>
                        )}
                      </div>
                    </li>
                  </Fragment>
                );
              })}
            </ol>
          </>
        )}
      </div>
    </div>
  );
}
