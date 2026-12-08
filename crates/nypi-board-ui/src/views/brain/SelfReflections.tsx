// Self & Reflections: the agent's Self prompt as it reads now, and the Reflections written after
// finished tasks with the changes they propose.
import { ArrowUpRight, ChevronRight, Feather, Lightbulb } from "lucide-react";
import { useState } from "react";
import { Link } from "react-router-dom";
import type { ReflectionItem, SelfView } from "@/api/types";
import { ago, stamp } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Markdown } from "@/components/Markdown";
import { Reveal } from "@/components/detail/parts";
import { Empty, ErrorNote, SectionTitle, Skeleton } from "@/components/ui";

function Reflection({ r }: { r: ReflectionItem }) {
  const [open, setOpen] = useState(false);
  return (
    <li className="rounded-lg border bg-raised shadow-soft">
      <button type="button" className="w-full px-5 py-4 text-left" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <div className="flex items-center gap-2 text-2xs text-ink-3">
          <span className="num">{stamp(r.at)}</span>
          {r.task && <span className="font-mono">· {r.task}</span>}
          <span className="flex-1" />
          <ChevronRight className={`h-3.5 w-3.5 transition-transform ${open ? "rotate-90" : ""}`} />
        </div>
        <p className="display mt-1 text-lg text-ink">{r.title}</p>
        {r.proposals.length > 0 && (
          <ul className="mt-2.5 space-y-1.5">
            {r.proposals.map((p, i) => (
              <li key={i} className="flex gap-2 text-sm text-ink-2">
                <Lightbulb className="mt-[3px] h-3.5 w-3.5 shrink-0 text-spark" />
                {p}
              </li>
            ))}
          </ul>
        )}
      </button>
      <Reveal open={open}>
        <div className="border-t px-5 py-4">
          <Markdown text={r.text} variant="ui" />
          {r.task && (
            <Link to={`/task/${encodeURIComponent(r.task)}`} className="mt-3 inline-flex items-center gap-0.5 text-xs font-medium text-ink-3 hover:text-ink">
              查看任务
              <ArrowUpRight className="h-3 w-3" />
            </Link>
          )}
        </div>
      </Reveal>
    </li>
  );
}

export function SelfReflections() {
  const { data, error, reload } = useApi<SelfView>("/api/brain/self");
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />;
  return (
    <div className="grid gap-10 xl:grid-cols-[1.25fr_1fr]">
      {error && (
        <div className="xl:col-span-2">
          <ErrorNote stale error={error} onRetry={reload} />
        </div>
      )}
      <section>
        <SectionTitle aside={<span className="num">{data.bytes.toLocaleString()} 字节{data.modified && ` · ${ago(data.modified)}修改`}</span>}>Self</SectionTitle>
        {data.text.trim() ? (
          <article className="rounded-lg border bg-raised px-6 py-6 shadow-soft md:px-9 md:py-8">
            <p className="label mb-4 font-mono normal-case">agents/{data.agent.toLowerCase()}/self.md</p>
            <Markdown text={data.text} variant="note" />
          </article>
        ) : (
          <Empty icon={<Feather />} title="还没有 Self 提示词">
            {data.agent} 用自己的话描述她是谁、如何工作，并随学习不断修订。
          </Empty>
        )}
      </section>
      <section>
        <SectionTitle aside={<span className="num">{data.reflections.length}</span>}>反思</SectionTitle>
        {data.reflections.length ? (
          <ul className="space-y-3">
            {data.reflections.map((r, i) => (
              <Reflection key={i} r={r} />
            ))}
          </ul>
        ) : (
          <Empty compact icon={<Lightbulb />} title="还没有反思">
            任务完成后，Lucia 会回顾并写下下次会怎样做得不同。
          </Empty>
        )}
      </section>
    </div>
  );
}
