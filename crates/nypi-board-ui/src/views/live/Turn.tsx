// One turn of the conversation: the user's words and files on the right with where they spoke from, Lucia's
// on the left as written (an update the Principal had her give is marked; a lookup that follows a
// reply is a second bubble under it, decision D114), the chips of what the reply points at, its
// trace's quiet line, and its actions. Older replies' `[tN]` citations still open the cited tool call in the drawer.
// A reply that asks the user to decide carries its choices beneath it (decision D144), and while it
// waits on them it is the one thing that says so (decision D146): the mark of what waits beside
// Lucia's name, and a quiet 忽略. Both go the moment the user picks, replies, or dismisses. While an
// answer to it is still being taken in (on its way, or recorded and not yet finished, decision D174),
// the question and that answer each wear a calm 受理中 instead of the mark of what waits.
import { focusLabel } from "@/lib/places";
import clsx from "clsx";
import { ArrowUpRight, CircleAlert, MapPin, Search, Sparkles } from "lucide-react";
import { memo, useCallback, useState } from "react";
import { Link } from "react-router-dom";
import type { ChatTurn, TraceSummary, UserAttachment } from "@/api/types";
import type { Decision } from "@/lib/decisions";
import { clock } from "@/lib/format";
import { failureOf } from "@/lib/replies";
import { useBoard } from "@/store";
import { Markdown } from "@/components/Markdown";
import { WaitingMark } from "@/components/needs/Needs";
import { CopyButton } from "@/components/ui";
import { useDecide } from "./decide";
import { DecisionCards } from "./DecisionCards";
import { useDismiss } from "./dismiss";
import { InlineTrace } from "./InlineTrace";
import { TurnAttachments } from "./TurnAttachments";
import { BubbleFiles } from "./UserFiles";
import { LIT } from "./Waiting";

const STATUS_TEXT = { sending: "发送中…", sent: "已发送" } as const;

const NO_FILES: readonly UserAttachment[] = [];

/** An answer being taken in: still, with no motion, so a refresh that brings its record changes
 * nothing about it. */
export function AcceptingMark() {
  return (
    <span className="inline-flex shrink-0 items-center rounded-full bg-ink/[0.05] px-2 py-px text-2xs font-medium text-ink-3" title="回复已送达，正在处理">
      受理中
    </span>
  );
}

/** The user's words and what they attached (either may be missing, not both). `status`, for a
 * message not yet in the conversation's record: how far it got. */
export function UserBubble({ text, files = NO_FILES, place, status, accepting }: { text: string; files?: readonly UserAttachment[]; place?: string | null; status?: keyof typeof STATUS_TEXT; accepting?: boolean }) {
  return (
    <div className="flex flex-col items-end gap-1.5">
      {files.length > 0 && <BubbleFiles files={files} dim={status === "sending"} />}
      {text && (
        <div
          className={clsx(
            "max-w-[82%] whitespace-pre-wrap break-words rounded-xl rounded-br-sm bg-sunken px-4 py-2.5 text-md leading-[1.65] text-ink transition-opacity duration-300",
            status === "sending" && "opacity-70",
          )}
        >
          {text}
        </div>
      )}
      {(place || status || accepting) && (
        <p className="flex items-center gap-1.5 px-1 text-2xs text-ink-3">
          {place && (
            <span className="inline-flex min-w-0 items-center gap-1">
              <MapPin className="h-3 w-3 shrink-0" />
              <span className="truncate">{place}</span>
            </span>
          )}
          {place && status && <span aria-hidden>·</span>}
          {status && <span>{STATUS_TEXT[status]}</span>}
          {accepting && !status && <AcceptingMark />}
        </p>
      )}
    </div>
  );
}

/** The acceptance receipt determines what actually happened to this user's message. */
function Failure({ what, why, handed }: { what: string; why: string; handed: boolean }) {
  return (
    <div className="flex gap-2.5 rounded-md border border-warn/25 bg-warn/[0.06] px-3.5 py-2.5 text-sm" role="note">
      <CircleAlert className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
      <div className="min-w-0">
        <p className="font-medium text-ink">{what}。{handed ? "你的消息已原样转交 Principal。" : "消息未能转交 Principal。"}</p>
        <p className="mt-0.5 break-words text-xs text-ink-3">{why}</p>
      </div>
    </div>
  );
}

/** Ignore an open decision once the board confirms that it saved the dismissal. */
function Dismiss({ itemKey }: { itemKey: string }) {
  const dismiss = useDismiss();
  const [busy, setBusy] = useState(false);
  return (
    <button
      type="button"
      disabled={busy}
      title="忽略这条决策"
      className="ml-auto shrink-0 rounded-sm px-1.5 py-0.5 text-2xs font-medium text-ink-3 transition-colors hover:bg-ink/[0.05] hover:text-ink disabled:opacity-50"
      onClick={async () => {
        setBusy(true);
        // Taken: the button goes with the mark. Refused: it is there to press again.
        if (!(await dismiss(itemKey))) setBusy(false);
      }}
    >
      忽略
    </button>
  );
}

export const Turn = memo(function Turn({ turn, trace, highlight, followUp, hideTrace, answeredLater, decision, waiting, accepting }: {
  turn: ChatTurn;
  trace?: TraceSummary;
  highlight?: boolean;
  /** A lookup straight after its own reply: drawn close beneath that reply's bubble. */
  followUp?: boolean;
  /** Its trace card is shown on the lookup that follows it instead. */
  hideTrace?: boolean;
  /** A lookup follows it: an empty first reply is not "no reply". */
  answeredLater?: boolean;
  /** Whether the choices it offers are still open (decision D144). */
  decision?: Decision;
  /** While it waits on the user (decision D146): its key in the inbox, which 忽略 dismisses. */
  waiting?: string;
  /** An answer to it, or this turn's own answer, is still being taken in (`受理中`). */
  accepting?: boolean;
}) {
  const { edit } = useDecide();
  const inspect = useBoard((s) => s.inspect);
  const onCite = useCallback((ref: string) => inspect({ kind: "cite", ref, turn }), [inspect, turn]);
  const update = turn.origin === "principalStimulus";
  const failure = failureOf(turn.replyText);
  const lookup = turn.origin === "chatLookup";
  const showTrace = !!trace && !hideTrace && (turn.toolCalls.length > 0 || turn.signals.length > 0 || trace.planes.length > 1);
  // A message of files alone is still the user's message.
  const userSaid = turn.origin === "userSay" && (!!turn.userText || turn.userAttachments.length > 0);
  if (turn.skipped && !userSaid) return null;
  return (
    <div
      id={`turn-${turn.turnId}`}
      className={clsx(
        "scroll-mt-24 space-y-5 rounded-lg transition-[background-color,box-shadow] duration-700",
        // 16px under its reply: the list's 36px gap, less 20.
        followUp && "-mt-5",
        highlight && LIT,
      )}
    >
      {userSaid && <UserBubble text={turn.userText ?? ""} files={turn.userAttachments} place={turn.focus && focusLabel(turn.focus)} accepting={accepting} />}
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
            {accepting && turn.stimulus ? <AcceptingMark /> : waiting && <WaitingMark />}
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
            {waiting && <>
              <button type="button" className="text-2xs text-accent" onClick={() => edit("", turn.turnId)}>回复</button>
              <Dismiss itemKey={waiting} />
            </>}
          </div>
          {failure ? <Failure {...failure} handed={turn.signals.length > 0} /> : <Markdown text={turn.replyText} onCite={onCite} />}
          {decision && !!turn.stimulus?.choices?.length && <DecisionCards turnId={turn.turnId} choices={turn.stimulus.choices} decision={waiting || decision.state === "answered" ? decision : { state: "answered", picked: null }} />}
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
