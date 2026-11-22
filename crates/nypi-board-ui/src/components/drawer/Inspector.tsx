// The drawer's Inspector: the step the user chose, from a trace card on Live, a waterfall row, or
// a `[tN]` a reply cites.
import { MousePointerClick } from "lucide-react";
import { useBoard } from "@/store";
import { ChatTurnDetail } from "../detail/ChatTurnDetail";
import { CitePreview } from "../detail/CitePreview";
import { UsageGrid, Block } from "../detail/parts";
import { SpanDetail } from "../detail/SpanDetail";
import { Empty } from "../ui";
import { clock, duration } from "@/lib/format";

export function Inspector() {
  const target = useBoard((s) => s.inspector);
  if (!target) {
    return (
      <Empty icon={<MousePointerClick />} title="Nothing chosen yet">
        Choose a step in a trace card under a reply, or a row of a waterfall, and it opens here.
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
  const t = target.turn;
  return (
    <div className="px-5 py-5">
      <p className="label">Chat · turn {t.turnId}</p>
      <h2 className="display mt-1.5 text-[21px]">{t.origin === "userSay" ? "How Lucia answered" : "An update from the Principal"}</h2>
      <p className="num mt-1 text-xs text-ink-3">
        {clock(t.at)} · {duration(t.durationMs)}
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
