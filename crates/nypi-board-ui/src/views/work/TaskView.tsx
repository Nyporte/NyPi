// A task (`/task/:id`): how it stands and what it is for, the citations it makes, report.md beside
// the Evidence Manifest, the goal's plan, its brief and findings, and the whole story step by step.
// While it runs, its own stream keeps it current and the bar on top steers or stops it.
import clsx from "clsx";
import { ArrowLeft, ArrowUpRight, CircleCheck, MessageSquareText, Square, TriangleAlert } from "lucide-react";
import { useEffect, useState } from "react";
import { Link, useParams } from "react-router-dom";
import { act } from "@/api/client";
import { usePageStream } from "@/api/live";
import type { TaskDetail } from "@/api/types";
import { cost, stamp, tokens } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { Evidence } from "@/components/detail/Evidence";
import { Story } from "@/components/detail/Story";
import { Markdown } from "@/components/Markdown";
import { RunCard } from "@/components/run/RunCard";
import { Button, ErrorNote, Skeleton, StatusTag, TwoStepButton } from "@/components/ui";
import { isComposing } from "@/lib/keys";

function SteerBar({ process }: { process: string }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const send = async () => {
    if (!text.trim() || busy) return;
    setBusy(true);
    const r = await act({ action: "message", process, text: text.trim() }, { done: "Steer sent" });
    setBusy(false);
    if (r.ok) setText("");
  };
  return (
    <div className="flex items-center gap-2">
      <div className="flex flex-1 items-center gap-2 rounded-[10px] border bg-raised px-3 shadow-soft focus-within:border-accent/40">
        <MessageSquareText className="h-3.5 w-3.5 shrink-0 text-ink-3" />
        <input
          className="h-8 min-w-0 flex-1 bg-transparent text-sm outline-none placeholder:text-ink-3"
          placeholder="Steer: tell it what to change…"
          value={text}
          disabled={busy}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !isComposing(e)) {
              e.preventDefault();
              void send();
            } else if (e.key === "Escape") setText("");
          }}
        />
      </div>
      <TwoStepButton size="sm" icon={<Square className="h-3 w-3" />} armedLabel="Stop it?" onConfirm={() => act({ action: "stop", process }, { done: "Stopped" })}>
        Stop
      </TwoStepButton>
    </div>
  );
}

export function TaskView() {
  const { id = "" } = useParams();
  const { data, error, reload, set } = useApi<TaskDetail>(`/api/task/${encodeURIComponent(id)}`);
  const [tab, setTab] = useState("evidence");
  const [lit, setLit] = useState<string | null>(null);
  useEffect(() => {
    setTab("evidence");
    setLit(null);
  }, [id]);
  const process = useBoard((s) => (data?.live ? s.now?.processes.find((p) => p.id === data.live) ?? null : null));
  const flight = useBoard((s) => (data?.live ? s.workers[data.live] ?? null : null));
  usePageStream(id ? `task=${encodeURIComponent(id)}` : null, (e) => {
    if (e.event === "task" && e.task.id === id) set(e.task);
  });
  useEffect(() => {
    if (!lit) return;
    document.getElementById(`step-${lit}`)?.scrollIntoView({ behavior: "smooth", block: "center" });
  }, [lit]);

  if (error) return <ErrorNote error={error} onRetry={reload} />;
  if (!data) return <Skeleton lines={10} className="p-10" />;
  const tabs = [
    ["evidence", "Report & Evidence"],
    ...(data.plan ? [["plan", "Plan"]] : []),
    ...(data.brief ? [["brief", "Brief"]] : []),
    ...(data.findings ? [["findings", "Findings"]] : []),
  ] as [string, string][];
  const refs = data.verifiedRefs ?? [];
  const unknown = data.unknownRefs ?? [];
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto max-w-[1040px] px-6 pb-20 pt-8 md:px-10">
        <Link to="/work" className="inline-flex items-center gap-1 text-xs font-medium text-ink-3 hover:text-ink">
          <ArrowLeft className="h-3.5 w-3.5" />
          Work
        </Link>
        <div className="mt-4 flex flex-wrap items-center gap-2 text-xs text-ink-3">
          <StatusTag status={data.state} />
          <span className="font-mono">{data.id}</span>
          <span>·</span>
          <span>{data.origin || "—"}</span>
          {data.place && <span>· {data.place}</span>}
          <span>· {stamp(data.created)}</span>
        </div>
        <h1 className="display mt-3 text-[30px] md:text-[34px]">{data.goal}</h1>
        {data.note && <p className="mt-2 max-w-[68ch] text-md text-ink-2">{data.note}</p>}
        <div className="num mt-4 flex flex-wrap gap-x-5 gap-y-1 text-xs text-ink-3">
          <span>
            {tokens(data.tokensIn)} in · {tokens(data.tokensOut)} out
          </span>
          <span>{cost(data.cost)}</span>
          {(data.rounds ?? 0) > 0 && <span>{data.rounds} sent back</span>}
          {data.attempts > 1 && <span>{data.attempts} attempts</span>}
          {data.parent && (
            <Link to={`/task/${encodeURIComponent(data.parent.id)}`} className="hover:text-ink">
              Works for: {data.parent.goal}
            </Link>
          )}
          {data.activation && (
            <Link to={`/activation/${encodeURIComponent(data.activation)}`} className="inline-flex items-center gap-0.5 hover:text-ink">
              Started by {data.activation}
              <ArrowUpRight className="h-3 w-3" />
            </Link>
          )}
          {data.goalId && (
            <Link to={`/work?tab=goals&goal=${encodeURIComponent(data.goalId)}`} className="hover:text-ink">
              Goal {data.goalId}
            </Link>
          )}
        </div>
        {data.live && (
          <div className="mt-6">
            <SteerBar process={data.live} />
          </div>
        )}
        {data.prompt && (
          <div className="mt-8 rounded-[14px] bg-sunken px-5 py-4">
            <p className="label mb-1">The brief it was given</p>
            <p className="whitespace-pre-wrap font-serif text-[16.5px] leading-[1.6] text-ink">{data.prompt}</p>
          </div>
        )}
        {(refs.length > 0 || unknown.length > 0) && (
          <div className="mt-6 flex flex-wrap items-center gap-1.5 text-xs">
            <span className="mr-1 text-ink-3">It cites</span>
            {refs.map((r) => (
              <button key={r} type="button" onClick={() => setLit(r)} className="inline-flex items-center gap-1 rounded-[6px] bg-ok/10 px-1.5 py-0.5 font-mono text-[11px] font-medium text-ok hover:bg-ok/20">
                <CircleCheck className="h-3 w-3" />
                {r}
              </button>
            ))}
            {unknown.map((r) => (
              <span key={r} className="inline-flex items-center gap-1 rounded-[6px] bg-warn/10 px-1.5 py-0.5 font-mono text-[11px] font-medium text-warn" title="Matches no tool call of this task">
                <TriangleAlert className="h-3 w-3" />
                {r}
              </span>
            ))}
          </div>
        )}

        <section className="mt-8">
          <div className="segmented mb-4">
            {tabs.map(([tid, label]) => (
              <button key={tid} type="button" aria-pressed={tab === tid} onClick={() => setTab(tid)}>
                {label}
              </button>
            ))}
          </div>
          {tab === "evidence" && (
            <Evidence report={data.report} manifest={data.manifest} verifiedRefs={refs} unknownRefs={unknown} uncheckedChange={!!data.uncheckedChange} />
          )}
          {tab !== "evidence" && (
            <div className="rounded-[16px] border bg-raised px-6 py-6 shadow-soft md:px-8">
              {tab === "plan" && data.plan && (
                <>
                  <p className="mb-3 font-mono text-2xs text-ink-3">{data.plan.path}</p>
                  <Markdown text={data.plan.text} variant="note" />
                </>
              )}
              {tab === "brief" && data.brief && <Markdown text={data.brief} variant="note" />}
              {tab === "findings" && data.findings && <Markdown text={data.findings} variant="note" />}
            </div>
          )}
        </section>

        {process && (
          <section className="mt-10">
            <h2 className="mb-3 text-[13px] font-semibold">Running now</h2>
            <RunCard process={process} flight={flight ?? data.flight ?? null} large />
          </section>
        )}

        <section className={clsx("mt-10")}>
          <div className="mb-4 flex items-baseline justify-between">
            <h2 className="display text-[22px]">Step by step</h2>
            <span className="num text-xs text-ink-3">{data.steps.length} steps</span>
          </div>
          <Story steps={data.steps} highlight={lit} />
        </section>

        {data.children.length > 0 && (
          <section className="mt-6">
            <h2 className="mb-2 text-[13px] font-semibold">Handed on</h2>
            <div className="flex flex-wrap gap-2">
              {data.children.map((c) => (
                <Link key={c.id} to={`/task/${encodeURIComponent(c.id)}`} className="chip">
                  <span className="dot bg-worker" />
                  {c.goal}
                </Link>
              ))}
            </div>
          </section>
        )}
        <div className="mt-8">
          <Button size="sm" variant="quiet" onClick={reload}>
            Read it again
          </Button>
        </div>
      </div>
    </div>
  );
}
