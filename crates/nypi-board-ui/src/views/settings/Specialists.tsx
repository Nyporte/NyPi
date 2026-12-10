// Specialists (Settings › 专家): who Lucia can hand work to, each with its own model and tools, as
// configured. Read from the Brain's assets answer, which carries them; nothing here changes them.
import { Bot } from "lucide-react";
import type { AssetsView } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { SPECIALIST_KIND } from "@/lib/words";
import { Empty, ErrorNote, SectionTitle, Skeleton } from "@/components/ui";

export function Specialists({ className }: { className?: string }) {
  const { data, error, reload } = useApi<AssetsView>("/api/brain/assets", 60_000);
  return (
    <section className={className}>
      <SectionTitle aside={data ? data.specialists.length : null}>专家</SectionTitle>
      <p className="-mt-1.5 mb-4 text-xs text-ink-3">Lucia 可以委派工作的专家，各有自己的模型和工具。</p>
      {error && (
        <div className="mb-4">
          <ErrorNote stale={!!data} error={error} onRetry={reload} />
        </div>
      )}
      {!data ? (
        !error && <Skeleton lines={3} />
      ) : data.specialists.length === 0 ? (
        <Empty compact icon={<Bot />} title="暂无专家">
          还没有配置专家。
        </Empty>
      ) : (
        <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
          {data.specialists.map((s) => (
            <article key={s.name} className="rounded-lg border bg-raised p-5 shadow-soft">
              <div className="flex items-center gap-2">
                <span className="grid h-8 w-8 place-items-center rounded-md bg-worker/10 text-worker">
                  <Bot className="h-4 w-4" />
                </span>
                <div className="min-w-0">
                  <p className="truncate text-sm font-medium text-ink">{s.name}</p>
                  <p className="text-2xs text-ink-3">
                    {SPECIALIST_KIND[s.kind]}
                    {s.domain && ` · ${s.domain}`}
                  </p>
                </div>
              </div>
              <p className="mt-3 text-sm text-ink-2">{s.description}</p>
              <div className="mt-3 flex flex-wrap gap-1">
                {s.model && <span className="tag font-mono">{s.model}</span>}
                {s.tools.map((t) => (
                  <span key={t} className="tag font-mono">
                    {t}
                  </span>
                ))}
              </div>
            </article>
          ))}
        </div>
      )}
    </section>
  );
}
