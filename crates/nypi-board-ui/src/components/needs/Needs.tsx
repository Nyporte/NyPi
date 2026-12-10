// What waits on the user, drawn (decision D146): the mark every such thing wears while it waits,
// and the card of each kind with its answer on it: an approval, a machine or a browser asking to
// join, a task's own question (only where no chat is in front), and the alerts. The Live view sets
// them in the conversation as entities of Lucia's (views/live/Waiting.tsx); Health's Devices shows
// the join requests with the same card. An answer that went through shows on its card at once
// ("已允许"), with nothing left to click twice, until the card leaves with the board's next snapshot.
// Every colour is a class: nothing here writes a `style`.
import clsx from "clsx";
import { ArrowUpRight, Check, Globe, Laptop, MessageSquareReply, ShieldAlert, TriangleAlert } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "react-router-dom";
import { act } from "@/api/client";
import type { Action, InboxItem } from "@/api/types";
import { ago, until } from "@/lib/format";
import { isComposing } from "@/lib/keys";
import { useNowTick } from "@/lib/useApi";
import { stuckWords } from "@/lib/words";
import { Markdown } from "../Markdown";
import { Button } from "../ui";

type Of<K extends InboxItem["kind"]> = Extract<InboxItem, { kind: K }>;

/** The mark of something that waits on the user: the top bar's spark, in small. */
export function WaitingMark({ className }: { className?: string }) {
  return (
    <span className={clsx("inline-flex shrink-0 items-center gap-1.5 rounded-full bg-spark/[0.10] px-2 py-px text-2xs font-medium text-spark", className)}>
      <span className="dot h-[5px] w-[5px] bg-spark-fill" />
      待你处理
    </span>
  );
}

/** Sends an answer and says what it came to. */
export type Answer = (action: Action, done: string) => Promise<void>;

/** An answer to send once: what it came to (`done`), once the board took it. A refusal is told by
 * the action's own toast, and the card stays as it was. */
export function useAnswer(): [string | null, Answer] {
  const [answered, setAnswered] = useState<string | null>(null);
  const answer = useCallback<Answer>(async (action, done) => {
    const result = await act(action, { quiet: true });
    if (result.ok) setAnswered(done);
  }, []);
  return [answered, answer];
}

/** A card of the conversation; `flush` for one whose rows reach its edges. */
function Card({ children, flush }: { children: ReactNode; flush?: boolean }) {
  return <div className={clsx("rounded-lg border bg-raised shadow-soft", flush ? "overflow-hidden" : "p-4 md:p-5")}>{children}</div>;
}

function Answered({ text }: { text: string }) {
  return (
    <p className="mt-4 inline-flex items-center gap-1.5 text-sm font-medium text-ok" role="status">
      <Check className="h-4 w-4 shrink-0" />
      {text}
    </p>
  );
}

/** A tool call that waits for the user's yes: what would run and why it was held, with Allow and
 * Deny (and a reason, if they care to give Lucia one). */
export function ApprovalCard({ item, answered, answer }: { item: Of<"approval">; answered: string | null; answer: Answer }) {
  const [denying, setDenying] = useState(false);
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const denyButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (denying) field.current?.focus();
  }, [denying]);
  const deny = async () => {
    if (busy) return;
    setBusy(true);
    await answer({ action: "deny", id: item.id, reason: reason.trim() || null }, "已拒绝");
    setBusy(false);
  };
  const back = () => {
    setDenying(false);
    window.setTimeout(() => denyButton.current?.focus(), 0);
  };
  return (
    <Card>
      {item.task && (
        <Link to={`/task/${encodeURIComponent(item.task.id)}`} className="mb-1.5 flex max-w-full items-center gap-0.5 text-xs text-ink-3 hover:text-ink" title={item.task.goal}>
          <span className="truncate">{item.task.goal}</span>
          <ArrowUpRight className="h-3 w-3 shrink-0" />
        </Link>
      )}
      <h3 className="h-card">
        允许 <span className="font-mono text-lg font-medium tracking-normal">{item.tool}</span>？
      </h3>
      <p className="code-surface mt-2.5 break-words px-3 py-2 text-xs text-ink">{item.summary}</p>
      {item.reason && (
        <p className="mt-2.5 flex gap-2 text-sm text-ink-2">
          <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0 text-ink-3" />
          {item.reason}
        </p>
      )}
      {answered ? (
        <Answered text={answered} />
      ) : denying ? (
        <div className="mt-4 flex flex-col gap-2 sm:flex-row">
          <input
            ref={field}
            className="field h-8 flex-1 text-sm touch:text-base"
            placeholder="拒绝原因（选填，Lucia 会看到）"
            value={reason}
            onChange={(e) => setReason(e.target.value)}
            disabled={busy}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                back();
              } else if (e.key === "Enter" && !isComposing(e)) {
                e.preventDefault();
                void deny();
              }
            }}
          />
          <div className="flex gap-2">
            <Button size="sm" variant="primary" onClick={deny} disabled={busy}>
              {busy ? "拒绝中…" : "拒绝"}
            </Button>
            <Button size="sm" variant="quiet" onClick={back} disabled={busy}>
              返回
            </Button>
          </div>
        </div>
      ) : (
        <div className="mt-4 flex flex-wrap gap-2">
          <Button variant="primary" onClick={() => answer({ action: "approve", id: item.id }, "已允许")} busyLabel="允许中…">
            允许
          </Button>
          <Button ref={denyButton} onClick={() => setDenying(true)}>
            拒绝
          </Button>
        </div>
      )}
    </Card>
  );
}

/** A machine or a browser asking to join: who asks, the code its screen shows, and the answers.
 * `eyebrow` says what it is where nothing above the card does (Health's Devices). */
export function JoinCard({ item, answered, answer, eyebrow }: { item: Of<"join">; answered: string | null; answer: Answer; eyebrow?: boolean }) {
  const browser = item.asker === "browser";
  const digits = item.code.split("");
  const now = useNowTick(1000);
  const expired = Date.parse(item.expires) <= now;
  return (
    <Card>
      {eyebrow && (
        <div className="mb-2.5 flex items-center gap-2 text-xs">
          <span className="dot bg-spark-fill" />
          <span className="font-medium text-ink-2">{browser ? "有浏览器请求访问" : "有电脑请求加入"}</span>
        </div>
      )}
      <div className="flex items-start gap-3">
        <div className="grid h-10 w-10 shrink-0 place-items-center rounded-md bg-sunken text-ink-2">
          {browser ? <Globe className="h-[18px] w-[18px] stroke-[1.75]" /> : <Laptop className="h-[18px] w-[18px] stroke-[1.75]" />}
        </div>
        <div className="min-w-0">
          <h3 className="h-card">{item.name}</h3>
          <p className="text-sm text-ink-3">
            {item.system}
            {item.from && (
              <>
                {" "}
                · 来自 <span className="num">{item.from}</span>
              </>
            )}
          </p>
        </div>
      </div>
      <p className="mt-4 text-sm text-ink-2">仅当对方屏幕显示此验证码时才允许。</p>
      <div className="mt-2 flex items-center gap-1.5" role="img" aria-label={`验证码：${digits.join(" ")}`}>
        {digits.map((d, i) => (
          <span key={i} className={clsx("num grid h-12 w-10 place-items-center rounded-md border bg-sunken text-2xl font-semibold text-ink", i === 3 && "ml-3")}>
            {d}
          </span>
        ))}
      </div>
      <p className={clsx("num mt-2 text-2xs", expired ? "text-warn" : "text-ink-3")}>{expired ? "已过期：需重新请求" : `${until(item.expires, now)} 过期`}</p>
      {answered ? (
        <Answered text={answered} />
      ) : (
        <div className="mt-4 flex flex-wrap gap-2">
          {browser ? (
            <Button variant="primary" disabled={expired} onClick={() => answer({ action: "admit", code: item.code, execOnly: false }, "已允许访问")} busyLabel="允许中…">
              允许访问
            </Button>
          ) : (
            <>
              <Button variant="primary" disabled={expired} onClick={() => answer({ action: "admit", code: item.code, execOnly: false }, "已接纳")} busyLabel="接纳中…">
                作为我的电脑接纳
              </Button>
              <Button disabled={expired} onClick={() => answer({ action: "admit", code: item.code, execOnly: true }, "已接纳（仅执行任务）")} busyLabel="接纳中…" title="只执行任务，不能与 Lucia 对话">
                仅执行任务
              </Button>
            </>
          )}
          <Button variant="danger" onClick={() => answer({ action: "refuse", code: item.code }, "已拒绝")} busyLabel="拒绝中…">
            拒绝
          </Button>
        </div>
      )}
    </Card>
  );
}

/** The join requests as Health's Devices shows them: each with its card, under one heading. */
export function JoinRequests({ items }: { items: Of<"join">[] }) {
  if (!items.length) return null;
  return (
    <section aria-label="待你处理">
      <div className="mb-3 flex items-center gap-2 px-1">
        <span className="dot bg-spark-fill" />
        <h2 className="text-sm font-semibold text-ink">待你处理</h2>
        <span className="num text-xs text-ink-3">{items.length}</span>
      </div>
      <div className="space-y-3">
        {items.map((item) => (
          <JoinRequest key={item.key} item={item} />
        ))}
      </div>
    </section>
  );
}

function JoinRequest({ item }: { item: Of<"join"> }) {
  const [answered, answer] = useAnswer();
  return <JoinCard item={item} answered={answered} answer={answer} eyebrow />;
}

/** A task that waits on the user, or stopped moving, where no chat is in front to ask for it:
 * answered in the conversation (Answer puts the task's name in the message box), opened, or
 * dismissed until it asks again. */
export function TaskCard({ item, onAnswer, onDismiss }: { item: Of<"blocked" | "stuck">; onAnswer?: (text: string) => void; onDismiss: () => unknown }) {
  const blocked = item.kind === "blocked";
  return (
    <Card>
      <p className="truncate text-sm text-ink-3" title={item.task.goal}>
        {item.task.goal}
      </p>
      {/* The worker's words, in Markdown; where it left none, what its standing says. */}
      <Markdown className="mt-1.5" text={blocked ? item.question : item.note || stuckWords(item.state)} />
      <div className="mt-4 flex flex-wrap items-center gap-2">
        {onAnswer && (
          <Button variant={blocked ? "primary" : undefined} size="sm" onClick={() => onAnswer(`关于任务「${item.task.goal}」(${item.task.id})：`)}>
            <MessageSquareReply className="h-3.5 w-3.5" />
            {blocked ? "回答" : "告诉 Lucia"}
          </Button>
        )}
        <Link to={`/task/${encodeURIComponent(item.task.id)}`} className="btn btn-sm">
          查看任务
          <ArrowUpRight className="h-3.5 w-3.5" />
        </Link>
        <span className="flex-1" />
        <Button size="sm" variant="quiet" onClick={onDismiss} busyLabel="忽略中…" title="从待你处理中移除；任务再次提问时会重新出现">
          忽略
        </Button>
      </div>
    </Card>
  );
}

/** The alerts, a row each with its own Dismiss. Each row has the DOM id `anchor` gives it, and the
 * one being shown (`lit`) is marked. */
export function AlertRows({ items, anchor, lit, onDismiss }: { items: Of<"alert">[]; anchor: (item: Of<"alert">) => string; lit: string | null; onDismiss: (key: string) => unknown }) {
  return (
    <Card flush>
      <ul className="divide-y divide-ink/[0.06]">
        {items.map((item) => {
          const id = anchor(item);
          return (
            <li key={item.key} id={id} className={clsx("flex scroll-mt-24 items-center gap-3 px-4 py-2.5 transition-colors duration-700 md:px-5", lit === id && "bg-accent/[0.06]")}>
              <TriangleAlert className={clsx("h-4 w-4 shrink-0", item.level === "error" ? "text-err" : "text-warn")} />
              <p className="min-w-0 flex-1 break-words text-sm text-ink">{item.message}</p>
              <span className="num hidden shrink-0 text-2xs text-ink-3 sm:inline">{ago(item.since)}</span>
              <Button size="sm" variant="quiet" onClick={() => onDismiss(item.key)} busyLabel="忽略中…">
                忽略
              </Button>
            </li>
          );
        })}
      </ul>
    </Card>
  );
}
