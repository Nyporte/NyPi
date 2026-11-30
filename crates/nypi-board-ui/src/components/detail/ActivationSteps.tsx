// An activation's story, step by step: model turns with their usage, tool calls (and the tasks they
// started), what it had chat say, where it was set aside and taken up, nudges, and how it ended.
import { memo } from "react";
import { useProgressive } from "@/lib/useProgressive";
import clsx from "clsx";
import { ArrowUpRight, Pause, Play } from "lucide-react";
import { Link } from "react-router-dom";
import type { ActivationStep } from "@/api/types";
import { clock, cost, duration, tokens } from "@/lib/format";
import { Markdown } from "../Markdown";
import { StimulusCard } from "./ChatTurnDetail";
import { Thinking, ToolRow } from "./parts";

function Rail({ tone, children, at, last }: { tone: string; children: React.ReactNode; at: string; last?: boolean }) {
  return (
    <li className="cv-auto relative grid grid-cols-[18px_1fr] gap-3">
      <div className="relative flex justify-center">
        <span className={clsx("relative z-[1] mt-[7px] h-[9px] w-[9px] rounded-full border-2 border-surface", tone)} />
        {!last && <span className="absolute bottom-[-14px] top-[18px] w-px bg-ink/[0.13]" />}
      </div>
      <div className="min-w-0 pb-5">
        <div className="num mb-1 text-2xs text-ink-3">{clock(at)}</div>
        {children}
      </div>
    </li>
  );
}

export const ActivationSteps = memo(function ActivationSteps({ steps }: { steps: ActivationStep[] }) {
  const drawn = useProgressive(steps.length);
  if (!steps.length) return <p className="text-sm text-ink-3">No steps yet.</p>;
  return (
    <ol>
      {steps.slice(0, drawn).map((step, i) => {
        const last = i === steps.length - 1;
        switch (step.kind) {
          case "said":
            return (
              <Rail key={i} tone="bg-principal" at={step.at} last={last}>
                <div className="space-y-2">
                  {step.thinking && <Thinking text={step.thinking} />}
                  {step.text && <Markdown text={step.text} variant="ui" />}
                  <div className="flex flex-wrap items-center gap-1.5 text-2xs text-ink-3">
                    {step.calls.map((c) => (
                      <span key={c} className="tag font-mono">
                        {c}
                      </span>
                    ))}
                    {step.model && <span className="font-mono">{step.model}</span>}
                    {step.durationMs ? <span className="num">· {duration(step.durationMs)}</span> : null}
                    {step.usage && (
                      <span className="num">
                        · {tokens(step.usage.inputTokens)} in · {tokens(step.usage.cacheReadTokens)} cached · {tokens(step.usage.outputTokens)} out · {cost(step.usage.cost)}
                      </span>
                    )}
                    {step.stopped && <span className="tag tag-warn">Stopped</span>}
                  </div>
                </div>
              </Rail>
            );
          case "tool":
            return (
              <Rail key={i} tone={step.isError ? "bg-err" : "bg-ink-3"} at={step.at} last={last}>
                <ToolRow name={step.name} args={step.arguments} output={step.output} ms={step.durationMs} error={step.isError} />
                {step.task && (
                  <Link to={`/task/${encodeURIComponent(step.task)}`} className="mt-1.5 inline-flex items-center gap-1 text-xs font-medium text-worker hover:underline">
                    <span className="dot bg-worker" />
                    {step.task}
                    <ArrowUpRight className="h-3 w-3" />
                  </Link>
                )}
              </Rail>
            );
          case "stimulus":
            return (
              <Rail key={i} tone="bg-chat" at={step.at} last={last}>
                <StimulusCard stimulus={step.stimulus} />
              </Rail>
            );
          case "suspended":
            return (
              <Rail key={i} tone="bg-warn" at={step.at} last={last}>
                <p className="flex items-center gap-1.5 text-sm text-ink-2">
                  <Pause className="h-3.5 w-3.5 text-warn" />
                  Suspended for{" "}
                  <Link className="link" to={`/activation/${encodeURIComponent(step.by)}`}>
                    {step.by}
                  </Link>{" "}
                  after {step.stepCount} steps
                </p>
              </Rail>
            );
          case "resumed":
            return (
              <Rail key={i} tone="bg-ok" at={step.at} last={last}>
                <p className="flex items-center gap-1.5 text-sm text-ink-2">
                  <Play className="h-3.5 w-3.5 text-ok" />
                  Resumed
                </p>
                {step.delta && <p className="mt-1 whitespace-pre-wrap rounded-md bg-sunken px-3 py-2 text-xs text-ink-2">{step.delta}</p>}
              </Rail>
            );
          case "nudged":
            return (
              <Rail key={i} tone="bg-warn" at={step.at} last={last}>
                <p className="text-sm font-medium text-warn">Nudged by the harness</p>
                <p className="mt-0.5 text-sm text-ink-2">{step.text}</p>
              </Rail>
            );
          case "joined":
            return (
              <Rail key={i} tone="bg-accent" at={step.at} last={last}>
                <p className="text-sm text-ink-2">
                  Joined by <Link className="link" to={`/activation/${encodeURIComponent(step.activation)}`}>{step.activation}</Link>: {step.topic}
                </p>
              </Rail>
            );
          case "finished":
            return (
              <Rail key={i} tone="bg-ok" at={step.at} last>
                <p className="text-sm font-medium text-ink">Finished</p>
                {step.summary && <p className="mt-0.5 text-sm text-ink-2">{step.summary}</p>}
                <p className="num mt-1 text-2xs text-ink-3">
                  {tokens(step.tokens)} tokens · {cost(step.cost)}
                </p>
              </Rail>
            );
        }
      })}
    </ol>
  );
});
