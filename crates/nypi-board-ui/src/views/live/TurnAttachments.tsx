// The chips beneath one of Lucia's replies (decision D114): the report and evidence of the tasks it
// tells of, the vault notes and files it points at, and what chat looked up. Each opens in the
// drawer's Inspector; a web link opens in a new tab.
import clsx from "clsx";
import { ArrowUpRight, FileText, Link2, NotebookText, Paperclip, Search, ShieldCheck, TriangleAlert, type LucideIcon } from "lucide-react";
import type { ChatTurn, TurnAttachment } from "@/api/types";
import { attachmentKey, chipHint, chipIcon, chipLabel, chipTitle, opensOutside, safeUrl, type ChipIcon } from "@/lib/attachments";
import { useBoard } from "@/store";

const ICON: Record<ChipIcon, LucideIcon> = {
  report: FileText,
  evidence: ShieldCheck,
  evidenceWarn: TriangleAlert,
  note: NotebookText,
  file: Paperclip,
  link: Link2,
  lookups: Search,
};

const CHIP =
  "group/chip inline-flex h-7 max-w-full items-center gap-1.5 rounded-full border bg-raised/60 px-2.5 text-xs font-medium text-ink-2 transition-colors duration-150 hover:bg-raised hover:text-ink focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/30";

function ChipBody({ attachment, reports }: { attachment: TurnAttachment; reports: number }) {
  const icon = chipIcon(attachment);
  const Icon = ICON[icon];
  const hint = chipHint(attachment);
  const warn = icon === "evidenceWarn";
  return (
    <>
      <Icon className={clsx("h-3.5 w-3.5 shrink-0", warn ? "text-warn" : icon === "evidence" ? "text-ok" : "text-ink-3 group-hover/chip:text-ink-2")} strokeWidth={1.8} />
      <span className="truncate">{chipLabel(attachment, reports)}</span>
      {hint && <span className={clsx("shrink-0 font-normal", warn ? "text-warn" : "text-ink-3")}>· {hint}</span>}
    </>
  );
}

export function TurnAttachments({ turn }: { turn: ChatTurn }) {
  const inspect = useBoard((s) => s.inspect);
  const attachments = turn.attachments ?? [];
  if (!attachments.length) return null;
  const reports = attachments.filter((a) => a.kind === "report").length;
  return (
    <div className="mt-3 flex flex-wrap items-center gap-1.5" aria-label="Attached to this reply">
      {attachments.map((a, i) => {
        const key = attachmentKey(a, i);
        if (a.kind === "artifact" && opensOutside(a)) {
          return (
            <a key={key} href={safeUrl(a.target)!} target="_blank" rel="noreferrer noopener" title={chipTitle(a)} className={CHIP}>
              <ChipBody attachment={a} reports={reports} />
              <ArrowUpRight className="h-3 w-3 shrink-0 text-ink-3" />
            </a>
          );
        }
        return (
          <button key={key} type="button" title={chipTitle(a)} className={CHIP} onClick={() => inspect({ kind: "attachment", turn, attachment: a })}>
            <ChipBody attachment={a} reports={reports} />
          </button>
        );
      })}
    </div>
  );
}
