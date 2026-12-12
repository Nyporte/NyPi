// One chat turn opened up: where the user was and what they attached, what was recalled, the thinking, each lookup with
// its input and output, what was handed to the Principal, and the reply.
import { focusLabel } from "@/lib/places";
import { ArrowUpRight, MapPin, Paperclip } from "lucide-react";
import { Link } from "react-router-dom";
import type { ChatToolCall, SignalPill, StimulusView, UserAttachment } from "@/api/types";
import { attachmentUrl, formatBytes, isRasterImage } from "@/lib/userAttachments";
import { Markdown } from "../Markdown";
import { Block, Thinking, ToolRow } from "./parts";

export interface ChatTurnParts {
  origin: string;
  focus: import("@/api/types").Focus | null;
  userText: string | null;
  /** What the user attached (decision D141); a trace's span does not carry it. */
  userAttachments?: UserAttachment[];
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
    <div className="rounded-md border bg-principal/[0.035] p-3.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-medium text-principal">来自 Principal · {stimulus.kind}</span>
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
      {stimulus.askUser && <p className="mt-2 text-sm text-ink">需问你：{stimulus.askUser}</p>}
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
          className="group flex items-start gap-2.5 rounded-md border bg-raised px-3 py-2 text-sm transition-colors hover:bg-sunken"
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

/** The files a turn's message named: an image opens in a tab of its own, anything else downloads. */
function Files({ files }: { files: UserAttachment[] }) {
  return (
    <ul className="mt-1.5 space-y-1">
      {files.map((f) => (
        <li key={f.path}>
          <a
            href={attachmentUrl(f.path)}
            {...(isRasterImage(f.mimeType) ? { target: "_blank", rel: "noopener noreferrer" } : { download: f.name })}
            className="inline-flex max-w-full items-center gap-1.5 text-sm text-ink-2 hover:text-ink"
          >
            <Paperclip className="h-3 w-3 shrink-0 text-ink-3" />
            <span className="truncate">{f.name}</span>
            <span className="num shrink-0 text-2xs text-ink-3">{formatBytes(f.bytes)}</span>
          </a>
        </li>
      ))}
    </ul>
  );
}

export function ChatTurnDetail({ turn, showReply = true }: { turn: ChatTurnParts; showReply?: boolean }) {
  const files = turn.userAttachments ?? [];
  return (
    <div className="divide-y divide-ink/[0.06]">
      {(turn.userText || turn.focus || files.length > 0) && (
        <Block title={turn.origin === "userSay" ? "你说" : "来源"}>
          {turn.userText && <p className="text-md text-ink">{turn.userText}</p>}
          {files.length > 0 && <Files files={files} />}
          {turn.focus && (
            <p className="mt-1.5 inline-flex items-center gap-1 text-xs text-ink-3">
              <MapPin className="h-3 w-3" />
              焦点：{focusLabel(turn.focus)}
            </p>
          )}
        </Block>
      )}
      {turn.stimulus && (
        <Block title="通知">
          <StimulusCard stimulus={turn.stimulus} />
        </Block>
      )}
      {turn.recalledMemories.length > 0 && (
        <Block title="召回的 Memory" aside={turn.recalledMemories.length}>
          <ul className="space-y-1.5">
            {turn.recalledMemories.map((m, i) => (
              <li key={i} className="rounded-md bg-sunken px-3 py-2 text-sm text-ink-2">
                {m}
              </li>
            ))}
          </ul>
        </Block>
      )}
      {turn.thinking.trim() && (
        <Block title="思考">
          <Thinking text={turn.thinking} />
        </Block>
      )}
      {turn.toolCalls.length > 0 && (
        <Block title="工具输入输出" aside={turn.toolCalls.length}>
          <div className="space-y-1.5">
            {turn.toolCalls.map((t, i) => (
              <ToolRow key={i} name={t.name} args={t.arguments} output={t.output} ms={t.durationMs} error={t.isError} timedOut={t.timedOut} />
            ))}
          </div>
        </Block>
      )}
      {turn.signals.length > 0 && (
        <Block title="已交给 Principal">
          <SignalList signals={turn.signals} />
        </Block>
      )}
      {showReply && (turn.replyText || turn.skipped) && (
        <Block title="回复">
          {turn.skipped ? <p className="text-sm text-ink-3">已跳过：对话中已经说过</p> : <Markdown text={turn.replyText} variant="ui" />}
        </Block>
      )}
    </div>
  );
}
