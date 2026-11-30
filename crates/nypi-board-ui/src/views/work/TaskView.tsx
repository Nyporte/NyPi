// A task (`/task/:id`): how it stands and what it is for, the citations it makes, report.md beside
// the Evidence Manifest, the goal's plan, its brief and findings, and the whole story step by step.
// While it runs, its own stream keeps it current and the bar on top steers or stops it. Each task
// is its own page (keyed by id): another task opens blank and at the top, never on this one's end.
import { shareByJson } from "@/lib/share";
import clsx from "clsx";
import { ArrowLeft, ArrowUpRight, CircleCheck, MessageSquareText, Square, TriangleAlert, Waypoints } from "lucide-react";
import { useEffect, useState } from "react";
import { Link, useParams } from "react-router-dom";
import { act } from "@/api/client";
import { usePageStream } from "@/api/live";
import type { PlaneLive, TaskDetail } from "@/api/types";
import { cost, plural, stamp, tokens } from "@/lib/format";
import { useBackLink } from "@/lib/routes";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { Evidence } from "@/components/detail/Evidence";
import { Story } from "@/components/detail/Story";
import { Markdown } from "@/components/Markdown";
import { RunCard } from "@/components/run/RunCard";
import { Button, ErrorNote, SectionTitle, Skeleton, StatusTag, TwoStepButton } from "@/components/ui";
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
      <div className="flex flex-1 items-center gap-2 rounded-md border bg-raised px-3 shadow-soft focus-within:border-accent/40">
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
  return <TaskPage key={id} id={id} />;
}

function TaskPage({ id }: { id: string }) {
  const { data, error, reload, set } = useApi<TaskDetail>(`/api/task/${encodeURIComponent(id)}`);
  const back = useBackLink("/work", "Work");
  const [tab, setTab] = useState("evidence");
  const [lit, setLit] = useState<string | null>(null);
  usePageStream(id ? `task=${encodeURIComponent(id)}` : null, (e) => {
    // The story comes again whole about once a second while the task runs: its steps that did
    // not change stay the same objects, so only new or changed steps are drawn again.
    if (e.event === "task" && e.task.id === id) set((was) => (was ? { ...e.task, steps: shareByJson(was.steps, e.task.steps) } : e.task));
  });
  useEffect(() => {
    if (!lit) return;
    document.getElementById(`step-${lit}`)?.scrollIntoView({ behavior: "smooth", block: "center" });
  }, [lit]);

  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={10} className="p-10" />;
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
        <Link to={back.to} onClick={back.onClick} className="inline-flex items-center gap-1 text-xs font-medium text-ink-3 hover:text-ink">
          <ArrowLeft className="h-3.5 w-3.5" />
          {back.label}
        </Link>
        {error && (
          <div className="mt-3">
            <ErrorNote stale error={error} onRetry={reload} />
          </div>
        )}
        <div className="mt-4 flex flex-wrap items-center gap-2 text-xs text-ink-3">
          <StatusTag status={data.state} />
          <span className="font-mono">{data.id}</span>
          <span>·</span>
          <span>{data.origin || "—"}</span>
          {data.place && <span>· {data.place}</span>}
          <span>· {stamp(data.created)}</span>
        </div>
        <h1 className="h-page mt-3">{data.goal}</h1>
        {/* How it stands, in the worker's words; the tag above already says the state. */}
        {data.note && <Markdown className="mt-2 max-w-[64ch]" variant="ui" text={data.note.replace(/^(Blocked|Done|Failed):\s*/, "")} />}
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
          <Link to={`/trace/${encodeURIComponent(data.id)}`} className="inline-flex items-center gap-0.5 hover:text-ink">
            <Waypoints className="h-3 w-3" />
            Its trace
          </Link>
        </div>
        {data.live && (
          <div className="mt-6">
            <SteerBar process={data.live} />
          </div>
        )}
        {data.prompt && <Brief text={data.prompt} />}
        {(refs.length > 0 || unknown.length > 0) && (
          <div className="mt-6 flex flex-wrap items-center gap-1.5 text-xs">
            <span className="mr-1 text-ink-3">It cites</span>
            {refs.map((r) => (
              <button key={r} type="button" onClick={() => setLit(r)} className="inline-flex items-center gap-1 rounded-sm bg-ok/10 px-1.5 py-0.5 font-mono text-2xs font-medium text-ok hover:bg-ok/20">
                <CircleCheck className="h-3 w-3" />
                {r}
              </button>
            ))}
            {unknown.map((r) => (
              <span key={r} className="inline-flex items-center gap-1 rounded-sm bg-warn/10 px-1.5 py-0.5 font-mono text-2xs font-medium text-warn" title="Matches no tool call of this task">
                <TriangleAlert className="h-3 w-3" />
                {r}
              </span>
            ))}
          </div>
        )}

        <section className="mt-8">
          <div className="segmented mb-4" role="group" aria-label="What to read">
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
            <div className="rounded-lg border bg-raised px-6 py-6 shadow-soft md:px-8">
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

        {data.live && <RunningNow live={data.live} fallback={data.flight ?? null} />}

        <section className="mt-10">
          <SectionTitle aside={<span className="num">{plural(data.steps.length, "step")}</span>}>Step by step</SectionTitle>
          <Story steps={data.steps} highlight={lit} />
        </section>

        {data.children.length > 0 && (
          <section className="mt-10">
            <SectionTitle aside={<span className="num">{data.children.length}</span>}>Handed on</SectionTitle>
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

/** The brief the task was given, past a coding agent's standing first paragraph (the same for every
 * task), folded to its first lines until asked for whole. */
function Brief({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  const own = text.replace(/^You are carrying out a task for the user[^\n]*\n\n/, "").trim();
  const long = own.split("\n").length > 8 || own.length > 700;
  return (
    <div className="mt-8 rounded-lg bg-sunken px-5 py-4">
      <p className="label mb-1">The brief it was given</p>
      <p className={clsx("whitespace-pre-wrap font-serif text-md leading-[1.6] text-ink", long && !open && "line-clamp-[8]")}>{own}</p>
      {long && (
        <button type="button" className="mt-2 text-xs font-medium text-ink-3 hover:text-ink" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
          {open ? "Show less" : "Show the whole brief"}
        </button>
      )}
    </div>
  );
}

/** The task's run as it goes: the only part of the page that follows the live stream, so the page
 * around it (the story, the evidence) is not drawn again at each word the worker writes. */
function RunningNow({ live, fallback }: { live: string; fallback: PlaneLive | null }) {
  const process = useBoard((s) => s.now?.processes.find((p) => p.id === live) ?? null);
  const flight = useBoard((s) => s.workers[live] ?? null);
  if (!process) return null;
  return (
    <section className="mt-10">
      <SectionTitle>Running now</SectionTitle>
      <RunCard process={process} flight={flight ?? fallback} large />
    </section>
  );
}
