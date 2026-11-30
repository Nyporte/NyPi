// Economics & Cache: the period's spend and Cache Hit, daily cost by plane, Cache Hit by day, and
// the same measures per plane and per model (amber under 50%).
import clsx from "clsx";
import type { Telemetry } from "@/api/types";
import { cacheHit, cost, duration, pct, plural, tokens } from "@/lib/format";
import { CacheLine } from "@/components/charts/CacheLine";
import { CostBars } from "@/components/charts/CostBars";
import { Meter, PLANE_NAME, PlaneDot, SectionTitle } from "@/components/ui";

function Tile({ label, value, sub, tone }: { label: string; value: string; sub?: string; tone?: string }) {
  return (
    <div className="rounded-lg border bg-raised px-5 py-4 shadow-soft">
      <p className="text-xs text-ink-3">{label}</p>
      <p className={clsx("figure mt-1", tone)}>{value}</p>
      {sub && <p className="num mt-2 text-2xs text-ink-3">{sub}</p>}
    </div>
  );
}

export function Economics({ t }: { t: Telemetry }) {
  const sum = t.daily.reduce(
    (a, d) => ({
      cost: a.cost + d.chatCost + d.principalCost + d.workerCost,
      input: a.input + d.inputTokens,
      read: a.read + d.cacheReadTokens,
      write: a.write + d.cacheWriteTokens,
      output: a.output + d.outputTokens,
      errors: a.errors + d.errors,
      turns: a.turns + d.turns,
      done: a.done + d.tasksDone,
      failed: a.failed + d.tasksFailed,
    }),
    { cost: 0, input: 0, read: 0, write: 0, output: 0, errors: 0, turns: 0, done: 0, failed: 0 },
  );
  const hit = cacheHit(sum.input, sum.read, sum.write);
  return (
    <div className="space-y-10">
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <Tile label="Cost" value={cost(sum.cost)} sub={t.days > 1 ? `${cost(sum.cost / t.days)} a day on average` : "so far today"} />
        <Tile label="Cache Hit" value={pct(hit)} tone={hit != null && hit < 50 ? "text-warn" : undefined} sub={`${tokens(sum.read)} read from cache`} />
        <Tile label="Tokens" value={tokens(sum.input + sum.read + sum.write + sum.output)} sub={`${tokens(sum.input)} uncached input · ${tokens(sum.output)} output`} />
        <Tile label="Errors" value={String(sum.errors)} tone={sum.errors ? "text-err" : undefined} sub={`${plural(sum.done, "task")} done · ${sum.failed} failed`} />
      </div>

      <div className="grid gap-6 xl:grid-cols-[1.4fr_1fr]">
        <section className="rounded-lg border bg-raised p-5 shadow-soft">
          <SectionTitle>Cost by plane, per day</SectionTitle>
          <CostBars daily={t.daily} />
        </section>
        <section className="rounded-lg border bg-raised p-5 shadow-soft">
          <SectionTitle aside="dashed: 50%">Cache Hit, per day</SectionTitle>
          <div className="pt-7">
            <CacheLine daily={t.daily} />
          </div>
        </section>
      </div>

      <section>
        <SectionTitle>By plane</SectionTitle>
        <div className="grid gap-3 md:grid-cols-3">
          {t.byPlane.map((p) => {
            const low = p.cacheHitPct != null && p.cacheHitPct < 50;
            return (
              <article key={p.plane} className="rounded-lg border bg-raised p-5 shadow-soft">
                <div className="flex items-center gap-2">
                  <PlaneDot plane={p.plane} />
                  <span className="text-sm font-medium text-ink">{PLANE_NAME[p.plane] ?? p.plane}</span>
                  <span className="flex-1" />
                  <span className="num text-sm font-medium text-ink">{cost(p.cost)}</span>
                </div>
                <div className="mt-4">
                  <div className="mb-1.5 flex justify-between text-2xs">
                    <span className="text-ink-3">Cache Hit</span>
                    <span className={clsx("num", low ? "text-warn" : "text-ink-2")}>{pct(p.cacheHitPct)}</span>
                  </div>
                  <Meter value={(p.cacheHitPct ?? 0) / 100} tone={low ? "bg-warn" : "bg-accent"} />
                </div>
                <dl className="num mt-4 grid grid-cols-3 gap-2 text-2xs">
                  <div>
                    <dt className="text-ink-3">Calls</dt>
                    <dd className="mt-0.5 text-sm text-ink">{p.calls}</dd>
                  </div>
                  <div>
                    <dt className="text-ink-3">Avg latency</dt>
                    <dd className="mt-0.5 text-sm text-ink">{p.avgLatencyMs != null ? duration(p.avgLatencyMs) : "—"}</dd>
                  </div>
                  <div>
                    <dt className="text-ink-3">Errors</dt>
                    <dd className={clsx("mt-0.5 text-sm", p.errors ? "text-err" : "text-ink")}>
                      {p.errors}
                      {p.timeouts > 0 && <span className="text-warn"> · {p.timeouts} t/o</span>}
                    </dd>
                  </div>
                </dl>
                <p className="num mt-3 text-2xs text-ink-3">
                  {tokens(p.inputTokens)} uncached input · {tokens(p.cacheReadTokens)} cache read · {tokens(p.cacheWriteTokens)} cache write · {tokens(p.outputTokens)} output
                </p>
              </article>
            );
          })}
        </div>
      </section>

      <section>
        <SectionTitle>By model</SectionTitle>
        <div className="overflow-x-auto rounded-lg border bg-raised shadow-soft">
          <table className="num w-full min-w-[640px] text-sm">
            <thead>
              <tr className="border-b text-left text-2xs text-ink-3">
                <th className="px-5 py-2.5 font-medium">Model</th>
                <th className="px-3 py-2.5 text-right font-medium">Calls</th>
                <th className="px-3 py-2.5 text-right font-medium">Cost</th>
                <th className="px-3 py-2.5 text-right font-medium" title="Uncached input and cache reads together">Input incl. cache</th>
                <th className="px-3 py-2.5 text-right font-medium">Output</th>
                <th className="px-3 py-2.5 text-right font-medium">Cache Hit</th>
                <th className="px-5 py-2.5 text-right font-medium">Latency</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-ink/[0.06]">
              {t.byModel.map((m) => (
                <tr key={m.model} className="row-hover">
                  <td className="px-5 py-2.5 font-mono text-xs text-ink">{m.model}</td>
                  <td className="px-3 py-2.5 text-right text-ink-2">{m.calls}</td>
                  <td className="px-3 py-2.5 text-right text-ink">{cost(m.cost)}</td>
                  <td className="px-3 py-2.5 text-right text-ink-2">{tokens(m.inputTokens + m.cacheReadTokens)}</td>
                  <td className="px-3 py-2.5 text-right text-ink-2">{tokens(m.outputTokens)}</td>
                  <td className={clsx("px-3 py-2.5 text-right", m.cacheHitPct != null && m.cacheHitPct < 50 ? "text-warn" : "text-ink-2")}>{pct(m.cacheHitPct)}</td>
                  <td className="px-5 py-2.5 text-right text-ink-2">{m.avgLatencyMs != null ? duration(m.avgLatencyMs) : "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
}
