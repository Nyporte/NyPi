// The Active Pool: the Principal and a large card per running Worker, in the same shape, then what
// waits and what settled lately.
import { focusLabel } from "@/lib/places";
import clsx from "clsx";
import { Layers } from "lucide-react";
import { Link } from "react-router-dom";
import type { TaskNode } from "@/api/types";
import { useBoard } from "@/store";
import { workerRuns } from "@/lib/derive";
import { waitsOn } from "@/lib/words";
import { PrincipalCard } from "@/components/run/PrincipalCard";
import { RunCard } from "@/components/run/RunCard";
import { SectionTitle, Skeleton, StatusTag } from "@/components/ui";

function TaskLine({ t }: { t: TaskNode }) {
  return (
    <Link to={`/task/${encodeURIComponent(t.id)}`} className="row-hover flex items-center gap-3 px-4 py-3" style={{ paddingLeft: 16 + t.depth * 20 }}>
      <StatusTag status={t.state} />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-medium text-ink">{t.goal}</span>
        {t.waits?.length ? <span className="block truncate text-xs text-ink-3">{waitsOn(t.waits)}</span> : null}
      </span>
      <span className="hidden max-w-[30%] truncate text-xs text-ink-3 sm:block">{focusLabel(t.place)}</span>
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

  const grouped = new Set(now?.campaigns.flatMap((group) => group.tasks.map((task) => task.id)));
  const otherRuns = runs.filter((r) => !r.process.task || !grouped.has(r.process.task.id));
  const cards = (workers: typeof runs) => (
    <div className={clsx("grid items-start gap-4", workers.length > 1 ? "xl:grid-cols-2" : "max-w-[860px]")}>
      {workers.map((r) => <RunCard key={r.process.id} process={r.process} flight={r.flight} large />)}
    </div>
  );

  // Before the live stream's first word the pool is unknown, not quiet.
  if (!now) return <Skeleton lines={6} />;
  return (
    <div className="space-y-10">
      {now.planes && (
        <section id="principal" className="scroll-mt-6">
          <SectionTitle>Principal</SectionTitle>
          <div className="max-w-[860px]">
            <PrincipalCard principal={now.planes.principal} live={principalLive} large />
          </div>
        </section>
      )}
      {(otherRuns.length > 0 || !runs.length) && <section>
        <SectionTitle aside={otherRuns.length || undefined}>Workers</SectionTitle>
        {runs.length === 0 ? (
          <p className="flex items-center gap-2 text-sm text-ink-3">
            <Layers className="h-4 w-4" />
            当前没有 Worker 在运行。Principal 启动任务后会显示在这里，附带 Context、输出，以及引导、中断工具和停止。
          </p>
        ) : (
          cards(otherRuns)
        )}
      </section>}
      {/* Campaign membership already includes inherited parent goals on the wire. */}
      {now.campaigns.map((group) => {
        const tasks = group.tasks.filter((t) => !running.has(t.id));
        const ids = new Set(group.tasks.map((task) => task.id));
        const workers = runs.filter((r) => r.process.task && ids.has(r.process.task.id));
        if (!group.tasks.length) return null;
        return (
          <section key={group.goal?.id ?? ""}>
            <SectionTitle aside={group.tasks.length}>
              {group.goal ? <Link to={`/work?tab=goals&goal=${encodeURIComponent(group.goal.id)}`}>{group.goal.text}</Link> : "其他任务"}
            </SectionTitle>
            {workers.length > 0 && cards(workers)}
            {tasks.length > 0 && <div className="mt-3 divide-y divide-ink/[0.06] overflow-hidden rounded-lg border bg-raised shadow-soft">
              {tasks.map((t) => <TaskLine key={t.id} t={t} />)}
            </div>}
          </section>
        );
      })}
    </div>
  );
}
