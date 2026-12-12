// An activation (`/activation/:id`): what woke the Principal, the Briefing Pack put before it, its
// steps with their usage, and how it disposed of what started it. While it runs, it streams. Its
// trace is a link away (the board finds a trace by any activation in it).
import { focusLabel } from "@/lib/places";
import { shareList } from "@/lib/share";
import { ArrowLeft, ArrowUpRight, Waypoints } from "lucide-react";
import { Link, useParams } from "react-router-dom";
import { usePageStream } from "@/api/live";
import type { ActivationDetail } from "@/api/types";
import { cost, duration, plural, stamp, tokens } from "@/lib/format";
import { useBackLink } from "@/lib/routes";
import { useApi } from "@/lib/useApi";
import { ACTIVATION_KIND, PRIORITY, topicWords } from "@/lib/words";
import { useBoard } from "@/store";
import { ActivationSteps } from "@/components/detail/ActivationSteps";
import { BriefingPack } from "@/components/detail/Briefing";
import { PrincipalCard } from "@/components/run/PrincipalCard";
import { CodeBlock, ErrorNote, SectionTitle, Skeleton, StatusTag } from "@/components/ui";

export function ActivationView() {
  const { id = "" } = useParams();
  return <ActivationPage key={id} id={id} />;
}

function ActivationPage({ id }: { id: string }) {
  const { data, error, reload, set } = useApi<ActivationDetail>(`/api/activation/${encodeURIComponent(id)}`);
  const back = useBackLink("/traces", "Trace");
  usePageStream(id ? `activation=${encodeURIComponent(id)}` : null, (e) => {
    // Its steps that did not change stay the same objects: only new ones are drawn again.
    if (e.event === "activation" && e.activation.row.id === id)
      set((was) => (was ? { ...e.activation, steps: shareList(was.steps, e.activation.steps) } : e.activation));
  });
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={10} className="p-10" />;
  const r = data.row;
  const took = r.finished && data.started ? new Date(r.finished).getTime() - new Date(data.started).getTime() : null;
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto max-w-[880px] px-6 pb-20 pt-8 md:px-10">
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
          <span className="inline-flex items-center gap-1.5 font-medium text-principal">
            <span className="dot bg-principal" />
            Principal
          </span>
          <span className="tag">{PRIORITY[r.priority]}</span>
          <span>{ACTIVATION_KIND[r.kind]}</span>
          <StatusTag status={r.state} />
          <span className="font-mono">{r.id}</span>
        </div>
        <h1 className="h-page mt-3">{topicWords(r.topic)}</h1>
        <div className="num mt-3 flex flex-wrap gap-x-5 gap-y-1 text-xs text-ink-3">
          <span>{stamp(r.created)}</span>
          {data.focus && <span>{focusLabel(data.focus)}</span>}
          {took != null && <span>{duration(took)}</span>}
          <span>{tokens(r.tokens)} tokens</span>
          <span>{cost(r.cost)}</span>
          {r.stimulatedChat && <span className="text-chat">已告知用户</span>}
          <Link to={`/trace/${encodeURIComponent(r.id)}`} className="inline-flex items-center gap-0.5 hover:text-ink">
            <Waypoints className="h-3 w-3" />
            查看 Trace
          </Link>
        </div>

        <PrincipalNow id={id} />

        {(r.summary || r.disposition) && (
          <section className="mt-8 rounded-lg bg-sunken px-5 py-4">
            <p className="label mb-1">处置</p>
            {r.summary && <p className="text-md leading-[1.65] text-ink">{r.summary}</p>}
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
                    目标 {g}
                  </Link>
                ))}
              </div>
            )}
          </section>
        )}

        <section className="mt-10">
          <SectionTitle>触发</SectionTitle>
          <CodeBlock text={data.trigger} maxHeight={260} />
        </section>

        {data.briefing && (
          <section className="mt-10">
            <SectionTitle aside={<span className="num">{plural(data.briefing.items.length, "项")}</span>}>Briefing Pack</SectionTitle>
            <BriefingPack items={data.briefing.items} tookMs={data.briefing.tookMs} />
          </section>
        )}

        <section className="mt-10">
          <SectionTitle aside={<span className="num">{plural(data.steps.length, "步")}</span>}>步骤</SectionTitle>
          <ActivationSteps steps={data.steps} />
        </section>
      </div>
    </div>
  );
}

/** The Principal as it works on this activation: the only part of the page that follows the live
 * stream, so the steps around it are not drawn again at each word it writes. */
function PrincipalNow({ id }: { id: string }) {
  // A flight names its activation apart from its own id, as the Principal's card reads it.
  const live = useBoard((s) => ((s.principalLive?.activationId ?? s.principalLive?.id) === id ? s.principalLive : null));
  const card = useBoard((s) => s.now?.planes?.principal);
  if (!live || !card) return null;
  return (
    <div className="mt-6">
      <PrincipalCard principal={{ ...card, suspended: [], queued: [] }} live={live} />
    </div>
  );
}
