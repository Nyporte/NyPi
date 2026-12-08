// Memory: what Lucia remembers, searched and sorted by when, how important, or how often recalled;
// two hundred at a time, with more on asking.
import { useProgressive } from "@/lib/useProgressive";
import { LockKeyhole, Search, Sparkles } from "lucide-react";
import clsx from "clsx";
import { useEffect, useState } from "react";
import type { MemoryList } from "@/api/types";
import { ago, plural } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Button, Empty, ErrorNote, Skeleton, Spinner } from "@/components/ui";

const PAGE = 200;

function Importance({ value }: { value: number }) {
  const n = Math.round(Math.min(1, Math.max(0, value)) * 5);
  return (
    <span className="inline-flex items-center gap-[3px]" title={`重要度 ${value.toFixed(2)}`} aria-label={`重要度 ${value.toFixed(2)}`}>
      {Array.from({ length: 5 }, (_, i) => (
        <span key={i} className={i < n ? "h-[5px] w-[5px] rounded-full bg-spark" : "h-[5px] w-[5px] rounded-full bg-ink/[0.1]"} />
      ))}
    </span>
  );
}

export function Memory() {
  const [typed, setTyped] = useState("");
  const [q, setQ] = useState("");
  const [sort, setSort] = useState("recent");
  useEffect(() => {
    const t = window.setTimeout(() => setQ(typed.trim()), 200);
    return () => window.clearTimeout(t);
  }, [typed]);
  const [limit, setLimit] = useState(PAGE);
  const asked = `${sort}|${q}`;
  useEffect(() => setLimit(PAGE), [asked]);
  const { data, error, loading, reload } = useApi<MemoryList>(`/api/brain/memories?sort=${sort}&limit=${limit}${q ? `&q=${encodeURIComponent(q)}` : ""}`, undefined, { keep: true });
  const drawn = useProgressive(data?.memories.length ?? 0);
  // What is shown answers these words and this order; another answer on its way dims it.
  const [shownFor, setShownFor] = useState(`${asked}|${limit}`);
  useEffect(() => setShownFor(`${asked}|${limit}`), [data]);
  const stale = loading && !!data && shownFor !== `${asked}|${limit}`;
  return (
    <div className="max-w-[860px]">
      <div className="mb-6 flex flex-wrap items-center gap-3">
        <label className="relative min-w-[220px] flex-1">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
          <input className="field pl-8 touch:text-base" placeholder="搜索 Memory" aria-label="搜索 Memory" value={typed} onChange={(e) => setTyped(e.target.value)} />
        </label>
        {stale && <Spinner className="text-ink-3" />}
        <div className="segmented" role="group" aria-label="排序">
          {[
            ["recent", "最近"],
            ["importance", "重要度"],
            ["recalls", "召回次数"],
          ].map(([id, label]) => (
            <button key={id} type="button" aria-pressed={sort === id} onClick={() => setSort(id)}>
              {label}
            </button>
          ))}
        </div>
      </div>
      {!data ? (
        error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />
      ) : data.memories.length === 0 ? (
        <Empty icon={<Sparkles />} title={q ? "没有相关记忆" : "还没有记忆"}>
          {q ? "换个关键词试试。" : "Lucia 与你协作时，会在这里记下重要的事，并在需要时召回。"}
        </Empty>
      ) : (
        <div className={clsx("transition-opacity duration-200", stale && "opacity-60")} aria-busy={stale || undefined}>
          {error && (
            <div className="mb-3">
              <ErrorNote stale error={error} onRetry={reload} />
            </div>
          )}
          <p className="num mb-3 text-xs text-ink-3">{plural(data.total, "条记忆")}</p>
          <ul className="grid gap-3 md:grid-cols-2">
            {data.memories.slice(0, drawn).map((m) => (
              <li key={m.id} className="cv-auto flex flex-col rounded-lg border bg-raised p-5 shadow-soft">
                {m.sensitive ? (
                  <p className="flex items-center gap-2 text-sm text-ink-3">
                    <LockKeyhole className="h-3.5 w-3.5" />
                    已标记为敏感，不在看板上显示。
                  </p>
                ) : (
                  <p className="text-md leading-[1.65] text-ink">{m.text}</p>
                )}
                <div className="mt-auto pt-3">
                  {m.tags.length > 0 && (
                    <div className="mb-2.5 flex flex-wrap gap-1">
                      {m.tags.map((t) => (
                        <span key={t} className="tag">
                          {t}
                        </span>
                      ))}
                    </div>
                  )}
                  <div className="num flex items-center gap-2 text-2xs text-ink-3">
                    <Importance value={m.importance} />
                    <span>{m.kind}</span>·<span>{ago(m.created)}</span>
                    <span className="flex-1" />
                    <span title={m.lastRecalled ? `上次召回：${ago(m.lastRecalled)}` : "从未召回"}>召回 {m.recalls} 次</span>
                  </div>
                  {m.source && (
                    <p className="mt-1 truncate text-2xs text-ink-3" title={m.source}>
                      {m.source.replace(/,?\s*session\s+[0-9a-f-]{8,}.*$/i, "")}
                    </p>
                  )}
                </div>
              </li>
            ))}
          </ul>
          {data.total > data.memories.length && (
            <div className="mt-4 flex items-center gap-3 text-2xs text-ink-3">
              <span className="num">
                已显示 {data.memories.length} / {data.total}
              </span>
              <Button size="sm" variant="quiet" onClick={() => setLimit((n) => n + PAGE)} disabled={stale}>
                {stale ? <Spinner className="h-3 w-3" /> : null}
                加载更多
              </Button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
