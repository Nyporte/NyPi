// Reliability: retries and how many recovered, compactions, the Principal's nudges, reviews and
// how often they sent work back, unchecked changes, events dropped because the board fell behind,
// the approval reviewer's decisions, and coding agents' calls through the fabric.
import clsx from "clsx";
import type { Telemetry } from "@/api/types";
import { pct } from "@/lib/format";
import { Meter } from "@/components/ui";

function Card({ title, value, sub, tone, meter }: { title: string; value: string; sub: string; tone?: string; meter?: { value: number; tone: string } }) {
  return (
    <article className="rounded-[16px] border bg-raised p-5 shadow-soft">
      <p className="text-xs text-ink-3">{title}</p>
      <p className={clsx("display num mt-1.5 text-[34px] leading-none", tone ?? "text-ink")}>{value}</p>
      {meter && <Meter className="mt-4" value={meter.value} tone={meter.tone} />}
      <p className="mt-3 text-xs text-ink-2">{sub}</p>
    </article>
  );
}

export function Reliability({ t }: { t: Telemetry }) {
  const r = t.reliability;
  const rejection = r.reviews ? (r.reviewRejections * 100) / r.reviews : null;
  const reviewed = r.guardianReviews ?? 0;
  const autoApproved = r.guardianAutoApproved ?? 0;
  const escalated = r.guardianEscalated ?? 0;
  const fabricCalls = r.fabricCalls ?? 0;
  const fabricErrors = r.fabricErrors ?? 0;
  const autoShare = reviewed ? (autoApproved * 100) / reviewed : null;
  return (
    <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
      <Card
        title="Retry recovery"
        value={pct(r.recoveryPct)}
        sub={`${r.retriesRecovered} of ${r.retries} retries recovered`}
        meter={r.recoveryPct != null ? { value: r.recoveryPct / 100, tone: r.recoveryPct < 50 ? "bg-warn" : "bg-ok" } : undefined}
      />
      <Card title="Review rejections" value={pct(rejection)} sub={`${r.reviewRejections} of ${r.reviews} reviews sent the task back`} meter={rejection != null ? { value: rejection / 100, tone: "bg-principal" } : undefined} />
      <Card title="Unchecked changes" value={String(r.uncheckedChanges)} tone={r.uncheckedChanges ? "text-warn" : undefined} sub="Tasks that changed a file and reported Done with nothing checking it" />
      <Card title="Compactions" value={String(r.compactions)} sub="Times a run's Context was compacted to keep going" />
      <Card title="Principal nudges" value={String(r.principalNudges)} sub="Activations the harness asked to dispose of what started them" />
      <Card title="Dropped events" value={String(r.dropped)} tone={r.dropped ? "text-warn" : undefined} sub="Events connected processes could not send because the board fell behind, now" />
      <Card
        title="Approval reviewer"
        value={String(reviewed)}
        sub={`${autoApproved} let run · ${escalated} sent to you`}
        meter={autoShare != null ? { value: autoShare / 100, tone: "bg-accent" } : undefined}
      />
      <Card
        title="Fabric calls"
        value={String(fabricCalls)}
        tone={fabricErrors ? "text-warn" : undefined}
        sub={`${fabricCalls} calls · ${fabricErrors} errors, from coding agents to your devices`}
      />
    </div>
  );
}
