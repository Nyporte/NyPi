// The choices the Principal offers beneath one of Lucia's replies (decision D144). While the
// decision is open they are cards: one click sends a choice's words as the user's message (the one
// recommended carries a mark), and the pencil beside each puts its words in the composer to be
// changed first. Once the user has answered or dismissed that turn, they settle into one quiet line, the choice
// picked marked, each still able to fill the composer (as words of the user's own, addressed to
// nothing: the question is closed), so scrolling back past old decisions shows no call to act.
import clsx from "clsx";
import { ArrowUp, Check, Pencil } from "lucide-react";
import type { DecisionChoiceView } from "@/api/types";
import type { Decision } from "@/lib/decisions";
import { Spinner } from "@/components/ui";
import { choiceKey, editTarget, useDecide } from "./decide";

export function DecisionCards({ turnId, choices, decision }: { turnId: string; choices: readonly DecisionChoiceView[]; decision: Decision }) {
  const { pick, edit, sending } = useDecide();
  if (decision.state === "answered") {
    return (
      <div className="mt-3 flex flex-wrap items-center gap-x-1 gap-y-1 text-2xs text-ink-3" aria-label="已回答的选项">
        <span className="mr-1">选项</span>
        {choices.map((choice, i) => {
          const picked = decision.picked === i;
          return (
            <button
              key={i}
              type="button"
              onClick={() => edit(choice.reply, editTarget(decision, turnId))}
              title={`放入输入框：${choice.reply}`}
              className={clsx(
                "inline-flex h-6 max-w-full items-center gap-1 rounded-full px-2 transition-colors hover:bg-ink/[0.05] hover:text-ink-2 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/30",
                picked ? "bg-ink/[0.04] font-medium text-ink-2" : "text-ink-3",
              )}
            >
              {picked && <Check className="h-3 w-3 shrink-0 text-ok" />}
              <span className="truncate">{choice.label}</span>
            </button>
          );
        })}
      </div>
    );
  }
  const busy = sending !== null;
  return (
    <div className="mt-4 grid gap-2 sm:grid-cols-2" role="group" aria-label="请选择">
      {choices.map((choice, i) => {
        const key = choiceKey(turnId, i);
        const mine = sending === key;
        return (
          <div
            key={i}
            className={clsx(
              "group/choice relative flex min-w-0 items-stretch rounded-lg border bg-raised transition-[border-color,background-color,opacity,box-shadow] duration-200",
              choice.recommended ? "border-accent/35 shadow-[0_0_0_3px_rgb(var(--accent)/0.06)]" : "hover:border-ink/20",
              busy && !mine && "opacity-55",
            )}
          >
            <button
              type="button"
              disabled={busy}
              aria-busy={mine || undefined}
              onClick={() => pick(key, choice.reply, turnId)}
              title={`发送：${choice.reply}`}
              className="flex min-w-0 flex-1 items-start gap-2.5 rounded-l-lg px-3.5 py-2.5 text-left transition-colors hover:bg-ink/[0.025] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent/35 disabled:cursor-default disabled:hover:bg-transparent"
            >
              <span className="min-w-0 flex-1">
                <span className="flex items-center gap-2">
                  <span className="truncate text-sm font-medium text-ink">{choice.label}</span>
                  {choice.recommended && <span className="shrink-0 rounded-full bg-accent/10 px-1.5 py-px text-2xs font-medium text-accent">推荐</span>}
                </span>
                {choice.description && <span className="mt-0.5 block text-xs leading-[1.5] text-ink-3">{choice.description}</span>}
              </span>
              <span
                className={clsx(
                  "mt-0.5 grid h-5 w-5 shrink-0 place-items-center rounded-full transition-[opacity,background-color,color] duration-200",
                  mine ? "opacity-100" : "opacity-0 group-hover/choice:opacity-100 group-focus-within/choice:opacity-100 hover-none:opacity-100",
                  choice.recommended ? "bg-accent text-canvas" : "bg-ink/[0.07] text-ink-2",
                )}
                aria-hidden
              >
                {mine ? <Spinner className="h-3 w-3" /> : <ArrowUp className="h-3 w-3 stroke-[2.25]" />}
              </span>
            </button>
            <button
              type="button"
              onClick={() => edit(choice.reply, editTarget(decision, turnId))}
              aria-label={`修改后发送：${choice.label}`}
              title="修改后发送"
              className="grid w-9 shrink-0 place-items-center rounded-r-lg border-l text-ink-3 transition-colors hover:bg-ink/[0.04] hover:text-ink-2 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent/35"
            >
              <Pencil className="h-3.5 w-3.5" />
            </button>
          </div>
        );
      })}
    </div>
  );
}
