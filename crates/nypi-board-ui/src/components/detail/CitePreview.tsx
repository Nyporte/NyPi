// A `[tN]` a chat reply cites, opened in the drawer: the tool call of the task the reply came from
// (the task the Principal's activation touched, else one chat looked up), with the Evidence
// Manifest's line for it and the reply's other citations a click away.
import clsx from "clsx";
import { ArrowUpRight, ShieldCheck, TriangleAlert } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { Link } from "react-router-dom";
import { get } from "@/api/client";
import type { ActivationDetail, ChatTurn, TaskDetail } from "@/api/types";
import { clock } from "@/lib/format";
import { citedRefs, citedStep, pickCitedTask, taskIdsIn } from "@/lib/refs";
import { useBoard } from "@/store";
import { ErrorNote, Skeleton } from "../ui";
import { parseManifest } from "./Evidence";
import { ToolRow } from "./parts";

type Found = { state: "loading" } | { state: "none"; activation: string | null } | { state: "found"; tasks: TaskDetail[] } | { state: "error"; error: string };

/** The tasks a turn's citations may point into: the stimulus's activation's, else those chat looked up. */
function useTurnTasks(turn: ChatTurn): Found {
  const [found, setFound] = useState<Found>({ state: "loading" });
  useEffect(() => {
    const abort = new AbortController();
    setFound({ state: "loading" });
    (async () => {
      let ids: string[] = [];
      const activation = turn.stimulus?.activation ?? null;
      if (activation) {
        // An activation gone from the logs is no dead end: the reply's own lookups still name tasks.
        const detail = await get<ActivationDetail>(`/api/activation/${encodeURIComponent(activation)}`, abort.signal).catch(() => null);
        ids = detail?.row.tasks ?? [];
      }
      if (!ids.length) ids = taskIdsIn(turn.toolCalls.map((t) => t.arguments).join("\n"));
      const tasks = await Promise.all(ids.slice(0, 6).map((id) => get<TaskDetail>(`/api/task/${encodeURIComponent(id)}`, abort.signal).catch(() => null)));
      const kept = tasks.filter((t): t is TaskDetail => t !== null);
      if (!abort.signal.aborted) setFound(kept.length ? { state: "found", tasks: kept } : { state: "none", activation });
    })().catch((e: unknown) => {
      if (!abort.signal.aborted) setFound({ state: "error", error: e instanceof Error ? e.message : String(e) });
    });
    return () => abort.abort();
  }, [turn.turnId]);
  return found;
}

export function CitePreview({ refId, turn }: { refId: string; turn: ChatTurn }) {
  const inspect = useBoard((s) => s.inspect);
  const found = useTurnTasks(turn);
  const cited = useMemo(() => {
    const all = citedRefs(turn.replyText);
    return all.includes(refId) ? all : [refId, ...all];
  }, [turn.replyText, refId]);

  const task = found.state === "found" ? pickCitedTask(found.tasks, refId) : null;
  const step = task ? citedStep(task.steps, refId) : null;
  const entry = useMemo(() => (task?.manifest ? parseManifest(task.manifest).lines.find((l) => l.ref === refId) ?? null : null), [task?.manifest, refId]);
  const verified = !!task?.verifiedRefs?.includes(refId);
  const unknown = !!task?.unknownRefs?.includes(refId);

  return (
    <div>
      <p className="label">Evidence · cited by Lucia's reply</p>
      <h2 className="h-pane mt-1.5">
        <span className="font-mono text-xl">{refId}</span>
        {step && <span className="text-ink-2"> · {step.name}</span>}
      </h2>
      {cited.length > 1 && (
        <div className="mt-3 flex flex-wrap gap-1.5" role="tablist" aria-label="Citations in this reply">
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
            No task could be found behind this reply, so the citation has nothing to point at.
            {found.activation && (
              <>
                {" "}
                <Link className="font-medium text-ink-2 hover:text-ink" to={`/activation/${encodeURIComponent(found.activation)}`}>
                  Open the activation
                </Link>
              </>
            )}
          </p>
        )}
        {task && (
          <>
            <div className="flex items-start justify-between gap-3 rounded-md border bg-sunken/50 px-3.5 py-2.5">
              <div className="min-w-0">
                <p className="text-2xs font-medium text-ink-3">From the task</p>
                <p className="mt-0.5 line-clamp-2 text-sm text-ink">{task.goal || task.prompt}</p>
              </div>
              <Link to={`/task/${encodeURIComponent(task.id)}`} className="inline-flex shrink-0 items-center gap-0.5 pt-0.5 text-xs font-medium text-ink-3 hover:text-ink">
                Open
                <ArrowUpRight className="h-3 w-3" />
              </Link>
            </div>

            {(entry || verified || unknown) && (
              <div className={clsx("rounded-md border px-3.5 py-2.5", unknown ? "border-warn/25 bg-warn/[0.07]" : "bg-raised")}>
                <p className={clsx("inline-flex items-center gap-1.5 text-2xs font-medium", unknown ? "text-warn" : "text-ok")}>
                  {unknown ? <TriangleAlert className="h-3 w-3" /> : <ShieldCheck className="h-3 w-3" />}
                  {unknown ? "Matches no tool call" : "Evidence Manifest"}
                </p>
                {entry && <p className="mt-1 break-words font-mono text-xs leading-[1.55] text-ink-2">{entry.text}</p>}
                {entry && entry.quote.length > 0 && <p className="mt-1 line-clamp-4 font-serif text-sm italic text-ink-3 [overflow-wrap:anywhere]">{entry.quote.join(" ")}</p>}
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
              <p className="text-sm text-ink-3">The task has no tool call {refId}.</p>
            )}
          </>
        )}
      </div>
    </div>
  );
}
