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
import { Empty, ErrorNote, Skeleton } from "@/components/ui";

function Reflection({ r }: { r: ReflectionItem }) {
  const [open, setOpen] = useState(false);
  return (
    <li className="rounded-[14px] border bg-raised shadow-soft">
      <button type="button" className="w-full px-5 py-4 text-left" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <div className="flex items-center gap-2 text-2xs text-ink-3">
          <span className="num">{stamp(r.at)}</span>
          {r.task && <span className="font-mono">· {r.task}</span>}
          <span className="flex-1" />
          <ChevronRight className={`h-3.5 w-3.5 transition-transform ${open ? "rotate-90" : ""}`} />
        </div>
        <p className="display mt-1 text-[17px] text-ink">{r.title}</p>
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
              The task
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
  if (error) return <ErrorNote error={error} onRetry={reload} />;
  if (!data) return <Skeleton lines={8} />;
  return (
    <div className="grid gap-10 xl:grid-cols-[1.25fr_1fr]">
      <section>
        <div className="mb-3 flex items-baseline justify-between">
          <h2 className="text-[13px] font-semibold">Self</h2>
          <span className="num text-xs text-ink-3">
            {data.bytes.toLocaleString()} bytes{data.modified && ` · changed ${ago(data.modified)}`}
          </span>
        </div>
        {data.text.trim() ? (
          <article className="rounded-[16px] border bg-raised px-7 py-7 shadow-soft md:px-10 md:py-9">
            <p className="label mb-4 font-mono normal-case">agents/{data.agent.toLowerCase()}/self.md</p>
            <Markdown text={data.text} variant="note" />
          </article>
        ) : (
          <Empty icon={<Feather />} title="No Self prompt yet">
            {data.agent}'s own words about who she is and how she works, which she revises as she learns.
          </Empty>
        )}
      </section>
      <section>
        <div className="mb-3 flex items-baseline justify-between">
          <h2 className="text-[13px] font-semibold">Reflections</h2>
          <span className="num text-xs text-ink-3">{data.reflections.length}</span>
        </div>
        {data.reflections.length ? (
          <ul className="space-y-3">
            {data.reflections.map((r, i) => (
              <Reflection key={i} r={r} />
            ))}
          </ul>
        ) : (
          <Empty compact icon={<Lightbulb />} title="No reflections yet">
            After a finished task, Lucia looks back and writes what she would do differently.
          </Empty>
        )}
      </section>
    </div>
  );
}
