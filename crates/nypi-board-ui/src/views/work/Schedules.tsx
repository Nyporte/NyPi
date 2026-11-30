// Schedules: every timed or conditional trigger, when it fires next, when it last did, and the
// trace that firing began.
import clsx from "clsx";
import { ArrowUpRight, CalendarClock, Repeat } from "lucide-react";
import { Link } from "react-router-dom";
import type { SchedulesView } from "@/api/types";
import { ago, isPast, until } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Empty, ErrorNote, Skeleton } from "@/components/ui";

export function Schedules() {
  const { data, error, reload } = useApi<SchedulesView>("/api/schedules", 30_000);
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={6} />;
  if (!data.schedules.length) {
    return (
      <Empty icon={<CalendarClock />} title="Nothing is scheduled">
        Ask Lucia to remind you of something or to do a thing every morning, and it shows here with when it fires next.
      </Empty>
    );
  }
  return (
    <div className="space-y-3">
      {error && <ErrorNote stale error={error} onRetry={reload} />}
      <div className="overflow-hidden rounded-lg border bg-raised shadow-soft">
        <div className="hidden grid-cols-[1.4fr_2fr_1fr_1fr_88px] gap-4 border-b px-5 py-2.5 text-2xs font-medium text-ink-3 lg:grid">
          <span>Trigger</span>
          <span>What it does</span>
          <span>Next</span>
          <span>Last</span>
          <span className="text-right">Fired</span>
        </div>
        <ul className="divide-y divide-ink/[0.06]">
          {data.schedules.map((s) => {
            // A condition is a shell command: named in words, the command beneath it in small.
            const check = s.triggerKind === "command" ? s.trigger.replace(/^when\s+`?/i, "").replace(/`$/, "") : null;
            return (
            <li key={s.id} className={clsx("grid gap-x-4 gap-y-1.5 px-5 py-4 lg:grid-cols-[1.4fr_2fr_1fr_1fr_88px] lg:items-start", s.finished && "opacity-60")}>
              <div className="min-w-0">
                <p className="flex items-center gap-1.5 text-sm font-medium text-ink">
                  {s.repeat && <Repeat className="h-3.5 w-3.5 shrink-0 text-ink-3" />}
                  <span className="truncate">{check ? "When its check passes" : s.trigger}</span>
                </p>
                {check && (
                  <code className="mt-0.5 block truncate font-mono text-2xs text-ink-3" title={check}>
                    {check}
                  </code>
                )}
                <p className="mt-1 flex flex-wrap gap-1.5 text-2xs text-ink-3">
                  {!check && <span className="tag">{s.triggerKind}</span>}
                  <span className={clsx("tag", s.action === "prompt" ? "tag-accent" : "")}>{s.action}</span>
                  {s.finished && <span className="tag">finished</span>}
                </p>
              </div>
              <div className="min-w-0">
                <p className="line-clamp-2 text-sm text-ink-2">{s.text}</p>
                <p className="mt-0.5 truncate text-2xs text-ink-3">
                  {s.by && <>by {s.by}</>}
                  {s.place && <> · {s.place}</>}
                  {s.goalId && (
                    <>
                      {" · "}
                      <Link to={`/work?tab=goals&goal=${encodeURIComponent(s.goalId)}`} className="hover:text-ink">
                        goal {s.goalId}
                      </Link>
                    </>
                  )}
                </p>
              </div>
              <p className="num text-sm text-ink">
                <CellLabel>Next</CellLabel>
                {!s.nextFire || s.finished ? (
                  <span className="text-ink-3">—</span>
                ) : isPast(s.nextFire) ? (
                  <span className="text-warn" title={`Was due ${until(s.nextFire)}`}>
                    Overdue
                  </span>
                ) : (
                  until(s.nextFire)
                )}
              </p>
              <div className="num text-sm text-ink-2">
                <CellLabel>Last</CellLabel>
                {s.lastFired ? ago(s.lastFired) : <span className="text-ink-3">never</span>}
                {s.lastTrace && (
                  <Link to={`/trace/${encodeURIComponent(s.lastTrace)}`} className="ml-1.5 inline-flex items-center gap-0.5 text-2xs font-medium text-ink-3 hover:text-ink">
                    trace
                    <ArrowUpRight className="h-3 w-3" />
                  </Link>
                )}
              </div>
              <p className="num text-sm text-ink-2 lg:text-right">
                <CellLabel>Fired</CellLabel>
                {s.fired}×
              </p>
            </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}

/** A cell's name, said inline where the header row is hidden (below lg). */
function CellLabel({ children }: { children: string }) {
  return <span className="mr-2 inline-block w-11 text-2xs font-medium text-ink-3 lg:hidden">{children}</span>;
}
