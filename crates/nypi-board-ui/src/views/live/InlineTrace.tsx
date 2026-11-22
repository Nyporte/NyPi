// The trace card under a reply (spec §4.3): one quiet line (the planes it went through, how long,
// what it cost, its Cache Hit, anything wrong) that opens to its steps; a step opens in the Inspector.
import clsx from "clsx";
import { ArrowUpRight, ChevronDown, CircleAlert, RotateCw, TriangleAlert } from "lucide-react";
import { useState } from "react";
import { Link } from "react-router-dom";
import type { TraceDetail, TraceSummary } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { cost, durationShort, pct } from "@/lib/format";
import { useBoard } from "@/store";
import { Reveal } from "@/components/detail/parts";
import { PLANE_NAME, PlaneDot, Skeleton, Spinner } from "@/components/ui";

function Steps({ id, running }: { id: string; running: boolean }) {
  const { data, error } = useApi<TraceDetail>(`/api/trace/${encodeURIComponent(id)}`, running ? 3000 : undefined);
  const inspect = useBoard((s) => s.inspect);
  if (error) return <p className="px-3 py-2 text-xs text-ink-3">The trace could not be read.</p>;
  if (!data) return <Skeleton lines={3} className="px-3 py-3" />;
  return (
    <ul className="py-1.5">
      {data.spans.map((s) => (
        <li key={s.id}>
          <button
            type="button"
            className="row-hover flex w-full items-center gap-2 py-1 pr-3 text-left text-xs"
            style={{ paddingLeft: 12 + s.depth * 14 }}
            onClick={() => inspect({ kind: "span", traceId: id, span: s })}
          >
            <PlaneDot plane={s.plane} className="h-[6px] w-[6px]" />
            <span className={clsx("truncate", s.depth === 0 ? "font-medium text-ink" : "text-ink-2")}>{s.label}</span>
            {s.isError && <CircleAlert className="h-3 w-3 shrink-0 text-err" />}
            {s.status === "running" && <Spinner className="h-3 w-3 shrink-0 text-accent" />}
            <span className="flex-1" />
            <span className="num shrink-0 text-2xs text-ink-3">{durationShort(s.durationMs)}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

export function InlineTrace({ summary }: { summary: TraceSummary }) {
  const [open, setOpen] = useState(false);
  const low = summary.cacheHitPct != null && summary.cacheHitPct < 50;
  return (
    <div className={clsx("mt-3 overflow-hidden rounded-[12px] border transition-shadow", open ? "bg-raised shadow-soft" : "bg-transparent")}>
      <div className="flex items-center">
        <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="row-hover flex min-w-0 flex-1 items-center gap-2.5 px-3 py-[7px] text-left text-xs">
          <span className="flex items-center -space-x-[2px]" title={summary.planes.map((p) => PLANE_NAME[p] ?? p).join(" → ")}>
            {summary.planes.map((p) => (
              <PlaneDot key={p} plane={p} className="ring-2 ring-surface" />
            ))}
          </span>
          <span className="truncate text-ink-2">{summary.planes.map((p) => PLANE_NAME[p] ?? p).join(" → ")}</span>
          <span className="num flex shrink-0 items-center gap-2 text-ink-3">
            <span>{durationShort(summary.durationMs)}</span>
            <span>{cost(summary.totalCost)}</span>
            <span className={low ? "text-warn" : undefined}>{pct(summary.cacheHitPct)} cache</span>
          </span>
          {summary.status === "running" && <Spinner className="h-3 w-3 shrink-0 text-accent" />}
          {summary.hasError && <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" aria-label="Error" />}
          {summary.hasRetry && <RotateCw className="h-3 w-3 shrink-0 text-warn" aria-label="Retry" />}
          {summary.uncheckedChange && <TriangleAlert className="h-3.5 w-3.5 shrink-0 text-warn" aria-label="Unchecked change" />}
          <span className="flex-1" />
          <ChevronDown className={clsx("h-3.5 w-3.5 shrink-0 text-ink-3 transition-transform duration-200", open && "rotate-180")} />
        </button>
        <Link to={`/trace/${encodeURIComponent(summary.id)}`} className="flex shrink-0 items-center gap-0.5 border-l px-3 py-[7px] text-xs font-medium text-ink-3 transition-colors hover:text-ink">
          Waterfall
          <ArrowUpRight className="h-3 w-3" />
        </Link>
      </div>
      <Reveal open={open}>
        <div className="border-t">
          <Steps id={summary.id} running={summary.status === "running"} />
        </div>
      </Reveal>
    </div>
  );
}
