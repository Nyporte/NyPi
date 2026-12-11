// The trace under a reply (spec §4.3): shut, one quiet line (the planes it went through, how long,
// whether it still runs or went wrong) that sits with the reply's prose rather than boxed beside it;
// open, a card with what it cost, its Cache Hit, and the Waterfall, over its steps. A step opens in
// the Inspector. Cost and cache are only in the open card: a reply is read, not billed.
import clsx from "clsx";
import { ArrowUpRight, ChevronDown, CircleAlert, RotateCw, TriangleAlert } from "lucide-react";
import { useState } from "react";
import { Link } from "react-router-dom";
import type { TraceDetail, TraceSummary } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { cost, duration, pct } from "@/lib/format";
import { useBoard } from "@/store";
import { Reveal } from "@/components/detail/parts";
import { PLANE, spanWords } from "@/lib/words";
import { PlaneDot, Skeleton, Spinner } from "@/components/ui";

function Steps({ id, running }: { id: string; running: boolean }) {
  const { data, error } = useApi<TraceDetail>(`/api/trace/${encodeURIComponent(id)}`, running ? 3000 : undefined);
  const inspect = useBoard((s) => s.inspect);
  if (error) return <p className="px-3 py-2 text-xs text-ink-3">无法读取 Trace。</p>;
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
            <span className={clsx("truncate", s.depth === 0 ? "font-medium text-ink" : "text-ink-2")}>{spanWords(s.label)}</span>
            {s.isError && <CircleAlert className="h-3 w-3 shrink-0 text-err" />}
            {s.status === "running" && <Spinner className="h-3 w-3 shrink-0 text-accent" />}
            <span className="flex-1" />
            <span className="num shrink-0 text-2xs text-ink-3">{duration(s.durationMs)}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

export function InlineTrace({ summary }: { summary: TraceSummary }) {
  const [open, setOpen] = useState(false);
  const low = summary.cacheHitPct != null && summary.cacheHitPct < 50;
  const chain = summary.planes.map((p) => PLANE[p]).join(" → ");
  return (
    // Bled out by its own padding, so shut its words line up with the reply's; open, the card
    // grows around them without moving them.
    <div
      className={clsx(
        "-mx-2.5 mt-2 overflow-hidden rounded-md border transition-[background-color,border-color,box-shadow] duration-200",
        open ? "bg-raised shadow-soft" : "border-transparent bg-transparent",
      )}
    >
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        title={open ? "收起回答过程" : "展开回答过程"}
        className={clsx(
          "group/trace flex w-full min-w-0 items-center gap-2 px-2.5 py-1.5 text-left text-xs transition-colors",
          open ? "row-hover text-ink-2" : "text-ink-3 hover:text-ink-2",
        )}
      >
        <span className="flex shrink-0 items-center -space-x-[2px]" aria-hidden>
          {summary.planes.map((p) => (
            <PlaneDot key={p} plane={p} className="h-[6px] w-[6px] ring-2 ring-surface" />
          ))}
        </span>
        <span className="truncate" title={chain}>{chain}</span>
        <span className="num shrink-0">{duration(summary.durationMs)}</span>
        {summary.status === "running" && <Spinner className="h-3 w-3 shrink-0 text-accent" />}
        {summary.hasError && <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" aria-label="错误" />}
        {summary.hasRetry && <RotateCw className="h-3 w-3 shrink-0 text-warn" aria-label="重试" />}
        {summary.uncheckedChange && <TriangleAlert className="h-3.5 w-3.5 shrink-0 text-warn" aria-label="未校验的改动" />}
        <ChevronDown
          className={clsx(
            "h-3.5 w-3.5 shrink-0 transition-[transform,opacity] duration-200",
            open ? "rotate-180 opacity-100" : "opacity-60 group-hover/trace:opacity-100",
          )}
        />
        <span className="flex-1" />
      </button>
      <Reveal open={open}>
        <div className="border-t">
          <div className="num flex items-center gap-3 px-3 py-1.5 text-2xs text-ink-3">
            <span>
              花费 <span className="text-ink-2">{cost(summary.totalCost)}</span>
            </span>
            <span title="Cache Hit">
              缓存 <span className={low ? "text-warn" : "text-ink-2"}>{pct(summary.cacheHitPct)}</span>
            </span>
            <span className="flex-1" />
            <Link
              to={`/trace/${encodeURIComponent(summary.id)}`}
              className="-mr-1 inline-flex items-center gap-0.5 rounded-sm px-1 py-0.5 font-medium transition-colors hover:text-ink"
            >
              Waterfall
              <ArrowUpRight className="h-3 w-3" />
            </Link>
          </div>
          <div className="border-t">
            <Steps id={summary.id} running={summary.status === "running"} />
          </div>
        </div>
      </Reveal>
    </div>
  );
}
