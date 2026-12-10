// What waits on the user, set in the conversation (decision D146): each thing is one entity of
// Lucia's at the conversation's tail, under her name like a reply of hers, with what it is (审批,
// 设备加入, 警报, and without chat 任务在问你 or 任务停滞), the mark of what waits while it does, and its
// answer on it. A decision she asked for is not here: it is the bubble of its own turn (Turn.tsx),
// so nothing is drawn twice. Every entity has a DOM id of its own (`needAnchor`), which a link
// (`/?approval=`, `/?join=`) and the top bar's capsule lead to; `lit` is the one being shown.
import clsx from "clsx";
import { Laptop, ListTodo, ShieldCheck, TriangleAlert } from "lucide-react";
import { memo, type ReactNode } from "react";
import type { InboxItem } from "@/api/types";
import { ago } from "@/lib/format";
import { needAnchor, type TailNeed } from "@/lib/needs";
import { NEED_KIND } from "@/lib/words";
import { AlertRows, ApprovalCard, JoinCard, TaskCard, useAnswer, WaitingMark } from "@/components/needs/Needs";
import { useDismiss } from "./dismiss";

type Of<K extends InboxItem["kind"]> = Extract<InboxItem, { kind: K }>;

/** How an entity the reader was led to is marked for a moment: a turn's bubble, or one of these. */
export const LIT = "bg-accent/[0.04] shadow-[0_0_0_10px_rgb(var(--accent)/0.04)]";

/** One entity: Lucia's name, what it is, the mark while it waits, when it began, and its card. */
function Entity({ id, lit, kind, icon, since, waiting, children }: { id?: string; lit?: boolean; kind: string; icon: ReactNode; since?: string; waiting: boolean; children: ReactNode }) {
  return (
    <article id={id} aria-label={waiting ? `${kind}，待你处理` : kind} className={clsx("in-up scroll-mt-24 rounded-lg transition-[background-color,box-shadow] duration-700", lit && LIT)}>
      <div className="mb-2 flex items-center gap-2 text-xs">
        <span className="font-medium text-ink">Lucia</span>
        <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-ink/[0.06] px-2 py-px text-2xs font-medium text-ink-2">
          {icon}
          {kind}
        </span>
        {waiting && <WaitingMark />}
        {since && <span className="num truncate text-ink-3">{ago(since)}</span>}
      </div>
      {children}
    </article>
  );
}

const ICON = "h-2.5 w-2.5";

function ApprovalEntity({ item, lit }: { item: Of<"approval">; lit: boolean }) {
  const [answered, answer] = useAnswer();
  return (
    <Entity id={needAnchor(item)} lit={lit} kind={NEED_KIND.approval} icon={<ShieldCheck className={ICON} />} since={item.since} waiting={!answered}>
      <ApprovalCard item={item} answered={answered} answer={answer} />
    </Entity>
  );
}

function JoinEntity({ item, lit }: { item: Of<"join">; lit: boolean }) {
  const [answered, answer] = useAnswer();
  return (
    <Entity id={needAnchor(item)} lit={lit} kind={NEED_KIND.join} icon={<Laptop className={ICON} />} waiting={!answered}>
      <JoinCard item={item} answered={answered} answer={answer} />
    </Entity>
  );
}

function TaskEntity({ item, lit, onAnswer }: { item: Of<"blocked" | "stuck">; lit: boolean; onAnswer: (text: string) => void }) {
  const dismiss = useDismiss();
  return (
    <Entity id={needAnchor(item)} lit={lit} kind={NEED_KIND[item.kind]} icon={<ListTodo className={ICON} />} since={item.since} waiting>
      <TaskCard item={item} onAnswer={onAnswer} onDismiss={() => dismiss(item.key)} />
    </Entity>
  );
}

/** The alerts as one entity, a row each: Lucia says them together, as messages in a row from one
 * sender are; each row is led to and dismissed by itself. */
function AlertsEntity({ items, lit }: { items: Of<"alert">[]; lit: string | null }) {
  const dismiss = useDismiss();
  return (
    <Entity kind={items.length === 1 ? NEED_KIND.alert : `${NEED_KIND.alert} ${items.length}`} icon={<TriangleAlert className={ICON} />} waiting>
      <AlertRows items={items} anchor={needAnchor} lit={lit} onDismiss={dismiss} />
    </Entity>
  );
}

/** The entities of the conversation's tail, in the order given (lib/needs.ts `tailNeeds`: the alerts
 * first). `onAnswer` puts words in the box the user talks in. */
export const WaitingTail = memo(function WaitingTail({ items, lit, onAnswer }: { items: readonly TailNeed[]; lit: string | null; onAnswer: (text: string) => void }) {
  if (!items.length) return null;
  const alerts = items.filter((item): item is Of<"alert"> => item.kind === "alert");
  return (
    <div className="flex flex-col gap-7">
      {alerts.length > 0 && <AlertsEntity items={alerts} lit={lit} />}
      {items.map((item) => {
        const shown = lit === needAnchor(item);
        switch (item.kind) {
          case "alert":
            return null;
          case "blocked":
          case "stuck":
            return <TaskEntity key={item.key} item={item} lit={shown} onAnswer={onAnswer} />;
          case "approval":
            return <ApprovalEntity key={item.key} item={item} lit={shown} />;
          case "join":
            return <JoinEntity key={item.key} item={item} lit={shown} />;
        }
      })}
    </div>
  );
});
