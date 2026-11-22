// Memory: what Lucia remembers, searched and sorted by when, how important, or how often recalled.
import { LockKeyhole, Search, Sparkles } from "lucide-react";
import { useEffect, useState } from "react";
import type { MemoryList } from "@/api/types";
import { ago } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Empty, ErrorNote, Skeleton } from "@/components/ui";

function Importance({ value }: { value: number }) {
  const n = Math.round(Math.min(1, Math.max(0, value)) * 5);
  return (
    <span className="inline-flex items-center gap-[3px]" title={`Importance ${value.toFixed(2)}`} aria-label={`Importance ${value.toFixed(2)}`}>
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
  const { data, error, reload } = useApi<MemoryList>(`/api/brain/memories?sort=${sort}&limit=200${q ? `&q=${encodeURIComponent(q)}` : ""}`);
  return (
    <div className="mx-auto max-w-[860px]">
      <div className="mb-6 flex flex-wrap items-center gap-3">
        <label className="relative min-w-[220px] flex-1">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-ink-3" />
          <input className="field pl-8" placeholder="Search Memory" value={typed} onChange={(e) => setTyped(e.target.value)} />
        </label>
        <div className="segmented">
          {[
            ["recent", "Recent"],
            ["importance", "Importance"],
            ["recalls", "Recalls"],
          ].map(([id, label]) => (
            <button key={id} type="button" aria-pressed={sort === id} onClick={() => setSort(id)}>
              {label}
            </button>
          ))}
        </div>
      </div>
      {error ? (
        <ErrorNote error={error} onRetry={reload} />
      ) : !data ? (
        <Skeleton lines={8} />
      ) : data.memories.length === 0 ? (
        <Empty icon={<Sparkles />} title={q ? "Nothing remembered like that" : "No memories yet"}>
          {q ? "Try other words." : "As Lucia works with you, she keeps what matters here and recalls it when it helps."}
        </Empty>
      ) : (
        <>
          <p className="num mb-3 text-xs text-ink-3">
            {data.total} {data.total === 1 ? "memory" : "memories"}
          </p>
          <ul className="grid gap-3 md:grid-cols-2">
            {data.memories.map((m) => (
              <li key={m.id} className="flex flex-col rounded-[14px] border bg-raised p-4 shadow-soft">
                {m.sensitive ? (
                  <p className="flex items-center gap-2 text-sm italic text-ink-3">
                    <LockKeyhole className="h-3.5 w-3.5" />
                    Marked sensitive: kept off the board.
                  </p>
                ) : (
                  <p className="font-serif text-[16px] leading-[1.5] text-ink">{m.text}</p>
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
                    <span title={m.lastRecalled ? `Last recalled ${ago(m.lastRecalled)}` : "Never recalled"}>{m.recalls} recalls</span>
                  </div>
                  {m.source && <p className="mt-1 truncate text-2xs text-ink-3">{m.source}</p>}
                </div>
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  );
}
