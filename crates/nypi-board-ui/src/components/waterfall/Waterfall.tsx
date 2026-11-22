// A trace as a waterfall (spec §4.3): a ruler, one row per span (indented under its parent), and a
// bar on a shared time axis coloured by plane; parallel workers run side by side, a retry's back-off
// is hatched, a step too short to draw is a mark. Pointing at a bar shows its exact numbers; a span
// with steps under it folds them away by its chevron.
import clsx from "clsx";
import { ChevronRight, CircleAlert } from "lucide-react";
import { useMemo, useState } from "react";
import type { TraceSpan } from "@/api/types";
import { cacheHit, clock, cost, durationShort, pct, tokens } from "@/lib/format";
import { axisSpan, barFor, ticks, visibleSpans } from "@/lib/waterfall";
import { PLANE_COLOR, PlaneDot } from "../ui";

interface Tip {
  span: TraceSpan;
  x: number;
  y: number;
}

export function Waterfall({ spans, totalMs, selected, onSelect, labelWidth = 300 }: { spans: TraceSpan[]; totalMs: number; selected: string | null; onSelect: (span: TraceSpan) => void; labelWidth?: number }) {
  const axis = useMemo(() => axisSpan(spans, totalMs), [spans, totalMs]);
  const marks = useMemo(() => ticks(axis, 5), [axis]);
  const [tip, setTip] = useState<Tip | null>(null);
  const [folded, setFolded] = useState<ReadonlySet<string>>(() => new Set());
  const rows = useMemo(() => visibleSpans(spans, folded), [spans, folded]);
  const fold = (id: string) =>
    setFolded((f) => {
      const next = new Set(f);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  return (
    <div className="relative text-xs" onMouseLeave={() => setTip(null)}>
      <div className="sticky top-0 z-[2] grid border-b bg-raised/95 backdrop-blur" style={{ gridTemplateColumns: `${labelWidth}px 1fr` }}>
        <div className="px-4 py-2 text-2xs font-medium text-ink-3">Span</div>
        <div className="relative mr-5 h-8">
          {marks.map((t) => (
            <span key={t} className="num absolute top-2 -translate-x-1/2 text-2xs text-ink-3 first:translate-x-0" style={{ left: `${(t / axis) * 100}%` }}>
              {t === 0 ? "0" : durationShort(t)}
            </span>
          ))}
        </div>
      </div>
      <div className="relative">
        {/* The ruler's lines, behind every row. */}
        <div className="pointer-events-none absolute inset-y-0 right-5" style={{ left: labelWidth }}>
          {marks.map((t) => (
            <span key={t} className="absolute inset-y-0 w-px bg-ink/[0.05]" style={{ left: `${(t / axis) * 100}%` }} />
          ))}
        </div>
        {rows.map(({ span: s, under }) => {
          const bar = barFor(s.startMs, s.durationMs, axis);
          const on = selected === s.id;
          const shut = folded.has(s.id);
          const tone = s.isError || s.status === "error" ? "bg-err" : PLANE_COLOR[s.plane] ?? "bg-ink-3";
          return (
            <div
              key={s.id}
              role="button"
              tabIndex={0}
              onClick={() => onSelect(s)}
              onKeyDown={(e) => {
                if (e.target !== e.currentTarget) return;
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(s);
                } else if (under > 0 && ((e.key === "ArrowLeft" && !shut) || (e.key === "ArrowRight" && shut))) {
                  e.preventDefault();
                  fold(s.id);
                }
              }}
              className={clsx(
                "group relative grid h-[30px] w-full cursor-pointer text-left outline-none transition-colors focus-visible:bg-accent/[0.05]",
                on ? "bg-accent/[0.07]" : "hover:bg-ink/[0.025]",
              )}
              style={{ gridTemplateColumns: `${labelWidth}px 1fr` }}
              aria-pressed={on}
              aria-expanded={under > 0 ? !shut : undefined}
            >
              {on && <span className="absolute inset-y-0 left-0 w-[2px] bg-accent" />}
              <span className="flex min-w-0 items-center gap-1.5 pr-3" style={{ paddingLeft: 8 + s.depth * 14 }}>
                {under > 0 ? (
                  <button
                    type="button"
                    tabIndex={-1}
                    aria-label={shut ? `Show the ${under} steps under this one` : `Fold the ${under} steps under this one`}
                    onClick={(e) => {
                      e.stopPropagation();
                      fold(s.id);
                    }}
                    className="-my-1 grid h-5 w-5 shrink-0 place-items-center rounded-[5px] text-ink-3 hover:bg-ink/[0.07] hover:text-ink"
                  >
                    <ChevronRight className={clsx("h-3.5 w-3.5 transition-transform duration-200", !shut && "rotate-90")} />
                  </button>
                ) : (
                  <span className="w-5 shrink-0" />
                )}
                <PlaneDot plane={s.plane} className="h-[6px] w-[6px]" />
                <span className={clsx("truncate", s.depth === 0 ? "font-medium text-ink" : "text-ink-2", on && "text-ink")}>{s.label}</span>
                {shut && <span className="num shrink-0 text-2xs text-ink-3">+{under}</span>}
                {s.isError && <CircleAlert className="h-3 w-3 shrink-0 text-err" />}
              </span>
              <span
                className="relative mr-5 h-full"
                onMouseMove={(e) => setTip({ span: s, x: e.clientX, y: e.clientY })}
                onMouseLeave={() => setTip(null)}
              >
                {bar.instant ? (
                  <span className={clsx("absolute top-1/2 h-[9px] w-[9px] -translate-x-1/2 -translate-y-1/2 rotate-45 rounded-[2px]", tone)} style={{ left: `${bar.left}%` }} />
                ) : (
                  <span
                    className={clsx(
                      "absolute top-1/2 h-[10px] -translate-y-1/2 overflow-hidden rounded-[3px] opacity-85 transition-opacity group-hover:opacity-100",
                      s.kind === "retry" ? "hatched" : tone,
                      on && "opacity-100 ring-2 ring-accent/25",
                    )}
                    style={{ left: `${bar.left}%`, width: `${bar.width}%` }}
                  >
                    {s.status === "running" && <span className="running-stripes absolute inset-0" />}
                  </span>
                )}
                <span
                  className="num pointer-events-none absolute top-1/2 -translate-y-1/2 whitespace-nowrap pl-1.5 text-2xs text-ink-3"
                  style={bar.left + bar.width > 82 ? { right: `${100 - bar.left}%`, paddingRight: 6 } : { left: `${bar.left + bar.width}%` }}
                >
                  {durationShort(s.durationMs)}
                </span>
              </span>
            </div>
          );
        })}
      </div>
      {tip && <Tooltip tip={tip} />}
    </div>
  );
}

function Tooltip({ tip }: { tip: Tip }) {
  const s = tip.span;
  const hit = cacheHit(s.inputTokens, s.cacheReadTokens);
  const left = Math.max(8, Math.min(tip.x + 14, window.innerWidth - 260));
  const top = Math.max(8, Math.min(tip.y + 14, window.innerHeight - 180));
  return (
    <div className="pointer-events-none fixed z-50 w-[240px] rounded-[12px] border bg-raised p-3 shadow-float" style={{ left, top }}>
      <p className="truncate text-xs font-medium text-ink">{s.label}</p>
      <dl className="num mt-2 grid grid-cols-2 gap-x-3 gap-y-1 text-2xs">
        <dt className="text-ink-3">Starts</dt>
        <dd className="text-right text-ink">
          +{durationShort(s.startMs)} · {clock(s.at)}
        </dd>
        <dt className="text-ink-3">Takes</dt>
        <dd className="text-right text-ink">{durationShort(s.durationMs)}</dd>
        {s.inputTokens + s.outputTokens + s.cacheReadTokens > 0 && (
          <>
            <dt className="text-ink-3">Tokens</dt>
            <dd className="text-right text-ink">
              {tokens(s.inputTokens)} in · {tokens(s.outputTokens)} out
            </dd>
            <dt className="text-ink-3">Cache Hit</dt>
            <dd className={clsx("text-right", hit != null && hit < 50 ? "text-warn" : "text-ink")}>{pct(hit)}</dd>
          </>
        )}
        {s.cost > 0 && (
          <>
            <dt className="text-ink-3">Cost</dt>
            <dd className="text-right text-ink">{cost(s.cost)}</dd>
          </>
        )}
      </dl>
    </div>
  );
}
