// The Active Pool: the Principal and a large card per running Worker, in the same shape, then what
// waits and what settled lately.
import clsx from "clsx";
import { Layers } from "lucide-react";
import { Link } from "react-router-dom";
import type { TaskNode } from "@/api/types";
import { useBoard } from "@/store";
import { workerRuns } from "@/lib/derive";
import { PrincipalCard } from "@/components/run/PrincipalCard";
import { RunCard } from "@/components/run/RunCard";
import { SectionTitle, Skeleton, StatusTag } from "@/components/ui";

function TaskLine({ t }: { t: TaskNode }) {
  return (
    <Link to={`/task/${encodeURIComponent(t.id)}`} className="row-hover flex items-center gap-3 px-4 py-3" style={{ paddingLeft: 16 + t.depth * 20 }}>
      <StatusTag status={t.state} />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-medium text-ink">{t.goal}</span>
        {t.waits && <span className="block truncate text-xs text-ink-3">Waits on {t.waits}</span>}
      </span>
      <span className="hidden max-w-[30%] truncate text-xs text-ink-3 sm:block">{t.place}</span>
      <span className="hidden font-mono text-2xs text-ink-3 md:block">{t.id}</span>
    </Link>
  );
}

export function ActivePool() {
  const now = useBoard((s) => s.now);
  const flights = useBoard((s) => s.workers);
  const principalLive = useBoard((s) => s.principalLive);
  const runs = workerRuns(now, flights);
  const running = new Set(runs.map((r) => r.process.task?.id));
  const graph = (now?.graph ?? []).filter((t) => !running.has(t.id));
  const waiting = graph.filter((t) => !["done", "failed", "cancelled"].includes(t.state));
  const settled = graph.filter((t) => ["done", "failed", "cancelled"].includes(t.state));
  // Before the live stream's first word the pool is unknown, not quiet.
  if (!now) return <Skeleton lines={6} />;
  return (
    <div className="space-y-10">
      {now.planes?.principal.on && (
        <section id="principal" className="scroll-mt-6">
          <SectionTitle>Principal</SectionTitle>
          <div className="max-w-[860px]">
            <PrincipalCard principal={now.planes.principal} live={principalLive} large />
          </div>
        </section>
      )}
      <section>
        <SectionTitle aside={runs.length || undefined}>Workers</SectionTitle>
        {runs.length === 0 ? (
          <p className="flex items-center gap-2 text-sm text-ink-3">
            <Layers className="h-4 w-4" />
            No Worker is running now. When the Principal starts a task, it shows here with its Context, its output, and Steer, Interrupt Tool and Stop.
          </p>
        ) : (
          // One run takes the page's width (up to a reading measure); two or more sit side by side.
          <div className={clsx("grid items-start gap-4", runs.length > 1 ? "xl:grid-cols-2" : "max-w-[860px]")}>
            {runs.map((r) => (
              <RunCard key={r.process.id} process={r.process} flight={r.flight} large />
            ))}
          </div>
        )}
      </section>
      {waiting.length > 0 && (
        <section>
          <SectionTitle aside={waiting.length}>Waiting and open</SectionTitle>
          <div className="divide-y divide-ink/[0.06] overflow-hidden rounded-lg border bg-raised shadow-soft">
            {waiting.map((t) => (
              <TaskLine key={t.id} t={t} />
            ))}
          </div>
        </section>
      )}
      {settled.length > 0 && (
        <section>
          <SectionTitle aside={settled.length}>Settled lately</SectionTitle>
          <div className="divide-y divide-ink/[0.06] overflow-hidden rounded-lg border bg-raised shadow-soft">
            {settled.map((t) => (
              <TaskLine key={t.id} t={t} />
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
