// A reply being written (decision D101): reasoning as a calm pulse that opens to the thoughts as
// they come, the lookups as one quiet line (those still running beneath it with a spinner, the
// finished ones folded into a count that opens to them, decision D114), the text at a steady pace,
// each new word fading in (decision D117).
import clsx from "clsx";
import { Check, ChevronDown, CircleAlert, Search, Sparkles } from "lucide-react";
import { useEffect, useState } from "react";
import type { OriginKind, PlaneLive, ToolLive } from "@/api/types";
import { toolTally } from "@/lib/flight";
import { duration, plural } from "@/lib/format";
import { StreamingMarkdown } from "@/components/Markdown";
import { noteShown } from "@/lib/pace";
import { usePacedText } from "@/lib/usePaced";
import { Reveal } from "@/components/detail/parts";
import { Spinner } from "@/components/ui";

/** What a flight answers, as the board says it (`originKind`, decision D127): chat's reply to the
 * user, its lookup after a reply, or what the Principal had it say. */
function kindOf(kind: OriginKind): "reply" | "lookup" | "update" {
  if (kind === "chatLookup") return "lookup";
  if (kind === "principalStimulus") return "update";
  return "reply";
}

export function LiveReply({ live }: { live: PlaneLive }) {
  const [open, setOpen] = useState(false);
  const done = live.step === "Done";
  const writing = live.text.length > 0;
  // Shown at a steady pace a moment behind what arrives (lib/pace.ts), not in the lumps it comes in.
  const text = usePacedText(live.text, done);
  // What was written before this view saw the reply (a page opened mid-reply) does not fade in again.
  const [from] = useState(() => live.text.length);
  // Where the reveal stands, for the reply's record (the turn of the same id) to go on from when it
  // replaces this.
  useEffect(() => noteShown(live.turnId, text), [live.turnId, text]);
  const kind = kindOf(live.originKind);
  const state = done ? "" : writing && !live.thinkingNow ? "writing" : live.step === "Thinking" || live.thinkingNow ? "thinking" : live.step.toLowerCase();
  return (
    <div className={clsx(kind === "lookup" && "-mt-4")}>
      <div className="mb-1.5 flex items-center gap-2 text-xs">
        <span className="font-medium text-ink">Lucia</span>
        {kind === "update" && (
          <span className="inline-flex items-center gap-1 rounded-full bg-principal/10 px-2 py-px text-2xs font-medium text-principal">
            <Sparkles className="h-2.5 w-2.5" />
            Update
          </span>
        )}
        {kind === "lookup" && (
          <span className="inline-flex items-center gap-1 text-2xs font-medium text-ink-3">
            <Search className="h-2.5 w-2.5" />
            Looking up
          </span>
        )}
        {/* Said once as it changes, not word by word. */}
        <span className="text-ink-3" role="status">
          {state}
        </span>
      </div>
      {live.thinking && !done && (
        <div className="mb-2">
          <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="inline-flex items-center gap-2 rounded-full py-0.5 text-sm text-ink-3 hover:text-ink-2">
            <span className={clsx("dot shrink-0 bg-chat", live.thinkingNow && "breathe text-chat")} />
            <span className={clsx("font-serif italic", live.thinkingNow && "animate-pulse")}>{live.thinkingNow ? "Thinking" : "Thought"}</span>
          </button>
          <Reveal open={open}>
            <p className="mt-1.5 whitespace-pre-wrap border-l-2 border-chat/25 pl-3 font-serif text-md italic leading-relaxed text-ink-2">{live.thinking}</p>
          </Reveal>
        </div>
      )}
      {live.tools.length > 0 && <LiveTools tools={live.tools} />}
      {writing ? (
        <StreamingMarkdown text={text} from={from} />
      ) : (
        !live.thinking &&
        !live.tools.length && (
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

function LiveTools({ tools }: { tools: ToolLive[] }) {
  const [open, setOpen] = useState(false);
  const tally = toolTally(tools);
  const settled = tally.running === 0;
  const shown = open ? tools : tools.filter((t) => t.status === "running");
  return (
    <div className="mb-2.5">
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="inline-flex items-center gap-2 py-0.5 text-xs text-ink-3 hover:text-ink-2">
        {!settled ? <Spinner className="shrink-0 text-chat" /> : tally.failed ? <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" /> : <Check className="h-3.5 w-3.5 shrink-0 text-ok" />}
        <span>{settled ? plural(tools.length, "lookup") : "Looking up"}</span>
        {!settled && tools.length > 1 && (
          <span className="num">
            {tally.done + tally.failed} of {tools.length}
          </span>
        )}
        {settled && tally.ms > 0 && <span className="num">· {duration(tally.ms)}</span>}
        {tally.failed > 0 && <span className="text-err">· {tally.failed} failed</span>}
        <ChevronDown className={clsx("h-3 w-3 transition-transform duration-200", open && "rotate-180")} />
      </button>
      {shown.length > 0 && (
        <ul className="mt-1 space-y-1 pl-[22px]">
          {shown.map((t) => (
            <li key={t.callId} className="flex items-center gap-2 text-xs text-ink-3">
              {t.status === "running" ? <Spinner className="shrink-0 text-chat" /> : t.status === "failed" ? <CircleAlert className="h-3.5 w-3.5 shrink-0 text-err" /> : <Check className="h-3.5 w-3.5 shrink-0 text-ok" />}
              <span className="max-w-[45%] truncate font-mono text-ink-2">{t.name}</span>
              <span className="truncate">{t.summary}</span>
              {t.durationMs != null && <span className="num">{duration(t.durationMs)}</span>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
