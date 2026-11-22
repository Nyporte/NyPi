// Raw Events: the audit's own record, newest first (what `/activity` was): tasks with how they
// ended, alerts, approvals, schedules that fired, reflections, idle passes, and what the user did.
import { Search, ScrollText } from "lucide-react";
import { Fragment, useEffect, useState } from "react";
import { Link } from "react-router-dom";
import type { ActivityRow } from "@/api/types";
import { clock, dayLabel } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Empty, Skeleton, StatusTag } from "@/components/ui";

const KINDS: [string, string][] = [
  ["", "All"],
  ["task", "Tasks"],
  ["alert", "Alerts"],
  ["approval", "Approvals"],
  ["trigger", "Schedules"],
  ["board", "What you did"],
];

const DOT: Record<string, string> = { task: "bg-worker", alert: "bg-err", approval: "bg-spark", trigger: "bg-principal", reflection: "bg-accent", dmn: "bg-principal", board: "bg-ink-3" };

export function RawEvents() {
  const [kind, setKind] = useState("");
  const [hours, setHours] = useState(72);
  const [typed, setTyped] = useState("");
  const [q, setQ] = useState("");
  useEffect(() => {
    const t = window.setTimeout(() => setQ(typed.trim()), 200);
    return () => window.clearTimeout(t);
  }, [typed]);
  const { data, error } = useApi<ActivityRow[]>(`/api/activity?hours=${hours}&kind=${encodeURIComponent(kind)}&q=${encodeURIComponent(q)}`, 15_000);
  let lastDay = "";
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto max-w-[920px] px-5 py-6 md:px-8">
        <div className="mb-5 flex flex-wrap items-center gap-2">
          <div className="no-scrollbar flex gap-1.5 overflow-x-auto">
            {KINDS.map(([id, label]) => (
              <button key={id} type="button" className="chip shrink-0" data-on={kind === id} onClick={() => setKind(id)}>
                {label}
              </button>
            ))}
          </div>
          <span className="flex-1" />
          <label className="relative w-full sm:w-56">
            <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
            <input className="field h-8 pl-8 text-sm" placeholder="Search events" value={typed} onChange={(e) => setTyped(e.target.value)} />
          </label>
          <select className="field h-8 w-auto text-sm" value={hours} onChange={(e) => setHours(Number(e.target.value))} aria-label="Time range">
            <option value={24}>24 hours</option>
            <option value={72}>3 days</option>
            <option value={168}>7 days</option>
            <option value={720}>30 days</option>
          </select>
        </div>
        {error ? (
          <p className="text-sm text-ink-3">{error}</p>
        ) : !data ? (
          <Skeleton lines={10} />
        ) : data.length === 0 ? (
          <Empty icon={<ScrollText />} title="No events">
            Nothing of this kind happened in this window.
          </Empty>
        ) : (
          <ol className="rounded-[14px] border bg-raised shadow-soft">
            {data.map((row, i) => {
              const day = dayLabel(row.at);
              const head = day !== lastDay;
              lastDay = day;
              return (
                <Fragment key={i}>
                  {head && <li className="sticky top-0 z-[1] border-b bg-raised/95 px-4 py-2 text-2xs font-medium text-ink-3 backdrop-blur first:rounded-t-[14px]">{day}</li>}
                  <li className="grid grid-cols-[52px_1fr] gap-3 border-b px-4 py-3 last:border-b-0">
                    <span className="num pt-px text-xs text-ink-3">{clock(row.at)}</span>
                    <div className="min-w-0">
                      <div className="flex items-center gap-2">
                        <span className={`dot ${DOT[row.kind] ?? "bg-ink-3"}`} />
                        <span className="truncate text-sm font-medium text-ink">{row.title}</span>
                        {row.state && <StatusTag status={row.state} />}
                        <span className="flex-1" />
                        <span className="hidden text-2xs text-ink-3 sm:inline">{row.kind}</span>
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
        )}
      </div>
    </div>
  );
}
