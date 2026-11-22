// An activation (`/activation/:id`): what woke the Principal, the Briefing Pack put before it, its
// steps with their usage, and how it disposed of what started it. While it runs, it streams.
import { ArrowLeft, ArrowUpRight } from "lucide-react";
import { Link, useParams } from "react-router-dom";
import { usePageStream } from "@/api/live";
import type { ActivationDetail } from "@/api/types";
import { cost, duration, priorityCode, stamp, tokens } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { useBoard } from "@/store";
import { ActivationSteps } from "@/components/detail/ActivationSteps";
import { BriefingPack } from "@/components/detail/Briefing";
import { PrincipalFlight } from "@/components/drawer/LiveFlight";
import { CodeBlock, ErrorNote, Skeleton, StatusTag } from "@/components/ui";

const KIND: Record<string, string> = {
  userSignal: "A signal from Chat",
  taskSettled: "A task settled",
  inbound: "Material came in",
  schedulePrompt: "A schedule fired",
  idle: "Idle time (DMN)",
};

export function ActivationView() {
  const { id = "" } = useParams();
  const { data, error, reload, set } = useApi<ActivationDetail>(`/api/activation/${encodeURIComponent(id)}`);
  const live = useBoard((s) => (s.principalLive?.id === id ? s.principalLive : null));
  const card = useBoard((s) => s.now?.planes?.principal);
  usePageStream(id ? `activation=${encodeURIComponent(id)}` : null, (e) => {
    if (e.event === "activation" && e.activation.row.id === id) set(e.activation);
  });
  if (error) return <ErrorNote error={error} onRetry={reload} />;
  if (!data) return <Skeleton lines={10} className="p-10" />;
  const r = data.row;
  const took = r.finished && data.started ? new Date(r.finished).getTime() - new Date(data.started).getTime() : null;
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto max-w-[880px] px-6 pb-20 pt-8 md:px-10">
        <Link to="/traces" className="inline-flex items-center gap-1 text-xs font-medium text-ink-3 hover:text-ink">
          <ArrowLeft className="h-3.5 w-3.5" />
          Traces
        </Link>
        <div className="mt-4 flex flex-wrap items-center gap-2 text-xs text-ink-3">
          <span className="inline-flex items-center gap-1.5 font-medium text-principal">
            <span className="dot bg-principal" />
            Principal
          </span>
          <span className="tag">{priorityCode(r.priority)}</span>
          <span>{KIND[r.kind] ?? r.kind}</span>
          <StatusTag status={r.state} />
          <span className="font-mono">{r.id}</span>
        </div>
        <h1 className="display mt-3 text-[30px] md:text-[34px]">{r.topic}</h1>
        <div className="num mt-3 flex flex-wrap gap-x-5 gap-y-1 text-xs text-ink-3">
          <span>{stamp(r.created)}</span>
          {took != null && <span>{duration(took)}</span>}
          <span>{tokens(r.tokens)} tokens</span>
          <span>{cost(r.cost)}</span>
          {r.stimulatedChat && <span className="text-chat">Told the user</span>}
        </div>

        {live && card && (
          <div className="mt-6">
            <PrincipalFlight live={live} active={card.active} suspended={[]} queued={[]} />
          </div>
        )}

        {(r.summary || r.disposition) && (
          <section className="mt-8 rounded-[14px] bg-sunken px-5 py-4">
            <p className="label mb-1">Disposition</p>
            {r.summary && <p className="font-serif text-[17px] leading-[1.55] text-ink">{r.summary}</p>}
            {r.disposition && <p className="mt-1.5 font-mono text-xs text-ink-3">{r.disposition}</p>}
            {(r.tasks.length > 0 || r.goals.length > 0) && (
              <div className="mt-3 flex flex-wrap gap-1.5">
                {r.tasks.map((t) => (
                  <Link key={t} to={`/task/${encodeURIComponent(t)}`} className="chip">
                    <span className="dot bg-worker" />
                    {t}
                    <ArrowUpRight className="h-3 w-3" />
                  </Link>
                ))}
                {r.goals.map((g) => (
                  <Link key={g} to={`/work?tab=goals&goal=${encodeURIComponent(g)}`} className="chip">
                    goal {g}
                  </Link>
                ))}
              </div>
            )}
          </section>
        )}

        <section className="mt-10">
          <h2 className="mb-3 text-[13px] font-semibold">Trigger</h2>
          <CodeBlock text={data.trigger} maxHeight={260} />
        </section>

        {data.briefing && (
          <section className="mt-10">
            <div className="mb-3 flex items-baseline justify-between">
              <h2 className="text-[13px] font-semibold">Briefing Pack</h2>
              <span className="num text-xs text-ink-3">{data.briefing.items.length} items</span>
            </div>
            <BriefingPack items={data.briefing.items} tookMs={data.briefing.tookMs} />
          </section>
        )}

        <section className="mt-10">
          <div className="mb-4 flex items-baseline justify-between">
            <h2 className="display text-[22px]">Steps</h2>
            <span className="num text-xs text-ink-3">{data.steps.length}</span>
          </div>
          <ActivationSteps steps={data.steps} />
        </section>
      </div>
    </div>
  );
}
