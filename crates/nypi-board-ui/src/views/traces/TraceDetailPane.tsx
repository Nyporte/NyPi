// One trace: its summary, its waterfall, and the span inspector under it. The chosen span is in
// the address (`?span=`), so a link opens on it; a running trace re-reads itself. On a phone its
// back link returns to the list as it was (filters and all).
import clsx from "clsx";
import { ArrowLeft, ArrowUpRight, CircleAlert, RotateCw, TriangleAlert } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { Link, useLocation, useSearchParams } from "react-router-dom";
import type { TraceDetail } from "@/api/types";
import { cost, duration, pct, stamp, tokens } from "@/lib/format";
import { pageParams, useBackLink, withoutKeys } from "@/lib/routes";
import { useWide, useWidth } from "@/lib/media";
import { useApi } from "@/lib/useApi";
import { SpanDetail } from "@/components/detail/SpanDetail";
import { ErrorNote, PLANE_NAME, PlaneDot, Skeleton, StatusTag } from "@/components/ui";
import { Waterfall } from "@/components/waterfall/Waterfall";

const ORIGIN: Record<string, string> = { user: "由你发起", schedule: "由定时任务发起", webhook: "由 Webhook 发起", dmn: "空闲时发起 (DMN)", direct: "直接启动" };

function Stat({ label, value, tone }: { label: string; value: string; tone?: string }) {
  return (
    <div>
      <dt className="text-2xs text-ink-3">{label}</dt>
      <dd className={clsx("num mt-0.5 text-md font-medium", tone ?? "text-ink")}>{value}</dd>
    </div>
  );
}

export function TraceDetailPane({ id }: { id: string }) {
  const [params, setParams] = useSearchParams();
  const wide = useWide();
  // Labels take two fifths of the pane: a wide screen reads whole commands, not their first word.
  const [box, boxWidth] = useWidth<HTMLDivElement>(640);
  const location = useLocation();
  const back = useBackLink(`/traces${withoutKeys(location.search, ["span"])}`, "Trace");
  const [running, setRunning] = useState(false);
  const { data, error, reload } = useApi<TraceDetail>(`/api/trace/${encodeURIComponent(id)}`, running ? 4000 : undefined);
  useEffect(() => setRunning(data?.summary.status === "running"), [data]);

  const spanId = params.get("span");
  const span = useMemo(() => data?.spans.find((s) => s.id === spanId) ?? data?.spans[0] ?? null, [data, spanId]);

  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={10} className="p-8" />;
  const s = data.summary;
  const lowCache = s.cacheHitPct != null && s.cacheHitPct < 50;
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <header className="px-6 pb-5 pt-6 md:px-8">
        {!wide && (
          <Link to={back.to} onClick={back.onClick} className="mb-3 inline-flex items-center gap-1 text-xs font-medium text-ink-3 hover:text-ink">
            <ArrowLeft className="h-3.5 w-3.5" />
            {back.label}
          </Link>
        )}
        <div className="flex flex-wrap items-center gap-2 text-xs text-ink-3">
          <StatusTag status={s.status} />
          <span>{ORIGIN[s.origin] ?? s.origin}</span>
          <span>·</span>
          <span className="num">{stamp(s.startedAt)}</span>
          {s.rootTurnId && (
            <Link to={`/?turn=${encodeURIComponent(s.rootTurnId)}`} className="inline-flex items-center gap-0.5 font-medium text-ink-2 hover:text-ink">
              在对话中查看
              <ArrowUpRight className="h-3 w-3" />
            </Link>
          )}
        </div>
        <h2 className="h-pane mt-2.5">{s.title}</h2>
        <div className="mt-2.5 flex flex-wrap items-center gap-x-3 gap-y-1.5 text-xs text-ink-2">
          {s.planes.map((p, i) => (
            <span key={p} className="inline-flex items-center gap-1.5">
              {i > 0 && <span className="text-ink-3">→</span>}
              <PlaneDot plane={p} />
              {PLANE_NAME[p] ?? p}
            </span>
          ))}
          {s.hasError && (
            <span className="tag tag-err">
              <CircleAlert className="h-3 w-3" />
              错误
            </span>
          )}
          {s.hasRetry && (
            <span className="tag tag-warn">
              <RotateCw className="h-3 w-3" />
              重试
            </span>
          )}
          {s.uncheckedChange && (
            <span className="tag tag-warn">
              <TriangleAlert className="h-3 w-3" />
              未校验的改动
            </span>
          )}
          {s.rounds > 1 && <span className="tag">{s.rounds} 轮</span>}
        </div>
        {error && (
          <div className="mt-3">
            <ErrorNote stale error={error} onRetry={reload} />
          </div>
        )}
        <dl className="mt-5 grid grid-cols-3 gap-4 sm:grid-cols-6">
          <Stat label="耗时" value={duration(s.durationMs)} tone={s.slow ? "text-warn" : undefined} />
          <Stat label="花费" value={cost(s.totalCost)} />
          <Stat label="Cache Hit" value={pct(s.cacheHitPct)} tone={lowCache ? "text-warn" : undefined} />
          <Stat label="未缓存输入" value={tokens(s.inputTokens)} />
          <Stat label="输出" value={tokens(s.outputTokens)} />
          <Stat label="Span" value={`${s.spanCount}`} />
        </dl>
      </header>
      <div className="px-4 md:px-6">
        <div ref={box} className="max-h-[46vh] overflow-y-auto rounded-lg border bg-raised shadow-soft">
          <Waterfall
            spans={data.spans}
            totalMs={s.durationMs}
            selected={span?.id ?? null}
            labelWidth={Math.round(Math.min(420, Math.max(150, boxWidth * 0.4)))}
            onSelect={(x) => {
              const next = pageParams(params);
              next.set("span", x.id);
              setParams(next, { replace: true });
            }}
          />
        </div>
      </div>
      {span && (
        <div className="px-6 pb-12 pt-6 md:px-8">
          <SpanDetail span={span} />
        </div>
      )}
    </div>
  );
}
