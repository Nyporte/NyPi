// The Global Duty Review (decision D145) as its pass log tells it: today's reviews against the
// day's safety limit, and each review with why it ran, what came of it, and the trace it is in.
// The file, the tab's id, and the address keep the log's older name (`dmn`).
import { ArrowUpRight, Moon } from "lucide-react";
import { Link } from "react-router-dom";
import type { BrainSummary, DmnView } from "@/api/types";
import { cost, stamp, tokens } from "@/lib/format";
import { outcomeLabel, outcomeTag, whyLabel } from "@/lib/review";
import { useApi } from "@/lib/useApi";
import { Empty, ErrorNote, Meter, Skeleton } from "@/components/ui";

export function Dmn({ summary }: { summary: BrainSummary | null }) {
  const { data, error, reload } = useApi<DmnView>("/api/brain/dmn", 60_000);
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />;
  const budget = data.budgetPerDay ?? summary?.dmnBudget ?? null;
  return (
    <div className="max-w-[860px] space-y-8">
      {error && <ErrorNote stale error={error} onRetry={reload} />}
      <section className="rounded-lg border bg-raised p-5 shadow-soft">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div>
            <p className="label">今日履职复盘</p>
            <p className="figure mt-1">
              {data.usedToday}
              <span className="text-2xl text-ink-3"> / {budget ?? "∞"}</span>
            </p>
          </div>
          <div className="text-right text-sm">
            <p className={data.enabled ? "font-medium text-ok" : "font-medium text-ink-3"}>{data.enabled ? "已开启" : "已关闭"}</p>
            <p className="num text-xs text-ink-3">今日 {cost(data.costToday)}</p>
          </div>
        </div>
        {budget != null && <Meter className="mt-5" value={budget ? data.usedToday / budget : 0} warnAt={0.999} />}
        <p className="mt-3 text-xs text-ink-3">
          任务停下后和长时间运行期间，Lucia 会自查一遍职责：在跑的任务、许下的承诺、目标、收件箱与知识库。上限是内置的安全阈值；开关在
          <Link to="/settings" className="link mx-0.5">
            设置
          </Link>
          中。
        </p>
      </section>
      {data.passes.length === 0 ? (
        <Empty icon={<Moon />} title="还没有复盘记录">
          {data.enabled ? "任务停下一段时间后会进行第一次。" : "履职复盘已在设置中关闭。"}
        </Empty>
      ) : (
        <ol className="relative space-y-3">
          {data.passes.map((p, i) => (
            <li key={i} className="rounded-lg border bg-raised px-5 py-4 shadow-soft">
              <div className="flex flex-wrap items-center gap-2 text-2xs text-ink-3">
                <span className="num">{stamp(p.at)}</span>
                <span className={outcomeTag(p.outcome)}>{outcomeLabel(p.outcome)}</span>
                <span className="flex-1" />
                <span className="num">
                  {tokens(p.tokens)} tokens · {cost(p.cost)}
                </span>
              </div>
              <p className="mt-1.5 text-sm text-ink">{whyLabel(p.why)}</p>
              {p.note && <p className="mt-1 text-sm text-ink-2">{p.note}</p>}
              <div className="mt-2 flex gap-3 text-xs">
                {p.task && (
                  <Link to={`/task/${encodeURIComponent(p.task)}`} className="inline-flex items-center gap-0.5 font-medium text-ink-3 hover:text-ink">
                    {p.task}
                    <ArrowUpRight className="h-3 w-3" />
                  </Link>
                )}
                {p.traceId && (
                  <Link to={`/trace/${encodeURIComponent(p.traceId)}`} className="inline-flex items-center gap-0.5 font-medium text-ink-3 hover:text-ink">
                    Trace
                    <ArrowUpRight className="h-3 w-3" />
                  </Link>
                )}
              </div>
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}
