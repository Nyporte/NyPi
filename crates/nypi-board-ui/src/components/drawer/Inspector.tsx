// The drawer's Inspector: the step the user chose, from a trace card on Live, a waterfall row, a
// `[tN]` a reply cites, or a chip beneath a reply.
import { MousePointerClick } from "lucide-react";
import { useBoard } from "@/store";
import { AttachmentPreview } from "../detail/AttachmentPreview";
import { ChatTurnDetail } from "../detail/ChatTurnDetail";
import { CitePreview } from "../detail/CitePreview";
import { UsageGrid, Block } from "../detail/parts";
import { SpanDetail } from "../detail/SpanDetail";
import { Empty } from "../ui";
import { clock, duration } from "@/lib/format";

const TURN_TITLE: Record<string, string> = {
  userSay: "How Lucia answered",
  chatLookup: "What Lucia looked up",
  principalStimulus: "An update from the Principal",
};

export function Inspector() {
  const target = useBoard((s) => s.inspector);
  if (!target) {
    return (
      <Empty icon={<MousePointerClick />} title="Nothing chosen yet">
        Choose a step in a trace card or a chip under a reply, or a row of a waterfall, and it opens here.
      </Empty>
    );
  }
  if (target.kind === "span") {
    return (
      <div className="px-5 py-5">
        <SpanDetail span={target.span} />
      </div>
    );
  }
  if (target.kind === "cite") {
    return (
      <div className="px-5 py-5">
        <CitePreview refId={target.ref} turn={target.turn} />
      </div>
    );
  }
  if (target.kind === "attachment") {
    return (
      <div className="px-5 py-5">
        <AttachmentPreview turn={target.turn} attachment={target.attachment} />
      </div>
    );
  }
  const t = target.turn;
  return (
    <div className="px-5 py-5">
      <p className="label">Chat · turn {t.turnId}</p>
      <h2 className="h-pane mt-1.5">{TURN_TITLE[t.origin] ?? "How Lucia answered"}</h2>
      <p className="num mt-1 text-xs text-ink-3">
        {clock(t.at)} · {duration(t.durationMs)}
        {t.ttftMs > 0 && ` · first reply ${duration(t.ttftMs)}`}
      </p>
      <div className="mt-3 border-t">
        <ChatTurnDetail turn={t} showReply={false} />
        <div className="border-t">
          <Block title="Usage">
            <UsageGrid model={t.model} input={t.inputTokens} cacheRead={t.cacheReadTokens} cacheWrite={t.cacheWriteTokens} output={t.outputTokens} dollars={t.cost} />
          </Block>
        </div>
      </div>
    </div>
  );
}
