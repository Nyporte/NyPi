// Needs You (spec §4.3, docs/board.md §2.2): one card per thing that waits on the user, each with
// its answer on it. A deep link (`?approval=<id>`, `?join=<code>`) brings its card into view, marked.
// An answer that went through shows on its card at once ("Allowed"), with nothing left to click
// twice, until the card leaves with the board's next snapshot.
import clsx from "clsx";
import { ArrowUpRight, Check, Globe, Laptop, MessageSquareReply, ShieldAlert, TriangleAlert } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link, useSearchParams } from "react-router-dom";
import { act } from "@/api/client";
import { inboxKey, type InboxItem } from "@/api/types";
import { ago, until } from "@/lib/format";
import { isComposing } from "@/lib/keys";
import { useNowTick } from "@/lib/useApi";
import type { Action } from "@/api/types";
import { useBoard } from "@/store";
import { Markdown } from "../Markdown";
import { Button } from "../ui";

function marked(item: InboxItem, params: URLSearchParams): boolean {
  if (item.kind === "approval") return params.get("approval") === item.id;
  if (item.kind === "join") return params.get("join") === item.code || params.get("join") === item.id;
  return false;
}

function Card({ eyebrow, since, children, highlight, tone = "spark" }: { eyebrow: ReactNode; since?: string; children: ReactNode; highlight: boolean; tone?: "spark" | "warn" | "err" }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (highlight) ref.current?.scrollIntoView({ behavior: "smooth", block: "center" });
  }, [highlight]);
  return (
    <div
      ref={ref}
      className={clsx(
        "in-up rounded-lg border bg-raised p-4 shadow-lift transition-shadow md:p-5",
        highlight && "ring-spark ring-2 ring-offset-2 ring-offset-surface",
      )}
    >
      <div className="mb-2.5 flex items-center gap-2 text-xs">
        <span className="dot" style={{ background: tone === "spark" ? "rgb(var(--spark-fill))" : tone === "warn" ? "rgb(var(--warn))" : "rgb(var(--err))" }} />
        <span className="font-medium text-ink-2">{eyebrow}</span>
        <span className="flex-1" />
        {since && <span className="num text-ink-3">{ago(since)}</span>}
      </div>
      {children}
    </div>
  );
}

/** An answer to send once: what it came to, once the board took it. */
function useAnswer(): [string | null, (action: Action, done: string) => Promise<void>] {
  const [answered, setAnswered] = useState<string | null>(null);
  const answer = async (action: Action, done: string) => {
    const result = await act(action, { quiet: true });
    if (result.ok) setAnswered(done);
    else toastError(result.message || "That did not work");
  };
  return [answered, answer];
}

function toastError(text: string) {
  useBoard.getState().toast(false, text);
}

function Answered({ text }: { text: string }) {
  return (
    <p className="mt-4 inline-flex items-center gap-1.5 text-sm font-medium text-ok" role="status">
      <Check className="h-4 w-4 shrink-0" />
      {text}
    </p>
  );
}

function Approval({ item, highlight }: { item: Extract<InboxItem, { kind: "approval" }>; highlight: boolean }) {
  const [denying, setDenying] = useState(false);
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [answered, answer] = useAnswer();
  const field = useRef<HTMLInputElement>(null);
  const denyButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (denying) field.current?.focus();
  }, [denying]);
  const deny = async () => {
    if (busy) return;
    setBusy(true);
    await answer({ action: "deny", id: item.id, reason: reason.trim() || null }, "Not allowed");
    setBusy(false);
  };
  const back = () => {
    setDenying(false);
    window.setTimeout(() => denyButton.current?.focus(), 0);
  };
  return (
    <Card
      highlight={highlight}
      since={item.since}
      eyebrow={
        <>
          Permission
          {item.task && (
            <>
              {" · "}
              <Link to={`/task/${encodeURIComponent(item.task.id)}`} className="text-ink-3 hover:text-ink">
                {item.task.goal}
              </Link>
            </>
          )}
        </>
      }
    >
      <h3 className="h-card">
        Allow <span className="font-mono text-lg font-medium tracking-normal">{item.tool}</span>?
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
            placeholder="Why not? Lucia reads this (optional)"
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
              {busy ? "Not allowing…" : "Don't allow"}
            </Button>
            <Button size="sm" variant="quiet" onClick={back} disabled={busy}>
              Back
            </Button>
          </div>
        </div>
      ) : (
        <div className="mt-4 flex flex-wrap gap-2">
          <Button variant="primary" onClick={() => answer({ action: "approve", id: item.id }, "Allowed")} busyLabel="Allowing…">
            Allow
          </Button>
          <Button ref={denyButton} onClick={() => setDenying(true)}>
            Don't allow
          </Button>
        </div>
      )}
    </Card>
  );
}

function Join({ item, highlight }: { item: Extract<InboxItem, { kind: "join" }>; highlight: boolean }) {
  const browser = item.asker === "browser";
  const digits = item.code.split("");
  const [answered, answer] = useAnswer();
  const now = useNowTick(1000);
  const expired = Date.parse(item.expires) <= now;
  return (
    <Card highlight={highlight} eyebrow={browser ? "A browser asks to see this" : "A computer asks to join"}>
      <div className="flex items-start gap-3">
        <div className="grid h-10 w-10 shrink-0 place-items-center rounded-md bg-sunken text-ink-2">
          {browser ? <Globe className="h-[18px] w-[18px] stroke-[1.75]" /> : <Laptop className="h-[18px] w-[18px] stroke-[1.75]" />}
        </div>
        <div className="min-w-0">
          <h3 className="h-card">{item.name}</h3>
          <p className="text-sm text-ink-3">
            {item.system}
            {item.from && <> · from <span className="num">{item.from}</span></>}
          </p>
        </div>
      </div>
      <p className="mt-4 text-sm text-ink-2">Admit it only if its screen shows this code.</p>
      <div className="mt-2 flex items-center gap-1.5" role="img" aria-label={`Its code: ${digits.join(" ")}`}>
        {digits.map((d, i) => (
          <span key={i} className={clsx("num grid h-12 w-10 place-items-center rounded-md border bg-sunken font-serif text-2xl font-medium text-ink", i === 3 && "ml-3")}>
            {d}
          </span>
        ))}
      </div>
      <p className={clsx("num mt-2 text-2xs", expired ? "text-warn" : "text-ink-3")}>{expired ? "Expired: it has to ask again" : `Expires ${until(item.expires, now)}`}</p>
      {answered ? (
        <Answered text={answered} />
      ) : (
      <div className="mt-4 flex flex-wrap gap-2">
        {browser ? (
          <Button variant="primary" disabled={expired} onClick={() => answer({ action: "admit", code: item.code, execOnly: false }, "Let in")} busyLabel="Letting it in…">
            Let it in
          </Button>
        ) : (
          <>
            <Button variant="primary" disabled={expired} onClick={() => answer({ action: "admit", code: item.code, execOnly: false }, "Admitted")} busyLabel="Admitting…">
              Admit as my computer
            </Button>
            <Button disabled={expired} onClick={() => answer({ action: "admit", code: item.code, execOnly: true }, "Admitted to run work")} busyLabel="Admitting…" title="It only carries out work; it cannot talk to Lucia">
              Only to run work
            </Button>
          </>
        )}
        <Button variant="danger" onClick={() => answer({ action: "refuse", code: item.code }, "Refused")} busyLabel="Refusing…">
          Refuse
        </Button>
      </div>
      )}
    </Card>
  );
}

/** A task that waits on the user, or stopped moving: answered in the conversation (Answer puts the
 * task's name in the message box), opened, or dismissed until it asks again. */
function TaskAsk({ item, onAnswer, onDismiss }: { item: Extract<InboxItem, { kind: "blocked" | "stuck" }>; onAnswer?: (text: string) => void; onDismiss: () => void }) {
  const blocked = item.kind === "blocked";
  const dismiss = async () => {
    const result = await act({ action: "acknowledge", key: inboxKey(item) }, { quiet: true });
    if (result.ok) onDismiss();
    else toastError(result.message || "That did not work");
  };
  return (
    <Card highlight={false} since={item.since} tone={blocked ? "spark" : "warn"} eyebrow={blocked ? "A task asks you" : "A task stopped moving"}>
      <p className="truncate text-sm text-ink-3" title={item.task.goal}>{item.task.goal}</p>
      {/* The worker's words, in Markdown; "Blocked:" is what the eyebrow already says. */}
      <Markdown className="mt-1.5" text={(blocked ? item.question : item.note || item.state).replace(/^Blocked:\s*/, "")} />
      <div className="mt-4 flex flex-wrap items-center gap-2">
        {onAnswer && (
          <Button variant={blocked ? "primary" : undefined} size="sm" onClick={() => onAnswer(`About the task "${item.task.goal}" (${item.task.id}): `)}>
            <MessageSquareReply className="h-3.5 w-3.5" />
            {blocked ? "Answer" : "Tell Lucia"}
          </Button>
        )}
        <Link to={`/task/${encodeURIComponent(item.task.id)}`} className="btn btn-sm">
          See the task
          <ArrowUpRight className="h-3.5 w-3.5" />
        </Link>
        <span className="flex-1" />
        <Button size="sm" variant="quiet" onClick={dismiss} busyLabel="Dismissing…" title="Take it out of Needs You; it comes back if the task asks again">
          Dismiss
        </Button>
      </div>
    </Card>
  );
}

function Alerts({ items: all }: { items: Extract<InboxItem, { kind: "alert" }>[] }) {
  // A dismissed alert goes at once, not with the next snapshot.
  const [gone, setGone] = useState<string[]>([]);
  const items = all.filter((i) => !gone.includes(i.key));
  const bad = items.some((i) => i.level === "error");
  if (!items.length) return null;
  return (
    <div className="in-up overflow-hidden rounded-lg border bg-raised shadow-soft">
      <div className="flex items-center gap-2 px-4 pb-1 pt-3 text-xs md:px-5">
        <span className="dot" style={{ background: bad ? "rgb(var(--err))" : "rgb(var(--warn))" }} />
        <span className="font-medium text-ink-2">{items.length === 1 ? "Alert" : `${items.length} alerts`}</span>
      </div>
      <ul className="divide-y divide-ink/[0.06]">
        {items.map((item) => (
          <li key={item.key} className="flex items-center gap-3 px-4 py-2.5 md:px-5">
            <TriangleAlert className={clsx("h-4 w-4 shrink-0", item.level === "error" ? "text-err" : "text-warn")} />
            <p className="min-w-0 flex-1 text-sm text-ink">{item.message}</p>
            <span className="num hidden shrink-0 text-2xs text-ink-3 sm:inline">{ago(item.since)}</span>
            <Button
              size="sm"
              variant="quiet"
              onClick={async () => {
                const result = await act({ action: "acknowledge", key: item.key }, { quiet: true });
                if (result.ok) setGone((g) => [...g, item.key]);
                else toastError(result.message || "That did not work");
              }}
              busyLabel="Dismissing…"
            >
              Dismiss
            </Button>
          </li>
        ))}
      </ul>
    </div>
  );
}

export function NeedsYou({ items: all, onAnswer }: { items: InboxItem[]; onAnswer?: (text: string) => void }) {
  const [params] = useSearchParams();
  // A dismissed task goes at once, not with the next snapshot.
  const [gone, setGone] = useState<string[]>([]);
  const items = all.filter((item) => !gone.includes(inboxKey(item)));
  if (!items.length) return null;
  // Answers first; what can wait for a glance after.
  const order = { approval: 0, join: 1, blocked: 2, stuck: 3, alert: 4 } as const;
  const sorted = [...items].sort((a, b) => order[a.kind] - order[b.kind]);
  const alerts = items.filter((i): i is Extract<InboxItem, { kind: "alert" }> => i.kind === "alert");
  return (
    <section id="needs-you" aria-label="Needs You" className="scroll-mt-6">
      <div className="mb-3 flex items-center gap-2 px-1">
        <span className="dot" style={{ background: "rgb(var(--spark-fill))" }} />
        <h2 className="text-sm font-semibold text-ink">Needs You</h2>
        <span className="num text-xs text-ink-3">{items.length}</span>
      </div>
      <div className="space-y-3">
          {sorted.map((item) => {
            const key = inboxKey(item);
            const hl = marked(item, params);
            switch (item.kind) {
              case "approval":
                return <Approval key={key} item={item} highlight={hl} />;
              case "join":
                return <Join key={key} item={item} highlight={hl} />;
              case "blocked":
              case "stuck":
                return <TaskAsk key={key} item={item} onAnswer={onAnswer} onDismiss={() => setGone((g) => [...g, key])} />;
              case "alert":
                return null;
            }
          })}
          {alerts.length > 0 && <Alerts key="alerts" items={alerts} />}
      </div>
    </section>
  );
}
