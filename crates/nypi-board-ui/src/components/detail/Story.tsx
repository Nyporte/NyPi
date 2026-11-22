// A task's story as a timeline: what was asked, each model turn, each tool step (marked with the
// `[tN]` a report cites it by), steers, reviews, notes, children, and how it ended.
import clsx from "clsx";
import { ArrowUpRight } from "lucide-react";
import { Link } from "react-router-dom";
import type { StoryStep } from "@/api/types";
import { clock, cost, shortModel, tokens } from "@/lib/format";
import { stepRefs } from "@/lib/refs";
import { Markdown } from "../Markdown";
import { StatusTag } from "../ui";
import { Thinking, ToolRow } from "./parts";

const NOTE_TONE = { plain: "bg-ink-3", good: "bg-ok", warning: "bg-warn", bad: "bg-err" } as const;

export function Story({ steps, highlight }: { steps: StoryStep[]; highlight?: string | null }) {
  const refs = stepRefs(steps);
  if (!steps.length) return <p className="text-sm text-ink-3">No steps yet.</p>;
  return (
    <ol className="relative">
      {steps.map((step, i) => {
        const last = i === steps.length - 1;
        let tone = "bg-ink-3";
        let body: React.ReactNode = null;
        switch (step.kind) {
          case "prompt":
            tone = "bg-accent";
            body = (
              <div>
                <p className="label mb-1">Asked by {step.from || "the user"}</p>
                <p className="whitespace-pre-wrap text-md text-ink">{step.text}</p>
              </div>
            );
            break;
          case "said":
            tone = step.error ? "bg-err" : "bg-worker";
            body = (
              <div className="space-y-2">
                {step.thinking && <Thinking text={step.thinking} />}
                {step.text && <Markdown text={step.text} variant="ui" />}
                {step.error && <p className="text-sm text-err">{step.error}</p>}
                <p className="num text-2xs text-ink-3">
                  <span className="font-mono">{shortModel(step.model)}</span> · {tokens(step.tokensIn)} in · {tokens(step.tokensOut)} out · {cost(step.cost)}
                </p>
              </div>
            );
            break;
          case "tool":
            tone = step.isError ? "bg-err" : "bg-ink/30";
            body = (
              <ToolRow
                refId={refs[i]}
                name={step.name}
                summary={step.summary}
                args={step.arguments}
                output={step.output}
                ms={step.durationMs}
                error={step.isError}
                device={step.device}
                highlight={!!highlight && refs[i] === highlight}
                defaultOpen={!!highlight && refs[i] === highlight}
              />
            );
            break;
          case "steer":
            tone = "bg-spark";
            body = (
              <div>
                <p className="label mb-1">Steer</p>
                <p className="text-sm text-ink">{step.text}</p>
              </div>
            );
            break;
          case "review":
            tone = step.accepted ? "bg-ok" : "bg-warn";
            body = (
              <div className="rounded-[10px] border bg-principal/[0.035] px-3 py-2.5">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-sm font-medium text-ink">{step.accepted ? "Accepted by the Principal" : "Sent back by the Principal"}</span>
                  <Link to={`/activation/${encodeURIComponent(step.activation)}`} className="inline-flex items-center gap-0.5 text-2xs text-ink-3 hover:text-ink">
                    {step.activation}
                    <ArrowUpRight className="h-3 w-3" />
                  </Link>
                </div>
                {step.summary && <p className="mt-1 text-sm text-ink-2">{step.summary}</p>}
              </div>
            );
            break;
          case "note":
            tone = NOTE_TONE[step.tone] ?? "bg-ink-3";
            body = (
              <div>
                <p className={clsx("text-sm font-medium", step.tone === "bad" ? "text-err" : step.tone === "warning" ? "text-warn" : "text-ink")}>{step.title}</p>
                {step.detail && <p className="mt-0.5 whitespace-pre-wrap text-sm text-ink-2">{step.detail}</p>}
              </div>
            );
            break;
          case "child":
            tone = "bg-worker";
            body = (
              <Link to={`/task/${encodeURIComponent(step.task.id)}`} className="flex items-center gap-2 rounded-[10px] border bg-raised px-3 py-2 text-sm hover:bg-sunken">
                <span className="text-ink-3">Handed to</span>
                <span className="truncate font-medium text-ink">{step.task.goal}</span>
                <span className="flex-1" />
                <StatusTag status={step.state} />
              </Link>
            );
            break;
          case "ended":
            tone = step.status === "done" ? "bg-ok" : step.status === "failed" ? "bg-err" : "bg-warn";
            body = (
              <div>
                <div className="flex items-center gap-2">
                  <span className="text-sm font-medium text-ink">Ended</span>
                  <StatusTag status={step.status} />
                </div>
                {step.text && <p className="mt-1 text-sm text-ink-2">{step.text}</p>}
                {step.answer && (
                  <div className="mt-2 rounded-[10px] bg-sunken px-3 py-2.5">
                    <Markdown text={step.answer} variant="ui" />
                  </div>
                )}
              </div>
            );
            break;
        }
        return (
          <li key={i} className="relative grid grid-cols-[18px_1fr] gap-3">
            <div className="relative flex justify-center">
              <span className={clsx("relative z-[1] mt-[7px] h-[9px] w-[9px] rounded-full border-2 border-surface", tone)} />
              {!last && <span className="absolute bottom-[-14px] top-[18px] w-px bg-ink/[0.13]" />}
            </div>
            <div className="min-w-0 pb-5">
              <div className="num mb-1 text-2xs text-ink-3">{clock(step.at)}</div>
              {body}
            </div>
          </li>
        );
      })}
    </ol>
  );
}
