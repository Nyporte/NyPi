// A reply being written (decision D101): reasoning as a calm pulse that opens to the thoughts as
// they come, each lookup a quiet line with a spinner and then its time, the text with a caret.
import clsx from "clsx";
import { CircleAlert, Check } from "lucide-react";
import { useState } from "react";
import type { PlaneLive } from "@/api/types";
import { duration } from "@/lib/format";
import { Markdown } from "@/components/Markdown";
import { Reveal } from "@/components/detail/parts";
import { Spinner } from "@/components/ui";

export function LiveReply({ live }: { live: PlaneLive }) {
  const [open, setOpen] = useState(false);
  const writing = live.text.length > 0;
  return (
    <div aria-live="polite">
      <div className="mb-1.5 flex items-center gap-2 text-xs">
        <span className="font-medium text-ink">Lucia</span>
        <span className="text-ink-3">{writing && !live.thinkingNow ? "writing" : live.step === "Thinking" || live.thinkingNow ? "thinking" : live.step.toLowerCase()}</span>
      </div>
      {live.thinking && (
        <div className="mb-2">
          <button type="button" onClick={() => setOpen((o) => !o)} className="inline-flex items-center gap-2 rounded-full py-0.5 text-sm text-ink-3 hover:text-ink-2">
            <span className={clsx("dot bg-chat", live.thinkingNow && "breathe text-chat")} />
            <span className={clsx("font-serif italic", live.thinkingNow && "animate-pulse")}>{live.thinkingNow ? "Thinking" : "Thought"}</span>
          </button>
          <Reveal open={open}>
            <p className="mt-1.5 whitespace-pre-wrap border-l-2 border-chat/25 pl-3 font-serif text-[15px] italic leading-relaxed text-ink-2">{live.thinking}</p>
          </Reveal>
        </div>
      )}
      {live.tools.length > 0 && (
        <ul className="mb-2.5 space-y-1">
          {live.tools.map((t) => (
            <li key={t.callId} className="flex items-center gap-2 text-xs text-ink-3">
              {t.status === "running" ? <Spinner className="text-chat" /> : t.status === "failed" ? <CircleAlert className="h-3.5 w-3.5 text-err" /> : <Check className="h-3.5 w-3.5 text-ok" />}
              <span className="font-mono text-ink-2">{t.name}</span>
              <span className="truncate">{t.summary}</span>
              {t.durationMs != null && <span className="num">{duration(t.durationMs)}</span>}
            </li>
          ))}
        </ul>
      )}
      {writing ? (
        <div className="caret-last">
          <Markdown text={live.text} />
        </div>
      ) : (
        !live.thinking && (
          <div className="flex gap-1.5 py-2" aria-label="Lucia is starting">
            {[0, 1, 2].map((i) => (
              <span key={i} className="h-1.5 w-1.5 animate-pulse rounded-full bg-ink-3" style={{ animationDelay: `${i * 180}ms` }} />
            ))}
          </div>
        )
      )}
    </div>
  );
}
