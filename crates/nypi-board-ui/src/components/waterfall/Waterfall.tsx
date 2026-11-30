// A trace as a waterfall (spec §4.3): a ruler, one row per span (indented under its parent), and a
// bar on a shared time axis coloured by plane; parallel workers run side by side, a retry's back-off
// is hatched, a step too short to draw is a mark. Pointing at a bar, or moving to its row with the
// keys (Up and Down move between rows, Left and Right fold), shows its exact numbers; a span with
// steps under it folds them away by its chevron. The chosen span is scrolled to once, on opening.
import clsx from "clsx";
import { ChevronRight, CircleAlert } from "lucide-react";
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { TraceSpan } from "@/api/types";
import { cacheHit, clock, cost, duration, pct, tokens } from "@/lib/format";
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
  // The tooltip follows the mouse in a store of its own: a move draws the tooltip again, not
  // every row of the waterfall.
  const tips = useMemo(tipStore, []);
  const setTip = tips.set;
  const [folded, setFolded] = useState<ReadonlySet<string>>(() => new Set());
  const rows = useMemo(() => visibleSpans(spans, folded), [spans, folded]);
  const rowEls = useRef(new Map<string, HTMLDivElement>());
  // The span a link opened on comes into view once; choosing another later does not scroll.
  const scrolledTo = useRef(false);
  useEffect(() => {
    if (scrolledTo.current || !selected) return;
    const el = rowEls.current.get(selected);
    if (!el) return;
    scrolledTo.current = true;
    el.scrollIntoView({ block: "nearest" });
  }, [selected, rows]);
  // One row takes Tab (the chosen one, else the first); the arrows move between rows.
  const tabStop = rows.some((r) => r.span.id === selected) ? selected : rows[0]?.span.id;
  const move = (from: number, to: number) => {
    const next = rows[Math.max(0, Math.min(rows.length - 1, to))];
    if (next && to !== from) rowEls.current.get(next.span.id)?.focus();
  };
  const tipAt = (row: HTMLElement, span: TraceSpan) => {
    const bar = row.querySelector<HTMLElement>("[data-bar]")?.getBoundingClientRect() ?? row.getBoundingClientRect();
    setTip({ span, x: Math.min(bar.right, row.getBoundingClientRect().right - 40), y: bar.bottom });
  };
  const fold = (id: string) =>
    setFolded((f) => {
      const next = new Set(f);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  return (
    <div className="relative text-xs" onMouseLeave={() => setTip(null)}>
      <div className="sticky top-0 z-[2] grid border-b bg-raised" style={{ gridTemplateColumns: `${labelWidth}px 1fr` }}>
        <div className="px-4 py-2 text-2xs font-medium text-ink-3">Span</div>
        <div className="relative mr-5 h-8">
          {marks.map((t) => (
            <span key={t} className="num absolute top-2 -translate-x-1/2 text-2xs text-ink-3 first:translate-x-0" style={{ left: `${(t / axis) * 100}%` }}>
              {t === 0 ? "0" : duration(t)}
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
        {rows.map(({ span: s, under }, index) => {
          const bar = barFor(s.startMs, s.durationMs, axis);
          const on = selected === s.id;
          const shut = folded.has(s.id);
          const tone = s.isError || s.status === "error" ? "bg-err" : PLANE_COLOR[s.plane] ?? "bg-ink-3";
          return (
            <div
              key={s.id}
              ref={(el) => {
                if (el) rowEls.current.set(s.id, el);
                else rowEls.current.delete(s.id);
              }}
              role="button"
              tabIndex={s.id === tabStop ? 0 : -1}
              onClick={() => onSelect(s)}
              onFocus={(e) => e.target === e.currentTarget && tipAt(e.currentTarget, s)}
              onBlur={() => setTip(null)}
              onKeyDown={(e) => {
                if (e.target !== e.currentTarget) return;
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(s);
                } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                  e.preventDefault();
                  move(index, index + (e.key === "ArrowDown" ? 1 : -1));
                } else if (e.key === "Home" || e.key === "End") {
                  e.preventDefault();
                  move(index, e.key === "Home" ? 0 : rows.length - 1);
                } else if (e.key === "Escape") {
                  setTip(null);
                } else if (under > 0 && ((e.key === "ArrowLeft" && !shut) || (e.key === "ArrowRight" && shut))) {
                  e.preventDefault();
                  fold(s.id);
                }
              }}
              className={clsx(
                "cv-row group relative grid h-[30px] w-full cursor-pointer text-left outline-none transition-colors focus-visible:bg-accent/[0.05]",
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
                    className="-my-1 grid h-5 w-5 shrink-0 place-items-center rounded-sm text-ink-3 hover:bg-ink/[0.07] hover:text-ink"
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
                    data-bar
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
                <DurationLabel left={bar.left} width={bar.width} ms={s.durationMs} />
              </span>
            </div>
          );
        })}
      </div>
      <FollowingTip store={tips} />
    </div>
  );
}

/** A bar's length in words: after the bar when there is room, before it when not, and when the bar
 * fills the row (a root span), inside its end on the row's own surface, never over the names. */
function DurationLabel({ left, width, ms }: { left: number; width: number; ms: number }) {
  const end = left + width;
  const place = end <= 82 ? "after" : left >= 18 ? "before" : "inside";
  return (
    <span
      className={clsx(
        "num pointer-events-none absolute top-1/2 -translate-y-1/2 whitespace-nowrap text-2xs",
        place === "after" && "pl-1.5 text-ink-3",
        place === "before" && "pr-1.5 text-ink-3",
        place === "inside" && "mr-1 rounded-xs bg-raised/90 px-1 text-ink-2",
      )}
      style={place === "after" ? { left: `${end}%` } : place === "before" ? { right: `${100 - left}%` } : { right: `${100 - end}%` }}
    >
      {duration(ms)}
    </span>
  );
}

/** Where the tooltip is, kept outside React's state so only the tooltip subscribes to it. */
function tipStore() {
  let tip: Tip | null = null;
  const listeners = new Set<() => void>();
  return {
    get: () => tip,
    set: (next: Tip | null) => {
      if (next === tip || (next && tip && next.span === tip.span && next.x === tip.x && next.y === tip.y)) return;
      tip = next;
      listeners.forEach((listener) => listener());
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

function FollowingTip({ store }: { store: ReturnType<typeof tipStore> }) {
  const tip = useSyncExternalStore(store.subscribe, store.get);
  return tip ? <Tooltip tip={tip} /> : null;
}

function Tooltip({ tip }: { tip: Tip }) {
  const s = tip.span;
  const hit = cacheHit(s.inputTokens, s.cacheReadTokens, s.cacheWriteTokens);
  const left = Math.max(8, Math.min(tip.x + 14, window.innerWidth - 260));
  const top = Math.max(8, Math.min(tip.y + 14, window.innerHeight - 180));
  return (
    <div role="tooltip" className="pointer-events-none fixed z-50 w-[240px] rounded-md border bg-raised p-3 shadow-float" style={{ left, top }}>
      <p className="truncate text-xs font-medium text-ink">{s.label}</p>
      <dl className="num mt-2 grid grid-cols-2 gap-x-3 gap-y-1 text-2xs">
        <dt className="text-ink-3">Starts</dt>
        <dd className="text-right text-ink">
          +{duration(s.startMs)} · {clock(s.at)}
        </dd>
        <dt className="text-ink-3">Takes</dt>
        <dd className="text-right text-ink">{duration(s.durationMs)}</dd>
        {s.inputTokens + s.outputTokens + s.cacheReadTokens > 0 && (
          <>
            <dt className="text-ink-3">Uncached input</dt>
            <dd className="text-right text-ink">{tokens(s.inputTokens)}</dd>
            <dt className="text-ink-3">Output</dt>
            <dd className="text-right text-ink">{tokens(s.outputTokens)}</dd>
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
