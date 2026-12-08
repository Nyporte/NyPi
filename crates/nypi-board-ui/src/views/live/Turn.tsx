// One turn of the conversation: the user's words on the right with where they spoke from, Lucia's
// on the left as written (an update the Principal had her give is marked; a lookup that follows a
// reply is a second bubble under it, decision D114), the chips of what the reply points at, its
// trace's quiet line, and its actions. Older replies' `[tN]` citations still open the cited tool call in the drawer.
import clsx from "clsx";
import { ArrowUpRight, CircleAlert, MapPin, Search, Sparkles } from "lucide-react";
import { memo, useCallback, useEffect, useState } from "react";
import { Link } from "react-router-dom";
import type { ChatTurn, TraceSummary } from "@/api/types";
import { clock } from "@/lib/format";
import { endHandover, takeHandover } from "@/lib/pace";
import { failureOf } from "@/lib/replies";
import { usePacedText } from "@/lib/usePaced";
import { useBoard } from "@/store";
import { Markdown, StreamingMarkdown } from "@/components/Markdown";
import { CopyButton } from "@/components/ui";
import { InlineTrace } from "./InlineTrace";
import { TurnAttachments } from "./TurnAttachments";

const STATUS_TEXT = { sending: "发送中…", sent: "已发送", unanswered: "未回复：尚未设置 Chat 模型（见设置）" } as const;

/** The user's words. `status`, for a message not yet in the conversation's record: how far it got. */
export function UserBubble({ text, place, status }: { text: string; place?: string | null; status?: keyof typeof STATUS_TEXT }) {
  return (
    <div className="flex flex-col items-end">
      <div
        className={clsx(
          "max-w-[82%] whitespace-pre-wrap break-words rounded-xl rounded-br-sm bg-sunken px-4 py-2.5 text-md leading-[1.65] text-ink transition-opacity duration-300",
          status === "sending" && "opacity-70",
        )}
      >
        {text}
      </div>
      {(place || status) && (
        <p className="mt-1.5 flex items-center gap-1.5 px-1 text-2xs text-ink-3">
          {place && (
            <span className="inline-flex min-w-0 items-center gap-1">
              <MapPin className="h-3 w-3 shrink-0" />
              <span className="truncate">{place}</span>
            </span>
          )}
          {place && status && <span aria-hidden>·</span>}
          {status && <span className={clsx(status === "unanswered" && "text-warn")}>{STATUS_TEXT[status]}</span>}
        </p>
      )}
    </div>
  );
}

function Failure({ what, why }: { what: string; why: string }) {
  return (
    <div className="flex gap-2.5 rounded-md border border-warn/25 bg-warn/[0.06] px-3.5 py-2.5 text-sm" role="note">
      <CircleAlert className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
      <div className="min-w-0">
        <p className="font-medium text-ink">{what}：你的消息已原样转交 Principal。</p>
        <p className="mt-0.5 break-words text-xs text-ink-3">{why}</p>
      </div>
    </div>
  );
}

export const Turn = memo(function Turn({ turn, trace, highlight, followUp, hideTrace, answeredLater }: {
  turn: ChatTurn;
  trace?: TraceSummary;
  highlight?: boolean;
  /** A lookup straight after its own reply: drawn close beneath that reply's bubble. */
  followUp?: boolean;
  /** Its trace card is shown on the lookup that follows it instead. */
  hideTrace?: boolean;
  /** A lookup follows it: an empty first reply is not "no reply". */
  answeredLater?: boolean;
}) {
  const inspect = useBoard((s) => s.inspect);
  const onCite = useCallback((ref: string) => inspect({ kind: "cite", ref, turn }), [inspect, turn]);
  const update = turn.origin === "principalStimulus";
  const failure = failureOf(turn.replyText);
  const lookup = turn.origin === "chatLookup";
  const showTrace = !!trace && !hideTrace && (turn.toolCalls.length > 0 || turn.signals.length > 0 || trace.planes.length > 1);
  if (turn.skipped && !turn.userText) return null;
  return (
    <div
      id={`turn-${turn.turnId}`}
      className={clsx(
        "scroll-mt-24 space-y-5 rounded-lg transition-[background-color,box-shadow] duration-700",
        // 16px under its reply: the list's 36px gap, less 20.
        followUp && "-mt-5",
        highlight && "bg-accent/[0.04] shadow-[0_0_0_10px_rgb(var(--accent)/0.04)]",
      )}
    >
      {turn.origin === "userSay" && turn.userText && <UserBubble text={turn.userText} place={turn.focus} />}
      {turn.origin === "userSay" && (turn.skipped || !turn.replyText) && !answeredLater && turn.signals.length === 0 && (
        <p className="text-xs text-ink-3">{turn.skipped ? "Lucia 没有要补充的。" : "这条消息没有回复。"}</p>
      )}
      {!turn.skipped && turn.replyText && (
        <div className="group">
          <div className="mb-1.5 flex items-center gap-2 text-xs">
            <span className="font-medium text-ink">Lucia</span>
            {update && (
              <span className="inline-flex items-center gap-1 rounded-full bg-principal/10 px-2 py-px text-2xs font-medium text-principal">
                <Sparkles className="h-2.5 w-2.5" />
                更新
              </span>
            )}
            {lookup && (
              <span className="inline-flex items-center gap-1 text-2xs font-medium text-ink-3">
                <Search className="h-2.5 w-2.5" />
                已查询
              </span>
            )}
            {update && turn.stimulus && (
              <Link to={`/activation/${encodeURIComponent(turn.stimulus.activation)}`} className="inline-flex items-center gap-0.5 text-2xs text-ink-3 hover:text-ink">
                原因
                <ArrowUpRight className="h-2.5 w-2.5" />
              </Link>
            )}
            <span className="num text-ink-3">{clock(turn.at)}</span>
          </div>
          {failure ? <Failure {...failure} /> : <ReplyText turnId={turn.turnId} text={turn.replyText} onCite={onCite} />}
          <TurnAttachments turn={turn} />
          {showTrace && <InlineTrace summary={trace!} />}
          {/* Faint at rest, so it is found without hunting, and sharp under the pointer or focus.
              Close under the trace's line when there is one, which already parts it from the prose. */}
          <div
            className={clsx(
              "-ml-1.5 flex h-6 items-center gap-0.5 opacity-60 transition-opacity duration-200 focus-within:opacity-100 group-hover:opacity-100 hover-none:opacity-100",
              showTrace ? "mt-0.5" : "mt-2",
            )}
          >
            <CopyButton text={turn.replyText} />
            <button
              type="button"
              className="inline-flex items-center gap-1 rounded-sm px-1.5 py-0.5 text-2xs font-medium text-ink-3 hover:bg-ink/[0.05] hover:text-ink"
              onClick={() => inspect({ kind: "turn", turn })}
            >
              回答过程
            </button>
            <CopyButton text={() => `${location.origin}/?turn=${encodeURIComponent(turn.turnId)}`} label="链接" />
          </div>
        </div>
      )}
    </div>
  );
});

/** A reply's text. The record of a reply still being revealed when it arrived goes on from where
 * the reveal of the same turn (by its id) stood, at the same pace, its new words fading in, rather
 * than showing the rest at once (lib/pace.ts). Once the last word has faded in, it is the plain
 * reply with its citations. */
function ReplyText({ turnId, text, onCite }: { turnId: string; text: string; onCite: (ref: string) => void }) {
  const [from] = useState(() => takeHandover(turnId, text));
  const [settled, setSettled] = useState(from === null);
  if (settled || from === null) return <Markdown text={text} onCite={onCite} />;
  return <PacedReply turnId={turnId} text={text} from={from} onSettled={() => setSettled(true)} />;
}

function PacedReply({ turnId, text, from, onSettled }: { turnId: string; text: string; from: number; onSettled: () => void }) {
  const shown = usePacedText(text, true, from);
  const whole = shown.length >= text.length;
  useEffect(() => {
    if (!whole) return;
    endHandover(turnId);
    // After the last word's fade (index.css `.word`).
    const timer = window.setTimeout(onSettled, 800);
    return () => window.clearTimeout(timer);
  }, [whole, onSettled, turnId]);
  return <StreamingMarkdown text={shown} from={from} />;
}
