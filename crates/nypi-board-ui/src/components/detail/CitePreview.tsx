// A `[tN]` a chat reply cites, opened in the drawer: the tool call of the task the reply came from
// (the tasks its stimulus names, else those the Principal's activation touched, else one chat looked
// up), with its line of the task's 核验记录 and the reply's other citations a click away. Up to 32
// tasks are looked through, a few at a time, and no further than the first that surely cites it.
import clsx from "clsx";
import { ArrowUpRight, ShieldCheck, TriangleAlert } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { get } from "@/api/client";
import type { ActivationDetail, ChatTurn, TaskDetail } from "@/api/types";
import { clock, duration } from "@/lib/format";
import { CITE_TASKS_MAX, citedRefs, citedStep, citesSurely, loadCitedTasks, pickCitedTask, stimulusTaskIds, taskIdsIn } from "@/lib/refs";
import { EVIDENCE, EVIDENCE_ACTION } from "@/lib/words";
import { useBoard } from "@/store";
import { ErrorNote, Skeleton } from "../ui";
import { ToolRow } from "./parts";

type Found = { state: "loading" } | { state: "none"; activation: string | null } | { state: "found"; tasks: TaskDetail[] } | { state: "error"; error: string };

/** Where a turn's citations may point, without reading anything: the tasks its stimulus names,
 * else the activation to ask (`/api/activation/:id`, which may be gone from the logs), else the tasks
 * the reply's own lookups named. */
export function citeSources(turn: Pick<ChatTurn, "stimulus" | "toolCalls">): { direct: string[]; activation: string | null; lookedUp: string[] } {
  return {
    direct: stimulusTaskIds(turn),
    activation: turn.stimulus?.activation ?? null,
    lookedUp: taskIdsIn(turn.toolCalls.map((t) => t.arguments).join("\n")),
  };
}

/** The task ids to look through: the stimulus's own, else the activation's (read only when the
 * stimulus names none), else the lookups'. An activation that does not read is no dead end. */
export async function citeTaskIds(sources: ReturnType<typeof citeSources>, activationTasks: (id: string) => Promise<string[] | null>): Promise<string[]> {
  if (sources.direct.length) return sources.direct;
  const ids = sources.activation ? ((await activationTasks(sources.activation).catch(() => null)) ?? []) : [];
  return ids.length ? [...new Set(ids)] : sources.lookedUp;
}

type Loaded = Map<string, TaskDetail | null>;

/** The tasks a turn's citations may point into, read only as far as `refId` needs. */
function useTurnTasks(turn: ChatTurn, refId: string): Found {
  const sources = useMemo(() => citeSources(turn), [turn.stimulus, turn.toolCalls]);
  // What the ids are read from: a turn that changes what it names reads them again.
  const key = `${turn.turnId}|${sources.activation ?? ""}|${sources.direct.join(",")}|${sources.lookedUp.join(",")}`;
  const [ids, setIds] = useState<{ key: string; ids: string[] } | { key: string; error: string } | null>(null);
  useEffect(() => {
    const abort = new AbortController();
    citeTaskIds(sources, async (id) => (await get<ActivationDetail>(`/api/activation/${encodeURIComponent(id)}`, abort.signal)).row.tasks)
      .then((found) => !abort.signal.aborted && setIds({ key, ids: found.slice(0, CITE_TASKS_MAX) }))
      .catch((e: unknown) => !abort.signal.aborted && setIds({ key, error: e instanceof Error ? e.message : String(e) }));
    return () => abort.abort();
    // `key` says everything `sources` holds.
  }, [key]);

  // The tasks read so far for these ids, kept across citations of the same reply.
  const cache = useRef<{ key: string; loaded: Loaded }>({ key: "", loaded: new Map() });
  if (cache.current.key !== key) cache.current = { key, loaded: new Map() };
  const [, setRead] = useState(0);
  const [failed, setFailed] = useState<{ key: string; error: string } | null>(null);
  const list = ids && ids.key === key && "ids" in ids ? ids.ids : null;
  useEffect(() => {
    if (!list) return;
    const abort = new AbortController();
    const loaded = cache.current.loaded;
    loadCitedTasks(list, refId, (id) => get<TaskDetail>(`/api/task/${encodeURIComponent(id)}`, abort.signal), loaded, () => abort.signal.aborted)
      .then(() => !abort.signal.aborted && setRead((n) => n + 1))
      .catch((e: unknown) => !abort.signal.aborted && setFailed({ key, error: e instanceof Error ? e.message : String(e) }));
    return () => abort.abort();
  }, [list, refId, key]);

  if (ids && ids.key === key && "error" in ids) return { state: "error", error: ids.error };
  if (failed && failed.key === key) return { state: "error", error: failed.error };
  if (!list) return { state: "loading" };
  const loaded = cache.current.loaded;
  const tasks = list.flatMap((id) => {
    const task = loaded.get(id);
    return task ? [task] : [];
  });
  // Settled for this citation: one surely cites it, or every id has been read.
  const settled = tasks.some((t) => citesSurely(t, refId)) || list.every((id) => loaded.has(id));
  if (!settled) return { state: "loading" };
  return tasks.length ? { state: "found", tasks } : { state: "none", activation: sources.activation };
}

export function CitePreview({ refId, turn }: { refId: string; turn: ChatTurn }) {
  const inspect = useBoard((s) => s.inspect);
  const found = useTurnTasks(turn, refId);
  const cited = useMemo(() => {
    const all = citedRefs(turn.replyText);
    return all.includes(refId) ? all : [refId, ...all];
  }, [turn.replyText, refId]);

  const task = found.state === "found" ? pickCitedTask(found.tasks, refId) : null;
  const step = task ? citedStep(task.steps, refId) : null;
  const entry = task?.manifest?.entries.find((e) => e.reference === refId) ?? null;
  const verified = !!task?.verifiedRefs?.includes(refId);
  const unknown = !!task?.unknownRefs?.includes(refId);

  return (
    <div>
      <p className="label">证据 · Lucia 回复中的引用</p>
      <h2 className="h-pane mt-1.5">
        <span className="font-mono text-xl">{refId}</span>
        {step && <span className="text-ink-2"> · {step.name}</span>}
      </h2>
      {cited.length > 1 && (
        <div className="mt-3 flex flex-wrap gap-1.5" role="tablist" aria-label="本条回复的引用">
          {cited.map((r) => (
            <button
              key={r}
              type="button"
              role="tab"
              aria-selected={r === refId}
              onClick={() => inspect({ kind: "cite", ref: r, turn })}
              className={clsx(
                "rounded-sm px-2 py-0.5 font-mono text-xs font-medium transition-colors",
                r === refId ? "on-fill bg-accent" : "bg-ink/[0.06] text-ink-2 hover:bg-ink/[0.1] hover:text-ink",
              )}
            >
              {r}
            </button>
          ))}
        </div>
      )}

      <div className="mt-4 space-y-4">
        {found.state === "loading" && <Skeleton lines={4} />}
        {found.state === "error" && <ErrorNote compact error={found.error} />}
        {found.state === "none" && (
          <p className="text-sm text-ink-3">
            找不到这条回复背后的任务，引用无处可指。
            {found.activation && (
              <>
                {" "}
                <Link className="font-medium text-ink-2 hover:text-ink" to={`/activation/${encodeURIComponent(found.activation)}`}>
                  打开激活
                </Link>
              </>
            )}
          </p>
        )}
        {task && (
          <>
            <div className="flex items-start justify-between gap-3 rounded-md border bg-sunken/50 px-3.5 py-2.5">
              <div className="min-w-0">
                <p className="text-2xs font-medium text-ink-3">来自任务</p>
                <p className="mt-0.5 line-clamp-2 text-sm text-ink">{task.goal || task.prompt}</p>
              </div>
              <Link to={`/task/${encodeURIComponent(task.id)}`} className="inline-flex shrink-0 items-center gap-0.5 pt-0.5 text-xs font-medium text-ink-3 hover:text-ink">
                打开
                <ArrowUpRight className="h-3 w-3" />
              </Link>
            </div>

            {(entry || verified || unknown) && (
              <div className={clsx("rounded-md border px-3.5 py-2.5", unknown ? "border-warn/25 bg-warn/[0.07]" : "bg-raised")}>
                <p className={clsx("inline-flex items-center gap-1.5 text-2xs font-medium", unknown ? "text-warn" : "text-ok")}>
                  {unknown ? <TriangleAlert className="h-3 w-3" /> : <ShieldCheck className="h-3 w-3" />}
                  {unknown ? "未对应任何工具调用" : EVIDENCE}
                </p>
                {entry && (
                  <div className="mt-1.5 flex min-w-0 items-start gap-1.5">
                    <span className="h-5 shrink-0 rounded-sm bg-ink/[0.05] px-1.5 text-2xs leading-5 text-ink-2">{EVIDENCE_ACTION[entry.action]}</span>
                    <span className="min-w-0 flex-1 truncate font-mono text-xs leading-5 text-ink-2" title={entry.headline}>
                      {entry.headline}
                    </span>
                    <span className={clsx("num h-5 shrink-0 whitespace-nowrap text-2xs leading-5", entry.ok ? "text-ok" : "text-warn")}>
                      {entry.ok ? `✓${entry.durationMs !== null ? ` ${duration(entry.durationMs)}` : ""}` : "✗ 失败"}
                    </span>
                  </div>
                )}
                {entry?.output && <p className="mt-1.5 line-clamp-4 whitespace-pre-wrap border-l-2 pl-2.5 font-mono text-2xs text-ink-3 [overflow-wrap:anywhere]">{entry.output}</p>}
              </div>
            )}

            {step ? (
              <div className="space-y-1.5">
                <p className="num text-2xs text-ink-3">{clock(step.at)}</p>
                <ToolRow
                  key={`${task.id}:${refId}`}
                  refId={refId}
                  name={step.name}
                  summary={step.summary}
                  args={step.arguments}
                  output={step.output}
                  ms={step.durationMs}
                  error={step.isError}
                  device={step.device}
                  defaultOpen
                />
              </div>
            ) : (
              <p className="text-sm text-ink-3">该任务中没有工具调用 {refId}</p>
            )}
          </>
        )}
      </div>
    </div>
  );
}
