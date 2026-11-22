// The Active Pool: a large card per running worker, then what waits and what settled lately.
import { Layers } from "lucide-react";
import { Link } from "react-router-dom";
import type { TaskNode } from "@/api/types";
import { useBoard } from "@/store";
import { workerRuns } from "@/lib/derive";
import { RunCard } from "@/components/run/RunCard";
import { Empty, SectionTitle, StatusTag } from "@/components/ui";

function TaskLine({ t }: { t: TaskNode }) {
  return (
    <Link to={`/task/${encodeURIComponent(t.id)}`} className="row-hover flex items-center gap-3 px-4 py-3" style={{ paddingLeft: 16 + t.depth * 20 }}>
      <StatusTag status={t.state} />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-medium text-ink">{t.goal}</span>
        {t.waits && <span className="block truncate text-xs text-ink-3">Waits on {t.waits}</span>}
      </span>
      <span className="hidden truncate text-xs text-ink-3 sm:block">{t.place}</span>
      <span className="font-mono text-2xs text-ink-3">{t.id}</span>
    </Link>
  );
}

export function ActivePool() {
  const now = useBoard((s) => s.now);
  const flights = useBoard((s) => s.workers);
  const runs = workerRuns(now, flights);
  const running = new Set(runs.map((r) => r.process.task?.id));
  const graph = (now?.graph ?? []).filter((t) => !running.has(t.id));
  const waiting = graph.filter((t) => !["done", "failed", "cancelled"].includes(t.state));
  const settled = graph.filter((t) => ["done", "failed", "cancelled"].includes(t.state));
  return (
    <div className="space-y-10">
      {runs.length === 0 ? (
        <Empty icon={<Layers />} title="The pool is quiet">
          No Worker is running. When the Principal starts a task, it shows here with its Context, its output, and Steer, Interrupt Tool and Stop.
        </Empty>
      ) : (
        <div className="grid items-start gap-4 xl:grid-cols-2">
          {runs.map((r) => (
            <RunCard key={r.process.id} process={r.process} flight={r.flight} large />
          ))}
        </div>
      )}
      {waiting.length > 0 && (
        <section>
          <SectionTitle aside={waiting.length}>Waiting and open</SectionTitle>
          <div className="divide-y divide-ink/[0.06] overflow-hidden rounded-[14px] border bg-raised shadow-soft">
            {waiting.map((t) => (
              <TaskLine key={t.id} t={t} />
            ))}
          </div>
        </section>
      )}
      {settled.length > 0 && (
        <section>
          <SectionTitle aside={settled.length}>Settled lately</SectionTitle>
          <div className="divide-y divide-ink/[0.06] overflow-hidden rounded-[14px] border bg-raised shadow-soft">
            {settled.map((t) => (
              <TaskLine key={t.id} t={t} />
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
