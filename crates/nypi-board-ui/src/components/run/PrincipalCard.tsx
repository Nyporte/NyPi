// The Principal as Live Flight and the Active Pool show it, beside the Workers and in their shape
// (RunCard): what it is deciding and why it was woken, its step and how long it has taken, its
// thinking or words as they come, the tools it calls, and what waits behind it. Between
// activations it says so, with what it has decided and spent today.
import clsx from "clsx";
import { ArrowUpRight } from "lucide-react";
import { memo } from "react";
import { Link } from "react-router-dom";
import type { ActivationCard, PlaneLive, PrincipalCard as Principal } from "@/api/types";
import { isFlying } from "@/lib/flight";
import { flightStepWords } from "@/lib/derive";
import { ago, cost, plural, priorityCode, shortModel } from "@/lib/format";
import { Since, Spinner } from "../ui";
import { Activity } from "./Activity";
import { ToolLine } from "./RunCard";

function QueueRow({ card, mark }: { card: ActivationCard; mark: string }) {
  return (
    <Link to={`/activation/${encodeURIComponent(card.id)}`} className="row-hover -mx-2 flex items-center gap-2.5 rounded-md px-2 py-1.5 text-sm">
      <span className="tag shrink-0">{priorityCode(card.priority)}</span>
      <span className="min-w-0 truncate text-ink-2">{card.topic}</span>
      <span className="flex-1" />
      <span className="shrink-0 text-2xs text-ink-3">{mark}</span>
    </Link>
  );
}

type Props = { principal: Principal | null; live: PlaneLive | null; large?: boolean };

export const PrincipalCard = memo(function PrincipalCard({ principal, live, large }: Props) {
  const flying = isFlying(live);
  const active = principal?.active ?? null;
  // A Principal's flight is one activation; older boards named it only by the flight's id.
  const id = (flying ? (live!.activationId ?? live!.id) : null) ?? active?.id ?? null;
  const busy = flying || !!active;
  const suspended = principal?.suspended ?? [];
  const queued = principal?.queued ?? [];
  const running = flying ? live!.tools.filter((t) => t.status === "running") : [];
  const done = flying ? live!.tools.filter((t) => t.status !== "running").slice(-3) : [];
  const title = active?.topic || (flying ? live!.origin : "") || (busy ? "决策中" : "等待下次激活");
  const model = shortModel((flying && live!.model) || principal?.model || "");

  return (
    <article className={clsx("rounded-lg border bg-raised shadow-soft", large ? "p-5" : "p-4")}>
      <header className="flex items-start gap-3">
        <span className={clsx("dot mt-[7px] bg-principal", flying && "breathe text-principal")} />
        <div className="min-w-0 flex-1">
          {id ? (
            <Link to={`/activation/${encodeURIComponent(id)}`} className="group inline-flex max-w-full items-start gap-1">
              <span className={clsx("line-clamp-2 font-medium text-ink group-hover:underline group-hover:decoration-ink/30 group-hover:underline-offset-2", large ? "text-lg" : "text-base")} title={title}>
                {title}
              </span>
              <ArrowUpRight className="mt-[3px] h-3.5 w-3.5 shrink-0 text-ink-3" />
            </Link>
          ) : (
            <p className={clsx("font-medium text-ink-2", large ? "text-lg" : "text-base")}>{title}</p>
          )}
          <p className="num mt-0.5 flex min-w-0 items-center gap-x-1.5 overflow-hidden whitespace-nowrap text-xs text-ink-3">
            <span className="font-medium text-principal">Principal</span>
            {active && <span className="tag">{priorityCode(active.priority)}</span>}
            {model && <>·<span>{model}</span></>}
            {busy ? (
              <>
                {flying && live!.startedAt && <>·<Since from={live!.startedAt} /></>}
                {active && <>·<span>{plural(active.steps, "步")}</span></>}
              </>
            ) : (
              principal && (
                <>
                  ·<span>今日 {plural(principal.decisionsToday, "项决策")}</span>·<span>{cost(principal.costToday)}</span>
                </>
              )
            )}
          </p>
        </div>
      </header>

      {busy && (
        <div className="mt-3.5 space-y-3">
          <p className="flex min-w-0 items-center gap-2 text-sm text-ink-2">
            {flying && <Spinner className="text-principal" />}
            <span className="shrink-0 whitespace-nowrap text-ink">{flying ? flightStepWords(live!.step) : "步骤间隙"}</span>
            {running[0] && <span className="min-w-0 truncate font-mono text-xs text-ink-3" title={running[0].summary}>{running[0].summary}</span>}
          </p>
          {flying && (
            <Activity large={large} writing={!live!.thinkingNow ? live!.text : undefined} thinking={live!.thinkingNow ? live!.thinking : undefined} />
          )}
          {done.length > 0 && (
            <div className="space-y-1.5 border-t pt-3">
              {done.map((t) => (
                <ToolLine key={t.callId} tool={t} />
              ))}
            </div>
          )}
        </div>
      )}

      {(suspended.length > 0 || queued.length > 0) && (
        <div className="mt-3 border-t pt-2">
          {[...suspended].reverse().map((c, i) => (
            <QueueRow key={c.id} card={c} mark={i === 0 ? "已挂起 · 优先恢复" : "已挂起"} />
          ))}
          {queued.map((c, i) => (
            <QueueRow key={c.id} card={c} mark={`排队 #${i + 1} · ${ago(c.created)}`} />
          ))}
        </div>
      )}
    </article>
  );
});
