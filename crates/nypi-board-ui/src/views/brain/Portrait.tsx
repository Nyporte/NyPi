// The Portrait: what Lucia has learned about the user, by category, each trait resting on the
// user's own words.
import { ChevronRight, UserRound } from "lucide-react";
import { useState } from "react";
import type { PortraitTrait, PortraitView } from "@/api/types";
import { ago, stamp } from "@/lib/format";
import { useApi } from "@/lib/useApi";
import { Reveal } from "@/components/detail/parts";
import { Empty, ErrorNote, Skeleton } from "@/components/ui";

function Trait({ t }: { t: PortraitTrait }) {
  const [open, setOpen] = useState(false);
  return (
    <li className="rounded-lg border bg-raised shadow-soft">
      <button type="button" className="w-full px-5 py-4 text-left" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <p className="font-serif text-lg leading-[1.5] text-ink">{t.text}</p>
        <p className="num mt-2 flex items-center gap-1.5 text-2xs text-ink-3">
          <ChevronRight className={`h-3 w-3 transition-transform ${open ? "rotate-90" : ""}`} />
          Shown {t.shown} {t.shown === 1 ? "time" : "times"} · {t.evidence.length} {t.evidence.length === 1 ? "quote" : "quotes"} · updated {ago(t.updated)}
        </p>
      </button>
      <Reveal open={open}>
        <ul className="space-y-3 border-t px-5 py-4">
          {t.evidence.map((e, i) => (
            <li key={i} className="border-l-2 border-spark/40 pl-3.5">
              <p className="font-serif text-md italic leading-[1.55] text-ink-2">“{e.quote}”</p>
              <p className="num mt-0.5 text-2xs text-ink-3">{stamp(e.at)}</p>
            </li>
          ))}
          {!t.evidence.length && <li className="text-sm text-ink-3">The quotes it rested on are no longer kept.</li>}
        </ul>
      </Reveal>
    </li>
  );
}

export function Portrait() {
  const { data, error, reload } = useApi<PortraitView>("/api/brain/portrait");
  if (!data) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />;
  if (!data.traits.length) {
    return (
      <Empty icon={<UserRound />} title="No portrait yet">
        As you talk, Lucia notes how you like to work, each note resting on your own words, and keeps it short.
      </Empty>
    );
  }
  const groups = new Map<string, PortraitTrait[]>();
  for (const t of data.traits) groups.set(t.category, [...(groups.get(t.category) ?? []), t]);
  return (
    <div className="max-w-[980px] space-y-10">
      {error && <ErrorNote stale error={error} onRetry={reload} />}
      {data.updated && <p className="text-xs text-ink-3">Updated {ago(data.updated)}</p>}
      {[...groups].map(([cat, traits]) => (
        <section key={cat} className="grid gap-4 md:grid-cols-[180px_1fr]">
          <h2 className="pt-4 text-sm font-semibold capitalize tracking-[-0.005em] text-ink">{cat}</h2>
          <ul className="space-y-3">
            {traits.map((t) => (
              <Trait key={t.id} t={t} />
            ))}
          </ul>
        </section>
      ))}
    </div>
  );
}
