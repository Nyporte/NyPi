// One running worker, as Live Flight and the Active Pool show it: its step, the Context bar, retry
// info, the running tool with its output tail, what it is writing, and Steer, Interrupt Tool, Stop.
import clsx from "clsx";
import { ArrowUpRight, CircleAlert, CornerDownLeft, Hand, MessageSquareText, OctagonX, RotateCw, Square } from "lucide-react";
import { memo, useEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { act } from "@/api/client";
import type { PlaneLive, Process, ToolLive } from "@/api/types";
import { cost, duration, fill, shortModel, tokens } from "@/lib/format";
import { stepSince, stepWords } from "@/lib/derive";
import { isComposing } from "@/lib/keys";
import { useNowTick } from "@/lib/useApi";
import { Reveal } from "../detail/parts";
import { Activity } from "./Activity";
import { Button, Meter, Since, Spinner, TwoStepButton } from "../ui";

function Steer({ process, onDone }: { process: string; onDone: () => void }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => ref.current?.focus(), []);
  const send = async () => {
    const said = text.trim();
    if (!said || busy) return;
    setBusy(true);
    const result = await act({ action: "message", process, text: said }, { done: "Steer sent" });
    setBusy(false);
    if (result.ok) {
      setText("");
      onDone();
    }
  };
  return (
    <div className="flex items-center gap-2 rounded-md border bg-raised py-1 pl-3 pr-1 shadow-soft focus-within:border-accent/40 focus-within:shadow-[0_0_0_3px_rgb(var(--accent)/0.12)]">
      <input
        ref={ref}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            onDone();
          } else if (e.key === "Enter" && !isComposing(e)) {
            e.preventDefault();
            void send();
          }
        }}
        placeholder="Tell it what to change…"
        className="h-7 min-w-0 flex-1 bg-transparent text-sm text-ink outline-none placeholder:text-ink-3 touch:text-base"
        aria-label="Steer"
        readOnly={busy}
        aria-busy={busy || undefined}
      />
      <button type="button" className="btn btn-primary btn-sm" onClick={send} disabled={busy || !text.trim()}>
        <CornerDownLeft className="h-3.5 w-3.5" />
        Send
      </button>
    </div>
  );
}

function RetryLine({ since, attempt, max, delayMs, error }: { since: string; attempt: number; max: number; delayMs: number; error: string }) {
  const now = useNowTick(1000);
  const left = Math.max(0, new Date(since).getTime() + delayMs - now);
  return (
    <div className="rounded-md border border-warn/25 bg-warn/[0.06] px-3 py-2.5">
      <p className="flex items-center gap-1.5 text-sm font-medium text-warn">
        <RotateCw className="h-3.5 w-3.5" />
        Retry {attempt} of {max}
        <span className="num font-normal text-ink-2">{left > 0 ? `· next attempt in ${Math.ceil(left / 1000)} s` : "· trying now"}</span>
      </p>
      {error && <p className="mt-1 line-clamp-3 font-mono text-xs text-ink-2">{error}</p>}
    </div>
  );
}

export function ToolLine({ tool }: { tool: ToolLive }) {
  return (
    <div className="flex items-center gap-2 text-xs">
      {tool.status === "running" ? <Spinner className="shrink-0 text-worker" /> : tool.status === "failed" ? <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" /> : <span className="dot ml-[3px] mr-[3px] shrink-0 bg-ok/70" />}
      <span className="max-w-[40%] shrink-0 truncate font-mono font-medium text-ink" title={tool.name}>
        {tool.name}
      </span>
      <span className="min-w-0 flex-1 truncate text-ink-3" title={tool.summary}>{tool.summary}</span>
      {tool.durationMs != null && <span className="num shrink-0 whitespace-nowrap text-2xs text-ink-3">{duration(tool.durationMs)}</span>}
    </div>
  );
}

type RunCardProps = { process: Process; flight: PlaneLive | null; large?: boolean };

/** Drawn again only when its process says something new or its flight moved: every snapshot of
 * the home screen brings new process objects with the same content. */
export const RunCard = memo(RunCardView, (a, b) => a.flight === b.flight && a.large === b.large && JSON.stringify(a.process) === JSON.stringify(b.process));

function RunCardView({ process, flight, large }: RunCardProps) {
  const [steering, setSteering] = useState(false);
  const steerButton = useRef<HTMLButtonElement>(null);
  const step = process.step;
  const since = stepSince(step);
  const running = flight?.tools.filter((t) => t.status === "running") ?? [];
  const current = running[running.length - 1] ?? null;
  const done = (flight?.tools ?? []).filter((t) => t.status !== "running").slice(-3);
  const toolRuns = step.kind === "tool" || !!current;
  const ctx = fill(process.contextTokens, process.contextWindow);
  const task = process.task!;
  const busy = step.kind !== "idle";

  return (
    <article className={clsx("rounded-lg border bg-raised shadow-soft", large ? "p-5" : "p-4")}>
      <header className="flex items-start gap-3">
        <span className={clsx("dot mt-[7px] bg-worker", busy && "breathe text-worker")} />
        <div className="min-w-0 flex-1">
          <Link to={`/task/${encodeURIComponent(task.id)}`} className="group inline-flex max-w-full items-start gap-1">
            <span className={clsx("line-clamp-2 font-medium text-ink group-hover:underline group-hover:decoration-ink/30 group-hover:underline-offset-2", large ? "text-lg" : "text-base")} title={task.goal}>
              {task.goal}
            </span>
            <ArrowUpRight className="mt-[3px] h-3.5 w-3.5 shrink-0 text-ink-3" />
          </Link>
          <p className="num mt-0.5 flex min-w-0 items-center gap-x-1.5 overflow-hidden whitespace-nowrap text-xs text-ink-3">
            <span className="min-w-0 truncate" title={process.cwd}>{process.cwd.split("/").pop() || process.cwd}</span>·<span>{shortModel(process.model)}</span>
            {process.runStarted && <>·<Since from={process.runStarted} /></>}·<span>{cost(process.runCost)}</span>
            {large && <span className="hidden font-mono text-ink-3/70 sm:inline">· {task.id}</span>}
          </p>
        </div>
      </header>

      <div className="mt-3.5 space-y-3">
        {step.kind === "retrying" ? (
          <RetryLine since={step.since} attempt={step.attempt} max={step.maxAttempts} delayMs={step.delayMs} error={step.error} />
        ) : step.kind === "approval" ? (
          <Link
            to={`/?approval=${encodeURIComponent(step.id)}`}
            className="flex items-center gap-2 rounded-md px-3 py-2.5 text-sm transition-colors hover:brightness-[0.98]"
            style={{ background: "rgb(var(--spark-fill) / 0.1)" }}
          >
            <Hand className="h-3.5 w-3.5 text-spark" />
            <span className="text-ink">
              Waiting for you to allow <span className="font-mono font-medium">{step.tool}</span>
            </span>
            <span className="flex-1" />
            <span className="text-xs font-medium text-spark">Answer</span>
          </Link>
        ) : (
          <p className="flex min-w-0 items-center gap-2 text-sm text-ink-2">
            {busy && <Spinner className="text-worker" />}
            <span className="shrink-0 whitespace-nowrap text-ink">{stepWords(step)}</span>
            {step.kind === "tool" && <span className="min-w-0 truncate font-mono text-xs text-ink-3" title={step.summary}>{step.summary}</span>}
            {since && <Since from={since} className="num ml-auto shrink-0 text-2xs text-ink-3" />}
          </p>
        )}

        {/* One box of fixed height for what it produces now: the card does not grow with the text. */}
        {busy && (
          <Activity
            large={large}
            output={current?.outputTail || undefined}
            writing={flight && !flight.thinkingNow && flight.step === "Writing" ? flight.tail : undefined}
            thinking={flight?.thinkingNow ? flight.thinking : undefined}
          />
        )}

        {done.length > 0 && (
          <div className="space-y-1.5 border-t pt-3">
            {done.map((t) => (
              <ToolLine key={t.callId} tool={t} />
            ))}
          </div>
        )}

        {/* A coding agent keeps its own context and reports none: no bar that would read 0%. */}
        {process.contextWindow > 0 && process.contextTokens > 0 && (
        <div>
          <div className="mb-1.5 flex items-baseline justify-between text-2xs">
            <span className="font-medium text-ink-3">Context</span>
            <span className={clsx("num", ctx >= 0.8 ? "text-warn" : "text-ink-3")}>
              {tokens(process.contextTokens)} of {tokens(process.contextWindow)} · {Math.round(ctx * 100)}%
            </span>
          </div>
          <Meter value={ctx} />
        </div>
        )}
        {process.dropped > 0 && <p className="text-2xs text-warn">{process.dropped} events dropped: the board fell behind.</p>}
      </div>

      <Reveal open={steering}>
        <div className="pt-3">
          <Steer
            process={process.id}
            onDone={() => {
              setSteering(false);
              // The focus goes back to where the steer was opened from, not to the page.
              window.setTimeout(() => steerButton.current?.focus(), 0);
            }}
          />
        </div>
      </Reveal>

      <footer className="mt-4 flex flex-wrap items-center gap-1.5">
        <Button ref={steerButton} size="sm" onClick={() => setSteering((s) => !s)} aria-expanded={steering}>
          <MessageSquareText className="h-3.5 w-3.5" />
          Steer
        </Button>
        <Button
          size="sm"
          disabled={!toolRuns}
          title="Cut short only the tool call running now; the run goes on"
          onClick={() => act({ action: "interruptTool", process: process.id }, { done: "Tool interrupted" })}
        >
          <OctagonX className="h-3.5 w-3.5" />
          Interrupt Tool
        </Button>
        <span className="flex-1" />
        <TwoStepButton size="sm" icon={<Square className="h-3 w-3" />} armedLabel="Stop it?" onConfirm={() => act({ action: "stop", process: process.id }, { done: "Stopped" })}>
          Stop
        </TwoStepButton>
      </footer>
    </article>
  );
}
