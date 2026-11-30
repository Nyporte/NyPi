// Goals & Campaigns: each goal with its horizon, due date, next step, and tasks; the chosen one's
// plan.md read beside the list (`?goal=<id>`).
import clsx from "clsx";
import { ArrowUpRight, Flag, Target } from "lucide-react";
import { useEffect, useMemo, useRef } from "react";
import { Link, useSearchParams } from "react-router-dom";
import type { GoalCard, TaskNode, VaultNoteText, VaultView } from "@/api/types";
import { dueDay, dueOver, plural, withoutFrontMatter } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { Markdown } from "@/components/Markdown";
import { Empty, ErrorNote, Skeleton, StatusTag } from "@/components/ui";
import { useMedia } from "@/lib/media";

const TERM: Record<string, string> = { short: "This week", medium: "This quarter", long: "Long run" };

function Plan({ path }: { path: string }) {
  const { data, error, reload } = useApi<VaultNoteText>(`/api/vault?path=${encodeURIComponent(path)}`);
  if (!data) return error ? <ErrorNote compact error={error} onRetry={reload} /> : <Skeleton lines={8} />;
  return (
    <div>
      <div className="mb-4 flex items-center justify-between gap-3">
        <span className="font-mono text-2xs text-ink-3">{data.path}</span>
        <Link to={`/brain?tab=vault&path=${encodeURIComponent(data.path)}`} className="inline-flex items-center gap-0.5 text-xs font-medium text-ink-3 hover:text-ink">
          Open in Vault
          <ArrowUpRight className="h-3 w-3" />
        </Link>
      </div>
      {/* The goal is the pane's title already: the plan's own first heading would say it twice. */}
      <Markdown text={withoutFrontMatter(data.text).replace(/^\s*#\s+[^\n]*\n+/, "")} variant="note" />
    </div>
  );
}

function GoalItem({ goal, tasks, on, onPick }: { goal: GoalCard; tasks: TaskNode[]; on: boolean; onPick: () => void }) {
  return (
    <div className={clsx("rounded-lg border transition-[background-color,box-shadow]", on ? "bg-raised shadow-lift ring-1 ring-accent/20" : "bg-raised/60 hover:bg-raised hover:shadow-soft")}>
      <button type="button" onClick={onPick} aria-pressed={on} className="block w-full px-4 pb-3 pt-3.5 text-left">
        <div className="flex items-center gap-2 text-2xs">
          <span className={clsx("font-medium", goal.done ? "text-ok" : "text-accent")}>{goal.done ? "Done" : TERM[goal.term] ?? goal.term}</span>
          {goal.due && <span className={clsx("num", !goal.done && dueOver(goal.due) ? "text-warn" : "text-ink-3")}>· due {dueDay(goal.due)}</span>}
          <span className="flex-1" />
          <span className="num text-ink-3">{plural(goal.tasks, "task")}</span>
        </div>
        <p className="display mt-1.5 text-lg text-ink">{goal.text}</p>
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
            <li key={t.id} className="row-hover flex items-center gap-2.5 rounded-md px-2 py-1.5 text-xs" style={{ paddingLeft: 8 + t.depth * 16 }}>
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
  const wide = useMedia("(min-width: 1024px)");
  const planRef = useRef<HTMLElement>(null);
  const picked = useRef(false);
  const asked = params.get("goal");
  // Below lg the plan sits under the list: a goal picked there brings its plan into view.
  useEffect(() => {
    if (!picked.current || wide) return;
    picked.current = false;
    planRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
  }, [asked, wide]);
  const tasksOf = useMemo(() => {
    const map = new Map<string, TaskNode[]>();
    for (const g of campaigns ?? []) map.set(g.goal?.id ?? "", g.tasks);
    return map;
  }, [campaigns]);
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={6} />;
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
      {error && (
        <div className="lg:col-span-2">
          <ErrorNote stale error={error} onRetry={reload} />
        </div>
      )}
      <div className="space-y-3">
        {goals.map((g) => (
          <GoalItem key={g.id} goal={g} tasks={tasksOf.get(g.id) ?? []} on={g.id === chosen.id} onPick={() => {
              picked.current = true;
              setParams({ tab: "goals", goal: g.id });
            }} />
        ))}
        {loose.length > 0 && (
          <div className="rounded-lg border border-dashed px-4 py-3">
            <p className="label mb-2">Tasks for no goal</p>
            {loose.map((t) => (
              <Link key={t.id} to={`/task/${encodeURIComponent(t.id)}`} className="row-hover flex items-center gap-2 rounded-md px-1 py-1.5 text-xs">
                <StatusTag status={t.state} />
                <span className="truncate text-ink-2">{t.goal}</span>
              </Link>
            ))}
          </div>
        )}
      </div>
      <article ref={planRef} className="min-w-0 scroll-mt-4 rounded-lg border bg-raised px-6 py-6 shadow-soft md:px-9 md:py-8 lg:sticky lg:top-4 lg:self-start">
        <h2 className="h-pane mb-3">{chosen.text}</h2>
        {chosen.plan ? (
          <Plan key={chosen.plan} path={chosen.plan} />
        ) : (
          <Empty compact title="No plan yet">
            The Principal writes a campaign's plan into <span className="font-mono">10-projects/&lt;slug&gt;/plan.md</span> when it starts working toward it.
          </Empty>
        )}
      </article>
    </div>
  );
}
