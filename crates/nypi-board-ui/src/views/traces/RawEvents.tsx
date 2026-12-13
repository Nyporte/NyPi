// Raw Events: the audit's own record, newest first (what `/activity` was): tasks with how they
// ended, alerts, approvals, schedules that fired, reflections, and what the user did. Its kind,
// words, and window live in the address (`kind`, `eq`, `ehours`), beside the Traces tab's own. Its
// rows are laid out once per answer (`eventRows`: each its key, from what it is, and whether a day's
// heading goes above it) and drawn a part at a time, so a long window opens at once.
import { useProgressive } from "@/lib/useProgressive";
import clsx from "clsx";
import { Search, ScrollText } from "lucide-react";
import { Fragment, useMemo } from "react";
import { Link, useSearchParams } from "react-router-dom";
import type { ActivityKind, ActivityRow } from "@/api/types";
import { clock, dayLabel } from "@/lib/format";
import { useDebouncedParam, withParam } from "@/lib/routes";
import { useApi } from "@/lib/useApi";
import { ACTIVITY_KIND, activityWords } from "@/lib/words";
import { Empty, ErrorNote, Skeleton, Spinner, StatusTag } from "@/components/ui";

/** The filter's chips: every kind, then each kind there is, in the order its words are kept. */
const KINDS: [string, string][] = [["", "全部"], ...Object.entries(ACTIVITY_KIND)];

const DOT: Record<ActivityKind, string> = { task: "bg-worker", alert: "bg-err", approval: "bg-spark", trigger: "bg-principal", reflection: "bg-accent", board: "bg-ink-3" };

/** A row as the list draws it: a key from what it is (its time, kind, what happened, its task and
 * agent, then its count among rows of the same, counted from the oldest so a new row on top moves no
 * other's key), and the day's heading above it when it is the day's first. */
export interface EventRow {
  key: string;
  row: ActivityRow;
  day: string;
  head: boolean;
}

export function eventRows(rows: readonly ActivityRow[], now = Date.now()): EventRow[] {
  const seen = new Map<string, number>();
  const keys = new Array<string>(rows.length);
  for (let i = rows.length - 1; i >= 0; i--) {
    const r = rows[i];
    const base = [r.at, r.kind, r.what.kind, r.task?.id ?? "", r.agent].join("|");
    const n = seen.get(base) ?? 0;
    seen.set(base, n + 1);
    keys[i] = n ? `${base}#${n}` : base;
  }
  let lastDay = "";
  return rows.map((row, i) => {
    const day = dayLabel(row.at, now);
    const head = day !== lastDay;
    lastDay = day;
    return { key: keys[i], row, day, head };
  });
}

export function RawEvents() {
  const [params, setParams] = useSearchParams();
  const kind = params.get("kind") ?? "";
  const hours = Number(params.get("ehours")) || 72;
  const q = params.get("eq") ?? "";
  const [typed, setTyped] = useDebouncedParam("eq");
  const set = (key: string, value: string) => setParams(withParam(params, key, value), { replace: true });

  const { data, error, stale, reload } = useApi<ActivityRow[]>(`/api/activity?hours=${hours}&kind=${encodeURIComponent(kind)}&q=${encodeURIComponent(q)}`, 15_000, { keep: true });
  const rows = useMemo(() => eventRows(data ?? []), [data]);
  // A new filter draws its rows afresh, a few at a time, not hundreds in one frame.
  const drawn = useProgressive(rows.length, 0, 40, 30, `${kind}|${hours}|${q}`);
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
              {rows.slice(0, drawn).map(({ key, row, day, head }) => {
                return (
                  <Fragment key={key}>
                    {head && <li className="sticky top-0 z-[1] border-b bg-raised px-5 py-2 text-2xs font-medium text-ink-3 first:rounded-t-lg">{day}</li>}
                    <li className="cv-auto grid grid-cols-[52px_1fr] gap-3 border-b px-5 py-3 last:border-b-0">
                      <span className="num pt-px text-xs text-ink-3">{clock(row.at)}</span>
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <span className={`dot ${DOT[row.kind]}`} />
                          <span className="truncate text-sm font-medium text-ink">{activityWords(row.what)}</span>
                          {row.state && <StatusTag status={row.state} />}
                          <span className="flex-1" />
                          <span className="hidden text-2xs text-ink-3 sm:inline">{ACTIVITY_KIND[row.kind]}</span>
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
