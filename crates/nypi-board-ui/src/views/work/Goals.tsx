// Goals & Campaigns: each goal with its horizon, due date, next step, and tasks; the chosen one's
// plan.md read beside the list (`?goal=<id>`).
import clsx from "clsx";
import { ArrowUpRight, Flag, Target } from "lucide-react";
import { useMemo } from "react";
import { Link, useSearchParams } from "react-router-dom";
import type { GoalCard, TaskNode, VaultNoteText, VaultView } from "@/api/types";
import { stamp } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { Markdown } from "@/components/Markdown";
import { Empty, ErrorNote, Skeleton, StatusTag } from "@/components/ui";

const TERM: Record<string, string> = { short: "This week", medium: "This quarter", long: "Long run" };

function Plan({ path }: { path: string }) {
  const { data, error } = useApi<VaultNoteText>(`/api/vault?path=${encodeURIComponent(path)}`);
  if (error) return <p className="text-sm text-ink-3">The plan could not be read: {error}</p>;
  if (!data) return <Skeleton lines={8} />;
  return (
    <div>
      <div className="mb-4 flex items-center justify-between gap-3">
        <span className="font-mono text-2xs text-ink-3">{data.path}</span>
        <Link to={`/brain?tab=vault&path=${encodeURIComponent(data.path)}`} className="inline-flex items-center gap-0.5 text-xs font-medium text-ink-3 hover:text-ink">
          Open in Vault
          <ArrowUpRight className="h-3 w-3" />
        </Link>
      </div>
      <Markdown text={data.text} variant="note" />
    </div>
  );
}

function GoalItem({ goal, tasks, on, onPick }: { goal: GoalCard; tasks: TaskNode[]; on: boolean; onPick: () => void }) {
  return (
    <div className={clsx("rounded-[14px] border transition-all", on ? "bg-raised shadow-lift ring-1 ring-accent/20" : "bg-raised/60 hover:bg-raised hover:shadow-soft")}>
      <button type="button" onClick={onPick} className="block w-full px-4 pb-3 pt-3.5 text-left">
        <div className="flex items-center gap-2 text-2xs">
          <span className={clsx("font-medium", goal.done ? "text-ok" : "text-accent")}>{goal.done ? "Done" : TERM[goal.term] ?? goal.term}</span>
          {goal.due && <span className="text-ink-3">· due {stamp(goal.due).split(",")[0]}</span>}
          <span className="flex-1" />
          <span className="num text-ink-3">{goal.tasks} tasks</span>
        </div>
        <p className="display mt-1.5 text-[17px] text-ink">{goal.text}</p>
        {goal.next && (
          <p className="mt-1 flex items-center gap-1.5 text-xs text-ink-2">
            <Flag className="h-3 w-3 text-ink-3" />
            Next: {goal.next}
          </p>
        )}
      </button>
      {tasks.length > 0 && (
        <ul className="border-t px-2 py-1.5">
          {tasks.map((t) => (
            <li key={t.id} className="row-hover flex items-center gap-2.5 rounded-[8px] px-2 py-1.5 text-xs" style={{ paddingLeft: 8 + t.depth * 16 }}>
              <Link to={`/task/${encodeURIComponent(t.id)}`} className="flex min-w-0 flex-1 items-center gap-2.5">
                <StatusTag status={t.state} />
                <span className="truncate text-ink-2 hover:text-ink">{t.goal}</span>
              </Link>
              {t.activation && (
                <Link to={`/activation/${encodeURIComponent(t.activation)}`} className="shrink-0 text-2xs text-ink-3 hover:text-ink" title="The activation that started it">
                  why
                </Link>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function Goals() {
  const { data, error, reload } = useApi<VaultView>("/api/vault");
  const campaigns = useBoard((s) => s.now?.campaigns);
  const [params, setParams] = useSearchParams();
  const tasksOf = useMemo(() => {
    const map = new Map<string, TaskNode[]>();
    for (const g of campaigns ?? []) map.set(g.goal?.id ?? "", g.tasks);
    return map;
  }, [campaigns]);
  if (error) return <ErrorNote error={error} onRetry={reload} />;
  if (!data) return <Skeleton lines={6} />;
  const goals = data.goals;
  if (!goals.length) {
    return (
      <Empty icon={<Target />} title="No goals yet">
        Tell Lucia what you are working toward. Goals give the Principal a campaign to plan, and its tasks a reason.
      </Empty>
    );
  }
  const chosen = goals.find((g) => g.id === params.get("goal")) ?? goals.find((g) => g.plan) ?? goals[0];
  const loose = tasksOf.get("") ?? [];
  return (
    <div className="grid gap-8 lg:grid-cols-[minmax(320px,420px)_1fr]">
      <div className="space-y-3">
        {goals.map((g) => (
          <GoalItem key={g.id} goal={g} tasks={tasksOf.get(g.id) ?? []} on={g.id === chosen.id} onPick={() => setParams({ tab: "goals", goal: g.id })} />
        ))}
        {loose.length > 0 && (
          <div className="rounded-[14px] border border-dashed px-4 py-3">
            <p className="label mb-2">Tasks for no goal</p>
            {loose.map((t) => (
              <Link key={t.id} to={`/task/${encodeURIComponent(t.id)}`} className="row-hover flex items-center gap-2 rounded-[8px] px-1 py-1.5 text-xs">
                <StatusTag status={t.state} />
                <span className="truncate text-ink-2">{t.goal}</span>
              </Link>
            ))}
          </div>
        )}
      </div>
      <article className="min-w-0 rounded-[16px] border bg-raised px-6 py-6 shadow-soft md:px-9 md:py-8 lg:sticky lg:top-4 lg:self-start">
        <p className="label">plan.md</p>
        <h2 className="display mb-5 mt-1 text-[24px]">{chosen.text}</h2>
        {chosen.plan ? (
          <Plan path={chosen.plan} />
        ) : (
          <Empty compact title="No plan yet">
            The Principal writes a campaign's plan into <span className="font-mono">10-projects/&lt;slug&gt;/plan.md</span> when it starts working toward it.
          </Empty>
        )}
      </article>
    </div>
  );
}
