// One chat turn opened up: where the user was, what was recalled, the thinking, each lookup with
// its input and output, what was handed to the Principal, and the reply.
import { ArrowUpRight, MapPin } from "lucide-react";
import { Link } from "react-router-dom";
import type { ChatToolCall, SignalPill, StimulusView } from "@/api/types";
import { Markdown } from "../Markdown";
import { Block, Thinking, ToolRow } from "./parts";

export interface ChatTurnParts {
  origin: string;
  focus: string | null;
  userText: string | null;
  stimulus: StimulusView | null;
  recalledMemories: string[];
  thinking: string;
  toolCalls: ChatToolCall[];
  signals: SignalPill[];
  replyText: string;
  skipped: boolean;
}

export function StimulusCard({ stimulus }: { stimulus: StimulusView }) {
  return (
    <div className="rounded-[12px] border bg-principal/[0.035] p-3.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-medium text-principal">From the Principal · {stimulus.kind}</span>
        <Link to={`/activation/${encodeURIComponent(stimulus.activation)}`} className="inline-flex items-center gap-0.5 text-2xs font-medium text-ink-3 hover:text-ink">
          {stimulus.activation}
          <ArrowUpRight className="h-3 w-3" />
        </Link>
      </div>
      <p className="mt-1.5 text-md font-medium text-ink">{stimulus.headline}</p>
      {stimulus.mustConvey.length > 0 && (
        <ul className="mt-2 space-y-1 text-sm text-ink-2">
          {stimulus.mustConvey.map((m, i) => (
            <li key={i} className="flex gap-2">
              <span className="mt-[9px] h-[3px] w-[3px] shrink-0 rounded-full bg-ink-3" />
              {m}
            </li>
          ))}
        </ul>
      )}
      {stimulus.askUser && <p className="mt-2 text-sm text-ink">Ask: {stimulus.askUser}</p>}
    </div>
  );
}

export function SignalList({ signals }: { signals: SignalPill[] }) {
  return (
    <div className="space-y-1.5">
      {signals.map((s, i) => (
        <Link
          key={i}
          to={`/activation/${encodeURIComponent(s.activation)}`}
          title={s.topic}
          className="group flex items-start gap-2.5 rounded-[10px] border bg-raised px-3 py-2 text-sm transition-colors hover:bg-sunken"
        >
          <span className="dot mt-[7px] shrink-0 bg-principal" />
          <span className="min-w-0 flex-1 break-words leading-[1.5] text-ink line-clamp-3">{s.topic}</span>
          {s.urgency && s.urgency !== "normal" && <span className="tag tag-warn mt-px shrink-0">{s.urgency}</span>}
          <ArrowUpRight className="mt-[3px] h-3.5 w-3.5 shrink-0 text-ink-3 transition-colors group-hover:text-ink" />
        </Link>
      ))}
    </div>
  );
}

export function ChatTurnDetail({ turn, showReply = true }: { turn: ChatTurnParts; showReply?: boolean }) {
  return (
    <div className="divide-y divide-ink/[0.06]">
      {(turn.userText || turn.focus) && (
        <Block title={turn.origin === "userSay" ? "The user said" : "Origin"}>
          {turn.userText && <p className="text-md text-ink">{turn.userText}</p>}
          {turn.focus && (
            <p className="mt-1.5 inline-flex items-center gap-1 text-xs text-ink-3">
              <MapPin className="h-3 w-3" />
              Focus: {turn.focus}
            </p>
          )}
        </Block>
      )}
      {turn.stimulus && (
        <Block title="Stimulus">
          <StimulusCard stimulus={turn.stimulus} />
        </Block>
      )}
      {turn.recalledMemories.length > 0 && (
        <Block title="Recalled Memory" aside={turn.recalledMemories.length}>
          <ul className="space-y-1.5">
            {turn.recalledMemories.map((m, i) => (
              <li key={i} className="rounded-[9px] bg-sunken px-3 py-2 text-sm text-ink-2">
                {m}
              </li>
            ))}
          </ul>
        </Block>
      )}
      {turn.thinking.trim() && (
        <Block title="Thinking">
          <Thinking text={turn.thinking} />
        </Block>
      )}
      {turn.toolCalls.length > 0 && (
        <Block title="Tool I/O" aside={turn.toolCalls.length}>
          <div className="space-y-1.5">
            {turn.toolCalls.map((t, i) => (
              <ToolRow key={i} name={t.name} args={t.arguments} output={t.output} ms={t.durationMs} error={t.isError} timedOut={t.timedOut} />
            ))}
          </div>
        </Block>
      )}
      {turn.signals.length > 0 && (
        <Block title="Signalled to the Principal">
          <SignalList signals={turn.signals} />
        </Block>
      )}
      {showReply && (turn.replyText || turn.skipped) && (
        <Block title="Reply">
          {turn.skipped ? <p className="text-sm text-ink-3">Skipped: the conversation had already covered it.</p> : <Markdown text={turn.replyText} variant="ui" />}
        </Block>
      )}
    </div>
  );
}
