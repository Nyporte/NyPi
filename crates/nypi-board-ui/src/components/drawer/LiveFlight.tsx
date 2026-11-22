// The drawer's Live Flight: what the Principal is deciding (its step, its words as they come, its
// stack and queue) and a card for every running worker.
import clsx from "clsx";
import { ArrowUpRight, Wind } from "lucide-react";
import { Link } from "react-router-dom";
import type { ActivationCard, PlaneLive } from "@/api/types";
import { useBoard } from "@/store";
import { workerRuns } from "@/lib/derive";
import { isFlying } from "@/lib/flight";
import { ago, duration, priorityCode, shortModel } from "@/lib/format";
import { tailOf } from "@/lib/format";
import { useNowTick } from "@/lib/useApi";
import { RunCard } from "../run/RunCard";
import { Empty, Spinner } from "../ui";

function QueueRow({ card, mark }: { card: ActivationCard; mark: string }) {
  return (
    <Link to={`/activation/${encodeURIComponent(card.id)}`} className="row-hover flex items-center gap-2.5 rounded-[9px] px-2 py-1.5 text-sm">
      <span className="tag shrink-0">{priorityCode(card.priority)}</span>
      <span className="truncate text-ink-2">{card.topic}</span>
      <span className="flex-1" />
      <span className="shrink-0 text-2xs text-ink-3">{mark}</span>
    </Link>
  );
}

export function PrincipalFlight({ live, active, suspended, queued }: { live: PlaneLive | null; active: ActivationCard | null; suspended: ActivationCard[]; queued: ActivationCard[] }) {
  const now = useNowTick(1000);
  const id = live?.id ?? active?.id;
  const flying = isFlying(live);
  return (
    <article className="rounded-[16px] border bg-raised p-4 shadow-soft">
      <header className="flex items-center gap-2">
        <span className={clsx("dot bg-principal", flying && "breathe text-principal")} />
        <span className="text-xs font-semibold text-principal">Principal</span>
        {active && <span className="tag">{priorityCode(active.priority)}</span>}
        <span className="flex-1" />
        {id && (
          <Link to={`/activation/${encodeURIComponent(id)}`} className="inline-flex items-center gap-0.5 text-2xs font-medium text-ink-3 hover:text-ink">
            {id}
            <ArrowUpRight className="h-3 w-3" />
          </Link>
        )}
      </header>
      <p className="display mt-2 text-[17px] text-ink">{live?.origin || active?.topic || "Deciding"}</p>
      <p className="num mt-1 flex items-center gap-2 text-xs text-ink-3">
        {flying && <Spinner className="text-principal" />}
        <span className="text-ink-2">{flying ? live!.step : "Between steps"}</span>
        {live?.model && <span className="font-mono">· {shortModel(live.model)}</span>}
        {live?.startedAt && <span>· {duration(now - new Date(live.startedAt).getTime())}</span>}
        {active && <span>· {active.steps} steps</span>}
      </p>
      {flying && live!.thinkingNow && live!.thinking && (
        <div className="tail-clamp mt-3 max-h-[6.5em]"><p className="font-serif text-[14px] italic leading-relaxed text-ink-2">{tailOf(live!.thinking, 420)}</p></div>
      )}
      {flying && !live!.thinkingNow && live!.text && <div className="tail-clamp mt-3 max-h-[8.1em]"><p className="caret font-serif text-[14.5px] leading-relaxed text-ink">{tailOf(live!.text, 420)}</p></div>}
      {flying && live!.tools.length > 0 && (
        <div className="mt-3 space-y-1 border-t pt-2.5">
          {live!.tools.slice(-4).map((t) => (
            <div key={t.callId} className="flex items-center gap-2 text-xs">
              {t.status === "running" ? <Spinner className="text-principal" /> : <span className={clsx("dot ml-[3px] mr-[3px]", t.status === "failed" ? "bg-err" : "bg-ok/70")} />}
              <span className="font-mono font-medium text-ink">{t.name}</span>
              <span className="truncate text-ink-3">{t.summary}</span>
            </div>
          ))}
        </div>
      )}
      {(suspended.length > 0 || queued.length > 0) && (
        <div className="mt-3 border-t pt-2">
          {[...suspended].reverse().map((c, i) => (
            <QueueRow key={c.id} card={c} mark={i === 0 ? "Suspended · resumes first" : "Suspended"} />
          ))}
          {queued.map((c, i) => (
            <QueueRow key={c.id} card={c} mark={`Queued ${i + 1} · ${ago(c.created)}`} />
          ))}
        </div>
      )}
    </article>
  );
}

export function LiveFlight() {
  const now = useBoard((s) => s.now);
  const principalLive = useBoard((s) => s.principalLive);
  const workers = useBoard((s) => s.workers);
  const principal = now?.planes?.principal;
  const runs = workerRuns(now, workers);
  const principalBusy = isFlying(principalLive) || !!principal?.active;
  if (!principalBusy && runs.length === 0 && !principal?.queued.length) {
    return (
      <Empty icon={<Wind />} title="All quiet">
        When the Principal or a Worker starts, its flight shows here: each step, the Context it fills, and the output of what it runs.
      </Empty>
    );
  }
  return (
    <div className="space-y-3 p-4">
      {(principalBusy || !!principal?.queued.length) && (
        <PrincipalFlight live={principalLive} active={principal?.active ?? null} suspended={principal?.suspended ?? []} queued={principal?.queued ?? []} />
      )}
      {runs.length > 0 && (
        <>
          <p className="label px-1 pt-2">
            Workers <span className="num">· {runs.length}</span>
          </p>
          {runs.map((r) => (
            <RunCard key={r.process.id} process={r.process} flight={r.flight} />
          ))}
        </>
      )}
    </div>
  );
}
