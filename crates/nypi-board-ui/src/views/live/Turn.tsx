// One turn of the conversation: the user's words on the right with where they spoke from, Lucia's
// on the left as written (an update the Principal had her give is marked, and its `[tN]` citations
// open the cited tool call in the drawer), and its trace card.
import clsx from "clsx";
import { ArrowUpRight, MapPin, Sparkles } from "lucide-react";
import { memo, useCallback } from "react";
import { Link } from "react-router-dom";
import type { ChatTurn, TraceSummary } from "@/api/types";
import { clock } from "@/lib/format";
import { useBoard } from "@/store";
import { Markdown } from "@/components/Markdown";
import { CopyButton } from "@/components/ui";
import { InlineTrace } from "./InlineTrace";

export function UserBubble({ text, place, pending }: { text: string; place?: string | null; pending?: boolean }) {
  return (
    <div className="flex flex-col items-end">
      <div className={clsx("max-w-[82%] whitespace-pre-wrap break-words rounded-[20px] rounded-br-[7px] bg-sunken px-4 py-2.5 text-[15px] leading-[1.55] text-ink", pending && "opacity-70")}>
        {text}
      </div>
      {(place || pending) && (
        <p className="mt-1.5 flex items-center gap-1.5 px-1 text-2xs text-ink-3">
          {place && (
            <span className="inline-flex items-center gap-1">
              <MapPin className="h-3 w-3" />
              {place}
            </span>
          )}
          {pending && <span>Sending…</span>}
        </p>
      )}
    </div>
  );
}

export const Turn = memo(function Turn({ turn, trace, highlight }: { turn: ChatTurn; trace?: TraceSummary; highlight?: boolean }) {
  const inspect = useBoard((s) => s.inspect);
  const onCite = useCallback((ref: string) => inspect({ kind: "cite", ref, turn }), [inspect, turn]);
  const update = turn.origin === "principalStimulus";
  const showTrace = !!trace && (turn.toolCalls.length > 0 || turn.signals.length > 0 || trace.planes.length > 1);
  if (turn.skipped && !turn.userText) return null;
  return (
    <div id={`turn-${turn.turnId}`} className={clsx("scroll-mt-24 space-y-5 rounded-[18px] transition-[background-color,box-shadow] duration-700", highlight && "bg-accent/[0.04] shadow-[0_0_0_10px_rgb(var(--accent)/0.04)]")}>
      {turn.origin === "userSay" && turn.userText && <UserBubble text={turn.userText} place={turn.focus} />}
      {!turn.skipped && turn.replyText && (
        <div className="group">
          <div className="mb-1.5 flex items-center gap-2 text-xs">
            <span className="font-medium text-ink">Lucia</span>
            {update && (
              <span className="inline-flex items-center gap-1 rounded-full bg-principal/10 px-2 py-px text-2xs font-medium text-principal">
                <Sparkles className="h-2.5 w-2.5" />
                Update
              </span>
            )}
            {update && turn.stimulus && (
              <Link to={`/activation/${encodeURIComponent(turn.stimulus.activation)}`} className="inline-flex items-center gap-0.5 text-2xs text-ink-3 hover:text-ink">
                why
                <ArrowUpRight className="h-2.5 w-2.5" />
              </Link>
            )}
            <span className="num text-ink-3">{clock(turn.at)}</span>
          </div>
          <Markdown text={turn.replyText} onCite={onCite} />
          {showTrace && <InlineTrace summary={trace!} />}
          <div className="-ml-1.5 mt-1.5 flex h-6 items-center gap-0.5 opacity-0 transition-opacity duration-200 focus-within:opacity-100 group-hover:opacity-100 max-md:opacity-100">
            <CopyButton text={turn.replyText} />
            <button
              type="button"
              className="inline-flex items-center gap-1 rounded-[6px] px-1.5 py-0.5 text-2xs font-medium text-ink-3 hover:bg-ink/[0.05] hover:text-ink"
              onClick={() => inspect({ kind: "turn", turn })}
            >
              How she answered
            </button>
            <CopyButton text={() => `${location.origin}/?turn=${encodeURIComponent(turn.turnId)}`} label="Link" />
          </div>
        </div>
      )}
    </div>
  );
});
